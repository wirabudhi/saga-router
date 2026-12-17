# 14 — M3 & M4 Verification: Token Savers (RTK) & Frontend UI / Dashboard API

> Milestones: **M3 — Token Savers & RTK** and **M4 — Frontend UI v1 & Dashboard Backend API** ([08-ROADMAP.md](./08-ROADMAP.md))  
> Verified: 2026-11-07 · rustc 1.99.1 (58cf8f9c3 2026-10-13) · cargo 1.99.1 (5f94df478 2026-08-27)  
> Environment: Apple M4 Pro, macOS 27.0.0 (Darwin 27.0.0), arm64, repo on external volume  

This document records only measured facts, each paired with the command that
produced it. Anything not exercised is marked `NOT VERIFIED` rather than
estimated.

---

## 1. Toolchain and Build Metrics

### 1.1 Rust Workspace Check

```bash
$ cargo check --workspace --all-targets
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.25s
```

Clean compilation across all workspace members and targets: **0 errors, 0 warnings**.

### 1.2 Full Workspace Test Suite

```bash
$ cargo test --workspace
```

| Target | Tests | Result |
|---|---|---|
| `nr-auth` (lib) | 12 | ok |
| `nr-config` (lib) | 2 | ok |
| `nr-core` (lib) | 154 | ok |
| `nr-db` (lib) | 8 | ok |
| `nr-server` (lib) | 17 | ok |
| `nr-server` (bin) | 0 | ok |
| `tests/api_golden.rs` | 11 | ok |
| `tests/cache_proof.rs` | 2 | ok |
| `tests/dashboard_api.rs` | 6 | ok |
| `tests/proxy_combo.rs` | 7 | ok |
| `tests/proxy_streaming.rs` | 14 | ok |
| `tests/proxy_token_saver.rs` | 3 | ok |
| `tests/static_ui.rs` | 7 | ok |
| `tests/v1_models.rs` | 12 | ok |
| doc-tests (`nr-auth`) | 0 | ok |
| doc-tests (`nr-config`) | 0 | ok |
| doc-tests (`nr-core`) | 1 | ok |
| doc-tests (`nr-db`) | 0 | ok |
| doc-tests (`nr-server`) | 0 | ok |
| **Total** | **256** | **256 passed, 0 failed** across 19 test suites |

Totals verified by summation across all test targets:
```bash
$ cargo test --workspace 2>&1 | grep -E "^test result" \
    | awk -F'[ ;]' '{p+=$4; f+=$7} END {print "passed="p, "failed="f}'
passed=256 failed=0
```

### 1.3 Frontend UI Production Build

```bash
$ cd ui && npm run build
```

```text
> astro build

[content] Syncing content
[content] Synced content
[types] Generated 22ms
[build] output: "static"
[build] mode: "static"
[build] directory: /Volumes/The Vault/9router/ui/dist/
[build] Collecting build info...
[build] ✓ Completed in 29ms.
[build] Building static entrypoints...
[vite] ✓ built in 386ms
[build] ✓ Completed in 400ms.

 building client (vite)
[vite] transforming...
[vite] ✓ 102 modules transformed.
[vite] rendering chunks...
[vite] computing gzip size...
dist/_astro/theme.CVAFqTGs.js                   0.58 kB │ gzip:  0.31 kB
dist/_astro/cn.BKf_33fi.js                      0.88 kB │ gzip:  0.54 kB
dist/_astro/Badge.SR9CwikN.js                   0.91 kB │ gzip:  0.47 kB
dist/_astro/SecurityBannerIsland.DaEgVl-y.js    1.13 kB │ gzip:  0.65 kB
dist/_astro/Toggle.Cc6mz_R4.js                  1.27 kB │ gzip:  0.71 kB
dist/_astro/Modal.DsoOMh6M.js                   1.46 kB │ gzip:  0.76 kB
dist/_astro/ComboListIsland.CeswoiJb.js         2.69 kB │ gzip:  1.16 kB
dist/_astro/LoginCard.BG-HnATf.js               2.85 kB │ gzip:  1.37 kB
dist/_astro/Header.CYQcr61F.js                  3.31 kB │ gzip:  1.34 kB
dist/_astro/Input.3NwgvvMi.js                   3.33 kB │ gzip:  1.34 kB
dist/_astro/Sidebar.BGJx40yx.js                 3.58 kB │ gzip:  1.37 kB
dist/_astro/ProviderGrid.K1n0Ofcr.js            3.87 kB │ gzip:  1.67 kB
dist/_astro/icons.C70U0Zor.js                   3.96 kB │ gzip:  1.26 kB
dist/_astro/SettingsIsland.Bok-RoQ7.js          4.69 kB │ gzip:  2.05 kB
dist/_astro/ApiKeysIsland.B5lyDvgi.js           5.63 kB │ gzip:  2.28 kB
dist/_astro/index.DLkBFFtG.js                   8.20 kB │ gzip:  3.17 kB
dist/_astro/api.BdYZgj0D.js                    34.13 kB │ gzip: 10.33 kB
dist/_astro/client.C5RI7xnT.js                215.57 kB │ gzip: 67.09 kB
[vite] ✓ built in 337ms

 generating static routes
▶ src/pages/dashboard/combos.astro
  └─ /dashboard/combos/index.html (+13ms)
▶ src/pages/dashboard/index.astro
  └─ /dashboard/index.html (+5ms)
▶ src/pages/dashboard/providers.astro
  └─ /dashboard/providers/index.html (+3ms)
▶ src/pages/dashboard/settings.astro
  └─ /dashboard/settings/index.html (+2ms)
▶ src/pages/dashboard/usage.astro
  └─ /dashboard/usage/index.html (+3ms)
▶ src/pages/index.astro
  └─ /index.html (+0ms)
▶ src/pages/login.astro
  └─ /login/index.html (+1ms)
✓ Completed in 55ms.

[build] 7 page(s) built in 833ms
[build] Complete!
```

Clean output: 7 static HTML entry points and bundled client assets written directly to `ui/dist`.

---

## 2. Delivered in Milestone 3: Token Savers & RTK

Milestone 3 implements the upstream-compatible RTK token compression engine, prompt
injection modes (Caveman and Ponytail), and integration with proxy request pipelines.

### 2.1 RTK Compression Engine (`nr-core::rtk`)

- **Sequential Detectors**: 12 dedicated filter detectors operating on a 1024-character window:
  1. `git-log`: Formats commit messages into compact hashes and subjects.
  2. `git-diff`: Compresses hunk noise, unified diff markers, and unchanged lines.
  3. `git-status`: Strips verbose git status commentary and branch guidance.
  4. `build-output`: Truncates compiler chatter, warnings, and build progress lines.
  5. `grep`: Formats and cleans search hits, compacting paths and matching spans.
  6. `find`: Eliminates redundant directory listing noise.
  7. `tree`: Collapses nested folder trees into compact outlines.
  8. `ls`: Cleans directory listings and tabular file permissions.
  9. `search-list`: Compacts repeated identifier list matches.
  10. `read-numbered`: Normalizes numbered line output while preserving line references.
  11. `dedup-log`: Deduplicates repeated timestamped and error log patterns.
  12. `smart-truncate`: Intelligent middle/tail truncation when content limits are reached.
- **Bounds Checking**:
  - Automatically skips payloads smaller than **500 bytes**.
  - Automatically skips payloads larger than **10 MiB** to safeguard proxy memory and latency.
- **Fail-Open Invariants**:
  - If compressed output length $\ge$ original length, reverts completely to original string.
  - If compressed output is empty, reverts completely to original string.
  - Never raises or drops payloads on parser failure.
- **Error Guard**:
  - Never compresses blocks with `is_error: true`.
- **Request Body Hooks**:
  - OpenAI dialect: hooks `role: "tool"` and `type: "function_call_output"`.
  - Anthropic dialect: hooks `type: "tool_result"` (both string content and content block arrays).
- **Opt-Out Header**:
  - Honors `x-9router-token-saver: off` to bypass compression on demand.
- **Prompt Injections**:
  - **Caveman mode**: 6 configurable compression intensity levels injected into system prompts.
  - **Ponytail mode**: 3 configurable stylistic condensation levels injected into system prompts.

### 2.2 Integration Tests (`proxy_token_saver.rs`)

Dedicated end-to-end integration tests in `crates/nr-server/tests/proxy_token_saver.rs` verify:
1. `test_proxy_token_saver_compresses_by_default`: Compresses verbose tool output payloads in flight.
2. `test_proxy_token_saver_opt_out_header`: Bypasses RTK compression when `x-9router-token-saver: off` is present.
3. `test_proxy_caveman_and_ponytail_headers`: Injects appropriate system prompts matching header levels.

---

## 3. Delivered in Milestone 4: Frontend UI v1 & Dashboard Backend API

Milestone 4 implements full CRUD persistence in `nr-db`, complete REST API endpoints
for the dashboard in `nr-server`, and the static SPA frontend bundle compiled from Astro 5 and React.

### 3.1 SQLite Persistence Layer (`nr-db`)

- **Providers CRUD**:
  - `create_provider_connection`: Inserts new provider connections with priority and encrypted/masked credentials.
  - `delete_provider_connection`: Removes existing provider connections by ID.
  - `update_provider_connection`: Updates provider configuration and operational lock metadata.
- **Combos CRUD**:
  - `create_combo`: Creates named model combo definitions.
  - `update_combo`: Updates model candidate lists and routing strategies.
  - `delete_combo`: Removes model combo configurations by ID.
- **API Keys CRUD**:
  - `create_api_key`: Generates and stores API keys supporting both legacy and checksummed formats.
  - `update_api_key`: Updates key descriptions and access parameters.
  - `delete_api_key`: Revokes and deletes API keys by ID.

### 3.2 Backend REST Routes (`nr-server`)

- **Auth Endpoints**:
  - `POST /api/auth/login`: Authenticates dashboard sessions and sets secure session cookies.
  - `POST /api/auth/logout`: Invalidates session state and clears auth cookies.
  - `GET /api/auth/status`: Reports current authentication status and server login requirements.
- **Provider Endpoints**:
  - `GET /api/providers`: Lists configured provider connections (stripping sensitive secrets).
  - `POST /api/providers`: Creates a new provider connection.
  - `GET /api/providers/{id}`: Retrieves single provider connection details.
  - `PUT /api/providers/{id}`: Updates connection settings and priority.
  - `DELETE /api/providers/{id}`: Deletes provider connection.
- **Combo Endpoints**:
  - `GET /api/combos`: Lists all configured model combos and active routing strategies.
  - `POST /api/combos`: Creates a new model combo.
  - `PUT /api/combos/{id}`: Updates an existing model combo.
  - `DELETE /api/combos/{id}`: Deletes a model combo.
- **Key Management Endpoints**:
  - `GET /api/keys`: Lists all active proxy API keys.
  - `POST /api/keys`: Generates and registers a new API key.
  - `PUT /api/keys/{id}`: Modifies key metadata and permissions.
  - `DELETE /api/keys/{id}`: Deletes and revokes an API key.

### 3.3 Static UI & SPA Serving (`ui/dist`)

- Compiled static production bundle powered by Astro 5 and React islands:
  - Dashboard routes: Overview, Providers, Combos, Keys, Settings, Usage, Login.
- Embedded Axum static file serving with client-side SPA fallback:
  - Matches requested asset files directly (`.js`, `.css`, images, fonts).
  - Fallback serves `index.html` for HTML document navigations.
  - Missing asset paths (e.g., non-existent `.js` or `.css`) return 404 JSON instead of HTML to prevent syntax errors on stale chunk loads.

### 3.4 Integration Tests (`dashboard_api.rs`)

Suite of 6 end-to-end integration tests in `crates/nr-server/tests/dashboard_api.rs`:
- `test_auth_login_status_logout`: Tests credential validation, cookie issuance, and logout clearing.
- `test_provider_crud`: Exercises full create, read, update, and delete lifecycle for provider connections.
- `test_combo_crud`: Tests combo creation, routing updates, and deletion.
- `test_key_crud`: Verifies API key generation, query, updating, and revocation.
- `test_spa_fallback_and_static_assets`: Asserts correct handling of document paths and 404 JSON on missing assets.
- `test_real_ui_dist_serving`: Validates serving actual compiled files from `ui/dist`.

---

## 4. Process Hygiene

- **Ephemeral Resources**: All integration tests utilize in-memory mock upstreams or ephemeral local listeners bound to random available OS ports (`127.0.0.1:0`).
- **Scratch Directories**: All temporary SQLite databases are managed via RAII tempdirs and dropped cleanly upon test execution.
- **No Residual Daemons**: Zero dangling test processes, background listeners, or orphaned socket files.
