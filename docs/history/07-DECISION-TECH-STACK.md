# 07 — Keputusan Teknologi: Frontend & Rust Stack

> Sintesis dari: [`01-ARCHITECTURE-ANALYSIS.md`](./01-ARCHITECTURE-ANALYSIS.md) · [`03-UI-INVENTORY.md`](./03-UI-INVENTORY.md) · [`04-BASELINE-METRICS.md`](./04-BASELINE-METRICS.md) · [`05-UI-PORT-PLAN.md`](./05-UI-PORT-PLAN.md) · [`06-RUST-PROBE.md`](./06-RUST-PROBE.md).
> Semua angka terukur dikutip dari dokumen tersebut; tidak ada re-measurement. Komitmen yang tidak terukur ditandai *(target)*.

---

## 1. Keputusan: Frontend = **(a) Astro 5 + React islands + TanStack Query/Table**, di-serve sebagai aset statis ter-embed oleh binary Rust.

### Fakta yang menentukan (dari 03/05)

Fakta paling penting dari upstream: dashboard 9Router adalah **SPA praktis penuh yang disalahkan untuk bukan SPA** —
- 47,0 % LOC `src/` adalah client component; 79 % file di `app/(dashboard)` ber-tag `"use client"`; `app/api` 100 % server ([03 §8, "Client/server ratio"]).
- **Nol layar SSR-only**; `page.js` server hanya mengambil `machineId` lalu menyerahkan semua ke `*Client.js`. Semua data via 208 `useEffect`+`fetch` ([03 §8]).
- **Setiap layar di belakang auth** (JWT cookie; `/dashboard` → 307 ke `/login` bila `requireLogin` default, [04 caveat 1]) — tidak ada SEO, tidak ada crawl, tidak ada first-paint-data-binding yang hanya bisa SSR.
- Porsi reusable design system **kecil dan hand-rolled**: 49 file / 9.471 LOC primitives tanpa Radix/shadcn; design tokens = 1 brand scale `#E56A4A`, 2 radius, 5 shadow, 1 font + Material Symbols ([03 §4, §5]).

### Skor tiga opsi

| Kriteria | (a) Astro 5 + React islands | (b) Next.js 16 optimized | (c) Full Rust (Leptos/Dioxus/Yew) |
|---|---|---|---|
| Ukuran artefak terkirim | **~1,5-3 MB** (prefetched JS chunks per-island + gzip; tanpa framework server — Astro islands hanya mengirim JS interaktif; probe menunjukkan aset statis 7,9 MB upstream bisa jauh lebih kecil karena scope v1 = 4 layar + 20 primitif, [05 §0/§4]) | 88 MB `.next/standalone` **terukur** ([04 build]) — bahkan static-export tetap membawa React 19 + Next runtime + hydration graph; Monaco/Recharts/Flow hanya bisa dibuang sebagian | ~0 JS tambahan di binary (Leptos CSR pakai WASM 1-3 MB **per load**); binary +2-6 MB |
| Idle+loaded RSS whole tree | Binary Rust + aset statis = probe floor **12,5 MB** + aset via page-cache, **bukan heap** ([06, proyeksi "embedded dashboard assets +2-6 MB RSS"]) | **154,4 MB idle / 198,8 MB loaded terukur** — 2 proses node; static export tidak menghapus next-server untuk `/api` ([04 prod]) | Sama dengan (a) untuk serving; **tapi** setiap sesi dashboard menjalankan WASM di browser — RSS server sama, RAM klien naik |
| Build time | Astro build ~10-15 s *(target)* untuk 4-6 layar; embed = `include_dir!` + build.rs satu kali | **32,2 s terukur** + peak 2,67 GiB ([04]) | cargo + wasm-pack + trunk: build **dua toolchain**; cold ~30-60 s *(target)* |
| Dev iteration | `astro dev` HMR cepat; island kecil = rebuild cepat; API proxy ke `cargo run` | Next dev = **730,2 MB idle, 5,44 s cold start terukur** ([04 dev]) | Full recompile wasm per perubahan template; hot-reload Leptos masih rapuh — iterasi paling lambat dari ketiganya |
| Pixel-parity dengan upstream | **Tinggi** — HTML/CSS + Tailwind v4 CSS-first tokens verbatim sudah disediakan ([05 §5 fidelity kit]); React islands memungkinkan port 1:1 komponen interaktif (`ModelSelectModal` 882 LOC, `OAuthModal` 1013 LOC) dengan copy-adapt alih-alih rewrite | **Tertinggi secara teori** (kode bisa dipakai ulang hampir langsung), tapi bayar 88 MB + 154 MB selamanya demi itu | **Terendah** — JSX→RSX untuk 33 K LOC dashboard = rewrite penuh; `ModelSelectModal` (12+ `useMemo` bergantung, [03 §4]) praktis tak portabel |
| Risiko ekosistem komponen sulit | Rendah: charts → SVG manual / uPlot kecil (upstream hanya area chart + 2 bar chart, [05 §6]); drag-drop → **tidak dipakai v1** ([05 §4.2], dnd-kit di-drop); topology graph → **di-drop** ([05 §4.2]); OAuth modals → React island port langsung | Rendah juga (semua lib tetap), tapi tetap membawa beratnya | **Tinggi**: tidak ada padanan React Flow, recharts, dnd, Monaco, OAuth-modal-state-machine yang matang di Leptos/Dioxus |
| i18n 35 locale | Mudah: file JSON literal existing (`public/i18n/literals/*.json`, ~1 MB) bisa di-serve sebagai aset; runtime `translate()` kecil di client. v1: `en` saja + struktur key ([05 §6]) | Mudah tapi berat (next-intl atau runtime custom) | Harus port runtime i18n sendiri ke WASM |
| Hiring/maintenance | Rust backend + TS frontend = dua keterampilan paling umum dipasarkan; Astro mirip Next bagi dev React | Paling dikenal | **Rust UI dev hampir tidak ada di pasar**; Leptos API churn masih tinggi |

### Keputusan & alasan (tanpa diplomasi)

**Pilih (a). Astro 5 + React islands + TanStack Query/Table.**

Alasan decisif: upstream **sudah membuktikan** bahwa server-side rendering tidak memberi nilai apa pun di produk ini — 47 % kode client, nol SSR-only screen, semua di balik auth, semua data via `useEffect`. Opsi (b) membayar 88 MB artefak + 154,4 MB RSS (terukur) untuk fitur (RSC/router SSR/hydration graph) yang **tidak dipakai produknya sendiri**; static-export Next tetap membawa runtime React-server. Opsi (c) membayar rewrite penuh 33 K LOC JSX→RSX demi hilangnya JS, padahal komponen tersulit (OAuth state machine 1.013 LOC, model picker 882 LOC, 12+ `useMemo` bergantung) justru yang paling murah dipindah dengan copy-adapt React.

Astro memberikan tepat yang dibutuhkan: HTML statis untuk 80 % area (shell, sidebar, cards, tabel read-only), React island hanya di titik interaktif, output build = folder aset yang `include_dir!`-kan ke binary Rust dan di-serve pre-compressed dengan `ETag`/`Cache-Control: immutable`. Dashboard v1 = 4 layar + shell + 20 primitif = **21 hari** ([05 §0]), dan dependency berat upstream (Monaco 103 MB, React Flow 3,5 MB, dnd-kit 1,9 MB, Recharts 9,3 MB) **semuanya sudah di-scope-out dari v1** ([05 §4.2/§4.3]) — jadi bundle JS kecil secara desain, bukan optimasi.

TanStack Query menggantikan anti-pattern terukur di upstream: waterfall `useEffect`-fetch, N+1 fetch per kartu, polling 7 interval berbeda (1 s/1,5 s/3 s/5 s/10 s/30 s/60 s) tanpa visibility check ([03 §8 "Pola pemborosan"]). Query memberikan cache + dedupe + `refetchInterval` terpusat untuk separuh kode itu.

---

## 2. Keputusan: Rust stack, konkrit

| Concern | Crate | Versi (saat tulis) | Why |
|---|---|---|---|
| HTTP server | **axum** | 0.8 | Probe membuktikan pola ini (`axum`+`hyper`, 12,5 MB idle, 0,43 ms p50, [06]). Middleware tower cocok untuk matrix auth 174-route ([01 §5]) |
| Async runtime | **tokio** | 1.x (LTS) | Probe: 13 thread/12 core; bisa di-tune `worker_threads`. Interval scheduler untuk background timers ([01 §11 hotspot #7]) |
| HTTP client | **reqwest** (+ `http2`) + **rquest** untuk impersonation | 0.12 / 0.x | reqwest: pool koneksi + proxy per-koneksi (HTTP/SOCKS5) + HTTP/2 — menggantikan undici `Agent`/`ProxyAgent` ([01 §11 hotspot #8]). **TLS fingerprint**: `rquest` (fork reqwest dengan uTLS/Chrome JA3) untuk grok-web & web-scraping providers yang upstream tangani via `wreq-js` chrome_146 ([01 §6 ganjil]); bila `rquest` belum stabil untuk semua kasus, fallback = sidecar `wreq` native seperti rencana [01 §12] |
| SSE streaming | **eventsource-stream** + **futures** | 0.2 / 0.3 | Parser SSE per-event tanpa buffer body penuh; probe: 202 event/380 ms overhead, 20 stream konkuren +1,1 MB ([06 streaming]) |
| JSON | **serde** + **serde_json** (`Value` hanya di pivot translator) | 1 / 1.0.x | Hotspot terukur: JSON re-serialized ≥6×/request di upstream ([01 §11 hotspot #1]). `simd-json` (0.14) hanya jika profil menunjukkan parse-time dominan — **jangan mulai dengan itu**: benefit `simd-json` muncul di payload multi-MB, sedangkan muatan nyata chat 10-500 KB, dan API-nya `&mut Value` tidak zero-copy sehingga menambah kompleksitas. Keputusan: `serde_json` untuk typed path, `Value` untuk passthrough lossless; revisi simd-json setelah benchmark M1 |
| SQLite | **rusqlite** (feature `bundled`) + **tokio-rusqlite** | 0.32 / 0.5 | **Bukan sqlx** — alasan: kita harus membuka **file DB user existing** (`~/.9router/db/data.sqlite`) dengan skema, WAL, dan PRAGMA identik ([01 §4]); `rusqlite`+bundled = SQLite sama persis, `pragma()` fine-grained per koneksi, prepared-statement cache otomatis, tanpa async DB pool yang mengabstraksi PRAGMA. Probe sudah memvalidasi: rusqlite 0.32 bundled + WAL + `synchronous=NORMAL` ([06 §B]). sqlx memberi compile-check SQL tapi migration story-nya (`.sql` terpisah, `user_version` sendiri) bertabrakan dengan `_meta.schemaVersion` upstream ([01 §4]) |
| Secrets at-rest | **keyring** (3.x) + kolom `data` ter-enskripsi opsional (AES-GCM via **aes-gcm** + key di keychain) | — | Kelemahan terukur upstream: token plaintext di `providerConnections.data` ([01 §7]). Migrasi: v1 Rust **membaca plaintext apa adanya** (compat); saat pertama kali koneksi di-save dari UI Rust, tulis `data_v2` ter-enskripsi + `data=null`; reader membaca `data_v2 ?? data`. DB upstream tetap bisa dibuka Node (kolom `data` tak tersentuh). Opt-out env `NR_SECRETS=plain`. **Perlu keputusan owner** ([01 §14 q1]) |
| Config/settings | **serde** + **arc-swap** + **figment** (env+file) | 1 / 1.7 / 0.10 | `ArcSwap<Settings>` menggantikan 3× SELECT+JSON.parse blob per request tanpa cache ([01 §11 hotspot #4]); tulis DB tetap (source of truth), swap cache setelah write |
| Logging/telemetry | **tracing** + **tracing-subscriber** (fmt + `console` layer) | 0.1 / 0.3 | Struktur span menggantikan "▶" log line upstream; ring buffer 200 baris → SSE `/api/translator/console-logs/stream` (upstream: `consoleLogBuffer` 100 ms flush, [01 §11 hotspot #7]) |
| Rate limiting | **governor** | 0.10 | Login limiter 5-fail→lock 30 s-30 m ([01 §5 auth]) + per-key/IP limiter `/v1`; `governor` = GCRA token bucket, in-mem, zero-allocation steady state |
| JWT | **jsonwebtoken** | 9 | Parity HS256/24 h/jwt-secret-file-0600 ([01 §7]); ganti `jose` |
| Password hashing | **argon2** (dengan fallback **bcrypt** crate untuk verifikasi DB lama) | 0.5 / 0.15 | bcryptjs upstream = bcrypt `$2a$`; verifikasi existing password pakai bcrypt, hash baru pakai argon2id (peningkatan yang tidak memutus DB lama) |
| i18n | **rust-i18n** / fluent-rs untuk string server + JSON literal (35 locale) sebagai aset statis untuk client | 3.x / — | Upstream: 34 file JSON literal ~1 MB + `translate()` runtime custom ([03 §1]); serve JSON apa adanya ke client Astro, server-side string (error message) via rust-i18n. v1: `en` penuh + key structure untuk 34 locale lain ([05 §6]) |
| Tabel UI | **@tanstack/table** + **@tanstack/query** (React island) | 8 / 5 | Primitif `Table` tidak ada di upstream ([05 §2 #16]) — semua ad-hoc; v1 menulis 1 primitif dengan sorting+pagination (virtual scroll opsional >200 baris) |
| Charts | **uPlot** (atau SVG manual) di island | 1.6 | Hanya butuh area chart + 2 bar chart ([05 §6]); 44 KB vs Recharts 9,3 MB |

---

## 3. Daftar "lighter by design"

Setiap aturan terikat hotspot [01 §11] dan punya verifikasi konkret:

| # | Hotspot ([01 §11]) | Aturan | Efek terukur yang diharapkan | Verifikasi |
|---|---|---|---|---|
| 1 | JSON ≥6×/request (#1) | **Body request masuk sebagai `Bytes`, tidak di-`clone`**; parse `serde_json::Value` sekali; semua mutasi (translate/saver/patch) pada `&mut Value` yang sama; re-serialize **sekali** ke upstream. Typed struct hanya untuk field yang dipakai pipeline (header-ish), tidak untuk body penuh | Alokasi sementara/request 100 KB: upstream ≥600 KB → target <150 KB *(target)* | `criterion` bench pipeline chat 100 KB body; assert `GlobalAlloc` counter (custom allocator counting bytes) < budget |
| 2 | Buffering penuh respons non-stream/forced-SSE (#2) | **Tidak pernah `text()`/`json()` seluruh body upstream** kecuali non-stream JSON yang memang kecil; SSE→JSON via fold incremental; combo peek = buffer **8 event pertama** lalu tee (upstream tahan 45 s deadline buffer penuh, [01 §3 langkah 10]) | 10 respons 1 MB paralel: upstream 20-40 MB transien → target <5 MB *(target)* | Test: 10 stream 1 MB konkuren + heaptrack; assert peak RSS delta <5 MB |
| 3 | `accumulatedContent +=` per delta (#3) | Akumulasi konten hanya bila observability ON; default: counter byte + hash untuk log, usage dari field upstream atau delta-count (upstream concat string tanpa cap, [01 §10]) | Stream 500 K char: upstream ≥1 MB → target ~0 | Unit test asserting no content buffer exists bila flag off (type-level: buffer hanya ada di dalam `if let Some(obs)`) |
| 4 | `getSettings()` 3× SELECT+parse/request (#4) | **`ArcSwap<Settings>` snapshot**; read = 1 atomic load per request; write path = DB transaction → `store(new_snapshot)`; invalidasi terpusat | Hilangkan ~3 SQL call + JSON parse/request *(target ~0,1-0,5 ms saved; [01 §11] estimasi)* | Bench `/v1/chat/completions` mock provider: p50 delta vs path tanpa cache; CI assert <0,2 ms settings overhead |
| 5 | `usageHistory` unbounded (#6) | **Rollup-and-prune**: job harian — data >90 hari (configurable) di-rollup ke `usageDaily` lalu `DELETE ... WHERE id <= (SELECT id ... LIMIT n)` batch 10 K; writer task tunggal via channel (batch 50 ms), bukan transaction per request (upstream: 1 tx/request + statement tanpa prepare-cache, [01 §11 #5]) | DB tidak pernah >~150 MB pada 10 rps konstan; write tidak di critical path request *(target)* | CI job: seed 1 M row, jalankan prune, assert row count + waktu <2 s; bench write latency p99 <1 ms dari path request |
| 6 | Agent/proxy per-call path (#8) | **Satu `reqwest::Client` global** per (proxy-config, TLS-profile) tuple, `LruCache` 16 entri; HTTP/2 keep-alive ke provider tetap | Handshake TLS per request → reuse; probe menunjukkan infra cost rendah ([06]) | Metric `hyper` client pool hits vs misses di `/metrics`; assert >95 % reuse pada bench 100 req same provider |
| 7 | React runtime per halaman + polling agresif ([03 §8]) | **UI = pre-compressed immutable assets**: build Astro → gzip+brotli sekali → `include_dir!` → serve dengan `ETag` (content hash) + `Cache-Control: public, max-age=31536000, immutable` (hashed filename); HTML shell `no-store` | Tidak ada JS runtime di server; load ulang dashboard = 304/cache-hit; JS payload v1 ~<300 KB *(target)* vs 7,9 MB `.next/static` upstream ([04]) | CI: assert total `web/dist` <2 MB; test SSE `Cache-Control` header eksplisit |
| 8 | Polling 7 interval tanpa visibility ([03 §8]) | TanStack Query `refetchInterval` terpusat + `refetchIntervalInBackground:false`; SSE push (`/api/usage/stream` parity) untuk data live alih-alih poll | Jumlah request idle dashboard: upstream ~0,7-1,2 req/s/tab → target <0,1 req/s/tab *(target)* | Test e2e: buka dashboard, tunggu 60 s tab backgrounded, assert request count |
| 9 | Driver fallback chain + sqljs WASM ([01 §4]) | rusqlite bundled tunggal — hapus 4 adapter + sqljs 30 MB dari dependency server | -30 MB deps, -kompleksitas; DB behavior identik ([06 §B]) | Migrasi test: buka DB upstream nyata (fixture), dump provider list, diff dengan Node reader |
| 10 | GC churn / V8 baseline (semua) | — (implisit) | Probe floor: 12,5 MB idle vs 154,4 MB upstream ([06 side-by-side]) | CI budget assertion (lihat §4) |

---

## 4. Resource budget dengan angka

Basis: probe terukur ([06]) + proyeksi per-komponen ([06 "Projected budget"]) + alokasi kami. **Hard requirement** = gagal CI release; **stretch** = dilaporkan, tidak memblok.

| Metrik | Target | Hard/stretch | Dasar alokasi |
|---|---|---|---|
| Idle RSS (tanpa sidecar) | **≤ 60 MB** (stretch **≤ 45 MB**) | **hard** | Probe floor 12,5 MB + katalog 5,6 K model +8-15 MB + SQLite cache 8-24 MB (cap `cache_size=-8000` = 8 MB, keputusan lebih rendah dari upstream 64 MB) + credential state 3-8 MB + TLS/log 5-12 MB ([06 proyeksi 45-85 MB]; kami cap cache_size & lazy-load katalog → 45-60) |
| RSS 10 stream SSE konkuren | **≤ 65 MB** | **hard** | Probe: 20 stream = +1,1 MB ([06]); buffer 8-event combo peek + ring per stream ~32 KB × 10 |
| Cold start → first 200 | **≤ 300 ms** (stretch **≤ 150 ms**) | **hard** | Probe 139 ms termasuk open SQLite ([06]); tambahan: lazy katalog + auth init. Batas 300 ms = 3× probe untuk margin migrasi |
| Ukuran binary | **≤ 25 MB** (stretch ≤ 20 MB) | **hard** | Probe 2,55 MB + UI asset embed 6-10 MB (v1 4 layar, jauh di bawah 7,9 MB upstream) + TLS roots + logic ([06 proyeksi 15-25 MB]) |
| UI asset size (web/dist, ter-kompres) | **≤ 2 MB** | **hard** | v1 = 4 layar + 20 primitif tanpa Monaco/Flow/dnd/Recharts ([05 §4.3]) |
| Build time (release, warm deps) | **≤ 90 s** Rust + ≤ 30 s Astro | **stretch** | Probe cold 21 s ([06]); full app 4× lebih banyak crate; Astro 4-6 layar kecil |
| p50 `/v1/models` | **≤ 8 ms** | **hard** | Probe 0,72 ms serialize-only ([06]); + DB read + katalog merge; upstream 65,4 ms ([04]) |
| p95 `/v1/models` | **≤ 20 ms** | **stretch** | distribusi + kontensi tokio |
| p50 `/v1/chat/completions` (overhead proxy, mock upstream) | **≤ 2 ms** | **hard** | Probe 0,51 ms + translate+saver path; upstream tidak terukur ([06 FAILED row]) — dibanding ke mock upstream lokal |
| p95 chat overhead | **≤ 8 ms** | **stretch** | — |
| p50 `/dashboard` (asset, cache-hit) | **≤ 3 ms** | **stretch** | Probe 0,43 ms ([06]); HTML kecil + static |
| Threads idle | ≤ 16 (tuned `worker_threads`) | **stretch** | Probe 13 default ([06 caveat 8]) |
| Throughput `/v1/models` c=10 | ≥ 2.000 req/s | **stretch** | Probe 6.693 req/s ([06]) — full app lebih berat, margin 3× |

**CI budget assertion**: benchmark harness (lihat [08 §test strategy]) menjalankan probe-equivalent pada setiap PR: idle RSS, cold start, binary size, `/v1/models` p50. Melewati angka hard = gagal CI.

---

## 5. Parity contract

### Non-negotiable (harus identik, di-test)

1. **Wire behaviour `/v1/*`**: path lengkap termasuk rewrites `/v1/v1/*`, `/codex/*`→responses, `/responses`, `/v1beta/*` ([01 §5, next.config.mjs:65-88]); CORS header pattern; error envelope `{error}` + status; `retry-after` semantics saat all-accounts-locked ([01 §3 langkah 5]).
2. **API key format**: `sk-{machineId}-{keyId}-{crc8}` dengan HMAC-SHA256 `API_KEY_SECRET` ([01 §7]); kunci lama user tetap valid.
3. **Buka DB existing in-place**: `~/.9router/db/data.sqlite`, skema 8 tabel + kv identik, `_meta.schemaVersion`, `modelLock_*` flat keys, migrasi additive idempotent ([01 §4]); NUL-safe binding.
4. **Model id syntax**: `provider/model` + alias (`kr`=kiro dll.) + model alias (kv `modelAliases`) + combo name (tanpa `/`) + provider-node prefix user + marker `[1m]` strip ([01 §3 langkah 6]).
5. **4 token savers**: RTK (12 filter, caps Rust-parity: 500 B/10 MiB threshold, hunk 100, grep 10/file, dst. [01 §9]), caveman/ponytail (6 level prompt verbatim), custom prompt, headroom (fail-open, `/v1/compress`, 3 s timeout) — pxpipe eksplisit di-skip v1.
6. **Design tokens**: brand scale `#E56A4A`, 2 radius (10/14 px), 5 shadow, Inter + Material Symbols, dark/light class `.dark` — verbatim dari [05 §5 fidelity kit]. Token CSS yang tak terdefinisi di upstream (`bg-background` dll., 133 pemakaian) **diperbaiki** (alias ke token valid), dicatat sebagai intentional divergence.
7. **Endpoint contract dashboard**: shape `ProviderConnection` (termasuk normalisasi `isActive` boolean, `toProviderConnectionResponse` membuang token [05 §1.0]), `ApiKey`, `Combo`, `ProxyPool`, timestamp ISO-8601, `Cache-Control: no-store` di settings.

### Yang sengaja diubah (dan kenapa)

| Perubahan | Kenapa |
|---|---|
| **Tidak ada MITM sidecar di v1** | Butuh cert root CA + sudo password + DNS override ([01 §2 mitm]); P2, tidak memblok produk inti ([02 §F]) |
| **Tidak ada Monaco** | 103 MB untuk 1 halaman debug yang di-scope-out v1 ([05 §4.3]) |
| **Tidak ada React Flow topology** | 487 LOC + 3,5 MB + animasi custom, dekoratif ([05 §4.2]) |
| **Browser/wreq providers via sidecar, bukan in-proc** | rustls tidak bisa chrome_146; kelola via `nr-sidecar`, fail-open ([01 §12 divergensi 7]) |
| **Settings cached (`ArcSwap`)** | 3× SELECT+parse/request tanpa cache ([01 §11 #4]) — internal, wire behaviour tak berubah |
| **`usageHistory` retention 90 hari** | Upstream unbounded ([01 §11 #6]) — data lama di-rollup ke `usageDaily` sebelum delete; chart `period=all` tetap benar |
| **Secrets: `data_v2` ter-enskripsi untuk koneksi baru** | Plaintext = kelemahan terukur ([01 §7]); migrasi dua-kolom tidak memutus Node ([02 §H]) — *perlu owner sign-off* |
| **Argon2id untuk password baru, bcrypt verify untuk lama** | Peningkatan tanpa breaking ([01 §7]) |
| **i18n v1: `en` saja** | 34 locale lain = ~1 MB literal untuk fitur minoritas ([05 §6]); struktur key siap, data di-serve jika ada |
| **CLI tools v1: 4 tool** (claude/codex/opencode/cursor) | 27 kartu × ~500 LOC menutup 20 % pemakaian ([05 §4.2]) |
| **Headroom: parity tapi tanpa UI install/manage** | Install Python + model ~1 GB bukan scope v1 ([05 §4.2]); endpoint settings tetap ada |

---

*Terhubung: [08-ROADMAP.md](./08-ROADMAP.md) mengeksekusi keputusan dokumen ini.*
