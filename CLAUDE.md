# CLAUDE.md

Panduan untuk Claude Code di repo ini.

## Apa ini

Saga Router: gateway LLM OpenAI-compatible, satu binary Rust, berdiri sendiri. Repo ini
**murni Rust**; jangan menambahkan Node/JS/Python ke runtime, build, maupun tooling.
Kode tidak bergantung pada 9router. Satu-satunya yang mengenal format 9router adalah
importer sekali jalan di `crates/saga-server/src/import.rs` (membaca `data.sqlite` read-only).

## Perintah

```bash
cargo build --workspace
cargo test --workspace          # semua harus hijau
cargo test --workspace --features saga-server/dashboard
cargo run -p saga-server --bin saga-router -- check
```

## Arsitektur

- `saga-core` murni (tanpa disk/config): `upstream` (bangun + kirim request), `sse`
  (fold stream ke JSON, tap usage, peek jawaban kosong), `fallback` (keputusan fallback +
  cooldown), `shape` (normalisasi request: thinking per keluarga model, placeholder
  `reasoning_content`, `stream_options`, `json_schema`, deteksi vision), `quirks/codebuddy`.
- `saga-config`: `config.toml` (provider, akun, combo, server) + resolusi nama model.
- `saga-store`: `state.sqlite` (API key ter-hash, cooldown, usage). Migrasi via
  `PRAGMA user_version`; tambahkan migrasi baru di akhir array, jangan ubah yang lama.
- `saga-server`: `proxy.rs` (loop target × akun), `health.rs` (cooldown di memori +
  ditulis ke store), `tokens.rs` (refresh OAuth CodeBuddy, satu refresh per akun),
  `main.rs` (CLI), `import.rs`.

## Packaging

- `Dockerfile`: build musl di `rust:1-alpine`, hasil akhir `FROM scratch` (TLS pakai webpki-roots
  bawaan, jadi tidak perlu paket CA).
- `packaging/systemd/saga-router.service`: unit dengan hardening; uji ulang di Linux kalau
  mengubah `SystemCallFilter`.
- `.github/workflows/`: hanya langkah `run:` (git, rustup, gh, docker). Jangan tambahkan
  action berbasis JavaScript (`actions/*`).

## Aturan

- Keamanan dulu: API key wajib untuk host non-loopback, key hanya disimpan sebagai hash,
  token akun tidak pernah masuk log/laporan, `config.toml` dan `state.sqlite` mode 600.
- Dashboard web hanya lewat feature `dashboard` (`crates/saga-server/src/dashboard/`):
  HTML dirender server dengan maud, tanpa JavaScript dan tanpa build Node. Build default
  tidak boleh berisi kodenya. Akses: password (argon2, `saga-router dashboard-password`)
  atau, tanpa password, hanya listener loopback + `Host` localhost; request yang mengubah
  data wajib same-origin. Token/key di form bersifat write-only, tidak pernah dirender balik.
- Jangan tambahkan fitur yang sudah di-cut: token saver, web-scraping executor, MITM,
  tunnel, SAML/OIDC, media.
- Jangan tambahkan logika yang mengakali deteksi/anti-abuse provider (mis. menulis ulang
  system prompt klien).
- Commit: Conventional Commits (`feat(core): …`, `fix(server): …`).
