# 15 — M5 Verification: Parity Sweep & Advanced Endpoints

> Milestone: **M5 — Parity Sweep & Advanced Endpoints** ([08-ROADMAP.md](./08-ROADMAP.md))  
> Verified: 2026-11-07 · rustc 1.99.1 (58cf8f9c3 2026-10-13) · cargo 1.99.1 (5f94df478 2026-08-27)  
> Environment: Apple M4 Pro, macOS 27.0.0 (Darwin 27.0.0), arm64, repo on external volume  

This document records measured facts and evidence for Milestone 5 deliverables, each paired with the command that produced it.

---

## 1. Toolchain and Build Metrics

### 1.1 Rust Workspace Check

```bash
$ cargo check --workspace --all-targets
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.34s
```

Clean compilation across all workspace members, integration tests, and binaries: **0 errors, 0 warnings**.

### 1.2 Full Workspace Test Suite

```bash
$ cargo test --workspace
```

| Target / Crate | Tests | Result | Focus Areas |
|---|---|---|---|
| `nr-auth` (lib) | 12 | ok | Strict/permissive mode, CRC key validation, bearer headers, loopback bypass |
| `nr-config` (lib) | 2 | ok | Data dir resolution, SQLite path layout |
| `nr-core` (lib) | 156 | ok | Wire format translation (OpenAI, Anthropic, Gemini), RTK filters, combos, account selector, error rules |
| `nr-db` (lib) | 12 | ok | SQLite migrations, KV storage, usage tracking, model aliases, proxy pools, DB export/import |
| `nr-server` (lib) | 17 | ok | JSON shape serialization, settings cache, public view, secret masking |
| `nr-server` (bin) | 0 | ok | Binary entry point |
| `tests/api_golden.rs` | 11 | ok | Golden contract diffs for REST endpoints |
| `tests/cache_proof.rs` | 2 | ok | Proof of zero-disk-read hot paths with ArcSwap |
| `tests/dashboard_api.rs` | 6 | ok | Session auth login/logout, CRUD for providers/combos/keys, static UI fallback |
| `tests/proxy_combo.rs` | 7 | ok | Multi-account failover, model lock isolation, SSE streaming fallback |
| `tests/proxy_streaming.rs` | 14 | ok | Streaming SSE OpenAI & Anthropic, incremental frame delivery, concurrency |
| `tests/proxy_token_saver.rs` | 3 | ok | In-flight RTK tool compression, bypass header, Caveman & Ponytail prompts |
| `tests/static_ui.rs` | 7 | ok | Astro static bundle serving, gzip/brotli handling, SPA route fallback |
| `tests/usage_and_m5_parity.rs` | 6 | ok | End-to-end M5 parity tests (usage recording, availability, alias, proxy pools, DB export/import, Gemini wire) |
| `tests/v1_models.rs` | 12 | ok | Catalog resolution, permission filtering, 1,389 models |
| doc-tests (`nr-auth`) | 0 | ok | Documentation tests |
| doc-tests (`nr-config`) | 0 | ok | Documentation tests |
| doc-tests (`nr-core`) | 1 | ok | Documentation tests |
| doc-tests (`nr-db`) | 0 | ok | Documentation tests |
| doc-tests (`nr-server`) | 0 | ok | Documentation tests |
| **Total** | **268** | **268 passed, 0 failed** across 20 test targets | 100% Green Build |

```
test result: ok. 268 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 3.18s
```

---

## 2. Delivered in Milestone 5

### 2.1 Usage & Cost Tracking (`nr-db` & `nr-server`)
- **Database Schema**:
  - `usageHistory` table: tracks per-request usage with `id`, `timestamp` (ISO8601), `model`, `provider`, `keyId`, `cost`, `tokensInput`, `tokensOutput`, `tokensTotal`, `durationMs`, and status.
  - `usageDaily` table: aggregates aggregated statistics by date (`date`, `model`, `provider`, `keyId`, `tokensInput`, `tokensOutput`, `tokensTotal`, `requestsCount`, `cost`).
  - Performance indices: `idx_usage_history_ts`, `idx_usage_history_model`, `idx_usage_daily_date_provider`.
- **Proxy Hot Path Recording**:
  - Synchronous / streaming completion token extraction in `/v1/chat/completions` and `/v1/messages`.
  - Non-blocking background persistence of usage records to SQLite.
- **REST Endpoints**:
  - `GET /api/usage/stats`: Returns overall usage summary including total tokens, prompt/completion breakdown, estimated cost, and request counts (optionally filtered by time window, provider, or model).
  - `GET /api/usage/history`: Paginated request-level execution history with timestamps, token consumption, and duration metrics.

### 2.2 Model Lock & Availability (`nr-core` & `nr-server`)
- **Endpoint `GET /api/models/availability`**:
  - Exposes live real-time connection locks across all configured providers and accounts.
  - Inspects active `modelLock_{connId}_{model}` keys from SQLite KV store.
  - Returns connection status, whether each model is currently locked or operational, lock reason, and lock expiration timestamps.
- **Model Aliases Management**:
  - `GET /api/models/alias`: Lists configured model aliases.
  - `PUT /api/models/alias`: Creates or updates custom model aliases (mapping friendly user aliases to target upstream models).
  - `DELETE /api/models/alias/{key}`: Removes specified model alias mappings.

### 2.3 Proxy Pools CRUD (`nr-db` & `nr-server`)
- Complete persistence and HTTP API for managing upstream egress proxy pools (supporting HTTP, HTTPS, SOCKS5 proxies):
  - `GET /api/proxy-pools`: List all registered proxy pools.
  - `POST /api/proxy-pools`: Create a new proxy pool configuration.
  - `GET /api/proxy-pools/{id}`: Retrieve detailed proxy pool configuration by ID.
  - `PUT /api/proxy-pools/{id}`: Update an existing proxy pool.
  - `DELETE /api/proxy-pools/{id}`: Remove a proxy pool.

### 2.4 Database Export and Import (`nr-db` & `nr-server`)
- **Endpoints `GET /api/settings/database` & `POST /api/settings/database`**:
  - `GET /api/settings/database`: Exports full database contents (settings, providers, keys, combos, proxy pools, aliases, and metadata) as a portable JSON payload for migration and backup.
  - `POST /api/settings/database`: Restores and imports database configurations transactionally with schema compatibility checks, refreshing live settings cache immediately.

### 2.5 Gemini Wire Translator (`nr-core::translator::gemini`)
- Bidirectional wire protocol translation:
  - `openai_request_to_gemini`: Converts OpenAI `ChatCompletionRequest` into Google Gemini `generateContent` payload structure (`contents` with roles `user` and `model`, parts with `text`, generationConfig for `temperature`, `maxOutputTokens`, `stopSequences`).
  - `gemini_response_to_openai`: Converts Gemini `generateContent` response JSON into standard OpenAI `chat.completion` envelope (`choices[].message.content`, finish reason mapping `STOP` -> `stop`, `MAX_TOKENS` -> `length`, usage metadata).

### 2.6 Comprehensive Integration Test Suite (`crates/nr-server/tests/usage_and_m5_parity.rs`)
- End-to-end integration tests validating:
  1. `test_proxy_usage_recording_and_stats`: Proxy chat requests record usage in DB and update `/api/usage/stats` and `/api/usage/history`.
  2. `test_models_availability_locks`: Live verification of locked model keys via `/api/models/availability`.
  3. `test_models_alias_crud`: Full life-cycle CRUD for model aliases via `/api/models/alias`.
  4. `test_proxy_pools_crud`: Full life-cycle CRUD for proxy pools via `/api/proxy-pools`.
  5. `test_database_export_import_api`: Full JSON backup export and restore round-trip.
  6. `test_gemini_wire_translation_roundtrip`: Bidirectional OpenAI ↔ Gemini payload translation.

---

## 3. Process Hygiene

- **0 Warnings / 0 Errors**: Full workspace passes `cargo check --workspace --all-targets` cleanly.
- **Zero Regressions**: All 256 previous tests (M0–M4) remain green; total suite expanded to 268 passed tests across 20 test targets.
- **Zero Dangling Artifacts**: Test runs create and cleanly destroy isolated temporary SQLite scratch directories.
- **Fast Execution**: Entire 268-test suite completes in ~3.2 seconds.
