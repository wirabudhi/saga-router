# Saga Router

Gateway LLM OpenAI-compatible dalam **satu binary Rust** (sekitar 6 MB, RAM sekitar 7 MB).
Fiturnya: satu endpoint `/v1/chat/completions`, combo model, fallback antar akun dengan
cooldown/backoff, dan pencatatan usage. Tanpa Node.js, tanpa runtime lain, tanpa dashboard
web: konfigurasi lewat satu file `config.toml` dan perintah CLI.

## Fitur

| | |
|---|---|
| `POST /v1/chat/completions` (stream + non-stream), `GET /v1/models`, `GET /health` | ✅ |
| Provider OpenAI-compatible apa pun (`base_url` + API key) | ✅ |
| CodeBuddy CN + intl (header IDE, bentuk pesan, normalisasi stream CN, error 6004 → istirahat sampai jam reset) | ✅ |
| Combo: daftar model yang dicoba berurutan | ✅ |
| Fallback akun: `priority` atau `round-robin`, cooldown per model, backoff eksponensial | ✅ |
| API key klien disimpan sebagai hash SHA-256 | ✅ |
| Usage harian per provider/akun/model (`saga-router usage`) | ✅ |
| Import sekali jalan dari 9router (`saga-router import-9router`) | ✅ |
| Refresh token OAuth CodeBuddy otomatis (5 menit sebelum expired, atau saat 401) | ✅ |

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

## Instalasi

**Binary siap pakai.** Setiap tag `v*` menerbitkan binary statis di GitHub Releases:
Linux x86_64/aarch64 (musl, tanpa dependensi) dan macOS arm64. Tiap file disertai `.sha256`.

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
models = ["cbcn/glm-5.2", "lyber/model-a"]
```

Nama model dari klien bisa berupa `provider/model`, nama combo, atau nama model saja (dicoba
di setiap provider yang mencantumkannya). `provider/model` yang tidak ada di daftar `models`
tetap diteruskan apa adanya.

Saat request gagal:

| Error | Akibat |
|---|---|
| 429, "rate limit", "quota exceeded", dll. | Akun istirahat untuk model itu (2 s, 4 s, 8 s … maks 5 menit), lalu coba akun berikutnya |
| 401/402/403/404 | Akun istirahat 2 menit untuk semua model, lalu coba akun berikutnya |
| 5xx, timeout, koneksi gagal | Akun istirahat 30 detik, lalu coba akun berikutnya |
| CodeBuddy 6004 | Akun istirahat sampai jam reset (maks 30 menit) |
| 4xx lain (mis. konteks terlalu panjang) | Langsung dikembalikan ke klien, tanpa fallback |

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
```

## Struktur

```
crates/
├── saga-core     engine: request builder, SSE (fold/tap usage), aturan fallback, CodeBuddy
├── saga-config   config.toml: parsing, validasi, resolusi model/combo
├── saga-store    state.sqlite: API key (hash), cooldown, usage, token OAuth
└── saga-server   axum server, proxy + fallback, refresh token, CLI, importer 9router
```

`Dockerfile`, `packaging/systemd/`, dan `.github/workflows/` (CI + rilis, hanya langkah shell
tanpa action JavaScript).

## Test

```bash
cargo test --workspace
```

## Lisensi

MIT. Lihat `LICENSE`. Perilaku CodeBuddy dan aturan fallback awalnya dipelajari dari
[9router](https://github.com/decolua/9router) © decolua and contributors (MIT).
