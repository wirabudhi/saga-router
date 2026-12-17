# 11 — Frontend scaffold (Astro 5 + React islands + Tailwind v4)

**Status:** ✅ complete — `ui/` builds in **0.76 s** with **0 errors / 0 warnings**, and
`crates/nr-server` serves the bundle with a correct SPA fallback.

Design tokens are copied **verbatim** from
[`03-UI-INVENTORY.md` §5](03-UI-INVENTORY.md) and [`05-UI-PORT-PLAN.md` §5](05-UI-PORT-PLAN.md);
nothing was invented. Where the upstream sheet leaves a hole (undefined
`bg-background` / `text-text-primary` utilities) we alias the token instead of
reproducing the bug, as §5.3 recommends.

---

## 1. Stack and versions

| Package | Version (installed) | Role |
|---|---|---|
| `astro` | **5.18.2** | static site generator, `output: 'static'` |
| `@astrojs/react` | **4.4.2** | React island integration |
| `react` / `react-dom` | **19.3.1** | island runtime |
| `tailwindcss` | **4.3.4** | CSS-first styling (`@theme inline`) |
| `@tailwindcss/vite` | **4.3.4** | Vite plugin (no PostCSS config) |
| `@tanstack/react-query` | **5.106.1** | API fetching / cache in islands |
| `@tanstack/react-table` | **8.21.3** | installed for the upcoming tables (M2) |
| `typescript` | **5.9.3** | type checking |

Runtime: Node **v22.22.3**, npm **10.9.8**.

No UI kit is used — no shadcn, no Radix, no `class-variance-authority`, no `clsx`,
matching upstream's hand-rolled components. `cn()` is 20 lines in
[`ui/src/lib/cn.ts`](../ui/src/lib/cn.ts). Icons are an inline SVG set
([`ui/src/components/icons.tsx`](../ui/src/components/icons.tsx)), **not** the
13 MB `material-symbols` ligature font.

### File tree

```
ui/
├── astro.config.mjs          # React + Tailwind vite plugin + /api,/v1 dev proxy
├── package.json              # build / dev / preview
├── tsconfig.json             # astro/tsconfigs/strict, @/* → src/*
├── public/favicon.svg
└── src/
    ├── lib/
    │   ├── api.ts            # typed fetch wrapper + response shapes
    │   ├── cn.ts             # class join
    │   └── theme.ts          # localStorage theme + pre-paint script
    ├── styles/globals.css    # verbatim tokens (§5.1–5.3) + utilities
    ├── components/
    │   ├── icons.tsx         # 22 inline SVG icons
    │   ├── QueryProvider.tsx # per-island QueryClient
    │   ├── primitives/       # Button, Card, Badge, Input, Toggle, Modal
    │   ├── layout/           # Sidebar.tsx, Header.tsx, Shell.astro
    │   └── dashboard/        # screen-level islands (see §3)
    └── pages/
        ├── index.astro       # → /dashboard
        ├── login.astro
        └── dashboard/
            ├── index.astro       # Endpoint & Key
            ├── providers.astro
            ├── combos.astro
            ├── usage.astro
            └── settings.astro
```

---

## 2. Design tokens

`ui/src/styles/globals.css` is the upstream `src/app/globals.css` token block,
unchanged:

- `:root` — light (`--color-bg: #FDFAF6`, `--color-surface: #ffffff`,
  `--color-text: #0a0a0a`, `--color-border: #e5e7eb`, …)
- `.dark` — dark (`--color-bg: #1a1a1a`, `--color-surface: #262626`,
  `--color-text: #ededed`, `--color-border: #333333`, …)
- `@theme inline` — brand scale centred on **`--color-brand-500: #E56A4A`**,
  semantic aliases, radius (`10px` / `14px`), the five shadows, and the
  font stack `'Inter', -apple-system, BlinkMacSystemFont, 'SF Pro Text',
  'SF Pro Display', system-ui, sans-serif`
- `@custom-variant dark (&:where(.dark, .dark *))` — class-based dark mode, no
  `prefers-color-scheme`-only switching

Dark mode is applied **before first paint** by an inline script in
[`Shell.astro`](../ui/src/components/layout/Shell.astro) (and the login page)
that reads `localStorage["theme"]` and toggles `.dark` on `<html>` — the same
anti-flash approach as upstream `app/layout.js:33-38`.

Utilities carried over: `.bg-vibrancy` (blur 20px + translucent surface),
`.card-soft`, `.card-elev`, `.landing-grid` (40×40 px grid, 0.08 / 0.04 opacity),
`.custom-scrollbar` (8 px), `fade-in` / `slide-in-top` / `slide-in-right`, and a
`prefers-reduced-motion` guard.

### Shell dimensions — measured in Chromium

| Element | Spec | Measured |
|---|---|---|
| Sidebar width | 288 px (`w-72`) | **288 px** |
| Header height | 56 px (`h-14`) | **56 px** |
| Content container | `max-w-7xl mx-auto p-6 lg:p-10` | 923 px wide at 1024 px viewport (7xl capped by padding) |
| Light `--color-bg` | `#FDFAF6` | `rgb(253, 250, 246)` |
| Dark `--color-bg` | `#1a1a1a` | `rgb(26, 26, 26)` |
| Card radius | 14 px | `14px` (modal panel computed) |

---

## 3. Pages and components

### Primitives — `ui/src/components/primitives/`

| Component | Variants / behaviour |
|---|---|
| `Button` | `primary` (#E56A4A) · `secondary` · `outline` · `danger`; sizes `sm` 28 px / `md` 36 px / `lg` 44 px; `loading` spinner, `icon` slot |
| `Card` | `rounded-[14px]`, `border-border-subtle`, `soft`/`elev` shadow, `none`/`sm`/`md`/`lg` padding, optional `title` / `subtitle` / `icon` / `action` header |
| `Badge` | `success` · `warning` · `info` · `neutral` · `danger` · `brand`; optional `dot`; `sm` (`text-[10px]`) / `md` (`text-xs`) |
| `Input` | label + helper + error, `aria-invalid` / `aria-describedby`, brand focus ring (`--shadow-focus`), `mono` and `trailing` slots |
| `Toggle` | `role="switch"`, `aria-checked`, tracks `w-8 h-4` / `w-11 h-6` / `w-14 h-7` |
| `Modal` | overlay + backdrop click, Escape close, body-scroll lock, `rounded-[14px]`, `sm`/`md`/`lg` |

### Layout chrome — `ui/src/components/layout/`

- **`Sidebar.tsx`** — `w-72` (288 px), `border-r border-border-subtle`,
  `bg-vibrancy`; traffic lights `#FF5F56 / #FFBD2E / #27C93F`; brand logo
  (`size-9`, gradient `brand-500 → brand-700`, "9Router"); nav with 18 px icons
  and `text-[13px]` labels:

  | Label | href |
  |---|---|
  | Endpoint & Key | `/dashboard` |
  | Providers | `/dashboard/providers` |
  | Combos | `/dashboard/combos` |
  | Usage | `/dashboard/usage` |
  | Settings | `/dashboard/settings` |

  Active item is `bg-brand-500/10 text-brand-600`. Footer holds the server
  status badge (pulsing green dot + **"Connected :20128"**) and the
  light → dark → system theme toggle (persists to `localStorage`).
- **`Header.tsx`** — `h-14` (56 px), breadcrumb + page title, global search with
  ⌘K focus shortcut, "Docs" / "Settings" quick links, mobile menu button that
  dispatches `nr:toggle-sidebar`.
- **`Shell.astro`** — `flex h-screen` shell, `.landing-grid` overlay, pre-paint
  theme script, content wrapper `max-w-7xl mx-auto p-6 lg:p-10`. Sidebar and
  Header hydrate with `client:idle`; page bodies stay static HTML.

### Screens — `ui/src/pages/`

| Route | Content |
|---|---|
| `/` | meta-refresh + `location.replace('/dashboard')` |
| `/login` | standalone card: password input, "Sign In", theme switcher, gradient logo |
| `/dashboard` | **Endpoint & Key** — base URL card `http://localhost:20128/v1` with copy button; security banner when `requireLogin === false`; API-keys table island (fetch `/api/keys`, mask/reveal, copy, activate, delete, create-key modal); quick-setup cards for Claude Code / Cursor / OpenClaw |
| `/dashboard/providers` | **Providers** — category tabs (All / Free / OAuth / API Key) with counts, 6 provider cards (Kiro, Claude Code, Codex, OpenAI, MiniMax, GLM) with status badges, model counts and enable toggles |
| `/dashboard/combos` | **Combos** — combo list island from `/api/combos`, fallback chain rendered as numbered pill row with `→` separators, strategy badge |
| `/dashboard/usage` | **Usage** — three metric cards (Requests today / Total tokens / Estimated savings), hand-rolled SVG area chart (30 points, no Recharts), top-models bars |
| `/dashboard/settings` | **Settings** — Require-login toggle, theme switcher, outbound proxy (enable + URL + no-proxy), reset-defaults confirm modal, Save |

### Interactive islands

| Island | Hydration | Data |
|---|---|---|
| `Sidebar`, `Header` | `client:idle` | pathname prop only |
| `ApiKeysIsland` | `client:idle` | `GET /api/keys` |
| `SecurityBannerIsland` | `client:idle` | `GET /api/settings` |
| `ComboListIsland` | `client:visible` | `GET /api/combos` |
| `ProviderGrid` | `client:visible` | local state |
| `SettingsIsland` | `client:visible` | `GET/PATCH /api/settings` |
| `LoginCard` | `client:load` | `POST /api/auth/login` |

Each data island mounts its own `QueryClient` (`QueryProvider`) because Astro
renders every island as a separate React root.

Every data island degrades gracefully: on a failed fetch it shows seed rows plus
an amber "API unreachable" notice, so the screens are reviewable with only
`npm run dev` running.

---

## 4. Build stats — measured

Command: `cd ui && rm -rf dist .astro && npm run build`

| Metric | Value |
|---|---|
| Wall clock (clean, warm `node_modules`) | **1.23 s** (`real 0m1.226s`) |
| Astro-reported build | **761 ms** — 7 pages |
| Vite client bundle | 356 ms |
| Output size (raw, 27 files) | **490,488 B = 479.0 KB** |
| Sum of per-file brotli q11 (what a client transfers for all 27 files) | **119,848 B = 117.0 KB** |
| Sum of per-file gzip -9 | **139,217 B = 136.0 KB** |
| Whole tree concatenated + brotli q11 (cross-file redundancy removed) | **95,106 B = 92.9 KB** |
| Errors | **0** |
| Warnings | **0** |

Breakdown by type (raw):

| Type | Bytes | KB |
|---|---|---|
| HTML (7 pages) | 154,715 | 151.1 |
| JS (17 chunks) | 298,040 | 291.1 |
| CSS (1 file) | 37,271 | 36.4 |
| SVG | 462 | 0.5 |

Largest single assets:

| File | Raw | Brotli |
|---|---|---|
| `_astro/client.C5RI7xnT.js` (React 19 + island runtime) | 215,568 B | 57,924 B |
| `_astro/api.BdYZgj0D.js` (TanStack Query) | 34,133 B | 9,403 B |
| `_astro/combos.CHJlblA8.css` (Tailwind output) | 37,271 B | 6,268 B |
| `dashboard/providers/index.html` | 35,169 B | 5,383 B |

Whole bundle: **479 KB raw → 117 KB brotli** (92.9 KB if compressed as one
stream) for 7 pages — the upstream Next.js build ships 88 MB of `.next` output.

---

## 5. Static serving in `crates/nr-server`

`tower-http = { version = "0.6", features = ["fs", "cors"] }` was added to the
workspace and to `crates/nr-server/Cargo.toml`.

New module [`crates/nr-server/src/assets.rs`](../crates/nr-server/src/assets.rs)
resolves the bundle in this order:

1. `NR_UI_DIST` (absolute or cwd-relative)
2. `ui/dist` — workspace root
3. `../ui/dist` — from `crates/nr-server`
4. `../../ui/dist` — from `crates/nr-server` under `cargo test`

A directory qualifies only if `dashboard/index.html` exists, so a stale or
partial build is rejected rather than served.

### Router shape

```
/api/health · /api/version · /api/settings · /api/providers · /api/providers/{id}
/api/combos · /api/keys
/api/{*rest}   → JSON 404        (never the HTML shell)
/v1/{*rest}    → JSON 404
fallback       → ServeDir(ui/dist) with extension-aware SPA shell
```

`build_router_with_assets(state, Option<PathBuf>)` is exposed so tests can drive
both branches deterministically.

Behaviour rules:

- **Real file** → served as-is with its content type.
- **Extension-less unknown path** (`/dashboard/providers/kiro`) → `dashboard/index.html`
  with **200** (deep links survive a reload).
- **Unknown path that looks like a file** (`/_astro/missing.js`) → JSON **404**,
  never HTML — a typo'd script must not be silently parsed as markup.
- **Unknown `/api/**` or `/v1/**`** → JSON **404** `{"error":"Not found"}`.
- **No bundle at all** → JSON 404 with an actionable hint
  (`{"error":"UI bundle not found","hint":"Run `cd ui && npm run build` …"}`),
  and the API keeps working.

A `cache_headers` middleware adds policy unless a handler already set the header:

| Path | `Cache-Control` |
|---|---|
| `/_astro/**`, `/favicon*` | `public, max-age=31536000, immutable` |
| `/api/**`, `/v1/**` | `no-store` |
| everything else (HTML) | `no-cache` |

### Tests

[`crates/nr-server/tests/static_ui.rs`](../crates/nr-server/tests/static_ui.rs) — 6 new tests:

| Test | Asserts |
|---|---|
| `serves_existing_asset_with_200` | file bytes + `text/css` |
| `unknown_path_falls_back_to_dashboard_shell` | deep link → 200 `text/html` shell |
| `missing_asset_is_404_not_html` | `/_astro/missing.js`, `/logo.png`, `/favicon.ico` → JSON 404 |
| `unknown_api_path_stays_json_404` | `/api/does-not-exist`, `/v1/chat/completions` |
| `api_routes_still_work_with_ui_attached` | `/api/health` ok, `/api/keys` returns 2 fixture keys |
| `missing_bundle_returns_actionable_json` | `None` branch → hint contains `npm run build`, API unaffected |

Plus 4 unit tests in `assets.rs` (candidate order, non-bundle rejection, SPA index
path, asset-path detection).

**`cargo test --workspace`: 40 passed, 0 failed, 0 ignored.**
`cargo build --workspace --all-targets`: **0 warnings**. Release build: **3.53 MB** binary.

---

## 6. Smoke test — evidence

Release binary, fixture DB (`fixtures/seed.sql`), port 20128:

```
$ DATA_DIR=/tmp/nr-fix PORT=20128 ./target/release/nr-server
INFO nr_server: starting nr-server 0.1.0 (M0) data_dir=/tmp/nr-fix
INFO nr_server: ui bundle resolved dir=ui/dist
INFO nr_server: listening on http://0.0.0.0:20128
INFO nr_server: serving UI bundle dir=ui/dist
```

### HTML

```
$ curl -s -D - http://localhost:20128/dashboard/
HTTP/1.1 200 OK
content-type: text/html
accept-ranges: bytes
last-modified: Fri, 06 Nov 2026 16:37:18 GMT
content-length: 30190
cache-control: no-cache

<!DOCTYPE html><html lang="en"> <head><meta charset="utf-8"><meta name="viewport"
content="width=device-width, initial-scale=1"><meta name="color-scheme" content="light dark">
<link rel="icon" href="/favicon.svg" type="image/svg+xml">
<title>Endpoint &amp; Key · 9Router</title><script>
      (function () {
        try {
          var t = localStorage.getItem('theme');
          ...
```

### API

```
$ curl -s -D - http://localhost:20128/api/health
HTTP/1.1 200 OK
content-type: application/json
cache-control: no-store
content-length: 49

{"ok":true,"settingsDbReads":1,"version":"0.1.0"}
```

### Route matrix (release binary, fixture DB)

| Request | Status | Content-Type | Bytes |
|---|---|---|---|
| `GET /` | 200 | text/html | 370 |
| `GET /dashboard/` | 200 | text/html | 30,190 |
| `GET /dashboard/providers/` | 200 | text/html | 35,169 |
| `GET /dashboard/combos/` | 200 | text/html | 22,575 |
| `GET /dashboard/usage/` | 200 | text/html | 27,753 |
| `GET /dashboard/settings/` | 200 | text/html | 29,845 |
| `GET /login/` | 200 | text/html | 8,813 |
| `GET /dashboard/providers/kiro` (no file) | 200 | text/html; charset=utf-8 | 30,190 |
| `GET /_astro/combos.*.css` | 200 | text/css | 37,271 |
| `GET /_astro/nope.js` | 404 | application/json | 21 |
| `GET /api/health` | 200 | application/json | 49 |
| `GET /api/keys` | 200 | application/json | 373 |
| `GET /api/combos` | 200 | application/json | 195 |
| `GET /api/unknown` | 404 | application/json | 21 |
| `GET /v1/chat/completions` | 404 | application/json | 21 |

Cache headers verified: hashed asset → `public, max-age=31536000, immutable`;
`/api/health` → `no-store`; `/dashboard/` → `no-cache`.

### Browser verification (headless Chromium)

| Check | Result |
|---|---|
| Sidebar width | **288 px** |
| Header height | **56 px** |
| Light `body` background | `rgb(253, 250, 246)` = `#FDFAF6` |
| Dark `body` background | `rgb(26, 26, 26)` = `#1a1a1a` |
| Light surface | `rgb(255, 255, 255)` = `#ffffff` |
| Brand token | `--color-brand-500` = `#e56a4a` |
| Nav items rendered | Endpoint & Key · Providers · Combos · Usage · Settings |
| Theme toggle | light → dark, `localStorage.theme = "dark"`, class applied |
| Modal | opens, `border-radius: 14px`, closes on **Escape** and on **backdrop click** |
| API-key table (live) | 2 rows from `/api/keys`, masked `sk-nr-f••••••••••••-key` |
| Security banner | renders when `requireLogin === false` |
| Combo chain (live) | `fast-fallback` → `1 openai/gpt-5 → 2 anthropic/claude-4` |

All background servers were killed after verification.

---

## 7. Local development

Two terminals, backend first:

```bash
# 1) backend on :20128
. "$HOME/.cargo/env"
cargo run --release            # or: cargo run

# 2) UI with HMR on :4321
cd ui
npm run dev                    # http://localhost:4321
```

`astro.config.mjs` proxies `/api` and `/v1` to `http://localhost:20128`, so the
dashboard behaves identically in dev and in production:

```js
server: {
  proxy: {
    '/api': { target: 'http://localhost:20128', changeOrigin: true },
    '/v1':  { target: 'http://localhost:20128', changeOrigin: true },
  },
}
```

Point the proxy elsewhere with `NR_BACKEND=http://localhost:9000 npm run dev`.

### Production

```bash
cd ui && npm run build         # → ui/dist (27 files, 479 KB raw / 117 KB brotli)
cd .. && cargo build --release
./target/release/nr-server     # serves ui/dist + /api from :20128
```

The binary discovers `ui/dist` relative to the working directory; override with
`NR_UI_DIST=/abs/path/to/dist ./target/release/nr-server`.

### Verify

```bash
cd ui && npm run build                                  # 0 errors, 0 warnings
cargo test --workspace                                  # 40 passed
curl -s http://localhost:20128/dashboard/ | head -c 120 # HTML shell
curl -s http://localhost:20128/api/health               # {"ok":true,...}
```

---

## 8. Not in this scaffold

Deliberately out of scope (tracked in [08-ROADMAP.md](08-ROADMAP.md)):

- Client-side router — screens are separate static pages; links are full
  navigations (no SPA router by design, see [07 §Astro tradeoff](07-DECISION-TECH-STACK.md)).
- Mutating API routes for keys/combos — the tables currently apply optimistic
  local updates; `POST/PATCH/DELETE` handlers land with M1 auth.
- `@tanstack/react-table` is installed but unused until the paginated Usage
  tables arrive.
- Provider detail, quota, token saver, CLI tools, media providers, proxy pools,
  translator, console log — the remaining 18 upstream routes.
