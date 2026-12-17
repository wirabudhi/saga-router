-- M0 golden fixture: a miniature but shape-faithful 9router data.sqlite.
--
-- Mirrors the upstream schema that `crates/nr-db/src/lib.rs::ensure_schema`
-- creates, plus rows that exercise every response-shaping rule the M0 port
-- implements:
--   * providerConnections: flat columns + JSON `data` blob spread,
--     INTEGER isActive -> JSON bool, apiKey stripped in the response
--   * apiKeys: accessRestricted/accessAllow fold into `access{}`
--   * combos: models JSON array
--   * kv: JSON-encoded values (upstream `stringifyJson`), scoped
--   * settings: single row id=1 holding a raw (unmerged) JSON blob, so the
--     defaults-merge path is exercised on read
--
-- Regenerate a real DB from this file with:
--   sqlite3 /tmp/nr-fixture/db/data.sqlite < fixtures/seed.sql
-- (the integration test does the same in-process, see tests/api_golden.rs)

CREATE TABLE IF NOT EXISTS _meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS settings(id INTEGER PRIMARY KEY CHECK (id = 1), data TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS providerConnections(
    id TEXT PRIMARY KEY,
    provider TEXT NOT NULL,
    authType TEXT NOT NULL,
    name TEXT,
    email TEXT,
    priority INTEGER,
    isActive INTEGER DEFAULT 1,
    data TEXT NOT NULL,
    createdAt TEXT NOT NULL,
    updatedAt TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS apiKeys(
    id TEXT PRIMARY KEY,
    key TEXT UNIQUE NOT NULL,
    name TEXT,
    machineId TEXT,
    isActive INTEGER DEFAULT 1,
    createdAt TEXT NOT NULL,
    accessRestricted INTEGER DEFAULT 0,
    accessAllow TEXT
);
CREATE TABLE IF NOT EXISTS combos(
    id TEXT PRIMARY KEY,
    name TEXT UNIQUE NOT NULL,
    kind TEXT,
    models TEXT NOT NULL,
    createdAt TEXT NOT NULL,
    updatedAt TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS kv(
    scope TEXT NOT NULL,
    key TEXT NOT NULL,
    value TEXT NOT NULL,
    PRIMARY KEY (scope, key)
);

-- ── settings: deliberately partial, so merge_with_defaults must fill the rest
INSERT INTO settings(id, data) VALUES (1, '{
  "requireLogin": false,
  "requireApiKey": true,
  "stickyRoundRobinLimit": 5,
  "password": "$2a$10$fixturehashfixturehashfixturehashfixturehashfixturehash",
  "oidcClientSecret": "super-secret",
  "oidcIssuerUrl": "https://idp.example.test",
  "oidcClientId": "nr-fixture",
  "outboundProxyUrl": "http://127.0.0.1:7890",
  "capacityAdapter": {
    "vision": { "enabled": true, "roundRobin": false, "models": ["oc/mimo-v2.5-free"] }
  }
}');

-- ── providerConnections
INSERT INTO providerConnections(id, provider, authType, name, email, priority, isActive, data, createdAt, updatedAt)
VALUES
  ('conn-openai', 'openai', 'apikey', 'Personal OpenAI', NULL, 1, 1,
   '{"apiKey":"sk-fixture-secret","testStatus":"active","defaultModel":"gpt-5"}',
   '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'),

  ('conn-bedrock', 'bedrock', 'apikey', 'AWS Bedrock', NULL, 2, 1,
   '{"accessKeyId":"AKIAFIXTURE","secretAccessKey":"shh","providerSpecificData":{"sessionToken":"session-secret","region":"us-east-1"}}',
   '2026-01-02T00:00:00.000Z', '2026-01-02T00:00:00.000Z'),

  ('conn-compat', 'openai-compatible-nodes', 'apikey', NULL, NULL, NULL, 0,
   '{"apiKey":"sk-compat","providerSpecificData":{"nodeName":"Local Llama"}}',
   '2026-01-03T00:00:00.000Z', '2026-01-03T00:00:00.000Z'),

  -- priority 0: upstream sorts with `(a.priority || 999)`, so 0 is falsy and
  -- sorts to the END, not the front. This row exists to keep that quirk honest.
  ('conn-zero', 'anthropic', 'apikey', 'Zero priority', 'zero@example.test', 0, 1,
   '{"apiKey":"sk-zero","modelLock_gpt-5":"2026-01-01T00:00:00.000Z"}',
   '2026-01-04T00:00:00.000Z', '2026-01-04T00:00:00.000Z'),

  -- non-compatible provider with a NULL name (upstream keeps name null)
  ('conn-noname', 'gemini', 'apikey', NULL, NULL, 3, 1,
   '{"accessToken":"ya29.secret","refreshToken":"1//secret","expiresAt":"2026-02-01T00:00:00.000Z"}',
   '2026-01-05T00:00:00.000Z', '2026-01-05T00:00:00.000Z');

-- ── apiKeys
INSERT INTO apiKeys(id, key, name, machineId, isActive, createdAt, accessRestricted, accessAllow)
VALUES
  ('key-1', 'sk-nr-fixture-key', 'CI key', 'machine-1', 1,
   '2026-01-01T00:00:00.000Z', 1, '["gpt-5","claude-4"]'),
  ('key-2', 'sk-nr-open-key', 'Open key', NULL, 1,
   '2026-01-02T00:00:00.000Z', 0, NULL);

-- ── combos
INSERT INTO combos(id, name, kind, models, createdAt, updatedAt)
VALUES
  ('combo-1', 'fast-fallback', 'fallback', '["openai/gpt-5","anthropic/claude-4"]',
   '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z');

-- ── kv (values are JSON text, like upstream stringifyJson)
INSERT INTO kv(scope, key, value) VALUES
  ('modelAliases', 'gpt', '"openai/gpt-5"'),
  ('modelAliases', 'claude', '"anthropic/claude-4"'),
  ('pricing', 'gpt', '{"input":1.25,"output":10}');
