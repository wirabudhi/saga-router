//! Model string → `(provider, upstream_model)` resolution.
//!
//! Parity targets (docs/01 §3 step 6, docs/07 §5 rule 4):
//! - strip the Claude Code context marker (`claude-opus-5[1m]` → `claude-opus-5`)
//! - `provider/model` with provider alias resolution (`kr` → `kiro`)
//! - model aliases from the `modelAliases` KV scope (`{"gpt": "openai/gpt-5"}`)
//! - bare model inference by prefix (`claude-*` → anthropic, `gpt-*` → openai)
//! - combo names (no `/`, not an alias) resolve to `None` so the caller can
//!   route them through combo logic (M2) instead of guessing a provider
//!
//! Upstream source: `open-sse/services/model.js` (`parseModel`,
//! `getModelInfoCore`, `inferProviderFromModelName`) and
//! `open-sse/utils/modelMarkers.js`.

use std::collections::HashMap;

use crate::catalog::{Catalog, ProviderSpec, CATALOG};

/// Trailing `[1m]` marker Claude Code appends when 1M-context is toggled on.
const CONTEXT_MARKER: &str = "[1m]";

/// Built-in model alias table (upstream `BUILTIN_MODEL_ALIASES`).
const BUILTIN_MODEL_ALIASES: &[(&str, &str)] = &[("grok-build", "gcli/grok-build")];

/// Bare-model prefix → provider, first match wins (upstream
/// `MODEL_PREFIX_PROVIDERS`). Ordered: the specific `gpt-5/6` Codex slugs come
/// before the generic `gpt-` rule.
const MODEL_PREFIX_PROVIDERS: &[(&str, &str)] = &[
    ("codex-auto-review", "codex"),
    ("gpt-5.", "codex"),
    ("gpt-6-", "codex"),
    ("gpt-daybreak-", "codex"),
    ("gpt-reserve", "codex"),
    ("claude-", "anthropic"),
    ("us.anthropic.", "bedrock"),
    ("eu.anthropic.", "bedrock"),
    ("ap.anthropic.", "bedrock"),
    ("global.anthropic.", "bedrock"),
    ("us.meta.", "bedrock"),
    ("gemini-", "gemini"),
    ("gpt-", "openai"),
    ("o1", "openai"),
    ("o3", "openai"),
    ("o4", "openai"),
    ("deepseek-", "openrouter"),
];

/// A resolved routing decision.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedModel {
    /// Catalog id, e.g. `anthropic` (never an alias).
    pub provider: String,
    /// Model id as the upstream expects it (`claude-3-5-sonnet`), alias applied.
    pub model: String,
    /// Marker stripped from the client string, if any (`1m`).
    pub context_marker: Option<String>,
    /// The provider prefix the client actually wrote (`kr`), kept for logs and
    /// key-ACL checks that match on the literal string.
    pub requested_prefix: Option<String>,
    /// True when a `modelAliases` KV entry rewrote the target.
    pub via_alias: bool,
}

/// Outcome of resolving a model string that may not name a provider at all.
#[derive(Debug, Clone, PartialEq)]
pub enum ModelTarget {
    /// Fully resolved provider + model.
    Model(ResolvedModel),
    /// Bare name that is not a model alias — a combo name (M2 territory).
    Combo(String),
}

#[derive(Debug, Clone)]
pub struct ModelResolver {
    /// `modelAliases` KV scope, already JSON-decoded.
    aliases: HashMap<String, String>,
    catalog: &'static Catalog,
}

impl Default for ModelResolver {
    fn default() -> Self {
        Self::new(HashMap::new())
    }
}

impl ModelResolver {
    /// Build a resolver over the process-wide catalog.
    pub fn new(aliases: HashMap<String, String>) -> Self {
        ModelResolver {
            aliases,
            catalog: &CATALOG,
        }
    }

    /// Build a resolver over an explicit catalog (tests).
    pub fn with_catalog(aliases: HashMap<String, String>, catalog: &'static Catalog) -> Self {
        ModelResolver {
            aliases,
            catalog,
        }
    }

    pub fn aliases(&self) -> &HashMap<String, String> {
        &self.aliases
    }

    /// Resolve, or fail with the upstream-compatible "Invalid model format"
    /// message when nothing matches and the string is not combo-shaped.
    pub fn resolve(&self, raw: &str) -> Result<ResolvedModel, crate::CoreError> {
        match self.classify(raw)? {
            ModelTarget::Model(m) => Ok(m),
            ModelTarget::Combo(name) => Err(crate::CoreError::InvalidModel(format!(
                "Invalid model format: {name}"
            ))),
        }
    }

    /// Resolve without failing on combo names.
    pub fn classify(&self, raw: &str) -> Result<ModelTarget, crate::CoreError> {
        let (stripped, context_marker) = strip_context_marker(raw);
        let model_str = stripped.trim();
        if model_str.is_empty() {
            return Err(crate::CoreError::InvalidModel("Missing model".into()));
        }

        // 1. provider/model (or alias/model) — always wins over model aliases,
        //    matching upstream's `parseModel` ordering.
        if let Some((prefix, model)) = model_str.split_once('/') {
            if prefix.is_empty() || model.is_empty() {
                return Err(crate::CoreError::InvalidModel(format!(
                    "Invalid model format: {model_str}"
                )));
            }
            let provider = self.catalog.resolve_provider_id(prefix);
            return Ok(ModelTarget::Model(ResolvedModel {
                provider,
                model: model.to_string(),
                context_marker,
                requested_prefix: Some(prefix.to_string()),
                via_alias: false,
            }));
        }

        // 2. Model alias (KV `modelAliases`, then builtin table).
        if let Some(target) = self.lookup_model_alias(model_str) {
            let mut resolved = self.classify(&target)?;
            if let ModelTarget::Model(m) = &mut resolved {
                m.context_marker = context_marker;
                m.via_alias = true;
            }
            return Ok(resolved);
        }

        // 3. Bare model id → infer provider from its prefix. A bare name with
        //    no recognizable prefix is treated as a combo (upstream: combo
        //    lookup happens before `getModelInfo`).
        match infer_provider(model_str) {
            Some(provider) => Ok(ModelTarget::Model(ResolvedModel {
                provider,
                model: model_str.to_string(),
                context_marker,
                requested_prefix: None,
                via_alias: false,
            })),
            None => Ok(ModelTarget::Combo(model_str.to_string())),
        }
    }

    /// Spec for a resolved provider, synthesizing one for user nodes.
    pub fn provider_spec(&self, provider: &str) -> Result<ProviderSpec, crate::CoreError> {
        self.catalog
            .provider(provider)
            .cloned()
            .or_else(|| self.catalog.synthetic_compatible(provider))
            .ok_or_else(|| crate::CoreError::InvalidModel(format!("Unknown provider: {provider}")))
    }

    fn lookup_model_alias(&self, alias: &str) -> Option<String> {
        if let Some(v) = self.aliases.get(alias) {
            return Some(v.clone());
        }
        BUILTIN_MODEL_ALIASES
            .iter()
            .find(|(k, _)| *k == alias)
            .map(|(_, v)| (*v).to_string())
    }
}

/// Split the trailing `[1m]` marker off a model string.
///
/// Returns `(model, Some("1m"))` when present. Matching is case-insensitive on
/// the marker and only at the very end, exactly like upstream's
/// `/\[1m\]$/i`.
pub fn strip_context_marker(model: &str) -> (String, Option<String>) {
    let trimmed = model.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.ends_with(CONTEXT_MARKER) {
        let keep = trimmed.len() - CONTEXT_MARKER.len();
        (
            trimmed[..keep].to_string(),
            Some(CONTEXT_MARKER[1..CONTEXT_MARKER.len() - 1].to_string()),
        )
    } else {
        (trimmed.to_string(), None)
    }
}

/// Infer a provider from a bare model id, or `None` when nothing matches.
fn infer_provider(model_name: &str) -> Option<String> {
    let lower = model_name.to_ascii_lowercase();
    MODEL_PREFIX_PROVIDERS
        .iter()
        .find(|(prefix, _)| lower.starts_with(prefix))
        .map(|(_, provider)| (*provider).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolver_with(aliases: &[(&str, &str)]) -> ModelResolver {
        ModelResolver::new(
            aliases
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                .collect(),
        )
    }

    #[test]
    fn provider_model_split_and_alias() {
        let r = resolver_with(&[]);
        let m = r.resolve("openai/gpt-4o").unwrap();
        assert_eq!(m.provider, "openai");
        assert_eq!(m.model, "gpt-4o");
        assert_eq!(m.requested_prefix.as_deref(), Some("openai"));

        let kiro = r.resolve("kr/claude-sonnet-4.5").unwrap();
        assert_eq!(kiro.provider, "kiro");
        assert_eq!(kiro.model, "claude-sonnet-4.5");
        assert_eq!(kiro.requested_prefix.as_deref(), Some("kr"));
    }

    #[test]
    fn bare_model_infers_provider() {
        let r = resolver_with(&[]);
        assert_eq!(r.resolve("claude-3-5-sonnet").unwrap().provider, "anthropic");
        assert_eq!(r.resolve("gpt-4o").unwrap().provider, "openai");
        assert_eq!(r.resolve("gemini-2.5-pro").unwrap().provider, "gemini");
        assert_eq!(r.resolve("o3-mini").unwrap().provider, "openai");
        assert_eq!(r.resolve("deepseek-chat").unwrap().provider, "openrouter");
        // Codex-only slugs route to codex, not openai (upstream #4405).
        assert_eq!(r.resolve("gpt-5.6-terra").unwrap().provider, "codex");
        // Bedrock inference profiles.
        assert_eq!(
            r.resolve("us.anthropic.claude-sonnet-4-6").unwrap().provider,
            "bedrock"
        );
    }

    #[test]
    fn context_marker_is_stripped() {
        let r = resolver_with(&[]);
        let m = r.resolve("claude-opus-5[1m]").unwrap();
        assert_eq!(m.model, "claude-opus-5");
        assert_eq!(m.context_marker.as_deref(), Some("1m"));

        let m = r.resolve("anthropic/claude-opus-5[1M]").unwrap();
        assert_eq!(m.provider, "anthropic");
        assert_eq!(m.model, "claude-opus-5");
        assert_eq!(m.context_marker.as_deref(), Some("1m"));

        // Not a marker unless it terminates the string.
        let (s, marker) = strip_context_marker("weird[1m]model");
        assert_eq!(s, "weird[1m]model");
        assert!(marker.is_none());
    }

    #[test]
    fn kv_model_alias_rewrites_target() {
        let r = resolver_with(&[("gpt", "openai/gpt-5"), ("sonnet", "anthropic/claude-sonnet-4")]);
        let m = r.resolve("gpt").unwrap();
        assert_eq!(m.provider, "openai");
        assert_eq!(m.model, "gpt-5");
        assert!(m.via_alias);

        let m = r.resolve("sonnet").unwrap();
        assert_eq!(m.provider, "anthropic");
        assert_eq!(m.model, "claude-sonnet-4");
    }

    #[test]
    fn builtin_model_alias_applies() {
        let r = resolver_with(&[]);
        let m = r.resolve("grok-build").unwrap();
        assert_eq!(m.provider, "grok-cli");
        assert_eq!(m.model, "grok-build");
        assert!(m.via_alias);
    }

    #[test]
    fn combo_shaped_names_are_not_guessed() {
        let r = resolver_with(&[]);
        assert_eq!(
            r.classify("fast-fallback").unwrap(),
            ModelTarget::Combo("fast-fallback".into())
        );
        assert!(r.resolve("fast-fallback").is_err());
    }

    #[test]
    fn malformed_strings_are_rejected() {
        let r = resolver_with(&[]);
        assert!(r.resolve("").is_err());
        assert!(r.resolve("   ").is_err());
        assert!(r.resolve("/gpt-4o").is_err());
        assert!(r.resolve("openai/").is_err());
    }

    #[test]
    fn provider_spec_lookup_and_unknown() {
        let r = resolver_with(&[]);
        let spec = r.provider_spec("anthropic").unwrap();
        assert_eq!(spec.format.as_str(), "claude");
        assert!(r.provider_spec("not-a-provider").is_err());
        assert!(r
            .provider_spec("openai-compatible-node1")
            .unwrap()
            .synthetic);
    }
}
