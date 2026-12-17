//! saga-auth — dashboard policy plus the LLM API key gate.
//!
//! Two independent surfaces:
//!
//! - [`AuthPolicy`] / [`decide`] — the dashboard gate. M0 shape, still
//!   permissive while there is no JWT issuance.
//! - API keys for `/v1/**` — mirrors upstream `dashboardGuard.js:145-215` and
//!   `sse/services/auth.js:369-372`:
//!   - a key is read from `Authorization: Bearer`, `x-api-key`,
//!     `x-goog-api-key`, or `?key=` (in that order),
//!   - `sk-{machineId}-{keyId}-{crc8}` keys are checksum-verified before any
//!     database hit (`shared/utils/apiKey.js:20-70`),
//!   - the key must exist in `apiKeys` with `isActive = 1`
//!     (`apiKeysRepo.js:84-89`),
//!   - loopback requests bypass the gate only while `requireApiKey` is off.

use hmac::{Hmac, KeyInit, Mac};
use http::HeaderMap;
use serde::Serialize;
use sha2::Sha256;

use saga_db::DbHandle;

/// Upstream default (`API_KEY_SECRET` env overrides it).
const DEFAULT_API_KEY_SECRET: &str = "endpoint-proxy-api-key-secret";

/// Mirrors the gates upstream applies (`src/dashboardGuard.js:207-290`):
/// - `/api/**` is deny-by-default unless public-allow-listed or authed
/// - auth = JWT cookie `auth_token`, bypassed when `requireLogin === false`
#[derive(Debug, Clone, Serialize)]
pub struct AuthPolicy {
    /// From `settings.requireLogin` (upstream default true, but M0 runs
    /// permissive so the golden tests can hit the API unauthenticated).
    pub require_login: bool,
    /// M0: loopback requests are always allowed. TODO(M1): implement the
    /// full trust matrix (x-9r-real-ip / x-9r-peer-token stamping done by
    /// the server layer, CLI-token HMAC, API-key gate on /v1).
    pub allow_loopback: bool,
}

impl Default for AuthPolicy {
    fn default() -> Self {
        // TODO(M1): default flips to require_login=true once JWT issuance
        // (login route) exists. Until then the server refuses to *lock*.
        AuthPolicy {
            require_login: false,
            allow_loopback: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum Decision {
    Allow,
    Deny(&'static str),
}

/// The M0 decision function: everything is allowed, but the shape is final.
/// M1 replaces the body, not the signature.
pub fn decide(policy: &AuthPolicy, has_valid_token: bool, is_loopback: bool) -> Decision {
    if !policy.require_login {
        return Decision::Allow;
    }
    if has_valid_token {
        return Decision::Allow;
    }
    if policy.allow_loopback && is_loopback {
        return Decision::Allow;
    }
    Decision::Deny("unauthorized")
}

// ── API keys (/v1/**) ──────────────────────────────────────────────────────

#[derive(Debug)]
pub enum AuthError {
    /// The `apiKeys` lookup failed (SQLite error, not "key not found").
    Db(saga_db::DbError),
}

impl std::fmt::Display for AuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AuthError::Db(e) => write!(f, "api key lookup failed: {e}"),
        }
    }
}

impl std::error::Error for AuthError {}

impl From<saga_db::DbError> for AuthError {
    fn from(e: saga_db::DbError) -> Self {
        AuthError::Db(e)
    }
}

/// Parsed `sk-…` key. `machine_id` is `None` for the legacy `sk-{random}`
/// shape, which carries no checksum.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedApiKey {
    pub machine_id: Option<String>,
    pub key_id: String,
    pub is_new_format: bool,
}

fn api_key_secret() -> String {
    std::env::var("API_KEY_SECRET")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_API_KEY_SECRET.to_string())
}

/// `HMAC-SHA256(secret, machineId + keyId)` hex, first 8 chars
/// (`shared/utils/apiKey.js:20-26`).
pub fn key_crc(machine_id: &str, key_id: &str) -> String {
    let secret = api_key_secret();
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes())
        .expect("HMAC accepts keys of any length");
    mac.update(machine_id.as_bytes());
    mac.update(key_id.as_bytes());
    let digest = mac.finalize().into_bytes();
    let mut out = String::with_capacity(8);
    for byte in digest.iter().take(4) {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Parse and, for the new format, checksum-verify a key
/// (`shared/utils/apiKey.js:47-70`). Returns `None` for anything that is not
/// `sk-…`, for a malformed new-format key, and for a bad checksum.
pub fn parse_api_key(key: &str) -> Option<ParsedApiKey> {
    let key = key.trim();
    if !key.starts_with("sk-") {
        return None;
    }
    let parts: Vec<&str> = key.split('-').collect();
    match parts.len() {
        // sk-{machineId}-{keyId}-{crc8}
        4 => {
            let (machine_id, key_id, crc) = (parts[1], parts[2], parts[3]);
            if machine_id.is_empty() || key_id.is_empty() || crc.len() != 8 {
                return None;
            }
            if !constant_time_eq(crc.as_bytes(), key_crc(machine_id, key_id).as_bytes()) {
                return None;
            }
            Some(ParsedApiKey {
                machine_id: Some(machine_id.to_string()),
                key_id: key_id.to_string(),
                is_new_format: true,
            })
        }
        // sk-{random8}
        2 if !parts[1].is_empty() => Some(ParsedApiKey {
            machine_id: None,
            key_id: parts[1].to_string(),
            is_new_format: false,
        }),
        _ => None,
    }
}

/// Checksum-only check, for callers that want format validation without a DB.
pub fn verify_api_key_crc(key: &str) -> bool {
    parse_api_key(key).is_some()
}

/// Generate a new `sk-{machineId}-{keyId}-{crc8}` key string.
/// Returns `(key, key_id, machine_id)`.
pub fn generate_api_key(machine_id: Option<&str>) -> (String, String, String) {
    let raw_uuid = uuid::Uuid::new_v4().simple().to_string();
    let machine = match machine_id {
        Some(m) if !m.is_empty() => m.replace('-', ""),
        _ => raw_uuid[..16].to_string(),
    };
    let key_id = raw_uuid[16..22].to_string();
    let crc = key_crc(&machine, &key_id);
    let key = format!("sk-{machine}-{key_id}-{crc}");
    (key, key_id, machine)
}

/// Extract a caller credential from any of the shapes upstream accepts
/// (`dashboardGuard.js:145-152`).
pub fn extract_api_key(headers: &HeaderMap, query: Option<&str>) -> Option<String> {
    if let Some(value) = headers.get(http::header::AUTHORIZATION).and_then(|v| v.to_str().ok()) {
        if let Some(token) = value.strip_prefix("Bearer ") {
            let token = token.trim();
            if !token.is_empty() {
                return Some(token.to_string());
            }
        }
    }
    for name in ["x-api-key", "x-goog-api-key"] {
        if let Some(value) = headers.get(name).and_then(|v| v.to_str().ok()) {
            let value = value.trim();
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    query.and_then(|q| {
        q.split('&')
            .filter_map(|pair| pair.split_once('='))
            .find(|(k, _)| *k == "key")
            .map(|(_, v)| v.to_string())
            .filter(|v| !v.is_empty())
    })
}

/// Verify a key against the `apiKeys` table (`apiKeysRepo.js:84-89`).
///
/// The database is authoritative, exactly as upstream's request path is
/// (`validateApiKey` is a single `SELECT isActive ... WHERE key = ?`). The
/// checksum is an extra, cheap rejection for keys that *claim* the new format
/// — four parts with an 8-char hex checksum — so a forged key never costs a
/// query. A legacy `sk-{random}` key (or one whose last part is not a
/// checksum, like the fixture's `sk-nr-open-key`) goes straight to the table.
pub fn validate_api_key(db: &DbHandle, key: &str) -> Result<bool, AuthError> {
    let key = key.trim();
    if key.is_empty() {
        return Ok(false);
    }
    if claims_new_format(key) && parse_api_key(key).is_none() {
        return Ok(false);
    }
    Ok(db.validate_api_key(key)?)
}

/// True when the key is shaped like `sk-{machineId}-{keyId}-{crc8}`, i.e. it
/// presents an 8-char lowercase-hex checksum that [`parse_api_key`] will check.
fn claims_new_format(key: &str) -> bool {
    let mut parts = key.split('-');
    let (Some("sk"), Some(machine), Some(key_id), Some(crc), None) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return false;
    };
    !machine.is_empty()
        && !key_id.is_empty()
        && crc.len() == 8
        && crc.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Loopback hostnames upstream trusts (`dashboardGuard.js:78`).
const LOOPBACK_HOSTS: [&str; 3] = ["localhost", "127.0.0.1", "::1"];

/// `isLoopbackHostname` (`dashboardGuard.js:82-95`): strips an IPv6 bracket or
/// a single trailing `:port`, unwraps `::ffff:` and compares the remainder.
pub fn is_loopback_hostname(host: &str) -> bool {
    let mut name = host.trim().to_ascii_lowercase();
    if let Some(stripped) = name.strip_prefix('[') {
        match stripped.find(']') {
            Some(end) => name = stripped[..end].to_string(),
            None => return false,
        }
    } else if name.matches(':').count() == 1 {
        name = name[..name.find(':').unwrap_or(0)].to_string();
    }
    if let Some(stripped) = name.strip_prefix("::ffff:") {
        name = stripped.to_string();
    }
    LOOPBACK_HOSTS.contains(&name.as_str())
}

/// `isLocalRequest` (`dashboardGuard.js:117-130`).
///
/// A reverse-proxied request is never local, and a stamped peer address must
/// be loopback. Unstamped requests are treated as local: this server has no
/// proxy hop yet, so the only socket reaching it is the client's
/// (TODO(M1): stamp `x-9r-real-ip` in the server layer, like `custom-server.js`).
pub fn is_local_request(headers: &HeaderMap) -> bool {
    if headers.contains_key("x-9r-via-proxy") {
        return false;
    }
    let peer_is_loopback = match headers.get("x-9r-real-ip").and_then(|v| v.to_str().ok()) {
        Some(ip) => is_loopback_hostname(ip),
        None => true,
    };
    if !peer_is_loopback {
        return false;
    }
    if let Some(origin) = headers.get(http::header::ORIGIN).and_then(|v| v.to_str().ok()) {
        let host = origin
            .split_once("://")
            .map(|(_, rest)| rest)
            .unwrap_or(origin);
        let host = host.split('/').next().unwrap_or(host);
        return is_loopback_hostname(host);
    }
    true
}

/// What `/v1/**` requires: `settings.requireApiKey` and whether loopback is
/// exempt (`canAccessPublicLlmApi`, `dashboardGuard.js:162-167`).
#[derive(Debug, Clone, Copy)]
pub struct ApiKeyPolicy {
    pub require_api_key: bool,
    /// Loopback requests skip the key check when `require_api_key` is off.
    pub allow_local: bool,
}

impl Default for ApiKeyPolicy {
    fn default() -> Self {
        ApiKeyPolicy {
            require_api_key: true,
            allow_local: true,
        }
    }
}

/// Outcome of the `/v1/**` gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApiKeyDecision {
    /// A valid key was presented.
    AllowKey,
    /// Loopback request with `requireApiKey` off.
    AllowLocal,
    /// No credential was presented.
    MissingKey,
    /// A credential was presented but did not validate.
    InvalidKey,
}

impl ApiKeyDecision {
    pub fn is_allowed(&self) -> bool {
        matches!(self, ApiKeyDecision::AllowKey | ApiKeyDecision::AllowLocal)
    }
}

/// The `/v1/**` gate: valid key → allow; loopback with `requireApiKey` off →
/// allow; otherwise say exactly which half failed.
pub fn decide_api_key(
    db: &DbHandle,
    policy: &ApiKeyPolicy,
    headers: &HeaderMap,
    query: Option<&str>,
) -> Result<ApiKeyDecision, AuthError> {
    let key = extract_api_key(headers, query);
    if let Some(key) = &key {
        if validate_api_key(db, key)? {
            return Ok(ApiKeyDecision::AllowKey);
        }
    }
    if !policy.require_api_key && policy.allow_local && is_local_request(headers) {
        return Ok(ApiKeyDecision::AllowLocal);
    }
    Ok(match key {
        Some(_) => ApiKeyDecision::InvalidKey,
        None => ApiKeyDecision::MissingKey,
    })
}

/// Byte-wise comparison that does not exit early on the first mismatch.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use http::HeaderValue;

    #[test]
    fn permissive_when_require_login_false() {
        let p = AuthPolicy { require_login: false, allow_loopback: false };
        assert_eq!(decide(&p, false, false), Decision::Allow);
    }

    #[test]
    fn strict_mode_honors_token_and_loopback() {
        let p = AuthPolicy { require_login: true, allow_loopback: true };
        assert_eq!(decide(&p, true, false), Decision::Allow);
        assert_eq!(decide(&p, false, true), Decision::Allow);
        assert_eq!(decide(&p, false, false), Decision::Deny("unauthorized"));
    }

    /// Cross-checked against Node: `crypto.createHmac("sha256",
    /// "endpoint-proxy-api-key-secret").update(machineId + keyId).digest("hex").slice(0,8)`.
    #[test]
    fn key_crc_matches_upstream() {
        std::env::remove_var("API_KEY_SECRET");
        assert_eq!(key_crc("0123456789abcdef", "abc123"), "3b4c47b0");
        assert_eq!(key_crc("machine-1", "key-1"), "e0f2d6b0");
    }

    #[test]
    fn parses_both_key_formats() {
        std::env::remove_var("API_KEY_SECRET");
        let crc = key_crc("0123456789abcdef", "abc123");
        let key = format!("sk-0123456789abcdef-abc123-{crc}");
        let parsed = parse_api_key(&key).expect("new format");
        assert!(parsed.is_new_format);
        assert_eq!(parsed.machine_id.as_deref(), Some("0123456789abcdef"));
        assert_eq!(parsed.key_id, "abc123");

        // Upstream's `parseApiKey` treats *any* 4-part key as new-format, so a
        // 4-part fixture key with a non-hex last segment parses as `None`.
        // Only the 2-part legacy shape has no checksum to verify.
        assert!(parse_api_key("sk-nr-open-key").is_none());

        let legacy = parse_api_key("sk-abc12345").expect("legacy format");
        assert!(!legacy.is_new_format);
        assert_eq!(legacy.machine_id, None);
        assert_eq!(legacy.key_id, "abc12345");
    }

    #[test]
    fn generated_api_key_validates() {
        let (key, key_id, machine) = generate_api_key(Some("testmachineid"));
        assert_eq!(machine, "testmachineid");
        assert_eq!(key_id.len(), 6);
        assert!(claims_new_format(&key));
        let parsed = parse_api_key(&key).expect("should parse");
        assert!(parsed.is_new_format);
        assert_eq!(parsed.machine_id.as_deref(), Some("testmachineid"));
        assert_eq!(parsed.key_id, key_id);

        // Without machine_id
        let (key2, key_id2, machine2) = generate_api_key(None);
        assert_eq!(machine2.len(), 16);
        assert_eq!(key_id2.len(), 6);
        let parsed2 = parse_api_key(&key2).expect("should parse auto machine");
        assert_eq!(parsed2.machine_id.as_deref(), Some(machine2.as_str()));
    }

    #[test]
    fn rejects_malformed_and_bad_checksums() {
        assert!(parse_api_key("").is_none());
        assert!(parse_api_key("nope").is_none());
        assert!(parse_api_key("sk-").is_none());
        // Four parts but the checksum is wrong.
        assert!(parse_api_key("sk-0123456789abcdef-abc123-00000000").is_none());
        // Four parts, checksum not 8 chars.
        assert!(parse_api_key("sk-m-k-short").is_none());
        assert!(!verify_api_key_crc("sk-a-b-00000000"));
    }

    #[test]
    fn new_format_detection_is_shape_based() {
        // A claimed checksum must be 8 lowercase hex chars.
        assert!(claims_new_format("sk-0123456789abcdef-abc123-3b4c47b0"));
        assert!(!claims_new_format("sk-0123456789abcdef-abc123-3B4C47B0"));
        assert!(!claims_new_format("sk-0123456789abcdef-abc123-short"));
        // Fixture keys are not new-format: `nr-open-key` is not a checksum.
        assert!(!claims_new_format("sk-nr-open-key"));
        assert!(!claims_new_format("sk-nr-fixture-key"));
        assert!(!claims_new_format("sk-only"));
    }

    #[test]
    fn crc_verification_is_case_sensitive() {
        std::env::remove_var("API_KEY_SECRET");
        let crc = key_crc("0123456789abcdef", "abc123");
        let upper = format!("sk-0123456789abcdef-abc123-{}", crc.to_uppercase());
        assert!(parse_api_key(&upper).is_none());
    }

    #[test]
    fn extracts_every_credential_shape() {
        let mut headers = HeaderMap::new();
        headers.insert(http::header::AUTHORIZATION, HeaderValue::from_static("Bearer sk-a"));
        assert_eq!(extract_api_key(&headers, None).as_deref(), Some("sk-a"));

        let mut headers = HeaderMap::new();
        headers.insert("x-api-key", HeaderValue::from_static("sk-b"));
        assert_eq!(extract_api_key(&headers, None).as_deref(), Some("sk-b"));

        let mut headers = HeaderMap::new();
        headers.insert("x-goog-api-key", HeaderValue::from_static("sk-c"));
        assert_eq!(extract_api_key(&headers, None).as_deref(), Some("sk-c"));

        assert_eq!(
            extract_api_key(&HeaderMap::new(), Some("a=1&key=sk-d")).as_deref(),
            Some("sk-d")
        );
        assert_eq!(extract_api_key(&HeaderMap::new(), Some("a=1")), None);
        assert_eq!(extract_api_key(&HeaderMap::new(), None), None);
    }

    #[test]
    fn non_bearer_authorization_is_ignored() {
        let mut headers = HeaderMap::new();
        headers.insert(http::header::AUTHORIZATION, HeaderValue::from_static("Basic abc"));
        assert_eq!(extract_api_key(&headers, None), None);
    }

    #[test]
    fn loopback_hostnames() {
        assert!(is_loopback_hostname("localhost"));
        assert!(is_loopback_hostname("localhost:20128"));
        assert!(is_loopback_hostname("127.0.0.1"));
        assert!(is_loopback_hostname("127.0.0.1:8080"));
        assert!(is_loopback_hostname("[::1]:20128"));
        assert!(is_loopback_hostname("::ffff:127.0.0.1"));
        assert!(!is_loopback_hostname("example.com"));
        assert!(!is_loopback_hostname("10.0.0.5"));
        assert!(!is_loopback_hostname(""));
    }

    #[test]
    fn local_request_rules() {
        let empty = HeaderMap::new();
        assert!(is_local_request(&empty), "unstamped socket is local in M1");

        let mut proxied = HeaderMap::new();
        proxied.insert("x-9r-via-proxy", HeaderValue::from_static("1"));
        assert!(!is_local_request(&proxied));

        let mut remote = HeaderMap::new();
        remote.insert("x-9r-real-ip", HeaderValue::from_static("203.0.113.9"));
        assert!(!is_local_request(&remote));

        let mut loopback = HeaderMap::new();
        loopback.insert("x-9r-real-ip", HeaderValue::from_static("127.0.0.1"));
        assert!(is_local_request(&loopback));

        let mut cross_origin = HeaderMap::new();
        cross_origin.insert(http::header::ORIGIN, HeaderValue::from_static("https://evil.test"));
        assert!(!is_local_request(&cross_origin));

        let mut local_origin = HeaderMap::new();
        local_origin.insert(
            http::header::ORIGIN,
            HeaderValue::from_static("http://localhost:20128"),
        );
        assert!(is_local_request(&local_origin));
    }
}
