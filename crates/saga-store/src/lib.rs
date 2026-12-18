//! `state.sqlite`: what Saga Router learns while running.
//!
//! - `api_keys`: client keys, stored only as SHA-256 hashes.
//! - `cooldowns`: accounts resting after errors, per model (`*` = all models).
//! - `usage_daily`: request and token counts per day, provider, account, model.
//! - `oauth_tokens`: renewed OAuth tokens, tied to the refresh token in
//!   config.toml they descend from (`seed`).
//!
//! Configuration (providers, accounts, combos) lives in `config.toml`, not here.

use std::path::Path;
use std::sync::Mutex;

use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};

pub use rusqlite::Error as StoreError;
pub type Result<T> = std::result::Result<T, StoreError>;

/// Prefix of keys created by Saga Router.
pub const KEY_PREFIX: &str = "saga_";

const MIGRATIONS: &[&str] = &[
    // 1
    "CREATE TABLE api_keys (
        id          TEXT PRIMARY KEY,
        name        TEXT NOT NULL,
        hint        TEXT NOT NULL,
        hash        TEXT NOT NULL UNIQUE,
        created_ms  INTEGER NOT NULL,
        last_used_ms INTEGER,
        revoked_ms  INTEGER
    );
    CREATE TABLE cooldowns (
        provider      TEXT NOT NULL,
        account       TEXT NOT NULL,
        model         TEXT NOT NULL,
        until_ms      INTEGER NOT NULL,
        backoff_level INTEGER NOT NULL DEFAULT 0,
        last_error    TEXT,
        PRIMARY KEY (provider, account, model)
    );
    CREATE TABLE usage_daily (
        day               TEXT NOT NULL,
        provider          TEXT NOT NULL,
        account           TEXT NOT NULL,
        model             TEXT NOT NULL,
        requests          INTEGER NOT NULL DEFAULT 0,
        errors            INTEGER NOT NULL DEFAULT 0,
        prompt_tokens     INTEGER NOT NULL DEFAULT 0,
        completion_tokens INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (day, provider, account, model)
    );",
    // 2
    "CREATE TABLE oauth_tokens (
        provider     TEXT NOT NULL,
        account      TEXT NOT NULL,
        seed_hash    TEXT NOT NULL,
        access_token TEXT NOT NULL,
        refresh_token TEXT NOT NULL,
        expires_ms   INTEGER,
        updated_ms   INTEGER NOT NULL,
        PRIMARY KEY (provider, account)
    );",
    // 3
    "CREATE TABLE settings (
        key   TEXT PRIMARY KEY,
        value TEXT NOT NULL
    );",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiKey {
    pub id: String,
    pub name: String,
    /// First and last characters, for recognizing a key without storing it.
    pub hint: String,
    pub created_ms: i64,
    pub last_used_ms: Option<i64>,
    pub revoked_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cooldown {
    pub provider: String,
    pub account: String,
    pub model: String,
    pub until_ms: i64,
    pub backoff_level: u32,
    pub last_error: Option<String>,
}

/// OAuth tokens renewed at runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OAuthToken {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_ms: Option<i64>,
    pub updated_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageRow {
    pub day: String,
    pub provider: String,
    pub account: String,
    pub model: String,
    pub requests: i64,
    pub errors: i64,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
}

pub struct Store {
    conn: Mutex<Connection>,
}

fn hash_key(key: &str) -> String {
    Sha256::digest(key.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

fn hint(key: &str) -> String {
    let chars: Vec<char> = key.chars().collect();
    if chars.len() <= 12 {
        return "…".into();
    }
    let head: String = chars[..8].iter().collect();
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("{head}…{tail}")
}

impl Store {
    pub fn open(path: &Path) -> Result<Store> {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let conn = Connection::open(path)?;
        restrict_permissions(path);
        Store::init(conn)
    }

    pub fn open_in_memory() -> Result<Store> {
        Store::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Store> {
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        let version: usize = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        for (i, sql) in MIGRATIONS.iter().enumerate().skip(version) {
            conn.execute_batch(&format!("BEGIN; {sql}; PRAGMA user_version = {}; COMMIT;", i + 1))?;
        }
        Ok(Store { conn: Mutex::new(conn) })
    }

    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|p| p.into_inner())
    }

    // ── API keys ────────────────────────────────────────────────────────────

    /// Create a key. Returns its record and the plaintext, shown once.
    pub fn create_key(&self, name: &str, now_ms: i64) -> Result<(ApiKey, String)> {
        let secret = format!(
            "{KEY_PREFIX}{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        let key = self.insert_key(name, &secret, now_ms)?;
        Ok((key, secret))
    }

    /// Store an existing key (e.g. imported). Returns `None` if already present.
    pub fn import_key(&self, name: &str, secret: &str, now_ms: i64) -> Result<Option<ApiKey>> {
        let exists: bool = self.conn().query_row(
            "SELECT EXISTS(SELECT 1 FROM api_keys WHERE hash = ?1)",
            [hash_key(secret)],
            |r| r.get(0),
        )?;
        if exists {
            return Ok(None);
        }
        self.insert_key(name, secret, now_ms).map(Some)
    }

    fn insert_key(&self, name: &str, secret: &str, now_ms: i64) -> Result<ApiKey> {
        let key = ApiKey {
            id: uuid::Uuid::new_v4().simple().to_string()[..12].to_string(),
            name: name.to_string(),
            hint: hint(secret),
            created_ms: now_ms,
            last_used_ms: None,
            revoked_ms: None,
        };
        self.conn().execute(
            "INSERT INTO api_keys (id, name, hint, hash, created_ms) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![key.id, key.name, key.hint, hash_key(secret), key.created_ms],
        )?;
        Ok(key)
    }

    /// The active key matching `secret`, recording its use (at most once a minute).
    pub fn verify_key(&self, secret: &str, now_ms: i64) -> Result<Option<ApiKey>> {
        let conn = self.conn();
        let key = conn
            .query_row(
                "SELECT id, name, hint, created_ms, last_used_ms, revoked_ms
                   FROM api_keys WHERE hash = ?1 AND revoked_ms IS NULL",
                [hash_key(secret)],
                row_to_key,
            )
            .optional()?;
        if let Some(k) = &key {
            if k.last_used_ms.is_none_or(|t| now_ms - t > 60_000) {
                conn.execute("UPDATE api_keys SET last_used_ms = ?1 WHERE id = ?2", params![now_ms, k.id])?;
            }
        }
        Ok(key)
    }

    pub fn list_keys(&self) -> Result<Vec<ApiKey>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, name, hint, created_ms, last_used_ms, revoked_ms FROM api_keys ORDER BY created_ms",
        )?;
        let rows = stmt.query_map([], row_to_key)?;
        rows.collect()
    }

    /// Revoke by id or exact name. Returns how many keys were revoked.
    pub fn revoke_key(&self, id_or_name: &str, now_ms: i64) -> Result<usize> {
        self.conn().execute(
            "UPDATE api_keys SET revoked_ms = ?1 WHERE (id = ?2 OR name = ?2) AND revoked_ms IS NULL",
            params![now_ms, id_or_name],
        )
    }

    pub fn active_key_count(&self) -> Result<i64> {
        self.conn()
            .query_row("SELECT COUNT(*) FROM api_keys WHERE revoked_ms IS NULL", [], |r| r.get(0))
    }

    // ── Cooldowns ───────────────────────────────────────────────────────────

    /// Cooldowns still running at `now_ms`; expired ones are deleted.
    pub fn load_cooldowns(&self, now_ms: i64) -> Result<Vec<Cooldown>> {
        let conn = self.conn();
        conn.execute("DELETE FROM cooldowns WHERE until_ms <= ?1 AND backoff_level = 0", [now_ms])?;
        let mut stmt = conn.prepare(
            "SELECT provider, account, model, until_ms, backoff_level, last_error FROM cooldowns",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(Cooldown {
                provider: r.get(0)?,
                account: r.get(1)?,
                model: r.get(2)?,
                until_ms: r.get(3)?,
                backoff_level: r.get(4)?,
                last_error: r.get(5)?,
            })
        })?;
        rows.collect()
    }

    pub fn put_cooldown(&self, c: &Cooldown) -> Result<()> {
        self.conn().execute(
            "INSERT INTO cooldowns (provider, account, model, until_ms, backoff_level, last_error)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT (provider, account, model) DO UPDATE SET
               until_ms = excluded.until_ms, backoff_level = excluded.backoff_level,
               last_error = excluded.last_error",
            params![c.provider, c.account, c.model, c.until_ms, c.backoff_level, c.last_error],
        )?;
        Ok(())
    }

    pub fn clear_cooldown(&self, provider: &str, account: &str, model: &str) -> Result<()> {
        self.conn().execute(
            "DELETE FROM cooldowns WHERE provider = ?1 AND account = ?2 AND model = ?3",
            params![provider, account, model],
        )?;
        Ok(())
    }

    // ── OAuth tokens ────────────────────────────────────────────────────────

    /// Renewed tokens for an account, if they descend from `seed` (the
    /// refresh token currently in config.toml). A different seed means the
    /// user signed in again, so the kept tokens no longer apply.
    pub fn get_token(&self, provider: &str, account: &str, seed: &str) -> Result<Option<OAuthToken>> {
        self.conn()
            .query_row(
                "SELECT access_token, refresh_token, expires_ms, updated_ms FROM oauth_tokens
                  WHERE provider = ?1 AND account = ?2 AND seed_hash = ?3",
                params![provider, account, hash_key(seed)],
                |r| {
                    Ok(OAuthToken {
                        access_token: r.get(0)?,
                        refresh_token: r.get(1)?,
                        expires_ms: r.get(2)?,
                        updated_ms: r.get(3)?,
                    })
                },
            )
            .optional()
    }

    pub fn put_token(&self, provider: &str, account: &str, seed: &str, token: &OAuthToken) -> Result<()> {
        self.conn().execute(
            "INSERT INTO oauth_tokens (provider, account, seed_hash, access_token, refresh_token, expires_ms, updated_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT (provider, account) DO UPDATE SET
               seed_hash = excluded.seed_hash, access_token = excluded.access_token,
               refresh_token = excluded.refresh_token, expires_ms = excluded.expires_ms,
               updated_ms = excluded.updated_ms",
            params![provider, account, hash_key(seed), token.access_token, token.refresh_token, token.expires_ms, token.updated_ms],
        )?;
        Ok(())
    }

    // ── Usage ───────────────────────────────────────────────────────────────

    #[allow(clippy::too_many_arguments)]
    pub fn record_usage(
        &self,
        day: &str,
        provider: &str,
        account: &str,
        model: &str,
        ok: bool,
        prompt_tokens: u64,
        completion_tokens: u64,
    ) -> Result<()> {
        self.conn().execute(
            "INSERT INTO usage_daily (day, provider, account, model, requests, errors, prompt_tokens, completion_tokens)
             VALUES (?1, ?2, ?3, ?4, 1, ?5, ?6, ?7)
             ON CONFLICT (day, provider, account, model) DO UPDATE SET
               requests = requests + 1, errors = errors + excluded.errors,
               prompt_tokens = prompt_tokens + excluded.prompt_tokens,
               completion_tokens = completion_tokens + excluded.completion_tokens",
            params![day, provider, account, model, if ok { 0 } else { 1 }, prompt_tokens as i64, completion_tokens as i64],
        )?;
        Ok(())
    }

    /// Every cooldown of one account (all models). Returns how many were removed.
    pub fn clear_account_cooldowns(&self, provider: &str, account: &str) -> Result<usize> {
        self.conn().execute("DELETE FROM cooldowns WHERE provider = ?1 AND account = ?2", params![provider, account])
    }

    // ── Settings ────────────────────────────────────────────────────────────

    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        self.conn()
            .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| r.get(0))
            .optional()
    }

    pub fn put_setting(&self, key: &str, value: &str) -> Result<()> {
        self.conn().execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn delete_setting(&self, key: &str) -> Result<()> {
        self.conn().execute("DELETE FROM settings WHERE key = ?1", [key])?;
        Ok(())
    }

    /// Usage rows from `since_day` (inclusive, `YYYY-MM-DD`), newest first.
    pub fn usage_since(&self, since_day: &str) -> Result<Vec<UsageRow>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT day, provider, account, model, requests, errors, prompt_tokens, completion_tokens
               FROM usage_daily WHERE day >= ?1
              ORDER BY day DESC, provider, account, model",
        )?;
        let rows = stmt.query_map([since_day], |r| {
            Ok(UsageRow {
                day: r.get(0)?,
                provider: r.get(1)?,
                account: r.get(2)?,
                model: r.get(3)?,
                requests: r.get(4)?,
                errors: r.get(5)?,
                prompt_tokens: r.get(6)?,
                completion_tokens: r.get(7)?,
            })
        })?;
        rows.collect()
    }
}

fn row_to_key(r: &rusqlite::Row<'_>) -> rusqlite::Result<ApiKey> {
    Ok(ApiKey {
        id: r.get(0)?,
        name: r.get(1)?,
        hint: r.get(2)?,
        created_ms: r.get(3)?,
        last_used_ms: r.get(4)?,
        revoked_ms: r.get(5)?,
    })
}

/// Owner-only access for files holding secrets (no-op off Unix).
pub fn restrict_permissions(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    let _ = path;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_hashed_verified_and_revoked() {
        let s = Store::open_in_memory().unwrap();
        let (k, secret) = s.create_key("omp", 1_000).unwrap();
        assert!(secret.starts_with(KEY_PREFIX));
        assert_eq!(secret.len(), KEY_PREFIX.len() + 64);
        assert!(!k.hint.contains(&secret[8..secret.len() - 4]));
        let stored: String =
            s.conn().query_row("SELECT hash FROM api_keys", [], |r| r.get(0)).unwrap();
        assert_ne!(stored, secret);

        assert_eq!(s.verify_key(&secret, 2_000).unwrap().unwrap().id, k.id);
        assert!(s.verify_key("saga_wrong", 2_000).unwrap().is_none());
        assert_eq!(s.list_keys().unwrap()[0].last_used_ms, Some(2_000));

        assert_eq!(s.revoke_key("omp", 3_000).unwrap(), 1);
        assert!(s.verify_key(&secret, 4_000).unwrap().is_none());
        assert_eq!(s.active_key_count().unwrap(), 0);
    }

    #[test]
    fn imported_keys_work_and_are_not_duplicated() {
        let s = Store::open_in_memory().unwrap();
        assert!(s.import_key("legacy", "sk-old-key-value-123", 1).unwrap().is_some());
        assert!(s.import_key("again", "sk-old-key-value-123", 2).unwrap().is_none());
        assert!(s.verify_key("sk-old-key-value-123", 3).unwrap().is_some());
    }

    #[test]
    fn cooldowns_upsert_and_expire() {
        let s = Store::open_in_memory().unwrap();
        let c = Cooldown {
            provider: "p".into(),
            account: "a".into(),
            model: "m".into(),
            until_ms: 100,
            backoff_level: 0,
            last_error: Some("boom".into()),
        };
        s.put_cooldown(&c).unwrap();
        s.put_cooldown(&Cooldown { until_ms: 200, ..c.clone() }).unwrap();
        assert_eq!(s.load_cooldowns(150).unwrap()[0].until_ms, 200);
        assert!(s.load_cooldowns(250).unwrap().is_empty());
        // Backoff level is kept past expiry so the next failure escalates.
        s.put_cooldown(&Cooldown { backoff_level: 3, ..c.clone() }).unwrap();
        assert_eq!(s.load_cooldowns(1_000).unwrap()[0].backoff_level, 3);
        s.clear_cooldown("p", "a", "m").unwrap();
        assert!(s.load_cooldowns(0).unwrap().is_empty());
    }

    #[test]
    fn oauth_tokens_follow_their_seed() {
        let s = Store::open_in_memory().unwrap();
        let t = OAuthToken { access_token: "a2".into(), refresh_token: "r2".into(), expires_ms: Some(9), updated_ms: 1 };
        s.put_token("cb", "acc", "r1", &t).unwrap();
        assert_eq!(s.get_token("cb", "acc", "r1").unwrap(), Some(t.clone()));
        assert_eq!(s.get_token("cb", "acc", "r-new-login").unwrap(), None);
        let t3 = OAuthToken { access_token: "a3".into(), ..t };
        s.put_token("cb", "acc", "r1", &t3).unwrap();
        assert_eq!(s.get_token("cb", "acc", "r1").unwrap().unwrap().access_token, "a3");
    }

    #[test]
    fn usage_accumulates() {
        let s = Store::open_in_memory().unwrap();
        s.record_usage("2026-12-17", "p", "a", "m", true, 10, 5).unwrap();
        s.record_usage("2026-12-17", "p", "a", "m", false, 0, 0).unwrap();
        s.record_usage("2026-12-01", "p", "a", "m", true, 1, 1).unwrap();
        let rows = s.usage_since("2026-12-10").unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].requests, rows[0].errors, rows[0].prompt_tokens), (2, 1, 10));
    }

    #[test]
    fn reopening_keeps_data_and_schema() {
        let dir = std::env::temp_dir().join(format!("saga-store-{}", uuid::Uuid::new_v4().simple()));
        let path = dir.join("state.sqlite");
        let secret = {
            let s = Store::open(&path).unwrap();
            s.create_key("k", 1).unwrap().1
        };
        let s = Store::open(&path).unwrap();
        assert!(s.verify_key(&secret, 2).unwrap().is_some());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        drop(s);
        let _ = std::fs::remove_dir_all(dir);
    }
}
