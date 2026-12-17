use serde::Deserialize;
use std::path::Path;

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read config file: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid config: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("invalid config: {0}")]
    Invalid(String),
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub server: ServerConfig,
    /// Keys clients (e.g. Oh My Pi) must send as `Authorization: Bearer <key>`.
    #[serde(default)]
    pub api_keys: Vec<String>,
    #[serde(default, rename = "provider")]
    pub providers: Vec<ProviderConfig>,
    #[serde(default, rename = "combo")]
    pub combos: Vec<ComboConfig>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerConfig {
    #[serde(default = "default_listen")]
    pub listen: String,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self { listen: default_listen() }
    }
}

fn default_listen() -> String {
    "127.0.0.1:20128".into()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderKind {
    /// Any OpenAI-compatible upstream (lyber, logits, river, ...).
    OpenaiCompatible,
    CodebuddyCn,
    CodebuddyIntl,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderConfig {
    /// Prefix clients use in model ids: `<id>/<model>`.
    pub id: String,
    pub kind: ProviderKind,
    /// Required for `openai-compatible`; CodeBuddy kinds have a built-in default.
    pub base_url: Option<String>,
    /// One entry per account; tried in order on failure.
    #[serde(default)]
    pub api_keys: Vec<String>,
    #[serde(default)]
    pub models: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComboConfig {
    pub name: String,
    /// Ordered `<provider>/<model>` fallback chain.
    pub models: Vec<String>,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        Self::parse(&std::fs::read_to_string(path)?)
    }

    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        let config: Config = toml::from_str(text)?;
        config.validate()?;
        Ok(config)
    }

    fn validate(&self) -> Result<(), ConfigError> {
        let mut seen = std::collections::HashSet::new();
        for p in &self.providers {
            if p.id.is_empty() || p.id.contains('/') {
                return Err(ConfigError::Invalid(format!("provider id {:?} must be non-empty and contain no '/'", p.id)));
            }
            if !seen.insert(p.id.as_str()) {
                return Err(ConfigError::Invalid(format!("duplicate provider id {:?}", p.id)));
            }
            if p.kind == ProviderKind::OpenaiCompatible && p.base_url.is_none() {
                return Err(ConfigError::Invalid(format!("provider {:?} needs base_url", p.id)));
            }
        }
        for c in &self.combos {
            if seen.contains(c.name.as_str()) {
                return Err(ConfigError::Invalid(format!("combo {:?} clashes with a provider id", c.name)));
            }
            if c.models.is_empty() {
                return Err(ConfigError::Invalid(format!("combo {:?} has no models", c.name)));
            }
        }
        Ok(())
    }

    pub fn provider(&self, id: &str) -> Option<&ProviderConfig> {
        self.providers.iter().find(|p| p.id == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
api_keys = ["sk-local"]

[[provider]]
id = "lyber"
kind = "openai-compatible"
base_url = "https://example.invalid/v1"
api_keys = ["k1", "k2"]
models = ["m1"]

[[provider]]
id = "cb"
kind = "codebuddy-intl"

[[combo]]
name = "main"
models = ["cb/glm-5.2", "lyber/m1"]
"#;

    #[test]
    fn parses_sample() {
        let c = Config::parse(SAMPLE).unwrap();
        assert_eq!(c.server.listen, "127.0.0.1:20128");
        assert_eq!(c.providers.len(), 2);
        assert_eq!(c.provider("lyber").unwrap().api_keys.len(), 2);
        assert_eq!(c.combos[0].models.len(), 2);
    }

    #[test]
    fn openai_compatible_requires_base_url() {
        let err = Config::parse("[[provider]]\nid = \"x\"\nkind = \"openai-compatible\"\n").unwrap_err();
        assert!(err.to_string().contains("base_url"));
    }

    #[test]
    fn rejects_duplicate_ids() {
        let text = "[[provider]]\nid=\"a\"\nkind=\"codebuddy-cn\"\n[[provider]]\nid=\"a\"\nkind=\"codebuddy-cn\"\n";
        assert!(Config::parse(text).is_err());
    }
}
