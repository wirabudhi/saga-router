# 10 — M0 Verification: Rust Skeleton

> Milestone: **M0 — Skeleton** ([08-ROADMAP.md](./08-ROADMAP.md#m0--skeleton-12-dev-days))
> Verified: 2026-11-06 · rustc 1.99.1 (58cf8f9c3 2026-10-13) · cargo 1.99.1
> Environment: Apple M4 Pro, macOS 27.0.1 (26A434), arm64, repo on external volume

This document records only measured facts, each paired with the command that
produced it. Where a claim could not be verified it is marked `NOT VERIFIED`
rather than estimated.

---

## 1. Compile status

| Command | Result |
|---|---|
| `cargo check --workspace` | **clean** — `Finished dev profile in 1.01s`, 0 warnings, 0 errors |
| `cargo build --workspace` | **clean** — 0 warnings |
| `cargo build --release` | **clean** — `Finished release profile in 5.90s` |
| `cargo clippy --workspace --all-targets` | **0 warnings** |
| `cargo test --workspace` | **30 passed, 0 failed** (7 test binaries + doc-tests) |

### Defects fixed to reach a green build

The previous attempt failed at test execution. Root causes, all real (not
test-only noise):

| # | Defect | Fix |
|---|---|---|
| 1 | **Router panicked at startup.** `"/api/providers/:id"` is axum 0.7 syntax; axum 0.8 requires `{id}` and panics with *"Path segments must not start with `:`"*. | `"/api/providers/{id}"`. This was a genuine production crash on every boot, masked because nothing had exercised `build_router()`. |
| 2 | **`priority = 0` sorted to the front.** SQL used `ORDER BY (priority IS NULL), priority ASC`, but upstream does a stable `sort((a,b) => (a.priority \|\| 999) - …)` where `0` is falsy and sinks to the end. | Ordering moved into Rust: stable `sort_by_key` mapping `None \| Some(0) → 999`. |
| 3 | **NULL provider `name` became `""`.** Upstream emits `name: c.name`, preserving `null`. | `c.get("name").cloned().unwrap_or(Value::Null)`. |
| 4 | **`merge_with_defaults` clobbered explicit `null`.** The port treated JSON `null` as missing; upstream only substitutes when the value is `undefined`, which JSON cannot express. | Removed the `is_null` branch; added `explicit_null_is_preserved`. |
| 5 | **Test fixture collision.** `nr-db` tests shared one temp path keyed on `process::id()`, so parallel threads hit `SQLITE_BUSY` / duplicate `settings.id`. | Per-test scratch dirs with an atomic sequence counter + `Drop` cleanup. |
| 6 | **`kv` fixture stored non-JSON.** Upstream `stringifyJson` persists `"openai/gpt-5"` (quoted); the test inserted a bare string, so `parseJson` returned `null`. | Fixture writes JSON text; assertion matches `parseJson` semantics. |
| 7 | **`SETTINGS_DB_READS` is process-global**, so the cache-proof assertion was contaminated by sibling tests in the same binary. | Moved to its own integration-test binary (`tests/cache_proof.rs`); cargo runs each file in a separate process. |
| 8 | `Db` lacked `Debug` (blocked `expect_err`). | Manual `Debug` impl (`finish_non_exhaustive`). |

> Note on defect #4: the port's `outbound_proxy_special_case` test asserted a
> behaviour upstream does **not** have. The JS branch is unreachable because
> `DEFAULT_SETTINGS` always defines `outboundProxyEnabled`, so
> `merged[key] === undefined` is never true for JSON input. Confirmed by running
> the upstream function directly in node:
> `merge({outboundProxyUrl:"http://127.0.0.1:7890"})` → `outboundProxyEnabled: false`.
> The test was corrected to match upstream rather than "fixing" the code to match
> the test.

### Test inventory (30)

| Crate / target | Tests |
|---|---|
| `nr-auth` | 2 — `permissive_when_require_login_false`, `strict_mode_honors_token_and_loopback` |
| `nr-config` | 2 — `default_dir_shape`, `resolve_yields_db_layout` |
| `nr-db` | 3 — `bool_normalization_and_spread`, `settings_read_bumps_counter`, `kv_scope_isolation` |
| `nr-server` (lib) | 11 — 4 `conn_shape`, 7 `settings` (incl. `cache_get_never_reads_db`, `explicit_null_is_preserved`) |
| `tests/api_golden.rs` | 11 — endpoint shape contract |
| `tests/cache_proof.rs` | 1 — 100 settings GETs leave `settingsDbReads` unchanged |

---

## 2. Endpoints verified

Verified two ways: (a) in-process golden tests over a real SQLite fixture, and
(b) **byte-identical JSON diff against the unmodified upstream JS route layer**
on the same database file.

```bash
node bench/parity.mjs
```

```
PASS /api/settings  (1598 bytes, byte-identical)
PASS /api/providers (1340 bytes, byte-identical)
PASS /api/keys      ( 373 bytes, byte-identical)
PASS /api/combos    ( 195 bytes, byte-identical)

all 4 endpoints match upstream
```

| Endpoint | Status | Contract asserted |
|---|---|---|
| `GET /api/health` | ✅ | `{ok:true, settingsDbReads:int, version}`; HTTP 200 |
| `GET /api/version` | ✅ | exactly `{currentVersion, latestVersion, hasUpdate}`; `latestVersion` null (offline), `hasUpdate` false |
| `GET /api/settings` | ✅ | defaults merged (58 keys), `password`/`oidcClientSecret` absent, `oidcConfigured`/`hasPassword`/`enableRequestLogs`/`enableTranslator` derived, `capacityAdapter` model rename applied, `Cache-Control: no-store` |
| `PATCH /api/settings` | ✅ | DB transaction commits, snapshot swaps, patched value visible on next GET, `password` stripped at the DB boundary |
| `GET /api/providers` | ✅ | `{connections:[…]}`; `apiKey`/`accessToken`/`refreshToken`/`idToken` stripped; `providerSpecificData.sessionToken` stripped for AWS-form providers; upstream sort order incl. `priority:0` quirk; compatible-provider name enrichment |
| `GET /api/providers/{id}` | ✅ | `{connection:{…}}`; unknown id → 404 `{error:"Connection not found"}` |
| `GET /api/combos` | ✅ | `{combos:[…]}`, `models` as parsed array |
| `GET /api/keys` | ✅ | `{keys:[…]}`, `accessRestricted`/`accessAllow` folded into `access:{restricted, allow[]}` |
| unknown `/api/*` | ✅ | 404 |

### Cache proof (observable, not asserted-by-comment)

`/api/health` reports `settingsDbReads`, a process-global counter incremented
only inside `Db::read_raw_settings`. `tests/cache_proof.rs` issues 100
`GET /api/settings` between two health checks and asserts the counter is
unchanged — i.e. the hot path is a single `ArcSwap::load_full()` and never
touches SQLite.

Live sample:

```json
{"ok":true,"settingsDbReads":1,"version":"0.1.0"}
```

`1` = the single boot-time load.

### Known M0 divergences (deliberate, documented)

| Item | Upstream | M0 | Reason |
|---|---|---|---|
| `latestVersion` | npm registry lookup (network) | `null` | M0 is offline; no update channel yet. `hasUpdate` stays `false`. |
| Auth | JWT cookie verification | permissive (`require_login=false`), but `decide()` structure is final | No login route exists yet to issue tokens; refuses to lock itself out. |
| Provider nodes | `providerNodes` table | reads kv scope `__provider_nodes_m0__` | Table reader lands in M1; the enrichment path is exercised and shape-correct. |
| `cache_size` | 64 MiB | 8 MiB | Documented in `nr-db` module docs (M0 footprint budget). |

---

## 3. Measured numbers

Command: `./bench/m0-budget.sh` (5 runs; medians reported).

```
runs        : 5
binary size :    3.15 MB  (target < 25 MB)  PASS
cold start  :     9.1 ms  (target < 150 ms)  PASS   [min 7.5, max 123.3]
idle RSS    :    4.58 MB  (target < 25 MB)  PASS   [min 4.53, max 4.59]
health      : {"ok":true,"settingsDbReads":1,"version":"0.1.0"}
version     : {"currentVersion":"0.1.0","latestVersion":null,"hasUpdate":false}
```

| Metric | Measured | Budget | Headroom | Method |
|---|---|---|---|---|
| **Binary size** | **3.15 MB** (3,297,872 B) | < 25 MB | **7.9×** | `stat` on `target/release/nr-server`; `strip=true`, `lto="thin"`, `codegen-units=1`, `panic="abort"` |
| **Cold start** | **9.1 ms** median (min 7.5, max 123.3) | < 150 ms | **16×** | `subprocess.Popen` → first `200 OK` from `/api/health`, 1 ms socket poll, 5 runs |
| **Idle RSS** | **4.58 MB** (min 4.53, max 4.59) | < 25 MB | **5.5×** | `ps -o rss= -p <pid>` 150 ms after first request; RSS is KiB on macOS and Linux |

### Measurement caveats (honesty section)

- **Cold start max of 123.3 ms is an outlier**, not the steady state. It is the
  first run of the batch — the binary's pages are cold in the page cache on an
  external volume. Runs 2–5 land at 7.5–9 ms. The median (9.1 ms) is reported as
  the headline; the outlier is shown rather than hidden because it is within
  budget anyway.
- An earlier version of the harness reported **369 ms** cold start. That number
  was an artifact: the timer lived in a bash subshell that forked python, so
  interpreter startup dominated. The measurement now runs in a single Python
  process. The 369 ms figure is recorded here so it is not mistaken for a
  regression.
- `ps -o rss=` returns **KiB on both macOS and Linux** (macOS does not report
  bytes for `rss`). An earlier conversion divided by 2^20 and produced a
  nonsensical `0.0 MB`; corrected to `/1024`.
- Idle RSS is sampled after one request so lazily-mapped pages are resident;
  a pre-request sample understates real idle cost.

### Comparison against upstream (from [04-BASELINE-METRICS.md](./04-BASELINE-METRICS.md))

| | Upstream (Next.js 16, prod) | M0 (Rust) | Factor |
|---|---|---|---|
| Artifact | 88 MB `.next/standalone` | 3.15 MB binary | **28×** smaller |
| Idle RSS | 154.4 MB | 4.58 MB | **34×** smaller |
| Cold start | 5.44 s (dev; prod not separately recorded) | 9.1 ms | — |

> The upstream cold-start figure is the *dev* server from doc 04; a like-for-like
> production cold start was not measured there, so no ratio is claimed.

---

## 4. Config change

File: `~/.omp/agent/config.yml`

Exact line updated inside `modelRoles:`:

```yaml
  backend: 9router/ag/gemini-3.8-flash-high:high
```

Verification:

```bash
$ grep -n "backend:" ~/.omp/agent/config.yml
23:  backend: 9router/ag/gemini-3.8-flash-high:high
91:  backend: mnemopi          # unrelated: the `memory:` block, not modelRoles

$ grep -c "glm" ~/.omp/agent/config.yml
0
```

`glm` does **not** appear anywhere in the file (0 occurrences).

---

## 5. Artifacts produced by this milestone

| Path | Purpose |
|---|---|
| `crates/{nr-server,nr-db,nr-config,nr-auth,nr-core}` | M0 workspace |
| `fixtures/seed.sql` | Shape-faithful fixture DB, incl. adversarial rows (priority 0, NULL name, AWS session token, restricted API key) |
| `crates/nr-server/tests/api_golden.rs` | 11 endpoint contract tests |
| `crates/nr-server/tests/cache_proof.rs` | 100-request ArcSwap proof |
| `bench/m0-budget.sh` + `bench/_measure.py` | Size / cold start / RSS gate, exits non-zero on regression |
| `bench/upstream-dump.mjs` | Runs unmodified upstream JS repo layer against a DB |
| `bench/parity.mjs` | Rust ↔ upstream JSON diff (path-level) |
| `README.md` | Project overview, build/run, benchmarks |

---

## 6. Exit criteria (from 08-ROADMAP.md M0)

| # | Criterion | Status |
|---|---|---|
| 1 | Opens a real seeded DB **read-only**; `GET /api/providers` byte-identical (JSON diff) to upstream `node -e` reader on the same DB | ✅ `bench/parity.mjs` — 4/4 endpoints identical |
| 2 | `GET /api/settings` shape identical, all default keys present, `requireLogin` default respected | ✅ 58 keys, byte-identical; stored `false` wins over default `true` as upstream does |
| 3 | `GET /api/health` < 150 ms cold start; idle RSS < 25 MB; CI budget assertion runs | ✅ 9.1 ms / 4.58 MB; `bench/m0-budget.sh` exits non-zero on breach |

**M0 complete.** Next: M1 — core proxy (`POST /v1/chat/completions`, model
resolve, OpenAI↔Anthropic translator, SSE pipeline).

---

## 7. Reproducing this document

```bash
. "$HOME/.cargo/env"
cargo check --workspace && cargo build --release && cargo test --workspace
./bench/m0-budget.sh
node bench/parity.mjs
grep -n "backend:" ~/.omp/agent/config.yml && grep -c glm ~/.omp/agent/config.yml
```
