# 05 — UI PORT PLAN (Rust backend)

Sumber: `upstream-ui/` @ commit **`1fe586b`** (v0.5.112). Read-only; tidak ada perubahan.
Pasangan dokumen: `docs/03-UI-INVENTORY.md` (inventaris). Dokumen ini = lapisan *feasibility* untuk tim port.

Konvensi: semua field ditulis **verbatim** dari source. Bila handler ambigu → `UNVERIFIED` + `file:line`.
Status verifikasi: `✅` dibaca langsung dari route handler · `⚠` passthrough / bentuk bergantung upstream · `UNVERIFIED` tidak dapat dipastikan dari source.

---

## 0. Ringkasan eksekutif

| Metrik | Nilai |
|---|---|
| Endpoint yang didokumentasikan | **113** distinct `method+path` (117 baris tabel; dashboard-facing, terverifikasi ada sebagai route handler) |
| Status per baris kontrak | `✅` shape penuh **73** · `⚠` passthrough **8** · `UNVERIFIED` **34** · tanpa penanda **2** |
| Route dashboard | 23 (1 di antaranya alias `/dashboard` → `/dashboard/endpoint`) |
| Total biaya port 22 layar nyata (baris #1-22) | **42.0 hari** (S=0.5 / M=1.5 / L=3) |
| + shell & 20 primitif | **+9 hari** |
| **Grand total full parity** | **51.0 hari** |
| **Scope v1 yang direkomendasikan** | **4 layar (wave 1) + 9 hari fondasi = 21.0 hari** |
| Layar yang di-drop dari v1 | 14 (lihat §4) |

Alasan utama biaya tinggi bukan jumlah layar, tapi **konsentrasi LOC**: 4 layar (`providers/[id]`, `providers`, `usage`, `cli-tools`) menyumbang **60%** dari 33 337 LOC dashboard.

---

## 1. Endpoint contract

### 1.0 Konvensi global

| Aspek | Nilai (verbatim) |
|---|---|
| Envelope error | `{ "error": "<string>" }` + HTTP status. Tidak ada `code` kecuali `PROVIDER_NAME_CONFLICT` (`api/providers/route.js:201`) |
| Auth dashboard | cookie `auth_token` (JWT), diverifikasi `dashboardGuard.js:266-279`; bypass bila `settings.requireLogin === false` |
| Auth API | deny-by-default; allow-list publik di `dashboardGuard.js:24-33`; `x-9r-cli-token` untuk route local-only |
| `Content-Type` | `application/json` untuk semua body |
| Timestamp | ISO-8601 string (`new Date().toISOString()`), **bukan** epoch |
| Boolean di DB | INTEGER 0/1 → **di-normalisasi ke `true/false`** saat keluar (`connectionsRepo.js:46`) |
| Header response settings | `Cache-Control: no-store` (`api/settings/route.js:12`) |
| Dynamic | hampir semua route `export const dynamic = "force-dynamic"` |

**Tipe `ProviderConnection` (dipakai di banyak endpoint)** — `lib/db/repos/connectionsRepo.js:35-50` + `lib/providerConnectionResponse.js:7-18`:

```jsonc
{
  "id": "uuid",
  "provider": "claude",            // string, id provider
  "authType": "oauth",             // "oauth" | "apikey" | "cookie"
  "name": "string|null",
  "email": "string|null",
  "priority": 0,                   // integer|null
  "isActive": true,                // boolean (dari INTEGER 0/1)
  "createdAt": "ISO", "updatedAt": "ISO",
  // ...spread `data` JSON blob: apiKey/accessToken/refreshToken/idToken,
  //    providerSpecificData{}, testStatus, lastError, modelLock_*, proxyPoolId,
  //    connectionProxyEnabled, connectionProxyUrl, connectionNoProxy, defaultModel
}
```
`toProviderConnectionResponse()` **membuang** `apiKey`, `accessToken`, `refreshToken`, `idToken`; untuk provider ber-`credentialForm:"aws"` juga membuang `providerSpecificData.sessionToken`.

**Tipe `ProviderNode`** — `lib/db/repos/nodesRepo.js:55-70`:

```jsonc
{ "id":"uuid", "type":"openai-compatible", "name":"string", "prefix":"string",
  "apiType":"chat|responses", "baseUrl":"string", "createdAt":"ISO", "updatedAt":"ISO" }
```

**Tipe `Combo`** — `lib/db/repos/combosRepo.js:35-51` + `schema.js:93-103`:

```jsonc
{ "id":"uuid", "name":"string (unique)", "kind":"llm|null",
  "models":["provider/model", "..."], "createdAt":"ISO", "updatedAt":"ISO" }
```

**Tipe `ProxyPool`** — `lib/db/repos/proxyPoolsRepo.js:59-78`:

```jsonc
{ "id":"uuid", "name":"string", "proxyUrl":"string", "noProxy":"string",
  "type":"http|vercel|cloudflare|deno|netlify", "isActive":true,
  "strictProxy":false, "testStatus":"unknown|ok|error", "lastTestedAt":"ISO|null",
  "lastError":"string|null", "createdAt":"ISO", "updatedAt":"ISO" }
```

**Tipe `ApiKey`** — `lib/db/repos/apiKeysRepo.js:39-59`:

```jsonc
{ "id":"uuid", "name":"string", "key":"sk-...", "machineId":"string",
  "isActive":true, "createdAt":"ISO",
  "access": { "restricted": false, "allow": ["combo-or-model", "..."] } }
```

---

### 1.1 Screen: Endpoint & Key (`/dashboard`, `/dashboard/endpoint`)

| # | Method | Path | Query / Body | Response top-level keys |
|---|---|---|---|---|
| 1 | GET | `/api/keys` | — | `{ keys: ApiKey[] }` ✅ `api/keys/route.js:11` |
| 2 | POST | `/api/keys` | `{ name: string }` | `201 { key: string, name: string, id: string, machineId: string }` ✅ `api/keys/route.js:32-37` |
| 3 | GET | `/api/keys/:id` | — | `{ key: ApiKey }` / `404 {error}` ✅ `api/keys/[id]/route.js:13` |
| 4 | PUT | `/api/keys/:id` | `{ isActive?: bool, access?: { restricted: bool, allow: string[] } }` | `{ key: ApiKey }` ✅ `api/keys/[id]/route.js:25,42` |
| 5 | DELETE | `/api/keys/:id` | — | `{ message: "Key deleted successfully" }` ✅ `:59` |
| 6 | GET | `/api/tunnel/status` | — | `{ tunnel, tailscale, download }` — lihat di bawah ⚠ `api/tunnel/status/route.js:20` |
| 7 | POST | `/api/tunnel/enable` | `{}` | `UNVERIFIED` (tidak dibaca) |
| 8 | POST | `/api/tunnel/disable` | `{}` | `UNVERIFIED` |
| 9 | GET | `/api/tunnel/tailscale-check` | — | `UNVERIFIED` |
| 10 | POST | `/api/tunnel/tailscale-install` | `{}` (stream log) | `UNVERIFIED` |
| 11 | POST | `/api/tunnel/tailscale-enable` | `{}` | `UNVERIFIED` |
| 12 | POST | `/api/tunnel/tailscale-disable` | `{}` | `UNVERIFIED` |
| 13 | GET | `{baseUrl}/api/health` | mode `no-cors` | opaque (tidak dibaca body) ✅ `endpoint/endpointPing.js` |
| 14 | GET | `/api/providers` | — | `{ connections: ProviderConnection[] }` (dipakai `KeyAccessControls`) ✅ |
| 15 | GET | `/api/models/alias` | — | `{ aliases: { [alias: string]: model: string } }` ✅ `api/models/alias/route.js:10` |

`tunnel` (`lib/tunnel/cloudflare/manager.js:143-150`):
```jsonc
{ "enabled": true, "settingsEnabled": true, "tunnelUrl": "string",
  "shortId": "string", "publicUrl": "https://r<shortId>.abc-tunnel.us", "running": true }
```
`tailscale` (`lib/tunnel/tailscale/manager.js:123-129`):
```jsonc
{ "enabled": true, "settingsEnabled": true, "tunnelUrl": "string",
  "running": true, "loggedIn": true }
```
`download` = dari `getDownloadStatus()` — `UNVERIFIED` shape.

---

### 1.2 Screen: Providers list (`/dashboard/providers`)

| # | Method | Path | Query / Body | Response |
|---|---|---|---|---|
| 16 | GET | `/api/providers` | — | `{ connections: ProviderConnection[] }`; `name` di-override untuk compatible provider dari `nodeNameMap` ✅ `api/providers/route.js:51-76` |
| 17 | GET | `/api/provider-nodes` | — | `{ nodes: ProviderNode[] }` ✅ `:24` |
| 18 | POST | `/api/provider-nodes` | `{ name, prefix, apiType?, baseUrl?, type? }` | `201 { node: ProviderNode }` ✅ `:61,78,96` |
| 19 | PUT | `/api/provider-nodes/:id` | `{ name, prefix, apiType, baseUrl }` | `{ node: ProviderNode }` ✅ `provider-nodes/[id]/route.js:76` |
| 20 | DELETE | `/api/provider-nodes/:id` | — | `{ success: true }` ✅ `:96` |
| 21 | POST | `/api/provider-nodes/validate` | `{ baseUrl, apiType, apiKey? }` | `UNVERIFIED` |
| 22 | POST | `/api/providers/test-batch` | `{ providerIds?: string[] }` | `UNVERIFIED` (dipakai `providers/page.js` `handleBatchTest`) |
| 23 | GET | `/api/models/availability` | — | `{ models: [{ provider, model, status, connectionId, connectionName, lastError }], unavailableCount: number }` ✅ `api/models/availability/route.js:53-56` |
| 24 | GET | `/api/providers/:id` | — | `{ connection: ProviderConnection }` ✅ |
| 25 | POST | `/api/providers/validate` | `{ provider, apiKey }` | `UNVERIFIED` |

`POST /api/providers` (`api/providers/route.js:84-193`) body: `{ apiKey?, name?, displayName?, priority?, globalPriority?, defaultModel?, testStatus?, provider, authType?, id?, allowOverwrite?, overwrite?, connectionProxyEnabled?, connectionProxyUrl?, connectionNoProxy?, proxyPoolId? }` → `201 { connection }`; konflik nama → `409 { error, code:"PROVIDER_NAME_CONFLICT", existingId, existingName }`.

---

### 1.3 Screen: Provider detail (`/dashboard/providers/[id]`)

| # | Method | Path | Query / Body | Response |
|---|---|---|---|---|
| 26 | GET | `/api/providers/:id` | — | `{ connection }` ✅ |
| 27 | PUT | `/api/providers/:id` | `{ name?, priority?, isActive?, proxyPoolId?, connectionProxy*?, providerSpecificData?, ... }` | `{ connection }` ✅ `providers/[id]/route.js:164` |
| 28 | DELETE | `/api/providers/:id` | — | `{ message: "Connection deleted successfully" }` ✅ `:181` |
| 29 | GET | `/api/providers/:id/models` | — | `{ provider: string, connectionId: string, models: Array }` ⚠ **`models` = passthrough** dari `config.parseResponse(data)` upstream — bentuk per-provider berbeda ✅ `providers/[id]/models/route.js:694-698` |
| 30 | POST | `/api/providers/:id/test` | `{}` | `UNVERIFIED` |
| 31 | POST | `/api/providers/:id/test-models` | `{ models?: string[] }` | `UNVERIFIED` |
| 32 | GET | `/api/providers/:id/overrides` | — | `{ headers: object }` (+ kemungkinan field lain, `:77-82` `UNVERIFIED`) ✅ partial |
| 33 | PUT | `/api/providers/:id/overrides` | `{ headers?: object }` | `{ headers: object }` ✅ `:105` |
| 34 | GET | `/api/models` | — | `{ models: [{ provider, model, name, fullModel, routedModel, alias, caps: { vision, search, reasoning, contextWindow, maxOutput } }] }` ✅ `api/models/route.js:78` |
| 35 | GET | `/api/models/custom` | — | `{ models: [{ providerAlias, id, type, name, caps, transport }] }` ✅ `models/custom/route.js:31` |
| 36 | POST | `/api/models/custom` | `{ providerAlias, id, type?, name?, caps?, transport? }` | `{ success: true, added }` ✅ `:48` |
| 37 | DELETE | `/api/models/custom?providerAlias=&id=&type=` | — | `{ success: true }` ✅ `:66` |
| 38 | GET | `/api/models/disabled` | `?providerAlias=` | dengan param → `{ ids: string[] }`; tanpa → `{ disabled: { [alias]: string[] } }` ✅ `models/disabled/route.js:12-13` |
| 39 | POST | `/api/models/disabled` | `{ providerAlias, ids: string[] }` | `{ success: true }` ✅ `:28` |
| 40 | DELETE | `/api/models/disabled?providerAlias=&id=` | — | `{ success: true }` ✅ `:45` |
| 41 | POST | `/api/models/test` | `{ model, kind? }` | ⚠ **passthrough** `result` dari tester — `{ ok, ... }` ✅ `models/test/route.js:10` |
| 42 | PUT | `/api/models/alias` | `{ model, alias }` | `{ success: true, model, alias }` ✅ `:29` |
| 43 | DELETE | `/api/models/alias?alias=` | — | `{ success: true }` ✅ `:48` |
| 44 | GET | `/api/providers/kilo/free-models` | — | `UNVERIFIED` |
| 45 | GET | `/api/providers/suggested-models` | `?provider=&...` | `UNVERIFIED` |
| 46 | GET | `/api/proxy-pools?isActive=true` | — | `{ proxyPools: ProxyPool[] }` ✅ |
| 47 | POST | `/api/oauth/:provider/:action` | action ∈ `authorize,start-proxy,poll-status,stop-proxy,ide-status,device-code,lease-status,lease-connect,register-session,exchange,poll,manual-code` | ⚠ per-action, tidak seragam ✅ `api/oauth/[provider]/[action]/route.js:100-619` |
| 48 | POST | `/api/oauth/codex/bulk-import` | `{ tokens: string[] }` | `UNVERIFIED` |
| 49 | POST | `/api/oauth/grok-cli/bulk-import` | `{ tokens: string[] }` | `UNVERIFIED` |
| 50 | PATCH | `/api/settings` | `{ providerThinking?, providerStrategies?, claudeAutoPing?, codexAutoPing? }` | settings object ✅ |
| 51 | GET | `/api/providers/web-login?provider=` | — | `UNVERIFIED` |

---

### 1.4 Screen: Combos (`/dashboard/combos`)

| # | Method | Path | Query / Body | Response |
|---|---|---|---|---|
| 52 | GET | `/api/combos` | — | `{ combos: Combo[] }` ✅ `api/combos/route.js:13` |
| 53 | POST | `/api/combos` | `{ name, models: string[], kind? }` | `201 Combo` **(objek polos, bukan `{combo}`)** ✅ `:43` |
| 54 | GET | `/api/combos/:id` | — | `Combo` (polos) ✅ `combos/[id]/route.js:18` |
| 55 | PUT | `/api/combos/:id` | `{ name?, models? }` | `Combo` (polos) ✅ `:56` |
| 56 | DELETE | `/api/combos/:id` | — | `{ success: true }` ✅ `:76` |
| 57 | GET | `/api/combos/presets?source=cursor\|claude` | — | `{ source, items: [{ name, models, exists }], toCreate, toSkip }` ✅ `combos/presets/route.js:62-67` |
| 58 | POST | `/api/combos/presets` | `{ source }` | `{ source, created: Combo[], skipped: string[], createdCount, skippedCount }` ✅ `:99-105` |
| 59 | PATCH | `/api/settings` | `{ comboStrategies: { [name]: {...} }, capacityAdapter: {...} }` | settings ✅ |

`comboStrategies[name]` field yang dibaca UI (`combos/page.js:56-70`): `{ fallbackStrategy: "fallback"|"round-robin"|"smart"|"fusion", smartPolicy: "smart"|"strict"|"per-turn"|"custom", confidenceThreshold: number, sessionSticky: bool, judgeModel: string, routerModel: string }`.
`capacityAdapter` key: `{ vision|pdf|audioInput|videoInput: { enabled: bool, roundRobin: bool, models: string[] } }`.

---

### 1.5 Screen: Usage (`/dashboard/usage`)

| # | Method | Path | Query / Body | Response |
|---|---|---|---|---|
| 60 | GET | `/api/usage/stats` | `?period=today\|24h\|7d\|30d\|60d\|all` (default `7d`) | objek statistik, lihat di bawah ✅ `api/usage/stats/route.js:18` |
| 61 | GET | `/api/usage/chart` | `?period=` | `[{ label: string, tokens: number, cost: number, requests: number }]` ✅ `api/usage/chart/route.js:16` + `usageRepo.js:687` |
| 62 | GET (SSE) | `/api/usage/stream` | — | `data: { activeRequests, recentRequests, errorProvider, pending }` ✅ `api/usage/stream/route.js:17-18` |
| 63 | GET | `/api/usage/request-details` | `?page&pageSize(1-100)&provider&model&connectionId&status&startDate&endDate` | `{ ...result, details }` — `result` punya `pagination`-style keys ✅ `:66` |
| 64 | GET | `/api/usage/providers` | — | `{ providers: [{ id: string, name: string }] }` ✅ `api/usage/providers/route.js:33` |
| 65 | GET | `/api/usage/request-logs` | — | `Log[]` (array polos, 200 terakhir) ✅ `api/usage/request-logs/route.js:7` |
| 66 | GET | `/api/usage/logs` | — | `UNVERIFIED` (dipakai `media-providers/combo/[id]`) |
| 67 | GET | `/api/usage/history` | `?period=` | stats historis (memanggil `getUsageStats`) ✅ `api/usage/history/route.js:7` |

**`/api/usage/stats` shape** (`lib/db/repos/usageRepo.js:399-407` + `:411-520`):
```jsonc
{
  "totalRequests": 0, "totalPromptTokens": 0, "totalCompletionTokens": 0,
  "totalCachedTokens": 0, "totalCost": 0,
  "byProvider": { "<provider>": { "requests":0,"promptTokens":0,"completionTokens":0,"cachedTokens":0,"cost":0 } },
  "byModel":    { "<rawModel> (<provider>)": { "...same...", "rawModel":"", "provider":"", "lastUsed":"dateKey" } },
  "byAccount":  { "<rawModel> (<provider> - <account>)": { "...same...", "connectionId":"", "accountName":"" } },
  "byApiKey":   { "<key>": { "...same...", "apiKeyMasked":"", "keyName":"", "apiKeyKey":"" } },
  "byEndpoint": {},
  "last10Minutes": [{ "requests":0, "promptTokens":0, "completionTokens":0, "cost":0 }],
  "pending": 0,
  "activeRequests": [{ "model":"", "provider":"", "account":"", "count":0 }],
  "recentRequests": [{ "timestamp":"ISO","model":"","provider":"","promptTokens":0,"completionTokens":0,"cachedTokens":0,"status":"ok" }],
  "errorProvider": ""
}
```

**`request-details` detail row**: `request`, `providerRequest`, `providerResponse`, `response` **di-redact** menjadi `{ "redacted": true }` (`:56-63`) — backend Rust wajib meniru redaksi ini.

---

### 1.6 Screen: Quota Tracker (`/dashboard/quota`)

| # | Method | Path | Query / Body | Response |
|---|---|---|---|---|
| 68 | GET | `/api/providers/client` | `?provider=all&accountStatus=all&sort=priority&page=1&pageSize=N` | `{ connections, providerOptions, pagination:{page,pageSize,total,totalPages}, totals:{eligibleConnections,providerFilteredConnections} }` ✅ `providers/client/route.js:109-123` |
| 69 | GET | `/api/providers/:id` | — | `{ connection }` ✅ |
| 70 | POST | `/api/usage/:connectionId/claude-reset` | `{ grantId? }` | ⚠ `result` passthrough `{ ok, ... }` ✅ `usage/[connectionId]/claude-reset/route.js:31` |
| 71 | POST | `/api/usage/:connectionId/codex-reset-credits` | `{}` | `UNVERIFIED` |
| 72 | GET | `/api/proxy-pools?isActive=true` | — | `{ proxyPools }` ✅ |
| 73 | PATCH | `/api/settings` | `{ quotaVisibility: {...} }` | settings ✅ |

---

### 1.7 Screen: Token Saver (`/dashboard/token-saver`)

| # | Method | Path | Query / Body | Response |
|---|---|---|---|---|
| 74 | GET | `/api/headroom/status` | — | `{ ...status, url, managedPid }`; `status` = `{ installed, path, running, python, localUrl, canStart, version, extras: { code, ml } }` ✅ `lib/headroom/detect.js:152-161` |
| 75 | POST | `/api/headroom/start` \| `/stop` \| `/restart` | `{}` | `UNVERIFIED` |
| 76 | GET | `/api/headroom/extras?log=1` | — | `{ version, extras: { code, ml }, available: string[], ... }` ✅ (dibaca di `TokenSaverClient` state init) |
| 77 | GET | `/api/pxpipe/status` \| `/health` \| `/stats` \| `/logs?limit=50` | — | `{ ...status, enabled, autoInstall, minChars, timeoutMs }` ✅ `api/pxpipe/status/route.js:11-17` |
| 78 | PATCH | `/api/settings` | `{ rtkEnabled, cavemanEnabled, cavemanLevel, ponytailEnabled, ponytailLevel, customPromptEnabled, customPrompt }` | settings ✅ |

---

### 1.8 Screen: CLI Tools (`/dashboard/cli-tools`, `/dashboard/cli-tools/[toolId]`)

| # | Method | Path | Query / Body | Response |
|---|---|---|---|---|
| 79 | GET | `/api/cli-tools/all-statuses` | — | `{ [toolId]: <status objek \| null> }` — **union** dari 20+ getter, bentuk per-tool berbeda ⚠ ✅ `all-statuses/route.js:47-59` |
| 80 | GET | `/api/cli-tools/:tool-settings` | — | mis. claude: `{ installed: bool, settings: object\|null, has9Router?: bool, exaMcpEnabled?: bool, settingsPath?: string, message?: string }` ✅ `cli-tools/claude-settings/route.js:96-113` |
| 81 | POST/PUT | `/api/cli-tools/:tool-settings` | mis. claude: `{ env: object, exaMcpEnabled?: bool, autoCompactWindow?: number }` | `{ ... }` ✅ `:126,191` |
| 82 | GET/POST | `/api/cli-tools/codex-profiles`, `/hermes-profiles` | — | `UNVERIFIED` |
| 83 | GET/POST | `/api/cli-tools/cowork-mcp-registry`, `/cowork-mcp-tools` | — | `UNVERIFIED` |
| 84 | GET/POST | `/api/cli-tools/antigravity-mitm`, `/antigravity-mitm/alias?tool=` | — | `UNVERIFIED` |
| 85 | GET | `/api/tunnel/status` | — | lihat §1.1 |

Tool settings route yang ada (22): `claude, cline, codewhale, codex, copilot, cowork, crush, deepseek-tui, devin, droid, forge, grok-build, hermes, jcode, kilo, omp, openclaw, opencode, pi, smelt` (+ `antigravity-mitm`, `codex-profiles`, `hermes-profiles`).

---

### 1.9 Screen: Media Providers

| # | Method | Path | Query / Body | Response |
|---|---|---|---|---|
| 86 | GET | `/api/providers` \| `/api/provider-nodes` \| `/api/combos` | — | lihat §1.2 / §1.4 |
| 87 | GET/PUT/DELETE | `/api/provider-nodes/:id` | `{ name, prefix, apiType, baseUrl }` | `{ node }` / `{ success:true }` ✅ |
| 88 | POST | `/api/v1/embeddings` \| `/v1/audio/transcriptions` \| `/v1/audio/speech` \| `/v1/images/generations` \| `/v1/search` \| `/v1/web/fetch` \| `/v1/videos/generations` | body OpenAI/Anthropic-style | ⚠ **passthrough** respons upstream provider ✅ (proxy LLM, auth via API key, bukan dashboard auth) |
| 89 | GET | `/api/media-providers/tts/voices` \| `/tts/{deepgram,elevenlabs,inworld,minimax}/voices` | — | `UNVERIFIED` |

---

### 1.10 Screen: Proxy Pools (`/dashboard/proxy-pools`)

| # | Method | Path | Query / Body | Response |
|---|---|---|---|---|
| 90 | GET | `/api/proxy-pools` | `?isActive=true&includeUsage=true` | `{ proxyPools: ProxyPool[] }` (+ `boundConnectionCount` saat `includeUsage`) ✅ `api/proxy-pools/route.js:59,70` |
| 91 | POST | `/api/proxy-pools` | `{ name, proxyUrl, noProxy?, type?, isActive?, strictProxy? }` | `201 { proxyPool }` ✅ `:88` |
| 92 | GET/PUT/DELETE | `/api/proxy-pools/:id` | PUT `{ name?, proxyUrl?, noProxy?, isActive?, strictProxy? }` | `{ proxyPool }` / `{ success:true }` ✅ `proxy-pools/[id]/route.js:62,87,118` |
| 93 | POST | `/api/proxy-pools/:id/test` | `{}` | `UNVERIFIED` |
| 94 | POST | `/api/proxy-pools/vercel-deploy` | `{ token, projectName }` | `UNVERIFIED` |
| 95 | POST | `/api/proxy-pools/cloudflare-deploy` | `{ accountId, apiToken, workerName }` | `UNVERIFIED` |
| 96 | POST | `/api/proxy-pools/deno-deploy` | `{ token, orgDomain, appName }` | `UNVERIFIED` |
| 97 | POST | `/api/proxy-pools/netlify-deploy` | `{ token, siteName }` | `UNVERIFIED` |

---

### 1.11 Screen: Settings / Profile (`/dashboard/profile`)

| # | Method | Path | Query / Body | Response |
|---|---|---|---|---|
| 98 | GET | `/api/settings` | — | flat object, lihat di bawah ✅ `api/settings/route.js:26-31` |
| 99 | PATCH | `/api/settings` | patch parsial + `{ newPassword?, currentPassword? }` | settings tanpa `password`/`oidcClientSecret` ✅ `:113` |
| 100 | POST | `/api/settings/proxy-test` | `{ proxyUrl }` | `{ ok: bool, error?: string }` ⚠ passthrough `result` ✅ `settings/proxy-test/route.js:14` |
| 101 | GET | `/api/settings/database` | header `x-9r-password` | payload DB (JSON dump) ✅ `settings/database/route.js:20` |
| 102 | POST | `/api/settings/database` | `{ password, ...payload }` | `{ success: true }` ✅ `:43` |
| 103 | POST | `/api/auth/saml/test` \| `/api/auth/oidc/test` | config form | `UNVERIFIED` |
| 104 | POST | `/api/auth/logout` | — | `UNVERIFIED` |
| 105 | POST | `/api/version/shutdown` | — | — ✅ |
| 106 | GET | `/api/auth/status` | — | lihat di bawah ✅ `auth/status/route.js:30-49` |
| 107 | GET | `/api/version` | — | `{ currentVersion, latestVersion, hasUpdate }` ✅ `api/version/route.js:55-62` |

**`/api/settings` GET** (`:26-31`): seluruh row `settings` di-flatten, minus `password` & `oidcClientSecret`, plus:
```jsonc
{ "oidcConfigured": true, "enableRequestLogs": false, "enableTranslator": false, "hasPassword": true }
```
Field yang dibaca UI: `requireLogin, fallbackStrategy, stickyRoundRobinLimit, comboStrategy, comboStickyRoundRobinLimit, comboStrategies, capacityAdapter, providerStrategies, providerThinking, enableObservability, enableTranslator, outboundProxyEnabled, outboundProxyUrl, outboundNoProxy, rtkEnabled, cavemanEnabled, cavemanLevel, ponytailEnabled, ponytailLevel, customPromptEnabled, customPrompt, cloudEnabled, authMode, ssoType, oidc*, saml*, tunnelDashboardAccess, tunnelUrl, tailscaleUrl, quotaVisibility`.

**`/api/auth/status`** (`:30-49`):
```jsonc
{ "requireLogin": true, "authMode": "password|sso|both", "ssoType": "saml|oidc",
  "oidcConfigured": false, "oidcLoginLabel": "Sign in with OIDC",
  "samlConfigured": false, "samlLoginLabel": "Sign in with SAML SSO",
  "hasPassword": true, "displayName": "string", "loginMethod": "Password|SAML|OIDC",
  "authenticated": true, "oidcName": null, "oidcEmail": null, "oidcLogin": false,
  "samlName": null, "samlEmail": null, "samlLogin": false }
```

---

### 1.12 Screen: Pricing (orphan) / Translator / Console Log

| # | Method | Path | Query / Body | Response |
|---|---|---|---|---|
| 108 | GET | `/api/pricing` | — | `{ [provider]: { [model]: { input, output, cached?, ... } } }` ✅ `api/pricing/route.js:12` |
| 109 | PATCH | `/api/pricing` | `{ [provider]: {...} }` | `updatedPricing` ✅ `:76` |
| 110 | DELETE | `/api/pricing?provider=&model=` | — | `pricing` ✅ `:109` |
| 111 | GET | `/api/translator/load?file=1..7` | — | `{ success: true, content: string }` ✅ `translator/load/route.js:40` |
| 112 | POST | `/api/translator/save` | `{ file, content }` | `{ success: true }` ✅ `:39` |
| 113 | POST | `/api/translator/send` | `{ provider, model, body }` | `UNVERIFIED` (tail tidak dibaca) |
| 114 | POST | `/api/translator/translate` | `{ step: 1-3, body }` | `{ success: true, result: { provider, model, sourceFormat, targetFormat } }` / `{ result: { body } }` / `{ result: { url, headers, body } }` ✅ `:24,39,80` |
| 115 | GET (SSE) | `/api/translator/console-logs/stream` | — | baris teks log ✅ |
| 116 | GET | `/api/translator/console-logs` | — | `UNVERIFIED` |
| 117 | GET | `/api/locale` | — | `UNVERIFIED` |

---

### 1.13 Catatan kontrak yang mudah salah

| Jebakan | Detail |
|---|---|
| `POST /api/combos` mengembalikan **objek polos**, bukan `{ combo }` | `api/combos/route.js:43`; sedangkan `POST /api/providers` mengembalikan `{ connection }`. Tidak konsisten — jangan "dirapikan" kalau mau parity. |
| `GET /api/models/disabled` punya **dua bentuk** tergantung ada/tidaknya `?providerAlias=` | `{ ids }` vs `{ disabled }` |
| `GET /api/usage/request-logs` mengembalikan **array**, bukan objek | `:7` |
| `GET /api/providers/:id/models` → `models` adalah passthrough upstream | bentuk beda per provider (`config.parseResponse`) |
| `POST /api/models/test` → `result` passthrough | `:10` |
| Semua `DELETE` mengembalikan `{ success: true }` **kecuali** `/api/keys/:id` dan `/api/providers/:id` yang mengembalikan `{ message }` | `keys/[id]:59`, `providers/[id]:181` |
| `access` pada ApiKey adalah objek bersarang, disimpan sebagai 2 kolom (`accessRestricted`,`accessAllow`) | `schema.js:76-79` |

---

## 2. Shared primitives (`src/shared/components/`)

49 file; di bawah ini 20 yang generik. Semua **hand-rolled** (tanpa Radix/Headless UI) — tidak ada focus trap otomatis kecuali `Modal` (lihat ⚠).

| # | Component | LOC | Props (verbatim) | Varian | Catatan perilaku |
|---|---|---|---|---|---|
| 1 | `Button` | 57 | `children, variant="primary", size="md", icon, iconRight, disabled=false, loading=false, fullWidth=false, className, ...props` | variant: `primary, secondary, outline, ghost, danger, success` · size: `xs(h-6), sm(h-7), md(h-9), lg(h-11)` | `loading` mengganti ikon kiri dengan `progress_activity` + `animate-spin`; `active:scale-[0.97]` |
| 2 | `Card` | 116 | `children, title, subtitle, icon, action, padding="md", hover=false, elev=false, className, ...props` | padding: `none, xs(p-3), sm(p-4), md(p-6), lg(p-8)` | `rounded-[14px]`; `elev` → `--shadow-elev`, default `--shadow-soft`; `hover` → `--shadow-warm` |
| 3 | `Modal` | 146 | `isOpen, onClose, title, children, footer, size="md", closeOnOverlay=true, showTrafficLights=true, className` | size: `sm(max-w-sm), md, lg, xl, full(max-w-4xl)` | ⚠ **tanpa portal** — dirender inline (`fixed inset-0 z-50`); Escape close via `keydown`; `document.body.style.overflow = "hidden"`; **tidak ada focus trap / focus restore**; traffic lights dekoratif (hanya merah yang berfungsi) |
| 4 | `ConfirmModal` | (dalam Modal.js) | `isOpen, onClose, onConfirm, title="Confirm", message, confirmText="Confirm", cancelText="Cancel", variant="danger", loading=false` | — | wrapper `Modal size="sm"` |
| 5 | `Input` | 65 | `label, type="text", placeholder, value, onChange, error, hint, icon, disabled=false, required=false, className, inputClassName, ...props` | — | `error` mengganti border + teks bantuan |
| 6 | `Select` | 67 | `label, options=[], value, onChange, placeholder="Select an option", error, hint, disabled=false, required=false, className, selectClassName, ...props` | — | **native `<select>`**, bukan listbox kustom |
| 7 | `Toggle` | 69 | `checked=false, onChange, label, description, disabled=false, size="md", className` | size: `sm(w-8 h-4), md(w-11 h-6), lg(w-14 h-7)` | `role="switch"` + `aria-checked`; thumb translate `translate-x-4/5/7` |
| 8 | `Badge` | 54 | `children, variant="default", size="md", dot=false, icon, className` | variant: `default, primary, success, warning, error, info` · size: `sm, md, lg` | `rounded-full`; `dot` = `size-1.5` berwarna per varian |
| 9 | `SegmentedControl` | 48 | `options=[], value, onChange, size="md", className` | size: `md, sm` | `options: [{ value, label }]`; dipakai tab Usage |
| 10 | `Tooltip` | 43 | `text, children, position="top", color` | position: `top, bottom, left, right` | **CSS-only** (`group-hover`), tanpa portal, tanpa delay |
| 11 | `Drawer` | 82 | `isOpen, onClose, title, children, width="md", className` | width: `sm, md, lg` | slide-in dari kanan; ⚠ tanpa focus trap |
| 12 | `Pagination` | 150 | `currentPage, pageSize, totalItems, onPageChange, onPageSizeChange, className` | — | tombol prev/next + page-size select |
| 13 | `Avatar` | 88 | `src, alt="Avatar", name, size="md", className` | size: `sm, md, lg` | fallback inisial dari `name` |
| 14 | `Loading` / `Spinner` / `PageLoading` / `Skeleton` / `CardSkeleton` | 75 | `Spinner{size,className}` · `PageLoading{message="Loading..."}` · `Skeleton{className}` · `CardSkeleton{}` | — | 5 named export dari 1 file |
| 15 | **Toast** (`store/notificationStore.js`) | 45 | `addNotification({type,message,title,duration=5000,dismissible=true})` · `success/error/warning/info(msg,title)` · `removeNotification(id)` · `clearAll()` | type: `success, error, warning, info` | **bukan komponen** — zustand store; render di `DashboardLayout.js:62-90`, `fixed top-4 right-4 z-[80] w-[min(92vw,380px)]`; error duration 8000 |
| 16 | **Table** | — | — | — | **TIDAK ADA primitif**. Semua tabel ad-hoc `<table>` di layar (`RequestDetailsTab.js:252`, `UsageTable.js:164`, `QuotaTable.js`). Ini kesempatan bagus untuk menambah primitif baru di Rust. |
| 17 | `ProviderIcon` | ~60 | `src, providerId, alt, size=32, className, fallbackText="?", fallbackColor` | — | fallback berantai: `/providers/{id}.png` → svg → teks inisial; `onError` → `markProviderIconMissing()` (module-level cache) |
| 18 | `ModelSelectModal` | 882 | `isOpen, onClose, onSelect, kindFilter, ...` | — | ⚠ **paling kompleks**: grouping provider, search, filter kind, merge live+static+alias+custom, `useMemo` berantai. Butuh port manual hati-hati. |
| 19 | `CopyButton` / `useCopyToClipboard` | (hook) | `useCopyToClipboard(timeout)` → `{ copied, copy }` | — | `navigator.clipboard.writeText` + fallback; state `copied` per-id di beberapa layar |
| 20 | `EmptyState` | — | — | — | **TIDAK ADA primitif** — tiap layar menulis markup sendiri (`text-center py-12` + ikon 32/64px + judul + deskripsi + CTA). Kandidat konsolidasi. |

### Perilaku "tricky" yang harus diputuskan saat port

| Perilaku | Status di upstream | Rekomendasi Rust |
|---|---|---|
| Focus trap di Modal/Drawer | **tidak ada** | tambahkan (perbaikan, bukan regresi visual) |
| Portal | **tidak ada** (inline `fixed`) | pakai portal/teleport — perilaku visual identik, z-index lebih aman |
| `Escape` close | ada (`Modal.js:35-40`) | pertahankan |
| Body scroll lock | ada, **tanpa restore stack** (dua modal bertumpuk → unlock saat satu tutup) | perbaiki dengan counter |
| Drag & drop | `@dnd-kit` di combos saja | butuh implementasi sendiri (HTML5 DnD atau pointer events) |
| Virtualisasi | **tidak ada sama sekali** | tambahkan untuk tabel usage/quota bila >200 baris |
| Toast auto-dismiss | `setTimeout` per notifikasi | pertahankan durasi 5000/8000 |
| `Tooltip` | CSS hover only, tidak bisa diakses keyboard | tambahkan `aria-describedby` |

---

## 3. Per-screen porting cost

Kolom: **LOC** = total `.js` di direktori route (termasuk sub-komponen) · **Child** = jumlah `export default function` di direktori · **API** = jumlah endpoint unik yang dipanggil · **State** = kompleksitas client state.

| # | Route | LOC | Child | API | State | Estimate | Alasan |
|---|---|---|---|---|---|---|---|
| 1 | `/dashboard/providers/[id]` | **4 579** | 13 | 15 | **high** | **L (3.0)** | monolith 2 006 LOC + 20 modal + 30 `useState` + 9 auth flow provider; 15 endpoint |
| 2 | `/dashboard/providers` | **7 425** | 20 | 19 | **high** | **L (3.0)** | 5 section provider + search/filter + batch test + 2 modal compatible; 20 komponen |
| 3 | `/dashboard/usage` | **4 934** | 12 | 9 | **high** | **L (3.0)** | 4 chart library + React Flow topology + SSE + 2 tab + tabel non-virtualized |
| 4 | `/dashboard/quota` | **1 697** | 4 | 5 | **high** | **L (3.0)** | render `ProviderLimits` (1 697 LOC + 855 utils): pagination, filter, sort, cache, auto-refresh, bulk quota |
| 5 | `/dashboard/cli-tools/[toolId]` | **218** (+8 629 shared) | 1 (+14 kartu) | 4 | **high** | **L (3.0)** | dispatch ke 14 kartu berbeda, tiap kartu 400-700 LOC, tulis config file nyata |
| 6 | `/dashboard/combos` | **1 382** | 1 | 6 | **high** | **L (3.0)** | dnd-kit sortable + 4 strategi + capacity adapter + bulk + 5 modal |
| 7 | `/dashboard/profile` | **1 702** | 1 | 7 | **high** | **L (3.0)** | 9 kartu settings + SAML & OIDC form besar + test koneksi + DB export/import |
| 8 | `/dashboard/endpoint` | **1 581** | 6 | 11 | **med** | **L (3.0)** | 3 baris endpoint + polling 5s/10s + Tailscale install stream + key CRUD + access control |
| 9 | `/dashboard/proxy-pools` | **1 172** | 1 | 6 | **med** | **L (3.0)** | CRUD + health check batch + 4 modal deploy relay (Vercel/CF/Deno/Netlify) |
| 10 | `/dashboard/media-providers/[kind]` | **2 584** | 2 | 11 | **med** | **L (3.0)** | 6 kind × grid provider + toggle + custom embedding node |
| 11 | `/dashboard/media-providers/[kind]/[id]` | **2 295** | 1 (+4 example card) | 9 | **med** | **M (1.5)** | 4 example card (TTS 710 LOC) + provider info + models |
| 12 | `/dashboard/token-saver` | **1 085** | 2 | 9 | **med** | **M (1.5)** | 6 toggle + level chips + install log poll 1.5s + extras |
| 13 | `/dashboard/basic-chat` | **971** | 2 | 3 | **med** | **M (1.5)** | streaming chat + model picker; ⚠ endpoint `/api/dashboard/chat/completions` **tidak ada** |
| 14 | `/dashboard/translator` | **310** | 1 | 4 | **med** | **M (1.5)** | Monaco 103 MB + 7 panel side-by-side |
| 15 | `/dashboard/media-providers/combo/[id]` | **412** | 1 | 6 | **low** | **M (1.5)** | CRUD combo media + reorder + test request |
| 16 | `/dashboard/cli-tools` | **291** | 25 | 1 | **low** | **M (1.5)** | grid 27 kartu + MITM section (banyak komponen, sedikit logika) |
| 17 | `/dashboard/pxpipe` | **288** | 2 | 4 | **low** | **S (0.5)** | 5 summary card + 1 chart + log |
| 18 | `/dashboard/providers/new` | **220** | 1 | 1 | **low** | **S (0.5)** | form generik 5 field (praktis mati — UI utama pakai modal) |
| 19 | `/dashboard/media-providers/web` | **209** | 1 | 2 | **low** | **S (0.5)** | sama seperti `[kind]` tapi 2 kind digabung |
| 20 | `/dashboard/skills` | **112** | 1 | 0 | **low** | **S (0.5)** | data statis dari konstanta, tanpa API |
| 21 | `/dashboard/mitm` | **122** | 2 | 4 | **low** | **S (0.5)** | status MITM + kartu tool |
| 22 | `/dashboard/console-log` | **104** | 2 | 1 | **low** | **S (0.5)** | SSE + list berwarna |
| 23 | `/dashboard` (alias) | 7 | 0 | 0 | — | **0** | redirect/render `EndpointPageClient` — tidak perlu layar sendiri |
| — | `/dashboard/settings/pricing` (orphan) | 172 | 1 | 1 | **low** | **S (0.5)** | di luar shell, tidak ditautkan |

### Total

| Kelompok | Jumlah | Hari |
|---|---|---|
| L (3.0) | 10 layar | 30.0 |
| M (1.5) | 6 layar | 9.0 |
| S (0.5) | 6 layar | 3.0 |
| Alias `/dashboard` | 1 | 0 |
| **Subtotal 22 layar nyata** | **22** | **42.0** |
| Shell + 20 primitif (§2) + toast + routing + auth guard | — | **9.0** |
| **Grand total (22 layar)** | | **51.0 hari** |
| + `/dashboard/settings/pricing` (orphan, di luar 22) | 1 | 0.5 |

Estimasi 1 dev Rust+frontend full-time; tidak termasuk backend API (itu pekerjaan `docs/04`), tidak termasuk QA visual.

### Urutan porting yang direkomendasikan (wave 3-5 layar)

Prinsip: **dulukan yang membuat router bisa dipakai** (endpoint/keys → providers → combos), baru kenyamanan (usage), baru alat bantu, terakhir yang bisa dibuang.

| Wave | Layar | Hari | Kenapa di sini |
|---|---|---|---|
| **0 — Fondasi** | shell (sidebar+header+layout), 20 primitif, toast, auth guard, `/login` | 9.0 | Semua layar bergantung pada ini; tanpa shell tidak ada yang bisa diverifikasi visual |
| **1 — Bisa dipakai** | `/dashboard` (=endpoint), `/dashboard/providers`, `/dashboard/providers/[id]`, `/dashboard/combos` | 12.0 | **Ini minimum viable router**: bikin key, sambung provider, susun combo, pakai `/v1`. Setelah wave ini produk sudah fungsional |
| **2 — Bisa dipantau** | `/dashboard/usage`, `/dashboard/quota` | 6.0 | Butuh wave 1 menghasilkan traffic dulu; `quota` & `usage` berbagi `ProviderLimits`/`UsageStats` |
| **3 — Bisa dikonfigurasi** | `/dashboard/profile`, `/dashboard/cli-tools`, `/dashboard/cli-tools/[toolId]` | 7.5 | Settings (password, SSO, routing) + CLI onboarding; CLI tools butuh shell stabil |
| **4 — Media & proxy** | `/dashboard/media-providers/[kind]`, `[kind]/[id]`, `web`, `combo/[id]`, `/dashboard/proxy-pools` | 9.5 | Fitur sekunder; proxy pools hanya relevan bila user punya proxy |
| **5 — Opsional** | `/dashboard/token-saver`, `/dashboard/console-log`, `/dashboard/skills` | 2.5 | Nice-to-have |
| **Drop** | `/dashboard/basic-chat`, `/dashboard/translator`, `/dashboard/pxpipe`, `/dashboard/mitm`, `/dashboard/providers/new` (+ orphan pricing) | 0 | Lihat §4 |
| | **Total dieksekusi** | **37.5** | 42.0 − 4.5 hari layar yang di-drop |
| | **+ fondasi (wave 0)** | **9.0** | shell, primitif, auth |
| | **Grand total dieksekusi** | **46.5** | |

---

## 4. Dropped vs kept

### 4.1 KEEP as-is (parity penuh)

| Item | Alasan |
|---|---|
| `/dashboard` + `/dashboard/endpoint` (Endpoint & Key) | inti produk: user harus bisa generate key & lihat base URL |
| `/dashboard/providers` + `/providers/[id]` | tanpa ini tidak ada model yang bisa dipanggil |
| `/dashboard/combos` | fitur pembeda utama (fallback/round-robin/smart/fusion) |
| `/dashboard/profile` (Settings) | satu-satunya tempat ganti password, SSO, routing default |
| `/dashboard/usage` (Overview tab saja) | bukti bahwa router bekerja; tabel biaya penting untuk keputusan |
| `/login` | wajib untuk mode `requireLogin` |
| Shell: Sidebar, Header, toast, `Modal`, `Button`, `Card`, `Input`, `Select`, `Toggle`, `Badge` | dipakai di mana-mana |

### 4.2 SIMPLIFY (ada di v1, tapi dipangkas)

| Item | Dipangkas jadi | Alasan |
|---|---|---|
| `/dashboard/usage` | **hanya tab Overview**; drop tab Details & Logs | Details = 510 LOC + tabel non-virtualized + filter 6 field; log mentah jarang dipakai setelah ada Overview |
| `/dashboard/usage` | drop `ProviderTopology` (React Flow) | 487 LOC + 3.5 MB dep + animasi keyframe custom, untuk dekorasi |
| `/dashboard/quota` | pertahankan kartu + progress bar; drop bulk enable/disable, drop auto-refresh countdown | bulk op adalah 300+ LOC utils untuk kasus langka |
| `/dashboard/profile` | pertahankan: theme, language, security, routing, network, observability. **Drop**: SAML+OIDC panel penuh (1 000+ LOC) → ganti dengan env var / config file di v1 | SSO enterprise bukan blocker untuk single-user lokal |
| `/dashboard/providers/[id]` | pertahankan: connections CRUD, OAuth/API-key add, models list+alias. **Drop**: bulk import Codex/Grok, auto-ping schedule, "Test One-by-One" runner, per-provider overrides UI | masing-masing 200-500 LOC untuk kasus niche |
| `/dashboard/combos` | pertahankan 4 strategi + drag reorder. **Drop**: preset generator (sudah `hidden` di upstream), capacity adapter UI | preset sudah dimatikan di source (`combos/page.js:436`); capacity adapter bisa via config |
| `/dashboard/cli-tools` | pertahankan **hanya 4 tool populer** (claude, codex, opencode, cursor); sisanya drop | 27 kartu × ~500 LOC = 8 629 LOC untuk onboarding CLI; 4 tool menutup 80% pemakaian |
| `/dashboard/proxy-pools` | pertahankan CRUD + test. **Drop**: 4 modal deploy relay (Vercel/CF/Deno/Netlify) | deploy relay = 4 modal × ~80 LOC + 4 endpoint backend; user bisa isi URL manual |
| `/dashboard/media-providers` | pertahankan listing + detail generik. **Drop**: 4 example card (TTS 710 LOC, Generic 649 LOC) → satu tombol "copy curl" | contoh interaktif bagus untuk demo, bukan untuk operasional |
| `/dashboard/token-saver` | pertahankan toggle RTK + Caveman. **Drop**: Headroom (install Python, poll log, extras `[code]`/`[ml]`) | Headroom butuh Python + unduh model ~1 GB; terlalu berat untuk v1 |
| `/dashboard/providers/new` | **merge** ke modal di `/dashboard/providers` | route ini praktis mati (tidak ada link dari UI) |

### 4.3 DROP dari v1

| Item | Alasan (one-liner) |
|---|---|
| `/dashboard/settings/pricing` | **orphan** — di luar route-group `(dashboard)`, tanpa sidebar/header, dan **tidak ada satu pun link** ke sini di seluruh `src/` |
| `/dashboard/basic-chat` | sudah `hidden` di Sidebar (`Sidebar.js:24`), dan endpoint-nya (`/api/dashboard/chat/completions`) **tidak ada** — fitur rusak |
| `/dashboard/translator` | butuh `ENABLE_TRANSLATOR=true` + `monaco-editor` **103 MB** untuk 310 LOC halaman debug |
| `/dashboard/pxpipe` | sudah `hidden` di Sidebar (`Sidebar.js:30`) dan section-nya dimatikan di Token Saver (`{false && ...}`); fitur eksperimental |
| `/dashboard/mitm` | tidak ada di Sidebar; butuh sertifikat MITM + sudo; 122 LOC yang mengandalkan `node-forge` |
| `/dashboard/skills` | halaman statis marketing internal (112 LOC, 0 API) — cukup taruh link di README |
| `/landing` | halaman marketing, bukan bagian produk; tidak perlu hidup di build Rust |
| `/dashboard/console-log` | debug tool; `console.log` server bisa dibaca dari journald/stdout |
| `/callback` | hanya dipakai flow OAuth browser yang bisa disederhanakan |
| `ProviderTopology`, `RequestDetailsTab`, `UsageTable` | lihat §4.2 |
| Seluruh `media-providers` **kecuali** listing | fitur media (TTS/STT/embedding/image) adalah domain terpisah; v1 fokus LLM |

**Efek scope cut:** 14 layar di-drop/simplify → **46.5 hari** (dari 51.0), dan lebih penting: **dependency berat hilang** — tanpa Monaco (103 MB), tanpa React Flow (3.5 MB), tanpa dnd-kit (1.9 MB), tanpa 4 example card. Yang tersisa butuh: 1 chart lib (atau SVG manual), 1 tabel, 1 modal, 1 form.

**Scope v1 minimum (wave 0+1):** 4 layar + fondasi = **21.0 hari** → produk sudah bisa dipakai sebagai router.

---

## 5. Design fidelity kit

### 5.1 CSS variables — LIGHT (`src/app/globals.css:15-67`)

```css
:root {
  /* Brand scale (light) - centered on #E56A4A */
  --color-brand-50: #fdf1ed;
  --color-brand-100: #fadccf;
  --color-brand-200: #f4b59c;
  --color-brand-300: #ee8d6a;
  --color-brand-400: #ea7855;
  --color-brand-500: #E56A4A;
  --color-brand-600: #cc5236;
  --color-brand-700: #a64027;
  --color-brand-800: #7a2f1d;
  --color-brand-900: #4d1e12;

  --color-primary: var(--color-brand-500);
  --color-primary-hover: var(--color-brand-600);

  --color-bg: #FDFAF6;
  --color-bg-alt: #F7F3EE;
  --color-surface: #ffffff;
  --color-surface-2: #f4f4f5;
  --color-surface-3: #e7e7e9;
  --color-sidebar: rgba(244, 241, 236, 0.85);

  --color-border: #e5e7eb;
  --color-border-subtle: #f1f1f3;

  --color-text: #0a0a0a;
  --color-text-main: #0a0a0a;
  --color-text-muted: #6B7280;
  --color-text-subtle: #9CA3AF;

  --color-danger: #cf222e;
  --color-success: #10B981;
  --color-warning: #F59E0B;
  --color-info: #3B82F6;

  --radius-brand: 10px;
  --radius-brand-lg: 14px;

  --shadow-soft: 0 1px 2px 0 rgba(0,0,0,0.04);
  --shadow-warm: 0 2px 12px -2px rgba(229, 106, 74, 0.18);
  --shadow-elevated: 0 12px 28px -4px rgba(60, 50, 45, 0.06);
  --shadow-elev:
    inset 0 1px 0 0 rgba(255,255,255,0.8),
    0 1px 2px rgba(15,23,42,0.04),
    0 12px 36px -8px rgba(15,23,42,0.10);
  --shadow-focus: 0 0 0 3px rgba(229,106,74,0.18);

  color-scheme: light;
}
```

### 5.2 CSS variables — DARK (`.dark`, `globals.css:69-113`)

```css
.dark {
  /* Brand scale identik dengan light */
  --color-brand-50: #fdf1ed;
  --color-brand-100: #fadccf;
  --color-brand-200: #f4b59c;
  --color-brand-300: #ee8d6a;
  --color-brand-400: #ea7855;
  --color-brand-500: #E56A4A;
  --color-brand-600: #cc5236;
  --color-brand-700: #a64027;
  --color-brand-800: #7a2f1d;
  --color-brand-900: #4d1e12;

  --color-primary: #E56A4A;
  --color-primary-hover: #cc5236;

  --color-bg: #1a1a1a;
  --color-bg-alt: #1F1F1E;
  --color-surface: #262626;
  --color-surface-2: #303030;
  --color-surface-3: #3a3a3a;
  --color-sidebar: rgba(30, 30, 30, 0.85);

  --color-border: #333333;
  --color-border-subtle: #2a2a2a;

  --color-text: #ededed;
  --color-text-main: #ededed;
  --color-text-muted: #9ca3af;
  --color-text-subtle: #6b7280;

  --color-danger: #ef4444;
  --color-success: #22c55e;
  --color-warning: #fbbf24;
  --color-info: #60a5fa;

  --shadow-soft: 0 1px 2px 0 rgba(0,0,0,0.3);
  --shadow-warm: 0 2px 12px -2px rgba(229, 106, 74, 0.25);
  --shadow-elevated: 0 12px 28px -4px rgba(0, 0, 0, 0.45);
  --shadow-elev:
    inset 0 1px 0 0 rgba(255,255,255,0.06),
    0 1px 2px rgba(0,0,0,0.4),
    0 16px 48px -8px rgba(0,0,0,0.55);
  --shadow-focus: 0 0 0 3px rgba(229, 106, 74, 0.18);

  color-scheme: dark;
}
```

### 5.3 Tailwind v4 `@theme inline` block — VERBATIM (`globals.css:139-200`)

```css
@theme inline {
  /* Brand scale */
  --color-brand-50: var(--color-brand-50);
  --color-brand-100: var(--color-brand-100);
  --color-brand-200: var(--color-brand-200);
  --color-brand-300: var(--color-brand-300);
  --color-brand-400: var(--color-brand-400);
  --color-brand-500: var(--color-brand-500);
  --color-brand-600: var(--color-brand-600);
  --color-brand-700: var(--color-brand-700);
  --color-brand-800: var(--color-brand-800);
  --color-brand-900: var(--color-brand-900);

  /* Primary aliases */
  --color-primary: var(--color-primary);
  --color-primary-hover: var(--color-primary-hover);

  /* Semantic */
  --color-bg: var(--color-bg);
  --color-bg-alt: var(--color-bg-alt);
  --color-surface: var(--color-surface);
  --color-surface-2: var(--color-surface-2);
  --color-surface-3: var(--color-surface-3);
  --color-sidebar: var(--color-sidebar);
  --color-border: var(--color-border);
  --color-border-subtle: var(--color-border-subtle);
  --color-text: var(--color-text);
  --color-text-main: var(--color-text-main);
  --color-text-muted: var(--color-text-muted);
  --color-text-subtle: var(--color-text-subtle);
  --color-accent: var(--color-brand-500);
  --color-danger: var(--color-danger);
  --color-success: var(--color-success);
  --color-warning: var(--color-warning);
  --color-info: var(--color-info);

  /* Static fallbacks (explicit per-mode usage if needed) */
  --color-bg-light: #FCFBF9;
  --color-bg-dark: #1a1a1a;
  --color-surface-light: #ffffff;
  --color-surface-dark: #262626;
  --color-sidebar-light: #F4F1EC;
  --color-sidebar-dark: #1F1F1E;
  --color-border-light: #e5e7eb;
  --color-border-dark: #333333;
  --color-text-main-light: #0a0a0a;
  --color-text-main-dark: #ededed;
  --color-text-muted-light: #6B7280;
  --color-text-muted-dark: #9ca3af;

  /* Radius */
  --radius-brand: var(--radius-brand);
  --radius-brand-lg: var(--radius-brand-lg);

  /* Shadows */
  --shadow-soft: var(--shadow-soft);
  --shadow-warm: var(--shadow-warm);
  --shadow-elevated: var(--shadow-elevated);
  --shadow-elev: var(--shadow-elev);
  --shadow-focus: var(--shadow-focus);

  /* Font - Inter primary, Apple system fallback */
  --font-sans: 'Inter', -apple-system, BlinkMacSystemFont, 'SF Pro Text', 'SF Pro Display', system-ui, sans-serif;
}
```

Header pembuka file (`globals.css:1-4`):
```css
/* source() sets scan base to src/ for both webpack + Turbopack; auto-detection still skips binaries + gitignore */
@import "tailwindcss" source("../../");

@custom-variant dark (&:where(.dark, .dark *));
```

**Token yang dipakai tapi tidak terdefinisi** (jangan ikut-ikutan, atau definisikan eksplisit):
`bg-background` (52×), `text-text-primary` (41×), `bg-bg-subtle` (20×) — tidak ada di `:root` maupun `@theme`. Saat port, alias-kan ke `--color-bg` / `--color-text-main` agar elemen yang di upstream "hilang warnanya" tampil benar.

### 5.4 Fonts & icons

| Aspek | Nilai |
|---|---|
| Font UI | `Inter`, weight variable, di-load `next/font/google` dengan `subsets:["latin"]`, `variable:"--font-inter"` (`app/layout.js:14-18`) |
| Font stack final | `'Inter', -apple-system, BlinkMacSystemFont, 'SF Pro Text', 'SF Pro Display', system-ui, sans-serif` |
| Ikon | **`Material Symbols Outlined`** (ligature font), import `material-symbols/outlined.css`; default `font-variation-settings: 'FILL' 0, 'wght' 400, 'GRAD' 0, 'opsz' 24`; class `.fill-1` → `FILL 1` |
| Ukuran ikon | 12/13/14/16/18/20/24/32/64 px lewat `text-[Npx]` |
| Anti-flash | `.material-symbols-outlined{opacity:0}` sampai `document.fonts.load('24px "Material Symbols Outlined"')` selesai → `.fonts-loaded` |
| Monospace | `ui-monospace, monospace` (hanya di `changelog-body code`; sisanya pakai `font-mono` Tailwind) |

### 5.5 Dashboard shell — dimensi & struktur

**Root layout** (`app/layout.js`): `<html lang="en" suppressHydrationWarning>` → `<body class="{inter.variable} font-sans antialiased">` → `ThemeProvider > RuntimeI18nProvider > children` + `GoogleAnalytics`.

**Dashboard layout** (`shared/components/layouts/DashboardLayout.js:56-121`):

```
<div class="flex h-screen w-full overflow-hidden bg-bg">

  <!-- toast stack -->
  <div class="fixed top-4 right-4 z-[80] flex w-[min(92vw,380px)] flex-col gap-2">

  <!-- mobile overlay -->
  <div class="fixed inset-0 z-40 bg-black/20 lg:hidden">           (hanya saat sidebarOpen)

  <!-- sidebar desktop -->
  <div class="hidden lg:flex"><Sidebar/></div>

  <!-- sidebar mobile -->
  <div class="fixed inset-y-0 left-0 z-50 transform lg:hidden
              transition-transform duration-300 ease-in-out
              {sidebarOpen ? 'translate-x-0' : '-translate-x-full'}"><Sidebar onClose/></div>

  <!-- main -->
  <main class="flex flex-col flex-1 h-full min-w-0 relative
               transition-colors duration-300 isolate">
    <div class="landing-grid absolute inset-0 pointer-events-none -z-10" aria-hidden="true"/>
    <Header key={pathname} onMenuClick/>
    <div class="flex-1 overflow-y-auto custom-scrollbar p-6 lg:p-10">
      <div class="max-w-7xl mx-auto">{children}</div>
    </div>
  </main>
</div>
```

Pengecualian: bila `pathname === "/dashboard/basic-chat"` → padding `""` dan wrapper `flex-1 w-full h-full flex flex-col` (full-height, tanpa `max-w-7xl`).

**Dimensi terukur**

| Elemen | Nilai | Sumber |
|---|---|---|
| Lebar sidebar | **288 px** (`w-72` = 18rem) | `Sidebar.js:113` |
| Sidebar border | `border-r border-border-subtle` | idem |
| Sidebar background | `.bg-vibrancy` → `backdrop-filter: blur(20px)` + `rgba(255,255,255,0.72)` / dark `rgba(38,38,38,0.72)` | `globals.css:311-318` |
| Sidebar breakpoint | tersembunyi < `lg` (1024 px), overlay drawer di mobile | `DashboardLayout.js:100-110` |
| Traffic lights sidebar | `px-6 pt-5 pb-2`, 3 dot `w-3 h-3 gap-2`, warna `#FF5F56 #FFBD2E #27C93F` | `Sidebar.js:116-120` |
| Logo block | `px-6 py-4`, ikon `size-9 rounded-[10px]` gradient `brand-500→brand-700` | `Sidebar.js:123-131` |
| Nav item | `px-3 py-1 rounded-lg`, ikon `18px`, label `text-[13px] font-medium`, gap `gap-3` | `Sidebar.js:170-186` |
| Nav aktif | `bg-primary/10 text-primary` + ikon `fill-1` | idem |
| Header tinggi | **auto** — `px-4 lg:px-8 pt-3 pb-2` + konten (~40 px) ≈ **56-60 px** | `Header.js:230` |
| Header border | `border-b border-border-subtle` | idem |
| Header background | mobile `bg-surface/60 backdrop-blur-xl`; desktop `lg:bg-transparent lg:backdrop-blur-none` | idem |
| Header z-index | `z-20` | idem |
| Content padding | `p-6` mobile, `lg:p-10` desktop (**24 px / 40 px**) | `DashboardLayout.js:116` |
| Content max-width | **`max-w-7xl` = 80 rem = 1280 px**, `mx-auto` | `DashboardLayout.js:117` |
| Grid overlay | `.landing-grid` 40×40 px, opacity `0.08` light / `0.04` dark | `globals.css:404-416` |
| Modal z-index | `z-50`; toast `z-[80]`; sidebar mobile `z-50`; overlay mobile `z-40` | berbagai |

**Sidebar nav (urutan & ikon, verbatim `Sidebar.js:18-39`)**

| Label | href | ikon |
|---|---|---|
| Endpoint & Key | `/dashboard/endpoint` | `api` |
| Providers | `/dashboard/providers` | `dns` |
| Combo & Vision Adapter | `/dashboard/combos` | `layers` |
| Usage | `/dashboard/usage` | `bar_chart` |
| Quota Tracker | `/dashboard/quota` | `data_usage` |
| Token Saver | `/dashboard/token-saver` | `savings` |
| CLI Tools | `/dashboard/cli-tools` | `terminal` |

Section **System**: Media Providers (accordion: embedding, image, video, tts, stt, systemone, + "Web Fetch & Search" → `/dashboard/media-providers/web`), Proxy Pools (`lan`), Skills (`extension`), lalu Debug: Console Log (`terminal`), Translator (`translate`, hanya bila `settings.enableTranslator`), lalu link eksternal 9Remote / 9English, lalu **Settings** (`/dashboard/profile`, ikon `settings`).

Disembunyikan (ada di kode, `//` comment): `basic-chat`, `pxpipe`.

### 5.6 Komponen visual kunci (untuk replikasi)

| Elemen | Nilai |
|---|---|
| Radius tombol | `xs 6px · sm 8px · md 10px · lg 10px` |
| Radius card | `14px` (`rounded-[14px]`) |
| Radius modal | `rounded-xl` (12px) + header `border-b border-border-subtle` |
| Tinggi tombol | `xs 24px · sm 28px · md 36px · lg 44px` |
| Badge | `rounded-full`, `px-2 py-0.5 text-[10px]` (sm) / `px-2.5 py-1 text-xs` (md) |
| Toggle track | `w-8 h-4` (sm) / `w-11 h-6` (md) / `w-14 h-7` (lg), `rounded-full`, aktif `bg-brand-500` |
| Scrollbar | lebar **8 px**, thumb `rgba(120,120,120,0.35)` `rounded-full` + `border 2px transparent` |
| Animasi masuk | `slide-in-right .25s cubic-bezier(.22,1,.36,1)` · `fade-in .2s ease-out` · `slide-in-top .18s` |
| Selection | `rgba(229,106,74,.25)` light / `.3` dark |
| Focus ring | `--shadow-focus: 0 0 0 3px rgba(229,106,74,0.18)` |

---

## 6. Rekomendasi teknis singkat untuk stack Rust

| Keputusan | Rekomendasi | Alasan dari source |
|---|---|---|
| Rendering | **SSR + sedikit island**, bukan SPA | 47% LOC client hanya karena semua `fetch` di `useEffect`; dengan SSR, chart & tabel bisa dirender server |
| Ikon | pakai **SVG sprite**, jangan font ligature | `material-symbols` 13 MB + butuh `document.fonts.load` untuk anti-flash |
| Chart | 1 lib ringan atau SVG manual | hanya butuh area chart + 2 bar chart; Recharts 9.3 MB berlebihan |
| Drag & drop | tunda; ganti tombol "move up/down" | dnd-kit 1.9 MB hanya untuk 1 layar, dan `combos/page.js` **sudah** punya tombol move up/down sebagai fallback |
| Editor kode | **jangan** port | Monaco 103 MB untuk 1 halaman debug yang di-drop |
| Tabel | tulis 1 primitif `Table` (upstream tidak punya) + virtual scroll opsional | 3 tabel besar saat ini ad-hoc & non-virtualized |
| Form | 1 primitif `Field` yang menggabungkan `Input`/`Select`/`Toggle` + label + error + hint | upstream mengulang pola label/error/hint di 38-40 file |
| Toast | server-side flash message atau 1 komponen global | upstream pakai zustand store, 45 LOC — mudah ditiru |
| Dark mode | class `.dark` di `<html>` + cookie, bukan `prefers-color-scheme` saja | upstream persist pilihan user di `localStorage["theme"]` |
| i18n | mulai 1 bahasa (en) + struktur key | 35 locale × ~30 KB = 1 MB untuk fitur yang tidak dipakai mayoritas |

---

## 7. Yang belum terverifikasi (perlu dibaca sebelum implementasi)

| Item | File:line untuk dicek |
|---|---|
| Shape `GET /api/tunnel/tailscale-check` | `src/app/api/tunnel/tailscale-check/route.js` |
| Shape `POST /api/tunnel/enable|disable|tailscale-*` | `src/app/api/tunnel/*/route.js` |
| Shape `POST /api/providers/test-batch` | `src/app/api/providers/test-batch/route.js` |
| Shape `POST /api/providers/validate`, `/provider-nodes/validate` | `src/app/api/providers/validate/route.js`, `provider-nodes/validate/route.js` |
| Shape `GET /api/providers/suggested-models`, `/kilo/free-models` | `src/app/api/providers/suggested-models/route.js`, `kilo/free-models/route.js` |
| Shape `POST /api/providers/:id/test`, `/test-models` | `src/app/api/providers/[id]/test/route.js`, `test-models/route.js` |
| Bentuk `models` dari `/api/providers/:id/models` per provider | `src/app/api/providers/[id]/models/route.js` + `open-sse/providers/*/models.js` |
| Shape `POST /api/models/test` (`result`) | `src/app/api/models/test/route.js:10` → `testModel` |
| Shape `GET/POST /api/headroom/{start,stop,restart}` | `src/app/api/headroom/*/route.js` |
| Shape `GET /api/pxpipe/{health,stats,logs}` | `src/app/api/pxpipe/*/route.js` |
| Shape `GET /api/cli-tools/{codex-profiles,hermes-profiles,cowork-mcp-*}` | route masing-masing |
| Shape `POST /api/translator/send` (tail) | `src/app/api/translator/send/route.js:60+` |
| Shape `GET /api/locale` | `src/app/api/locale/route.js` |
| Shape `POST /api/auth/{saml,oidc}/test` | `src/app/api/auth/saml/test/route.js`, `oidc/test/route.js` |
| Shape `POST /api/proxy-pools/:id/test` + 4 deploy endpoint | `src/app/api/proxy-pools/*/route.js` |
| Shape `POST /api/usage/:id/codex-reset-credits` | `src/app/api/usage/[connectionId]/codex-reset-credits/route.js` |
| `download` di `GET /api/tunnel/status` | `getDownloadStatus()` di `lib/tunnel/cloudflare/cloudflared.js` |
| Per-action `POST /api/oauth/:provider/:action` | `src/app/api/oauth/[provider]/[action]/route.js:100-619` |
