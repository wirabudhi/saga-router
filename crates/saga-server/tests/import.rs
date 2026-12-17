use std::path::PathBuf;

use rusqlite::Connection;
use saga_config::{Config, Model, ProviderKind};
use saga_store::Store;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("saga-import-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("data.sqlite")
}

/// A database shaped like a 9router `data.sqlite`.
fn legacy_db(path: &PathBuf) {
    let db = Connection::open(path).unwrap();
    db.execute_batch(
        r#"
        CREATE TABLE providerConnections (id TEXT PRIMARY KEY, provider TEXT NOT NULL, authType TEXT, name TEXT,
            email TEXT, priority INTEGER, isActive INTEGER, data TEXT, createdAt TEXT, updatedAt TEXT);
        CREATE TABLE providerNodes (id TEXT PRIMARY KEY, type TEXT, name TEXT, data TEXT, createdAt TEXT, updatedAt TEXT);
        CREATE TABLE combos (id TEXT PRIMARY KEY, name TEXT, kind TEXT, models TEXT, createdAt TEXT, updatedAt TEXT);
        CREATE TABLE kv (scope TEXT, key TEXT, value TEXT, PRIMARY KEY (scope, key));
        CREATE TABLE settings (id INTEGER PRIMARY KEY, data TEXT);
        INSERT INTO settings VALUES (1, '{"comboStrategy":"fallback","comboStickyRoundRobinLimit":3,"comboStrategies":{"smart":{"fallbackStrategy":"round-robin"}}}');
        CREATE TABLE apiKeys (id TEXT PRIMARY KEY, key TEXT NOT NULL, name TEXT, machineId TEXT, isActive INTEGER DEFAULT 1,
            createdAt TEXT NOT NULL, accessRestricted INTEGER DEFAULT 0, accessAllow TEXT);

        INSERT INTO providerNodes VALUES
          ('openai-compatible-chat-111', 'openai-compatible', 'Lyber AI', '{"prefix":"lyber","baseUrl":"https://lyber.example/v1","apiType":"chat"}', 't', 't'),
          ('openai-compatible-chat-222', 'openai-compatible', 'River', '{"prefix":"river","baseUrl":"https://river.example/v1","apiType":"responses"}', 't', 't'),
          ('anthropic-compatible-333', 'anthropic-compatible', 'Claude Proxy', '{"prefix":"cp","baseUrl":"https://cp.example"}', 't', 't');

        INSERT INTO providerConnections VALUES
          ('c1', 'codebuddy-cn', 'oauth', 'Account 1', 'me@example.com', 1, 1,
             '{"accessToken":"cb-token-1","refreshToken":"r","expiresAt":"2099-01-01T00:00:00Z","modelLock_glm-5.2":"2026-01-01T00:00:00Z"}', '1', '1'),
          ('c2', 'openai-compatible-chat-111', 'apikey', 'Key 1', NULL, 1, 1, '{"apiKey":"lyber-key-1"}', '2', '2'),
          ('c3', 'openai-compatible-chat-111', 'apikey', 'Key 1', NULL, 2, 0, '{"apiKey":"lyber-key-2"}', '3', '3'),
          ('c4', 'openai-compatible-chat-222', 'apikey', 'Main', NULL, 1, 1, '{"apiKey":"river-key"}', '4', '4'),
          ('c5', 'openai-compatible-chat-222', 'apikey', 'Empty', NULL, 2, 1, '{}', '5', '5'),
          ('c6', 'anthropic-compatible-333', 'apikey', 'X', NULL, 1, 1, '{"apiKey":"x"}', '6', '6'),
          ('c7', 'qoder', 'apikey', 'Q', NULL, 1, 1, '{"apiKey":"q"}', '7', '7');

        INSERT INTO kv VALUES
          ('customModels', 'lyber:gpt-x:llm', '{"providerAlias":"lyber","id":"gpt-x","type":"llm","name":"GPT X"}'),
          ('customModels', 'lyber:fast:llm', '{"providerAlias":"lyber","id":"fast","type":"llm","upstreamModelId":"gpt-x-turbo"}'),
          ('customModels', 'lyber:tts:tts', '{"providerAlias":"lyber","id":"voice","type":"tts"}'),
          ('customModels', 'river:r1:llm', '{"providerAlias":"openai-compatible-chat-222","id":"r1","type":"llm"}'),
          ('settings', 'x', '{}');

        INSERT INTO combos VALUES
          ('k1', 'smart', 'llm', '["cbcn/glm-5.2", "lyber/gpt-x", "cp/claude", {"model":"river/r1"}]', '1', '1'),
          ('k2', 'claude-only', 'llm', '["cp/claude"]', '2', '2');

        INSERT INTO apiKeys VALUES
          ('a1', 'sk-legacy-omp-key-000000000000', 'omp', 'm', 1, 't', 0, NULL),
          ('a2', 'sk-legacy-disabled-0000000000', 'old', 'm', 0, 't', 0, NULL),
          ('a3', 'sk-legacy-restricted-00000000', 'scoped', 'm', 1, 't', 1, '["lyber/gpt-x"]');
        "#,
    )
    .unwrap();
}

#[test]
fn imports_providers_accounts_models_combos_and_keys() {
    let path = scratch("full");
    legacy_db(&path);
    let before = std::fs::read(&path).unwrap();
    let store = Store::open_in_memory().unwrap();

    let (cfg, report) = saga_server::import::import(&path, &store, 1_800_000_000_000).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), before, "source database is untouched");

    let ids: Vec<&str> = cfg.providers.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(ids, vec!["cbcn", "lyber", "river"]);

    let cb = &cfg.providers[0];
    assert_eq!(cb.kind, ProviderKind::CodebuddyCn);
    assert_eq!(cb.aliases, vec!["codebuddy-cn"]);
    assert_eq!(cb.accounts[0].name, "Account 1");
    assert_eq!(cb.accounts[0].token().as_deref(), Some("cb-token-1"));
    assert_eq!(cb.accounts[0].refresh_token.as_deref(), Some("r"));
    assert_eq!(cb.accounts[0].expires_at.as_deref(), Some("2099-01-01T00:00:00Z"));
    assert!(cb.models.iter().any(|m| m.id() == "glm-5.2"));

    let lyber = &cfg.providers[1];
    assert_eq!(lyber.base_url.as_deref(), Some("https://lyber.example/v1"));
    let names: Vec<&str> = lyber.accounts.iter().map(|a| a.name.as_str()).collect();
    assert_eq!(names, vec!["Key 1", "Key 1-2"], "duplicate names are made unique");
    assert!(!lyber.accounts[1].enabled, "inactive accounts stay disabled");
    assert!(lyber.models.contains(&Model::Mapped { id: "fast".into(), upstream: "gpt-x-turbo".into() }));
    assert!(lyber.models.contains(&Model::Name("gpt-x".into())));
    assert!(!lyber.models.iter().any(|m| m.id() == "voice"), "non-chat models skipped");

    let river = &cfg.providers[2];
    assert_eq!(river.accounts.len(), 1, "account without a token skipped");
    assert!(river.models.iter().any(|m| m.id() == "r1"), "alias by node id resolves");

    assert_eq!(cfg.combos.len(), 1);
    assert_eq!(cfg.combos[0].models, vec!["cbcn/glm-5.2", "lyber/gpt-x", "river/r1"]);
    assert_eq!(cfg.combos[0].strategy, saga_config::ComboStrategy::RoundRobin, "per-combo strategy from settings");
    assert_eq!(cfg.combos[0].sticky_limit, Some(3));

    // Old clients keep working: same key, same model names.
    assert!(store.verify_key("sk-legacy-omp-key-000000000000", 1).unwrap().is_some());
    assert!(store.verify_key("sk-legacy-disabled-0000000000", 1).unwrap().is_none());
    assert_eq!((report.keys_imported, report.keys_already_present), (2, 0));
    assert_eq!(cfg.resolve("codebuddy-cn/glm-5.2")[0].display, "cbcn/glm-5.2");
    assert_eq!(cfg.resolve("smart").len(), 3);

    let notes = report.notes.join("\n");
    assert!(notes.contains("anthropic-compatible"), "{notes}");
    assert!(notes.contains("\"qoder\""), "{notes}");
    assert!(notes.contains("claude-only"), "{notes}");
    assert!(notes.contains("model restrictions"), "{notes}");
    assert!(notes.contains("\"river\" used the Responses API"), "{notes}");
    assert!(!notes.contains("\"lyber\" used the Responses API"), "{notes}");
    assert!(!notes.contains("cb-token-1") && !notes.contains("lyber-key"), "no secrets in the report");
    assert!(lyber.accounts.iter().all(|a| a.refresh_token.is_none()));
    assert!(!report.to_string().contains("sk-legacy"), "no keys in the report");

    // The written config parses back to the same thing.
    assert_eq!(Config::parse(&cfg.to_toml()).unwrap(), cfg);

    // Running the import again does not duplicate keys.
    let (_, again) = saga_server::import::import(&path, &store, 1).unwrap();
    assert_eq!((again.keys_imported, again.keys_already_present), (0, 2));
}

#[test]
fn expired_codebuddy_token_is_reported_only_without_refresh_token() {
    let path = scratch("expired");
    legacy_db(&path);
    let store = Store::open_in_memory().unwrap();
    let after_2099 = 4_200_000_000_000;
    let (_, report) = saga_server::import::import(&path, &store, after_2099).unwrap();
    assert!(!report.notes.iter().any(|n| n.contains("expired")), "refreshable, so no warning");

    Connection::open(&path)
        .unwrap()
        .execute("UPDATE providerConnections SET data = json_remove(data, '$.refreshToken') WHERE id = 'c1'", [])
        .unwrap();
    let (_, report) = saga_server::import::import(&path, &store, after_2099).unwrap();
    assert!(report.notes.iter().any(|n| n.contains("expired")));
}

#[test]
fn refuses_files_that_are_not_9router_databases() {
    let store = Store::open_in_memory().unwrap();
    let missing = saga_server::import::import(&PathBuf::from("/nonexistent/data.sqlite"), &store, 0);
    assert!(missing.unwrap_err().to_string().contains("not found"));

    let path = scratch("other");
    Connection::open(&path).unwrap().execute_batch("CREATE TABLE t (x);").unwrap();
    let err = saga_server::import::import(&path, &store, 0).unwrap_err();
    assert!(err.to_string().contains("does not look like a 9router database"));
}
