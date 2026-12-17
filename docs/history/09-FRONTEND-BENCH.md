# 09 — Frontend Stack Benchmark

Three candidate frontend stacks, each built as the **same** minimal dashboard
shell and measured with the methodology from
[`04-BASELINE-METRICS.md`](./04-BASELINE-METRICS.md).

| | |
|---|---|
| **Harness** | `/Volumes/The Vault/9router/fe-bench/` |
| **Measured** | 2026-11-06 |
| **Verdict** | All three built ✅ · all three rendered ✅ · all three measured ✅ |

---

## What was built

One shell, implemented three times. Identical markup semantics and identical
design tokens (`docs/03-UI-INVENTORY.md` §5): sidebar **288 px**, header **56 px**,
one 100-row data table, one chart, one modal, login gate.

| Candidate | Stack | Build output | Served by |
|---|---|---|---|
| `astro-spa/` | Astro 5.18.2, `output:'static'`, one React 19.3.1 island, TanStack Query 5 + TanStack Table 8, Tailwind v4 | `dist/` | Rust axum static server |
| `next-optimized/` | Next.js 16.4.5 App Router, `output:'export'`, dynamic-imported chart, Tailwind v4 | `out/` | Rust axum static server |
| `rust-ui/` | **Leptos 0.7.8 CSR** → WASM via `trunk 0.22.1`, `wasm-bindgen`, hand-written CSS | `dist/` | Rust axum static server |

**Why `output:'export'` for Next.js:** the shell is fully client-side (the auth
gate is a cookie check, the data comes from `/api/data`). `output:'export'`
worked with no compromises — no server actions, no route handlers, no ISR. That
also makes it a fair fight: all three are static files behind the same server.

**Why Leptos, not Dioxus:** Leptos 0.7 CSR + trunk installed and built cleanly
first. Dioxus was not attempted once Leptos succeeded.

**All three are served by the same binary** — `fe-bench/static-server/`
(axum 0.8, `tower-http` compression, SPA fallback, `/api/data`). This is
deliberate: it isolates *framework* cost from *server* cost. See caveat 1.

### Auth gate (all three, verified)
No `session` cookie → client-side redirect to `/login`. Verified by driving
headless Chrome with no cookie (`--dump-dom` returned the login page) and with a
seeded cookie (dashboard rendered 100 rows).

### Screenshots
Captured with headless Chrome via CDP (Chrome was already installed — nothing new
was installed for this):

| Candidate | Shell | Modal open |
|---|---|---|
| Astro | `/tmp/astro.png` (92,120 B) | `/tmp/astro-modal.png` (92,832 B) |
| Next.js | `/tmp/next.png` (92,120 B) | `/tmp/next-modal.png` (92,832 B) |
| Leptos | `/tmp/wasm.png` (80,993 B) | `/tmp/wasm-modal.png` (83,650 B) |

All three render **100 table rows, 1 chart SVG, sidebar 288 px, header 56 px**.
Visually near-identical; the Leptos build has slightly different table cell
padding because it uses a hand-written CSS subset instead of Tailwind (see
caveat 4).

---

## Scorecard

**No `FAILED:` entries — all three candidates built, served, rendered and measured
successfully.** Every number below comes from a command that was run.

### Build

| Metric | Astro | Next.js | Leptos/WASM |
|---|---|---|---|
| **Build wall time** (clean) | **2.25 s** | 4.12 s | 19.37 s |
| **Peak RSS during build** | **422,576,128 B ≈ 403 MB** | 860,651,520 B ≈ 821 MB | 981,729,280 B ≈ 936 MB |
| Build user CPU | 2.17 s | 8.17 s | 52.33 s |
| Install size (`node_modules` / lock) | 209 MB, 274 pkgs | 400 MB, 36 pkgs | 181 crates in `Cargo.lock` |

### Shipped artifact

| Metric | Astro | Next.js | Leptos/WASM |
|---|---|---|---|
| **Deployed dir** (`dist/`/`out/`) | **356 KB** | 952 KB | **304 KB** |
| Raw bytes (js+css+html+wasm, excl. `data.json`) | 328,635 | 718,577 | **284,239** |
| — JS | 313,304 | 665,811 | **34,949** |
| — WASM | — | — | 243,310 |
| — CSS | 8,804 | 7,633 | **3,316** |
| — HTML | 6,527 | 45,133 | **2,664** |
| **Total gzip** | 101,282 | 217,470 | **100,905** |
| **Total brotli** | 88,041 | 187,803 | **85,125** |
| File count | 8 | 38 | **5** |

### First paint — measured in headless Chrome

| Metric | Astro | Next.js | Leptos/WASM |
|---|---|---|---|
| **Network requests** | 7 | 12 | **6** |
| **Total wire bytes** (brotli, incl. data) | 105,033 | 171,049 | **102,987** |
| JS on the wire | 97,482 | 163,101 | **7,300** |
| WASM on the wire | — | — | 90,660 |
| CSS on the wire | 2,889 | 2,654 | **1,555** |
| HTML on the wire | 2,078 | 2,710 | **888** |
| **Parser-blocking external scripts** | **0** | **1** (112,594 B raw) | **0** |
| Deferred / module scripts | 3 | 7 | 1 |
| Inline script bytes | 3,857 | 5,492 | **425** |
| `Page.loadEventFired` | **57 ms** | 62 ms | **55 ms** |
| **JS heap after render** | 3.38 MB | 4.71 MB | **0.84 MB** |
| DOM nodes | 1,590 | 1,608 | 1,593 |

### Runtime (whole serving process tree)

> **Read this before the table:** all three are served by the *same* Rust static
> binary, so the server-side numbers below measure the static server plus OS page
> cache, **not** the framework. Framework cost appears in the browser columns
> above. This is the honest framing — see caveat 1.

| Metric | Astro | Next.js | Leptos/WASM |
|---|---|---|---|
| **Cold start → first 200** | **0.074 s** | 0.072 s | **0.070 s** |
| TCP accept | 0.032 s | 0.033 s | 0.035 s |
| **Idle RSS** (25 s quiet) | 3.0 MB | 3.0 MB | 3.0 MB |
| RSS after 20 × shell page | 3.4 MB | 3.3 MB | 3.3 MB |
| RSS after 20 × `/api/data` | 3.4 MB | 3.4 MB | 3.4 MB |
| p50 shell page | **0.40 ms** | 0.51 ms | 0.46 ms |
| p95 shell page | **0.49 ms** | 0.72 ms | 0.51 ms |
| p50 `/api/data` | **0.35 ms** | 0.50 ms | 0.44 ms |
| p95 `/api/data` | **0.42 ms** | 1.17 ms | 0.57 ms |
| Threads (idle) | 13 | 13 | 13 |
| Open FDs (idle) | 11 | 11 | 11 |

Server-side p50 differences (0.40 vs 0.51 ms) track the **response body size**
(4,498 B vs 8,484 B HTML), not the framework — it is the same code path in the
same binary.

---

## Honest note per candidate — what this harness does NOT capture

- **Astro:** no SSR/on-demand rendering, no server islands, no view transitions, no
  content collections, no image optimization pipeline, no `<ClientRouter>`
  prefetching. One island only — real 9router has interactive tables across 23
  screens, and Astro's per-island JS cost **accumulates** rather than sharing a
  runtime. TanStack Query/Table here run at their cheapest (100 rows, no
  virtualization, no column resizing).
- **Next.js:** no server components doing real data fetching, no route handlers, no
  middleware, no streaming SSR, no `next/image`, no App Router prefetch cache. The
  663 KB of JS is with **one** dynamic-imported chart; real 9router ships Monaco,
  xyflow, recharts, dnd-kit — expect multiples of this. `output:'export'` also
  forgoes the standalone server entirely.
- **Leptos:** the 34,949 B of JS is wasm-bindgen glue only — all app logic is in
  the 243,310 B WASM. **No chart library** (hand-rolled SVG polyline), no table
  virtualization, no form validation, no i18n. Leptos's real win is that app logic
  compiles to WASM instead of shipping as JS, but a real app's WASM will grow far
  past 243 KB once routing, forms, charts and i18n land. Also: this build **skips
  `wasm-opt`** (see caveat 2), so the WASM is larger than a tuned release would be.

---

## Weighted verdict

### Resource use

**Winner: Leptos/WASM**, narrowly over Astro.

| Dimension | Winner | Margin |
|---|---|---|
| Shipped bytes (brotli) | Leptos 85 KB | vs Astro 88 KB (**−3.3 %**), vs Next 188 KB (**−55 %**) |
| JS executed on first paint | Leptos 7.3 KB | vs Astro 97.5 KB (**13× less**), vs Next 163 KB (**22× less**) |
| Browser JS heap | Leptos 0.84 MB | vs Astro 3.38 MB (**4× less**), vs Next 4.71 MB (**5.6× less**) |
| Network requests | Leptos 6 | vs Astro 7, vs Next 12 |
| Build time | **Astro 2.25 s** | vs Next 4.12 s, vs Leptos 19.37 s |
| Build peak RSS | **Astro 403 MB** | vs Next 821 MB, vs Leptos 936 MB |

Leptos wins on *what the user downloads and executes*, but loses badly on *build
cost* (19.4 s / 936 MB vs Astro's 2.3 s / 403 MB — **8.6× slower**, **2.3× more
memory**). Astro wins on developer-loop speed and is within 3 % on wire bytes.

### Porting effort

**Winner: Next.js**, then Astro, then Leptos — by a wide margin.

This is not close, and it is the decisive factor. The existing 9router UI is
**92,683 LOC of React/JS in `src/`**, with 115 component files and dependencies on
Monaco, xyflow, recharts, dnd-kit and TanStack. Concretely:

| Stack | Porting reality |
|---|---|
| **Next.js** | **Near-zero rewrite.** The existing components *are* React/Next. `output:'export'` may not fit the full app (it needs route handlers), but the component code transfers verbatim. Porting effort ≈ 0 for UI. |
| **Astro** | Moderate. React components can be reused as islands, but the app shell becomes Astro pages and cross-island state needs re-plumbing. TanStack Query/Table survive. Estimate: weeks, not months. |
| **Leptos** | **Full rewrite of all 23 screens.** Every component, every table, every chart, every modal, every form — in Rust. No Monaco binding, no recharts, no dnd-kit. The Rust ecosystem has no equivalent for most of these. Estimate: months. |

### Recommended pick

**Astro 5 + React islands, served as static files by the Rust backend.**

The reasoning, stated plainly: **Leptos wins the benchmark and loses the
project.** It delivers 13× less JS on first paint, but that 13× is bought by
rewriting 92,683 LOC of working React into Rust — and the Rust ecosystem cannot
supply Monaco, xyflow, recharts or dnd-kit, so several screens would need
from-scratch widget implementations. The measured saving is ~13 KB of brotli and
~2.5 MB of browser heap per session; the cost is months of rewrite and a permanent
maintenance burden in a language the existing UI codebase is not written in.

Astro captures most of the *achievable* win at a fraction of the cost:

- **88 KB brotli vs Next's 188 KB** — a **53 % reduction** in shipped bytes, for
  free, by not shipping a client router and framework runtime.
- **0 parser-blocking scripts** vs Next's one 112 KB blocking chunk.
- **3.38 MB vs 4.71 MB** browser heap.
- **2.25 s builds** — the fastest of the three, so the developer loop stays fast.
- React components port **as islands**, so TanStack Table/Query and any component
  that matters can be lifted rather than rewritten.

**The tradeoff, stated plainly:** Astro gives up a client-side router. Multi-screen
navigation either becomes MPA page loads (fast, but full document navigations) or
needs `<ClientRouter>` / an island-hosted router, which erodes some of the byte
advantage. It also fragments state across islands — the app shell needs deliberate
design (a single persistent island for shared state, or nanostores) where Next.js
would just use context. If the team decides those costs are unacceptable, **stay
on Next.js and accept 188 KB** — that is still far better than the current
upstream, and it is a zero-rewrite path.

**Do not pick Leptos** unless the project's goal is explicitly "the UI must be
Rust," in which case budget months and accept that chart/editor/drag-drop widgets
must be rebuilt.

### Where the numbers actually land

| | Current upstream | Next (export) | **Astro (recommended)** | Leptos |
|---|---|---|---|---|
| Shipped bytes (brotli) | 88 MB `.next` standalone | 188 KB | **88 KB** | 85 KB |
| JS on first paint | ~163 KB+ | 163 KB | **97 KB** | **7 KB** |
| Browser heap | 4.7 MB | 4.7 MB | **3.4 MB** | 0.84 MB |
| Build time | 32.2 s | 4.1 s | **2.3 s** | 19.4 s |
| Porting effort | — | **none** | weeks | **months** |

---

## Reproducibility

### Versions

| Tool | Version | Command |
|---|---|---|
| Node | v22.22.3 | `node --version` |
| npm | 10.9.8 | `npm --version` |
| Astro | 5.18.2 | `node -e "require('./astro-spa/node_modules/astro/package.json').version"` |
| Next.js | 16.4.5 | same, `next` |
| React | 19.3.1 | same, `react` |
| Leptos | 0.7.8 | `grep -A1 '^name = "leptos"' rust-ui/Cargo.lock` |
| rustc | 1.99.1 | `rustc -V` |
| trunk | 0.22.1 | `trunk --version` |
| Chrome | system install | `/Applications/Google Chrome.app` |

### Commands

```bash
# ---------- builds (clean, timed) ----------
cd "/Volumes/The Vault/9router/fe-bench/astro-spa"
rm -rf dist .astro
/usr/bin/time -l npm run build            # 2.25 s, 422,576,128 B peak RSS

cd ../next-optimized
rm -rf out .next
/usr/bin/time -l npm run build            # 4.12 s, 860,651,520 B peak RSS

cd ../rust-ui
rm -rf dist target/wasm32-unknown-unknown
. "$HOME/.cargo/env"; export PATH="$HOME/.cargo/bin:$PATH"
/usr/bin/time -l trunk build --release    # 19.37 s, 981,729,280 B peak RSS

# ---------- static server ----------
cd "/Volumes/The Vault/9router/fe-bench/static-server"
cargo build --release
SERVE_DIR=../astro-spa/dist PORT=20141 ./target/release/static-server &

# ---------- runtime (per candidate) ----------
/tmp/fe-measure.sh astro astro-spa/dist 20141 /dashboard/
/tmp/fe-measure.sh next  next-optimized/out 20142 /dashboard/
/tmp/fe-measure.sh wasm  rust-ui/dist 20143 /dashboard

# ---------- first paint + screenshots (headless Chrome via CDP) ----------
node /tmp/cdp-measure.mjs http://127.0.0.1:20141/dashboard/ astro
node /tmp/cdp-measure.mjs http://127.0.0.1:20142/dashboard/ next
node /tmp/cdp-measure.mjs http://127.0.0.1:20143/dashboard  wasm

# ---------- compression ----------
gzip -9 -c FILE | wc -c
brotli -q 11 -c FILE | wc -c
```

### Measurement scripts

| Script | Purpose |
|---|---|
| `/tmp/fe-measure.sh` | cold start, idle RSS/threads/fds, 20× page + 20× `/api/data` latency |
| `/tmp/cdp-measure.mjs` | Chrome DevTools Protocol: network requests, true transfer sizes (`Network.loadingFinished`), JS heap, DOM assertions, screenshots |

**Why CDP rather than `curl` for first paint:** `curl` measures one request and
cannot see what a browser actually fetches. CDP gives the real request set, the
real compressed transfer sizes, and the post-render heap. Note that
`Network.responseReceived.encodedDataLength` is **header-only** — the first pass
reported 175 B for an 89 KB file. The script was corrected to read
`Network.loadingFinished.encodedDataLength`, which is the true body size. All
wire-byte figures above come from the corrected path.

---

## Caveats

1. **Server RSS is identical across all three because the server is identical.**
   All three candidates are static bundles served by one Rust axum binary, so
   3.0 MB idle / 3.4 MB after load says nothing about the framework. This is
   intentional — it isolates framework cost to the browser, where it actually
   lives for a static SPA. A framework that requires its own Node server
   (e.g. Next.js **without** `export`) would add 150–200 MB, per
   `04-BASELINE-METRICS.md`.

2. **The Leptos build skips `wasm-opt`.** Trunk 0.22.1's bundled `wasm-opt` 131
   rejects the module (`bulk memory operations require
   --enable-bulk-memory-opt`), so the build uses `data-wasm-opt="0"`. The
   243,310 B WASM is therefore **unoptimized** — a tuned build would be smaller,
   plausibly 150–190 KB. This makes Leptos look *worse* on bytes than it would in
   production, and I have not extrapolated a number for it.

3. **`strip = true` on the WASM crate triggers a wasm-bindgen warning** that it
   cannot detect enabled features (the `target_features` custom section is
   stripped). The build succeeds and runs correctly, but this is a real
   configuration smell worth fixing in a production Leptos setup.

4. **The Leptos candidate uses a hand-written CSS subset, not Tailwind.** Tailwind
   v4 has no first-class WASM story, so `styles.css` for `rust-ui` is ~94 lines of
   hand-written utilities plus the same design tokens. This is why its CSS is
   3,316 B vs Astro's 8,804 B — it is **not** a like-for-like CSS comparison. It
   also means a real Leptos port would need a CSS strategy (Tailwind CLI, or a
   Rust CSS framework) that this harness does not measure.

5. **Charts are hand-rolled SVG polylines in all three.** No recharts, no Chart.js,
   no ECharts. A real dashboard's chart library is a large chunk (recharts alone is
   ~100 KB gzipped) and would dominate the JS numbers. The Next.js build's single
   dynamic import is for a 1.4 KB Sparkline, so **the dynamic-import optimization
   is barely exercised**.

6. **One screen, 100 rows, no virtualization.** Real 9router has 23 screens and
   tables that can hold thousands of rows. TanStack Table without virtualization
   at 100 rows is cheap; at 5,000 rows it is not. This harness understates table
   cost for Astro and Next.js equally.

7. **Single run, warm caches, external volume.** No repetition or variance study.
   Build times include reading from `/Volumes/The Vault` (external disk). The
   second and third builds in a session benefit from a warm OS page cache;
   reported times are from `rm -rf` clean builds run back-to-back.

8. **`loadEventFired` is not LCP.** It measures the load event, not largest
   contentful paint or time-to-interactive. All three are 55–62 ms because the
   payloads are small; this would not separate them at realistic payload sizes.

9. **Auth is a cookie check, not real auth.** The gate proves the redirect works
   and that the shell is behind it. There is no JWT validation, no session
   expiry, no CSRF protection — none of which any candidate's runtime cost here
   reflects.

10. **`favicon.ico` is fetched and 404s** in all three (132 B error response). It is
    counted in request totals; negligible but it means the true first-paint request
    count is one lower for each.
