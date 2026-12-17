# CLAUDE.md

Panduan untuk Claude Code di repo ini.

## Apa ini

Saga Router: rewrite Rust dari 9router (gateway LLM OpenAI-compatible). Repo ini **murni
Rust**; jangan menambahkan Node/JS/Python ke runtime, build, maupun tooling. Kode JS 9router
asli ada di branch `master` dan remote `upstream` (`decolua/9router`), dipakai hanya sebagai
referensi perilaku.

## Perintah

```bash
cargo build --workspace
cargo test --workspace          # semua harus hijau; 1 test UI sengaja #[ignore]
cargo run -p saga-server --bin saga-router
```

## Arsitektur

- `saga-core` murni (tanpa DB/IO server): pipeline `prepare_openai`/`prepare_anthropic` →
  `HttpExecutor` → `execute_streaming`/`execute_non_streaming`. Aturan fallback di
  `routing/error_rules.rs` meniru `open-sse/config/errorConfig.js` + `services/accountFallback.js`.
- `saga-server/src/proxy.rs`: loop combo + akun, cooldown/model lock disimpan ke DB, usage.
- `saga-db`: rusqlite ke `data.sqlite` 9router. **Kompatibilitas skema dengan 9router wajib dijaga**,
  karena Saga Router dipakai sebagai drop-in di server yang sama.
- Setiap perilaku yang meniru upstream diberi komentar rujukan file upstream (`file.js:baris`).
  Pertahankan kebiasaan ini.

## Aturan

- Keamanan dulu: auth API key, kebocoran kredensial/token, header `X-Forwarded-For`, SSRF.
- Jangan port fitur yang di-cut (token saver, web-scraping executor, MITM, tunnel, SAML/OIDC, media).
- Jangan port logika yang mengakali deteksi/anti-abuse provider (mis. `AGENT_PATTERN` CodeBuddy).
- Commit: Conventional Commits (`feat(core): …`, `fix(server): …`).
