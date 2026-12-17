# 03 — UI INVENTORY: `9router` upstream

Sumber: `git clone --depth 1 https://github.com/decolua/9router.git upstream-ui` → commit **`1fe586b` — "# v0.5.112 (2026-10-28)"**.
Semua fakta di bawah dibaca dari file nyata di `upstream-ui/`. Tidak ada route/endpoint yang dikarang; yang tidak terverifikasi ditandai `UNVERIFIED`.
Clone bersih, `upstream-ui/` **tidak dimodifikasi** (read-only inspection).

Catatan struktur penting: **tidak ada `app/` di root**. App Router hidup di **`src/app/`**, dan dashboard berada di route-group **`src/app/(dashboard)/dashboard/**`** (bukan `app/dashboard/**`). Tidak ada `pages/` sama sekali.

---

## 1. Stack facts

`upstream-ui/package.json` (name `9router-app`, version `0.5.112`, private).

| Dependency | Version (verbatim) | Role | Weight |
|---|---|---|---|
| `next` | `^16.4.2` | framework (App Router, RSC, `output: "standalone"`) | **sangat berat** — 207 MB di `node_modules` |
| `react` / `react-dom` | `19.2.4` (pinned, bukan caret) | UI runtime | ringan (252 KB / 7.1 MB) |
| `tailwindcss` | `^4` (devDep) | styling | Tailwind **v4, CSS-first** |
| `@tailwindcss/postcss` | `^4.1.18` | PostCSS plugin v4 | ringan |
| `postcss` | `^8.5.6` | pipeline | ringan |
| `zustand` | `^5.0.10` | state (7 store, 260 LOC total) | ringan (260 KB) |
| `@monaco-editor/react` + `monaco-editor` | `^4.7.0` / `^0.57.0` | code editor (translator page) | **paling berat** — 103 MB |
| `recharts` | `^3.7.0` | chart (4 file) | berat — 9.3 MB |
| `@xyflow/react` | `^12.10.1` | graph/topology (React Flow) | berat — 3.5 MB |
| `@dnd-kit/core` `modifiers` `sortable` `utilities` | `^6.3.1` / `^9.0.0` / `^10.0.0` / `^3.2.2` | drag-drop (combos only) | sedang — 1.5 MB + 364 KB |
| `material-symbols` | `^0.44.6` | **icon library** (ligature font, bukan lucide/heroicons) | 13 MB font asset |
| `marked` | `^18.0.1` | markdown (changelog modal) | 568 KB |
| `sql.js` | `^1.14.1` | DB fallback (browser/WASM SQLite) | 30 MB |
| `better-sqlite3` | `^12.6.2` (optional) | DB native | 13 MB |
| `@node-saml/node-saml` | `^5.1.0` | SAML SSO backend | berat (server-side) |
| `jose` | `^6.1.3` | JWT (dashboard session) | 412 KB |
| `bcryptjs` | `^3.0.3` | password hash | 140 KB |
| `node-forge` | `^1.3.3` | MITM cert generation | 1.8 MB |
| `undici` | `^7.30.1` | HTTP client | 2.1 MB |
| `@aws-sdk/credential-providers` | `^3.1135.0` (optional) | Bedrock profile/SSO creds | 5.4 MB |
| `@next/third-parties` | `^16.2.9` | Google Analytics (`G-LC959F603F`) | kecil |
| `bcryptjs`, `uuid ^13`, `chalk`, `enquirer`, `ora`, `open ^11`, `confbox`, `node-machine-id`, `socks-proxy-agent`, `prop-types`, `ws`, `ajv` | — | CLI/utility/server | kecil–sedang |

**Tidak ada** shadcn/ui, Radix UI, `class-variance-authority`, `clsx`, atau `tailwind-merge` — nol hasil grep di `package.json` maupun `src/`. Semua komponen adalah **hand-rolled** di `src/shared/components/` dengan util `cn()` buatan sendiri (`src/shared/utils/cn.js`).
**Tidak ada** TanStack Query / SWR / axios — data-fetching 100% `fetch()` mentah di `useEffect`.
**Tidak ada** next-intl / react-i18next — i18n custom (`src/i18n/runtime.js`, 177 LOC, 35 locale, JSON literal di `public/i18n/literals/*.json`).
**Tidak ada** library virtualisasi (react-window/tanstack-virtual/virtuoso) → tabel besar tidak di-virtualize.

`node_modules` penuh = **743 MB**. Runtime: `.nvmrc` = `22.23.4`.

---

## 2. Route map

Auth: dijaga `src/proxy.js` → `src/dashboardGuard.js`. Aturan (dashboardGuard.js:241-280): `/dashboard/**` butuh JWT cookie `auth_token` **kecuali** `settings.requireLogin === false`. `/api/**` deny-by-default kecuali allow-list publik (dashboardGuard.js:24-33).

| Path | File | Purpose (1 baris) | Auth | Chrome |
|---|---|---|---|---|
| `/` | `src/app/page.js` | redirect ke `/dashboard` | redirect | standalone |
| `/login` | `src/app/login/page.js` | form password / tombol SAML / OIDC + reset password | **public** | standalone (AuthLayout) |
| `/callback` | `src/app/callback/page.js` | halaman OAuth callback (`postMessage` ke opener) | public | standalone |
| `/landing` | `src/app/landing/page.js` | marketing page (hero, flow animation, features) | public | standalone |
| `/dashboard` | `src/app/(dashboard)/dashboard/page.js` | **= Endpoint & Key** (render `EndpointPageClient`) | protected | dashboard |
| `/dashboard/endpoint` | `.../dashboard/endpoint/page.js` | duplikat route Endpoint & Key | protected | dashboard |
| `/dashboard/providers` | `.../dashboard/providers/page.js` | daftar semua provider per kategori | protected | dashboard |
| `/dashboard/providers/new` | `.../providers/new/page.js` | form tambah koneksi provider generik | protected | dashboard |
| `/dashboard/providers/[id]` | `.../providers/[id]/page.js` | detail provider: connections + models | protected | dashboard |
| `/dashboard/combos` | `.../dashboard/combos/page.js` | daftar & editor combo LLM + vision adapter | protected | dashboard |
| `/dashboard/usage` | `.../dashboard/usage/page.js` | Overview / Details tab (tab `logs` ada di kode tapi tak ada di kontrol) | protected | dashboard |
| `/dashboard/quota` | `.../dashboard/quota/page.js` | Quota Tracker (render `ProviderLimits`) | protected | dashboard |
| `/dashboard/token-saver` | `.../token-saver/page.js` | toggle RTK / Headroom / Caveman / Ponytail / custom prompt | protected | dashboard |
| `/dashboard/cli-tools` | `.../cli-tools/page.js` | grid kartu 27 CLI tool + MITM tools | protected | dashboard |
| `/dashboard/cli-tools/[toolId]` | `.../cli-tools/[toolId]/page.js` | detail konfigurasi 1 CLI tool (`notFound()` bila id invalid) | protected | dashboard |
| `/dashboard/media-providers/[kind]` | `.../media-providers/[kind]/page.js` | listing provider per kind (embedding/image/video/tts/stt/systemone) | protected | dashboard |
| `/dashboard/media-providers/[kind]/[id]` | `.../[kind]/[id]/page.js` | detail provider media + contoh request | protected | dashboard |
| `/dashboard/media-providers/web` | `.../media-providers/web/page.js` | gabungan Web Fetch & Search | protected | dashboard |
| `/dashboard/media-providers/combo/[id]` | `.../media-providers/combo/[id]/page.js` | editor combo media (webSearch/webFetch/image/tts) | protected | dashboard |
| `/dashboard/proxy-pools` | `.../proxy-pools/page.js` | CRUD proxy pool + deploy relay (Vercel/CF/Deno/Netlify) | protected | dashboard |
| `/dashboard/skills` | `.../skills/page.js` | daftar "Agent Skills" statis + copy link | protected | dashboard |
| `/dashboard/mitm` | `.../mitm/page.js` | MITM proxy control (tidak ada di sidebar) | protected | dashboard |
| `/dashboard/pxpipe` | `.../pxpipe/page.js` | Pxpipe stats/logs (tidak ada di sidebar) | protected | dashboard |
| `/dashboard/translator` | `.../translator/page.js` | debug 7-tahap translasi + Monaco diff | protected + `settings.enableTranslator` | dashboard |
| `/dashboard/console-log` | `.../console-log/page.js` | live server console via SSE | protected | dashboard |
| `/dashboard/basic-chat` | `.../basic-chat/page.js` | chat playground (hidden dari sidebar) | protected | dashboard (full-height) |
| `/dashboard/profile` | `.../profile/page.js` | **Settings** (theme, language, security, SSO, routing, network, observability, DB) | protected | dashboard |
| `/dashboard/settings/pricing` | `src/app/dashboard/settings/pricing/page.js` | Pricing Settings — **di luar route-group `(dashboard)`** → tanpa sidebar/header, dan tidak ada link ke sini dari mana pun | protected | **standalone** (orphan) |

`/dashboard/settings/pricing` berada di `src/app/dashboard/settings/pricing/` (tanpa kurung) sehingga tidak memakai `(dashboard)/layout.js`. Header/`Sidebar` tidak menautkannya (`grep "settings/pricing"` → 0 hasil di `src/`).

---

## 3. Screen parity checklist

23 route dashboard di bawah `(dashboard)/dashboard`. Dihitung per **layar** (route) = **23**, ditambah sub-view/tab/modal sebagai item terpisah di bawah tiap layar.

### A. Endpoint & API Key (`/dashboard`, `/dashboard/endpoint`)

- [ ] **Endpoint & Key** — `dashboard/endpoint/EndpointPageClient.js` (1336 LOC) — kartu "API Endpoint": baris Local, Cloudflare Tunnel, Tailscale; tombol copy; status badge reachable
- [ ] Sub-view: Tunnel enable/disable modal (persetujuan risiko) — `EndpointPageClient.js:1177,1221`
- [ ] Sub-view: Tailscale modal (check → install dengan progress log → connect → stop) — `:1238-1303`
- [ ] Sub-view: Security banner "endpoint exposed without API key" — `:928-977` + `components/SecurityWarning.js`
- [ ] Sub-view: Toggle "Tunnel dashboard access"
- [ ] Sub-view: tabel **API Keys** (list, mask/reveal, copy, toggle aktif, hapus) — `:978-1100`
- [ ] Modal: **Create API Key** (input nama) — `:1108`
- [ ] Modal: **API Key Created** (tampilkan key sekali) — `:1142`
- [ ] Sub-komponen: **KeyAccessControls** — toggle "Restrict access" + badge allow-list combo/model via `ModelSelectModal` — `components/KeyAccessControls.js`
- [ ] Toggle global "Require API key"

### B. Providers (`/dashboard/providers`)

- [ ] **Providers list** — `dashboard/providers/page.js` (1047 LOC) — search dari `headerSearchStore` + filter status (`all/active/error/...`)
- [ ] Section: **Custom Providers (OpenAI/Anthropic Compatible)** + tombol "Add Anthropic Compatible" / "Add OpenAI Compatible"
- [ ] Section: **OAuth Providers** (grid kartu) + `ModelAvailabilityBadge` + "Test All"
- [ ] Section: **Free Tier Providers** + "Test All"
- [ ] Section: **API Key Providers** + "Test All"
- [ ] Section: **Web Cookie Providers** (kondisional, `webCookieEntries`)
- [ ] Modal: **AddCompatibleModal** (OpenAI compatible) — `providers/components/AddCompatibleModal.js`
- [ ] Modal: **Add Anthropic Compatible** (inline di page, `setShowAddAnthropicCompatibleModal`)
- [ ] Per-kartu: toggle enable/disable provider, badge jumlah connected/error, batch test (`/api/providers/test-batch`)

### C. Provider detail (`/dashboard/providers/[id]`)

- [ ] **Provider detail** — `providers/[id]/page.js` (2006 LOC — file terbesar di repo)
- [ ] Header: ikon, nama, jumlah connection, link "Get API Key"/"Sign up"
- [ ] Banner: deprecated / notice / kind notice
- [ ] Card **Connections**: list `ConnectionRow` (status, cooldown timer, test, edit, delete, select bulk)
- [ ] Connections toolbar: "Apply Proxy" (bulk proxy pool), "Delete Selected", "Test Connection One-by-One" + Stop
- [ ] Connections toolbar: **Round Robin** toggle + Sticky limit input
- [ ] Modal **AddApiKeyModal** (API key / cookie / credential form) — `AddApiKeyModal.js` (507 LOC)
- [ ] Modal **OAuthModal** (browser / device-code / proxy flow) — `shared/components/OAuthModal.js` (1013 LOC)
- [ ] Modal turunan OAuth: **KiroAuthModal**, **KiroSocialOAuthModal**, **CursorAuthModal**, **ZedAuthModal**, **XiaomiMimoAuthModal**, **IFlowCookieModal**, **GitLabAuthModal**, **WebLoginButton** (browser cookie)
- [ ] Modal **BulkImportCodexModal** / **BulkImportGrokCliModal**
- [ ] Modal **EditConnectionModal** (priority, proxy, name)
- [ ] Card **OpenAI/Anthropic Compatible Details** (baseUrl, apiType, EditCompatibleNodeModal, CompatibleModelsSection)
- [ ] Card **Per-provider overrides** (custom headers / connect timeout) — `CustomConfigCard.js`
- [ ] Card **Available Models**: search, chip model + `CapacityBadges`, thinking-level selector, copy name
- [ ] Model list: `ModelRow` (enable/disable, alias, test ping, delete), `PassthroughModelsSection`
- [ ] Model list: custom models (add/edit/delete) → `AddCustomModelModal`
- [ ] Model list: "Suggested models from provider API" (import), "Import Qoder models", "Import Cline /models catalog"
- [ ] Model list: "Disabled models — restorable"
- [ ] Modal **AutoPingScheduleModal** (jadwal auto-ping quota)
- [ ] Modal **Risk Notice** (AG risk confirmation) — `:1988`
- [ ] Tombol **MinimaxLeaseButton** (lease-connect)

### D. Combos (`/dashboard/combos`)

- [ ] **Combo list** — `dashboard/combos/page.js` (1382 LOC) — search, select-all, bulk delete, bulk set strategy
- [ ] Kartu combo: nama, 3 model pertama + `CapacityBadges`, ctx/max output, badge strategi
- [ ] Per-combo controls: edit, duplicate/copy name, delete, drag handle (dnd-kit), move up/down
- [ ] Per-combo strategy selector: `fallback` / `round-robin` / `smart` (System One) / `fusion`
- [ ] Fusion: **Judge** picker (`ModelSelectModal`)
- [ ] Smart: **Router** picker + status badge + **SmartPolicyModal** (policy: smart/strict/per-turn/custom + confidence threshold)
- [ ] Modal **Create/Edit Combo** (`ComboFormModal` inline, `:1180-1365`): nama, daftar model drag-sortable, tambah model
- [ ] Card **Vision / Audio Capacity Adapter** (per-capability enable + roundRobin + model pool)
- [ ] Tombol "Configure in Media Providers" (cross-link)
- [ ] Preset generator (Cursor Default / Claude Default) — **disembunyikan** (`className="hidden"`, `:436`)

### E. Usage & Analytics (`/dashboard/usage`)

- [ ] **Usage — Overview** tab — `dashboard/usage/page.js` + `shared/components/UsageStats.js` (545 LOC)
- [ ] `OverviewCards`: 5 kartu (Requests, Input Tokens, Cached, Output Tokens, Cost)
- [ ] `ProviderTopology` (React Flow graph, animasi kame/plasma edge) — 487 LOC
- [ ] `RecentRequests` table (20 baris, sticky header, auto "time ago" tiap 1s)
- [ ] `UsageChart` (Recharts AreaChart; mode Tokens / Requests / Cost) — 4 file recharts
- [ ] `ProviderBarChart` + `TopModelsChart`
- [ ] `UsageTable` dengan selector view: model / provider / account / API key (+ sort by kolom)
- [ ] Period selector: today / 24h / 7d / 30d / 60d / all
- [ ] **Usage — Details** tab — `RequestDetailsTab.js` (510 LOC): filter provider/model/status/date, tabel 9 kolom, pagination, expand row
- [ ] **Usage — Logs** (`RequestLogger`) — ada di kode (`activeTab === "logs"`) tapi **tidak bisa dicapai** dari SegmentedControl (hanya overview/details); `tab=logs` via URL masih valid

### F. Quota Tracker (`/dashboard/quota`)

- [ ] **Quota Tracker** — `usage/components/ProviderLimits/index.js` (1697 LOC)
- [ ] Filter provider (dropdown dengan ikon), filter akun (status), sort (remaining / reset time)
- [ ] Toolbar: auto-refresh toggle + countdown 60s, "Refresh all", bulk enable/disable by quota, page size
- [ ] `ProviderLimitCard` + `QuotaProgressBar` + `QuotaTable` (Codex & Claude quota, reset credit)
- [ ] Modal: **Reset Claude limits** / **Reset Codex limit** — `:1553`
- [ ] Modal: **Codex/Claude reset credit expiry** — `:1246-1260`
- [ ] Modal: **Auto-ping schedule** (dari kartu akun) — `:1283`
- [ ] Aksi per akun: refresh quota, edit connection, delete connection, hide row
- [ ] Pagination akun (10/20/50/100/custom, max 500)

### G. Token Saver (`/dashboard/token-saver`)

- [ ] **Token Saver** — `TokenSaverClient.js` (1080 LOC)
- [ ] Card RTK: toggle "Compress tool output"
- [ ] Card Headroom: toggle + URL + timeout + modal Setup/Manage + extras `[code]`/`[ml]` install/uninstall + install log poll 1.5s
- [ ] Card Caveman: toggle + level chips (lite/full/ultra + wenyan 3 level, difilter per locale)
- [ ] Card Ponytail: toggle + level chips (lite/full/ultra)
- [ ] Card Custom system prompt: toggle + textarea
- [ ] Pxpipe section — **dimatikan** (`{false && ...}`, `:788`)

### H. CLI Tools (`/dashboard/cli-tools`)

- [ ] **CLI Tools grid** — `CLIToolsPageClient.js` (66 LOC) + `ToolSummaryCard`
- [ ] 27 tool: antigravity, kiro, claude, openclaw, codex, copilot, opencode, cowork, hermes, droid, cursor, cline, kilo, roo, continue, amp, qwen, deepseek-tui, jcode, grok-build, devin, opendesign, pi, omp, crush, forge, smelt, codewhale
- [ ] Section **MITM Tools** + `MitmLinkCard`
- [ ] **Tool detail** — `[toolId]/ToolDetailClient.js` (207 LOC) → dispatch ke 14 kartu: `ClaudeToolCard`, `CodexToolCard`, `DroidToolCard`, `OpenClawToolCard`, `HermesToolCard`, `OpenCodeToolCard`, `CoworkToolCard`, `ClineToolCard`, `KiloToolCard`, `DeepSeekTuiToolCard`, `JcodeToolCard`, `GrokBuildToolCard`, `CopilotToolCard`, `GenericCliToolCard` (+ `DefaultToolCard`, `AntigravityToolCard`, `MitmToolCard`)
- [ ] Tool detail elements: model mapping per slot, API key select (`ApiKeySelect`), base URL select (`BaseUrlSelect`), endpoint preset (`EndpointPresetControl`), copy command, "Clear", "Manual Configuration" modal, status badge

### I. Media Providers

- [ ] **Media kind listing** — `media-providers/[kind]/page.js` (289 LOC) — grid kartu provider per kind + toggle + badge status
- [ ] **Media provider detail** — `[kind]/[id]/page.js` (221 LOC) — header, notice, `ConnectionsCard`, `ModelsCard`, `ProviderInfoCard`, example card
- [ ] Example cards: `EmbeddingExampleCard`, `TtsExampleCard` (710 LOC), `SttExampleCard`, `GenericExampleCard` (649 LOC) — form + kirim request + tampilkan respons/audio
- [ ] **Web Fetch & Search** — `media-providers/web/page.js` (209 LOC) — gabungan 2 kind
- [ ] **Media combo editor** — `media-providers/combo/[id]/page.js` (412 LOC) — Settings (nama, round robin), Providers (picker + reorder), Test Example, Usage Logs
- [ ] Modal `AddCustomEmbeddingModal` (create/edit custom embedding node)

### J. Proxy Pools (`/dashboard/proxy-pools`)

- [ ] **Proxy Pools** — `proxy-pools/page.js` (1172 LOC) — list pool: nama, badge status/test/type/bound count, proxy URL, noProxy, last tested
- [ ] Bulk: select all, health check dengan progress, activate/deactivate/delete/clear
- [ ] Modal **Add/Edit Proxy Pool** (Name, Proxy URL, No Proxy, active)
- [ ] Modal **Batch Import Proxies**
- [ ] Modal **Deploy Vercel Relay** (token, project name)
- [ ] Modal **Deploy Cloudflare Relay** (account ID, API token, worker name)
- [ ] Modal **Deploy Deno Relay** (token, org domain, app name)
- [ ] Modal **Deploy Netlify Relay** (token, site name)

### K. Settings / Profile (`/dashboard/profile`)

- [ ] **Settings** — `profile/page.js` (1702 LOC)
- [ ] Card **Local Mode** + theme switcher (light/dark/system)
- [ ] Card **Language** (35 locale, `LanguageSwitcher`)
- [ ] Card **Security**: toggle Require login, form current/new/confirm password
- [ ] Card **Single Sign-On (SSO)** — accordion; tabs SAML 2.0 / OIDC; auth mode Password only / SSO only / Both
- [ ] SSO sub: IdP setup guidelines drawer, quick import, test connection (`/api/auth/saml/test`, `/api/auth/oidc/test`)
- [ ] Card **Routing Strategy**: Round Robin toggle, Sticky Limit, Combo Round Robin, Combo Sticky Limit, ringkasan teks
- [ ] Card **Network**: Outbound Proxy toggle + URL + No Proxy + "Test proxy URL" + Apply
- [ ] Card **Observability**: toggle Enable Observability
- [ ] Card **Database**: Export / Import DB (modal Confirm Password)
- [ ] Card **Account actions**: Shutdown, Logout
- [ ] Card **App Info** (versi, Local/Remote mode)

### L. Misc

- [ ] **Skills** — `skills/page.js` (112 LOC) — kartu "paste this to your AI", list skill + copy link, link GitHub
- [ ] **MITM** — `MitmPageClient.js` (117 LOC) + `MitmServerCard` + `MitmToolCard`
- [ ] **Pxpipe** — `PxpipeClient.js` (283 LOC) — 5 SummaryCard, chart 30 hari (recharts), history, logs
- [ ] **Translator** — `translator/page.js` (310 LOC) — 7 step Monaco editor side-by-side, meta badge, Save/Send/Translate
- [ ] **Console Log** — `ConsoleLogClient.js` (96 LOC) — SSE stream, warna per level
- [ ] **Basic Chat** — `BasicChatPageClient.js` (967 LOC) — model picker, streaming chat, markdown render

### M. Non-dashboard screens

- [ ] **Login** — `app/login/page.js` (271 LOC) — password form, tombol SAML/OIDC, banner status SSO, reset password
- [ ] **OAuth Callback** — `app/callback/page.js` (150 LOC) — Processing / Success / Copy-this-URL state
- [ ] **Landing** — `app/landing/page.js` + 8 komponen (708 LOC) — hero, FlowAnimation, HowItWorks, Features, GetStarted, Footer

---

## 4. Component inventory

### Folder (top-level) counts

| Folder | Files | LOC | Isi |
|---|---|---|---|
| `src/shared/components/` | 49 | 9 471 | primitives + modal auth + layout |
| `src/shared/components/layouts/` | 3 | 155 | `DashboardLayout`, `AuthLayout`, `index` |
| `src/app/(dashboard)/dashboard/cli-tools/components/` | 27 | 8 629 | 1 kartu per CLI tool + helper |
| `src/app/(dashboard)/dashboard/usage/components/` | 7 | 1 656 | chart, table, topology, request details (+ `ProviderLimits/` 4 file) |
| `src/app/(dashboard)/dashboard/providers/components/` | 6 | 1 560 | `ConnectionsCard`, `ModelsCard`, `AddCompatibleModal`, `WebLoginButton`, `ModelAvailabilityBadge`, `MinimaxLeaseButton` |
| `src/app/(dashboard)/dashboard/media-providers/[kind]/[id]/components/` | 5 | 2 074 | 4 example card + shared |
| `src/app/(dashboard)/dashboard/endpoint/components/` | 5 | 177 | `EndpointRow`, `KeyAccessControls`, `SecurityWarning`, `StatusAlert`, `Tooltip` |
| `src/app/landing/components/` | 8 | 708 | section marketing |

### 15 komponen paling sering dipakai / paling kompleks

| # | Component | LOC | Reuse (file yang mengimpor) | Fungsi |
|---|---|---|---|---|
| 1 | `Button` | 60 | **68** | 6 variant (primary/secondary/outline/ghost/danger/success) × 4 size (xs/sm/md/lg), ikon Material Symbols, loading state |
| 2 | `Card` | ~70 | **61** | container `rounded-[14px]` + shadow-soft/elev, padding none/xs/sm/md/lg, slot title/subtitle/icon/action |
| 3 | `Modal` (+`ConfirmModal`) | ~150 | **44** | overlay + traffic-lights, size sm→full, Escape close, body-scroll lock |
| 4 | `Select` | ~90 | **40** | native-select wrapper bertema |
| 5 | `Input` | ~70 | **38** | label + error + helper |
| 6 | `Badge` | ~50 | **27** | 6 variant + dot + icon, size sm/md/lg |
| 7 | `ModelSelectModal` | **882** | **23** | pemilih model: grouping per provider, search, filter `kindFilter`, live models, alias, no-auth provider — dipakai combos, endpoint key access, provider detail, CLI tools |
| 8 | `Toggle` | ~60 | **19** | switch role=switch, size sm/md/lg |
| 9 | `OAuthModal` | **1013** | 7 | state machine `waiting/input/success/error`, browser flow, device-code, proxy callback server, poll, exchange |
| 10 | `KiroAuthModal` / `ZedAuthModal` / `XiaomiMimoAuthModal` / `CursorAuthModal` | 595 / 415 / 399 / 212 | 7 gabungan | flow OAuth khusus provider (polling, cookie jar, social exchange) |
| 11 | `UsageStats` | **545** | 4 | komposit overview + SSE + 4 chart lazy |
| 12 | `Sidebar` | **463** | 1 (layout) | nav 7 item + accordion Media + System + Debug + Settings, badge update, panel update/shutdown |
| 13 | `Header` | **375** | 1 | judul/breadcrumb per pathname (regex match), search global, language, theme, menu |
| 14 | `HeaderMenu` / `LanguageSwitcher` / `ChangelogModal` | 100 / 192 / ~120 | 3 / 4 / 3 | menu grid (changelog/theme/shutdown/logout), 35 locale, markdown changelog (`marked` lazy) |
| 15 | `RequestLogger` | ~180 | 3 | tabel log request, auto-refresh 3s |

Lain yang menonjol: `PricingModal` (207), `EditConnectionModal` (389), `McpMarketplaceModal` (255), `SmartPolicyModal` (212), `ComboFormModal` (186), `AddCustomEmbeddingModal` (183), `Pagination` (150), `ProviderIcon` (fallback berantai PNG→SVG→text), `CapacityBadges`, `Tooltip`, `Loading` (Spinner/PageLoading/Skeleton/CardSkeleton), `SegmentedControl`, `Drawer`, `NoAuthProxyCard`, `ProviderInfoCard`, `NineRemoteButton`, `DonateModal`.

### "Hard to port" list (ke Rust/Leptos-Dioxus atau SSR lain)

| Komponen / fitur | Alasan |
|---|---|
| `ModelSelectModal` (882 LOC) | 12+ `useMemo` saling bergantung, merge live+static+alias+custom model, filter per kind, cache modul `useModelCaps` — state graph paling rumit di UI |
| `OAuthModal` (1013) + 4 auth modal provider | state machine async multi-cabang (browser/device-code/proxy/lease), polling interval, `postMessage` lintas window, session ledger `useRef` |
| `ProviderTopology` (487) | `@xyflow/react` + animasi CSS keyframes custom (kame/plasma), tick 1s, butuh React Flow atau reimplementasi canvas/SVG penuh |
| Combos editor (1382) | `@dnd-kit` sortable + 4 strategi (fallback/round-robin/smart/fusion) + capacity adapter + bulk ops |
| `ProviderLimits` (1697) + `utils.js` (855) | pagination + filter + sort + cache localStorage + auto-refresh + countdown + bulk quota ops; logika bisnis besar bercampur UI |
| `providers/[id]/page.js` (2006) | monolith: 20+ modal, 30+ state, 25+ endpoint — perlu dipecah dulu sebelum diport |
| `profile/page.js` (1702) | SAML+OIDC form besar, validasi, test connection |
| Recharts (4 file) | tidak ada padanan langsung; perlu library chart Rust atau render server-side |
| Monaco editor (translator) | 103 MB dependency; perlu CodeMirror/Monaco JS terpisah atau hilangkan |
| `EndpointPageClient` (1336) | polling 5s + 10s, probe `no-cors`, Tailscale install streaming log |
| Tabel `RequestDetailsTab` / `UsageTable` | tidak di-virtualize; kalau data besar, port Rust harus menambah virtual scroll |
| i18n 35 locale | 34 file JSON literal (~1 MB) + `translate()` runtime — perlu tabel terjemahan |

---

## 5. Design tokens (verbatim dari `src/app/globals.css`)

**Strategi dark/light:** class `.dark` pada `<html>`, via `@custom-variant dark (&:where(.dark, .dark *))` (globals.css:4). Tidak ada `darkMode: 'media'` dan tidak ada `tailwind.config.js` — Tailwind v4 CSS-first (`@import "tailwindcss" source("../../")`). Theme dipersist di `localStorage["theme"]` (zustand persist) dan di-apply inline sebelum paint (inline script di `app/layout.js:33-38`) untuk mencegah flash.

### Brand scale (identik light & dark), globals.css:17-27 / 73-83

```css
--color-brand-50:  #fdf1ed;
--color-brand-100: #fadccf;
--color-brand-200: #f4b59c;
--color-brand-300: #ee8d6a;
--color-brand-400: #ea7855;
--color-brand-500: #E56A4A;   /* primary */
--color-brand-600: #cc5236;
--color-brand-700: #a64027;
--color-brand-800: #7a2f1d;
--color-brand-900: #4d1e12;
--color-primary: var(--color-brand-500);
--color-primary-hover: var(--color-brand-600);
```

### Light surfaces, globals.css:29-52

```css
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
```

### Dark surfaces, globals.css:85-105

```css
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
```

### Radius, globals.css:54-55

```css
--radius-brand: 10px;
--radius-brand-lg: 14px;
```
Praktik aktual (grep `rounded-[Npx]`): `10px` ×18, `14px` ×9, `8px` ×4, `16px` ×3, `20px` ×3, `18px` ×2, `6px` ×1, `3px` ×1, `26px` ×1. Tombol: `xs=6px, sm=8px, md/lg=10px`. Card: `14px`. Modal: rounded-xl.

### Shadows, globals.css:57-66

```css
--shadow-soft: 0 1px 2px 0 rgba(0,0,0,0.04);
--shadow-warm: 0 2px 12px -2px rgba(229, 106, 74, 0.18);
--shadow-elevated: 0 12px 28px -4px rgba(60, 50, 45, 0.06);
--shadow-elev:
  inset 0 1px 0 0 rgba(255,255,255,0.8),
  0 1px 2px rgba(15,23,42,0.04),
  0 12px 36px -8px rgba(15,23,42,0.10);
--shadow-focus: 0 0 0 3px rgba(229,106,74,0.18);
```

### Fonts, globals.css:199 + app/layout.js:14-18

```css
--font-sans: 'Inter', -apple-system, BlinkMacSystemFont, 'SF Pro Text', 'SF Pro Display', system-ui, sans-serif;
```
`Inter` di-load via `next/font/google` (`subsets:["latin"]`, `variable: "--font-inter"`). **Ikon = font `Material Symbols Outlined`** (`material-symbols/outlined.css`), bukan SVG set; ligature text di-hide sampai `document.fonts.load` selesai (`.fonts-loaded` class).

### Spacing scale

Tidak ada token spacing custom — memakai skala default Tailwind v4 (0.25 rem base). Pola dominan: page padding `p-6 lg:p-10`, card `p-6` (`md`), gap antar-card `gap-6` / `gap-8`, section gap `gap-4`. Ukuran teks custom (grep `text-[Npx]`): `14px` ×230, `10px` ×144, `18px` ×99, `20px` ×61, `16px` ×53, `11px` ×48, `12px` ×23, `13px` ×16, `9px` ×12.

### Token yang dipakai tapi **tidak terdefinisi** (bug port)

`bg-background` (52×), `text-text-primary` (41×), `bg-bg-subtle` (20×), `border-border-subtle` (20×) — tidak ada di `@theme inline` maupun `:root`. Artinya elemen-elemen ini jatuh ke warna default/no-op. Saat port, putuskan apakah mau memperbaiki (alias ke `--color-bg` / `--color-text-main`) atau mereplikasi bug-nya untuk "pixel parity".

### Utility/animasi kustom

`.card-soft`, `.card-elev`, `.bg-vibrancy` (backdrop blur 20px), `.traffic-lights` (#FF5F56/#FFBD2E/#27C93F), `.custom-scrollbar`, `.scroll-thin-x`, `.dot-grid-bg`, `.landing-grid`, `.animate-border-glow`, `.slide-in-right`, `.fade-in`, `.slide-in-top`, `.animate-pulse-glow`, `.btn-cta` (shimmer + glow pulse), `.topology-*` (pulse/shake/flicker/edge-dash untuk graph), `.changelog-body` (markdown typography).

---

## 6. UI → backend contract

Semua endpoint adalah Next.js Route Handler di `src/app/api/**` (174 `route.js`, 18 881 LOC). Backend Rust harus menyediakan minimal yang ada di tabel ini.

### Core / lintas-layar

| Screen | Endpoint | Bentuk data yang diharapkan |
|---|---|---|
| semua | `GET /api/settings` | flat object; field dipakai: `requireLogin, hasPassword, fallbackStrategy, stickyRoundRobinLimit, comboStrategy, comboStickyRoundRobinLimit, comboStrategies{}, capacityAdapter{}, providerStrategies{}, providerThinking{}, enableObservability, enableTranslator, enableRequestLogs, outboundProxyEnabled, outboundProxyUrl, outboundNoProxy, rtkEnabled, cavemanEnabled/cavemanLevel, ponytailEnabled/ponytailLevel, customPromptEnabled/customPrompt, cloudEnabled, authMode, ssoType, oidc*, saml*, tunnelDashboardAccess, tunnelUrl, tailscaleUrl, quotaVisibility{}` |
| semua | `PATCH /api/settings` | body patch (key di atas); respons = settings terbaru (tanpa `password`/`oidcClientSecret`) |
| header | `GET /api/auth/status` | `{ requireLogin, loginMethod, displayName, samlName, samlEmail, oidcName, oidcEmail, samlLoginLabel, ssoType }` |
| header | `GET /api/version` | `{ hasUpdate, latestVersion, currentVersion }` |
| header | `POST /api/version/shutdown` | — (server mematikan diri) |
| header | `POST /api/auth/logout` | — |

### Endpoint & Key

| Screen | Endpoint | Shape |
|---|---|---|
| Endpoint | `GET /api/keys` | `{ keys: [{ id, name, key, machineId, createdAt, isActive, access: { restricted, allow[] } }] }` |
| Endpoint | `POST /api/keys` | body `{ name }` → `{ key, name, id, machineId }` (201) |
| Endpoint | `PUT/DELETE /api/keys/:id` | body `{ name?, isActive?, access? }` |
| Endpoint | `GET /api/tunnel/status` | `{ tunnel: { enabled, settingsEnabled, publicUrl, ... }, tailscale: { enabled, settingsEnabled, tunnelUrl, installed, ... }, download: {...} }` |
| Endpoint | `POST /api/tunnel/enable` \| `/disable` | `{}` |
| Endpoint | `GET /api/tunnel/tailscale-check` \| `POST /tailscale-install` \| `POST /tailscale-enable` \| `POST /tailscale-disable` | status/stream log |
| Endpoint | `GET /api/health` (URL absolut, mode no-cors) | probe reachability |
| Endpoint | `GET /api/providers` (untuk `KeyAccessControls`) | `{ connections: [...] }` |
| Endpoint | `GET /api/models/alias` | `{ aliases: { alias: model } }` |

### Providers

| Screen | Endpoint | Shape |
|---|---|---|
| list | `GET /api/providers` | `{ connections: [{ id, provider, name, email, authType, isActive, priority, testStatus, proxyPoolId, providerSpecificData, modelLock_*, ... }] }` |
| list | `GET /api/provider-nodes` | `{ nodes: [{ id, name, prefix, type, baseUrl, apiType, ... }] }` |
| list | `POST /api/providers/test-batch` | body `{ providerIds[] }` → hasil per koneksi |
| list | `GET /api/models/availability` | status ketersediaan model global |
| detail | `GET /api/providers/:id` | satu connection |
| detail | `PUT /api/providers/:id` | `{ isActive, priority, name, proxyPoolId, connectionProxy* }` |
| detail | `DELETE /api/providers/:id` | — |
| detail | `GET /api/providers/:id/models` | `{ models: [{ id, name, caps, kind, ... }] }` |
| detail | `POST /api/providers/:id/test` \| `/test-models` | hasil ping per model |
| detail | `PUT /api/providers/:id/overrides` | `{ headers{}, connectTimeoutMs }` |
| detail | `GET/POST /api/models/custom` (`?providerAlias=&id=`) | `{ models: [...] }` |
| detail | `GET/POST/DELETE /api/models/disabled` (`?providerAlias=&id=`) | `{ ids: [] }` / `{ disabled: {} }` |
| detail | `POST /api/models/test` | body `{ provider, model }` → latency/ok |
| detail | `PUT /api/models/alias` | `{ model, alias }` |
| detail | `GET /api/providers/kilo/free-models` | daftar model gratis Kilo |
| detail | `GET /api/providers/suggested-models` | model saran dari API provider |
| detail | `GET /api/proxy-pools?isActive=true` | `{ proxyPools: [...] }` |
| detail | `POST /api/provider-nodes` \| `PUT /api/provider-nodes/:id` \| `POST /api/provider-nodes/validate` | node compatible |
| detail | `GET/POST /api/providers/validate` | validasi kredensial |
| detail | `GET/POST /api/providers/web-login?provider=` | browser-cookie login |
| detail | `POST /api/oauth/:provider/:action` | action ∈ `authorize, start-proxy, poll-status, stop-proxy, ide-status, device-code, lease-status, lease-connect, register-session, exchange, poll, manual-code` |
| detail | `POST /api/oauth/codex/bulk-import` \| `/grok-cli/bulk-import` | array token |
| detail | `POST /api/oauth/{cursor,kiro,zed,xiaomi-mimo}/auto-import`, `/kiro/import`, `/kiro/api-key`, `/kiro/social-authorize`, `/kiro/social-exchange`, `/xiaomi-mimo/api-key`, `/xiaomi-mimo/login/{start,status}`, `/iflow/cookie`, `/gitlab/pat`, `/zed/import`, `/cursor/import` | flow khusus |
| detail | `PATCH /api/settings` (`providerThinking`, `providerStrategies`, `claudeAutoPing`/`codexAutoPing`) | — |

### Combos

| Screen | Endpoint | Shape |
|---|---|---|
| list/editor | `GET /api/combos` | `{ combos: [{ id, name, models: string[], kind?, ... }] }` |
| list | `POST /api/combos` | `{ name, models[] }` → combo |
| list | `PUT/DELETE /api/combos/:id` | `{ name?, models? }` |
| list | `GET /api/combos/presets?source=cursor\|claude` | `{ items:[{ name, exists }], toCreate, toSkip }` |
| list | `POST /api/combos/presets` | `{ source }` |
| list | `PATCH /api/settings` | `{ comboStrategies: { [comboName]: { fallbackStrategy, judgeModel?, routerModel?, smartPolicy?, confidenceThreshold?, sessionSticky? } }, capacityAdapter: { vision|pdf|audioInput|videoInput: { enabled, roundRobin, models[] } } }` |

### Usage

| Screen | Endpoint | Shape |
|---|---|---|
| overview | `GET /api/usage/stats?period=today\|24h\|7d\|30d\|60d\|all` | `{ totalRequests, totalPromptTokens, totalCompletionTokens, totalCachedTokens, totalCost, byProvider{prov:{requests,promptTokens,completionTokens,cachedTokens,cost}}, byModel{key:{...,rawModel,provider,lastUsed}}, byAccount{...}, byApiKey{...}, byEndpoint{}, last10Minutes[{requests,promptTokens,completionTokens,cost}], pending, activeRequests[{model,provider,account,count}], recentRequests[{timestamp,model,provider,promptTokens,completionTokens,cachedTokens,status}], errorProvider }` |
| overview | `GET /api/usage/chart?period=` | `[{ label, tokens, cost, requests }]` (bucket 24 jam untuk `today`, harian untuk periode lain) |
| overview | `SSE /api/usage/stream` | event JSON `{ activeRequests, recentRequests, errorProvider, pending }` |
| details | `GET /api/usage/request-details?page&pageSize(1-100)&provider&model&connectionId&status&startDate&endDate` | `{ ...pagination, details: [{ timestamp, model, provider, connectionId, status, promptTokens, cachedTokens, cacheCreationTokens, completionTokens, latency, ... }] }` |
| details | `GET /api/usage/providers` | `{ providers: [{ id, name }] }` |
| logs | `GET /api/usage/request-logs` | `[{ ...log entry }]` (200 terakhir) |
| logs | `GET /api/usage/logs` | array log |
| logs | `GET /api/usage/history` | stats historis |
| quota | `GET /api/providers/client?<params>` | data client-side per provider |
| quota | `GET /api/providers/:id` | connection |
| quota | `POST /api/usage/:connectionId/claude-reset` \| `/codex-reset-credits` | hasil reset |

### Quota / CLI Tools / Media / Proxy / Misc

| Screen | Endpoint | Shape |
|---|---|---|
| CLI list | `GET /api/cli-tools/all-statuses` | `{ [toolId]: { configured, ... } }` |
| CLI detail | `GET/POST/PUT /api/cli-tools/:tool-settings` (claude, cline, codewhale, codex, copilot, cowork, crush, deepseek-tui, devin, droid, forge, grok-build, hermes, jcode, kilo, omp, openclaw, opencode, pi, smelt) | file-config status + write |
| CLI detail | `GET/POST /api/cli-tools/codex-profiles`, `/hermes-profiles`, `/cowork-mcp-registry`, `/cowork-mcp-tools` | profil/registry |
| CLI detail | `GET/POST /api/cli-tools/antigravity-mitm`, `/antigravity-mitm/alias?tool=` | status MITM + alias |
| media list | `GET /api/providers`, `GET /api/provider-nodes`, `GET /api/combos` | seperti di atas |
| media detail | `GET/PUT/DELETE /api/provider-nodes/:id` | node custom embedding |
| media example | `POST /api/v1/embeddings` \| `/v1/audio/transcriptions` \| `/v1/audio/speech` \| `/v1/images/generations` \| `/v1/search` \| `/v1/web/fetch` \| `/v1/videos/generations` | proxy LLM API (auth via API key) |
| media example | `GET /api/media-providers/tts/voices`, `/tts/{deepgram,elevenlabs,inworld,minimax}/voices` | daftar voice |
| proxy pools | `GET /api/proxy-pools?includeUsage=true` | `{ proxyPools: [{ id, name, type, proxyUrl, noProxy, isActive, testStatus, lastTestedAt, lastError, boundConnectionCount }] }` |
| proxy pools | `POST /api/proxy-pools`, `PUT/DELETE /api/proxy-pools/:id`, `POST /api/proxy-pools/:id/test` | CRUD + test |
| proxy pools | `POST /api/proxy-pools/{vercel,cloudflare,deno,netlify}-deploy` | body token/account/project |
| token saver | `GET /api/headroom/status` \| `POST /start` \| `/stop` \| `/restart` \| `GET /extras?log=1` | `{ installed, running, version, url, managedPid }`, log stream |
| token saver | `GET /api/pxpipe/status` \| `/health` \| `/stats` \| `/logs?limit=50` | status/stats/log |
| profile | `POST /api/settings/proxy-test` | body `{ proxyUrl }` → ok/error |
| profile | `GET /api/settings/database` (header `x-9r-password`) | file DB (download) |
| profile | `POST /api/settings/database` | body `{ ...payload, password }` (import) |
| profile | `POST /api/auth/saml/test` \| `/api/auth/oidc/test` | hasil tes koneksi IdP |
| profile | `POST /api/auth/reset-password` | — |
| pricing | `GET/PUT /api/pricing` | `{ [provider]: { [model]: { input, output, cached?, ... } } }` |
| translator | `GET /api/translator/load?file=<1..7>` | `{ content, meta{ sourceFormat, targetFormat, provider, model } }` |
| translator | `POST /api/translator/{save,send,translate}` | body per aksi |
| console log | `SSE /api/translator/console-logs/stream` + `GET /api/translator/console-logs` | baris log teks |
| basic chat | `POST /api/dashboard/chat/completions` | **⚠ route tidak ada** — grep `src/app/api/dashboard` = kosong, `next.config.mjs` tidak punya rewrite untuk itu → **broken/UNVERIFIED** |
| basic chat | `GET /api/providers`, `GET /api/providers/:id/models` | seperti di atas |
| login | `GET /api/auth/status`, `POST /api/auth/login`, `GET /api/settings` | — |
| global | `GET /api/models` | `{ models: [{ model, fullModel, routedModel, caps, kind }] }` (dipakai `useModelCaps` dengan cache modul) |
| global | `GET /api/locale`, `POST /api/locale` | i18n literal |

**Total endpoint UI-facing yang terverifikasi ada sebagai route handler: ±95** (dari 174 route total; sisanya `/api/v1/**`, `/api/v1beta/**`, `/api/mcp/**` untuk klien LLM, bukan dashboard).

---

## 7. Assets

| Path | Format | Ukuran | Keterangan |
|---|---|---|---|
| `public/favicon.svg` | SVG | kecil | kotak rounded gradient + teks "9" (32×32) |
| `src/app/favicon.ico` | ICO | — | favicon Next default slot |
| `public/icons/icon-192.svg`, `icon-512.svg` | SVG | 8 KB total | PWA icon |
| `public/providers/*.png` | **161 PNG** (+ 4 SVG: `codewhale`, `kimchi`, `pi`, `smelt`) | **2.3 MB** | ikon 165 provider — dipakai `ProviderIcon` via `/providers/{id}.png` |
| `public/i18n/literals/*.json` | JSON | **1.0 MB** | 34 file locale |
| `public/file.svg`, `globe.svg`, `next.svg`, `vercel.svg`, `window.svg` | SVG | — | sisa template Next.js (tidak dipakai) |
| `public/sw.js` | JS | — | service worker |
| `images/9router.png` | PNG | **758 KB** | screenshot hero README |
| `images/fusion-combo-ui.png` | PNG | 38 KB | screenshot combo |
| `docs/images/saml-admin-dashboard.png` | PNG | 105 KB | screenshot docs |
| `docs/images/saml-login-screen.png` | PNG | 15 KB | screenshot docs |

`next.config.mjs:29` → `images: { unoptimized: true }` (tidak ada image optimization pipeline).

---

## 8. Heaviness report

### LOC per area (`find ... | xargs wc -l`, hanya `.js`/`.css`)

| Area | Files | LOC |
|---|---|---|
| `open-sse/` (engine LLM, bukan UI) | 490 | **77 448** |
| `src/app/api/` (180 file, 174 route) | 180 | **18 881** |
| `src/lib/` (db, oauth, tunnel, mitm helper) | 134 | **17 638** |
| **`src/app/(dashboard)/`** | **102** | **33 337** |
| `src/shared/` (components+hooks+constants+utils) | 89 | **13 204** |
| `cli/` | 29 | 8 165 |
| `src/sse/` | 17 | 3 655 |
| `src/mitm/` | 17 | 3 400 |
| `gitbook/` (docs site terpisah) | 15 | 1 218 |
| `src/app/landing/` | 9 | 814 |
| `src/app/login/` + `callback/` | 2 | 421 |
| `src/i18n/` | 3 | 394 |
| `src/store/` | 7 | 260 |
| **Total `src/`** | **568** | **92 683** |

### Top 5 area terberat (UI-facing)

| # | Area | LOC |
|---|---|---|
| 1 | `src/app/(dashboard)/dashboard/cli-tools/` | **8 920** (31 file) |
| 2 | `src/app/(dashboard)/dashboard/providers/` | **7 425** (22 file) |
| 3 | `src/app/(dashboard)/dashboard/usage/` | **4 934** (13 file) |
| 4 | `src/app/(dashboard)/dashboard/media-providers/` | **3 205** (9 file) |
| 5 | `src/app/(dashboard)/dashboard/endpoint/` | **1 581** (9 file) |
| — | `src/shared/components/` (shared, semua layar) | 9 471 |

Layar tunggal terberat: `providers/[id]/page.js` **2 006 LOC**, `profile/page.js` **1 702**, `usage/components/ProviderLimits/index.js` **1 697**, `combos/page.js` **1 382**, `EndpointPageClient.js` **1 336**, `proxy-pools/page.js` **1 172**, `TokenSaverClient.js` **1 080**, `providers/page.js` **1 047**.

### Client/server ratio

- `"use client"` ada di **152 dari 568 file `src/*.js`** (26.8% file).
- Berdasarkan **LOC**: **43 544 / 92 683 = 47.0%** kode adalah client component.
- Per area: `app/(dashboard)` **81/102 file** client (79%); `app/landing` 9/9; `app/login` 1/1; `shared/` 53/89; `app/api` **0/180** (murni server).
- Artinya: hampir seluruh dashboard di-render di browser. Server component hanya `page.js` tipis yang mengambil `machineId` (`providers/[id]`, `cli-tools`, `endpoint`, `dashboard/page.js`) lalu menyerahkan semuanya ke `*Client.js`. **Tidak ada data fetching di server** — semua via `useEffect` + `fetch` di client (208 `useEffect` di 92 file).

### Pola pemborosan (dengan file:line)

| Pola | Bukti |
|---|---|
| **Waterfall fetch di `useEffect`** | `providers/[id]/page.js:44+` fetch providers → lalu models → lalu per-connection test; `ToolDetailClient.js:29-47` 4 fetch paralel tapi tanpa cache; `KeyAccessControls.js:22-24` fetch ulang `/api/providers` + `/api/models/alias` **setiap kali picker dibuka** |
| **Polling agresif** | `RequestLogger.js:18` → `setInterval(fetchLogs, 3000)` tanpa visibility check; `EndpointPageClient.js:118` → `setInterval(syncTunnelStatus, 5000)`; `EndpointPageClient.js:154` → `setInterval(probeBoth, 10000)`; `TokenSaverClient.js:232` → `setInterval(tick, 1500)`; `ModelAvailabilityBadge.js:45` → `30000`; `ProviderLimits/index.js:739,769` → `60000`; `UsageStats.js:37` → `setTick` **tiap 1 detik** hanya untuk label "x ago" (re-render komponen); `ProviderTopology.js:387` → tick 1 detik permanen |
| **Re-render per detik** | `UsageStats.js:31-42` `TimeAgo` — satu interval per baris tabel; `CooldownTimer.js:27`, `ConnectionRow.js:155`, `ConnectionsCard.js:23,75` → 4 tempat `setInterval(..., 1000)` terpisah |
| **Bundle client besar** | `DashboardLayout.js:41-53` mem-preload `UsageStats` + 3 chart **untuk semua halaman** via `requestIdleCallback` (4 dynamic import ~ Recharts + React Flow di setiap sesi dashboard, walau user tidak membuka Usage) |
| **Monolith file** | 8 file > 1 000 LOC (lihat atas); `providers/[id]/page.js` 2 006 LOC dengan 20+ modal & 30+ state |
| **N+1 fetch** | `providers/page.js` + `media-providers/[kind]/page.js:201` → `fetch('/api/providers/'+c.id)` per kartu saat toggle; `ProviderLimits/index.js` refresh semua provider tiap 60s |
| **Tabel tanpa virtualisasi** | `RequestDetailsTab.js:252` tabel `min-w-[880px]` tanpa windowing; `UsageTable.js` render semua baris; `ProviderLimits` render semua akun (max page 500) |
| **Dependency raksasa** | `monaco-editor` 103 MB untuk **1 halaman** (translator, yang hanya aktif bila `ENABLE_TRANSLATOR=true`); `recharts` 9.3 MB; `sql.js` 30 MB di bundle server; `material-symbols` 13 MB font |
| **API key plaintext di list** | `GET /api/keys` mengembalikan `key` penuh (bukan masked) → UI melakukan masking sendiri (`EndpointPageClient.js:1040`); implikasi keamanan untuk port Rust |
| **Dead/broken UI** | `basic-chat` memanggil `/api/dashboard/chat/completions` yang **tidak ada route-nya** (`BasicChatPageClient.js:639`); tab `logs` Usage tidak dapat diakses; `pxpipe` page & `mitm` page tidak ada di Sidebar; `/dashboard/settings/pricing` orphan tanpa layout dashboard |
| **Token CSS tak terdefinisi** | 133 pemakaian `bg-background`/`text-text-primary`/`bg-bg-subtle` yang tidak ada di `@theme` (lihat §5) |

---

## 9. Toolchain report (mesin ini)

| Tool | Status | Version / Path |
|---|---|---|
| `rustc` | **MISSING** | — |
| `cargo` | **MISSING** | — |
| `node` | ✅ | `v22.22.3` — `/Users/wirabudhigunaariyasa/.local/bin/node` |
| `pnpm` | **MISSING** | — |
| `bun` | ✅ | `1.3.13` — `/opt/homebrew/bin/bun` |
| `docker` | ✅ | `29.8.2, build 7fc2dff` — `/usr/local/bin/docker` |
| `npm` | ✅ | `10.9.8` — `/Users/wirabudhigunaariyasa/.local/bin/npm` |
| `yarn` | **MISSING** | — |
| `git` | ✅ | `2.54.0 (Apple Git-157)` |

**OS/arch:** macOS `27.0.1` (build `26A434`), **Darwin arm64** (Apple Silicon).
**Disk** (`/Volumes/The Vault`): total **1.9 Ti**, terpakai **81 Gi**, **tersedia 1.8 Ti (5%)** — `/dev/disk5s1`.

Catatan: `upstream-ui` butuh Node `22.23.4` (`.nvmrc`); Node terpasang `22.22.3` (minor drift, kemungkinan aman). Rust toolchain **belum ada** — perlu `rustup` sebelum mulai rewrite.

---

## 10. Ringkasan untuk port Rust

1. **23 route dashboard** (+3 standalone: `/login`, `/callback`, `/landing`, +1 orphan `/dashboard/settings/pricing`), **±60 layar/sub-view** bila modal & tab dihitung.
2. Backend Rust harus melayani **±95 endpoint dashboard** (lihat §6) — 174 route total termasuk proxy LLM `/api/v1/**`.
3. 3 hal yang paling menentukan parity: (a) `ModelSelectModal` + `useModelCaps` cache, (b) state machine OAuth multi-provider, (c) React Flow topology + Recharts.
4. Design system cukup kecil untuk direplikasi: 1 brand scale oranye `#E56A4A`, 2 radius (10/14 px), 5 shadow, 1 font (Inter) + Material Symbols.
5. Perbaiki (atau sengaja pertahankan) 4 token CSS tak terdefinisi dan endpoint `basic-chat` yang rusak.
