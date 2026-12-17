//! SQLite access with upstream 9router parity.
//!
//! Upstream opens `DATA_DIR/db/data.sqlite` and applies
//! (`src/lib/db/schema.js:4-11`):
//!
//! ```sql
//! PRAGMA journal_mode = WAL;
//! PRAGMA synchronous = NORMAL;
//! PRAGMA temp_store = MEMORY;
//! PRAGMA mmap_size = 30000000;
//! PRAGMA cache_size = -64000;
//! PRAGMA foreign_keys = ON;
//! PRAGMA busy_timeout = 5000;
//! ```
//!
//! We deliberately set `cache_size = -8000` (8 MiB) instead of upstream's
//! `-64000` (64 MiB): M0 is read-only and our budget targets ≤60 MB idle RSS
//! total; the probe measured the floor without a large page cache. This is an
//! intentional divergence recorded in docs/09-M0-REPORT.md.
//!
//! Read paths mirror upstream repos exactly (`src/lib/db/repos/*.js`):
//! - booleans stored as INTEGER 0/1 normalize to JSON true/false
//! - `providerConnections.data` is a JSON blob spread over the row
//!   (`connectionsRepo.js:35-50`)
//! - timestamps are ISO-8601 strings, never epochs
//! - `toProviderConnectionResponse()` strips `apiKey`/`accessToken`/
//!   `refreshToken`/`idToken` (+ `providerSpecificData.sessionToken` for
//!   aws-credential-form providers) — `src/lib/providerConnectionResponse.js`

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

/// Format current UTC time as ISO-8601 (`YYYY-MM-DDTHH:MM:SS.mmmZ`).
fn now_iso8601() -> String {
    let now = SystemTime::now();
    let duration = now.duration_since(UNIX_EPOCH).unwrap_or_default();
    let total_secs = duration.as_secs();
    let ms = duration.subsec_millis();

    let days = (total_secs / 86400) as i64;
    let sec_of_day = (total_secs % 86400) as u32;
    let h = sec_of_day / 3600;
    let minute = (sec_of_day % 3600) / 60;
    let s = sec_of_day % 60;

    // Howard Hinnant's civil_from_days algorithm
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u32;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };

    format!("{year:04}-{m:02}-{d:02}T{h:02}:{minute:02}:{s:02}.{ms:03}Z")
}
use saga_config::DataDir;
use rusqlite::Connection;
use serde_json::{json, Map, Value};

/// Count of settings reads that actually touched SQLite. The hot path
/// (`SettingsCache::get`) must never increment this — exposed via
/// `/api/health` so the cache proof is observable and testable.
pub static SETTINGS_DB_READS: AtomicU64 = AtomicU64::new(0);

pub struct Db {
    conn: Arc<Mutex<Connection>>,
}

pub type DbHandle = Arc<Db>;

impl std::fmt::Debug for Db {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Db").finish_non_exhaustive()
    }
}


#[derive(Debug)]
pub enum DbError {
    Missing(String),
    Sqlite(rusqlite::Error),
    BadJson(String),
}

impl std::fmt::Display for DbError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DbError::Missing(p) => write!(f, "database file not found: {p}"),
            DbError::Sqlite(e) => write!(f, "sqlite error: {e}"),
            DbError::BadJson(m) => write!(f, "bad JSON column: {m}"),
        }
    }
}
impl std::error::Error for DbError {}
impl From<rusqlite::Error> for DbError {
    fn from(e: rusqlite::Error) -> Self {
        DbError::Sqlite(e)
    }
}

pub type DbResult<T> = Result<T, DbError>;

impl Db {
    /// Open an existing `data.sqlite`. M0 is read-only for parity verification:
    /// a missing file is an error, not a fresh-create. (The seed fixture and
    /// upstream installs provide the file.)
    pub fn open_existing(data_dir: &DataDir) -> DbResult<Self> {
        let path = &data_dir.data_file;
        if !Path::new(path).exists() {
            return Err(DbError::Missing(path.display().to_string()));
        }
        Self::open_at(path)
    }

    /// Open (or create) — used by tests and the PATCH settings path.
    pub fn open_or_create(data_dir: &DataDir) -> DbResult<Self> {
        std::fs::create_dir_all(&data_dir.db_dir)
            .map_err(|e| DbError::Missing(format!("{}: {e}", data_dir.db_dir.display())))?;
        Self::open_at(&data_dir.data_file)
    }

    fn open_at(path: &Path) -> DbResult<Self> {
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "temp_store", "MEMORY")?;
        conn.pragma_update(None, "mmap_size", 30_000_000)?;
        // Divergence: 8 MiB vs upstream 64 MiB (see module docs).
        conn.pragma_update(None, "cache_size", -8000)?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "busy_timeout", 5000)?;
        Ok(Db {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// Run a batch of SQL statements. Used by fixture seeding and the
    /// `tools/seed-fixture` path; the server itself only calls
    /// `ensure_schema`.
    pub fn execute_batch(&self, sql: &str) -> DbResult<()> {
        self.conn.lock().unwrap().execute_batch(sql)?;
        Ok(())
    }

    /// Ensure schema exists (idempotent, additive — mirrors upstream's
    /// `syncSchemaFromTables`/migrations for the tables M0 reads).
    pub fn ensure_schema(&self) -> DbResult<()> {
        self.conn.lock().unwrap().execute_batch(
            r#"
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
            CREATE TABLE IF NOT EXISTS usageHistory(
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                timestamp TEXT NOT NULL,
                provider TEXT NOT NULL,
                model TEXT NOT NULL,
                connectionId TEXT,
                apiKey TEXT,
                endpoint TEXT,
                promptTokens INTEGER DEFAULT 0,
                completionTokens INTEGER DEFAULT 0,
                cost REAL DEFAULT 0.0,
                status INTEGER DEFAULT 200,
                tokens TEXT,
                meta TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_usage_timestamp ON usageHistory(timestamp);
            CREATE INDEX IF NOT EXISTS idx_usage_provider ON usageHistory(provider);
            CREATE INDEX IF NOT EXISTS idx_usage_model ON usageHistory(model);
            CREATE TABLE IF NOT EXISTS usageDaily(
                dateKey TEXT PRIMARY KEY,
                data TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS proxyPools(
                id TEXT PRIMARY KEY,
                isActive INTEGER DEFAULT 1,
                testStatus TEXT,
                data TEXT NOT NULL,
                createdAt TEXT NOT NULL DEFAULT '',
                updatedAt TEXT NOT NULL DEFAULT ''
            );
            CREATE TABLE IF NOT EXISTS providerNodes(
                id TEXT PRIMARY KEY,
                type TEXT NOT NULL,
                name TEXT,
                data TEXT NOT NULL,
                createdAt TEXT NOT NULL DEFAULT '',
                updatedAt TEXT NOT NULL DEFAULT ''
            );
            "#,
        )?;

        let conn = self.conn.lock().unwrap();
        let has_column = |table: &str, col: &str| -> bool {
            let sql = format!("PRAGMA table_info({})", table);
            if let Ok(mut stmt) = conn.prepare(&sql) {
                if let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(1)) {
                    for r in rows.flatten() {
                        if r.eq_ignore_ascii_case(col) {
                            return true;
                        }
                    }
                }
            }
            false
        };

        if !has_column("providerNodes", "createdAt") {
            let _ = conn.execute("ALTER TABLE providerNodes ADD COLUMN createdAt TEXT NOT NULL DEFAULT ''", []);
        }
        if !has_column("providerNodes", "updatedAt") {
            let _ = conn.execute("ALTER TABLE providerNodes ADD COLUMN updatedAt TEXT NOT NULL DEFAULT ''", []);
        }
        if !has_column("proxyPools", "createdAt") {
            let _ = conn.execute("ALTER TABLE proxyPools ADD COLUMN createdAt TEXT NOT NULL DEFAULT ''", []);
        }
        if !has_column("proxyPools", "updatedAt") {
            let _ = conn.execute("ALTER TABLE proxyPools ADD COLUMN updatedAt TEXT NOT NULL DEFAULT ''", []);
        }

        Ok(())
    }

    // ── settings ────────────────────────────────────────────────────────────

    /// Raw settings blob from the `settings` row (id=1). Every call bumps
    /// `SETTINGS_DB_READS`.
    pub fn read_raw_settings(&self) -> DbResult<Map<String, Value>> {
        SETTINGS_DB_READS.fetch_add(1, Ordering::Relaxed);
        let conn = self.conn.lock().unwrap();
        let raw: Option<String> = conn
            .query_row("SELECT data FROM settings WHERE id = 1", [], |r| r.get(0))
            .map(Some)
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                other => Err(other),
            })?;
        drop(conn);
        match raw {
            None => Ok(Map::new()),
            Some(s) => serde_json::from_str::<Value>(&s)
                .map(|v| v.as_object().cloned().unwrap_or_default())
                .map_err(|e| DbError::BadJson(format!("settings: {e}"))),
        }
    }

    /// Merge-then-write settings (atomic read-modify-write in one transaction),
    /// mirroring upstream `updateSettings` (`settingsRepo.js:113-127`).
    pub fn update_settings<F>(&self, mutate: F) -> DbResult<Map<String, Value>>
    where
        F: FnOnce(&mut Map<String, Value>),
    {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let raw: Option<String> = tx
            .query_row("SELECT data FROM settings WHERE id = 1", [], |r| r.get(0))
            .map(Some)
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                other => Err(other),
            })?;
        let mut current: Map<String, Value> = raw
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        mutate(&mut current);
        let serialized = serde_json::to_string(&Value::Object(current.clone()))
            .map_err(|e| DbError::BadJson(e.to_string()))?;
        tx.execute(
            "INSERT INTO settings(id, data) VALUES(1, ?1)
             ON CONFLICT(id) DO UPDATE SET data = excluded.data",
            [&serialized],
        )?;
        tx.commit()?;
        Ok(current)
    }

    // ── providerConnections ─────────────────────────────────────────────────

    /// Row → connection object exactly like upstream `rowToConn`
    /// (`connectionsRepo.js:35-50`): spread `data` JSON, then override the
    /// flat columns; `isActive` INTEGER→bool.
    fn row_to_conn(row: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
        let id: String = row.get("id")?;
        let provider: String = row.get("provider")?;
        let auth_type: String = row.get("authType")?;
        let name: Option<String> = row.get("name")?;
        let email: Option<String> = row.get("email")?;
        let priority: Option<i64> = row.get("priority")?;
        let is_active: i64 = row.get("isActive")?;
        let data_json: String = row.get("data")?;
        let created_at: String = row.get("createdAt")?;
        let updated_at: String = row.get("updatedAt")?;

        let mut obj: Map<String, Value> = serde_json::from_str::<Value>(&data_json)
            .ok()
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        obj.insert("id".into(), json!(id));
        obj.insert("provider".into(), json!(provider));
        obj.insert("authType".into(), json!(auth_type));
        obj.insert("name".into(), name.map(Value::String).unwrap_or(Value::Null));
        obj.insert("email".into(), email.map(Value::String).unwrap_or(Value::Null));
        obj.insert(
            "priority".into(),
            priority.map(Value::from).unwrap_or(Value::Null),
        );
        // INTEGER 0/1 → JSON bool (upstream: isActive === 1 || isActive === true)
        obj.insert("isActive".into(), Value::Bool(is_active == 1));
        obj.insert("createdAt".into(), json!(created_at));
        obj.insert("updatedAt".into(), json!(updated_at));
        Ok(Value::Object(obj))
    }

    /// All connections in upstream order: `getProviderConnections`
    /// (`connectionsRepo.js:98-102`) reads rows in table order and then does a
    /// *stable* `sort((a,b) => (a.priority || 999) - (b.priority || 999))`.
    ///
    /// The `|| 999` matters: `priority = 0` is falsy in JS, so a 0 sorts to the
    /// END alongside NULL, not to the front. A plain `ORDER BY priority` gets
    /// this wrong, so the ordering is reproduced here rather than in SQL.
    pub fn provider_connections(&self) -> DbResult<Vec<Value>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT * FROM providerConnections")?;
        let mut rows = stmt
            .query_map([], Self::row_to_conn)?
            .collect::<Result<Vec<_>, _>>()?;
        // Stable sort — ties keep table order, like V8's Array#sort.
        rows.sort_by_key(|c| match c.get("priority").and_then(Value::as_i64) {
            Some(p) if p != 0 => p,
            _ => 999,
        });
        Ok(rows)
    }

    pub fn provider_connection_by_id(&self, id: &str) -> DbResult<Option<Value>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT * FROM providerConnections WHERE id = ?1")?;
        let mut rows = stmt.query_map([id], Self::row_to_conn)?;
        match rows.next() {
            Some(v) => Ok(Some(v?)),
            None => Ok(None),
        }
    }

    /// Update a provider connection by ID.
    /// Mirrors upstream `updateProviderConnection` (`connectionsRepo.js:262-277`)
    /// and `connToRow`/`upsert`:
    /// - Runs in an immediate transaction
    /// - Flat columns (`name`, `email`, `priority`, `isActive`) are updated if present
    /// - If `updatedAt` is not provided in `updates`, sets it to current ISO-8601 UTC
    /// - Other keys in `updates` merge into the `data` JSON blob:
    ///   null values delete the key; non-null values insert/replace
    pub fn update_provider_connection(
        &self,
        id: &str,
        updates: &Map<String, Value>,
    ) -> DbResult<Option<Value>> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

        let current = tx
            .prepare("SELECT * FROM providerConnections WHERE id = ?1")?
            .query_row([id], Self::row_to_conn);

        let mut current_obj = match current {
            Ok(v) => v.as_object().cloned().unwrap_or_default(),
            Err(rusqlite::Error::QueryReturnedNoRows) => return Ok(None),
            Err(e) => return Err(e.into()),
        };

        // Merge updates
        for (k, v) in updates {
            match k.as_str() {
                "name" | "email" | "priority" | "isActive" | "updatedAt" => {
                    current_obj.insert(k.clone(), v.clone());
                }
                "id" | "provider" | "authType" | "createdAt" => {
                    // Immutable identity columns
                }
                _ => {
                    if v.is_null() {
                        current_obj.remove(k);
                    } else {
                        current_obj.insert(k.clone(), v.clone());
                    }
                }
            }
        }

        if !updates.contains_key("updatedAt") {
            current_obj.insert("updatedAt".into(), Value::String(now_iso8601()));
        }

        // Extract flat columns for the SQL update
        let name = current_obj.get("name").and_then(|v| match v {
            Value::String(s) => Some(s.as_str()),
            _ => None,
        });
        let email = current_obj.get("email").and_then(|v| match v {
            Value::String(s) => Some(s.as_str()),
            _ => None,
        });
        let priority = current_obj.get("priority").and_then(Value::as_i64);
        let is_active = match current_obj.get("isActive") {
            Some(Value::Bool(b)) => {
                if *b {
                    1i64
                } else {
                    0i64
                }
            }
            Some(Value::Number(n)) => n.as_i64().unwrap_or(1),
            _ => 1i64,
        };
        let updated_at = current_obj
            .get("updatedAt")
            .and_then(Value::as_str)
            .unwrap_or("");

        // Re-construct `data` JSON blob: all keys except flat columns
        let mut data_obj = Map::new();
        for (k, v) in &current_obj {
            match k.as_str() {
                "id" | "provider" | "authType" | "name" | "email" | "priority" | "isActive"
                | "createdAt" | "updatedAt" => {}
                _ => {
                    data_obj.insert(k.clone(), v.clone());
                }
            }
        }
        let data_json = serde_json::to_string(&Value::Object(data_obj))
            .map_err(|e| DbError::BadJson(e.to_string()))?;

        tx.execute(
            "UPDATE providerConnections
             SET name = ?1, email = ?2, priority = ?3, isActive = ?4, data = ?5, updatedAt = ?6
             WHERE id = ?7",
            rusqlite::params![name, email, priority, is_active, data_json, updated_at, id],
        )?;

        tx.commit()?;
        Ok(Some(Value::Object(current_obj)))
    }

    pub fn create_provider_connection(&self, data: &Map<String, Value>) -> DbResult<Value> {
        let id = match data.get("id").and_then(Value::as_str) {
            Some(s) if !s.trim().is_empty() => s.to_string(),
            _ => uuid::Uuid::new_v4().to_string(),
        };
        let provider = data
            .get("provider")
            .and_then(Value::as_str)
            .unwrap_or("custom");
        let auth_type = data
            .get("authType")
            .and_then(Value::as_str)
            .unwrap_or("apikey");
        let name = data.get("name").and_then(|v| match v {
            Value::String(s) => Some(s.as_str()),
            _ => None,
        });
        let email = data.get("email").and_then(|v| match v {
            Value::String(s) => Some(s.as_str()),
            _ => None,
        });
        let priority = data.get("priority").and_then(Value::as_i64);
        let is_active = match data.get("isActive") {
            Some(Value::Bool(b)) => {
                if *b {
                    1i64
                } else {
                    0i64
                }
            }
            Some(Value::Number(n)) => n.as_i64().unwrap_or(1),
            _ => 1i64,
        };
        let created_at = data
            .get("createdAt")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(now_iso8601);
        let updated_at = data
            .get("updatedAt")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(now_iso8601);

        let mut data_obj = Map::new();
        for (k, v) in data {
            match k.as_str() {
                "id" | "provider" | "authType" | "name" | "email" | "priority" | "isActive"
                | "createdAt" | "updatedAt" => {}
                _ => {
                    data_obj.insert(k.clone(), v.clone());
                }
            }
        }
        let data_json = serde_json::to_string(&Value::Object(data_obj))
            .map_err(|e| DbError::BadJson(e.to_string()))?;

        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO providerConnections (id, provider, authType, name, email, priority, isActive, data, createdAt, updatedAt)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            rusqlite::params![id, provider, auth_type, name, email, priority, is_active, data_json, created_at, updated_at],
        )?;
        drop(conn);

        self.provider_connection_by_id(&id)?
            .ok_or_else(|| DbError::Missing(format!("provider connection {id} not found after insert")))
    }

    pub fn delete_provider_connection(&self, id: &str) -> DbResult<bool> {
        let conn = self.conn.lock().unwrap();
        let count = conn.execute("DELETE FROM providerConnections WHERE id = ?1", [id])?;
        Ok(count > 0)
    }

    // ── apiKeys ─────────────────────────────────────────────────────────────

    /// Mirrors `rowToKey` (`apiKeysRepo.js:6-19`): access columns fold into an
    /// `access{restricted, allow[]}` object; `isActive` → bool.
    fn row_to_key(row: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
        let id: String = row.get("id")?;
        let key: String = row.get("key")?;
        let name: Option<String> = row.get("name")?;
        let machine_id: Option<String> = row.get("machineId")?;
        let is_active: i64 = row.get("isActive")?;
        let created_at: String = row.get("createdAt")?;
        let access_restricted: i64 = row.get("accessRestricted")?;
        let access_allow: Option<String> = row.get("accessAllow")?;

        let allow: Vec<String> = access_allow
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| v.as_array().cloned())
            .map(|arr| {
                arr.into_iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();

        Ok(json!({
            "id": id,
            "key": key,
            "name": name,
            "machineId": machine_id,
            "isActive": is_active == 1,
            "createdAt": created_at,
            "access": {
                "restricted": access_restricted == 1,
                "allow": allow,
            },
        }))
    }

    pub fn api_keys(&self) -> DbResult<Vec<Value>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT * FROM apiKeys ORDER BY createdAt ASC")?;
        let rows = stmt
            .query_map([], Self::row_to_key)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// `validateApiKey` parity (`apiKeysRepo.js:84-88`): a single indexed
    /// lookup on the unique `key` column, returning whether it is active.
    ///
    /// Deliberately not `api_keys().iter().any(…)` — the proxy calls this on
    /// every `/v1/*` request, and loading every key row to check one is the
    /// kind of per-request SQL waste docs/07 §3 rule 4 exists to avoid.
    pub fn validate_api_key(&self, key: &str) -> DbResult<bool> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT isActive FROM apiKeys WHERE key = ?1")?;
        let mut rows = stmt.query_map([key], |r| r.get::<_, i64>(0))?;
        match rows.next() {
            Some(Ok(is_active)) => Ok(is_active == 1),
            Some(Err(e)) => Err(e.into()),
            None => Ok(false),
        }
    }

    pub fn api_key_by_id(&self, id: &str) -> DbResult<Option<Value>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT * FROM apiKeys WHERE id = ?1")?;
        let mut rows = stmt.query_map([id], Self::row_to_key)?;
        match rows.next() {
            Some(v) => Ok(Some(v?)),
            None => Ok(None),
        }
    }

    pub fn create_api_key(
        &self,
        name: Option<&str>,
        key_str: &str,
        machine_id: Option<&str>,
    ) -> DbResult<Value> {
        let id = uuid::Uuid::new_v4().to_string();
        let now = now_iso8601();
        let allow_json = json!([]).to_string();

        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO apiKeys (id, key, name, machineId, isActive, createdAt, accessRestricted, accessAllow)
             VALUES (?1, ?2, ?3, ?4, 1, ?5, 0, ?6)",
            rusqlite::params![id, key_str, name, machine_id, now, allow_json],
        )?;
        drop(conn);

        self.api_key_by_id(&id)?
            .ok_or_else(|| DbError::Missing(format!("api key {id} not found after insert")))
    }

    pub fn update_api_key(
        &self,
        id: &str,
        is_active: Option<bool>,
        name: Option<&str>,
    ) -> DbResult<Option<Value>> {
        let existing = self.api_key_by_id(id)?;
        let existing = match existing {
            Some(k) => k,
            None => return Ok(None),
        };

        let final_is_active = match is_active {
            Some(b) => {
                if b {
                    1i64
                } else {
                    0i64
                }
            }
            None => {
                if existing
                    .get("isActive")
                    .and_then(Value::as_bool)
                    .unwrap_or(true)
                {
                    1i64
                } else {
                    0i64
                }
            }
        };
        let final_name = match name {
            Some(n) => Some(n.to_string()),
            None => existing.get("name").and_then(Value::as_str).map(String::from),
        };

        let conn = self.conn.lock().unwrap();
        let count = conn.execute(
            "UPDATE apiKeys SET isActive = ?1, name = ?2 WHERE id = ?3",
            rusqlite::params![final_is_active, final_name, id],
        )?;
        drop(conn);

        if count == 0 {
            return Ok(None);
        }
        self.api_key_by_id(id)
    }

    pub fn delete_api_key(&self, id: &str) -> DbResult<bool> {
        let conn = self.conn.lock().unwrap();
        let count = conn.execute("DELETE FROM apiKeys WHERE id = ?1", [id])?;
        Ok(count > 0)
    }

    // ── combos ──────────────────────────────────────────────────────────────

    /// Mirrors `rowToCombo` (`combosRepo.js:6-13`).
    fn row_to_combo(row: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
        let id: String = row.get("id")?;
        let name: String = row.get("name")?;
        let kind: Option<String> = row.get("kind")?;
        let models_json: String = row.get("models")?;
        let created_at: String = row.get("createdAt")?;
        let updated_at: String = row.get("updatedAt")?;
        let models: Value = serde_json::from_str(&models_json)
            .unwrap_or_else(|_| Value::Array(vec![]));
        Ok(json!({
            "id": id,
            "name": name,
            "kind": kind,
            "models": models,
            "createdAt": created_at,
            "updatedAt": updated_at,
        }))
    }

    pub fn combos(&self) -> DbResult<Vec<Value>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT * FROM combos ORDER BY createdAt ASC")?;
        let rows = stmt
            .query_map([], Self::row_to_combo)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn combo_by_name(&self, name: &str) -> DbResult<Option<Value>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT * FROM combos WHERE name = ?1")?;
        let mut rows = stmt.query_map([name], Self::row_to_combo)?;
        match rows.next() {
            Some(v) => Ok(Some(v?)),
            None => Ok(None),
        }
    }

    pub fn combo_by_id(&self, id: &str) -> DbResult<Option<Value>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT * FROM combos WHERE id = ?1")?;
        let mut rows = stmt.query_map([id], Self::row_to_combo)?;
        match rows.next() {
            Some(v) => Ok(Some(v?)),
            None => Ok(None),
        }
    }

    pub fn create_combo(
        &self,
        name: &str,
        kind: Option<&str>,
        models: &[String],
    ) -> DbResult<Value> {
        let id = uuid::Uuid::new_v4().to_string();
        let now = now_iso8601();
        let models_json = serde_json::to_string(models)
            .map_err(|e| DbError::BadJson(e.to_string()))?;

        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO combos (id, name, kind, models, createdAt, updatedAt)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![id, name, kind, models_json, now, now],
        )?;
        drop(conn);

        self.combo_by_id(&id)?
            .ok_or_else(|| DbError::Missing(format!("combo {id} not found after insert")))
    }

    pub fn update_combo(
        &self,
        id: &str,
        name: &str,
        kind: Option<&str>,
        models: &[String],
    ) -> DbResult<Option<Value>> {
        let existing = self.combo_by_id(id)?;
        let existing = match existing {
            Some(c) => c,
            None => return Ok(None),
        };

        let final_name = if name.is_empty() {
            existing.get("name").and_then(Value::as_str).unwrap_or(name)
        } else {
            name
        };
        let final_kind = kind.or_else(|| existing.get("kind").and_then(Value::as_str));
        let final_models_json = if models.is_empty() {
            existing
                .get("models")
                .map(|m| serde_json::to_string(m).unwrap_or_else(|_| "[]".to_string()))
                .unwrap_or_else(|| "[]".to_string())
        } else {
            serde_json::to_string(models).map_err(|e| DbError::BadJson(e.to_string()))?
        };
        let now = now_iso8601();

        let conn = self.conn.lock().unwrap();
        let count = conn.execute(
            "UPDATE combos SET name = ?1, kind = ?2, models = ?3, updatedAt = ?4 WHERE id = ?5",
            rusqlite::params![final_name, final_kind, final_models_json, now, id],
        )?;
        drop(conn);

        if count == 0 {
            return Ok(None);
        }
        self.combo_by_id(id)
    }

    pub fn delete_combo(&self, id: &str) -> DbResult<bool> {
        let conn = self.conn.lock().unwrap();
        let count = conn.execute("DELETE FROM combos WHERE id = ?1", [id])?;
        Ok(count > 0)
    }

    // ── kv (scoped) ─────────────────────────────────────────────────────────

    /// `getKvAll`-equivalent: all key→value for a scope, JSON-decoded values
    /// (`src/lib/db/helpers/kvStore.js:11-17`).
    pub fn kv_all(&self, scope: &str) -> DbResult<Map<String, Value>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt =
            conn.prepare("SELECT key, value FROM kv WHERE scope = ?1")?;
        let rows = stmt.query_map([scope], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        let mut out = Map::new();
        for row in rows {
            let (k, v) = row?;
            let decoded: Value = serde_json::from_str(&v).unwrap_or(Value::Null);
            out.insert(k, decoded);
        }
        Ok(out)
    }
    pub fn set_model_alias(&self, alias: &str, target: &str) -> DbResult<()> {
        let json_val = serde_json::to_string(target)
            .map_err(|e| DbError::BadJson(e.to_string()))?;
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO kv (scope, key, value) VALUES ('modelAliases', ?1, ?2)
             ON CONFLICT(scope, key) DO UPDATE SET value = ?2",
            rusqlite::params![alias, json_val],
        )?;
        Ok(())
    }

    pub fn delete_model_alias(&self, alias: &str) -> DbResult<bool> {
        let conn = self.conn.lock().unwrap();
        let count = conn.execute(
            "DELETE FROM kv WHERE scope = 'modelAliases' AND key = ?1",
            [alias],
        )?;
        Ok(count > 0)
    }

    pub fn model_aliases(&self) -> DbResult<Map<String, Value>> {
        self.kv_all("modelAliases")
    }

    // ── usage tracking ───────────────────────────────────────────────────────

    pub fn record_usage(&self, entry: &Value) -> DbResult<()> {
        let timestamp = entry
            .get("timestamp")
            .and_then(Value::as_str)
            .map(String::from)
            .unwrap_or_else(now_iso8601);
        let provider = entry.get("provider").and_then(Value::as_str).unwrap_or("");
        let model = entry.get("model").and_then(Value::as_str).unwrap_or("");
        let connection_id = entry.get("connectionId").and_then(Value::as_str);
        let api_key = entry.get("apiKey").and_then(Value::as_str);
        let endpoint = entry.get("endpoint").and_then(Value::as_str);
        let prompt_tokens = entry.get("promptTokens").and_then(Value::as_i64).unwrap_or(0);
        let completion_tokens = entry.get("completionTokens").and_then(Value::as_i64).unwrap_or(0);
        let cost = entry.get("cost").and_then(Value::as_f64).unwrap_or(0.0);
        let status = entry.get("status").and_then(Value::as_i64).unwrap_or(200);
        let tokens = entry.get("tokens").map(|v| {
            if let Some(s) = v.as_str() {
                s.to_string()
            } else {
                v.to_string()
            }
        });
        let meta = entry.get("meta").map(|v| {
            if let Some(s) = v.as_str() {
                s.to_string()
            } else {
                v.to_string()
            }
        });

        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO usageHistory (
                timestamp, provider, model, connectionId, apiKey, endpoint,
                promptTokens, completionTokens, cost, status, tokens, meta
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            rusqlite::params![
                timestamp,
                provider,
                model,
                connection_id,
                api_key,
                endpoint,
                prompt_tokens,
                completion_tokens,
                cost,
                status,
                tokens,
                meta
            ],
        )?;
        Ok(())
    }

    pub fn get_usage_stats(&self) -> DbResult<Value> {
        let conn = self.conn.lock().unwrap();
        let (total_requests, total_prompt, total_completion, total_cost): (i64, i64, i64, f64) = conn
            .query_row(
                "SELECT COUNT(*), COALESCE(SUM(promptTokens), 0), COALESCE(SUM(completionTokens), 0), COALESCE(SUM(cost), 0.0) FROM usageHistory",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?;

        let mut stmt = conn.prepare(
            "SELECT provider, COUNT(*), COALESCE(SUM(promptTokens), 0), COALESCE(SUM(completionTokens), 0), COALESCE(SUM(cost), 0.0)
             FROM usageHistory
             GROUP BY provider",
        )?;
        let provider_rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, f64>(4)?,
            ))
        })?;

        let mut by_provider = Map::new();
        for row in provider_rows {
            let (provider, reqs, pt, ct, cost) = row?;
            by_provider.insert(
                provider,
                json!({
                    "requests": reqs,
                    "promptTokens": pt,
                    "completionTokens": ct,
                    "cost": cost,
                }),
            );
        }

        Ok(json!({
            "totalRequests": total_requests,
            "totalPromptTokens": total_prompt,
            "totalCompletionTokens": total_completion,
            "totalCost": total_cost,
            "byProvider": by_provider,
        }))
    }

    pub fn get_usage_history(&self, limit: usize, offset: usize) -> DbResult<Vec<Value>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, timestamp, provider, model, connectionId, apiKey, endpoint,
                    promptTokens, completionTokens, cost, status, tokens, meta
             FROM usageHistory
             ORDER BY id DESC
             LIMIT ?1 OFFSET ?2",
        )?;

        let rows = stmt.query_map(rusqlite::params![limit as i64, offset as i64], |r| {
            let id: i64 = r.get(0)?;
            let timestamp: String = r.get(1)?;
            let provider: String = r.get(2)?;
            let model: String = r.get(3)?;
            let connection_id: Option<String> = r.get(4)?;
            let api_key: Option<String> = r.get(5)?;
            let endpoint: Option<String> = r.get(6)?;
            let prompt_tokens: i64 = r.get(7)?;
            let completion_tokens: i64 = r.get(8)?;
            let cost: f64 = r.get(9)?;
            let status: i64 = r.get(10)?;
            let tokens_str: Option<String> = r.get(11)?;
            let meta_str: Option<String> = r.get(12)?;

            let tokens_val = tokens_str.map(|s| serde_json::from_str::<Value>(&s).unwrap_or_else(|_| Value::String(s)));
            let meta_val = meta_str.map(|s| serde_json::from_str::<Value>(&s).unwrap_or_else(|_| Value::String(s)));

            let mut obj = Map::new();
            obj.insert("id".into(), json!(id));
            obj.insert("timestamp".into(), json!(timestamp));
            obj.insert("provider".into(), json!(provider));
            obj.insert("model".into(), json!(model));
            obj.insert("connectionId".into(), connection_id.map(Value::from).unwrap_or(Value::Null));
            obj.insert("apiKey".into(), api_key.map(Value::from).unwrap_or(Value::Null));
            obj.insert("endpoint".into(), endpoint.map(Value::from).unwrap_or(Value::Null));
            obj.insert("promptTokens".into(), json!(prompt_tokens));
            obj.insert("completionTokens".into(), json!(completion_tokens));
            obj.insert("cost".into(), json!(cost));
            obj.insert("status".into(), json!(status));
            obj.insert("tokens".into(), tokens_val.unwrap_or(Value::Null));
            obj.insert("meta".into(), meta_val.unwrap_or(Value::Null));
            Ok(Value::Object(obj))
        })?;

        let mut list = Vec::new();
        for r in rows {
            list.push(r?);
        }
        Ok(list)
    }

    // ── proxy pools ──────────────────────────────────────────────────────────

    fn row_to_proxy_pool(row: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
        let id: String = row.get(0)?;
        let is_active: i64 = row.get(1)?;
        let test_status: Option<String> = row.get(2)?;
        let data_str: String = row.get(3)?;

        let mut obj: Map<String, Value> = serde_json::from_str(&data_str)
            .map(|v: Value| v.as_object().cloned().unwrap_or_default())
            .unwrap_or_default();
        obj.insert("id".into(), json!(id));
        obj.insert("isActive".into(), json!(is_active == 1));
        obj.insert(
            "testStatus".into(),
            test_status.map(Value::from).unwrap_or(Value::Null),
        );
        Ok(Value::Object(obj))
    }

    pub fn proxy_pools(&self) -> DbResult<Vec<Value>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT id, isActive, testStatus, data FROM proxyPools")?;
        let rows = stmt.query_map([], Self::row_to_proxy_pool)?;
        let mut list = Vec::new();
        for r in rows {
            list.push(r?);
        }
        Ok(list)
    }

    pub fn proxy_pool_by_id(&self, id: &str) -> DbResult<Option<Value>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT id, isActive, testStatus, data FROM proxyPools WHERE id = ?1")?;
        let mut rows = stmt.query_map([id], Self::row_to_proxy_pool)?;
        match rows.next() {
            Some(v) => Ok(Some(v?)),
            None => Ok(None),
        }
    }

    pub fn create_proxy_pool(&self, data: &Value) -> DbResult<Value> {
        let id = data
            .get("id")
            .and_then(Value::as_str)
            .map(String::from)
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let is_active = if data.get("isActive").and_then(Value::as_bool) == Some(false) {
            0i64
        } else {
            1i64
        };
        let test_status = data.get("testStatus").and_then(Value::as_str);

        let now = now_iso8601();
        let created_at = data
            .get("createdAt")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| now.clone());
        let updated_at = data
            .get("updatedAt")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| now.clone());

        let mut data_obj = data.as_object().cloned().unwrap_or_default();
        data_obj.insert("id".into(), json!(id));
        data_obj.insert("isActive".into(), json!(is_active == 1));
        if let Some(ts) = test_status {
            data_obj.insert("testStatus".into(), json!(ts));
        }
        data_obj.insert("createdAt".into(), json!(created_at));
        data_obj.insert("updatedAt".into(), json!(updated_at));

        let data_str = serde_json::to_string(&data_obj)
            .map_err(|e| DbError::BadJson(e.to_string()))?;

        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO proxyPools (id, isActive, testStatus, data, createdAt, updatedAt) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![id, is_active, test_status, data_str, created_at, updated_at],
        )?;
        drop(conn);

        self.proxy_pool_by_id(&id)?
            .ok_or_else(|| DbError::Missing(format!("proxy pool {id} not found after insert")))
    }

    pub fn update_proxy_pool(&self, id: &str, updates: &Value) -> DbResult<Option<Value>> {
        let existing = match self.proxy_pool_by_id(id)? {
            Some(e) => e,
            None => return Ok(None),
        };

        let mut merged = existing.as_object().cloned().unwrap_or_default();
        if let Some(u) = updates.as_object() {
            for (k, v) in u {
                if v.is_null() {
                    merged.remove(k);
                } else {
                    merged.insert(k.clone(), v.clone());
                }
            }
        }

        merged.insert("id".into(), json!(id));
        let is_active = if merged.get("isActive").and_then(Value::as_bool) == Some(false) {
            0i64
        } else {
            1i64
        };
        let test_status = merged.get("testStatus").and_then(Value::as_str).map(str::to_string);
        let updated_at = now_iso8601();
        merged.insert("updatedAt".into(), json!(updated_at));
        let data_str = serde_json::to_string(&merged)
            .map_err(|e| DbError::BadJson(e.to_string()))?;
        let conn = self.conn.lock().unwrap();
        let count = conn.execute(
            "UPDATE proxyPools SET isActive = ?1, testStatus = ?2, data = ?3, updatedAt = ?4 WHERE id = ?5",
            rusqlite::params![is_active, test_status, data_str, updated_at, id],
        )?;
        drop(conn);

        if count == 0 {
            return Ok(None);
        }
        self.proxy_pool_by_id(id)
    }

    pub fn delete_proxy_pool(&self, id: &str) -> DbResult<bool> {
        let conn = self.conn.lock().unwrap();
        let count = conn.execute("DELETE FROM proxyPools WHERE id = ?1", [id])?;
        Ok(count > 0)
    }

    // ── provider nodes ────────────────────────────────────────────────────────

    fn row_to_provider_node(row: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
        let id: String = row.get(0)?;
        let node_type: String = row.get(1)?;
        let name: Option<String> = row.get(2)?;
        let data_str: String = row.get(3)?;

        let mut obj: Map<String, Value> = serde_json::from_str(&data_str)
            .map(|v: Value| v.as_object().cloned().unwrap_or_default())
            .unwrap_or_default();
        obj.insert("id".into(), json!(id));
        obj.insert("type".into(), json!(node_type));
        obj.insert("name".into(), name.map(Value::from).unwrap_or(Value::Null));
        Ok(Value::Object(obj))
    }

    pub fn provider_nodes(&self) -> DbResult<Vec<Value>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT id, type, name, data FROM providerNodes")?;
        let rows = stmt.query_map([], Self::row_to_provider_node)?;
        let mut list = Vec::new();
        for r in rows {
            list.push(r?);
        }
        Ok(list)
    }

    pub fn provider_node_by_id(&self, id: &str) -> DbResult<Option<Value>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT id, type, name, data FROM providerNodes WHERE id = ?1")?;
        let mut rows = stmt.query_map([id], Self::row_to_provider_node)?;
        match rows.next() {
            Some(v) => Ok(Some(v?)),
            None => Ok(None),
        }
    }

    pub fn create_provider_node(&self, node: &Value) -> DbResult<Value> {
        let id = node
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let node_type = node
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("custom");
        let name = node.get("name").and_then(Value::as_str);

        let now = now_iso8601();
        let created_at = node
            .get("createdAt")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| now.clone());
        let updated_at = node
            .get("updatedAt")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| now.clone());

        let mut data_obj = node.as_object().cloned().unwrap_or_default();
        data_obj.insert("id".into(), json!(id));
        data_obj.insert("type".into(), json!(node_type));
        if let Some(n) = name {
            data_obj.insert("name".into(), json!(n));
        }
        data_obj.insert("createdAt".into(), json!(created_at));
        data_obj.insert("updatedAt".into(), json!(updated_at));

        let data_str = serde_json::to_string(&data_obj)
            .map_err(|e| DbError::BadJson(e.to_string()))?;

        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO providerNodes (id, type, name, data, createdAt, updatedAt) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![id, node_type, name, data_str, created_at, updated_at],
        )?;
        drop(conn);

        self.provider_node_by_id(&id)?
            .ok_or_else(|| DbError::Missing(format!("provider node {id} not found after insert")))
    }

    pub fn delete_provider_node(&self, id: &str) -> DbResult<bool> {
        let conn = self.conn.lock().unwrap();
        let count = conn.execute("DELETE FROM providerNodes WHERE id = ?1", [id])?;
        Ok(count > 0)
    }

    // ── database export / import ─────────────────────────────────────────────

    pub fn export_database(&self) -> DbResult<Value> {
        let conn = self.conn.lock().unwrap();

        // 1. settings
        let mut settings_rows = Vec::new();
        let mut stmt = conn.prepare("SELECT id, data FROM settings")?;
        let rows = stmt.query_map([], |r| {
            Ok(json!({
                "id": r.get::<_, i64>(0)?,
                "data": r.get::<_, String>(1)?,
            }))
        })?;
        for r in rows {
            settings_rows.push(r?);
        }

        // 2. providerConnections
        let mut pc_rows = Vec::new();
        let mut stmt = conn.prepare(
            "SELECT id, provider, authType, name, email, priority, isActive, data, createdAt, updatedAt
             FROM providerConnections",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "provider": r.get::<_, String>(1)?,
                "authType": r.get::<_, String>(2)?,
                "name": r.get::<_, Option<String>>(3)?,
                "email": r.get::<_, Option<String>>(4)?,
                "priority": r.get::<_, Option<i64>>(5)?,
                "isActive": r.get::<_, i64>(6)?,
                "data": r.get::<_, String>(7)?,
                "createdAt": r.get::<_, String>(8)?,
                "updatedAt": r.get::<_, String>(9)?,
            }))
        })?;
        for r in rows {
            pc_rows.push(r?);
        }

        // 3. apiKeys
        let mut keys_rows = Vec::new();
        let mut stmt = conn.prepare(
            "SELECT id, key, name, machineId, isActive, createdAt, accessRestricted, accessAllow
             FROM apiKeys",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "key": r.get::<_, String>(1)?,
                "name": r.get::<_, Option<String>>(2)?,
                "machineId": r.get::<_, Option<String>>(3)?,
                "isActive": r.get::<_, i64>(4)?,
                "createdAt": r.get::<_, String>(5)?,
                "accessRestricted": r.get::<_, i64>(6)?,
                "accessAllow": r.get::<_, Option<String>>(7)?,
            }))
        })?;
        for r in rows {
            keys_rows.push(r?);
        }

        // 4. combos
        let mut combos_rows = Vec::new();
        let mut stmt = conn.prepare(
            "SELECT id, name, kind, models, createdAt, updatedAt FROM combos",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "name": r.get::<_, String>(1)?,
                "kind": r.get::<_, Option<String>>(2)?,
                "models": r.get::<_, String>(3)?,
                "createdAt": r.get::<_, String>(4)?,
                "updatedAt": r.get::<_, String>(5)?,
            }))
        })?;
        for r in rows {
            combos_rows.push(r?);
        }

        // 5. proxyPools
        let mut pools_rows = Vec::new();
        let mut stmt = conn.prepare("SELECT id, isActive, testStatus, data FROM proxyPools")?;
        let rows = stmt.query_map([], |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "isActive": r.get::<_, i64>(1)?,
                "testStatus": r.get::<_, Option<String>>(2)?,
                "data": r.get::<_, String>(3)?,
            }))
        })?;
        for r in rows {
            pools_rows.push(r?);
        }

        // 6. kv
        let mut kv_rows = Vec::new();
        let mut stmt = conn.prepare("SELECT scope, key, value FROM kv")?;
        let rows = stmt.query_map([], |r| {
            Ok(json!({
                "scope": r.get::<_, String>(0)?,
                "key": r.get::<_, String>(1)?,
                "value": r.get::<_, String>(2)?,
            }))
        })?;
        for r in rows {
            kv_rows.push(r?);
        }

        Ok(json!({
            "version": 1,
            "exportedAt": now_iso8601(),
            "settings": settings_rows,
            "providerConnections": pc_rows,
            "apiKeys": keys_rows,
            "combos": combos_rows,
            "proxyPools": pools_rows,
            "kv": kv_rows,
        }))
    }

    pub fn import_database(&self, dump: &Value) -> DbResult<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

        // 1. settings
        if let Some(settings_val) = dump.get("settings") {
            tx.execute("DELETE FROM settings", [])?;
            if let Some(arr) = settings_val.as_array() {
                for item in arr {
                    let id = item.get("id").and_then(Value::as_i64).unwrap_or(1);
                    let data = item.get("data").and_then(Value::as_str).unwrap_or("{}");
                    tx.execute(
                        "INSERT INTO settings (id, data) VALUES (?1, ?2)",
                        rusqlite::params![id, data],
                    )?;
                }
            } else if let Some(obj) = settings_val.as_object() {
                let id = obj.get("id").and_then(Value::as_i64).unwrap_or(1);
                let data = obj.get("data").and_then(Value::as_str).unwrap_or("{}");
                tx.execute(
                    "INSERT INTO settings (id, data) VALUES (?1, ?2)",
                    rusqlite::params![id, data],
                )?;
            }
        }

        // 2. providerConnections
        if let Some(arr) = dump.get("providerConnections").and_then(Value::as_array) {
            tx.execute("DELETE FROM providerConnections", [])?;
            for item in arr {
                let id = item.get("id").and_then(Value::as_str).unwrap_or_default();
                let provider = item.get("provider").and_then(Value::as_str).unwrap_or_default();
                let auth_type = item.get("authType").and_then(Value::as_str).unwrap_or_default();
                let name = item.get("name").and_then(Value::as_str);
                let email = item.get("email").and_then(Value::as_str);
                let priority = item.get("priority").and_then(Value::as_i64);
                let is_active = item.get("isActive").and_then(Value::as_i64).unwrap_or(1);
                let data = item.get("data").and_then(Value::as_str).unwrap_or("{}");
                let created_at = item.get("createdAt").and_then(Value::as_str).unwrap_or_default();
                let updated_at = item.get("updatedAt").and_then(Value::as_str).unwrap_or_default();

                tx.execute(
                    "INSERT INTO providerConnections (
                        id, provider, authType, name, email, priority, isActive, data, createdAt, updatedAt
                    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                    rusqlite::params![
                        id, provider, auth_type, name, email, priority, is_active, data, created_at, updated_at
                    ],
                )?;
            }
        }

        // 3. apiKeys
        if let Some(arr) = dump.get("apiKeys").and_then(Value::as_array) {
            tx.execute("DELETE FROM apiKeys", [])?;
            for item in arr {
                let id = item.get("id").and_then(Value::as_str).unwrap_or_default();
                let key = item.get("key").and_then(Value::as_str).unwrap_or_default();
                let name = item.get("name").and_then(Value::as_str);
                let machine_id = item.get("machineId").and_then(Value::as_str);
                let is_active = item.get("isActive").and_then(Value::as_i64).unwrap_or(1);
                let created_at = item.get("createdAt").and_then(Value::as_str).unwrap_or_default();
                let access_restricted = item.get("accessRestricted").and_then(Value::as_i64).unwrap_or(0);
                let access_allow = item.get("accessAllow").and_then(Value::as_str);

                tx.execute(
                    "INSERT INTO apiKeys (
                        id, key, name, machineId, isActive, createdAt, accessRestricted, accessAllow
                    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    rusqlite::params![
                        id, key, name, machine_id, is_active, created_at, access_restricted, access_allow
                    ],
                )?;
            }
        }

        // 4. combos
        if let Some(arr) = dump.get("combos").and_then(Value::as_array) {
            tx.execute("DELETE FROM combos", [])?;
            for item in arr {
                let id = item.get("id").and_then(Value::as_str).unwrap_or_default();
                let name = item.get("name").and_then(Value::as_str).unwrap_or_default();
                let kind = item.get("kind").and_then(Value::as_str);
                let models = item.get("models").and_then(Value::as_str).unwrap_or("[]");
                let created_at = item.get("createdAt").and_then(Value::as_str).unwrap_or_default();
                let updated_at = item.get("updatedAt").and_then(Value::as_str).unwrap_or_default();

                tx.execute(
                    "INSERT INTO combos (id, name, kind, models, createdAt, updatedAt)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    rusqlite::params![id, name, kind, models, created_at, updated_at],
                )?;
            }
        }

        // 5. proxyPools
        if let Some(arr) = dump.get("proxyPools").and_then(Value::as_array) {
            tx.execute("DELETE FROM proxyPools", [])?;
            for item in arr {
                let id = item.get("id").and_then(Value::as_str).unwrap_or_default();
                let is_active = item.get("isActive").and_then(Value::as_i64).unwrap_or(1);
                let test_status = item.get("testStatus").and_then(Value::as_str);
                let data = item.get("data").and_then(Value::as_str).unwrap_or("{}");

                tx.execute(
                    "INSERT INTO proxyPools (id, isActive, testStatus, data) VALUES (?1, ?2, ?3, ?4)",
                    rusqlite::params![id, is_active, test_status, data],
                )?;
            }
        }

        // 6. kv
        if let Some(arr) = dump.get("kv").and_then(Value::as_array) {
            tx.execute("DELETE FROM kv", [])?;
            for item in arr {
                let scope = item.get("scope").and_then(Value::as_str).unwrap_or_default();
                let key = item.get("key").and_then(Value::as_str).unwrap_or_default();
                let value = item.get("value").and_then(Value::as_str).unwrap_or_default();

                tx.execute(
                    "INSERT INTO kv (scope, key, value) VALUES (?1, ?2, ?3)",
                    rusqlite::params![scope, key, value],
                )?;
            }
        }

        tx.commit()?;
        Ok(())
    }
}

/// Wrap a `Db` in an `Arc` — the shared-handle form used by the server.
pub fn shared(db: Db) -> DbHandle {
    Arc::new(db)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Per-test scratch dir. Tests run in parallel threads inside one process,
    /// so the path must be unique per test (not just per pid) — sharing one
    /// file makes concurrent writers trip `SQLITE_BUSY`.
    struct Scratch {
        dir: std::path::PathBuf,
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn tmp_db(tag: &str) -> (Scratch, Db) {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "saga-db-test-{}-{}-{}",
            std::process::id(),
            tag,
            n
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let scratch = Scratch { dir: dir.clone() };
        let data_dir = DataDir {
            path: dir.clone(),
            db_dir: dir.join("db"),
            data_file: dir.join("db").join("data.sqlite"),
            from_env: true,
        };
        let db = Db::open_or_create(&data_dir).expect("open");
        db.ensure_schema().expect("schema");
        (scratch, db)
    }

    #[test]
    fn bool_normalization_and_spread() {
        let (_scratch, db) = tmp_db("bool");
        db.conn.lock().unwrap()
            .execute(
                "INSERT INTO providerConnections(id, provider, authType, name, email, priority, isActive, data, createdAt, updatedAt)
                 VALUES('c1','openai','apikey','Test',NULL,2,1,'{\"apiKey\":\"sk-secret\",\"testStatus\":\"active\"}','2026-01-01T00:00:00.000Z','2026-01-01T00:00:00.000Z')",
                [],
            )
            .unwrap();
        let conns = db.provider_connections().unwrap();
        assert_eq!(conns.len(), 1);
        let c = &conns[0];
        assert_eq!(c["isActive"], Value::Bool(true));
        assert_eq!(c["apiKey"], json!("sk-secret")); // spread from data
        assert_eq!(c["testStatus"], json!("active"));
        assert_eq!(c["priority"], json!(2));
        assert_eq!(c["email"], Value::Null);
    }

    #[test]
    fn settings_read_bumps_counter() {
        let (_scratch, db) = tmp_db("settings");
        let before = SETTINGS_DB_READS.load(Ordering::Relaxed);
        let _ = db.read_raw_settings().unwrap();
        let after = SETTINGS_DB_READS.load(Ordering::Relaxed);
        assert_eq!(after, before + 1, "every raw settings read must be counted");
    }

    #[test]
    fn kv_scope_isolation() {
        let (_scratch, db) = tmp_db("kv");
        // Upstream `stringifyJson` stores JSON text, so a bare string is
        // persisted quoted (`"openai/gpt-5"`), never raw.
        db.conn.lock().unwrap().execute(
            "INSERT INTO kv(scope, key, value) VALUES('modelAliases','gpt','\"openai/gpt-5\"'),('pricing','gpt','{}')",
            [],
        ).unwrap();
        let aliases = db.kv_all("modelAliases").unwrap();
        assert_eq!(aliases.get("gpt"), Some(&json!("openai/gpt-5")));
        assert_eq!(aliases.len(), 1);
    }

    #[test]
    fn update_provider_connection_and_locks() {
        let (_scratch, db) = tmp_db("conn_update");
        db.conn
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO providerConnections(id, provider, authType, name, email, priority, isActive, data, createdAt, updatedAt)
                 VALUES('c1','openai','apikey','Test',NULL,2,1,'{\"apiKey\":\"sk-secret\",\"testStatus\":\"active\"}','2026-01-01T00:00:00.000Z','2026-01-01T00:00:00.000Z')",
                [],
            )
            .unwrap();

        // Add modelLock_test-model and change backoffLevel to 2
        let mut updates = Map::new();
        updates.insert("modelLock_test-model".into(), json!(1700000000));
        updates.insert("backoffLevel".into(), json!(2));

        let updated = db.update_provider_connection("c1", &updates).unwrap().expect("connection exists");
        assert_eq!(updated["modelLock_test-model"], json!(1700000000));
        assert_eq!(updated["backoffLevel"], json!(2));
        assert_eq!(updated["apiKey"], json!("sk-secret"));
        assert_eq!(updated["testStatus"], json!("active"));

        // Fetch again via provider_connection_by_id and assert persistence
        let fetched = db.provider_connection_by_id("c1").unwrap().expect("connection exists");
        assert_eq!(fetched["modelLock_test-model"], json!(1700000000));
        assert_eq!(fetched["backoffLevel"], json!(2));
        assert_eq!(fetched["apiKey"], json!("sk-secret"));

        // Clear lock with null
        let mut clear = Map::new();
        clear.insert("modelLock_test-model".into(), Value::Null);
        let cleared = db.update_provider_connection("c1", &clear).unwrap().expect("connection exists");
        assert!(cleared.get("modelLock_test-model").is_none());
        assert_eq!(cleared["backoffLevel"], json!(2));

        let fetched2 = db.provider_connection_by_id("c1").unwrap().expect("connection exists");
        assert!(fetched2.get("modelLock_test-model").is_none());

        // Non-existent id returns None
        let missing = db.update_provider_connection("non-existent", &updates).unwrap();
        assert!(missing.is_none());
    }

    #[test]
    fn combo_by_name_test() {
        let (_scratch, db) = tmp_db("combo");
        db.conn
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO combos(id, name, kind, models, createdAt, updatedAt)
                 VALUES('cb1','smart-router','fallback','[\"openai/gpt-5\",\"anthropic/claude-3-opus\"]','2026-01-01T00:00:00.000Z','2026-01-01T00:00:00.000Z')",
                [],
            )
            .unwrap();

        let combo = db.combo_by_name("smart-router").unwrap().expect("combo exists");
        assert_eq!(combo["id"], json!("cb1"));
        assert_eq!(combo["name"], json!("smart-router"));
        assert_eq!(combo["kind"], json!("fallback"));
        assert_eq!(combo["models"], json!(["openai/gpt-5", "anthropic/claude-3-opus"]));

        let missing = db.combo_by_name("missing-combo").unwrap();
        assert!(missing.is_none());
    }

    #[test]
    fn provider_connection_crud() {
        let (_scratch, db) = tmp_db("provider-crud");
        let mut data = Map::new();
        data.insert("provider".into(), json!("openai"));
        data.insert("name".into(), json!("My OpenAI"));
        data.insert("apiKey".into(), json!("sk-test-secret"));

        let created = db.create_provider_connection(&data).unwrap();
        let id = created["id"].as_str().unwrap().to_string();
        assert_eq!(created["provider"], json!("openai"));
        assert_eq!(created["name"], json!("My OpenAI"));
        assert_eq!(created["apiKey"], json!("sk-test-secret"));
        assert_eq!(created["isActive"], json!(true));

        // Fetch by id
        let fetched = db.provider_connection_by_id(&id).unwrap().unwrap();
        assert_eq!(fetched["id"], json!(id));

        // Delete
        let deleted = db.delete_provider_connection(&id).unwrap();
        assert!(deleted);
        assert!(db.provider_connection_by_id(&id).unwrap().is_none());
        assert!(!db.delete_provider_connection(&id).unwrap());
    }

    #[test]
    fn combo_crud() {
        let (_scratch, db) = tmp_db("combo-crud");
        let models = vec!["openai/gpt-4o".to_string(), "anthropic/claude-3-5-sonnet".to_string()];
        let created = db.create_combo("my-combo", Some("fallback"), &models).unwrap();
        let id = created["id"].as_str().unwrap().to_string();
        assert_eq!(created["name"], json!("my-combo"));
        assert_eq!(created["kind"], json!("fallback"));
        assert_eq!(created["models"], json!(models));

        // Update
        let updated_models = vec!["google/gemini-pro".to_string()];
        let updated = db.update_combo(&id, "updated-combo", Some("round-robin"), &updated_models).unwrap().unwrap();
        assert_eq!(updated["name"], json!("updated-combo"));
        assert_eq!(updated["kind"], json!("round-robin"));
        assert_eq!(updated["models"], json!(updated_models));

        // Delete
        let deleted = db.delete_combo(&id).unwrap();
        assert!(deleted);
        assert!(db.combo_by_id(&id).unwrap().is_none());
    }

    #[test]
    fn api_key_crud() {
        let (_scratch, db) = tmp_db("key-crud");
        let created = db.create_api_key(Some("Test Key"), "sk-test-123456", Some("mach-1")).unwrap();
        let id = created["id"].as_str().unwrap().to_string();
        assert_eq!(created["name"], json!("Test Key"));
        assert_eq!(created["key"], json!("sk-test-123456"));
        assert_eq!(created["machineId"], json!("mach-1"));
        assert_eq!(created["isActive"], json!(true));

        // Validate
        assert!(db.validate_api_key("sk-test-123456").unwrap());

        // Update (deactivate)
        let updated = db.update_api_key(&id, Some(false), Some("Renamed Key")).unwrap().unwrap();
        assert_eq!(updated["name"], json!("Renamed Key"));
        assert_eq!(updated["isActive"], json!(false));
        assert!(!db.validate_api_key("sk-test-123456").unwrap());

        // Delete
        let deleted = db.delete_api_key(&id).unwrap();
        assert!(deleted);
        assert!(db.api_key_by_id(&id).unwrap().is_none());
    }
    #[test]
    fn usage_tracking_test() {
        let (_scratch, db) = tmp_db("usage");
        let entry1 = json!({
            "provider": "openai",
            "model": "gpt-4o",
            "connectionId": "conn-1",
            "promptTokens": 100,
            "completionTokens": 50,
            "cost": 0.005,
            "status": 200,
        });
        db.record_usage(&entry1).unwrap();

        let entry2 = json!({
            "provider": "anthropic",
            "model": "claude-3-5-sonnet",
            "connectionId": "conn-2",
            "promptTokens": 200,
            "completionTokens": 100,
            "cost": 0.015,
            "status": 200,
        });
        db.record_usage(&entry2).unwrap();

        let stats = db.get_usage_stats().unwrap();
        assert_eq!(stats["totalRequests"], json!(2));
        assert_eq!(stats["totalPromptTokens"], json!(300));
        assert_eq!(stats["totalCompletionTokens"], json!(150));
        assert_eq!(stats["byProvider"]["openai"]["requests"], json!(1));
        assert_eq!(stats["byProvider"]["openai"]["promptTokens"], json!(100));
        assert_eq!(stats["byProvider"]["anthropic"]["requests"], json!(1));
        assert_eq!(stats["byProvider"]["anthropic"]["promptTokens"], json!(200));

        let history = db.get_usage_history(10, 0).unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history[0]["provider"], json!("anthropic"));
        assert_eq!(history[1]["provider"], json!("openai"));
    }

    #[test]
    fn model_alias_crud() {
        let (_scratch, db) = tmp_db("alias");
        db.set_model_alias("my-gpt", "openai/gpt-4o").unwrap();
        let aliases = db.model_aliases().unwrap();
        assert_eq!(aliases.get("my-gpt"), Some(&json!("openai/gpt-4o")));

        let deleted = db.delete_model_alias("my-gpt").unwrap();
        assert!(deleted);
        let aliases2 = db.model_aliases().unwrap();
        assert!(aliases2.get("my-gpt").is_none());
    }

    #[test]
    fn proxy_pool_crud() {
        let (_scratch, db) = tmp_db("proxy-pool");
        let pool_data = json!({
            "name": "Datacenter Pool",
            "proxyUrl": "http://proxy.example.com:8080",
            "isActive": true,
        });
        let created = db.create_proxy_pool(&pool_data).unwrap();
        let id = created["id"].as_str().unwrap().to_string();
        assert_eq!(created["name"], json!("Datacenter Pool"));
        assert_eq!(created["isActive"], json!(true));

        let fetched = db.proxy_pool_by_id(&id).unwrap().unwrap();
        assert_eq!(fetched["name"], json!("Datacenter Pool"));

        let update_data = json!({
            "name": "Updated Pool",
            "testStatus": "active"
        });
        let updated = db.update_proxy_pool(&id, &update_data).unwrap().unwrap();
        assert_eq!(updated["name"], json!("Updated Pool"));
        assert_eq!(updated["testStatus"], json!("active"));

        let pools = db.proxy_pools().unwrap();
        assert_eq!(pools.len(), 1);

        let deleted = db.delete_proxy_pool(&id).unwrap();
        assert!(deleted);
        assert!(db.proxy_pool_by_id(&id).unwrap().is_none());
    }

    #[test]
    fn provider_nodes_crud() {
        let (_scratch, db) = tmp_db("provider-nodes");
        let node_data = json!({
            "name": "Local vLLM",
            "prefix": "vllm",
            "baseUrl": "http://localhost:8000/v1",
            "type": "openai-compatible",
            "apiType": "openai"
        });
        let created = db.create_provider_node(&node_data).unwrap();
        let id = created["id"].as_str().unwrap().to_string();
        assert!(!id.is_empty());
        assert_eq!(created["name"], json!("Local vLLM"));
        assert_eq!(created["prefix"], json!("vllm"));
        assert_eq!(created["baseUrl"], json!("http://localhost:8000/v1"));
        assert_eq!(created["type"], json!("openai-compatible"));
        assert_eq!(created["apiType"], json!("openai"));

        let nodes = db.provider_nodes().unwrap();
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0]["id"], json!(id));
        assert_eq!(nodes[0]["name"], json!("Local vLLM"));
        assert_eq!(nodes[0]["prefix"], json!("vllm"));
        assert_eq!(nodes[0]["baseUrl"], json!("http://localhost:8000/v1"));
        assert_eq!(nodes[0]["type"], json!("openai-compatible"));
        assert_eq!(nodes[0]["apiType"], json!("openai"));

        // Explicit ID creation
        let custom_node = json!({
            "id": "node-custom-123",
            "name": "Ollama Node",
            "type": "custom",
            "baseUrl": "http://localhost:11434"
        });
        let created2 = db.create_provider_node(&custom_node).unwrap();
        assert_eq!(created2["id"], json!("node-custom-123"));

        let nodes2 = db.provider_nodes().unwrap();
        assert_eq!(nodes2.len(), 2);

        let deleted = db.delete_provider_node(&id).unwrap();
        assert!(deleted);
        let nodes3 = db.provider_nodes().unwrap();
        assert_eq!(nodes3.len(), 1);
        assert_eq!(nodes3[0]["id"], json!("node-custom-123"));

        let deleted_again = db.delete_provider_node(&id).unwrap();
        assert!(!deleted_again);
    }

    #[test]
    fn database_export_import_roundtrip() {
        let (_scratch1, db1) = tmp_db("export-src");
        db1.set_model_alias("alias1", "target1").unwrap();
        let _ = db1.create_api_key(Some("Export Key"), "sk-export-123", None).unwrap();
        let _ = db1.create_proxy_pool(&json!({
            "name": "Pool 1",
            "proxyUrl": "http://localhost:8888"
        })).unwrap();

        let dump = db1.export_database().unwrap();
        assert!(dump.get("apiKeys").is_some());
        assert!(dump.get("proxyPools").is_some());
        assert!(dump.get("kv").is_some());

        let (_scratch2, db2) = tmp_db("import-dst");
        db2.import_database(&dump).unwrap();

        let imported_aliases = db2.model_aliases().unwrap();
        assert_eq!(imported_aliases.get("alias1"), Some(&json!("target1")));
        assert!(db2.validate_api_key("sk-export-123").unwrap());
        let imported_pools = db2.proxy_pools().unwrap();
        assert_eq!(imported_pools.len(), 1);
        assert_eq!(imported_pools[0]["name"], json!("Pool 1"));
    }
}
