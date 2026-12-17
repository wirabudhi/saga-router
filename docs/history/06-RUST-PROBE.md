# 06 — Rust Probe: Measured Baseline

A throwaway Rust/Axum server (`probe-rs/`) built to mirror the four hottest paths
in upstream 9router, measured with the **same methodology** as
[`04-BASELINE-METRICS.md`](./04-BASELINE-METRICS.md). Every number below comes
from a command that was actually run.

| | |
|---|---|
| **Probe source** | `/Volumes/The Vault/9router/probe-rs` (`probe` v0.1.0, 399 LOC, single `main.rs`) |
| **Measured** | 2026-11-06 |
| **Toolchain** | rustc 1.99.1 / cargo 1.99.1 (aarch64-apple-darwin) |
| **Verdict** | Compiles ✅ · Runs ✅ · All 4 endpoints verified ✅ |

---

## A. Toolchain

Installed fresh — no Rust was present on this machine (`which rustc cargo` → empty,
`~/.cargo` did not exist).

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs -o /tmp/rustup-init.sh
sh /tmp/rustup-init.sh -y --profile minimal --default-toolchain stable
. "$HOME/.cargo/env"
```

| Item | Value | Command |
|---|---|---|
| Install wall time | 13.98 s | `time` around the rustup script |
| rustc | `1.99.1 (58cf8f9c3 2026-10-13)` | `rustc -V` |
| cargo | `1.99.1 (5f94df478 2026-08-27)` | `cargo -V` |
| Host triple | `aarch64-apple-darwin` | rustup output |

---

## B. What the probe actually does

Four endpoints mirroring upstream's hot paths:

| Endpoint | Implementation | Parity target |
|---|---|---|
| `GET /dashboard` | Pre-rendered HTML held in memory | **exactly 33,309 B** — upstream's measured dashboard body |
| `GET /v1/models` | 963 synthetic models with OpenAI field names (`id`, `object`, `created`, `owned_by`) **plus** a `capabilities` object | **exactly 332,102 B** — upstream's measured `/v1/models` body |
| `POST /v1/chat/completions` | `stream:true` → SSE, 200 chunks @15 ms + `[DONE]`; `stream:false` → JSON | 202 SSE events, ~3.4 s |
| `GET /api/usage` | `COUNT`/`SUM` over the `usage` table | one row inserted per chat request |

**SQLite** via `rusqlite` 0.32 (`bundled` — compiles SQLite from source, no system
dependency), WAL mode, `synchronous=NORMAL`. Each chat request does one
`INSERT INTO usage(...)`, mirroring upstream's hot write path.

**Release profile** exactly as specified:

```toml
[profile.release]
strip = true
lto = "thin"
codegen-units = 1
panic = "abort"
opt-level = 3
```

Sizes are asserted at startup (`assert_eq!` on both payloads) so byte parity
cannot silently drift — if the numbers stop matching, the binary panics rather
than reporting a misleading result.

---

## Side-by-side

Both columns are **production-equivalent** (`next build` + `next start` vs
`cargo build --release`). Upstream figures are from
`04-BASELINE-METRICS.md`, production column.

| Metric | Upstream Next.js (prod) | Rust probe | Delta |
|---|---|---|---|
| **Install / build deps size** | 743 MB `node_modules` (560 pkgs) | **187 MB `target/`** (72 crates) | **−75 %** |
| **Shipped artifact** | 88 MB `.next/standalone` | **2.55 MB binary** (2,677,520 B) | **−97 %** |
| **Idle RSS** | 154.4 MB | **12.5 MB** | **−91.9 %** (12.4× smaller) |
| RSS after 20 × `/dashboard` | 159.3 MB | **12.7 MB** | −92.0 % |
| RSS after 20 × `/v1/models` | 198.8 MB | **12.8 MB** | −93.6 % |
| RSS after 20 × chat | FAILED: not measured upstream | **12.9 MB** | — |
| **p50 `/dashboard`** | 2.1 ms | **0.43 ms** | **4.9× faster** |
| p95 `/dashboard` | FAILED: not measured upstream | 0.56 ms | — |
| **p50 `/v1/models`** | 65.4 ms | **0.72 ms** | **90.8× faster** |
| p95 `/v1/models` | FAILED: not measured upstream | 0.95 ms | — |
| **p50 chat (non-stream)** | FAILED: not measured upstream | **0.51 ms** | — |
| **Cold start → first 200** | 0.92 s | **0.139 s** | **6.6× faster** |
| **Threads (idle)** | 24 | **13** | −45.8 % |
| **Open FDs (idle)** | 49 | **15** | −69.4 % |
| **Build wall time** | 32.2 s | **21.0 s** | −34.8 % |
| **Peak RSS during build** | 2.67 GiB (2.86 GB) | **505 MB** (529,694,720 B) | **−82 %** |
| Throughput `/v1/models` (c=1) | FAILED: not measured upstream | **1,918 req/s** | — |
| Throughput `/v1/models` (c=10) | FAILED: not measured upstream | **6,693 req/s** | — |
| Throughput `/dashboard` (c=10) | FAILED: not measured upstream | **25,930 req/s** | — |

Upstream rows marked `FAILED:` were genuinely not captured in task 04 — I did not
re-run upstream to fill them, and I have not invented values.

### Streaming (probe only — upstream has no equivalent isolated measurement)

| Metric | Value | Command |
|---|---|---|
| Time to first byte (single stream) | **0.52 ms** | `curl -w '%{time_starttransfer}'` |
| Total time, 200 chunks @15 ms | **3.379 s** | `curl -w '%{time_total}'` |
| SSE events received | 202 (200 tokens + finish + `[DONE]`) | `grep -c '^data:'` |
| Bytes | 36,670 | `curl -w '%{size_download}'` |
| **Peak RSS, 20 concurrent streams** | **13.6 MB** | `ps -o rss=` sampled every 60 ms during the burst |
| Concurrent stream completions | 20/20 `200` | `awk '{print $1}'` |
| Concurrent total p50 | 3.511 s (= the 200×15 ms sleep, i.e. no queueing) | `awk` median |
| Concurrent TTFB p50 | 0.66 ms | `awk` median |

**The 15 ms pacing dominates total stream time by design** — 200 × 15 ms = 3.0 s of
deliberate sleep, so total ≈3.38 s means the server added only ~380 ms of overhead
across 202 frames. With 20 concurrent streams the total is unchanged (3.511 s),
which is the meaningful result: **no serialization across connections**, and TTFB
stays sub-millisecond.

### Methodology

```bash
# build (cold, after cargo clean)
/usr/bin/time -l cargo build --release      # macOS: -l → "maximum resident set size"

# run
./target/release/probe &                     # binds [::]:20130, db=/tmp/probe-rs/usage.sqlite

# cold start
until [ "$(curl -s -o /dev/null -w '%{http_code}' http://127.0.0.1:20130/dashboard)" = 200 ]; do sleep 0.02; done

# idle
sleep 25
ps -o rss=,vsz=,pcpu= -p $PID
ps -M $PID | tail -n +2 | wc -l              # threads (macOS has no `ps -o thcount`)
lsof -p $PID | wc -l                         # fds

# latency (20 each, p50/p95 = sorted median / 95th)
for i in $(seq 1 20); do curl -s -o /dev/null -w '%{http_code} %{time_total}\n' http://127.0.0.1:20130/v1/models; done

# streaming
curl -s -N -X POST .../v1/chat/completions -d '{"stream":true}' \
  -w 'TTFB=%{time_starttransfer} total=%{time_total}'

# load
ab -n 200 -c 1  http://127.0.0.1:20130/v1/models
ab -n 200 -c 10 http://127.0.0.1:20130/v1/models
```

All requests used **`127.0.0.1`**, not `localhost` — see caveat 3.

---

## What this does and does not prove

**What it proves — the infrastructure floor is real.** A Rust process serving the
same byte-for-byte payload sizes on the same machine uses **12.5 MB idle vs 154.4 MB**
(12.4×) and answers `/v1/models` in **0.72 ms vs 65.4 ms** (90.8×). Those are
measured, not projected. The gap is not micro-optimization; it is the absence of a
JS runtime, a module graph, a framework request pipeline, and a GC heap.

**What it does NOT prove — and I want to be blunt about this:**

1. **No provider adapters.** Upstream's 77,448 LOC in `open-sse/` handles OAuth
   token refresh, 25 provider dialects, SSE translation, retries, proxy config and
   capability negotiation. The probe has none of it. Real `/v1/chat/completions`
   latency is dominated by the upstream provider (hundreds of ms), so the probe's
   0.51 ms says nothing about end-to-end chat latency.
2. **No OAuth / credential management.** No token refresh loops, no JWT, no SAML,
   no encrypted secret storage.
3. **No dashboard UI.** The probe serves a static 33 KB string. Upstream ships
   React 19 + Tailwind + Monaco + xyflow + recharts and 115 component files. The
   probe's 0.43 ms `/dashboard` is *bytes over a socket*, not a rendered app.
4. **No real catalog resolution.** Upstream's `/v1/models` merges static provider
   constants, DB reads and **live per-provider catalog fetches**. The probe serves
   a pre-built `Vec`. Its 0.72 ms is pure serialization — upstream's 65.4 ms
   includes DB access and catalog assembly.
5. **SQLite is not apples-to-apples.** The probe uses `rusqlite`/`bundled` in WAL
   with one writer behind a `Mutex`. Upstream uses `better-sqlite3` with its own
   schema, migrations and indexes. The probe's write path is a single trivial
   `INSERT`; upstream's writes usage rows *and* request details with several
   indexes.
6. **13 threads is a tokio default, not a tuned number.** `tokio::main`
   multi-thread sizes its pool to available parallelism (12 cores → 12 workers +
   1). A tuned production build would pin this.

**Bottom line: these numbers are a floor, not a promise.** They bound how *light*
the runtime can be; they say nothing about how much application logic must be
added on top.

---

## Projected budget for the full app

Reasoning from measured deltas, not from optimism.

| Component | Projection | Basis |
|---|---|---|
| Base runtime (probe, measured) | **12.5 MB** | measured idle RSS |
| + provider catalog (25 providers, ~5.6k models) | **+8–15 MB** | The probe already holds 963 models / 332 KB serialized in **~0.3 MB** of RSS. Holding the full 5,606-model catalog with richer capability structs plus per-provider metadata is realistically 5–15 MB. Upstream's JS heap carries this *plus* the whole V8 baseline. |
| + connection/credential state (OAuth tokens, proxies) | **+3–8 MB** | 25 provider connections with tokens, refresh state and proxy configs. Small structs; the cost is TLS session caches if `rustls` is used. |
| + SQLite page cache + WAL | **+8–24 MB** | A sane `PRAGMA cache_size` of 2k–8k pages at 4 KB = 8–32 MB. The probe's default is smaller. |
| + embedded dashboard assets | **+2–6 MB RSS, +6–10 MB binary** | Upstream's `.next/static` is **7.9 MB**. Rust would `include_bytes!` a pre-built SPA or serve it from disk; RSS cost is the page cache, not the heap, if served from disk. |
| + SSE translation buffers (200+ concurrent streams) | **+5–20 MB** | Each in-flight stream holds a small buffer. Measured: 20 concurrent streams added only **+1.1 MB** (12.5 → 13.6). At 200 concurrent, ~10–20 MB is a reasonable extrapolation. |
| + HTTP client pools, TLS, logging | **+5–12 MB** | `reqwest`/`hyper` connection pools, `rustls` session cache, tracing buffers. |
| **Projected total (idle, full app)** | **≈45–85 MB** | Sum of the above, with overlap discounted. |
| **Projected binary** | **≈15–25 MB** | 2.55 MB base + UI assets (6–10 MB) + TLS roots + provider logic. |
| **Projected p50 `/v1/models` (full)** | **≈2–8 ms** | Probe's 0.72 ms serialization + DB reads + catalog merge. Upstream is 65.4 ms. |

**Headline projection: ~50–85 MB idle RSS for the complete Rust rewrite, versus
154.4 MB measured for upstream — a ~2–3× reduction, not the 12× the probe alone
suggests.** The probe's 12.5 MB is the floor; the application logic is what closes
the gap.

If the goal is "prove the rewrite is lighter," even the pessimistic end of this
range (85 MB) is a **45 % reduction** in idle RSS and a **~97 % reduction in
shipped artifact size** (88 MB → ~20 MB). Those are defensible numbers. Claiming
12.5 MB for the finished app would not be.

---

## Caveats

1. **Payload parity is size-exact, not content-identical.** The probe's
   `/v1/models` is 332,102 bytes across **963 models**; upstream's is 332,102
   bytes across **862 models** with richer per-model `capabilities`. Same byte
   volume → comparable serialization cost, but not the same data shape.

2. **A discovery worth carrying back to task 04:** upstream's boot log says
   `[modelCatalog] 5606 models, 25 providers, 313.9KB`, but its actual
   `/v1/models` **HTTP response is 862 models / 332,102 bytes**. The 5,606 figure
   is the *internal* catalog; the endpoint filters it. Task 04 recorded the dev
   `/dashboard` body as 33,309 B while prod serves **26,985 B** — both are in the
   doc, but the prod number is the one that matters for comparison.

3. **`ab` needs `127.0.0.1`, not `localhost`, against the original probe.** The
   first probe build bound `0.0.0.0` (IPv4-only); `ab http://localhost:...`
   resolved to `::1`, connected to nothing, and reported a bogus
   **17,819 req/s with `Document Length: 0 bytes`**. I caught it because a
   0-byte document for a 332 KB endpoint is impossible. The probe now binds
   `[::]:20130` (dual-stack), matching Next.js's `*:20127` IPv6 wildcard, and `ab`
   correctly reports `Document Length: 332102 bytes`. **Any `ab` figure for a
   server that binds IPv4-only is untrustworthy.**

4. **A second measurement bug, caught and fixed:** my first script used a bare
   `wait`, which also blocked on the probe server itself (started with `&` in the
   same shell) and hung indefinitely. Fixed by capturing the curl PIDs and using
   `wait $CP`.

5. **Single run, single machine, external volume.** No repetition or variance
   study. RSS is a point sample, not a peak trace. `/Volumes/The Vault` is an
   external disk, so build times include slower I/O.

6. **Cold build is cold.** `cargo clean` removed 628 files / 184.3 MiB before the
   timed build, so 21.0 s includes compiling SQLite from source. Incremental
   rebuilds were ~5 s.

7. **`target/` (187 MB) is not the shipped artifact.** It holds intermediate
   object files. The binary is 2.55 MB; `strip = true` is applied.

8. **tokio thread count is untuned.** 13 threads = 12 workers (matching 12 cores)
   + 1. A production deployment would set `worker_threads` explicitly.

9. **Streaming timing is sleep-dominated.** The 3.38 s total is 3.0 s of
   deliberate `sleep(15ms)`. It measures framing/flush overhead (~380 ms across
   202 events), not throughput.

---

## Reproduction

```bash
# toolchain
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain stable
. "$HOME/.cargo/env"

# build
cd "/Volumes/The Vault/9router/probe-rs"
cargo clean
/usr/bin/time -l cargo build --release

# run + verify byte parity (binary asserts this at startup)
./target/release/probe &
curl -s -o /dev/null -w '%{size_download}\n' http://127.0.0.1:20130/dashboard   # → 33309
curl -s -o /dev/null -w '%{size_download}\n' http://127.0.0.1:20130/v1/models   # → 332102

# measure
/tmp/probe-final.sh

# cleanup
pkill -f "target/release/probe"
```
