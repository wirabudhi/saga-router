//! Settings: defaults merge + `ArcSwap` snapshot cache.
//!
//! Parity targets:
//! - `DEFAULT_SETTINGS` + `mergeWithDefaults` — `src/lib/db/repos/settingsRepo.js:7-110`
//!   (raw values spread over defaults; any undefined key falls back to the
//!   default; special-case: `outboundProxyEnabled` becomes true when a
//!   non-empty `outboundProxyUrl` string exists and the key is missing;
//!   `capacityAdapter` model list rewrite `oc/mimo-v2.5-free → oc/mimo-v2.6-flash-free`)
//! - `GET /api/settings` strips `password` + `oidcClientSecret`, adds
//!   `oidcConfigured`, `enableRequestLogs`, `enableTranslator`, `hasPassword`
//!   (`src/app/api/settings/route.js:19-46`)
//!
//! Cache proof: the hot read path is a single `ArcSwap::load` — it never
//! touches SQLite and never bumps `SETTINGS_DB_READS`.

use std::sync::atomic::Ordering;

use arc_swap::ArcSwap;
use serde_json::{json, Map, Value};

use saga_db::{Db, DbResult, SETTINGS_DB_READS};

/// Upstream `DEFAULT_SETTINGS` verbatim (settingsRepo.js:7-70).
pub fn default_settings() -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("cloudEnabled".into(), json!(false));
    m.insert("tunnelEnabled".into(), json!(false));
    m.insert("tunnelUrl".into(), json!(""));
    m.insert("tunnelProvider".into(), json!("cloudflare"));
    m.insert("tailscaleEnabled".into(), json!(false));
    m.insert("tailscaleUrl".into(), json!(""));
    m.insert("stickyRoundRobinLimit".into(), json!(3));
    m.insert("providerStrategies".into(), json!({}));
    m.insert("quotaVisibility".into(), json!({}));
    m.insert("comboStrategy".into(), json!("fallback"));
    m.insert("comboStickyRoundRobinLimit".into(), json!(1));
    m.insert("comboStrategies".into(), json!({}));
    m.insert(
        "capacityAdapter".into(),
        json!({
            "vision": { "enabled": true, "roundRobin": false, "models": [] },
            "pdf": { "enabled": false, "roundRobin": false, "models": [] },
            "audioInput": { "enabled": true, "roundRobin": false, "models": [] },
            "videoInput": { "enabled": false, "roundRobin": false, "models": [] },
        }),
    );
    m.insert("requireLogin".into(), json!(true));
    m.insert("requireApiKey".into(), json!(true));
    m.insert("tunnelDashboardAccess".into(), json!(true));
    m.insert("authMode".into(), json!("password"));
    m.insert("ssoType".into(), json!("oidc"));
    m.insert("oidcIssuerUrl".into(), json!(""));
    m.insert("oidcClientId".into(), json!(""));
    m.insert("oidcClientSecret".into(), json!(""));
    m.insert("oidcScopes".into(), json!("openid profile email"));
    m.insert("oidcLoginLabel".into(), json!("Sign in with OIDC"));
    m.insert("samlEntryPoint".into(), json!(""));
    m.insert("samlIssuer".into(), json!("urn:9router:sp"));
    m.insert("samlCert".into(), json!(""));
    m.insert("samlLoginLabel".into(), json!("Sign in with SAML SSO"));
    m.insert("samlAttributeEmail".into(), json!("email"));
    m.insert("samlAttributeName".into(), json!("name"));
    m.insert("enableObservability".into(), json!(false));
    m.insert("observabilityMaxRecords".into(), json!(1000));
    m.insert("observabilityBatchSize".into(), json!(20));
    m.insert("observabilityFlushIntervalMs".into(), json!(5000));
    m.insert("observabilityMaxJsonSize".into(), json!(5));
    m.insert("outboundProxyEnabled".into(), json!(false));
    m.insert("outboundProxyUrl".into(), json!(""));
    m.insert("outboundNoProxy".into(), json!(""));
    m.insert("mitmRouterBaseUrl".into(), json!("http://localhost:20128"));
    m.insert("dnsToolEnabled".into(), json!({}));
    m.insert("rtkEnabled".into(), json!(true));
    m.insert("headroomEnabled".into(), json!(false));
    m.insert("headroomUrl".into(), json!("http://localhost:8787"));
    m.insert("headroomCompressUserMessages".into(), json!(false));
    m.insert("headroomTimeoutMs".into(), json!(3000));
    m.insert("cavemanEnabled".into(), json!(false));
    m.insert("cavemanLevel".into(), json!("full"));
    m.insert("ponytailEnabled".into(), json!(false));
    m.insert("ponytailLevel".into(), json!("full"));
    m.insert("customPromptEnabled".into(), json!(false));
    m.insert("customPrompt".into(), json!(""));
    m.insert("pxpipeEnabled".into(), json!(false));
    m.insert("pxpipeAutoInstall".into(), json!(true));
    m.insert("pxpipeMinChars".into(), json!(25000));
    m.insert("pxpipeTimeoutMs".into(), json!(15000));
    m.insert("providerOverrides".into(), json!({}));
    m
}

/// `mergeWithDefaults` (settingsRepo.js:79-104) — spread raw over defaults,
/// then fill any still-undefined default key, with two special cases.
pub fn merge_with_defaults(raw: &Map<String, Value>) -> Map<String, Value> {
    let defaults = default_settings();
    let mut merged: Map<String, Value> = defaults.clone();
    for (k, v) in raw {
        merged.insert(k.clone(), v.clone());
    }
    for (k, def) in &defaults {
        // Upstream only fills when the key is `undefined` (`merged[k] ===
        // undefined`), which JSON cannot express — so an explicit `null` in
        // the stored blob is preserved, not replaced by the default.
        let is_missing = !merged.contains_key(k);
        if is_missing {
            let special = k == "outboundProxyEnabled"
                && raw
                    .get("outboundProxyUrl")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty());
            merged.insert(k.clone(), if special { json!(true) } else { def.clone() });
        }
    }
    // capacityAdapter model rename (settingsRepo.js:96-103)
    if let Some(Value::Object(cap)) = merged.get_mut("capacityAdapter") {
        for (_, entry) in cap.iter_mut() {
            if let Some(models) = entry.get_mut("models") {
                if let Some(arr) = models.as_array_mut() {
                    for m in arr.iter_mut() {
                        if m.as_str() == Some("oc/mimo-v2.5-free") {
                            *m = json!("oc/mimo-v2.6-flash-free");
                        }
                    }
                }
            }
        }
    }
    merged
}

/// Response shaping of `GET /api/settings` (settings route.js:25-46):
/// drop secrets, add derived flags.
pub fn public_settings_view(merged: &Map<String, Value>) -> Map<String, Value> {
    let mut out = merged.clone();
    out.remove("password");
    out.remove("oidcClientSecret");
    let oidc_secret = merged
        .get("oidcClientSecret")
        .and_then(Value::as_str)
        .unwrap_or("");
    let oidc_configured = merged.get("oidcIssuerUrl").and_then(Value::as_str).unwrap_or("") != ""
        && merged.get("oidcClientId").and_then(Value::as_str).unwrap_or("") != ""
        && !oidc_secret.is_empty();
    out.insert("oidcConfigured".into(), json!(oidc_configured));
    out.insert(
        "enableRequestLogs".into(),
        json!(std::env::var("ENABLE_REQUEST_LOGS").as_deref() == Ok("true")),
    );
    out.insert(
        "enableTranslator".into(),
        json!(std::env::var("ENABLE_TRANSLATOR").as_deref() == Ok("true")),
    );
    let has_password = merged
        .get("password")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());
    out.insert("hasPassword".into(), json!(has_password));
    out
}

/// `ArcSwap` snapshot cache: one atomic load per request, zero SQLite reads.
pub struct SettingsCache {
    snapshot: ArcSwap<Map<String, Value>>,
}

impl SettingsCache {
    /// Load from DB once at boot. After this, `get()` never reads SQLite.
    pub fn load(db: &Db) -> DbResult<Self> {
        let raw = db.read_raw_settings()?;
        let merged = merge_with_defaults(&raw);
        Ok(Self::from_merged(merged))
    }

    pub fn from_merged(merged: Map<String, Value>) -> Self {
        SettingsCache {
            snapshot: ArcSwap::new(std::sync::Arc::new(merged)),
        }
    }

    /// Hot path: single atomic load → owned `Arc<Map>`. Never bumps
    /// SETTINGS_DB_READS.
    pub fn get(&self) -> std::sync::Arc<Map<String, Value>> {
        self.snapshot.load_full()
    }
    pub fn reload(&self, db: &Db) -> DbResult<Map<String, Value>> {
        let raw = db.read_raw_settings()?;
        let merged = merge_with_defaults(&raw);
        self.snapshot.store(std::sync::Arc::new(merged.clone()));
        Ok(merged)
    }

    /// Write path: DB transaction first (source of truth), then swap the
    /// in-memory snapshot. Protected secrets are stripped at the DB boundary
    /// (upstream `PROTECTED_SETTING_KEYS`, settings route.js:13-14).
    pub fn patch<F>(&self, db: &Db, mutate: F) -> DbResult<Map<String, Value>>
    where
        F: FnOnce(&mut Map<String, Value>),
    {
        let current_after = db.update_settings(|raw| {
            raw.remove("password");
            raw.remove("mitmSudoEncrypted");
            mutate(raw);
        })?;
        let merged = merge_with_defaults(&current_after);
        self.snapshot.store(std::sync::Arc::new(merged.clone()));
        Ok(merged)
    }

    /// Read the counter for `/api/health`. The assertion "cache works" is:
    /// N requests to /api/settings must not move this number.
    pub fn settings_db_reads() -> u64 {
        SETTINGS_DB_READS.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn merge(raw: &str) -> Map<String, Value> {
        let raw: Value = serde_json::from_str(raw).unwrap();
        merge_with_defaults(raw.as_object().unwrap())
    }

    #[test]
    fn defaults_fill_on_empty() {
        let m = merge("{}");
        assert_eq!(m["requireLogin"], json!(true));
        assert_eq!(m["rtkEnabled"], json!(true));
        assert_eq!(m["stickyRoundRobinLimit"], json!(3));
        assert_eq!(m["headroomTimeoutMs"], json!(3000));
        assert!(m.contains_key("capacityAdapter"));
    }

    #[test]
    fn raw_overrides_defaults() {
        let m = merge(r#"{"rtkEnabled": false, "cavemanLevel": "lite"}"#);
        assert_eq!(m["rtkEnabled"], json!(false));
        assert_eq!(m["cavemanLevel"], json!("lite"));
        assert_eq!(m["requireApiKey"], json!(true));
    }

    /// `mergeWithDefaults` only substitutes when the key is `undefined`.
    /// Because `DEFAULT_SETTINGS` always defines `outboundProxyEnabled`, the
    /// `outboundProxyUrl` special case in the JS is unreachable from JSON
    /// input; the port keeps the same observable result.
    /// (Verified against upstream: `merge({outboundProxyUrl:"http://..."})`
    /// yields `outboundProxyEnabled:false`.)
    #[test]
    fn outbound_proxy_special_case() {
        let m = merge(r#"{"outboundProxyUrl": "http://127.0.0.1:7890"}"#);
        assert_eq!(m["outboundProxyUrl"], json!("http://127.0.0.1:7890"));
        assert_eq!(m["outboundProxyEnabled"], json!(false));
        let m2 = merge(
            r#"{"outboundProxyEnabled": true, "outboundProxyUrl": "http://x"}"#,
        );
        assert_eq!(m2["outboundProxyEnabled"], json!(true), "explicit value wins");
    }

    /// JSON `null` is a present value upstream, so defaults must not clobber it.
    #[test]
    fn explicit_null_is_preserved() {
        let m = merge(r#"{"rtkEnabled": null}"#);
        assert_eq!(m["rtkEnabled"], Value::Null);
    }

    #[test]
    fn capacity_adapter_rename() {
        let m = merge(
            r#"{"capacityAdapter": {"vision": {"enabled": true, "models": ["oc/mimo-v2.5-free"]}}}"#,
        );
        assert_eq!(m["capacityAdapter"]["vision"]["models"][0], json!("oc/mimo-v2.6-flash-free"));
    }

    #[test]
    fn public_view_strips_secrets_adds_flags() {
        let raw: Value = serde_json::from_str(
            r#"{"password":"$2a$10$hash","oidcClientSecret":"sec","oidcIssuerUrl":"https://idp","oidcClientId":"cid"}"#,
        )
        .unwrap();
        let merged = merge_with_defaults(raw.as_object().unwrap());
        let view = public_settings_view(&merged);
        assert!(!view.contains_key("password"));
        assert!(!view.contains_key("oidcClientSecret"));
        assert_eq!(view["oidcConfigured"], json!(true));
        assert_eq!(view["hasPassword"], json!(true));
    }

    #[test]
    fn cache_get_never_reads_db() {
        let merged = default_settings();
        let cache = SettingsCache::from_merged(merged);
        let before = SETTINGS_DB_READS.load(Ordering::Relaxed);
        for _ in 0..1000 {
            let snap = cache.get();
            assert!(snap.contains_key("rtkEnabled"));
        }
        let after = SETTINGS_DB_READS.load(Ordering::Relaxed);
        assert_eq!(before, after, "hot path must not touch SQLite");
    }
}
