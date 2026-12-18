//! Web dashboard at `/admin`: server-rendered HTML, no JavaScript.
//!
//! Who may use it:
//! - A dashboard password is set (`saga-router dashboard-password`): sign in
//!   with it; sessions are cookies (HttpOnly, SameSite=Strict).
//! - No password and the server listens on loopback: open, but only to
//!   requests whose `Host` is localhost (stops DNS rebinding).
//! - No password and the server listens on the network: switched off.
//!
//! Every state-changing request must come from a page of this dashboard
//! (`Origin`, else `Referer`, matches `Host`). Tokens and API keys are
//! write-only here: pages never print them back.

mod pages;
mod quota;
mod ui;

use std::collections::HashMap;
use std::sync::Mutex;

use axum::extract::{Form, Path, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::Router;
use serde::Deserialize;

use saga_config::{Account, Combo, ComboStrategy, Config, Model, Provider, ProviderKind, Strategy};
use saga_core::time::now_ms;

use crate::Shared;

/// `settings` key holding the argon2 hash of the dashboard password.
pub const PASSWORD_SETTING: &str = "dashboard_password";
const COOKIE: &str = "saga_admin";
const SESSION_MS: i64 = 12 * 3600 * 1000;

/// Signed-in sessions and the lock that serializes config edits.
#[derive(Default)]
pub struct Dashboard {
    sessions: Mutex<HashMap<String, i64>>,
    edit: tokio::sync::Mutex<()>,
    /// Last quota snapshot (credit packs per CodeBuddy account).
    quota: tokio::sync::Mutex<Option<quota::Snapshot>>,
}

/// What a page needs to know about the request.
#[derive(Clone)]
pub struct Ctx {
    /// `Host` header, for showing the endpoint URL.
    pub host: String,
    /// Signed in with a password (show "Sign out").
    pub login: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    Password,
    LocalOnly,
    Off,
}

fn access(state: &Shared) -> Access {
    match state.store.get_setting(PASSWORD_SETTING) {
        Ok(Some(_)) => Access::Password,
        Ok(None) if listens_on_loopback(&state.config().server.host) => Access::LocalOnly,
        Ok(None) => Access::Off,
        Err(e) => {
            tracing::error!(error = %e, "reading dashboard settings failed");
            Access::Off
        }
    }
}

fn listens_on_loopback(host: &str) -> bool {
    let h = host.trim_start_matches('[').trim_end_matches(']');
    h.eq_ignore_ascii_case("localhost") || h.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// Host name part of a `Host` header value.
fn host_name(host: &str) -> &str {
    if let Some(rest) = host.strip_prefix('[') {
        return rest.split(']').next().unwrap_or("");
    }
    host.rsplit_once(':').map_or(host, |(h, _)| h)
}

fn is_local_host_header(host: &str) -> bool {
    let h = host_name(host);
    h.eq_ignore_ascii_case("localhost") || h == "127.0.0.1" || h == "::1"
}

/// The request came from a page served under this same `Host`.
fn same_origin(headers: &HeaderMap, host: &str) -> bool {
    let matches = |v: &str| {
        let rest = v.strip_prefix("http://").or_else(|| v.strip_prefix("https://"));
        rest.is_some_and(|r| r == host || r.starts_with(&format!("{host}/")))
    };
    if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        return origin != "null" && matches(origin);
    }
    headers.get(header::REFERER).and_then(|v| v.to_str().ok()).is_some_and(matches)
}

fn session_cookie(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == COOKIE)
        .map(|(_, v)| v.to_string())
}

impl Dashboard {
    fn valid(&self, token: &str, now: i64) -> bool {
        let mut map = self.sessions.lock().unwrap_or_else(|p| p.into_inner());
        map.retain(|_, until| *until > now);
        map.contains_key(token)
    }

    fn open_session(&self, now: i64) -> Option<String> {
        let mut bytes = [0u8; 32];
        getrandom::getrandom(&mut bytes).ok()?;
        let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        self.sessions.lock().unwrap_or_else(|p| p.into_inner()).insert(token.clone(), now + SESSION_MS);
        Some(token)
    }

    fn close_session(&self, token: &str) {
        self.sessions.lock().unwrap_or_else(|p| p.into_inner()).remove(token);
    }
}

/// Hash a new dashboard password (argon2id, random salt).
pub fn hash_password(password: &str) -> Result<String, String> {
    use argon2::password_hash::{PasswordHasher, SaltString};
    let mut bytes = [0u8; 16];
    getrandom::getrandom(&mut bytes).map_err(|e| e.to_string())?;
    let salt = SaltString::encode_b64(&bytes).map_err(|e| e.to_string())?;
    argon2::Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| e.to_string())
}

fn verify_password(password: &str, hash: &str) -> bool {
    use argon2::password_hash::{PasswordHash, PasswordVerifier};
    PasswordHash::new(hash).is_ok_and(|h| argon2::Argon2::default().verify_password(password.as_bytes(), &h).is_ok())
}

pub fn routes(state: Shared) -> Router<Shared> {
    Router::new()
        .route("/", get(|| async { Redirect::to("/admin") }))
        .route("/admin", get(pages::overview))
        .route("/admin/", get(|| async { Redirect::to("/admin") }))
        .route("/admin/assets/app.css", get(css))
        .route("/admin/login", get(login_page).post(login))
        .route("/admin/logout", post(logout))
        .route("/admin/keys", get(pages::keys).post(create_key))
        .route("/admin/keys/{id}/revoke", post(revoke_key))
        .route("/admin/providers", get(pages::providers).post(create_provider))
        .route("/admin/providers/{id}", get(pages::provider).post(update_provider))
        .route("/admin/providers/{id}/delete", post(delete_provider))
        .route("/admin/providers/{id}/accounts", post(create_account))
        .route("/admin/providers/{id}/accounts/{name}", post(update_account))
        .route("/admin/providers/{id}/accounts/{name}/delete", post(delete_account))
        .route("/admin/providers/{id}/accounts/{name}/reset", post(reset_account))
        .route("/admin/combos", get(pages::combos).post(save_combo))
        .route("/admin/combos/{name}/delete", post(delete_combo))
        .route("/admin/usage", get(pages::usage))
        .route("/admin/quota", get(quota::page))
        .route("/admin/quota/refresh", post(quota::refresh))
        .route_layer(middleware::from_fn_with_state(state, guard))
}

async fn guard(State(state): State<Shared>, mut req: Request, next: Next) -> Response {
    let headers = req.headers();
    let host = headers.get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    let mode = access(&state);
    let path = req.uri().path().to_string();

    if mode == Access::Off {
        return secure(off_page().into_response());
    }
    if mode == Access::LocalOnly && !is_local_host_header(&host) {
        return secure((StatusCode::FORBIDDEN, "dashboard: open to localhost only").into_response());
    }
    if !matches!(*req.method(), Method::GET | Method::HEAD) && !same_origin(headers, &host) {
        return secure((StatusCode::FORBIDDEN, "dashboard: cross-site request refused").into_response());
    }
    if mode == Access::Password && path != "/admin/login" && path != "/admin/assets/app.css" {
        let ok = session_cookie(headers).is_some_and(|t| state.dashboard.valid(&t, now_ms()));
        if !ok {
            return secure(Redirect::to("/admin/login").into_response());
        }
    }
    req.extensions_mut().insert(Ctx { host, login: mode == Access::Password });
    secure(next.run(req).await)
}

/// Headers every dashboard response carries.
fn secure(mut resp: Response) -> Response {
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'none'; style-src 'self'; img-src 'self' data:; form-action 'self'; frame-ancestors 'none'; base-uri 'none'",
        ),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("same-origin"));
    if !h.contains_key(header::CACHE_CONTROL) {
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    resp
}

fn off_page() -> Response {
    let body = maud::html! {
        div.card {
            h2 { "Dashboard is off" }
            p.sub { "Saga Router listens on the network, so the dashboard needs a password first. On the server, run:" }
            code.codebox { "saga-router dashboard-password" }
            p.small.muted { "No restart needed: reload this page afterwards." }
        }
    };
    (StatusCode::FORBIDDEN, ui::bare("Dashboard is off", body)).into_response()
}

async fn css() -> Response {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8"), (header::CACHE_CONTROL, "max-age=3600")],
        ui::CSS,
    )
        .into_response()
}

// ── Sign in ─────────────────────────────────────────────────────────────────

async fn login_page(State(state): State<Shared>) -> Response {
    if access(&state) != Access::Password {
        return Redirect::to("/admin").into_response();
    }
    pages::login(None).into_response()
}

#[derive(Deserialize)]
struct LoginForm {
    password: String,
}

async fn login(State(state): State<Shared>, Form(f): Form<LoginForm>) -> Response {
    let Ok(Some(hash)) = state.store.get_setting(PASSWORD_SETTING) else {
        return Redirect::to("/admin").into_response();
    };
    let ok = tokio::task::spawn_blocking(move || verify_password(&f.password, &hash)).await.unwrap_or(false);
    if !ok {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        tracing::warn!("dashboard sign-in failed");
        return (StatusCode::UNAUTHORIZED, pages::login(Some("Wrong password."))).into_response();
    }
    let Some(token) = state.dashboard.open_session(now_ms()) else {
        return (StatusCode::INTERNAL_SERVER_ERROR, "no randomness").into_response();
    };
    let cookie = format!("{COOKIE}={token}; Path=/admin; HttpOnly; SameSite=Strict; Max-Age={}", SESSION_MS / 1000);
    let mut resp = Redirect::to("/admin").into_response();
    if let Ok(v) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, v);
    }
    resp
}

async fn logout(State(state): State<Shared>, headers: HeaderMap) -> Response {
    if let Some(t) = session_cookie(&headers) {
        state.dashboard.close_session(&t);
    }
    let mut resp = Redirect::to("/admin/login").into_response();
    resp.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_static("saga_admin=; Path=/admin; HttpOnly; SameSite=Strict; Max-Age=0"),
    );
    resp
}

// ── Flash messages ──────────────────────────────────────────────────────────

#[derive(Deserialize, Default)]
pub struct FlashQuery {
    ok: Option<String>,
    err: Option<String>,
}

impl FlashQuery {
    fn flash(self) -> Option<ui::Flash> {
        match (self.ok, self.err) {
            (_, Some(e)) => Some(ui::Flash::Bad(e)),
            (Some(o), None) => Some(ui::Flash::Ok(o)),
            _ => None,
        }
    }
}

fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn back(path: &str, ok: Result<String, String>) -> Response {
    let (k, v) = match ok {
        Ok(m) => ("ok", m),
        Err(m) => ("err", m),
    };
    Redirect::to(&format!("{path}?{k}={}", encode(&v))).into_response()
}

// ── Config edits ────────────────────────────────────────────────────────────

/// Load the file config, change it, save and switch to it. One edit at a time.
async fn edit(state: &Shared, f: impl FnOnce(&mut Config) -> Result<String, String>) -> Result<String, String> {
    let _one = state.dashboard.edit.lock().await;
    let mut cfg = state.file_config().map_err(|e| e.to_string())?;
    let msg = f(&mut cfg)?;
    state.save_config(cfg).map_err(|e| e.to_string())?;
    tracing::info!("dashboard: {msg}");
    Ok(msg)
}

fn find_provider<'a>(cfg: &'a mut Config, id: &str) -> Result<&'a mut Provider, String> {
    cfg.providers.iter_mut().find(|p| p.id == id).ok_or_else(|| format!("No provider {id:?}."))
}

fn on(v: &Option<String>) -> bool {
    v.as_deref().is_some_and(|s| !s.is_empty())
}

fn opt(v: &str) -> Option<String> {
    let t = v.trim();
    (!t.is_empty()).then(|| t.to_string())
}

/// Textarea lines: `name` or `name = upstream-name`.
fn parse_models(text: &str) -> Vec<Model> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| match l.split_once('=') {
            Some((id, up)) if !up.trim().is_empty() && id.trim() != up.trim() => {
                Model::Mapped { id: id.trim().to_string(), upstream: up.trim().to_string() }
            }
            Some((id, _)) => Model::Name(id.trim().to_string()),
            None => Model::Name(l.to_string()),
        })
        .collect()
}

fn parse_list(text: &str) -> Vec<String> {
    text.split([',', '\n']).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect()
}

fn parse_kind(s: &str) -> ProviderKind {
    match s {
        "codebuddy-cn" => ProviderKind::CodebuddyCn,
        "codebuddy-intl" => ProviderKind::CodebuddyIntl,
        _ => ProviderKind::Openai,
    }
}

// ── API keys ────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct KeyForm {
    name: String,
}

async fn create_key(
    State(state): State<Shared>,
    axum::Extension(ctx): axum::Extension<Ctx>,
    Form(f): Form<KeyForm>,
) -> Response {
    let name = f.name.trim().to_string();
    if name.is_empty() || name.len() > 64 {
        return back("/admin/keys", Err("Give the key a name (up to 64 characters).".into()));
    }
    match state.store.create_key(&name, now_ms()) {
        // Answer the POST directly: the secret never goes in a URL.
        Ok((_, secret)) => pages::keys_page(&state, &ctx, None, Some((name, secret))).into_response(),
        Err(e) => back("/admin/keys", Err(format!("Could not create the key: {e}"))),
    }
}

async fn revoke_key(State(state): State<Shared>, Path(id): Path<String>) -> Response {
    let keys = state.store.list_keys().unwrap_or_default();
    let Some(k) = keys.iter().find(|k| k.id == id) else {
        return back("/admin/keys", Err("No such key.".into()));
    };
    match state.store.revoke_key(&k.id, now_ms()) {
        Ok(_) => back("/admin/keys", Ok(format!("Key {:?} revoked.", k.name))),
        Err(e) => back("/admin/keys", Err(e.to_string())),
    }
}

// ── Providers ───────────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct ProviderForm {
    #[serde(default)]
    id: String,
    kind: String,
    #[serde(default)]
    base_url: String,
    #[serde(default)]
    aliases: String,
    #[serde(default)]
    models: String,
    #[serde(default)]
    strategy: String,
    enabled: Option<String>,
}

impl ProviderForm {
    fn apply(&self, p: &mut Provider) {
        p.kind = parse_kind(&self.kind);
        p.base_url = opt(&self.base_url);
        p.aliases = parse_list(&self.aliases);
        p.models = parse_models(&self.models);
        p.strategy = if self.strategy == "round-robin" { Strategy::RoundRobin } else { Strategy::Priority };
        p.enabled = on(&self.enabled);
    }
}

async fn create_provider(State(state): State<Shared>, Form(f): Form<ProviderForm>) -> Response {
    let id = f.id.trim().to_string();
    let r = edit(&state, |cfg| {
        if cfg.providers.iter().any(|p| p.id == id) {
            return Err(format!("Provider {id:?} already exists."));
        }
        let mut p = Provider {
            id: id.clone(),
            kind: ProviderKind::Openai,
            base_url: None,
            aliases: vec![],
            models: vec![],
            strategy: Strategy::Priority,
            enabled: true,
            accounts: vec![],
        };
        f.apply(&mut p);
        cfg.providers.push(p);
        Ok(format!("Provider {id:?} added. Add an account to start using it."))
    })
    .await;
    match r {
        Ok(m) => back(&format!("/admin/providers/{}", encode(&id)), Ok(m)),
        Err(e) => back("/admin/providers", Err(e)),
    }
}

async fn update_provider(State(state): State<Shared>, Path(id): Path<String>, Form(f): Form<ProviderForm>) -> Response {
    let r = edit(&state, |cfg| {
        f.apply(find_provider(cfg, &id)?);
        Ok(format!("Provider {id:?} saved."))
    })
    .await;
    back(&format!("/admin/providers/{}", encode(&id)), r)
}

#[derive(Deserialize)]
struct ConfirmForm {
    confirm: Option<String>,
}

async fn delete_provider(State(state): State<Shared>, Path(id): Path<String>, Form(f): Form<ConfirmForm>) -> Response {
    if !on(&f.confirm) {
        return back(&format!("/admin/providers/{}", encode(&id)), Err("Tick the box to confirm the delete.".into()));
    }
    let r = edit(&state, |cfg| {
        let before = cfg.providers.len();
        cfg.providers.retain(|p| p.id != id);
        if cfg.providers.len() == before {
            return Err(format!("No provider {id:?}."));
        }
        Ok(format!("Provider {id:?} deleted."))
    })
    .await;
    match r {
        Ok(m) => back("/admin/providers", Ok(m)),
        Err(e) => back(&format!("/admin/providers/{}", encode(&id)), Err(e)),
    }
}

// ── Accounts ────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct AccountForm {
    #[serde(default)]
    name: String,
    /// Blank keeps the stored key.
    #[serde(default)]
    api_key: String,
    #[serde(default)]
    api_key_env: String,
    /// Blank keeps the stored refresh token.
    #[serde(default)]
    refresh_token: String,
    #[serde(default)]
    priority: String,
    enabled: Option<String>,
    clear_key: Option<String>,
}

impl AccountForm {
    fn apply(&self, a: &mut Account) -> Result<(), String> {
        if let Some(k) = opt(&self.api_key) {
            a.api_key = Some(k);
            a.expires_at = None;
        } else if on(&self.clear_key) {
            a.api_key = None;
            a.expires_at = None;
        }
        if let Some(r) = opt(&self.refresh_token) {
            a.refresh_token = Some(r);
        }
        a.api_key_env = opt(&self.api_key_env);
        a.priority = match self.priority.trim() {
            "" => 0,
            p => p.parse().map_err(|_| "Priority must be a whole number.".to_string())?,
        };
        a.enabled = on(&self.enabled);
        Ok(())
    }
}

async fn create_account(State(state): State<Shared>, Path(id): Path<String>, Form(f): Form<AccountForm>) -> Response {
    let name = f.name.trim().to_string();
    let r = edit(&state, |cfg| {
        if name.is_empty() {
            return Err("Give the account a name.".into());
        }
        let p = find_provider(cfg, &id)?;
        if p.accounts.iter().any(|a| a.name == name) {
            return Err(format!("Account {name:?} already exists."));
        }
        let mut a = Account {
            name: name.clone(),
            api_key: None,
            api_key_env: None,
            refresh_token: None,
            expires_at: None,
            priority: 0,
            enabled: true,
        };
        f.apply(&mut a)?;
        p.accounts.push(a);
        Ok(format!("Account {name:?} added."))
    })
    .await;
    back(&format!("/admin/providers/{}", encode(&id)), r)
}

async fn update_account(
    State(state): State<Shared>,
    Path((id, name)): Path<(String, String)>,
    Form(f): Form<AccountForm>,
) -> Response {
    let r = edit(&state, |cfg| {
        let p = find_provider(cfg, &id)?;
        let a = p.accounts.iter_mut().find(|a| a.name == name).ok_or_else(|| format!("No account {name:?}."))?;
        f.apply(a)?;
        Ok(format!("Account {name:?} saved."))
    })
    .await;
    back(&format!("/admin/providers/{}", encode(&id)), r)
}

async fn delete_account(
    State(state): State<Shared>,
    Path((id, name)): Path<(String, String)>,
    Form(f): Form<ConfirmForm>,
) -> Response {
    if !on(&f.confirm) {
        return back(&format!("/admin/providers/{}", encode(&id)), Err("Tick the box to confirm the delete.".into()));
    }
    let r = edit(&state, |cfg| {
        let p = find_provider(cfg, &id)?;
        let before = p.accounts.len();
        p.accounts.retain(|a| a.name != name);
        if p.accounts.len() == before {
            return Err(format!("No account {name:?}."));
        }
        Ok(format!("Account {name:?} deleted."))
    })
    .await;
    back(&format!("/admin/providers/{}", encode(&id)), r)
}

async fn reset_account(State(state): State<Shared>, Path((id, name)): Path<(String, String)>) -> Response {
    state.health.clear_account(&id, &name);
    let (p, a) = (id.clone(), name.clone());
    state.writer.submit("cooldown", move |s| s.clear_account_cooldowns(&p, &a).map(|_| ()));
    back(&format!("/admin/providers/{}", encode(&id)), Ok(format!("Cooldowns of {name:?} cleared.")))
}

// ── Combos ──────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct ComboForm {
    /// Set when editing: the combo's current name.
    #[serde(default)]
    original: String,
    name: String,
    models: String,
    #[serde(default)]
    strategy: String,
    #[serde(default)]
    sticky_limit: String,
}

async fn save_combo(State(state): State<Shared>, Form(f): Form<ComboForm>) -> Response {
    let name = f.name.trim().to_string();
    let r = edit(&state, |cfg| {
        if name.is_empty() {
            return Err("Give the combo a name.".into());
        }
        let models: Vec<String> =
            f.models.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect();
        if models.is_empty() {
            return Err("A combo needs at least one model.".into());
        }
        let sticky_limit = match f.sticky_limit.trim() {
            "" => None,
            s => Some(s.parse::<u32>().map_err(|_| "Sticky limit must be a whole number.".to_string())?),
        };
        let combo = Combo {
            name: name.clone(),
            models,
            strategy: if f.strategy == "round-robin" { ComboStrategy::RoundRobin } else { ComboStrategy::Fallback },
            sticky_limit,
        };
        let original = f.original.trim();
        if original.is_empty() {
            if cfg.combos.iter().any(|c| c.name == name) {
                return Err(format!("Combo {name:?} already exists."));
            }
            cfg.combos.push(combo);
            Ok(format!("Combo {name:?} added."))
        } else {
            if name != original && cfg.combos.iter().any(|c| c.name == name) {
                return Err(format!("Combo {name:?} already exists."));
            }
            let c = cfg.combos.iter_mut().find(|c| c.name == original).ok_or_else(|| format!("No combo {original:?}."))?;
            *c = combo;
            Ok(format!("Combo {name:?} saved."))
        }
    })
    .await;
    back("/admin/combos", r)
}

async fn delete_combo(State(state): State<Shared>, Path(name): Path<String>) -> Response {
    let r = edit(&state, |cfg| {
        let before = cfg.combos.len();
        cfg.combos.retain(|c| c.name != name);
        if cfg.combos.len() == before {
            return Err(format!("No combo {name:?}."));
        }
        Ok(format!("Combo {name:?} deleted."))
    })
    .await;
    back("/admin/combos", r)
}

#[derive(Deserialize, Default)]
pub struct UsageQuery {
    days: Option<i64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_and_origins() {
        assert!(is_local_host_header("localhost:20128"));
        assert!(is_local_host_header("127.0.0.1:20128"));
        assert!(is_local_host_header("[::1]:20128"));
        assert!(!is_local_host_header("evil.example:20128"));
        assert!(!is_local_host_header("localhost.evil.example"));
        let mut h = HeaderMap::new();
        assert!(!same_origin(&h, "localhost:1"), "no Origin or Referer");
        h.insert(header::ORIGIN, HeaderValue::from_static("http://localhost:1"));
        assert!(same_origin(&h, "localhost:1"));
        assert!(!same_origin(&h, "localhost:2"));
        h.insert(header::ORIGIN, HeaderValue::from_static("http://localhost:1.evil.example"));
        assert!(!same_origin(&h, "localhost:1"));
        let mut r = HeaderMap::new();
        r.insert(header::REFERER, HeaderValue::from_static("http://localhost:1/admin/keys"));
        assert!(same_origin(&r, "localhost:1"));
    }

    #[test]
    fn models_textarea() {
        let m = parse_models("a\n\n b = c \n# note\nd=d\n");
        assert_eq!(
            m,
            vec![
                Model::Name("a".into()),
                Model::Mapped { id: "b".into(), upstream: "c".into() },
                Model::Name("d".into())
            ]
        );
    }

    #[test]
    fn passwords() {
        let h = hash_password("correct horse").unwrap();
        assert!(verify_password("correct horse", &h));
        assert!(!verify_password("wrong", &h));
    }
}
