# 9Router — Analisis Arsitektur Backend & Desain Rewrite Rust

> Basis analisis: `upstream/` @ commit `1fe586bb1cf35e1ed0cb2150a8ef7d1db040b21d` (2026-10-28), versi `0.5.112`.
> Semua sitasi `file:line` mengacu pada repo upstream, path relatif dari root `upstream/`.
> Klaim yang tidak bisa diverifikasi dari kode ditandai **UNVERIFIED**.

---

## 1. Ringkasan Eksekutif

9Router adalah gateway AI lokal berbasis **Next.js 16 (custom Node server)** dengan total ±176 K LOC JS (±95 K LOC backend: `open-sse/` 77 K, `src/lib`+`src/mitm` 21 K, `src/sse` 3,7 K, `src/app/api` 18,9 K; sisanya dashboard UI + CLI 8 K). Inti sebenarnya bukan Next: 99 % logika routing ada di paket internal `open-sse/` (executor per provider, translator format dengan pivot OpenAI, fallback multi-akun, token savers) yang dipanggil oleh route handler Next yang tipis. Persistensi = satu file SQLite (`DATA_DIR/db/data.sqlite`) dengan 8 tabel + KV store, driver berlapis (better-sqlite3 → node:sqlite → Bun → sql.js fallback WASM). Ada ~143 provider (147 file registry, 112 dengan model, ±1.253 model statis) dan 40+ executor khusus, beberapa memakai browser headless, protobuf, AWS event-stream, dan TLS-fingerprint klien. Titik berat resource: JSON re-serialisasi berulang di pipeline chat (≥4 pass JSON.stringify/parse per request non-trivial), buffering penuh SSE non-streaming (`response.text()`), akumulasi `accumulatedContent` untuk setiap stream, dan SQLite statement tanpa cache di `usageRepo`. Rewrite Rust yang realistis menargetkan idle RSS <25 MB, overhead per request <200 KB, dan cold start <50 ms — angka yang tidak mungkin dicapai stack Node/Next (Next standalone saja sudah puluhan MB).

---

## 2. Peta Modul

| Area | File kunci | LOC | Tanggung jawab |
|---|---|---|---|
| Entrypoint server | `custom-server.js` (177), `src/proxy.js` (73), `src/instrumentation.js` (14), `src/shared/services/bootstrap.js` (14) | ~280 | Wrap `http.createServer`, stamping IP real + peer-token, rewrite `/v1→/api/v1` via next.config, init app |
| App bootstrap | `src/shared/services/initializeApp.js` (~340) | 340 | Start MITM, tunnel, watchdog, network monitor, auto-ping quota, cleanup |
| Route API (LLM) | `src/app/api/v1/**/route.js` (25 route) | ~1.500 | Endpoint OpenAI/Claude/Gemini-compatible → delegasi ke handler `src/sse` |
| Route API (dashboard) | `src/app/api/**/route.js` (149 route) | ~17.400 | CRUD provider/key/combo/usage/CLI-tools/OAuth/tunnel/pxpipe |
| Chat pipeline | `src/sse/handlers/chat.js` (390), `open-sse/handlers/chatCore.js` (544) + `chatCore/*` (678) | ~1.600 | Parse body → auth → model resolve → combo/fallback → translate → saver → execute → stream |
| Executor provider | `open-sse/executors/` (43 file) | 21.534 | HTTP client per provider; `base.js` (192) + `default.js` (400) |
| Translator format | `open-sse/translator/` (24 file) | 11.724 | Pair-wise request/response format, pivot OpenAI; concern: thinking, toolCall, modality |
| Token savers (RTK dst.) | `open-sse/rtk/` (14 file) | 2.315 | RTK compress, headroom, pxpipe, caveman/ponytail prompt |
| Provider registry | `open-sse/providers/registry/` (147), `providers/index.js` (51), `schema.js` (120) | ~7.600 | Deklarasi provider/model/transport/OAuth; dibangun jadi `PROVIDERS`/`PROVIDER_MODELS` |
| Services | `open-sse/services/` (45 file) | 12.417 | combo fallback, accountFallback, usage, tokenRefresh, browserPool, dll. |
| DB layer | `src/lib/db/` (schema, driver, migrate, 11 repos, 4 adapters) | ~3.000 | SQLite, migrasi, repo pattern |
| Auth | `src/dashboardGuard.js` (288), `src/lib/auth/*` (~600), `src/sse/services/keyAccess.js` (199) | ~1.100 | JWT session, OIDC/SAML, API-key gate, per-key ACL |
| MITM sidecar | `src/mitm/` (14 file) | 3.400 | HTTPS MITM proxy :443 untuk Antigravity/Copilot/Kiro/Cursor, per-scope cert, DNS override |
| CLI + tray | `cli/` | 8.165 | CLI terminal, tray (systray2 / PowerShell NotifyIcon), updater |
| Tunnel/Headroom/pxpipe | `src/lib/tunnel/`, `src/lib/headroom/`, `src/lib/pxpipe/` | ~2.500 | Spawn cloudflared, headroom-proxy (Python), pxpipe (npm in-proc) |

---

## 3. Request Lifecycle — trace end-to-end satu chat completion (streaming)

Trace untuk `POST /v1/chat/completions` dengan body `{"model":"kr/claude-sonnet-4.5", ...}`:

1. **TCP/IP stamping** — `custom-server.js:44-67`: socket peer address dicantum ke header `x-9r-real-ip` + `x-9r-peer-token` (random per-process, `custom-server.js:15-17`); header XFF klien dihapus agar rate-limit memakai IP asli.
2. **Next rewrite** — `/v1/chat/completions` → `/api/v1/chat/completions` (rewrites di `next.config.mjs:65-88`, termasuk `/v1/v1/*`, `/codex/*`→responses, `/v1beta/*`).
3. **Middleware dashboardGuard** — `src/proxy.js:18` → `src/dashboardGuard.js:207-232`: prefix `/v1` masuk `PUBLIC_PREFIXES` (`dashboardGuard.js:46`); remote caller wajib API key valid (`canAccessPublicLlmApi` → `hasValidApiKey`, `dashboardGuard.js:164-169`), lokal lolos (`isLocalRequest`, `dashboardGuard.js:125-135`).
4. **Route handler** — `src/app/api/v1/chat/completions/route.js:29-33`: `POST` → `ensureInitialized()` (lazy `initTranslators`) → `handleChat(request)`.
5. **handleChat** — `src/sse/handlers/chat.js:38`:
   - parse body JSON (`chat.js:40-44`); strip marker konteks `[1m]` (`chat.js:65-67`, `open-sse/utils/modelMarkers.js`);
   - resolve session identity (`chat.js:70`, `open-sse/utils/sessionManager.js`);
   - cek `requireApiKey` → `isValidApiKey` (`chat.js:77-88`, lookup `apiKeys` tabel, `src/lib/db/repos/apiKeysRepo.js:84-88`);
   - **key ACL** — `enforceKeyAccess` (`chat.js:106-107`, `src/sse/services/keyAccess.js:69+`): kunci RESTRICTED hanya boleh combo/model dalam allow-list (resolusi identitas, bukan string);
   - bypass warmup/naming (`chat.js:110-111`);
   - deteksi kapabilitas (vision/pdf/search) `detectRequiredCapabilities` (`chat.js:113`, `open-sse/services/combo.js:133-160`);
   - **combo check** `getComboModels` (`chat.js:115`, `src/sse/services/model.js:85-93`) — nama tanpa `/` dicari di tabel `combos`. Jika combo → `handleComboChat` (`open-sse/services/combo.js:354+`, urutan model per strategy + peek-stream kosong, `emptyFailover.js:152`, deadline 45 s default `open-sse/config/runtimeConfig.js:61`).
6. **Model resolve (tunggal)** — `getModelInfo` (`chat.js:194`, `src/sse/services/model.js:60-99`): `parseModel` split `provider/model` (`open-sse/services/model.js:34-55`); alias → tabel `kv` scope `modelAliases`; cek provider-node kustom (prefix user) di `providerNodes`; `kr` = alias `kiro` (`open-sse/providers/registry/kiro.js:4`).
7. **Loop akun** — `handleSingleModelChat` (`src/sse/handlers/chat.js:279-374`):
   - `getProviderCredentials` (`src/sse/services/auth.js:28-224`): filter koneksi (aktif, tidak di-exclude, tidak `modelLock_<model>`, filter antigravity-quota), pilih via strategy `fill-first` (default) / `round-robin` sticky (`auth.js:146-190`, limit sticky default 3 `settingsRepo.js:21`), lalu resolve proxy per-connection;
   - `checkAndRefreshToken` (`src/sse/services/tokenRefresh.js:229-290`): refresh proaktif bila expiry < lead (default 5 m `open-sse/services/tokenRefresh.js:47`, antigravity/gemini lebih besar), persist ke DB;
   - `handleChatCore(...)` dengan seluruh flag saver dari settings (`chat.js:313-359`).
8. **chatCore** — `open-sse/handlers/chatCore.js:64`:
   - deteksi format sumber `detectFormat` (`open-sse/services/provider.js:33-109`) + override by endpoint (`chatCore.js:75`, `translator/formats.js:22-35`);
   - pilih transport multi-endpoint per model (`chatCore.js:83-96`); tentukan `targetFormat` (`useTransport?.format || modelTargetFormat`, `chatCore.js:97`);
   - **RTK pre-translate khusus Cursor** (`chatCore.js:131-134`);
   - `translateRequest` (`chatCore.js:217`, registry pair di `translator/index.js:29-36`; pivot via OpenAI `index.js:110-122`, rute langsung bila terdaftar `index.js:99-102`);
   - `stripContinuityFields`, dedup tools (`chatCore.js:226-234`, `utils/toolDeduper.js`);
   - **RTK post-translate** (`chatCore.js:282`), **Headroom** (`chatCore.js:286`), **Caveman/Ponytail/customPrompt** (`chatCore.js:303-311`), **PXPIPE** (`chatCore.js:315-324`);
   - `getExecutor(provider)` (`chatCore.js:337`) → `executor.execute` (`chatCore.js:396`; loop retry/fallback URL di `executors/base.js:100-150`).
9. **Executor** — `open-sse/executors/base.js:100+`: `buildUrl`/`buildHeaders`/`transformRequest`, fetch via `proxyFetch` (undici Agent/ProxyAgent, `open-sse/utils/proxyFetch.js:243-247`), kembali `{response, url, headers, responseFormat}`. 401/403 → `refreshWithRetry` + re-execute (`chatCore.js:455-470`).
10. **Response stream** — `chatCore.js:536-540`: `handleStreamingResponse` (`chatCore/handlers streamingHandler.js:59+`) membangun `createSSETransformStreamWithLogger(target→source)` (`open-sse/utils/stream.js:585+`) — per baris `data:`: `JSON.parse` → `translateResponse` → patch id/tool-call/usage → `JSON.stringify`; akumulasi `accumulatedContent`/`accumulatedThinking` (`stream.js:264-268,367-395`).
11. **Usage & detail** — `onStreamComplete` (`streamingHandler.js:123+`) → `saveUsageStats` (`chatCore/requestDetail.js:118-148`) → `saveRequestUsage` (`src/lib/db/repos/usageRepo.js:248-315`): INSERT `usageHistory` + upsert `usageDaily` + counter `_meta.totalRequestsLifetime` dalam 1 transaksi; `saveRequestDetail` buffered (`requestDetailsRepo.js:143-156`, batch 20/5 s, cap 1000 record default, 200 hard-code `requestDetailsRepo.js:6`).

---

## 4. Data Model

DB engine: SQLite. Path `DATA_DIR/db/data.sqlite` (`src/lib/db/paths.js:5-7`), `DATA_DIR` default `~/.9router` (`src/lib/dataDir.js:8-13`). Driver berlapis: better-sqlite3 (Node <24) → node:sqlite (Node ≥22.5) → Bun → sql.js WASM (`src/lib/db/driver.js:13-63`). PRAGMA (`src/lib/db/schema.js:4-11`): `journal_mode=WAL`, `synchronous=NORMAL`, `temp_store=MEMORY`, `mmap_size=30 MB`, `cache_size=64 MB` (`-64000`), `foreign_keys=ON`, `busy_timeout=5000`. Checkpoint WAL tiap 60 s (`adapters/betterSqliteAdapter.js:23-27`). Backup pra-migrasi + retensi 3 (`src/lib/db/backup.js:14,65-74`). Semua string binding dibersihkan dari NUL (`driver.js:70-91`).

Skema (`src/lib/db/schema.js:24-160`, `SCHEMA_VERSION=2`):

| Tabel | Kolom | Purpose | Growth |
|---|---|---|---|
| `_meta` | key PK, value | schemaVersion, `totalRequestsLifetime` counter | konstan (n kecil) |
| `settings` | id=1, data TEXT (JSON blob) | seluruh konfigurasi; **dibaca penuh + parse JSON di SETIAP request** (`settingsRepo.js:72-110`) | 1 baris |
| `providerConnections` | id PK, provider, authType, name, email, priority, isActive, data(JSON: apiKey/accessToken/refreshToken/providerSpecificData/modelLock_*), createdAt, updatedAt + 3 index | kredensial + status akun; `data` flat-dipecah ke kolom via repo (`connectionsRepo.js:7-8`) | ~#akun; **plaintext** (lihat §7) |
| `providerNodes` | id PK, type, name, data(JSON) + 1 index | node OpenAI/Anthropic-compatible kustom prefix | kecil |
| `proxyPools` | id PK, isActive, testStatus, data(JSON) + 2 index | pool proxy per-connection/rotate | kecil |
| `apiKeys` | id PK, key UNIQUE, name, machineId, isActive, createdAt, accessRestricted, accessAllow | kunci `/v1/*` + ACL per-key | kecil |
| `combos` | id PK, name UNIQUE, kind, models(JSON array), createdAt, updatedAt | definisi combo fallback | kecil |
| `kv` | (scope,key) PK, value(JSON) | generic KV: scope `modelAliases` (`aliasRepo.js:5`), `pricing` (`pricingRepo.js:5`), `gemini_thought_signatures` (`open-sse/services/thoughtSignatureStore.js:9`; cap 10 K persist / TTL 7 hari) | kecil-menengah |
| `usageHistory` | id AUTOINCREMENT, timestamp, provider, model, connectionId, apiKey, endpoint, promptTokens, completionTokens, cost, status, tokens(JSON), meta(JSON) + 4 index | log usage per request; **satu INSERT per request sukses**, tidak ada pruning otomatis pada tabel ini | **tumbuh tanpa batas** — perhatian #1 |
| `usageDaily` | dateKey PK, data(JSON agregat per hari) | roll-up per hari (byProvider/byModel/byAccount/byApiKey/byEndpoint) | 1/hari |
| `requestDetails` | id PK, timestamp, provider, model, connectionId, status, data(JSON payload penuh di-truncate 5 KiB) + 4 index | observability; buffer in-mem, flush batch 20/5 s, prune ke `maxRecords` (default 1000; hard-code 200 di `requestDetailsRepo.js:6` — kontradiksi kecil) | capped |

State non-DB: `global._pendingRequests` (usageRepo.js:20-31), ring buffer 50 entry (usageRepo.js:15,102-105), `consoleLogBuffer` 200 baris (`src/shared/constants/config.js:57-60`), session stores cap 1000/5000 (`open-sse/utils/sessionManager.js:57,91-92`), thought-signature mem cap 2000 (`thoughtSignatureStore.js:3-7`), combo rotation & sticky maps (`combo.js:112-114`), cache executor default per provider (`executors/index.js:95-97`).

---

## 5. API Surface

Auth: **(A)** = JWT cookie dashboard / lokal loopback / CLI token; **(B)** = API key `/v1` (Bearer / `x-api-key` / `x-goog-api-key` / `?key=`); **(C)** = localhost-only; **(—)** = publik.

### LLM / OpenAI-compatible (`PUBLIC_PREFIXES` dashboardGuard.js:46, auth B)

| Method | Path | Auth | Purpose / Notes |
|---|---|---|---|
| POST | `/v1/chat/completions` | B | Chat utama; `route.js` → `handleChat`; support OpenAI/Claude/Gemini/Responses body via deteksi |
| POST | `/v1/messages`, `/v1/messages/count_tokens` | B | Claude wire format; count_tokens = estimator char-count lokal |
| POST | `/v1/responses`, `/v1/responses/compact` | B | OpenAI Responses API (Codex CLI); rewrite `/responses`, `/codex/*` (next.config.mjs:76-82) |
| GET | `/v1/models`, `/v1/models/{...model}`, `/v1/models/info` | B | 681-LOC builder (`v1/models/route.js:321+`): union registry + koneksi aktif + combo + live-model fetchers per executor + disabled + key ACL |
| POST | `/v1/embeddings` | B | embeddingsCore via executor embedding |
| POST | `/v1/audio/speech` · `/v1/audio/transcriptions` · GET `/v1/audio/voices` | B | TTS/STT (`sse/handlers/tts.js`, `stt.js`) |
| POST | `/v1/images/generations` | B | imageGen core |
| POST | `/v1/videos/generations`, `/v1/videos/edits`, `/v1/videos/extensions` · GET `/v1/videos/{id}` | B | video generation |
| POST | `/v1/search`, `/v1/web/fetch` | B | web search/fetch via media providers (brave/tavily/searxng/…) |
| POST | `/v1/api/chat` | B | Ollama-compatible (`ollamaTransform.js`) |
| POST | `/v1/systemone` | B | endpoint decision System One (Jev) |
| GET | `/v1beta/models`, POST `/v1beta/models/{...path}` | B | Gemini-compatible; POST forward ke `generativelanguage.googleapis.com` |
| POST | `/v1/search` (alias `/api/v1/...`) | B | rewrite `/v1/v1/*` double-prefix (next.config.mjs:68-74) |

### Dashboard (prefix `/api`, deny-by-default dashboardGuard.js:235-241, auth A)

| Area | Endpoints (method) |
|---|---|
| Auth | `auth/login` POST, `logout` POST, `status` GET, `reset-password` POST, `oidc/{start,callback,test}` GET/POST, `saml/{start,acs,metadata,test}` GET/POST — login limiter 5-fail→lock 30 s..30 m (`src/lib/auth/loginLimiter.js:7-9`) |
| Settings | `settings` GET/PATCH; `settings/database` GET/POST (C); `settings/require-login` GET; `settings/proxy-test` POST |
| Keys | `keys` GET/POST; `keys/{id}` GET/PUT/DELETE — key format `sk-{machineId}-{keyId}-{crc8}` (`src/shared/utils/apiKey.js:31-37`) |
| Providers | `providers` GET/POST; `{id}` GET/PUT/DELETE; `{id}/test`, `test-models` POST; `{id}/models` GET; `{id}/overrides` GET/PUT; `validate`, `test-batch` POST; `client`, `suggested-models`, `kilo/free-models` GET; `web-login` GET/POST/DELETE |
| OAuth import | `oauth/{provider}/{action}` GET/POST generik + 15 endpoint khusus (cursor/zed/kiro/codex/grok-cli/xiaomi-mimo/gitlab/iflow bulk-import/auto-import) — beberapa spawn proxy login lokal (kiro/codex/xai/trae/windsurf/zed) |
| Provider nodes / pools | `provider-nodes` GET/POST, `{id}` PUT/DELETE, `validate` POST; `proxy-pools` GET/POST, `{id}` GET/PUT/DELETE, `{id}/test` POST, `{cloudflare,vercel,netlify,deno}-deploy` POST |
| Models | `models` GET/PUT; `alias` GET/PUT/DELETE; `availability` GET/POST (modelLock view); `disabled` GET/POST/DELETE; `custom` GET/POST/DELETE; `test` POST; `catalog-sync` GET/POST |
| Combos | `combos` GET/POST; `{id}` GET/PUT/DELETE; `presets` GET/POST |
| Usage | `usage/stats`, `history`, `logs`, `chart`, `providers`, `request-logs`, `request-details` GET; `stream` GET (SSE push live stats); `usage/{connectionId}` GET; `{connectionId}/claude-reset` POST; `codex-reset-credits` GET/POST |
| Ops | `health` GET; `init` GET; `version` GET; `version/{shutdown,update}` POST (always-protected); `shutdown` POST; `locale` POST; `pricing` GET/PATCH/DELETE; `tags` GET |
| Sidecar mgmt | `headroom/{start,stop,restart,status}` POST/GET, `extras` GET/POST/DELETE, `headroom/proxy/*` all-methods forward (loopback-strip credentials, `headroom/proxy/[...path]/route.js:44-49`); `pxpipe/{install,start,stop,restart,status,logs,stats,health}` |
| Tunnel | `tunnel/{enable,disable,status}` POST/GET; `tailscale-{install,enable,disable,check}` POST/GET (C) |
| CLI tools config | `cli-tools/*-settings` GET/POST/DELETE (22 tools), `all-statuses` GET, `antigravity-mitm` GET/POST/DELETE/PATCH + `alias` GET/PUT, `cowork-mcp-{registry,tools}` |
| MCP | `mcp/{plugin}/sse` GET, `mcp/{plugin}/message` POST — stdio↔SSE bridge spawn child (`src/lib/mcp/stdioSseBridge.js:1-14`) |
| Media | `media-providers/tts/{,deepgram,elevenlabs,inworld,minimax}/voices` GET |
| Translator debug | `translator/{translate,load,save,send}` POST/GET, `console-logs` GET/DELETE, `console-logs/stream` GET |

---

## 6. Provider Adapter Contract (untuk trait Rust)

Arsitektur adapter hibrida **deklarasi + kode**:

1. **Registry statis** (`open-sse/providers/registry/{id}.js`, 147 file) — pure data: `id`, `category` (apikey 89 / oauth 25 / freeTier 20 / webCookie 7 / free 5), `alias/aliases`, `display`, `transport{baseUrl(s), format, headers, auth{header,scheme}, forceStream, urlSuffix, quirks, retry{status:attempts}, usage{url}, regions, modelsFetcher, validateUrl, responsesUrl, transports[] multi-endpoint}`, `oauth{clientId, authorizeUrl, tokenUrl, deviceCodeUrl, refreshUrl, scope, redirectUri, fixedPort, codeChallengeMethod, refresh{encoding,scope}, refreshLeadMs, userInfoUrl}`, `media{serviceKinds, ttsConfig, sttConfig, embeddingConfig, imageConfig, searchViaChat, …}`, `models[]`, `features`, `thinkingConfig`, `passthroughModels`. Kontrak lengkap di `open-sse/providers/schema.js:6-37` + template `REGISTRY_TEMPLATE.js`. Build → 4 map global: `PROVIDERS`, `PROVIDER_MODELS`, `PROVIDER_OAUTH`, `PROVIDER_MEDIA` (`providers/index.js:31-51`).
2. **Executor runtime** — trait efektif (dari `executors/base.js`):
   - `provider: String`, `noAuth: bool`
   - `getBaseUrls() → [Url]` (fallback multi-host, `base.js:17-19`)
   - `buildUrl(model, stream, urlIndex, credentials) → Url` (`base.js:22-36`; prefix `openai-compatible-`/`anthropic-compatible-` baca baseUrl dari kredensial koneksi)
   - `buildHeaders(credentials, stream) → Headers` (`base.js:38-66`)
   - `transformRequest(model, body, stream, credentials) → Body` (hook, default identity `base.js:69-71`)
   - `refreshCredentials(credentials, log) → Creds|null` (hook OAuth, `base.js:77-79`)
   - `shouldRetry(status, urlIndex) → bool`; `needsRefresh(credentials) → bool`; opsiional `computeRetryDelay(response, attempt, delayMs) → ms|false`
   - `execute({model, body, stream, credentials, signal, proxyOptions, providerOverrides, …}) → {response, url, headers, transformedBody, responseFormat}` (loop retry+fallback `base.js:100-150`)
   - Default untuk semua provider tanpa executor: `DefaultExecutor` (chat-compat HTTP polos, `executors/index.js:95-97`).
3. **Usage handler** per provider (26 terdaftar, `open-sse/services/usage.js:40-80`) — ambil kuota sisa/reset dari API vendor.

**Adapter ganjil yang menuntut abstraksi melebihi "HTTP + JSON":**
- **kiro** (executor 1.200 LOC): AWS event-stream biner + refresh khusus + tool-call wrapper retry (`executors/kiro.js:36`).
- **cursor**: 1.459 LOC, protobuf/checksum (`utils/cursorProtobuf.js`, `cursorChecksum.js`), AgentService h2, transport multi-endpoint.
- **codex**: Responses wire, instruksi tertanam, refresh + retry-after panjang (`executors/codex.js`, `config/codexInstructions.js`).
- **antigravity**: envelope `body.request` + quota-cache live + Retry-After dinamis (`executors/antigravity.js`, `sse/services/antigravityQuota.js`).
- **bedrock/vertex**: SigV4 (`utils/awsSigv4.js`) + event-stream decode (`awsEventStream.js`); kredensial profile/SSO AWS.
- **grok-web & browser-pool providers** (chatgpt-web, muse-web, deepseek-web, perplexity-web, uc-web, veoaifree, gemini-web): butuh **browser headless** (playwright/obscura/cloakbrowser, `services/browserPool.js:1-29`) atau TLS-impersonation `wreq-js` chrome_146 (`services/grokTlsClient.js:1-29`).
- **minimax-code**: lease API signed.
- **claude OAuth**: cloaking tool-name suffix + signature thinking (`utils/claudeCloaking.js`, `claudeSignature.js`).

---

## 7. Auth & Secrets

- **Dashboard**: JWT HS256 via `jose`, secret dari `DATA_DIR/jwt-secret` (dibuat otomatis 0600) atau env `JWT_SECRET`, TTL 24 h (`src/lib/auth/dashboardSession.js:12-46`). Password bcrypt, default `"123456"`. Login limiter lockout progresif in-mem (`loginLimiter.js`). OIDC (`lib/auth/oidc.js`) & SAML (`@node-saml`) opsional. `requireLogin:false` menonaktifkan gate.
- **API key `/v1`**: format `sk-{machineId16}-{keyId6}-{crc8(HMAC machineId+keyId)}` (`src/shared/utils/apiKey.js:31-38`), disimpan **plaintext** di `apiKeys.key` (unique index), verifikasi = SELECT `isActive` (`apiKeysRepo.js:84-88`). ACL per-key via `accessRestricted/accessAllow` (eksekusi resolve-identity, `sse/services/keyAccess.js`).
- **Peer/CLI**: token `x-9r-cli-token` = HMAC machine-id (salt `9r-cli-auth`) (`dashboardGuard.js:11-22`); `x-9r-peer-token` random per proses (custom-server.js:15-17) membuktikan header IP internal.
- **Kredensial provider**: **plaintext** di kolom `providerConnections.data` (accessToken/refreshToken/apiKey, `connectionsRepo.js:7-8`). Tidak ada enkripsi at-rest untuk token. (Satu-satunya "encrypted" adalah `mitmSudoEncrypted` password sudo, `src/mitm/manager.js:214-224`.) **UNVERIFIED**: mekanisme `decryptPassword` (kemungkinan safeStorage/DPAPI-like) tidak diinspeksi detail.
- **OAuth refresh**: per provider (`open-sse/services/tokenRefresh.js`), lead 5 m default, per-provider override (`refreshLeadMs`), rotate-RT (OpenAI) dengan adoption snapshot DB terbaru (`src/sse/services/tokenRefresh.js:242-255`), background scheduler 5 m interval / 30 m lead (`src/sse/services/backgroundTokenRefresh.js:10-11,50-74`).

## 8. Quota & Usage Tracking

- Per-request: `saveUsageStats` → `saveRequestUsage` (`usageRepo.js:248-315`) — dedup dengan SELECT identik sebelum INSERT; cost = `calculateCostFromTokens` (`open-sse/providers/pricing.js:471-500`, cache-aware: cached/cache_creation dikurangi dari input penuh), sumber harga: `PROVIDER_PRICING > MODEL_PRICING > PATTERN_PRICING (glob)` + override user di KV `pricing`.
- Per-hari: `usageDaily` upsert agregat; lifetime `_meta.totalRequestsLifetime`.
- Reset window: `modelLock_<model>` di `providerConnections.data` dengan expiry; backoff eksponensial 2 s ×2^n ≤5 m level ≤15 (`open-sse/config/errorConfig.js:44-49`); aturan teks/status daftar (`errorConfig.js:56-84`); cap cooldown provider 30 m (`MAX_RATE_LIMIT_COOLDOWN_MS`, errorConfig.js:53); GitHub reset bulanan (`src/sse/services/auth.js:13-21`).
- Quota upstream: 26 usage-handler vendor (`usage.js:40-80`) dipanggil via `GET /api/usage/{connectionId}`; **quota auto-ping** menjaga window 5-jam tetap hangat — tick 60 s (`src/shared/services/quotaAutoPing.js:322`, config `src/shared/constants/config.js:66-70`).
- Observability: `requestDetails` (default OFF `enableObservability:false` settingsRepo.js:37; env `OBSERVABILITY_ENABLED=true` default-on `.env.example`), batch write-behind 20/5 s, JSON clamp 5 KiB, prune 1000.

## 9. RTK Token Saver (detail)

Pipeline tempat RTK berjalan: `open-sse/handlers/chatCore.js:282` (post-translate) atau `:139` (pre-translate khusus Cursor, karena translator Cursor melebur tool_result ke teks user). Opt-out per-request: header `x-9router-token-saver: off` (`runtimeConfig.js:73`, cek `chatCore.js:130`); toggle settings `rtkEnabled:true` default (`settingsRepo.js:42`).

Algoritma (`open-sse/rtk/index.js:17-90`):
- Target 5 shape: OpenAI `role:"tool"` (string/array), Claude `tool_result` (string/array), Responses `function_call_output`, Kiro `conversationState`; `is_error:true`/`status:"error"` **tidak** dikompres (trace dijaga).
- `compressText` (`index.js:108-128`): skip bila `< 500 B` atau `> 10 MiB` (`constants.js:2-3`); `autoDetectFilter` peeks 1.024 char pertama (`DETECT_WINDOW`, constants.js:5);
- Deteksi berurutan (`autodetect.js:26-58`): git-log → git-diff → git-status → build-output → grep (5 baris pertama `file:num:content`) → find (semua baris path-like ≥3) → tree (glyph box-drawing) → ls (header `total N` / ≥3 baris perm) → search-list (Cursor glob) → read-numbered (≥70 % baris `N\|`) → dedup-log (≥5 baris) → smart-truncate (≥250 baris, keep 120+60).
- Filter = port dari Rust rtk (`rtk-ai/rtk`), cap paritas eksplisit (grep 10/file, find 10/dir & 20 dir, status 10 file, dsb., constants.js:15-46). Safety: hasil kosong/lebih besar → kembalikan asli (`index.js:121-125`); semua dalam try/catch, gagal = fail-open.
- Klaim README: "save 20-40% input tokens", contoh 47 K→28 K (README.md:38,562). Tidak ada pengukuran otomatis di kode — hanya stat per-request (`formatRtkLog`, index.js:132-140). **Klaim agregat: UNVERIFIED.**

Saver lain di pipeline yang sama (semua fail-open): **Headroom** (proxy eksternal `/v1/compress`, timeout 3 s, `rtk/headroom.js:372-430`), **PXPIPE** (render PNG dari konteks Claude ≥25 K char, library in-proc, timeout 15 s, `rtk/pxpipe.js:40-61`), **Caveman/Ponytail** (injeksi system-prompt gaya singkat, `rtk/caveman.js:6-9`), **customPrompt**.

## 10. Format Translation & Streaming

- Enum format: `openai, openai-responses, claude, gemini, gemini-cli, vertex, codex, antigravity, kiro, cursor, ollama, commandcode` (`translator/formats.js:2-16`).
- Arsitektur: **registry pair** dengan pivot OpenAI — `translateRequest` (`translator/index.js:70-160`): pair langsung bila terdaftar (claude:kiro), jika tidak source→OpenAI→target. Pair terdaftar: request 15 (antigravity→openai, claude→{openai,kiro}, gemini/gemini-cli→openai, openai↔responses, openai→{claude,commandcode,cursor,gemini,gemini-cli(antigravity envelope),kiro,ollama,vertex}), response 15 mirror.
- Concern lintas-format: `thinkingUnified.js` (462 LOC — reasoning/thinking budget/effort normalisasi, capture pre-translate, apply post), `toolCall.js` (mint id, fix missing tool responses), `modality.js` (strip media tak didukung), `prefetch.js` (remote image→base64), `usage.js` (canonicalize), `reasoning.js` (alias lift reasoning_content).
- Streaming (`open-sse/utils/stream.js`, 615 LOC): per event SSE — parse JSON, `translateResponse` (chunk atau batch), patch tool-call id/usage/object, re-serialize; passthrough mode (`:176-296`) tetap parse+re-stringify bila ada patch. TTFT dicatat; `accumulatedContent`/`accumulatedThinking` di-string-concat **untuk seluruh respons** (`:264-268`); usage finish-chunk diestimasi bila upstream tak kirim (`:255-266`).
- Non-streaming yang dipaksa provider-streaming: `handleForcedSSEToJson` membaca **seluruh body SSE sebagai teks** lalu translate (`chatCore/sseToJsonHandler.js:304`); non-streaming biasa `response.json()` (`nonStreamingHandler.js:260`).
- Codex/Responses: SSE Responses diterjemahkan ke format klien per `CODEX_SOURCE_TO_TARGET` (`chatCore/streamingHandler.js:16-24`).
- Claude cloaking: tool client di-rename suffix saat OAuth (`sk-ant-oat`), dipulihkan saat stream (`translator/index.js:146-156`).

---

## 11. Resource Profile (hotspot → bukti → estimasi → mitigasi Rust)

| # | Hotspot | Evidence | Estimasi biaya | Mitigasi Rust |
|---|---|---|---|---|
| 1 | **JSON re-serialisasi berlapis per request** — body di-clone/spread ≥6× (chat.js:174,195; chatCore.js:113-116,217-222,254-256), `JSON.stringify` di translate+patch stream, `jsonBytes(body)` full-serialize untuk headroom diagnostics (`rtk/headroom.js:34-45,65-73`) | `chatCore.js`, `stream.js:184-296`, `headroom.js` | request 100 KB → ≥600 KB alokasi sementara; GC churn dominan di V8; ~2-5 ms CPU/req | `serde_json::Value` hanya bila perlu; typed struct per format + zero-copy `&str`; patch stream via `serde_json::mutate` pada event kecil; hindari clone pakai `Cow` |
| 2 | **Buffering penuh respons non-streaming & forced-SSE** | `sseToJsonHandler.js:304` `await providerResponse.text()`; `nonStreamingHandler.js:243,260`; combo peek menahan buffer s.d. konten terdeteksi (`emptyFailover.js:152-163`, deadline 45 s) | respons 1 MB → +2-4 MB RSS sesaat per request paralel; 10 paralel = puluhan MB | streaming incremental parser; peek combo via bounded buffer (first-N events) + tee channel |
| 3 | **Akumulasi string konten+thinking per stream** — `accumulatedContent += …` pada setiap delta (`stream.js:87-88,264-268,367-395`), dipakai untuk usage/log | stream 500 K char → ≥1 MB string + re-alloc O(n²) amorts | token-count dari usage upstream bila ada; akumulasi hanya hash/counter, simpan konten hanya jika observability ON |
| 4 | **`getSettings()` = SELECT + JSON.parse blob + merge defaults, tanpa cache** (`settingsRepo.js:72-110`) — dipanggil ≥3× per request chat (`chat.js:77,200,312`) plus di middleware guard & executor | settings blob bisa besar (capacityAdapter, providerStrategies…) | 3× parse per req; di V8 ~0,1-0,5 ms + ratusan KB alloc; konkuren menyulitkan SQLite | `Arc<RwLock<Settings>>` + watch invalidation; single parse on update |
| 5 | **Statement SQL tanpa prepare-cache di usageRepo** (betterSqliteAdapter punya `stmtCache` `adapters/betterSqliteAdapter.js:12-19`, tapi repos lain memanggil `db.run(sql)` mentah tiap kali, mis. `usageRepo.js:284`) + transaction per request usage | usageRepo.js:248-315 | parse SQL tiap insert; WAL fsync NORMAL per transaksi; dengan 10 rps = 10 tx/s disk | `rusqlite` prepared-statement cache otomatis; batching usage write (channel + task writer), `synchronous=NORMAL` sama |
| 6 | **`usageHistory` tumbuh tanpa pruning** (hanya `requestDetails` yang di-prune, `requestDetailsRepo.js:127-131`); index 4 kolom di tabel append-only | schema.js:112-125 | 10 rps → 864 K baris/hari; DB ratusan MB dalam minggu; chart `period=all` scan full (`usageRepo.js:712-733`) | retention job + partisi ring/`DELETE … LIMIT` berkala; atau pindah history ke file append (JSONL) + daily rollup saja |
| 7 | **Background timers**: token refresh 5 m (backgroundTokenRefresh.js:10), quota auto-ping 60 s (quotaAutoPing.js:322), watchdog tunnel + network monitor interval (initializeApp.js:246-284), model-catalog sync 24 h (`src/lib/modelCatalog/sync.js:14,264`), WAL checkpoint 60 s (betterSqliteAdapter.js:23), console-buffer flush 100 ms (`consoleLogBuffer.js:22-24`), stats-emit debounce | file:kolom samping | idle: event-loop wakeups konstan; network calls auto-ping bisa burst | satu scheduler tokio; interval sama tapi task kecil; auto-ping opt-in seperti upstream |
| 8 | **Global fetch patch + undici Agent per call path** (`proxyFetch.js:243-247`); pool proxy di-resolve per request (`auth.js:186`) | proxyFetch.js | koneksi TLS baru per request bila agent tak reused; latency +CPU handshake | `reqwest` Client reuse + connection pool; HTTP/2 multiplex ke cursor/antigravity |
| 9 | **In-memory stores unbounded-ish**: session stores 1000+5000+5000 entry (`sessionManager.js:57,91-92`), thought signature 2000 mem (`thoughtSignatureStore.js:3-7`), sticky combo map, executor default cache per provider (`executors/index.js:95-97`) | idem | puluhan MB pada beban tinggi multi-sesi | LRU ber-cap seragam + arena kecil; TTL sweep |
| 10 | **Next.js runtime itu sendiri** — standalone server, React SSR dashboard, 149 route, lazy import besar (playwright-core via `lazyRuntime.js`, wreq-js, @aws-sdk) | package.json, `open-sse/services/lazyRuntime.js` | baseline RSS puluhan MB sebelum request pertama; startup detik-an | proses tunggal Axum; dashboard jadi asset statis SPA yang memang `/api` kita |

Estimasi angka pada kolom "biaya" adalah penalaran dari kode (bukan benchmark). **UNVERIFIED** untuk nilai absolut.

---

## 12. Rust Rewrite — Mapping Desain

### Layout workspace

```
ninerouter/
├── crates/
│   ├── nr-server        # bin: axum app, router, middleware (IP stamping, auth, ACL), SSE
│   ├── nr-core          # pipeline chat: format detect → resolve → combo/fallback → savers → execute
│   ├── nr-translator    # format enum + pair translator (pivot Value) + concerns
│   ├── nr-providers     # registry builder (data-driven, macro/codegen dari registry JSON)
│   ├── nr-executors     # trait Executor + impls (default, oauth, kiro/eventstream, bedrock sigv4, cursor-protobuf…)
│   ├── nr-rtk           # token saver: autodetect + filter (port 1:1 dari rtk Rust — reuse!)
│   ├── nr-db            # rusqlite: migrasi, repo, prepared cache, batch writer
│   ├── nr-auth          # JWT (jose→jsonwebtoken), bcrypt, api-key, OIDC/SAML (saml via crate)
│   ├── nr-quota         # usage/cost/pricing, modelLock, auto-ping scheduler
│   └── nr-sidecar       # process mgmt: cloudflared, headroom(pxpipe) proxy, MITM helper, MCP stdio bridge
└── web/                 # dashboard SPA (tetap TS/React, disajikan statis oleh nr-server)
```

**Catatan penting**: RTK upstream adalah **port dari Rust** (`open-sse/rtk/*` menyebut `rtk/src/cmds/...` di komentar). Rewrite Rust harus langsung memakai crate rtk asli atau port balik — ini justru titik di mana Rust mengungguli JS secara native.

### Pilihan crate (satu-alasan)

| Kebutuhan | Crate | Alasan |
|---|---|---|
| HTTP server | **axum** | ekosistem tower middleware (auth, limit, trace) pas untuk 174 route |
| Async runtime | **tokio** | standar; interval/scheduler untuk background jobs |
| HTTP client | **reqwest** (+ `http2`) | connection pooling & proxy (HTTP/SOCKS) pengganti undici+proxyFetch; rustls |
| TLS | **rustls** (+ `rustls-native-certs`) | tanpa OpenSSL; kecil; — TLS-impersonation grok tetap perlu sidecar `wreq` |
| SSE streaming | **eventsource-stream** / parser manual + **futures** | transform per-event tanpa alokasi string penuh |
| SQLite | **rusqlite** (bundled) + **tokio-rusqlite** | prepared cache otomatis, WAL, migrasi user-version |
| Secrets | **keyring** + `rusqlite` | keychain OS untuk token at-rest (perbaikan atas upstream plaintext) — *keputusan pemilik, lihat §14* |
| Config/settings | **serde** + `ArcSwap<Settings>` | read lock-free per request, hot-reload |
| Serialization | **serde_json** (+ `simd-json` opsional) | kecepatan; preserve `serde_json::Value` untuk passthrough lossless |
| JWT/Auth | **jsonwebtoken**, **bcrypt**, **axum-oidc**/samael (SAML) | paritas fitur auth upstream |
| Telemetry | **tracing** + **tracing-subscriber** (fmt + SSE bridge ke dashboard console-log) | pengganti consoleLogBuffer ring |
| Rate limiting | **governor** | login limiter + per-key/IP limiter |
| Scheduling | **tokio::time** + **cron** | token refresh, auto-ping, catalog sync, checkpoint |
| CLI/tray | **clap** + **tray-icon** | pengganti cli/ + systray2 |
| Process mgmt | **tokio::process** | cloudflared/headroom/MCP bridge |

### Divergensi disengaja dari upstream

1. **Settings cache**: `ArcSwap` snapshot per request (upstream SELECT+parse 3× per request, `settingsRepo.js:72-110`).
2. **Usage batching**: writer task tunggal dengan channel bounded; INSERT batch 50 ms (upstream sinkron per request `usageRepo.js:280-315`).
3. **Retention usageHistory**: job prune harian (default 90 hari, configurable) — upstream tidak punya (`schema.js:112-125`).
4. **Stream accumulation**: hanya bila observability ON; usage dari upstream field atau counter delta.
5. **Combo peek**: buffer pertama ≤N event (mis. 8) untuk deteksi kosong, bukan tahan + tee seluruh stream (`emptyFailover.js:152`).
6. **Dashboard**: SPA statis + `/api` — tidak ada SSR runtime React di server Rust.
7. **TLS-impersonation & browser provider** tetap proses sidecar (rustls tidak bisa chrome_146): kelola via `nr-sidecar`, fail-open sama seperti upstream.

### Target budget (angka yang saya anggap tercapai & alasannya)

| Metrik | Target | Dasar |
|---|---|---|
| Idle RSS | **< 25 MB** (tanpa browser/sidecar aktif) | binary tokio+axum+rusqlite idle umumnya 8-15 MB; registry 143 provider & 1.253 model sebagai `static`/`LazyLock` ~1-3 MB; upstream Next standalone idenya puluhan MB (UNVERIFIED ukuran pasti) |
| Per-request overhead (puncak) | **< 200 KB** alokasi sementara untuk body 100 KB; **< 1 MB** transien untuk respons stream 1 MB | tanpa clone berlapis; parse per-event; arena per request |
| Latency tambahan (proxy overhead, excl. upstream) | **< 1 ms** p50, **< 5 ms** p99 pada body ≤256 KB | bandingkan: pipeline JS dengan 6× clone + 3× settings parse; Rust single-parse |
| Cold start → siap serving | **< 50 ms** (DB ada), **< 300 ms** (migrasi fresh) | axum boot µs-level; rusqlite open+migrate ms-level; kontras next start (detik-an) |
| Ukuran binary | **< 20 MB** (release, LTO, strip; tanpa dashboard asset) | dependensi terkontrol; tanpa V8. Dashboard statis ~5-15 MB terpisah |
| Conc. streams | 10 K koneksi SSE idle < **150 MB** total | 10-15 KB per koneksi (buffer ring kecil) vs Node yang menahan string akumulasi |

Angka ini komitmen desain, bukan hasil benchmark — harus divalidasi dengan criterion + heaptrack pada milestone pertama.

---

## 13. Parity Risks (Top 10, ranked)

1. **Semantik fallback/kombo yang tak tertulis** — peek-stream kosong 200-vs-konten, `requestScoped` vs `shouldFallback`, sticky session, smart-router System One. Ribuan jam tuning bug nyata (lihat komentar issue #3905, #4333, #4986, #4992). *Mitigasi*: port unit-test upstream (ada `__test__` export, `dashboardGuard.js:204`), golden-file SSE capture per provider, conformance suite diff JS vs Rust.
2. **40+ executor khusus** (kiro event-stream, cursor protobuf, antigravity quota, bedrock SigV4, minimax lease) — masing-masing protokol proprietary tanpa spesifikasi. *Mitigasi*: P0 hanya 10 executor teratas (openai/claude/gemini/codex/kiro/antigravity/vertex/azure/ollama/groq); sisanya tetap lewat mode "generic OpenAI-compat + registry override" sampai port manual.
3. **Translator pair matrix** (30 pair × request+response × thinking/toolcall quirks per provider `quirks{}`). *Mitigasi*: implement pivot OpenAI sebagai normal form tunggal + tabel quirk data-driven; suite payload fixture dari `docs/superpowers` + logs upstream.
4. **Browser & TLS-impersonation providers** (grok-web, chatgpt-web, muse-web, deepseek-web, perplexity-web, uc-web, veoaifree, gemini-web) — tidak mungkin murni Rust. *Mitigasi*: sidecar Node/wreq yang dikelola `nr-sidecar` (status P2), fail-open; jangan blok rilis.
5. **Format API key & DB kompatibilitas** — user punya `data.sqlite` + kunci `sk-{machineId}-...`; migrasi harus byte-compatible (skema `data` JSON, `modelLock_*` flat keys). *Mitigasi*: rusqlite buka DB yang sama; reader `data` JSON identik; test round-trip export/import (`exportDb/importDb`, localDb.js).
6. **Auth & security surface** — peer-token/loopback logic, OIDC/SAML, login limiter, ACL per-key resolve-identity. Satu regression = auth bypass. *Mitigasi*: port tabel `PUBLIC_API_PATHS/PREFIXES/ALWAYS_PROTECTED/LOCAL_ONLY` persis (`dashboardGuard.js:23-88`); integration test matrix path×auth.
7. **RTK filter parity** — harus byte-identik dengan versi JS (yang sendiri mengejar Rust rtk); beda satu cap = konteks LLM beda. *Mitigasi*: langsung pakai rtk crate asli; fuzz corpus dari output tool nyata; test diferensial JS↔Rust.
8. **Combos smart/fusion + capacity adapter** — System One router memanggil model eksternal; fusion panel; adapter vision/pdf. Perilaku probabilistik sulit dites deterministik. *Mitigasi*: mulai dengan `fallback`+`round-robin`+`auto-switch` (deterministik); smart/fusion di belakang feature flag hingga parity.
9. **Sidecar & lifecycle OS** — MITM :443 (cert root CA + sudo password), DNS override, cloudflared, tailscale, tray multi-OS, updater self-replace. *Mitigasi*: fase akhir; pertahankan helper Node upstream sebagai "legacy sidecar bundle" yang bisa dijalankan binary Rust.
10. **Ekosistem format klien long-tail** — ollama transform, count_tokens estimator, `/v1/models` 681-LOC union dengan 8 live fetcher, Gemini native forward, `v1/v1` double-prefix rewrite. *Mitigasi*: endpoint table-driven + fixture test; jangan "rapi-kan" rewrites.

## 14. Open Questions (perlu keputusan owner)

1. **Enkripsi kredensial at-rest**: upstream menyimpan token plaintext (`connectionsRepo.js:7-8`). Apakah rewrite boleh breaking (keychain/encrypt DB kolom) atau wajib tetap kompatibel dengan DB upstream?
2. **Dashboard**: pertahankan React SPA (disajikan statis) atau juga rewrite? (Rekomendasi: SPA tetap — 35 K LOC UI bukan target "backend Rust".)
3. **Provider web/browser**: apakah fitur P2 yang boleh tidak hadir di v1 Rust, atau hard requirement? (Menentukan apakah bundel Node sidecar perlu di-ship.)
4. **Retention `usageHistory`**: upstream tanpa pruning — berapa lama data harus disimpan? Default baru 90 hari OK?
5. **CLI & tray**: binary tunggal Rust (server+CLI+tray) atau tetap paket npm terpisah yang mem-spawn binary?
6. **Kompatibilitas SQLite file**: apakah user diharapkan downgrade (Rust→JS) tanpa migrasi balik? Menentukan seberapa konservatif skema.
7. **Cloud sync** (`CLOUD_URL` sync) — masuk scope rewrite atau tidak? (Tidak diinspeksi mendalam: **UNVERIFIED** implementasinya.)
8. **Angka budget §12** — apakah target RSS/latency di atas dianggap kontrak rilis atau aspirasi?

---

*Lampiran: repo upstream dibiarkan pristine; dokumen ini adalah satu-satunya artefak di `docs/` (bersama `02-PORTING-MATRIX.md`).*
