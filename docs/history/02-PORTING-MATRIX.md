# 9Router → Rust: Porting Matrix

> Kolom: `capability | upstream evidence (file:line) | rust target module | priority | effort`
> Prioritas: **P0** = blok parity minimum rilis pertama; **P1** = lengkap tapi bisa menyusul; **P2** = long-tail/ops.
> Effort: **S** < 3 hari · **M** 1-3 minggu · **L** > 3 minggu (asumsi 1 dev senior penuh-waktu).
> Basis: commit `1fe586bb` (v0.5.112). Semua path relatif `upstream/`.

## A. Proses & Entrypoint

| Capability | Upstream evidence | Rust target module | Prio | Effort |
|---|---|---|---|---|
| Custom HTTP server + real-IP stamping (strip XFF, peer token) | custom-server.js:15-17,44-67 | nr-server (tower layer) | P0 | S |
| Rewrites `/v1→/api/v1`, `/codex/*`, `/responses`, `/v1beta`, `/v1/v1` | next.config.mjs:65-88 | nr-server router alias | P0 | S |
| h2c upgrade downgrade (JBR 25) | custom-server.js:76-113 | nr-server (axum http1; h2c opsional) | P2 | S |
| App bootstrap (MITM/tunnel/watchdog/netmon/autoping start) | src/shared/services/initializeApp.js:~340; bootstrap.js:7-14 | nr-server::boot | P0 | M |
| Console log ring buffer → dashboard SSE | src/lib/consoleLogBuffer.js:7-24; shared/constants/config.js:57-60 | tracing + SSE endpoint | P1 | S |
| Instrumentation (catalog source install + sync start) | src/instrumentation.js:2-13 | nr-server::boot | P1 | S |
| Docker/Standalone packaging | Dockerfile; package.json:12-14 | Cargo release + distroless | P1 | S |
| Self-updater + shutdown handshake | src/lib/appUpdater.js:1-2; shared/constants/config.js:14-32; api/version/update | nr-sidecar | P2 | M |
| CLI (terminal UI) + tray multi-OS | cli/cli.js (888); cli/src/cli/tray/*; cli/hooks/trayRuntime.js:1-22 | clap + tray-icon | P2 | L |

## B. HTTP API — LLM surface

| Capability | Upstream evidence | Rust target module | Prio | Effort |
|---|---|---|---|---|
| POST /v1/chat/completions (multi-format detect) | src/app/api/v1/chat/completions/route.js:29-33; src/sse/handlers/chat.js:38 | nr-core::chat | P0 | M |
| POST /v1/messages (Claude) | src/app/api/v1/messages/route.js:6-10 | nr-core | P0 | S |
| POST /v1/messages/count_tokens (estimator) | src/app/api/v1/messages/count_tokens/route.js:15-33 | nr-core | P1 | S |
| POST /v1/responses (+ /codex/*, /responses rewrites) | src/app/api/v1/responses/route.js:5-11; next.config.mjs:76-82 | nr-core | P0 | M |
| POST /v1/responses/compact | src/app/api/v1/responses/compact/route.js | nr-core | P2 | S |
| GET /v1/models (union registry+conn+combo+live+ACL, 681 LOC) | src/app/api/v1/models/route.js:321-649 | nr-core::model_list | P0 | M |
| GET /v1/models/{...model}, /v1/models/info | src/app/api/v1/models/[...model]/route.js; info/route.js:1-30 | nr-core | P1 | S |
| POST /v1/embeddings | src/app/api/v1/embeddings/route.js:13-16; open-sse/handlers/embeddingsCore.js:79-100 | nr-core::media | P1 | S |
| POST /v1/audio/speech (TTS), /transcriptions (STT), GET /voices | src/app/api/v1/audio/speech/route.js:13-16; sse/handlers/tts.js, stt.js | nr-core::media | P1 | M |
| POST /v1/images/generations | src/app/api/v1/images/generations/route.js; open-sse/handlers/imageGenerationCore.js:125 | nr-core::media | P1 | S |
| POST /v1/videos/* (gen/edit/extension), GET /{id} | src/app/api/v1/videos/*; sse/handlers/videoGeneration.js (266) | nr-core::media | P2 | M |
| POST /v1/search, /v1/web/fetch | src/app/api/v1/search/route.js:17; sse/handlers/search.js, fetch.js (578) | nr-core::web | P1 | M |
| POST /v1/api/chat (Ollama-compat) | src/app/api/v1/api/chat/route.js:5-30; utils/ollamaTransform.js | nr-core | P2 | S |
| POST /v1/systemone | src/app/api/v1/systemone/route.js:13-16; sse/handlers/systemone.js | nr-core::smart | P2 | S |
| GET /v1beta/models + POST native forward (anti path-traversal) | src/app/api/v1beta/models/route.js; [..path]/route.js:12-15 | nr-core | P1 | S |
| CORS preflight semua endpoint | route.js OPTIONS handler (pattern sama semua) | tower CORS | P0 | S |
| Client max body 128 MB | next.config.mjs:10,42 | axum body limit | P0 | S |

## C. Pipeline inti (routing & orkestrasi)

| Capability | Upstream evidence | Rust target module | Prio | Effort |
|---|---|---|---|---|
| Format detect by body + by endpoint | open-sse/services/provider.js:33-109; translator/formats.js:22-35 | nr-translator::detect | P0 | M |
| Model parse `provider/model` + alias resolve | open-sse/services/model.js:34-55; src/sse/services/model.js:21-99 | nr-core::resolve | P0 | S |
| Context marker `[1m]` strip | src/sse/handlers/chat.js:65-67; utils/modelMarkers.js | nr-core | P1 | S |
| Provider-node custom prefix (openai/anthropic/embedding) | src/sse/services/model.js:47-66; lib/db/repos/nodesRepo.js | nr-core | P1 | S |
| Combo detection + strategies fallback/round-robin/sticky/smart/fusion | src/sse/handlers/chat.js:110-171,190-266; open-sse/services/combo.js:354-560 | nr-core::combo | P0 | L |
| Combo smart-router (System One call, confidence threshold) | combo.js:369-456; src/sse/services/systemoneRouter.js | nr-core::smart | P2 | M |
| Combo empty-stream peek + failover (45 s deadline) | combo.js:21-24,479-545; services/emptyFailover.js:152-163; config/runtimeConfig.js:61 | nr-core::combo | P1 | M |
| Capacity adapter (augment model utk vision/pdf/audio) | src/sse/handlers/chat.js:113,149-171; services/capacityAdapter.js | nr-core::caps | P1 | M |
| reorderByCapabilities tier 0/1/2 | open-sse/services/combo.js:88-107 | nr-core::combo | P1 | S |
| Session identity + sticky combo map | utils/sessionManager.js:57,91-92; combo.js:112-114 | nr-core::session | P1 | S |
| Bypass handler (warmup/naming/ccFilter) | open-sse/utils/bypassHandler.js; chat.js:110 | nr-core | P1 | S |
| Account selection fill-first/round-robin sticky + mutex | src/sse/services/auth.js:28-224 (mutex :36-38, strategy :146-190) | nr-core::accounts | P0 | M |
| Account fallback loop + exclude-set | src/sse/handlers/chat.js:279-374 | nr-core | P0 | M |
| markAccountUnavailable + modelLock_* persist | src/sse/services/auth.js:247-294; services/accountFallback.js:127-179 | nr-quota | P0 | S |
| Error classification rules (text→status, backoff) | open-sse/config/errorConfig.js:44-84; accountFallback.js:29-68 | nr-quota | P0 | S |
| Antigravity live quota cache + strike clearing | src/sse/services/antigravityQuota.js; chat.js:356-368 | nr-quota | P1 | M |
| GitHub monthly usage limit reset | src/sse/services/auth.js:13-21,256-261 | nr-quota | P1 | S |
| Provider thinking override inject | open-sse/handlers/chatCore.js:112-121 | nr-core | P1 | S |
| Streaming decision matrix (forceStream/Accept/deepseek-tui/imageGen) | chatCore.js:137-159 | nr-core | P1 | M |
| Native passthrough (clientTool==provider ecosystem) | chatCore.js:176-199; utils/clientDetector.js | nr-core | P1 | M |
| 401/403 refresh-retry in-flight | chatCore.js:455-490 | nr-core | P0 | S |
| Client disconnect detection (AbortController) | chatCore.js:341-351; utils/streamHandler.js | nr-core | P0 | S |
| Forced SSE→JSON (Responses upstream, JSON client) | chatCore/sseToJsonHandler.js:304 | nr-core | P1 | M |
| Per-request proxy options (conn proxy/pool/vercel relay/strict) | chatCore.js:352-389; lib/network/connectionProxy.js | nr-core::net | P1 | M |

## D. Translator

| Capability | Upstream evidence | Rust target module | Prio | Effort |
|---|---|---|---|---|
| Pair registry + pivot OpenAI + direct route | open-sse/translator/index.js:29-36,99-122,161+ | nr-translator | P0 | L |
| openai↔openai-responses (req+resp) | translator/request/openai-responses.js:466-467; response/openai-responses.js:707-708 | nr-translator | P0 | M |
| claude↔openai | translator/request/claude-to-openai.js:286; openai-to-claude.js:412; response pair :195,265 | nr-translator | P0 | M |
| gemini/gemini-cli↔openai (+antigravity envelope) | request/gemini-to-openai.js:150-151; openai-to-gemini.js:529-531; response/gemini-to-openai.js:159-162 | nr-translator | P0 | L |
| kiro pair (req claude:kiro direct, openai:kiro; resp kiro:openai, kiro:claude) | request/claude-to-kiro.js:366; openai-to-kiro.js:449; response/kiro-*.js:185,285 | nr-translator | P1 | L |
| cursor pair + protobuf | request/openai-to-cursor.js:185; response/cursor-to-openai.js:30; utils/cursorProtobuf.js | nr-translator | P2 | L |
| ollama, commandcode, vertex pairs | request/openai-to-ollama.js:195; -commandcode.js:222; -vertex.js:42; response pair | nr-translator | P2 | M |
| Thinking unified (capture/apply/strip suffix; budget vs effort) | translator/concerns/thinkingUnified.js (462) | nr-translator::concern | P0 | M |
| Tool-call concerns (mint id, fix missing responses, claude tool type default) | concerns/toolCall.js:102-150; chatCore.js:255-262 | nr-translator::concern | P0 | M |
| Modality strip + image prefetch→base64 | concerns/modality.js; prefetch.js; chatCore.js:167-176 | nr-translator::concern | P1 | M |
| Usage canonicalize + estimate + buffer | concerns/usage.js; utils/usageTracking.js:33,376-384 | nr-translator::concern | P0 | S |
| Reasoning alias lift (reasoning_content) | concerns/reasoning.js; utils/stream.js:104-108 | nr-translator | P1 | S |
| Claude cache anchoring + passthrough normalize | formats/claude.js (746); chatCore.js:331-334 | nr-translator | P1 | M |
| Claude tool cloaking (OAuth) + stream decloak | translator/index.js:146-156; utils/claudeCloaking.js | nr-translator | P1 | M |
| Opencode fingerprint tool rename + restore | utils/opencodeFingerprint.js; chatCore.js:224-226 | nr-translator | P2 | M |
| Continuity fields strip (encrypted_content) | chatCore.js:48-58 | nr-translator | P1 | S |
| Tool dedup (MCP-equivalent + same-name deepseek) | utils/toolDeduper.js; chatCore.js:226-234 | nr-translator | P1 | S |
| SSE stream transform loop (parse/translate/patch/serialize, passthrough normalize) | open-sse/utils/stream.js:87-296,367-425,541-560 | nr-core::stream | P0 | L |
| Terminal-bytes on abort + non-SSE upstream guard | streamingHandler.js:60-105; utils/streamHelpers.js | nr-core::stream | P1 | S |

## E. Token Savers (RTK family)

| Capability | Upstream evidence | Rust target module | Prio | Effort |
|---|---|---|---|---|
| RTK compress 5 shape + error preserve + safety | open-sse/rtk/index.js:17-128 | nr-rtk (reuse rtk crate) | P0 | M |
| Autodetect 12 filter (window 1 KB, urutan) | rtk/autodetect.js:26-58 | nr-rtk | P0 | S |
| Filter: git-diff (hunk cap 100) | rtk/filters/gitDiff.js:1-92; constants.js:9 | nr-rtk | P0 | S |
| Filter: git-status (10 file/untracked) | filters/gitStatus.js (117); constants.js:24-25 | nr-rtk | P0 | S |
| Filter: git-log (200 line) | filters/gitLog.js; constants.js:11 | nr-rtk | P0 | S |
| Filter: grep (10/file) | filters/grep.js:5-46; constants.js:15 | nr-rtk | P0 | S |
| Filter: find (10/dir, 20 dir), ls, tree, search-list, read-numbered, dedup-log, smart-truncate, build-output | filters/*.js; constants.js:16-46 | nr-rtk | P0 | M |
| Headroom saver (external /v1/compress, fail-open, diagnostics, phantom-savings warn) | rtk/headroom.js:372-430,404-430; chatCore.js:286 | nr-rtk::headroom | P1 | M |
| PXPIPE saver (Claude-format, ≥25 K char, PNG transform, timeout race) | rtk/pxpipe.js:40-61; chatCore.js:315-324 | sidecar (keep JS lib) | P2 | M |
| Caveman/Ponytail prompt inject (6 level) | rtk/caveman.js:6-9; cavemanPrompts.js:17-25; ponytail.js | nr-rtk::prompt | P1 | S |
| Custom user prompt inject | rtk/customPrompt.js; systemInject.js (293) | nr-rtk::prompt | P1 | S |
| Token-saver opt-out header | config/runtimeConfig.js:73; chatCore.js:130 | nr-core | P0 | S |
| Pre-translate RTK (Cursor path) | chatCore.js:131-134 | nr-core | P1 | S |

## F. Provider layer

| Capability | Upstream evidence | Rust target module | Prio | Effort |
|---|---|---|---|---|
| Registry 147 file → PROVIDERS/MODELS/OAUTH/MEDIA maps | open-sse/providers/index.js:31-51; registry/*; schema.js:6-37 | nr-providers (codegen/serde) | P0 | M |
| DefaultExecutor (generic chat, retry, multi-baseUrl) | executors/default.js (400); base.js:100-150 | nr-executors::default | P0 | M |
| Executor trait (buildUrl/Headers/transformRequest/refresh/retry/execute) | executors/base.js:10-90 | nr-executors::trait | P0 | S |
| openai / anthropic / gemini / glm / kimi / minimax / deepseek / groq / together / siliconflow / … (apikey default path) | registry/*.js via DefaultExecutor | nr-executors | P0 | M |
| codex executor (Responses wire, instructions, refresh) | executors/codex.js (562); config/codexInstructions.js | nr-executors::codex | P0 | L |
| kiro executor (AWS eventstream) | executors/kiro.js (1200); utils/awsEventStream.js (195) | nr-executors::kiro | P0 | L |
| antigravity executor (envelope, quota, Retry-After hook) | executors/antigravity.js (698) | nr-executors | P1 | L |
| cursor executor (protobuf, checksum, h2 AgentService) | executors/cursor.js (1459); utils/cursorProtobuf.js, cursorChecksum.js | nr-executors | P2 | L |
| bedrock/vertex (SigV4 + eventstream + SSO creds) | executors/bedrock.js, vertex.js; utils/awsSigv4.js (172) | nr-executors | P1 | L |
| azure, github/copilot, qoder, iflow, windsurf, zed, trae, opencode*, codebuddy, xiaomi, minimax-code, commandcode, muse-web, devin-cli… | executors/*.js (43 file total) | nr-executors (bertahap) | P1 | L (per executor M) |
| Browser-pool web providers (chatgpt/muse/deepseek/perplexity/uc/veo/gemini-web) | services/browserPool.js:1-29; executors/*-web.js | nr-sidecar (Node retained) | P2 | L |
| grok-web TLS impersonation (wreq-js chrome_146) | services/grokTlsClient.js:1-29 | nr-sidecar (wreq native) | P2 | M |
| Multi-endpoint transports per model (supportedFormats guard) | chatCore.js:83-96; services/provider.js:148-152 | nr-providers | P1 | S |
| Regions/baseUrls fallback + retry per status | base.js:17-19,100-125; schema.js ENDPOINT_DEFAULTS | nr-executors | P0 | S |
| ModelsFetcher dynamic (openai /models dsb.) | schema.js:30; utils/providerModelsFetcher.js | nr-providers | P1 | M |
| Catalog sync 24 h (models.dev) + capabilities overlay | src/lib/modelCatalog/sync.js:11,14,194; open-sse/providers/capabilities.js:817+ | nr-providers::catalog | P1 | M |
| Pricing tables + override + cost calc cache-aware | providers/pricing.js:32,197,326,471-500 | nr-quota | P0 | S |
| Proxy pool per connection + rotate strategy + strict mode | services/auth.js:46-64,186; utils/proxyFetch.js:336-415 | nr-core::net | P1 | M |
| MITM proxy sidecar (:443, per-domain cert, DNS, sudo) | src/mitm/server.js:1-40,295; manager.js | nr-sidecar (retain JS bundle) | P2 | L |
| OAuth flows (PKCE/device/local proxy per vendor) | src/lib/oauth/** (8 K LOC); api/oauth/[provider]/[action] | nr-auth::oauth | P0 | L |
| Token refresh per provider + rotate-RT + background scheduler | src/sse/services/tokenRefresh.js:229-290; backgroundTokenRefresh.js:10-74 | nr-auth | P0 | M |
| Thought signature store (gemini/claude family) | services/thoughtSignatureStore.js:3-7 | nr-core::session | P1 | S |

## G. Persistence

| Capability | Upstream evidence | Rust target module | Prio | Effort |
|---|---|---|---|---|
| SQLite open + PRAGMA set (WAL dll) | lib/db/schema.js:4-11; adapters/betterSqliteAdapter.js:5-27 | nr-db | P0 | S |
| Driver fallback chain (better/node/bun/sqljs) | lib/db/driver.js:13-63 | nr-db (rusqlite bundled — tak perlu chain) | P0 | S |
| Migrasi versioned + auto-sync additive + backup lite + prune 3 | lib/db/migrate.js:1-70; backup.js:14,39,65-74; migrations/001-initial.js | nr-db | P0 | M |
| NUL-safe string binding | driver.js:70-91; helpers/nullBytes.js | nr-db | P1 | S |
| Repo: settings (blob+defaults merge) | repos/settingsRepo.js:7-120 | nr-db (ganti jadi typed struct + ArcSwap) | P0 | M |
| Repo: providerConnections (+modelLock flat keys) | repos/connectionsRepo.js:7-8,98-101 | nr-db | P0 | M |
| Repo: apiKeys, combos, nodes, pools, alias/kv, pricing | repos/*.js (11 file) | nr-db | P0 | M |
| Usage write: history+daily+counter 1 tx, dedup SELECT | repos/usageRepo.js:248-315 | nr-db::writer (batched) | P0 | M |
| requestDetails buffered write + prune + JSON clamp | repos/requestDetailsRepo.js:6-9,100-156 | nr-db | P1 | M |
| usageHistory retention (BARU — upstream tidak punya) | — (gap; schema.js:112-125 tanpa DELETE) | nr-db::retention | P1 | S |
| Export/import DB | lib/localDb.js (exportDb/importDb) | nr-db | P1 | S |
| KV scopes: modelAliases, pricing, thought signatures | helpers/kvStore.js:4-40; aliasRepo.js:5; pricingRepo.js:5 | nr-db | P0 | S |

## H. Auth & Keamanan

| Capability | Upstream evidence | Rust target module | Prio | Effort |
|---|---|---|---|---|
| JWT dashboard (HS256, 24 h, jwt-secret file 0600) | src/lib/auth/dashboardSession.js:12-46 | nr-auth | P0 | S |
| Password login bcrypt + default 123456 | dashboardSession.js:8; api/auth/login | nr-auth | P0 | S |
| Login limiter lockout progresif in-mem | src/lib/auth/loginLimiter.js:7-27 | nr-auth (governor) | P0 | S |
| Path gate matrix public/protected/local-only/always | src/dashboardGuard.js:23-88,207-290 | nr-server::middleware | P0 | M |
| Loopback/peer-token trust + via-proxy detection | dashboardGuard.js:91-135; custom-server.js:44-67; lib/auth/trustedPeer.js | nr-server | P0 | M |
| API key gen `sk-{machineId}-{keyId}-{crc8}` + verify | src/shared/utils/apiKey.js:31-38; repos/apiKeysRepo.js:84-88 | nr-auth | P0 | S |
| Per-key ACL resolve-identity (combo/member/alias) | src/sse/services/keyAccess.js:1-25,69+ | nr-auth::acl | P0 | M |
| OIDC login | lib/auth/oidc.js; api/auth/oidc/* | nr-auth | P1 | M |
| SAML ACS/metadata | lib/auth/saml.js; api/auth/saml/* | nr-auth (samael) | P2 | M |
| CLI token (HMAC machineId) | dashboardGuard.js:11-22 | nr-auth | P0 | S |
| Credential at-rest encryption (opsional, baru) | — (upstream plaintext, connectionsRepo.js:7-8) | nr-auth::keyring | P1 | M |
| mimo login session cookie proxy | src/proxy.js:18-70; lib/mimoLoginSession.js | nr-server | P2 | M |

## I. Quota, Usage & Observability

| Capability | Upstream evidence | Rust target module | Prio | Effort |
|---|---|---|---|---|
| Pending-request tracking in-mem + debounce stats event | repos/usageRepo.js:20-31,155-195 | nr-quota | P1 | S |
| Usage stats/chart agregasi (today/24h/7d/30d/60d/all) | usageRepo.js:660-800; api/usage/* | nr-quota | P1 | M |
| Ring buffer 50 recent + SSE live stream /api/usage/stream | usageRepo.js:15,102-105; api/usage/stream/route.js:9-70 | nr-quota + nr-server::sse | P1 | M |
| Cost calculation cache-aware | providers/pricing.js:471-500 | nr-quota | P0 | S |
| Vendor usage/quota API (26 handler) | open-sse/services/usage.js:40-100; usage/*.js (22 file) | nr-quota::vendors | P1 | L |
| Quota auto-ping (tick 60 s, lead 5 s, refresh 5 m, cooldown 15 m) | shared/services/quotaAutoPing.js:322; shared/constants/config.js:66-70 | nr-quota::ping | P1 | M |
| claude-reset / codex-reset-credits manual | api/usage/[connectionId]/* | nr-quota | P2 | S |
| Request details observability (on/off, cap, clamp) | repos/requestDetailsRepo.js:13-58,143-156 | nr-db | P1 | M |
| ENABLE_REQUEST_LOGS file logger (per-session dir) | open-sse/utils/requestLogger.js:5,66,183-213 | nr-core::log (opt-in) | P2 | S |
| Translator debug console (translate/load/save/send) | api/translator/* | nr-server | P2 | S |

## J. Dashboard & Ops API

| Capability | Upstream evidence | Rust target module | Prio | Effort |
|---|---|---|---|---|
| Providers CRUD + test + overrides + validate + batch | api/providers/* (12 route) | nr-server::api | P0 | M |
| Keys CRUD | api/keys/* | nr-server::api | P0 | S |
| Combos CRUD + presets | api/combos/* | nr-server::api | P0 | S |
| Settings CRUD + require-login + proxy-test | api/settings/* | nr-server::api | P0 | S |
| Models: alias/disabled/custom/availability/test/catalog-sync | api/models/* | nr-server::api | P1 | M |
| Provider nodes & proxy pools CRUD + deploy actions | api/provider-nodes/*, api/proxy-pools/* | nr-server::api | P1 | M |
| Usage endpoints (10 route) | api/usage/* | nr-server::api | P1 | M |
| OAuth import/bulk/auto (17 route) + vendor login proxies | api/oauth/* | nr-server::api | P1 | L |
| CLI-tools settings (22 tool writer) | api/cli-tools/* | nr-server::api | P2 | L |
| MCP stdio↔SSE bridge (spawn child, smart filter 50 K) | lib/mcp/stdioSseBridge.js:1-30; api/mcp/* | nr-sidecar | P2 | M |
| Headroom process mgmt + reverse proxy (cred strip) | lib/headroom/process.js:68-81; api/headroom/* | nr-sidecar | P2 | M |
| PXPIPE install/lifecycle (npm in-proc) | lib/pxpipe/install.js:92; loader.js | nr-sidecar | P2 | M |
| Tunnel cloudflared + tailscale mgmt + watchdog | lib/tunnel/cloudflare/cloudflared.js:5-28; initializeApp.js:246-251 | nr-sidecar | P2 | M |
| Version/update/shutdown orchestration | api/version/*; lib/updater | nr-sidecar | P2 | M |
| Health/init/locale/version endpoints | api/health, init, locale, version | nr-server | P0 | S |
| Pricing get/patch/delete | api/pricing/route.js | nr-server::api | P1 | S |
| Media TTS voices endpoints | api/media-providers/* | nr-server::api | P2 | S |

## K. Cross-cutting

| Capability | Upstream evidence | Rust target module | Prio | Effort |
|---|---|---|---|---|
| Global fetch patch + env proxy + MITM DNS bypass + TLS fallback | open-sse/utils/proxyFetch.js:5,336-425 | nr-core::net (reqwest) | P0 | M |
| Streaming stall timeout 360 s | config/runtimeConfig.js:53 | nr-core | P0 | S |
| Connect timeout 60 s | config/runtimeConfig.js:64 | nr-core | P0 | S |
| Upstream error parse → client error mapping (status→type/code) | config/errorConfig.js:5-40; utils/error.js | nr-core | P0 | S |
| Upstream response header passthrough whitelist | utils/upstreamHeaders.js | nr-core | P1 | S |
| Session color tagging / structured "▶" log line | chatCore.js:268-281; sse/utils/logger.js | tracing | P1 | S |
| Data dir resolution + Windows quirk | lib/dataDir.js:8-30 | nr-server::config | P0 | S |
| Env contract (.env.example) | .env.example | nr-server::config | P0 | S |
| i18n locale endpoint | api/locale; i18n/ | nr-server | P2 | S |
| Cloud sync (opsional) | .env.example CLOUD_URL; localDb isCloudEnabled | — (UNVERIFIED scope) | P2 | ? |

### Ringkasan P0 (rilis pertama yang layak disebut "9Router di Rust")

Server + auth matrix + 6 endpoint LLM inti (chat/messages/responses/models) + pipeline resolve/fallback/combo(fallback+rr) + translator 4 format utama (openai/claude/gemini/responses) + ~10 executor + RTK penuh + DB layer dengan skema identik + usage dasar + registry 143 provider (data-driven). Estimasi agregat P0: **±3-4 bulan** 1 dev, atau ±6 minggu 2-3 dev.

### Urutan pengerjaan yang disarankan

1. `nr-db` + `nr-auth` (fondasi, skema identik, test migrasi DB upstream nyata)
2. `nr-providers` codegen registry + `nr-executors::default` + `nr-translator` (openai pivot)
3. `nr-core` pipeline chat streaming end-to-end (1 provider apikey → OpenAI passthrough)
4. `nr-rtk` (reuse rtk crate) + savers lain
5. Executor OAuth besar (codex/kiro/antigravity) + fallback matrix
6. Combo + capacity adapter + sticky
7. Dashboard API + SPA serving
8. P1/P2 wave (media, web providers sidecar, ops)
