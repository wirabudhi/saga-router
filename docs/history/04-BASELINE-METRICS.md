# 04 — Baseline Metrics: Upstream 9router (Next.js 16)

Measurement of the unmodified upstream `9router` app, to serve as the comparison
baseline for a Rust rewrite.

| | |
|---|---|
| **Repo** | https://github.com/decolua/9router |
| **Commit** | `1fe586bb1cf35e1ed0cb2150a8ef7d1db040b21d` (`v0.5.112`, 2026-10-28) |
| **Measured** | 2026-11-06 |
| **Verdict** | Install ✅ · Dev server ✅ · Production build ✅ · Prod server ✅ |

Every number below is paired with the command that produced it. Nothing is
estimated. Steps that did not produce a usable number are marked `FAILED:`.

---

## Environment

| Item | Value | Command |
|---|---|---|
| OS | macOS 27.0.1 (build 26A434) | `sw_vers` |
| Arch | `arm64` | `uname -m` |
| CPU | Apple M4 Pro, 12 cores | `sysctl -n machdep.cpu.brand_string`, `sysctl -n hw.ncpu` |
| RAM | 24 GB | `sysctl -n hw.memsize` |
| Node | v22.22.3 | `node --version` |
| npm | 10.9.8 | `npm --version` |
| Next.js | 16.4.5 | `node -e "console.log(require('next/package.json').version)"` |
| Filesystem | `/Volumes/The Vault` — external volume, 1.9T, 81G used | `df -h "/Volumes/The Vault"` |

> Note: the repo sits on an **external** volume. Filesystem I/O is slower than an
> internal SSD, which inflates install/build times and cold-start file reads.

---

## Static footprint

| Metric | Value | Command |
|---|---|---|
| Repo size (working tree, no `node_modules`/`.next`) | **28 MB** | `du -sh --exclude=node_modules --exclude=.next .` |
| Repo size (`.git` only) | 7.6 MB | `du -sh .git` |
| Tracked source bytes | 15.0 MB / 1933 files | `git ls-files \| wc -l`; `stat -f%z` sum |
| **LOC** (`.js/.jsx/.ts/.tsx`, excl. `node_modules`) | **241,074** in **1,524** files | `find . -path ./node_modules -prune -o \( -name '*.js' -o -name '*.jsx' -o -name '*.ts' -o -name '*.tsx' \) -type f -print \| xargs wc -l \| tail -1` |
| LOC excluding `tests/` | 179,686 | same, plus `-path ./tests -prune` |
| LOC in `src/` | 92,683 | `find src -type f -name '*.js' \| xargs wc -l \| tail -1` |
| LOC in `open-sse/` (proxy/SSE engine) | 77,448 | same for `open-sse` |
| LOC in `cli/` | 8,165 | same for `cli` |
| LOC in `tests/` | 61,388 | same for `tests` |
| LOC in `src/sse` + `src/lib` + `src/shared` + `open-sse` (backend core) | 111,945 | `find src/sse src/lib src/shared open-sse -type f -name '*.js' \| xargs wc -l` |
| **Route handlers** (`app/api/**/route.js`) | **174** | `find src/app/api -name 'route.js' \| wc -l` |
| Files under `src/app/api/` | 180 | `find src/app/api -type f \| wc -l` |
| Page files (`page.js`) | 28 | `find src/app -name 'page.js' \| wc -l` |
| Component files (`components/` dirs) | 115 | `find src -type d -name components -exec find {} -type f \; \| wc -l` |
| `src/shared/components/` files | 52 | `find src/shared/components -type f \| wc -l` |
| Installed deps | **743 MB**, 560 packages | `du -sh node_modules`; `npm install` output |
| `.js` files are 100% of source | 1,524 of 1,524 | `find ... \| sed 's/.*\.//' \| sort \| uniq -c` |

**Source is 100% JavaScript — zero `.ts`/`.tsx` files.** `package.json` declares
41 runtime deps + 6 dev + 3 optional.

---

## Install

| Metric | Value | Command |
|---|---|---|
| `npm install` wall time | **35.5 s** | `time npm install --no-audit --no-fund` |
| Packages added | 560 | install output |
| Warnings | 2 deprecations (`prebuild-install`, `eslint@9.39.5`) — no errors | install log |

---

## Runtime measurements — DEV server (`next dev`, Turbopack)

Started with `PORT=20129 NEXT_PUBLIC_BASE_URL=http://localhost:20129 DATA_DIR=/tmp/9r-data npm run dev`.

| Metric | Value | Command |
|---|---|---|
| TCP accept (port open) | 3.99 s | poll `curl http://localhost:20127/` until connect |
| **Cold start → first 200 on `/dashboard`** | **5.44 s** | poll `curl -w '%{http_code}'` until `200` |
| `/dashboard` body size | 33,309 bytes | `curl -s .../dashboard \| wc -c` |
| **Idle RSS (30 s quiet, whole tree)** | **730.2 MB** | `/tmp/9r-measure2.sh <pid>` (sum of `ps -o rss=`) |
| Idle RSS — parent `node` (npm/next CLI) | 71.5 MB | `ps -o rss= -p <pid>` |
| Idle RSS — `next-server` worker | 658.6 MB | `ps -o rss= -p <child>` |
| **RSS after 20 × `/dashboard`** | **794.8 MB** | sampler after loop |
| **RSS after 20 × `/v1/models`** | **851.7 MB** | sampler after loop |
| Latency `/dashboard` (20 req, p50) | **20.0 ms** | `curl -w '%{time_total}'` ×20, sorted |
| Latency `/dashboard` (20 req, mean) | 21.4 ms | `awk '{s+=$2}END{print s/NR}'` |
| Latency `/v1/models` (20 req, p50) | **69.9 ms** | same |
| Latency `/v1/models` (20 req, mean) | 80.4 ms | same |
| Response codes | 20/20 `200` on both endpoints | `awk '{print $1}' \| sort \| uniq -c` |
| Open FDs (tree) | **81** idle → 82 after load | `lsof -p <pid> \| wc -l`, summed |
| Threads (tree) | **39** (12 + 27) | `ps -M <pid> \| tail -n +2 \| wc -l` |
| VSZ (tree) | 1,011,549,552 KB ≈ 965 GB virtual | `ps -o vsz=` |

**Per-process tree (dev, idle):**

```
PROC 82108 rss_kb=73248  vsz_kb=499742448 threads=12 fds=19   (node → next CLI)
PROC 82114 rss_kb=674448 vsz_kb=511807104 threads=27 fds=62   (next-server)
TOTAL nprocs=2 rss_mb=730.2 threads=39 fds=81
```

**Process spawning:** dev mode spawns **1 extra node process** (a Turbopack
`pool_entry` worker) that appeared transiently during first compile, plus the
`next-server` child. Steady state is 2 processes: the `next` CLI wrapper and
`next-server`.

---

## Runtime measurements — PRODUCTION server (`next build` + `npm run start`)

This is the fair comparison point for a Rust rewrite.

| Metric | Value | Command |
|---|---|---|
| TCP accept | 0.68 s | poll until connect |
| **Cold start → first 200 on `/dashboard`** | **0.92 s** | poll `curl` until `200` |
| **Idle RSS (25 s, whole tree)** | **154.4 MB** | `/tmp/9r-measure2.sh <ppid>` |
| Idle RSS — parent `node` | 53.9 MB | `ps -o rss=` |
| Idle RSS — `next-server` | 100.5 MB | `ps -o rss=` |
| **RSS after 20 × `/dashboard`** | **159.3 MB** | sampler after loop |
| **RSS after 20 × `/v1/models`** | **198.8 MB** | sampler after loop |
| Latency `/dashboard` p50 | **2.1 ms** | `curl -w '%{time_total}'` ×20 |
| Latency `/dashboard` mean | 2.5 ms | `awk` mean |
| Latency `/v1/models` p50 | **65.4 ms** | same |
| Latency `/v1/models` mean | 67.1 ms | same |
| Response codes | 20/20 `200` on both | `uniq -c` |
| Open FDs (tree) | **49** (21 + 28), stable across load | `lsof \| wc -l` |
| Threads (tree) | **24** (12 + 12) | `ps -M` |

**Per-process tree (prod):**

```
PROC 82963 rss_kb=55168  vsz_kb=489280752 threads=12 fds=21   (node custom-server.js)
PROC 83019 rss_kb=102928 vsz_kb=499821168 threads=12 fds=28   (next-server)
TOTAL nprocs=2 rss_mb=154.4 threads=24 fds=49
```

**What it listens on:** `node *:20127 (LISTEN)` — IPv6 wildcard, all interfaces,
TCP port **20127**. Confirmed via `lsof -nP -iTCP:20127 -sTCP:LISTEN`.

**Extra node processes:** production runs **2 processes** — `node custom-server.js`
(the launcher, which also stamps peer-IP headers) and its `next-server` child.
No worker pool in prod. Dev adds a transient Turbopack pool worker during compile.

> **Port caveat:** `package.json` hardcodes `"dev": "next dev --port 20127"` and
> `"start": "node custom-server.js --port 20127"`. The task's `PORT=20129` env var
> is **ignored** by the `dev` script (CLI flag wins). All measurements therefore hit
> **port 20127**, which is what the app actually bound.

---

## Build measurements

`npm run build` (= `next build --webpack`) after `rm -rf .next`:

| Metric | Value | Command |
|---|---|---|
| **Build wall time** | **32.2 s** | `time npm run build` |
| Next's own compile step | 16.7 s | build log: `✓ Compiled successfully in 16.7s` |
| Static page generation | 375 ms, 151/151 pages, 11 workers | build log |
| **Peak RSS** | **2,862,383,104 B ≈ 2.67 GiB (2.86 GB)** | `/usr/bin/time -l npm run build` → `maximum resident set size` |
| Peak memory footprint (Apple `phys_footprint`) | 24,955,760 B ≈ 23.8 MB | `/usr/bin/time -l` → `peak memory footprint` |
| Build CPU time | 50.07 s user / 10.94 s sys | `/usr/bin/time -l` |
| **`.next` total output** | **924 MB** (after a dev run had also written into it) | `du -sh .next` |
| `.next` build-only components | server 18 MB + static 7.9 MB + standalone 88 MB + cache 556 MB | `du -sh .next/{server,static,standalone,cache}` |
| `.next/dev` (written by the dev run, not by build) | 247 MB | `du -sh .next/dev` |
| `.next` file count | 4,914 | `find .next -type f \| wc -l` |
| **Deployable standalone bundle** | **88 MB** | `du -sh .next/standalone` |

> The 924 MB figure is **not** a clean build output: the dev-server run happened
> in the same directory afterwards and added `.next/dev` (247 MB) plus a warm
> `.next/cache` (556 MB). The honest build-only artifacts are
> **server 18 MB + static 7.9 MB + standalone 88 MB ≈ 114 MB**, of which the
> **88 MB standalone** is what you would actually ship.

---

## Methodology notes (reproducible)

```bash
# 0. Environment
node --version; npm --version
sysctl -n machdep.cpu.brand_string; sysctl -n hw.ncpu; sysctl -n hw.memsize
sw_vers; uname -m

# 1. Clone
cd "/Volumes/The Vault/9router"
git clone --depth 1 https://github.com/decolua/9router.git baseline-9router

# 2. Static metrics (all exclude node_modules)
cd baseline-9router
du -sh --exclude=node_modules --exclude=.next .
find . -path ./node_modules -prune -o \
  \( -name '*.js' -o -name '*.jsx' -o -name '*.ts' -o -name '*.tsx' \) \
  -type f -print | xargs wc -l | tail -1
find src/app/api -name 'route.js' | wc -l
find src -type d -name components -exec find {} -type f \; | wc -l

# 3. Install
time npm install --no-audit --no-fund      # 35.5 s, 560 packages

# 4. Seed a throwaway data dir with login disabled, so /dashboard renders
#    (default settings have requireLogin:true → /dashboard 307s to /login)
mkdir -p /tmp/9r-data
# first boot creates the DB, then:
sqlite3 /tmp/9r-data/db/data.sqlite \
  "INSERT INTO settings(id,data) VALUES(1,'{\"requireLogin\":false,\"requireApiKey\":false}')
   ON CONFLICT(id) DO UPDATE SET data=excluded.data;"

# 5. Dev server
PORT=20129 NEXT_PUBLIC_BASE_URL=http://localhost:20129 DATA_DIR=/tmp/9r-data \
  npm run dev > /tmp/9r-dev.log 2>&1 &
# poll until 200:
until [ "$(curl -s -o /dev/null -w '%{http_code}' http://localhost:20127/dashboard)" = "200" ]; do sleep 0.2; done

# 6. RSS / threads / fds for the whole process tree
#    (script at /tmp/9r-measure2.sh — walks pgrep -P descendants)
NEXT_PID=$(pgrep -f "next dev" | head -1)
/tmp/9r-measure2.sh "$NEXT_PID"
# per-proc internals:
ps -o pid=,rss=,vsz=,pcpu= -p "$NEXT_PID"
ps -M "$NEXT_PID" | tail -n +2 | wc -l        # threads (macOS has no `ps -o thcount`)
lsof -p "$NEXT_PID" | wc -l                   # open fds

# 7. Load + latency (20 requests each)
for i in $(seq 1 20); do
  curl -s -o /dev/null -w '%{http_code} %{time_total}\n' http://localhost:20127/dashboard
done
for i in $(seq 1 20); do
  curl -s -o /dev/null -w '%{http_code} %{time_total}\n' http://localhost:20127/v1/models
done
# p50 = median of the sorted time_total column

# 8. Build
rm -rf .next
/usr/bin/time -l npm run build      # macOS: -l prints "maximum resident set size"
du -sh .next .next/standalone

# 9. Production server
PORT=20129 DATA_DIR=/tmp/9r-data npm run start &
# same polling + load loops as above

# 10. Cleanup (verified)
pkill -f "next dev"; pkill -f "next-server"; pkill -f "custom-server.js"
ps aux | grep -i 9router | grep -v grep     # → no matches
lsof -nP -iTCP:20127 -sTCP:LISTEN           # → empty
```

**Sampler logic:** RSS is the **sum of `ps -o rss=` over the process tree**
(root + all `pgrep -P` descendants), converted with `kb/1024`. On macOS `ps rss`
is resident bytes; shared pages (frameworks, dylibs) are counted once per process,
so tree sums slightly overstate true unique memory.

---

## Caveats — read before comparing to Rust

1. **`/dashboard` was measured with login disabled.** Default `requireLogin: true`
   makes `/dashboard` return **307 → `/login`**. My first pass measured that
   redirect (p50 19.7 ms, ~930 MB idle) — it never rendered the dashboard. I then
   seeded `requireLogin:false` in a throwaway `DATA_DIR` and re-measured. All
   dashboard numbers above are from the corrected run where `/dashboard` returns
   `200` with a 33 KB body. The redirect numbers are discarded.

2. **Dev vs prod are not comparable to each other.** `next dev` (Turbopack) keeps
   a module graph, HMR state and source maps in memory: **730 MB idle vs 154 MB
   prod — a 4.7× difference**. A Rust rewrite should be compared against the
   **production** column, not the dev column.

3. **`/v1/models` returns a 5,606-model catalog (~314 KB)** built from static
   provider constants plus DB reads — it is CPU/JSON-bound, not network-bound
   (no provider credentials were configured, so no upstream calls). Its ~65-70 ms
   is dominated by serializing that catalog, which a Rust rewrite would likely
   beat but not by the same ratio as page serving.

4. **JIT warmup is included in the first request only.** The first `/dashboard`
   hit in each server run compiles/loads modules (1,419 ms in dev log:
   `GET /dashboard 200 in 1419ms`). p50 over 20 requests excludes this; means are
   slightly skewed by it (dev dashboard mean 21.4 ms vs p50 20.0 ms).

5. **No provider connections configured.** The DB is empty apart from settings.
   A real deployment with provider credentials, usage history and request logs
   would have a larger RSS and slower queries. This baseline is the **floor**.

6. **External volume.** `/Volumes/The Vault` is a 1.9 TB external disk. Install
   (35 s), build (32 s) and cold start all include slower I/O than an internal SSD.
   Repeated runs on a warm page cache would be faster.

7. **Single machine, single run.** No repetition/variance study — one run per
   configuration. RSS figures are point samples after a fixed quiet period, not
   peak-traced. `ps rss` is instantaneous, so a GC cycle landing mid-sample shifts
   the number by tens of MB.

8. **macOS `ps` quirks.** `ps -o thcount` does not exist on macOS (the task
   suggested it); threads were counted with `ps -M <pid> | tail -n +2 | wc -l`
   and cross-checked with `top -l 1 -pid <pid> -stats pid,th` (12 vs 13 — the
   `ps -M` count includes the main thread slightly differently).

9. **`PORT=20129` is inert.** Both npm scripts hardcode `--port 20127`. The server
   bound 20127 in every run. If anything else on the machine holds 20127, the app
   would fail to bind.

10. **Build peak RSS (2.67 GB) is webpack's, not the server's.** `next build
    --webpack` with 11 static-generation workers. A Turbopack build
    (`build:bun` / `dev` path) would differ. This number describes the *build
    machine* requirement, not runtime.

11. **`.next` 924 MB is contaminated** by the subsequent dev run (see Build
    Measurements note). Use the 88 MB standalone figure for deployment size.

---

## Headline numbers

| Metric | Dev (`next dev`) | **Prod (`next build` + start)** |
|---|---|---|
| Idle RSS (whole tree) | 730.2 MB | **154.4 MB** |
| RSS after 20 × `/dashboard` | 794.8 MB | **159.3 MB** |
| RSS after 20 × `/v1/models` | 851.7 MB | **198.8 MB** |
| `/dashboard` p50 | 20.0 ms | **2.1 ms** |
| `/v1/models` p50 | 69.9 ms | **65.4 ms** |
| Cold start → first 200 | 5.44 s | **0.92 s** |
| Open FDs / threads | 81 / 39 | **49 / 24** |
| Build time | — | **32.2 s** |
| Build peak RSS | — | **2.67 GiB (2.86 GB)** |
| Deployable output | — | **88 MB** standalone |
| Repo size | **28 MB** (15.0 MB tracked, 7.6 MB `.git`) | |
| LOC | **241,074** (179,686 excl. tests) | |
| Route handlers | **174** | |
