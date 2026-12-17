//! One-shot import from a 9router `data.sqlite` into `config.toml` and
//! `state.sqlite`. The 9router file is opened read-only and never changed.
//!
//! Brought over: CodeBuddy accounts, OpenAI-compatible provider nodes with
//! their accounts, custom models, combos, and active API keys (stored hashed,
//! so existing clients keep working). Everything else is listed as skipped.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use rusqlite::{Connection, OpenFlags};
use serde_json::Value;

use saga_config::{Account, Combo, ComboStrategy, Config, Model, Provider, ProviderKind};
use saga_store::Store;

/// Models offered for a CodeBuddy provider when the import finds none.
pub const CODEBUDDY_CN_MODELS: &[&str] = &[
    "glm-5.2", "glm-5.3", "glm-5.3-flash", "glm-5.1", "minimax-m3", "hy3", "hy4-preview",
    "kimi-k3-1", "kimi-k2.8-preview", "deepseek-v4-pro", "deepseek-v4.1-flash",
];
pub const CODEBUDDY_INTL_MODELS: &[&str] = &[
    "glm-5.2", "glm-5.1", "glm-5.0", "glm-5.0-turbo", "glm-5v-turbo", "glm-4.7", "minimax-m3",
    "minimax-m2.7", "kimi-k2.7", "kimi-k2.6", "kimi-k2.5", "hy3-preview", "deepseek-v4-pro",
    "deepseek-v4.1-flash", "deepseek-v3-2-volc",
];

#[derive(Debug, Default)]
pub struct Report {
    pub providers: Vec<(String, usize)>,
    pub combos: Vec<String>,
    pub keys_imported: usize,
    pub keys_already_present: usize,
    pub notes: Vec<String>,
}

impl std::fmt::Display for Report {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(f, "Providers:")?;
        for (id, n) in &self.providers {
            writeln!(f, "  {id}: {n} account(s)")?;
        }
        if self.providers.is_empty() {
            writeln!(f, "  (none)")?;
        }
        writeln!(f, "Combos: {}", if self.combos.is_empty() { "(none)".into() } else { self.combos.join(", ") })?;
        writeln!(f, "API keys: {} imported, {} already present", self.keys_imported, self.keys_already_present)?;
        if !self.notes.is_empty() {
            writeln!(f, "Notes:")?;
            for n in &self.notes {
                writeln!(f, "  - {n}")?;
            }
        }
        Ok(())
    }
}

#[derive(Debug)]
pub struct ImportError(pub String);

impl std::fmt::Display for ImportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for ImportError {}

impl From<rusqlite::Error> for ImportError {
    fn from(e: rusqlite::Error) -> Self {
        ImportError(format!("9router database: {e}"))
    }
}

fn open_readonly(path: &Path) -> Result<Connection, ImportError> {
    if !path.is_file() {
        return Err(ImportError(format!("{} not found", path.display())));
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    match Connection::open_with_flags(path, flags) {
        Ok(c) if c.query_row("SELECT 1 FROM sqlite_master LIMIT 1", [], |_| Ok(())).is_ok() => Ok(c),
        // A read-only directory can stop SQLite from opening WAL files; fall
        // back to treating the file as immutable.
        _ => {
            let uri = format!("file:{}?immutable=1", path.display());
            Ok(Connection::open_with_flags(uri, flags | OpenFlags::SQLITE_OPEN_URI)?)
        }
    }
}

fn has_table(db: &Connection, name: &str) -> bool {
    db.query_row("SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1", [name], |_| Ok(()))
        .is_ok()
}

fn json_col(s: Option<String>) -> Value {
    s.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null)
}

fn str_at<'a>(v: &'a Value, ptr: &str) -> Option<&'a str> {
    v.pointer(ptr).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}

/// Lowercase, keep `[a-z0-9-_.]`, collapse the rest to `-`.
fn slug(s: &str) -> String {
    let mut out = String::new();
    for c in s.trim().to_lowercase().chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_matches('-').to_string()
}

struct Node {
    id: String,
    kind: String,
    name: String,
    prefix: Option<String>,
    base_url: Option<String>,
    api_type: Option<String>,
}

/// Build a config (and import keys into `store`) from a 9router database.
pub fn import(path: &Path, store: &Store, now_ms: i64) -> Result<(Config, Report), ImportError> {
    let db = open_readonly(path)?;
    if !has_table(&db, "providerConnections") {
        return Err(ImportError(format!("{} does not look like a 9router database", path.display())));
    }
    let mut report = Report::default();

    // Provider nodes (custom OpenAI-compatible endpoints).
    let mut nodes: HashMap<String, Node> = HashMap::new();
    if has_table(&db, "providerNodes") {
        let mut stmt = db.prepare("SELECT id, type, name, data FROM providerNodes")?;
        let rows = stmt.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, Option<String>>(3)?))
        })?;
        for row in rows {
            let (id, kind, name, data) = row?;
            let data = json_col(data);
            nodes.insert(
                id.clone(),
                Node {
                    id,
                    kind: kind.unwrap_or_default(),
                    name: name.unwrap_or_default(),
                    prefix: str_at(&data, "/prefix").map(str::to_string),
                    base_url: str_at(&data, "/baseUrl").map(str::to_string),
                    api_type: str_at(&data, "/apiType").map(str::to_string),
                },
            );
        }
    }

    // 9router provider name → (saga id, kind, base_url, extra aliases)
    let mut providers: BTreeMap<String, Provider> = BTreeMap::new();
    // Any name 9router clients used as a model prefix → saga provider id.
    let mut prefix_map: HashMap<String, String> = HashMap::new();
    let mut skipped_providers: BTreeMap<String, usize> = BTreeMap::new();

    let mut stmt = db.prepare(
        "SELECT provider, authType, name, email, priority, isActive, data FROM providerConnections ORDER BY priority, createdAt",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, Option<String>>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, Option<i64>>(4)?,
            r.get::<_, Option<i64>>(5)?,
            r.get::<_, Option<String>>(6)?,
        ))
    })?;
    for row in rows {
        let (provider_name, auth_type, name, email, priority, active, data) = row?;
        let data = json_col(data);
        let conn_base = str_at(&data, "/providerSpecificData/baseUrl").map(str::to_string);

        let (id, kind, base_url, aliases): (String, ProviderKind, Option<String>, Vec<String>) =
            match provider_name.as_str() {
                "codebuddy-cn" => ("cbcn".into(), ProviderKind::CodebuddyCn, conn_base, vec!["codebuddy-cn".into()]),
                "codebuddy-intl" => ("cbai".into(), ProviderKind::CodebuddyIntl, conn_base, vec!["codebuddy-intl".into()]),
                other => match nodes.get(other) {
                    Some(node) if node.kind == "openai-compatible" || other.starts_with("openai-compatible-") => {
                        let id = node.prefix.as_deref().map(slug).filter(|s| !s.is_empty()).unwrap_or_else(|| slug(&node.name));
                        let id = if id.is_empty() { slug(&node.id) } else { id };
                        (id, ProviderKind::Openai, conn_base.or_else(|| node.base_url.clone()), vec![])
                    }
                    Some(node) => {
                        report.notes.push(format!(
                            "skipped {} node {:?}: only OpenAI-compatible endpoints are supported",
                            node.kind, node.name
                        ));
                        continue;
                    }
                    None => {
                        *skipped_providers.entry(other.to_string()).or_default() += 1;
                        continue;
                    }
                },
            };
        if kind == ProviderKind::Openai {
            // 9router sends these to `/responses`; Saga Router only speaks Chat Completions.
            let api_type = str_at(&data, "/providerSpecificData/apiType")
                .filter(|t| *t == "chat" || *t == "responses")
                .map(str::to_string)
                .or_else(|| nodes.get(provider_name.as_str()).and_then(|n| n.api_type.clone()))
                .unwrap_or_else(|| if provider_name.contains("responses") { "responses".into() } else { "chat".into() });
            if api_type == "responses" && !report.notes.iter().any(|n| n.starts_with(&format!("{id:?} used the Responses API"))) {
                report.notes.push(format!(
                    "{id:?} used the Responses API in 9router; Saga Router calls /chat/completions, so check that the endpoint serves it"
                ));
            }
        }
        if kind == ProviderKind::Openai && base_url.is_none() {
            report.notes.push(format!("skipped an account of {id:?}: no base URL"));
            continue;
        }
        prefix_map.insert(provider_name.clone(), id.clone());
        prefix_map.insert(id.clone(), id.clone());
        for a in &aliases {
            prefix_map.insert(a.clone(), id.clone());
        }

        let token = if auth_type.as_deref() == Some("oauth") {
            str_at(&data, "/accessToken").or_else(|| str_at(&data, "/apiKey"))
        } else {
            str_at(&data, "/apiKey").or_else(|| str_at(&data, "/accessToken"))
        };
        let label = name.or(email).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());

        let entry = providers.entry(id.clone()).or_insert_with(|| Provider {
            id: id.clone(),
            kind,
            base_url: base_url.clone(),
            aliases: aliases.clone(),
            models: vec![],
            strategy: Default::default(),
            enabled: true,
            accounts: vec![],
        });
        if entry.base_url.is_none() {
            entry.base_url = base_url;
        }
        let Some(token) = token else {
            report.notes.push(format!("skipped an account of {id:?} ({}): no token", label.as_deref().unwrap_or("unnamed")));
            continue;
        };
        let codebuddy = kind != ProviderKind::Openai;
        let refresh_token = str_at(&data, "/refreshToken").filter(|_| codebuddy).map(str::to_string);
        let expires_at = str_at(&data, "/expiresAt").filter(|_| codebuddy).map(str::to_string);
        if let Some(exp) = expires_at.as_deref().and_then(saga_core::time::parse_iso_to_epoch_ms) {
            if exp < now_ms && refresh_token.is_none() {
                report.notes.push(format!(
                    "{id:?} account {:?}: access token already expired and there is no refresh token; sign in again and update config.toml",
                    label.as_deref().unwrap_or("unnamed")
                ));
            }
        }
        let mut account_name = label.unwrap_or_else(|| format!("account-{}", entry.accounts.len() + 1));
        let base = account_name.clone();
        let mut n = 2;
        while entry.accounts.iter().any(|a| a.name == account_name) {
            account_name = format!("{base}-{n}");
            n += 1;
        }
        entry.accounts.push(Account {
            name: account_name,
            api_key: Some(token.to_string()),
            api_key_env: None,
            refresh_token,
            expires_at,
            priority: priority.unwrap_or(0),
            enabled: active.unwrap_or(1) != 0,
        });
    }
    for (p, n) in skipped_providers {
        report.notes.push(format!("skipped {n} account(s) of unsupported provider {p:?}"));
    }
    for node in nodes.values() {
        if !prefix_map.contains_key(&node.id) && node.kind == "openai-compatible" {
            report.notes.push(format!("skipped provider node {:?}: it has no accounts", node.name));
        }
        if let Some(prefix) = &node.prefix {
            if let Some(id) = prefix_map.get(&node.id).cloned() {
                prefix_map.insert(prefix.clone(), id);
            }
        }
    }

    // Custom models.
    if has_table(&db, "kv") {
        let mut stmt = db.prepare("SELECT value FROM kv WHERE scope = 'customModels'")?;
        let rows = stmt.query_map([], |r| r.get::<_, Option<String>>(0))?;
        for row in rows {
            let v = json_col(row?);
            if v.get("type").and_then(Value::as_str).is_some_and(|t| t != "llm") {
                continue;
            }
            let (Some(alias), Some(id)) = (str_at(&v, "/providerAlias"), str_at(&v, "/id")) else { continue };
            let Some(pid) = prefix_map.get(alias) else { continue };
            let p = providers.get_mut(pid).expect("mapped provider exists");
            if p.models.iter().any(|m| m.id() == id) {
                continue;
            }
            p.models.push(match str_at(&v, "/upstreamModelId").filter(|u| *u != id) {
                Some(up) => Model::Mapped { id: id.to_string(), upstream: up.to_string() },
                None => Model::Name(id.to_string()),
            });
        }
    }

    // Combo strategy from 9router settings: per-combo, else the global default.
    let settings = if has_table(&db, "settings") {
        db.query_row("SELECT data FROM settings WHERE id = 1", [], |r| r.get::<_, Option<String>>(0))
            .ok()
            .map(json_col)
            .unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    let global_strategy = str_at(&settings, "/comboStrategy").unwrap_or("fallback").to_string();
    let sticky = settings
        .get("comboStickyRoundRobinLimit")
        .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
        .filter(|n| *n > 1)
        .map(|n| n.min(u32::MAX as u64) as u32);

    // Combos.
    let mut combos = Vec::new();
    if has_table(&db, "combos") {
        let mut stmt = db.prepare("SELECT name, models FROM combos ORDER BY createdAt")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?)))?;
        for row in rows {
            let (name, models) = row?;
            let Some(name) = name.map(|n| n.trim().to_string()).filter(|n| !n.is_empty() && !n.contains('/')) else {
                report.notes.push("skipped a combo with an empty or invalid name".into());
                continue;
            };
            let mut entries = Vec::new();
            for m in json_col(models).as_array().into_iter().flatten() {
                let full = m.as_str().or_else(|| m.get("model").and_then(Value::as_str)).unwrap_or("");
                let mapped = full.split_once('/').and_then(|(prefix, model)| {
                    prefix_map.get(prefix).map(|pid| (pid.clone(), model.to_string()))
                });
                match mapped {
                    Some((pid, model)) => {
                        let p = providers.get_mut(&pid).expect("mapped provider exists");
                        if !p.models.iter().any(|x| x.id() == model) {
                            p.models.push(Model::Name(model.clone()));
                        }
                        entries.push(format!("{pid}/{model}"));
                    }
                    None => report.notes.push(format!("combo {name:?}: dropped {full:?} (provider not imported)")),
                }
            }
            if entries.is_empty() {
                report.notes.push(format!("skipped combo {name:?}: none of its models were imported"));
                continue;
            }
            let wanted = settings
                .pointer(&format!("/comboStrategies/{}/fallbackStrategy", name.replace('~', "~0").replace('/', "~1")))
                .and_then(Value::as_str)
                .unwrap_or(&global_strategy);
            let strategy = match wanted {
                "round-robin" => ComboStrategy::RoundRobin,
                "fallback" => ComboStrategy::Fallback,
                other => {
                    report.notes.push(format!("combo {name:?}: strategy {other:?} is not supported; using fallback"));
                    ComboStrategy::Fallback
                }
            };
            let sticky_limit = if strategy == ComboStrategy::RoundRobin { sticky } else { None };
            combos.push(Combo { name, models: entries, strategy, sticky_limit });
        }
    }

    // Built-in CodeBuddy model lists when nothing else named them.
    for p in providers.values_mut() {
        let defaults = match p.kind {
            ProviderKind::CodebuddyCn => CODEBUDDY_CN_MODELS,
            ProviderKind::CodebuddyIntl => CODEBUDDY_INTL_MODELS,
            ProviderKind::Openai => &[],
        };
        for m in defaults {
            if !p.models.iter().any(|x| x.id() == *m) {
                p.models.push(Model::Name(m.to_string()));
            }
        }
        if p.kind == ProviderKind::Openai && p.models.is_empty() {
            report.notes.push(format!(
                "{:?} has no model list; clients can still call \"{}/<model>\", add `models` to list them in /v1/models",
                p.id, p.id
            ));
        }
    }

    // API keys: stored as hashes so the same keys keep working.
    if has_table(&db, "apiKeys") {
        let mut stmt = db.prepare("SELECT key, name, isActive, accessRestricted FROM apiKeys")?;
        let rows = stmt.query_map([], |r| {
            Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<i64>>(2)?, r.get::<_, Option<i64>>(3)?))
        })?;
        for row in rows {
            let (key, name, active, restricted) = row?;
            let Some(key) = key.filter(|k| !k.trim().is_empty()) else { continue };
            if active.unwrap_or(1) == 0 {
                continue;
            }
            if restricted.unwrap_or(0) != 0 {
                report.notes.push(format!(
                    "API key {:?}: model restrictions are not imported; the key can use every model",
                    name.as_deref().unwrap_or("unnamed")
                ));
            }
            let label = name.unwrap_or_else(|| "imported".into());
            match store.import_key(&label, key.trim(), now_ms) {
                Ok(Some(_)) => report.keys_imported += 1,
                Ok(None) => report.keys_already_present += 1,
                Err(e) => return Err(ImportError(format!("saving API key: {e}"))),
            }
        }
    }

    let config = Config {
        server: Default::default(),
        providers: providers.into_values().collect(),
        combos,
    };
    config.validate().map_err(|e| ImportError(format!("imported config is invalid: {e}")))?;
    report.providers = config.providers.iter().map(|p| (p.id.clone(), p.accounts.len())).collect();
    report.combos = config.combos.iter().map(|c| c.name.clone()).collect();
    Ok((config, report))
}
