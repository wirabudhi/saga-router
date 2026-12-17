//! Provider catalog, embedded at compile time.
//!
//! Source of truth is `catalog/providers.json` + `catalog/aliases.json`, both
//! generated from the upstream registry (`open-sse/providers/registry/*.js`).
//! Embedding keeps startup allocation-free: the JSON is parsed once into a
//! `LazyLock` and every lookup afterwards is a hash hit (docs/07 §4 budget:
//! registry ≈1–3 MB resident).
//!
//! Only the fields M1 routes on are typed. Everything else in the catalog
//! (models, pricing, media config, OAuth endpoints) stays in the JSON for the
//! milestones that need it — parsing 146 providers' full surface here would
//! cost ~10 ms of startup for data no M1 code path reads.

use std::collections::HashMap;
use std::sync::LazyLock;

use serde::Deserialize;

use crate::wire::Format;

const PROVIDERS_JSON: &str = include_str!("../../../catalog/providers.json");
const ALIASES_JSON: &str = include_str!("../../../catalog/aliases.json");
const MODELS_JSON: &str = include_str!("../../../catalog/models.json");

/// Wire dialect an upstream provider speaks.
///
/// M1 can execute `OpenAi` and `Claude` only; every other dialect resolves (so
/// the error names the real provider) but fails at execution with
/// [`crate::CoreError::Unsupported`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderFormat {
    OpenAi,
    Claude,
    Other(String),
}

impl ProviderFormat {
    pub fn as_str(&self) -> &str {
        match self {
            ProviderFormat::OpenAi => "openai",
            ProviderFormat::Claude => "claude",
            ProviderFormat::Other(s) => s,
        }
    }

    /// Formats with a working executor in this milestone.
    pub fn client_format(&self) -> Option<Format> {
        match self {
            ProviderFormat::OpenAi => Some(Format::OpenAi),
            ProviderFormat::Claude => Some(Format::Claude),
            ProviderFormat::Other(_) => None,
        }
    }
}

/// One provider, reduced to routing-relevant fields.
#[derive(Debug, Clone)]
pub struct ProviderSpec {
    pub id: String,
    /// Prefix accepted in `prefix/model` (e.g. `kr` for kiro, `ds` for deepseek).
    pub prefix: String,
    pub aliases: Vec<String>,
    /// Full request URL from the registry, e.g.
    /// `https://api.openai.com/v1/chat/completions`.
    pub base_url: Option<String>,
    /// Path of `base_url` (`/v1/chat/completions`), reused when a connection
    /// overrides the host via `providerSpecificData.baseUrl`.
    pub endpoint_path: Option<String>,
    pub format: ProviderFormat,
    /// Provider streams even when the client asked for JSON (`transport.forceStream`).
    pub force_stream: bool,
    pub no_auth: bool,
    pub category: String,
    /// True when the catalog was synthesized for a user node
    /// (`openai-compatible-*` / `anthropic-compatible-*`).
    pub synthetic: bool,
}

impl ProviderSpec {
    /// URL to call, honoring a per-connection base override.
    ///
    /// Overrides are how a user points a provider at a gateway (and how the
    /// integration tests point `anthropic` at a mock upstream). The override
    /// may be a bare origin, an origin + `/v1`, or the full endpoint URL; all
    /// three produce the same final path.
    pub fn request_url(&self, base_override: Option<&str>) -> Option<String> {
        let endpoint_path = self.endpoint_path.as_deref();
        match (base_override.map(str::trim).filter(|s| !s.is_empty()), self.base_url.as_deref()) {
            (None, Some(base)) => Some(base.to_string()),
            (Some(base), _) => {
                let base = base.trim_end_matches('/');
                let Some(path) = endpoint_path else {
                    return Some(base.to_string());
                };
                if base.ends_with(path) {
                    return Some(base.to_string());
                }
                // `.../v1` + `/v1/messages` → `.../v1/messages`
                if let Some(parent) = path.rsplit_once('/').map(|(p, _)| p) {
                    if !parent.is_empty() && base.ends_with(parent) {
                        let last = path.rsplit('/').next().unwrap_or("");
                        return Some(format!("{base}/{last}"));
                    }
                }
                Some(format!("{base}{path}"))
            }
            (None, None) => None,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawTransport {
    #[serde(default)]
    base_url: Option<String>,
    #[serde(default)]
    format: Option<String>,
    #[serde(default)]
    force_stream: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawProvider {
    id: String,
    #[serde(default)]
    prefix: Option<String>,
    #[serde(default)]
    ui_alias: Option<String>,
    #[serde(default)]
    aliases: Option<Vec<String>>,
    #[serde(default)]
    base_url: Option<String>,
    #[serde(default)]
    transport: Option<RawTransport>,
    #[serde(default)]
    no_auth: Option<bool>,
    #[serde(default)]
    category: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawAliases {
    #[serde(default)]
    provider_alias_to_id: HashMap<String, String>,
}

/// Immutable catalog: provider list + alias → id map.
#[derive(Debug)]
pub struct Catalog {
    providers: Vec<ProviderSpec>,
    by_id: HashMap<String, usize>,
    alias_to_id: HashMap<String, String>,
}

impl Catalog {
    fn from_json(providers_json: &str, aliases_json: &str) -> Self {
        let raw: Vec<RawProvider> = serde_json::from_str(providers_json).unwrap_or_default();
        let aliases: RawAliases = serde_json::from_str(aliases_json).unwrap_or_default();

        let mut providers: Vec<ProviderSpec> = raw
            .into_iter()
            .map(|p| {
                let transport = p.transport.unwrap_or_default();
                let base_url = transport.base_url.clone().or(p.base_url.clone());
                let mut aliases_out = p.aliases.unwrap_or_default();
                if let Some(ui) = p.ui_alias {
                    if !aliases_out.contains(&ui) {
                        aliases_out.push(ui);
                    }
                }
                let format = provider_format(&p.id, transport.format.as_deref(), base_url.as_deref());
                let endpoint_path = base_url.as_deref().and_then(endpoint_path_of);
                ProviderSpec {
                    prefix: p.prefix.clone().unwrap_or_else(|| p.id.clone()),
                    aliases: aliases_out,
                    id: p.id,
                    base_url,
                    endpoint_path,
                    format,
                    force_stream: transport.force_stream.unwrap_or(false),
                    no_auth: p.no_auth.unwrap_or(false),
                    category: p.category.unwrap_or_default(),
                    synthetic: false,
                }
            })
            .collect();
        providers.sort_by(|a, b| a.id.cmp(&b.id));

        let by_id: HashMap<String, usize> = providers
            .iter()
            .enumerate()
            .map(|(i, p)| (p.id.clone(), i))
            .collect();

        // The generated map is the union of registry ids, `alias`, `aliases[]`
        // and the media-only aliases — i.e. exactly upstream `ALIAS_TO_PROVIDER_ID`.
        let alias_to_id = aliases.provider_alias_to_id;

        Catalog {
            providers,
            by_id,
            alias_to_id,
        }
    }

    pub fn provider(&self, id: &str) -> Option<&ProviderSpec> {
        self.by_id.get(id).map(|i| &self.providers[*i])
    }

    /// Resolve a provider prefix/alias to a catalog id. Unknown prefixes pass
    /// through unchanged (user nodes, future providers).
    pub fn resolve_provider_id(&self, prefix: &str) -> String {
        self.alias_to_id
            .get(prefix)
            .cloned()
            .unwrap_or_else(|| prefix.to_string())
    }

    pub fn providers(&self) -> &[ProviderSpec] {
        &self.providers
    }

    /// Build a spec for a user-defined compatible node.
    pub fn synthetic_compatible(&self, id: &str) -> Option<ProviderSpec> {
        let format = if id.starts_with("anthropic-compatible-") {
            ProviderFormat::Claude
        } else if id.starts_with("openai-compatible-") {
            ProviderFormat::OpenAi
        } else {
            return None;
        };
        let endpoint_path = if format == ProviderFormat::Claude {
            "/v1/messages"
        } else {
            "/v1/chat/completions"
        };
        Some(ProviderSpec {
            id: id.to_string(),
            prefix: id.to_string(),
            aliases: Vec::new(),
            base_url: None,
            endpoint_path: Some(endpoint_path.to_string()),
            format,
            force_stream: false,
            no_auth: false,
            category: "compatible".into(),
            synthetic: true,
        })
    }
}

/// Process-wide catalog. Parsed on first use, never mutated.
pub static CATALOG: LazyLock<Catalog> =
    LazyLock::new(|| Catalog::from_json(PROVIDERS_JSON, ALIASES_JSON));

/// `provider/model` → `maxOutput`, for the ~1.2 k catalogued models.
///
/// Only the ceiling is retained: the full models file is ~1 MB of pricing and
/// capability data that M1 never reads, and parsing it at startup would blow
/// the docs/07 §4 cold-start budget. A single pass extracts the two fields we
/// need into a compact map.
static MODEL_CEILINGS: LazyLock<HashMap<String, u32>> = LazyLock::new(|| {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct RawModel {
        full_model: String,
        #[serde(default)]
        max_output: Option<u32>,
    }
    let raw: Vec<RawModel> = serde_json::from_str(MODELS_JSON).unwrap_or_default();
    raw.into_iter()
        .filter_map(|m| m.max_output.filter(|v| *v > 0).map(|v| (m.full_model, v)))
        .collect()
});

/// Declared output ceiling for a `provider/model` pair, if catalogued.
pub fn model_max_output(provider: &str, model: &str) -> Option<u32> {
    MODEL_CEILINGS
        .get(&format!("{provider}/{model}"))
        .copied()
}

fn provider_format(id: &str, declared: Option<&str>, base_url: Option<&str>) -> ProviderFormat {
    if let Some(f) = declared {
        return match f {
            "openai" => ProviderFormat::OpenAi,
            "claude" => ProviderFormat::Claude,
            other => ProviderFormat::Other(other.to_string()),
        };
    }
    if id.starts_with("anthropic-compatible-") {
        return ProviderFormat::Claude;
    }
    if id.starts_with("openai-compatible-") {
        return ProviderFormat::OpenAi;
    }
    match base_url {
        Some(u) if u.ends_with("/messages") => ProviderFormat::Claude,
        Some(u) if u.ends_with("/chat/completions") => ProviderFormat::OpenAi,
        // `format` is omitted for most OpenAI-compatible gateways in the
        // registry; their transport is plain chat-completions JSON.
        _ => ProviderFormat::OpenAi,
    }
}

fn endpoint_path_of(url: &str) -> Option<String> {
    let after_scheme = url.split_once("://").map(|(_, rest)| rest)?;
    match after_scheme.find('/') {
        Some(idx) => Some(after_scheme[idx..].to_string()),
        None => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_parses_registry() {
        let c = &*CATALOG;
        assert!(
            c.providers().len() > 100,
            "expected the full registry, got {}",
            c.providers().len()
        );
        let openai = c.provider("openai").expect("openai provider");
        assert_eq!(openai.format, ProviderFormat::OpenAi);
        assert_eq!(openai.endpoint_path.as_deref(), Some("/v1/chat/completions"));
        assert!(openai.force_stream, "openai transport.forceStream = true");

        let anthropic = c.provider("anthropic").expect("anthropic provider");
        assert_eq!(anthropic.format, ProviderFormat::Claude);
        assert_eq!(
            anthropic.base_url.as_deref(),
            Some("https://api.anthropic.com/v1/messages")
        );
    }

    #[test]
    fn provider_aliases_resolve_to_ids() {
        let c = &*CATALOG;
        assert_eq!(c.resolve_provider_id("kr"), "kiro");
        assert_eq!(c.resolve_provider_id("ds"), "deepseek");
        assert_eq!(c.resolve_provider_id("cc"), "claude");
        assert_eq!(c.resolve_provider_id("openai"), "openai");
        // Unknown prefixes are preserved so user nodes still route.
        assert_eq!(c.resolve_provider_id("my-node"), "my-node");
    }

    #[test]
    fn request_url_joins_override_forms() {
        let c = &*CATALOG;
        let anthropic = c.provider("anthropic").unwrap();
        assert_eq!(
            anthropic.request_url(None).unwrap(),
            "https://api.anthropic.com/v1/messages"
        );
        assert_eq!(
            anthropic.request_url(Some("http://127.0.0.1:9")).unwrap(),
            "http://127.0.0.1:9/v1/messages"
        );
        assert_eq!(
            anthropic.request_url(Some("http://127.0.0.1:9/")).unwrap(),
            "http://127.0.0.1:9/v1/messages"
        );
        assert_eq!(
            anthropic.request_url(Some("http://127.0.0.1:9/v1")).unwrap(),
            "http://127.0.0.1:9/v1/messages"
        );
        assert_eq!(
            anthropic
                .request_url(Some("http://127.0.0.1:9/v1/messages"))
                .unwrap(),
            "http://127.0.0.1:9/v1/messages"
        );
    }

    #[test]
    fn model_ceilings_are_indexed() {
        // Catalogued models expose maxOutput; unknown pairs return None.
        assert_eq!(model_max_output("anthropic", "definitely-not-a-model"), None);
        let any = crate::catalog::MODEL_CEILINGS.values().next().copied();
        assert!(any.is_some(), "model catalog should yield at least one ceiling");
    }

    #[test]
    fn synthetic_compatible_nodes_get_a_format_and_path() {
        let c = &*CATALOG;
        let spec = c.synthetic_compatible("anthropic-compatible-abc").unwrap();
        assert_eq!(spec.format, ProviderFormat::Claude);
        assert_eq!(
            spec.request_url(Some("http://localhost:8080")).unwrap(),
            "http://localhost:8080/v1/messages"
        );
        assert!(c.synthetic_compatible("nope").is_none());
    }
}
