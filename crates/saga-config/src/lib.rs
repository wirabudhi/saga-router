//! `config.toml`: providers, accounts, combos and server settings.
//!
//! ```toml
//! [server]
//! host = "127.0.0.1"
//! port = 20128
//!
//! [[providers]]
//! id = "lyber"
//! base_url = "https://api.example.com/v1"
//! models = ["model-a", { id = "fast", upstream = "model-a-turbo" }]
//!
//!   [[providers.accounts]]
//!   name = "main"
//!   api_key_env = "LYBER_KEY"
//!
//! [[combos]]
//! name = "smart"
//! models = ["cbcn/glm-5.2", "lyber/model-a"]
//! strategy = "round-robin"   # default "fallback"
//! sticky_limit = 3           # round-robin: requests per model before moving on
//! ```
//!
//! Clients ask for `provider/model`, a combo name, or a bare model name
//! listed by one or more providers.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const DEFAULT_PORT: u16 = 20128;

/// Where Saga Router keeps its files.
#[derive(Debug, Clone)]
pub struct Paths {
    pub home: PathBuf,
    pub config: PathBuf,
    pub state: PathBuf,
}

impl Paths {
    /// `$SAGA_HOME`, else `~/.saga-router`. `config_override` replaces the
    /// config file path only.
    pub fn resolve(config_override: Option<PathBuf>) -> Paths {
        let home = std::env::var_os("SAGA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| user_home().join(".saga-router"));
        Paths::in_dir(home, config_override)
    }

    pub fn in_dir(home: PathBuf, config_override: Option<PathBuf>) -> Paths {
        Paths {
            config: config_override.unwrap_or_else(|| home.join("config.toml")),
            state: home.join("state.sqlite"),
            home,
        }
    }
}

fn user_home() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub server: ServerConfig,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub providers: Vec<Provider>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub combos: Vec<Combo>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ServerConfig {
    #[serde(default = "default_host")]
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
    /// Require a Saga API key on `/v1/*`. Can only be turned off when
    /// listening on a loopback address.
    #[serde(default = "yes")]
    pub require_api_key: bool,
    /// Tokio worker threads; default 2 keeps memory low.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_threads: Option<usize>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        ServerConfig { host: default_host(), port: default_port(), require_api_key: true, worker_threads: None }
    }
}

fn default_host() -> String {
    "127.0.0.1".into()
}
fn default_port() -> u16 {
    DEFAULT_PORT
}
fn yes() -> bool {
    true
}
fn is_true(b: &bool) -> bool {
    *b
}
fn is_zero(n: &i64) -> bool {
    *n == 0
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderKind {
    /// Any OpenAI-compatible `/chat/completions` endpoint.
    #[default]
    Openai,
    CodebuddyCn,
    CodebuddyIntl,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Strategy {
    /// Always start from the first healthy account (lowest `priority`).
    #[default]
    Priority,
    /// Spread requests across healthy accounts.
    RoundRobin,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Provider {
    pub id: String,
    #[serde(default, skip_serializing_if = "is_default_kind")]
    pub kind: ProviderKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// Other names clients may use as the prefix.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<Model>,
    #[serde(default, skip_serializing_if = "is_default_strategy")]
    pub strategy: Strategy,
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub enabled: bool,
    #[serde(default)]
    pub accounts: Vec<Account>,
}

fn is_default_kind(k: &ProviderKind) -> bool {
    *k == ProviderKind::Openai
}
fn is_default_strategy(s: &Strategy) -> bool {
    *s == Strategy::Priority
}

/// A model a provider serves: `"name"` or `{ id = "name", upstream = "real-name" }`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum Model {
    Name(String),
    Mapped { id: String, upstream: String },
}

impl Model {
    pub fn id(&self) -> &str {
        match self {
            Model::Name(n) => n,
            Model::Mapped { id, .. } => id,
        }
    }
    pub fn upstream(&self) -> &str {
        match self {
            Model::Name(n) => n,
            Model::Mapped { upstream, .. } => upstream,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Account {
    pub name: String,
    /// Bearer token sent upstream (API key or OAuth access token).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    /// Read the token from this environment variable instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    /// CodeBuddy only: OAuth refresh token. With it, the access token
    /// (`api_key`) is renewed automatically and the renewed tokens are kept
    /// in state.sqlite. Putting a new refresh token here (after signing in
    /// again) replaces the kept ones.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    /// When `api_key` expires (RFC 3339, e.g. `2026-12-31T00:00:00Z`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    /// Lower goes first.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub priority: i64,
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub enabled: bool,
}

impl Account {
    /// The token to send, if any.
    pub fn token(&self) -> Option<String> {
        if let Some(var) = &self.api_key_env {
            if let Ok(v) = std::env::var(var) {
                if !v.trim().is_empty() {
                    return Some(v.trim().to_string());
                }
            }
        }
        self.api_key.clone().filter(|k| !k.trim().is_empty())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Combo {
    pub name: String,
    /// Tried in order until one answers. An entry may carry a thinking level:
    /// `"cbcn/glm-5.2(high)"`.
    pub models: Vec<String>,
    #[serde(default, skip_serializing_if = "is_default_combo_strategy")]
    pub strategy: ComboStrategy,
    /// Round-robin only: requests sent to one model before moving to the next.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sticky_limit: Option<u32>,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ComboStrategy {
    /// Always start with the first model.
    #[default]
    Fallback,
    /// Start each request one model further along (still falls back).
    RoundRobin,
}

fn is_default_combo_strategy(s: &ComboStrategy) -> bool {
    *s == ComboStrategy::Fallback
}

/// `"glm-5.2(high)"` → `"glm-5.2"`: drop a trailing thinking level.
pub fn strip_thinking_suffix(model: &str) -> &str {
    let t = model.trim_end();
    match t.strip_suffix(')').and_then(|s| s.rfind('(').map(|i| (s, i))) {
        Some((s, i)) if !s[i + 1..].contains(['(', ')']) && !s[i + 1..].trim().is_empty() => s[..i].trim_end(),
        _ => model,
    }
}

/// One place a request can go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// Index into `Config::providers`.
    pub provider: usize,
    pub upstream_model: String,
    /// `provider/model` as clients see it.
    pub display: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError(pub String);

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for ConfigError {}

fn err<T>(msg: impl Into<String>) -> Result<T, ConfigError> {
    Err(ConfigError(msg.into()))
}

impl Config {
    pub fn load(path: &Path) -> Result<Config, ConfigError> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| ConfigError(format!("cannot read {}: {e}", path.display())))?;
        Config::parse(&text).map_err(|e| ConfigError(format!("{}: {}", path.display(), e.0)))
    }

    pub fn parse(text: &str) -> Result<Config, ConfigError> {
        let cfg: Config = toml::from_str(text).map_err(|e| ConfigError(e.to_string()))?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn to_toml(&self) -> String {
        toml::to_string_pretty(self).expect("config serializes")
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        let mut names = HashSet::new();
        for p in &self.providers {
            if !valid_name(&p.id) {
                return err(format!("provider id {:?}: use letters, digits, '-', '_' or '.'", p.id));
            }
            for name in std::iter::once(&p.id).chain(&p.aliases) {
                if !valid_name(name) {
                    return err(format!("provider {:?}: bad alias {name:?}", p.id));
                }
                if !names.insert(name.as_str()) {
                    return err(format!("provider name {name:?} is used twice"));
                }
            }
            if p.kind == ProviderKind::Openai && p.base_url.as_deref().is_none_or(|u| u.trim().is_empty()) {
                return err(format!("provider {:?}: openai providers need base_url", p.id));
            }
            if let Some(url) = &p.base_url {
                if !(url.starts_with("http://") || url.starts_with("https://")) {
                    return err(format!("provider {:?}: base_url must start with http:// or https://", p.id));
                }
            }
            let mut models = HashSet::new();
            for m in &p.models {
                if m.id().is_empty() || m.upstream().is_empty() {
                    return err(format!("provider {:?}: empty model name", p.id));
                }
                if !models.insert(m.id()) {
                    return err(format!("provider {:?}: model {:?} listed twice", p.id, m.id()));
                }
            }
            let mut accounts = HashSet::new();
            for a in &p.accounts {
                if a.name.trim().is_empty() {
                    return err(format!("provider {:?}: account without a name", p.id));
                }
                if !accounts.insert(a.name.as_str()) {
                    return err(format!("provider {:?}: account {:?} listed twice", p.id, a.name));
                }
                if a.refresh_token.is_some() && p.kind == ProviderKind::Openai {
                    return err(format!(
                        "provider {:?} account {:?}: refresh_token is only supported for CodeBuddy",
                        p.id, a.name
                    ));
                }
            }
        }
        for c in &self.combos {
            if c.name.is_empty() || c.name.contains('/') {
                return err(format!("combo {:?}: name must be non-empty and contain no '/'", c.name));
            }
            if !names.insert(c.name.as_str()) {
                return err(format!("combo {:?} clashes with another provider or combo name", c.name));
            }
            if c.models.is_empty() {
                return err(format!("combo {:?} has no models", c.name));
            }
            if c.sticky_limit == Some(0) {
                return err(format!("combo {:?}: sticky_limit must be at least 1", c.name));
            }
            for m in c.models.iter().map(|m| strip_thinking_suffix(m)) {
                if self.combos.iter().any(|o| o.name == m) {
                    return err(format!("combo {:?}: combos cannot contain combos ({m:?})", c.name));
                }
                if self.resolve_model(m).is_empty() {
                    return err(format!("combo {:?}: no provider serves {m:?}", c.name));
                }
            }
        }
        if !self.server.require_api_key && !is_loopback_host(&self.server.host) {
            return err("require_api_key = false is only allowed when host is a loopback address");
        }
        Ok(())
    }

    fn provider_index(&self, name: &str) -> Option<usize> {
        self.providers
            .iter()
            .position(|p| p.id == name || p.aliases.iter().any(|a| a == name))
    }

    /// Targets for one model name (not a combo), in fallback order.
    fn resolve_model(&self, model: &str) -> Vec<Target> {
        if let Some((prefix, rest)) = model.split_once('/') {
            if let Some(i) = self.provider_index(prefix).filter(|_| !rest.is_empty()) {
                let p = &self.providers[i];
                let upstream = p
                    .models
                    .iter()
                    .find(|m| m.id() == rest)
                    .map(|m| m.upstream().to_string())
                    .unwrap_or_else(|| rest.to_string());
                return vec![Target { provider: i, upstream_model: upstream, display: format!("{}/{rest}", p.id) }];
            }
        }
        self.providers
            .iter()
            .enumerate()
            .filter_map(|(i, p)| {
                p.models.iter().find(|m| m.id() == model).map(|m| Target {
                    provider: i,
                    upstream_model: m.upstream().to_string(),
                    display: format!("{}/{}", p.id, m.id()),
                })
            })
            .collect()
    }

    /// The combo with this name, and its index.
    pub fn combo(&self, name: &str) -> Option<(usize, &Combo)> {
        self.combos.iter().enumerate().find(|(_, c)| c.name == name.trim())
    }

    /// Targets for one model name or combo entry (no combos), skipping
    /// disabled providers.
    pub fn resolve_entry(&self, model: &str) -> Vec<Target> {
        let mut t = self.resolve_model(model.trim());
        t.retain(|t| self.providers[t.provider].enabled);
        t
    }

    /// Resolve what a client asked for into targets, in fallback order.
    /// Disabled providers are skipped.
    pub fn resolve(&self, requested: &str) -> Vec<Target> {
        let requested = requested.trim();
        let targets = match self.combos.iter().find(|c| c.name == requested) {
            Some(combo) => combo.models.iter().flat_map(|m| self.resolve_model(m)).collect(),
            None => self.resolve_model(requested),
        };
        targets.into_iter().filter(|t| self.providers[t.provider].enabled).collect()
    }

    /// Model ids for `GET /v1/models`: `(id, owned_by)`.
    pub fn listed_models(&self) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = self
            .providers
            .iter()
            .filter(|p| p.enabled)
            .flat_map(|p| p.models.iter().map(move |m| (format!("{}/{}", p.id, m.id()), p.id.clone())))
            .collect();
        out.extend(self.combos.iter().map(|c| (c.name.clone(), "combo".to_string())));
        out
    }

    /// Accounts of a provider eligible for traffic, lowest priority first.
    pub fn active_accounts(&self, provider: usize) -> Vec<&Account> {
        let mut accounts: Vec<&Account> =
            self.providers[provider].accounts.iter().filter(|a| a.enabled).collect();
        accounts.sort_by_key(|a| a.priority);
        accounts
    }
}

fn valid_name(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// `127.0.0.1`, `::1`, `localhost` and the rest of 127.0.0.0/8.
pub fn is_loopback_host(host: &str) -> bool {
    let h = host.trim().trim_start_matches('[').trim_end_matches(']');
    h.eq_ignore_ascii_case("localhost")
        || h.parse::<std::net::IpAddr>().map(|ip| ip.is_loopback()).unwrap_or(false)
}

/// Starter config written by `saga-router init`.
pub const EXAMPLE: &str = r#"# Saga Router config. Docs: README.md
# Model names for clients: "<provider>/<model>", a combo name, or a bare
# model name that one or more providers list.

[server]
host = "127.0.0.1"     # "0.0.0.0" to accept remote clients (API key required)
port = 20128
require_api_key = true # create one with: saga-router keys create <name>

# Any OpenAI-compatible endpoint.
# [[providers]]
# id = "lyber"
# base_url = "https://api.example.com/v1"
# models = ["model-a", { id = "fast", upstream = "model-a-turbo" }]
#
#   [[providers.accounts]]
#   name = "main"
#   api_key_env = "LYBER_API_KEY"   # or: api_key = "..."

# CodeBuddy (kind = "codebuddy-cn" or "codebuddy-intl"); base_url is optional.
# [[providers]]
# id = "cbcn"
# kind = "codebuddy-cn"
# models = ["glm-5.2"]
#
#   [[providers.accounts]]
#   name = "account-1"
#   api_key = "<access token>"
#   refresh_token = "<refresh token>"   # renews the access token automatically
#   expires_at = "2026-12-31T00:00:00Z"

# [[combos]]
# name = "smart"
# models = ["cbcn/glm-5.2", "lyber/model-a"]   # an entry may add a level: "cbcn/glm-5.2(high)"
# strategy = "fallback"        # or "round-robin" (start one model further each request)
# sticky_limit = 1             # round-robin: requests per model before moving on
"#;

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
[[providers]]
id = "lyber"
base_url = "https://lyber.example/v1"
models = ["m1", { id = "fast", upstream = "m1-turbo" }, "shared"]
strategy = "round-robin"
  [[providers.accounts]]
  name = "b"
  api_key = "kb"
  priority = 2
  [[providers.accounts]]
  name = "a"
  api_key = "ka"
  priority = 1
  [[providers.accounts]]
  name = "off"
  api_key = "x"
  enabled = false

[[providers]]
id = "cbcn"
kind = "codebuddy-cn"
aliases = ["codebuddy-cn"]
models = ["glm-5.2", "shared"]
  [[providers.accounts]]
  name = "acc"
  api_key = "t"

[[combos]]
name = "smart"
models = ["cbcn/glm-5.2", "lyber/fast"]
"#;

    #[test]
    fn defaults() {
        let c = Config::parse("").unwrap();
        assert_eq!(c.server.host, "127.0.0.1");
        assert_eq!(c.server.port, DEFAULT_PORT);
        assert!(c.server.require_api_key);
        Config::parse(EXAMPLE).unwrap();
    }

    #[test]
    fn resolves_prefixed_aliases_mapped_and_passthrough() {
        let c = Config::parse(SAMPLE).unwrap();
        let t = c.resolve("lyber/fast");
        assert_eq!((t[0].provider, t[0].upstream_model.as_str()), (0, "m1-turbo"));
        let t = c.resolve("codebuddy-cn/glm-5.2");
        assert_eq!((t[0].provider, t[0].display.as_str()), (1, "cbcn/glm-5.2"));
        let t = c.resolve("lyber/not-listed");
        assert_eq!(t[0].upstream_model, "not-listed");
        assert!(c.resolve("nope/x").is_empty());
        assert!(c.resolve("").is_empty());
    }

    #[test]
    fn bare_models_fan_out_and_model_ids_may_contain_slashes() {
        let c = Config::parse(SAMPLE).unwrap();
        let t: Vec<_> = c.resolve("shared").into_iter().map(|t| t.provider).collect();
        assert_eq!(t, vec![0, 1]);
        let c = Config::parse(
            "[[providers]]\nid='p'\nbase_url='http://x'\nmodels=['meta/llama']\n",
        )
        .unwrap();
        assert_eq!(c.resolve("meta/llama")[0].upstream_model, "meta/llama");
        assert_eq!(c.resolve("p/meta/llama")[0].upstream_model, "meta/llama");
    }

    #[test]
    fn combos_expand_in_order() {
        let c = Config::parse(SAMPLE).unwrap();
        let t: Vec<_> = c.resolve("smart").into_iter().map(|t| t.display).collect();
        assert_eq!(t, vec!["cbcn/glm-5.2", "lyber/fast"]);
    }

    #[test]
    fn combo_options() {
        let c = Config::parse(&format!("{SAMPLE}\n[[combos]]\nname='rr'\nmodels=['m1(high)', 'cbcn/glm-5.2']\nstrategy='round-robin'\nsticky_limit=2\n")).unwrap();
        let (i, combo) = c.combo("rr").unwrap();
        assert_eq!((i, combo.strategy, combo.sticky_limit), (1, ComboStrategy::RoundRobin, Some(2)));
        assert_eq!(c.combo("smart").unwrap().1.strategy, ComboStrategy::Fallback);
        assert!(Config::parse(&format!("{SAMPLE}\n[[combos]]\nname='z'\nmodels=['m1']\nsticky_limit=0\n")).is_err());
        assert_eq!(strip_thinking_suffix("a/b(high)"), "a/b");
        assert_eq!(strip_thinking_suffix("a/b"), "a/b");
        assert_eq!(strip_thinking_suffix("a(b)c"), "a(b)c");
    }

    #[test]
    fn accounts_sorted_and_filtered() {
        let c = Config::parse(SAMPLE).unwrap();
        let names: Vec<_> = c.active_accounts(0).iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, vec!["a", "b"]);
    }

    #[test]
    fn listed_models() {
        let c = Config::parse(SAMPLE).unwrap();
        let ids: Vec<_> = c.listed_models().into_iter().map(|(id, _)| id).collect();
        assert!(ids.contains(&"lyber/fast".to_string()));
        assert!(ids.contains(&"cbcn/glm-5.2".to_string()));
        assert!(ids.contains(&"smart".to_string()));
    }

    #[test]
    fn rejects_bad_configs() {
        for (bad, why) in [
            ("[[providers]]\nid='p'\n", "openai needs base_url"),
            ("[[providers]]\nid='p'\nbase_url='ftp://x'\n", "scheme"),
            ("[[providers]]\nid='a b'\nbase_url='http://x'\n", "id chars"),
            ("[[providers]]\nid='p'\nbase_url='http://x'\n[[providers]]\nid='p'\nbase_url='http://y'\n", "dup id"),
            ("[[combos]]\nname='c'\nmodels=['nope/x']\n", "unknown target"),
            ("[server]\nhost='0.0.0.0'\nrequire_api_key=false\n", "open remote"),
            ("[server]\nport=1\nbogus=1\n", "unknown field"),
            ("[[providers]]\nid='p'\nbase_url='http://x'\n[[providers.accounts]]\nname='a'\nrefresh_token='r'\n", "refresh on openai"),
        ] {
            assert!(Config::parse(bad).is_err(), "{why}");
        }
        assert!(Config::parse("[server]\nhost='::1'\nrequire_api_key=false\n").is_ok());
    }

    #[test]
    fn env_token_wins_over_inline() {
        let a = Account {
            name: "x".into(),
            api_key: Some("inline".into()),
            api_key_env: Some("SAGA_TEST_TOKEN_THAT_IS_UNSET".into()),
            refresh_token: None,
            expires_at: None,
            priority: 0,
            enabled: true,
        };
        assert_eq!(a.token().as_deref(), Some("inline"));
    }

    #[test]
    fn round_trips_through_toml() {
        let c = Config::parse(SAMPLE).unwrap();
        assert_eq!(Config::parse(&c.to_toml()).unwrap(), c);
    }
}
