//! Static model catalog behind `GET /v1/models`.
//!
//! `catalog/models.json` is the extraction of upstream's
//! `PROVIDER_MODELS` registry (1,393 rows, see `catalog/meta.json`). It is
//! embedded with [`include_str!`] so a single static binary serves the list
//! without a data directory, and parsed exactly once per process into
//! [`ModelCatalog`] (see [`global`]).
//!
//! Upstream builds `/v1/models` from live state: active provider connections,
//! combos, custom models, per-key ACL and eight live model fetchers
//! (`src/app/api/v1/models/route.js:321-649`). M1 has none of those yet, so
//! this catalog is the static half of that union — same `{id, object,
//! owned_by}` shape, plus the `capabilities` / `context_length` /
//! `max_completion_tokens` metadata upstream also publishes for LLM entries.
//!
//! Two deliberate choices, both documented where they are observable:
//!
//! - **`created`** is the catalog generation timestamp (`meta.json`
//!   `generatedAt`) rather than "now", so repeated requests and test runs see a
//!   stable value. Upstream omits `created` entirely; the OpenAI schema
//!   requires it, so a deterministic epoch is the honest fill.
//! - **duplicates are dropped, first row wins.** The registry has four
//!   `fullModel` collisions (e.g. `gemini/gemini-2.5-pro` listed as both `llm`
//!   and `stt`); an OpenAI model list must not repeat an `id`.

use std::collections::{BTreeMap, HashMap};
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// `catalog/models.json`, embedded at build time.
const EMBEDDED_MODELS: &str = include_str!("../../../catalog/models.json");

/// `catalog/meta.json`, embedded for the `generatedAt` timestamp.
const EMBEDDED_META: &str = include_str!("../../../catalog/meta.json");

/// One entry of the OpenAI `data` array, plus the metadata upstream also
/// publishes for LLM models.
///
/// Field order is the wire order; `object` is always `"model"`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelEntry {
    /// Routed id, `{providerPrefix}/{modelId}` — e.g. `openai/gpt-4o`.
    pub id: String,
    /// Always `"model"`.
    pub object: String,
    /// Catalog generation timestamp (Unix seconds).
    pub created: i64,
    /// Provider prefix the id routes to — e.g. `openai`.
    pub owned_by: String,
    /// Human-readable display name from the registry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Registry kind: `llm`, `image`, `embedding`, `tts`, `stt`, `video`,
    /// `systemone`. `/v1/models?kind=` filters on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// Provider id the row came from (`mimo-free` vs prefix `mmf`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Context window in tokens (`capabilities.contextWindow`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_length: Option<i64>,
    /// Max output tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_completion_tokens: Option<i64>,
    /// Raw registry capability block (`vision`, `tools`, `reasoning`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<Value>,
    /// Raw registry pricing block.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing: Option<Value>,
}

impl ModelEntry {
    /// True when the entry advertises the given registry kind.
    pub fn is_kind(&self, kind: &str) -> bool {
        self.kind.as_deref() == Some(kind)
    }

    /// The model id without its provider prefix — `openai/gpt-4o` → `gpt-4o`,
    /// `kc/anthropic/claude-sonnet-4-20250514` → `anthropic/claude-sonnet-…`.
    /// Returns `None` when the id carries no `{owned_by}/` prefix at all.
    pub fn model_id(&self) -> Option<&str> {
        self.id
            .strip_prefix(&self.owned_by)
            .and_then(|rest| rest.strip_prefix('/'))
            .filter(|rest| !rest.is_empty())
    }
}

/// One `catalog/models.json` row (`extract.mjs` output).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawModel {
    provider_id: String,
    #[serde(default)]
    provider_prefix: String,
    full_model: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    context_length: Option<i64>,
    #[serde(default)]
    context_window: Option<i64>,
    #[serde(default)]
    max_output: Option<i64>,
    #[serde(default)]
    capabilities: Option<Value>,
    #[serde(default)]
    pricing: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
struct RawMeta {
    #[serde(rename = "generatedAt")]
    generated_at: String,
}

#[derive(Debug)]
pub enum CatalogError {
    /// The embedded (or supplied) JSON did not deserialize.
    Json(String),
}

impl std::fmt::Display for CatalogError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CatalogError::Json(m) => write!(f, "invalid model catalog: {m}"),
        }
    }
}

impl std::error::Error for CatalogError {}

/// Immutable, deduplicated model catalog with an id index.
#[derive(Debug)]
pub struct ModelCatalog {
    entries: Vec<ModelEntry>,
    by_id: HashMap<String, usize>,
    created: i64,
    raw_rows: usize,
}

impl ModelCatalog {
    /// Parse the catalog embedded in this binary.
    pub fn embedded() -> Result<Self, CatalogError> {
        Self::from_json(EMBEDDED_MODELS, EMBEDDED_META)
    }

    /// Parse `models.json` + `meta.json` text. Exposed for tests and for a
    /// future `DATA_DIR`-overridable catalog.
    pub fn from_json(models_json: &str, meta_json: &str) -> Result<Self, CatalogError> {
        let rows: Vec<RawModel> = serde_json::from_str(models_json)
            .map_err(|e| CatalogError::Json(format!("models.json: {e}")))?;
        let created = serde_json::from_str::<RawMeta>(meta_json)
            .ok()
            .and_then(|m| parse_rfc3339_epoch(&m.generated_at))
            .unwrap_or(0);
        Ok(Self::from_rows(rows, created))
    }

    fn from_rows(rows: Vec<RawModel>, created: i64) -> Self {
        let raw_rows = rows.len();
        let mut entries: Vec<ModelEntry> = Vec::with_capacity(raw_rows);
        let mut by_id: HashMap<String, usize> = HashMap::with_capacity(raw_rows);

        for row in rows {
            if row.full_model.is_empty() || by_id.contains_key(&row.full_model) {
                continue;
            }
            let owned_by = if row.provider_prefix.is_empty() {
                row.provider_id.clone()
            } else {
                row.provider_prefix.clone()
            };
            let entry = ModelEntry {
                id: row.full_model.clone(),
                object: "model".to_string(),
                created,
                owned_by,
                name: row.name.filter(|s| !s.is_empty()),
                kind: row.kind.filter(|s| !s.is_empty()),
                provider: Some(row.provider_id).filter(|s| !s.is_empty()),
                context_length: row.context_window.or(row.context_length),
                max_completion_tokens: row.max_output,
                capabilities: row.capabilities,
                pricing: row.pricing,
            };
            by_id.insert(row.full_model, entries.len());
            entries.push(entry);
        }

        ModelCatalog {
            entries,
            by_id,
            created,
            raw_rows,
        }
    }

    /// Catalog generation timestamp (Unix seconds) stamped on every entry.
    pub fn created(&self) -> i64 {
        self.created
    }

    /// Number of unique models (after dropping duplicate ids).
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Number of rows read from `catalog/models.json` before deduplication.
    pub fn raw_row_count(&self) -> usize {
        self.raw_rows
    }

    /// All models, in catalog order.
    pub fn list_models(&self) -> Vec<ModelEntry> {
        self.entries.clone()
    }

    /// Borrowed view of all models, in catalog order.
    pub fn iter(&self) -> std::slice::Iter<'_, ModelEntry> {
        self.entries.iter()
    }

    /// All models of one registry kind (`llm`, `image`, `embedding`, …).
    /// Unknown kinds yield an empty list, like upstream's kind filter.
    pub fn list_models_of_kind(&self, kind: &str) -> Vec<ModelEntry> {
        self.entries
            .iter()
            .filter(|e| e.is_kind(kind))
            .cloned()
            .collect()
    }

    /// Model counts per registry kind.
    pub fn count_by_kind(&self) -> BTreeMap<String, usize> {
        let mut counts = BTreeMap::new();
        for entry in &self.entries {
            if let Some(kind) = &entry.kind {
                *counts.entry(kind.clone()).or_insert(0) += 1;
            }
        }
        counts
    }

    /// Look up a model by its routed id (`openai/gpt-4o`).
    ///
    /// A bare model id (`gpt-4o`) is also accepted, but only when exactly one
    /// catalog entry has that model under any provider — an ambiguous name is
    /// not a hit. The model id is everything after the provider prefix, which
    /// matters for ids that themselves contain a slash
    /// (`kc/anthropic/claude-sonnet-4-20250514` → model `anthropic/claude-…`).
    pub fn get_model(&self, id: &str) -> Option<ModelEntry> {
        let id = id.trim();
        if id.is_empty() {
            return None;
        }
        if let Some(&index) = self.by_id.get(id) {
            return Some(self.entries[index].clone());
        }
        let mut hit: Option<&ModelEntry> = None;
        for entry in &self.entries {
            if entry.model_id() != Some(id) {
                continue;
            }
            if hit.is_some() {
                return None;
            }
            hit = Some(entry);
        }
        hit.cloned()
    }
}

/// Process-wide catalog, parsed on first use. The embedded JSON is covered by
/// unit tests, so the `expect` cannot fire in a correctly built binary.
static GLOBAL: LazyLock<ModelCatalog> = LazyLock::new(|| {
    ModelCatalog::embedded().expect("embedded catalog is valid (unit-tested)")
});

/// Shared handle to the process-wide catalog.
pub fn global() -> &'static ModelCatalog {
    &GLOBAL
}

/// `YYYY-MM-DDTHH:MM:SS[.fff]Z` → Unix seconds. Only the shape `meta.json`
/// emits is accepted; anything else is `None`.
fn parse_rfc3339_epoch(s: &str) -> Option<i64> {
    let bytes = s.as_bytes();
    if bytes.len() < 20 || bytes[4] != b'-' || bytes[7] != b'-' || bytes[10] != b'T' {
        return None;
    }
    if bytes[13] != b':' || bytes[16] != b':' || *bytes.last()? != b'Z' {
        return None;
    }
    let num = |range: std::ops::Range<usize>| -> Option<i64> {
        s.get(range)?.parse::<i64>().ok()
    };
    let year = num(0..4)?;
    let month = num(5..7)?;
    let day = num(8..10)?;
    let hour = num(11..13)?;
    let minute = num(14..16)?;
    let second = num(17..19)?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 60
    {
        return None;
    }
    Some(days_from_civil(year, month, day) * 86_400 + hour * 3_600 + minute * 60 + second)
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant's
/// `days_from_civil`), avoiding a date/time dependency for one timestamp.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400; // [0, 399]
    let mp = (month + 9) % 12; // Mar = 0
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_catalog_parses() {
        let catalog = ModelCatalog::embedded().expect("embedded catalog parses");
        // 1,393 registry rows, 1,389 unique `fullModel` ids.
        assert_eq!(catalog.raw_row_count(), 1393);
        assert_eq!(catalog.len(), 1389);
        assert_eq!(catalog.len(), catalog.list_models().len());
        assert!(!catalog.is_empty());
    }

    #[test]
    fn every_entry_has_the_openai_shape() {
        let catalog = ModelCatalog::embedded().expect("catalog");
        assert_eq!(catalog.created(), 1_793_975_794, "meta.json generatedAt");

        let mut seen = std::collections::HashSet::new();
        for entry in catalog.iter() {
            assert!(!entry.id.is_empty(), "empty id");
            assert_eq!(entry.object, "model");
            assert_eq!(entry.created, catalog.created());
            assert!(!entry.owned_by.is_empty(), "empty owned_by for {}", entry.id);
            assert!(entry.id.starts_with(&format!("{}/", entry.owned_by)), "{}", entry.id);
            assert!(seen.insert(entry.id.clone()), "duplicate id {}", entry.id);
        }
    }

    #[test]
    fn get_model_by_full_and_bare_id() {
        let catalog = ModelCatalog::embedded().expect("catalog");

        let gpt4o = catalog.get_model("openai/gpt-4o").expect("openai/gpt-4o");
        assert_eq!(gpt4o.object, "model");
        assert_eq!(gpt4o.owned_by, "openai");
        assert_eq!(gpt4o.context_length, Some(128_000));
        assert_eq!(gpt4o.max_completion_tokens, Some(16_384));
        assert_eq!(gpt4o.kind.as_deref(), Some("llm"));
        assert_eq!(gpt4o.capabilities.as_ref().and_then(|c| c["vision"].as_bool()), Some(true));

        // Bare id resolves when unique, and trims whitespace.
        assert_eq!(
            catalog.get_model("  claude-3-5-sonnet-20241022 ").map(|e| e.id),
            Some("anthropic/claude-3-5-sonnet-20241022".into())
        );
        assert_eq!(
            catalog.get_model("claude-sonnet-4-20250514").map(|e| e.id),
            Some("anthropic/claude-sonnet-4-20250514".into())
        );

        // `gpt-4o` is registered under both `openai/` and `ws/`, so the bare
        // form is ambiguous and must not guess.
        assert!(catalog.get_model("gpt-4o").is_none());
        assert!(catalog.get_model("openai/gpt-4o").is_some());
        assert!(catalog.get_model("ws/gpt-4o").is_some());

        assert!(catalog.get_model("").is_none());
        assert!(catalog.get_model("nope/none").is_none());
        assert!(catalog.get_model("does-not-exist").is_none());
    }

    #[test]
    fn kind_filter_matches_meta_counts() {
        let catalog = ModelCatalog::embedded().expect("catalog");
        let counts = catalog.count_by_kind();
        assert_eq!(counts.get("llm"), Some(&995));
        assert_eq!(counts.get("embedding"), Some(&134));
        assert_eq!(catalog.list_models_of_kind("llm").len(), 995);
        assert!(catalog.list_models_of_kind("nope").is_empty());
        assert!(catalog.list_models_of_kind("llm").iter().all(|e| e.is_kind("llm")));
    }

    #[test]
    fn duplicate_rows_keep_the_first_entry() {
        let catalog = ModelCatalog::embedded().expect("catalog");
        // `gemini/gemini-2.5-pro` is registered twice; the llm row comes first.
        let entry = catalog.get_model("gemini/gemini-2.5-pro").expect("entry");
        assert_eq!(entry.kind.as_deref(), Some("llm"));
        assert_eq!(
            catalog.iter().filter(|e| e.id == "gemini/gemini-2.5-pro").count(),
            1
        );
    }

    #[test]
    fn rfc3339_epoch_conversion() {
        assert_eq!(parse_rfc3339_epoch("1970-01-01T00:00:00.000Z"), Some(0));
        assert_eq!(parse_rfc3339_epoch("2024-01-01T00:00:00Z"), Some(1_704_067_200));
        assert_eq!(parse_rfc3339_epoch("2026-11-06T14:36:34.782Z"), Some(1_793_975_794));
        // Leap day.
        assert_eq!(parse_rfc3339_epoch("2024-02-29T12:00:00Z"), Some(1_709_208_000));
        assert_eq!(parse_rfc3339_epoch("not-a-date"), None);
        assert_eq!(parse_rfc3339_epoch("2026-13-06T14:36:34Z"), None);
    }

    #[test]
    fn from_json_rejects_garbage() {
        assert!(ModelCatalog::from_json("{", "{}").is_err());
        // Missing meta still yields a usable catalog, `created` falls back to 0.
        let catalog = ModelCatalog::from_json("[]", "{}").expect("empty catalog");
        assert!(catalog.is_empty());
        assert_eq!(catalog.created(), 0);
    }
}
