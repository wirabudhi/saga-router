# Saga Router

Gateway LLM OpenAI-compatible dalam **satu binary Rust** (sekitar 6 MB, RAM sekitar 7 MB).
Fiturnya: satu endpoint `/v1/chat/completions`, combo model, fallback antar akun dengan
cooldown/backoff, dan pencatatan usage. Tanpa Node.js dan tanpa runtime lain: konfigurasi lewat
satu file `config.toml` dan perintah CLI, atau lewat dashboard web opsional (varian `dashboard`).

## Fitur

| | |
|---|---|
| `POST /v1/chat/completions` (stream + non-stream), `GET /v1/models`, `GET /health` | ✅ |
| Provider OpenAI-compatible apa pun (`base_url` + API key) | ✅ |
| CodeBuddy CN + intl (header IDE, bentuk pesan, normalisasi stream CN, error 6004 → istirahat sampai jam reset) | ✅ |
| Combo: `fallback` (berurutan) atau `round-robin` (dengan `sticky_limit`); jawaban kosong pindah ke model berikutnya; request bergambar didahulukan ke model vision | ✅ |
| Normalisasi request: `reasoning_content` placeholder untuk DeepSeek/Kimi, level thinking per keluarga model, sufiks `model(high)` | ✅ |
| Fallback akun: `priority` atau `round-robin`, cooldown per model, backoff eksponensial | ✅ |
| API key klien disimpan sebagai hash SHA-256 | ✅ |
| Usage harian per provider/akun/model (`saga-router usage`) | ✅ |
| Import sekali jalan dari 9router (`saga-router import-9router`) | ✅ |
| Refresh token OAuth CodeBuddy otomatis (5 menit sebelum expired, atau saat 401) | ✅ |
| Reload config tanpa restart (`kill -HUP`) | ✅ |
| Dashboard web `/admin` (varian `dashboard`): provider, akun, combo, API key, usage | ✅ |

## Mulai

```bash
cargo build --release
./target/release/saga-router init                 # tulis ~/.saga-router/config.toml
$EDITOR ~/.saga-router/config.toml                # isi provider & akun
./target/release/saga-router keys create omp      # API key untuk klien (tampil sekali)
./target/release/saga-router check                # validasi config
./target/release/saga-router                      # jalan di 127.0.0.1:20128
```

Pindah dari 9router (database-nya cuma dibaca, tidak diubah):

```bash
saga-router import-9router                        # default ~/.9router/db/data.sqlite
saga-router import-9router /path/ke/data.sqlite --force   # timpa config (ada .bak)
```

Importer membawa akun CodeBuddy, node OpenAI-compatible beserta akunnya, model custom, combo,
dan API key aktif. Nama model (`cbcn/glm-5.2`, `lyber/…`, nama combo) dan API key klien tetap
sama, jadi konfigurasi klien tidak perlu diubah. Yang tidak didukung dicantumkan di laporan.

## Dashboard (opsional)

Varian `dashboard` menambahkan halaman web di `/admin`: ringkasan status, endpoint & API key,
provider dan akunnya (tambah/edit/hapus, reset cooldown), combo, grafik usage, dan Quota
Tracker (sisa kredit CodeBuddy per akun: paket bulanan dan bonus, di-cache 10 menit). Halamannya
dirender server dari Rust, tanpa JavaScript; perubahan langsung berlaku tanpa restart.
Build biasa tidak berisi kode dashboard sama sekali.

```bash
cargo build --release --features saga-server/dashboard
./target/release/saga-router                      # buka http://localhost:20128/admin
```

- Saga jalan di `127.0.0.1` (default): dashboard terbuka tanpa login, hanya dari komputer itu.
- Saga dibuka ke jaringan (`0.0.0.0`, Docker): dashboard mati sampai password di-set:
  `saga-router dashboard-password` (hapus dengan `--clear`).
- Menyimpan dari dashboard menulis ulang `config.toml` (komentar hilang; versi sebelumnya
  disimpan sebagai `config.toml.bak`). Key dan token di form hanya bisa ditulis, tidak pernah
  ditampilkan lagi.

## Instalasi

**Binary siap pakai.** Setiap tag `v*` menerbitkan binary statis di GitHub Releases:
Linux x86_64/aarch64 (musl, tanpa dependensi) dan macOS arm64, masing-masing versi biasa
(`saga-router-*`) dan versi dengan dashboard (`saga-router-dashboard-*`). Tiap file disertai
`.sha256`. Image Docker: `ghcr.io/wirabudhi/saga-router:<versi>` dan `:<versi>-dashboard`.

**Docker** (image `FROM scratch`, sekitar 7,6 MB, user non-root, data di volume `/data`):

```bash
docker build -t saga-router .                       # atau: ghcr.io/wirabudhi/saga-router
docker run --rm -v saga:/data saga-router init
docker run --rm -v saga:/data -v /path/ke/9router/db:/import:ro saga-router import-9router /import/data.sqlite --force
docker run --rm -v saga:/data saga-router keys create omp
docker run -d --name saga --restart unless-stopped -p 20128:20128 -v saga:/data saga-router
```

Image ini memakai `SAGA_HOST=0.0.0.0`, jadi API key wajib. Health check memakai
`saga-router healthcheck` (image tidak punya shell maupun curl).

**systemd (VPS):** lihat `packaging/systemd/saga-router.service`. Unit ini memakai user khusus,
data di `/var/lib/saga-router` (mode 700), sandbox systemd (skor `systemd-analyze security`
3.4), dan batas memori 256 MB. Langkah instalasinya ada di komentar bagian atas file itu.

## config.toml

```toml
[server]
host = "127.0.0.1"        # "0.0.0.0" untuk klien remote (API key wajib)
port = 20128
require_api_key = true    # hanya bisa false kalau host loopback
# worker_threads = 2

[[providers]]
id = "lyber"                              # prefix model: "lyber/<model>"
base_url = "https://api.example.com/v1"
models = ["model-a", { id = "fast", upstream = "model-a-turbo" }]
strategy = "priority"                     # atau "round-robin"

  [[providers.accounts]]
  name = "main"
  api_key_env = "LYBER_API_KEY"           # atau api_key = "..."
  priority = 1                            # kecil dicoba duluan

[[providers]]
id = "cbcn"
kind = "codebuddy-cn"                     # atau "codebuddy-intl"; base_url opsional
aliases = ["codebuddy-cn"]
models = ["glm-5.2"]

  [[providers.accounts]]
  name = "account-1"
  api_key = "<access token>"
  refresh_token = "<refresh token>"       # opsional: access token diperbarui otomatis
  expires_at = "2026-12-31T00:00:00Z"     # opsional: kapan access token habis

[[combos]]
name = "smart"
models = ["cbcn/glm-5.2", "lyber/model-a"]   # entri bisa diberi level: "cbcn/glm-5.2(high)"
# strategy = "round-robin"   # default "fallback"
# sticky_limit = 3           # round-robin: jumlah request per model sebelum gantian
```

Nama model dari klien bisa berupa `provider/model`, nama combo, atau nama model saja (dicoba
di setiap provider yang mencantumkannya). `provider/model` yang tidak ada di daftar `models`
tetap diteruskan apa adanya.

Level thinking bisa ditulis di nama model: `lyber/m1(high)`, `cbcn/deepseek-v4-pro(off)`, atau
budget token `kimi-k2.6(8000)`. Bentuk thinking dari klien (`reasoning_effort`, `reasoning.effort`,
`thinking`, `enable_thinking`) diubah ke bentuk yang diminta keluarga modelnya:

| Keluarga | Yang dikirim ke upstream |
|---|---|
| DeepSeek / MiMo | `thinking: {type: enabled\|disabled}` + `reasoning_effort` `high`/`max` (atau `low` kalau model mendukung) |
| Kimi | `reasoning_effort` (`auto`→`high`, `minimal`→`low`, `xhigh`→`max`); `off` → `thinking: disabled` |
| GLM | `thinking: enabled` + `reasoning_effort` `low`/`high`/`max` (GLM-5.2 ke atas); `off` → `enable_thinking: false` |
| MiniMax | `thinking: {type: adaptive\|disabled}` |
| Lainnya | `reasoning_effort`; `max`/`ultra` diturunkan ke `xhigh` kecuali model mendukungnya |

Model yang tidak bisa mematikan thinking (mis. GLM-5.3, Kimi K3) mendapat level terendah
sebagai ganti `off`. Request tanpa permintaan thinking tidak diubah. Untuk provider
OpenAI-compatible, `stream_options` dibuang pada request non-stream dan `response_format`
`json_schema` diubah menjadi instruksi di system prompt + `json_object`.

Saat request gagal:

| Error | Akibat |
|---|---|
| 429, "rate limit", "tokens per minute", "exceeded your current quota", dll. | Akun istirahat untuk model itu (2 s, 4 s, 8 s … maks 5 menit), lalu coba akun berikutnya |
| "request not allowed" | Akun istirahat 5 detik |
| "improperly formed request", "no credentials" | Akun istirahat 2 menit |
| 401/402/403/404 | Akun istirahat 2 menit untuk semua model, lalu coba akun berikutnya |
| 5xx, timeout, koneksi gagal | Akun istirahat 30 detik, lalu coba akun berikutnya |
| CodeBuddy 6004 | Akun istirahat sampai jam reset (maks 30 menit) |
| CodeBuddy intl "request illegal" / "conversation id missing" | Backoff seperti rate limit |
| 4xx lain (mis. konteks terlalu panjang) | Langsung dikembalikan ke klien, tanpa fallback |
| 200 tanpa isi (di combo) | Pindah ke model berikutnya tanpa mengistirahatkan akun; stream "diintip" sampai ada teks/tool call (maks 45 detik) |

Kalau semua akun sedang istirahat, klien menerima 429 dengan header `Retry-After`.

Token CodeBuddy: akun dengan `refresh_token` diperbarui otomatis 5 menit sebelum `expires_at`,
atau saat gateway menjawab 401 (lalu request diulang sekali dengan akun yang sama). Token hasil
pembaruan disimpan di `state.sqlite`, jadi tetap terpakai setelah restart. Kalau lo login ulang
dan menaruh `refresh_token` baru di config, token baru itu yang dipakai. `saga-router check`
menampilkan kapan tiap token habis.

## File & environment

- `SAGA_HOME` (default `~/.saga-router`, mode 700): `config.toml` (berisi token, mode 600) dan
  `state.sqlite` (mode 600: hash API key, cooldown, usage, token OAuth hasil pembaruan).
- `--config <file>`: pakai config lain.
- `SAGA_HOST`, `SAGA_PORT`: timpa `[server]`.
- `RUST_LOG`: level log (default `info`). Token dan API key tidak pernah ditulis ke log.

## Perintah

```
saga-router [serve]              jalankan server
saga-router init                 tulis config awal
saga-router check                validasi config, tampilkan akun yang sedang istirahat
saga-router keys create <nama>   buat API key klien
saga-router keys list | revoke <id|nama>
saga-router usage [hari]
saga-router import-9router [file] [--force]
saga-router healthcheck          exit 0 kalau server lokal menjawab /health
saga-router dashboard-password [--clear]   (varian dashboard) set password /admin
```

`kill -HUP <pid>` membaca ulang `config.toml` tanpa memutus koneksi (host/port tetap butuh restart).

## Struktur

```
crates/
├── saga-core     engine: request builder, SSE (fold/tap usage), aturan fallback, CodeBuddy
├── saga-config   config.toml: parsing, validasi, resolusi model/combo
├── saga-store    state.sqlite: API key (hash), cooldown, usage, token OAuth
└── saga-server   axum server, proxy + fallback, refresh token, CLI, importer 9router,
                  dashboard /admin (feature `dashboard`)
```

`Dockerfile`, `packaging/systemd/`, dan `.github/workflows/` (CI + rilis, hanya langkah shell
tanpa action JavaScript).

## Test

```bash
cargo test --workspace
cargo test --workspace --features saga-server/dashboard
```

## Lisensi

MIT. Lihat `LICENSE`. Perilaku CodeBuddy dan aturan fallback awalnya dipelajari dari
[9router](https://github.com/decolua/9router) © decolua and contributors (MIT).
