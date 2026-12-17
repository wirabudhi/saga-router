//! Static asset serving for the Astro bundle (`ui/dist`).
//!
//! The UI is built separately (a Rust/WASM dashboard, planned) and shipped as a
//! directory next to the binary, not embedded. Resolution order:
//!
//! 1. `SAGA_UI_DIST` env override (absolute or relative to the cwd)
//! 2. `ui/dist`        — running from the workspace root (`cargo run`, release)
//! 3. `../ui/dist`     — running from `crates/saga-server`
//! 4. `../../ui/dist`  — running from `crates/saga-server` during `cargo test`
//!
//! When none of these exist the server still boots: every non-API path answers
//! with a JSON 404 that names the expected directory, so the failure is
//! diagnosable instead of a blank page.

use std::path::{Path, PathBuf};
use rust_embed::RustEmbed;

#[derive(RustEmbed)]
#[folder = "../../ui/dist/"]
#[allow_missing = true]
pub struct EmbeddedAssets;

/// Check if embedded assets are present in the binary.
pub fn has_embedded_assets() -> bool {
    EmbeddedAssets::get("dashboard/index.html").is_some()
}

/// Get an embedded asset by relative path.
pub fn get_embedded_asset(path: &str) -> Option<rust_embed::EmbeddedFile> {
    let clean = path.trim_start_matches('/');
    EmbeddedAssets::get(clean)
}

/// Returns true if the environment explicitly requested embedded assets.
pub fn prefers_embedded() -> bool {
    std::env::var("SAGA_UI_EMBEDDED")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
        || std::env::var(DIST_ENV)
            .map(|v| v.eq_ignore_ascii_case("embedded"))
            .unwrap_or(false)
}

/// Environment variable that overrides asset discovery.
pub const DIST_ENV: &str = "SAGA_UI_DIST";

/// Canonical location, quoted in diagnostics and the missing-bundle hint.
pub const DEFAULT_CANDIDATE: &str = "ui/dist";

/// Relative candidates, tried in order against the process working directory.
pub const CANDIDATES: [&str; 3] = ["ui/dist", "../ui/dist", "../../ui/dist"];

/// Locate the built UI directory, if it exists.
pub fn locate() -> Option<PathBuf> {
    if prefers_embedded() {
        return None;
    }
    if let Some(dir) = from_env() {
        return Some(dir);
    }
    for candidate in CANDIDATES {
        let path = Path::new(candidate);
        if is_ui_dir(path) {
            return Some(path.to_path_buf());
        }
    }
    None
}

fn from_env() -> Option<PathBuf> {
    let raw = std::env::var(DIST_ENV).ok()?;
    if raw.trim().is_empty() || raw.trim().eq_ignore_ascii_case("embedded") {
        return None;
    }
    let path = PathBuf::from(&raw);
    if is_ui_dir(&path) {
        tracing::info!(dir = %path.display(), "serving UI from {DIST_ENV}");
        Some(path)
    } else {
        tracing::warn!(
            dir = %path.display(),
            "{} is set but is not a built UI directory; falling back to discovery",
            DIST_ENV
        );
        None
    }
}

/// A usable bundle must contain the dashboard entry point, otherwise the SPA
/// fallback would 404 on every unknown route.
fn is_ui_dir(path: &Path) -> bool {
    path.join("dashboard/index.html").is_file()
}

/// True when the request looks like a static file (has an extension) rather
/// than a client-side route. Those must 404 instead of receiving the HTML shell.
pub fn is_asset_path(path: &str) -> bool {
    let last = path.rsplit('/').next().unwrap_or("");
    last.rsplit_once('.').is_some_and(|(stem, ext)| !stem.is_empty() && !ext.is_empty())
}

/// The SPA shell served for unknown (non-asset) paths.
pub fn spa_index(dist: &Path) -> PathBuf {
    dist.join("dashboard/index.html")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates_are_relative_and_ordered() {
        assert_eq!(CANDIDATES[0], DEFAULT_CANDIDATE);
        assert!(CANDIDATES.iter().all(|c| !c.starts_with('/')));
    }

    #[test]
    fn missing_dir_is_not_a_bundle() {
        let missing = std::env::temp_dir().join("nr-ui-dist-does-not-exist");
        assert!(!is_ui_dir(&missing));
    }

    #[test]
    fn asset_paths_are_detected() {
        assert!(is_asset_path("/_astro/app.js"));
        assert!(is_asset_path("/favicon.svg"));
        assert!(!is_asset_path("/dashboard/providers"));
        assert!(!is_asset_path("/dashboard/providers/kiro"));
        assert!(!is_asset_path("/"));
        // A dot inside a directory name is not an extension.
        assert!(!is_asset_path("/dashboard/v1.2/providers"));
    }

    #[test]
    fn spa_index_points_at_dashboard_entry() {
        let index = spa_index(Path::new("ui/dist"));
        assert!(index.ends_with("dashboard/index.html"));
    }

    #[test]
    fn missing_embedded_assets_are_reported_not_fatal() {
        // No dashboard is bundled yet (the Rust/WASM UI is planned); lookups
        // must answer None instead of panicking.
        if !has_embedded_assets() {
            assert!(get_embedded_asset("dashboard/index.html").is_none());
        }
    }
}
