# Saga Router

Gateway LLM OpenAI-compatible dalam **satu binary Rust**. Saga Router adalah rewrite
ramping dari [9router](https://github.com/decolua/9router) (MIT): satu endpoint `/v1/*`,
combo model, fallback antar akun dengan cooldown/backoff, dan pencatatan usage.

Repo ini **100% Rust**. Tidak ada Node.js, Next.js, atau JavaScript di runtime maupun build.

## Status

| Bagian | Status |
|---|---|
| `/v1/chat/completions`, `/v1/messages`, `/v1/models` (stream + non-stream) | ✅ |
| Combo fallback + account fallback (aturan error & backoff paritas dengan 9router) | ✅ |
| Baca/tulis `data.sqlite` milik 9router (drop-in, tanpa migrasi) | ✅ |
| Validasi API key format 9router (`sk-{machineId}-{keyId}-{crc8}`) | ✅ |
| Executor CodeBuddy CN + intl (force stream, bentuk pesan, header IDE, normalisasi stream CN, 6004 → cooldown sampai reset) | ✅ |
| Refresh token OAuth | ⏳ Fase 2 |
| Dashboard (Rust → WASM) | ⏳ Fase 3 |

Fitur 9router yang sengaja **tidak** dibawa: token saver (RTK/caveman/ponytail/headroom),
executor web-scraping, MITM, tunnel, SAML/OIDC, media (image/TTS/STT/video).

## Struktur

```
crates/
├── saga-server   axum: /v1/* proxy, /api/* management, binary `saga-router`
├── saga-core     pipeline, executor HTTP, streaming SSE, translator, combo, account fallback
├── saga-db       rusqlite (bundled) ke data.sqlite 9router
├── saga-auth     validasi API key
└── saga-config   DATA_DIR / PORT
catalog/          data provider & model (diekstrak dari 9router v0.5.112)
fixtures/         seed.sql untuk test
docs/history/     catatan rewrite sebelumnya (M0–M5)
```

## Menjalankan

```bash
cargo build --release
DATA_DIR=~/.9router PORT=20128 ./target/release/saga-router
```

- `DATA_DIR`: folder data. Default `~/.9router`, sama dengan 9router supaya bisa langsung
  memakai database yang sudah ada. Database harus sudah ada (dibuat oleh 9router).
- `PORT` (default `20128`), `HOSTNAME`/`HOST`.
- `API_KEY_SECRET`: harus sama dengan instance 9router asal, supaya API key lama tetap valid.
- `INITIAL_PASSWORD`: password dashboard kalau belum ada yang tersimpan. Tanpa ini (dan tanpa password tersimpan), login ditolak dan management API hanya bisa diakses dari localhost. Tidak ada password bawaan.

## Test

```bash
cargo test --workspace
```

## Lisensi

MIT. Lihat `LICENSE`. Berbasis 9router © decolua and contributors.
