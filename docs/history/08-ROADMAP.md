# 08 — Roadmap Eksekusi Rewrite Rust (M0-M5)

> Mengeksekusi keputusan [07-DECISION-TECH-STACK.md] dengan scope [02-PORTING-MATRIX.md] dan UI plan [05-UI-PORT-PLAN.md]. Basis LOC/route: [01], [03], [04].
> Asumsi: **1 dev senior Rust full-time**; angka dev-days bisa dibagi paralel untuk milestone independen (M3, M4). Total: **148 dev-days** (≈30 minggu 1 dev, atau ~15 minggu dengan 2 dev).
> Asumsi stack: axum 0.8, tokio, rusqlite 0.32 (bundled), reqwest/rquest, serde, tracing, jsonwebtoken, argon2/bcrypt, Astro 5 islands.

---

## M0 — Skeleton (12 dev-days)

**Deliverables**
- Cargo workspace `crates/{nr-server,nr-core,nr-translator,nr-providers,nr-executors,nr-rtk,nr-db,nr-auth,nr-quota}` ([07 §2 layout]).
- `GET /api/health` + `GET /api/version` + config loader (env + `DATA_DIR` resolution dengan Windows quirk parity [01 §4 dataDir]).
- DB open: rusqlite bundled, PRAGMA identik (`journal_mode=WAL, synchronous=NORMAL, temp_store=MEMORY, foreign_keys=ON, busy_timeout=5000`; `cache_size=-8000`, `mmap_size=30000000` [07 §4]), migrasi additive dari `_meta.schemaVersion`, NUL-safe binding.
- `ArcSwap<Settings>` + reader `mergeWithDefaults` parity (upstream `settingsRepo.js:72-110`).
- tracing setup + ring buffer 200 baris → endpoint SSE stub.
- Repo: settings, providerConnections, apiKeys (read path dulu).
- Benchmark harness v0 (lihat §Test strategy) + budget assertions CI (idle RSS, cold start, binary size [07 §4]).

**Dependencies**: none.
**Exit criteria (testable)**
1. `nr-server` membuka salinan DB upstream nyata (fixture dari `~/.9router` data ter-seed) **read-only** dan `GET /api/providers` mengembalikan list yang **byte-identik** (JSON diff) dengan output `node -e` reader upstream pada DB yang sama.
2. `GET /api/settings` shape identik (semua default key ada, `requireLogin:true` default).
3. `GET /api/health` < 150 ms cold start; idle RSS < 25 MB pada binary M0; CI budget assertion jalan.

**Risk**: skema `data` JSON blob `providerConnections` punya field flat (`modelLock_*`) yang mudah salah parse → mitigasi: fixture DB upstream + golden JSON test sejak hari pertama.
**Effort**: 12 dev-days.

---

## M1 — Core proxy (20 dev-days)

**Deliverables**
- `POST /v1/chat/completions` (OpenAI wire, `stream:true/false`) untuk provider **OpenAI-compatible generic** (DefaultExecutor parity [01 §6]).
- Model resolve `provider/model` + alias + provider-node prefix (P0 dari [02 §C]).
- Translator: OpenAI→OpenAI passthrough + **OpenAI↔Anthropic** (claude-to-openai / openai-to-claude, pair [01 §10]).
- SSE stream pipeline: `eventsource-stream` → translate chunk → patch tool-call id/usage → re-serialize (zero full-body buffering, rule #2 [07 §3]).
- Single-account, **tanpa fallback** (semua akun error = error ke klien, parity error mapping `errorConfig.js` [01 §8]).
- API key gate `/v1` (`sk-...` format verify [01 §7]) + dashboard auth JWT minimal + loopback trust matrix ([02 §H]).
- Usage write: `saveRequestUsage` parity (history+daily+counter 1 tx) via batched writer task ([07 §3 #5]).
- Executor: openai, anthropic, ollama-local + koneksi `openai-compatible-*` node.
- `GET /v1/models` versi statis (registry builder, tanpa live fetcher [02 §B]).

**Dependencies**: M0.
**Exit criteria (testable)**
1. **Claude Code CLI end-to-end**: konfigurasi `ANTHROPIC_BASE_URL` ke server Rust + 1 koneksi API-key provider (Anthropic atau OpenAI-compat); sesi chat streaming multi-turn + tool-use berhasil; golden-file SSE diff vs upstream untuk payload yang sama = 100 % event-identik.
2. `/v1/models` mengembalikan ≥862 model (jumlah terukur upstream response [04 caveat 3]) dengan shape `id/object/created/owned_by`.
3. p50 overhead proxy ≤ 2 ms pada mock upstream (benchmark [07 §4]); CI assert.
4. 20 stream konkuren: RSS delta < 5 MB (rule #2 [07 §3]).

**Risk**: translator tool-call/thinking edge cases (upstream `concerns/toolCall.js` 182 LOC + `thinkingUnified.js` 462 LOC [01 §10]) → mitigasi: fixture suite Claude Code + Codex CLI nyata, diff event-stream.
**Effort**: 20 dev-days.

---

## M2 — Routing (25 dev-days)

**Deliverables**
- Combo: deteksi, strategy `fallback`+`round-robin`+sticky limit + auto-switch reorder (tier 0/1/2 [01 §3 langkah 5]; `handleComboChat` parity [01 §2 combo]).
- Multi-account selection: fill-first/round-robin sticky + mutex semantics ([01 §6 sse/services/auth.js:28-224]).
- Fallback loop + `markAccountUnavailable` + `modelLock_*` persist + backoff 2 s×2^n≤5 m + error rules ([01 §8]).
- Peek-stream kosong (bounded 8-event buffer, rule #2) + `requestScoped` vs `shouldFallback`.
- Token refresh: per-provider (claude/google/codex/github/kiro/iflow/copilot/nous [01 §7]) + background scheduler 5 m interval / 30 m lead + rotate-RT adoption ([01 §7]).
- Quota: 26 vendor usage-handler (P0: github, gemini-cli, antigravity, claude, codex, kiro) + modelLock view `GET /api/models/availability`.
- Provider executor OAuth besar: codex (Responses wire), kiro (AWS event-stream), antigravity (envelope + quota-cache), gemini-cli.
- Key ACL resolve-identity (`keyAccess.js` parity [01 §5]).
- Auto-ping quota scheduler 60 s tick ([01 §11 #7]).

**Dependencies**: M1.
**Exit criteria (testable)**
1. Combo 3-model dengan akun rate-limited: request pertama → akun A 429 → lock → akun B sukses, log `modelLock_A` terlihat di DB, retry-after direspons saat semua terkunci — scenario test dengan mock upstream yang 429-kan.
2. OAuth Claude/Codex login flow end-to-end (device-code + PKCE) → koneksi tersimpan → chat sukses → token auto-refresh ter-trigger sebelum expiry (mock clock).
3. `/api/models/availability` shape parity; golden test lock expiry.
4. Semua endpoint `/v1/*` P0 dari [02 §B] lulus contract test.

**Risk**: semantik fallback hasil tuning bug upstream (risiko #1 [01 §13]) → mitigasi: scenario suite dari komentar issue (#3905, #4333, #4986, #4992) dijadikan test bernama.
**Effort**: 25 dev-days.

---

## M3 — Token savers (14 dev-days)

**Deliverables**
- **RTK: vendor/adapt crate `rtk` asli** (upstream JS adalah port dari Rust rtk — komentar sumber menyebut `rtk/src/cmds/...` di setiap filter [01 §9]) → evaluasi fork vs port balik; kandidat adapt: `nr-rtk` wrap filter + autodetect (window 1.024 char, urutan 12-filter [01 §9]).
- Kompres 5 shape (OpenAI tool string/array, Claude tool_result, Responses function_call_output, Kiro) + `is_error` preserve.
- Threshold parity: 500 B / 10 MiB; caps per filter.
- Caveman/Ponytail (6 level prompt verbatim [01 §2 rtk]) + custom prompt + `x-9router-token-saver: off`.
- Headroom saver (fail-open, `/v1/compress`, 3 s timeout, diagnostics [01 §9]) — tanpa UI install.
- RTK pre-translate path khusus Cursor ([01 §9]).

**Dependencies**: M1 (pipeline body mut); paralel-able dengan M2.
**Exit criteria (testable)**
1. **Diferensial test JS↔Rust**: korpus 200 tool-output nyata (git diff/log/status, grep, find, ls, tree, build log, cursor glob, numbered read) → output filter Rust **byte-identik** dengan output upstream JS untuk ≥95 % korpus; 5 % sisanya di-audit manual (perbedaan UTF-8 boundary).
2. Test safety: filter error → body asli (fail-open); output lebih besar → body asli.
3. Bench: 100 KB tool_result → RTK path < 3 ms p95.

**Risk**: divergensi port Rust-original vs JS-port (JS sendiri mengejar Rust; ada "JS extras" seperti `searchList`/`readNumbered` [01 §9 registry]) → mitigasi: korpus diferensial + keputusan tertulis per filter: ikuti JS (karena JS yang dipakai user sekarang).
**Effort**: 14 dev-days.

---

## M4 — UI (21 dev-days)

**Deliverables** — v1 scope dari [05 §0/§4]: **4 layar + shell + 20 primitif = 21,0 hari**:
- Wave 0 (9 hari): shell (Sidebar 463 LOC + Header 375 LOC + DashboardLayout), 20 primitif ([05 §2] — Button/Card/Modal/ConfirmModal/Input/Select/Toggle/Badge/SegmentedControl/Tooltip/Drawer/Pagination/Avatar/Loading/Toast + **Table baru** + EmptyState baru), auth guard, `/login`, toast store.
- Wave 1 (12 hari): `/dashboard` (Endpoint & Key), `/dashboard/providers`, `/dashboard/providers/[id]`, `/dashboard/combos`.
- Astro 5 + React islands ([07 §1]); design tokens verbatim [05 §5]; TanStack Query/Table; uPlot chart.
- Serving: pre-compressed immutable assets + `ETag` (rule #7 [07 §3]).
- Endpoint dashboard yang dibutuhkan 4 layar ini (±40 endpoint dari [05 §1]).

**Dependencies**: M0-M2 (API backend); UI bisa mulai paralel dengan M3 (mock API).
**Exit criteria (testable)**
1. Walkthrough e2e (Playwright): login → create API key → add provider connection (API key) → buat combo 2-model → panggil `/v1/chat/completions` via combo dari CLI → lihat request muncul di usage — **semua dari UI Rust, zero upstream code**.
2. Visual regression: 4 layar × (light/dark) screenshot diff vs mockup fidelity kit [05 §5] — threshold pixel-diff < 2 %.
3. `web/dist` ter-kompresi ≤ 2 MB; JS initial ≤ 300 KB ([07 §4 hard]).
4. Dashboard idle backgrounded: < 0,1 req/s polling (rule #8 [07 §3]).

**Risk**: `ModelSelectModal` 882 LOC + 12 `useMemo` ([03 §4]) dan `OAuthModal` 1013 LOC state machine → mitigasi: port ke island dengan reducer eksplisit + test state machine terpisah; mulai dari versi simplified lalu tambah cabang flow.
**Effort**: 21 dev-days.

---

## M5 — Parity sweep (56 dev-days)

**Deliverables** (urutan P0→P2 dari [02]):
- Wave 2 (6 hari): `/dashboard/usage` (tab Overview saja, uPlot), `/dashboard/quota` (simplified [05 §4.2]).
- Wave 3 (7,5 hari): `/dashboard/profile` (SAML/OIDC form → v1 env-config [05 §4.2]), `/dashboard/cli-tools` 4 tool.
- Wave 4 (9,5 hari): media endpoints (embeddings, TTS/STT, image, video — nr-core::media), media-providers screens simplified, proxy-pools CRUD.
- Wave 5 (2,5 hari): token-saver screen, console-log SSE, skills.
- Translator pairs lanjutan: gemini↔openai (L), kiro, ollama, commandcode, vertex ([02 §D]).
- Executor lanjutan: azure, bedrock/vertex (SigV4), github/copilot, qoder, iflow, windsurf, zed, trae, opencode, codebuddy, xiaomi, minimax-code, commandcode ([02 §F P1 list]).
- Web/browser providers via **sidecar bundle** (Node retained, fail-open [07 §5]) + `rquest` TLS-impersonation untuk grok.
- Import/export DB (`exportDb/importDb` parity), OAuth import endpoints (17 route [01 §5]).
- i18n: serve 35 locale JSON literal + rust-i18n server string.
- Cloud sync: **skip** (UNVERIFIED scope [01 §14 q7]) — tandai non-goal v1.

**Dependencies**: M0-M4.
**Exit criteria (testable)**
1. Contract test suite: 113 endpoint `method+path` dari [05 §1] lulus (73 shape-penuh + 8 passthrough; 34 UNVERIFIED diverifikasi saat implement, tidak boleh menambah endpoint baru yang tidak ada route upstream-nya).
2. Golden-file SSE: 10 provider × 3 format klien = 30 fixture event-identik vs upstream ([§Test]).
3. Full budget CI ([07 §4]) lulus hard targets: idle ≤ 60 MB, binary ≤ 25 MB, cold start ≤ 300 ms, `/v1/models` p50 ≤ 8 ms.
4. Dogfood: 1 minggu pemakaian harian (Claude Code + Codex CLI) tanpa fallback ke server upstream JS.

**Risk**: long-tail executor proprietary (kiro event-stream, cursor protobuf) adalah risiko #2 [01 §13] → mitigasi: 10 executor P0 dulu; sisanya tetap lewat generic-compat; cursor = P2 eksplisit ([02 §F]).
**Effort**: 56 dev-days.

---

## First 10 commits

Setiap commit kecil, reviewable, urutan ini membangun fondasi yang di-test dari commit #1:

1. `feat(workspace): cargo workspace 9 crates + nr-server /api/health + tracing` — binary jalan, `cargo test` hijau, CI (build + clippy + fmt) terpasang.
2. `feat(db): nr-db open DATA_DIR sqlite + PRAGMA parity + migrate read path` — buka DB (buat baru bila tidak ada), assert `_meta.schemaVersion` terbaca; unit test pada DB fixture kosong.
3. `test(db): golden fixture — salinan DB upstream ter-seed, reader providerConnections` — fixture binary kecil (~50 KB) + test `GET /api/providers` JSON == golden JSON (diff eksak; ini exit criterion M0 #1, ditulis SEBELUM logika lengkap).
4. `feat(db): settings repo + ArcSwap<Settings> snapshot` — read `mergeWithDefaults` parity; bench micro settings-read < 1 µs p50.
5. `feat(auth): JWT HS256 + jwt-secret file 0600 + login limiter governor` — unit test limiter 5-fail→lock; `/api/auth/login`, `/api/auth/status`.
6. `feat(auth): api-key sk-format + validate + loopback trust matrix middleware` — port tabel `PUBLIC_PREFIXES/ALWAYS_PROTECTED/LOCAL_ONLY` [01 §5] jadi data-driven; integration test path×auth matrix.
7. `feat(providers): registry codegen dari 147 file JS → nr-providers static maps` — build.rs parse `open-sse/providers/registry/*.js` (atau convert sekali ke JSON yang di-commit) → `PROVIDERS/PROVIDER_MODELS/PROVIDER_OAUTH/PROVIDER_MEDIA`; test jumlah provider = 143 & model ≥ 1.253 ([01 §2 provider count]).
8. `feat(core): /v1/models statis + model resolve provider/model+alias` — 862+ model terkirim; bench p50 di CI.
9. `feat(translator): SSE pipeline eventsource-stream + openai passthrough + /v1/chat/completions stream ke openai-compat` — golden SSE fixture pertama (record dari upstream); zero-full-buffer assertion (allocator counter test).
10. `feat(translator): openai↔claude pair + thinking/toolCall concerns` — multi-turn Claude Code fixture; usage write batched; **exit criterion M1 #1 pertama lulus**.

Setelah #10: M1 selesai dengan 10 commit lanjutan (error mapping, key ACL, count_tokens, dll.) mengikuti pola "fixture dulu, kode kemudian".

---

## Test strategy

### 1. Golden-file SSE fixtures per provider
- **Rekaman**: runner Node kecil (dipakai sekali, bukan dependency) mem-proxy request nyata lewat server upstream JS dan merekam `data:` event mentah → `fixtures/sse/{provider}/{client-format}/{scenario}.sse` (scenario: plain, tool-use multi-turn, thinking, error-429, empty-200).
- **Assert**: server Rust dijalankan dengan mock upstream yang replay fixture → event stream keluaran **byte-identik** dengan `fixtures/expected/{...}` (record dari upstream untuk input sama).
- **Cakupan minimum M5**: 10 provider × 3 format klien (openai/claude/gemini) × 5 scenario = 150 fixture; M1 exit = 1 provider × 2 format × 5 scenario.

### 2. Contract tests vs recorded upstream responses
- Basis: 113 endpoint dari [05 §1] (73 ✅ shape penuh, 8 ⚠ passthrough, 34 UNVERIFIED).
- Method: record upstream response per endpoint (seed DB deterministik) → `fixtures/api/{method}-{path}.json`; test Rust server dengan DB seed yang sama → compare (JSON structural + field-type + status code + header kritis seperti `Cache-Control: no-store` settings).
- 34 UNVERIFIED diverifikasi saat implementasi (tidak boleh ada endpoint baru tanpa route upstream — assertion: route table Rust ⊆ route table upstream).
- Tambahan: `__test__` export upstream (`dashboardGuard.js:204` [01 §13]) di-port jadi unit test Rust untuk guard logic.

### 3. Benchmark harness yang assert resource budget di CI
- Job terpisah (`benches/` + `cargo bench` criterion + custom binary `bench-budget`):
  - **Allocator counter** (custom `GlobalAlloc` yang menghitung bytes): assert transien alloc per 100 KB chat request < 150 KB (rule #1 [07 §3]).
  - **Idle RSS**: spawn binary, sleep 25 s, `ps -o rss=` → assert ≤ 60 MB (metodologi identik [04/06]).
  - **Cold start**: poll 200 → assert ≤ 300 ms.
  - **Binary size**: `stat` release binary → assert ≤ 25 MB; `web/dist` ≤ 2 MB.
  - **p50/p95** `/v1/models`, chat-overhead (mock upstream), `/dashboard` → assert [07 §4].
  - **20 stream konkuren**: RSS delta < 5 MB; SSE event count + TTFB.
  - **Prune job**: seed 1 M usageHistory row → prune < 2 s.
- CI: job `budget` gagal build bila angka hard terlampaui (trend dashboard disimpan sebagai artifact untuk mencegah regression pelan).
- **Ratchet rule**: angka current dicatat di `budget.json`; setiap PR boleh memperbaiki (turun) tapi tidak menaikkan > 5 % tanpa review eksplisit.

### 4. Test lain yang wajib
- **Diferensial RTK** (M3): korpus tool-output, output Rust vs JS byte-identik ≥ 95 %.
- **DB round-trip**: buka DB upstream → tulis dari Rust → buka lagi dari Node upstream reader → data terbaca (kompatibilitas dua arah [07 §5 #3]).
- **E2E CLI**: script headless yang drive Claude Code + Codex CLI melawan server Rust (M1/M5 exit criteria).
- **Visual regression UI** (M4): screenshot diff 4 layar × light/dark vs fidelity kit [05 §5], threshold < 2 %.

---

## Ringkasan effort

| Milestone | Dev-days | Kumulatif |
|---|---|---|
| M0 Skeleton | 12 | 12 |
| M1 Core proxy | 20 | 32 |
| M2 Routing | 25 | 57 |
| M3 Token savers | 14 | 71 |
| M4 UI v1 | 21 | 92 |
| M5 Parity sweep | 56 | **148** |

Dengan 2 dev (M3 ∥ M2, M4 ∥ M5-awal): ~**15-16 minggu kalender**. Cut-line rilis publik pertama yang berguna: **akhir M4 (92 dev-days)** — router lengkap + UI 4 layar; M5 = parity jangka panjang.
