//! DATA_DIR resolution with upstream 9router's quirks
//! (`src/lib/dataDir.js`):
//!
//! - default `~/.9router` (unix) / `%APPDATA%/9router` (windows)
//! - `DATA_DIR` env override; on Windows, Unix-style absolute paths from a
//!   Linux-targeted env are ignored with a warning (upstream quirk)
//! - if a configured dir is not writable we fall back to the default
//!
//! Plus HTTP listener config: `PORT` (default **20128**, matching upstream's
//! prod port) and `HOSTNAME`/`HOST` bind address.

use std::path::{Path, PathBuf};

pub const APP_NAME: &str = "9router";
pub const DEFAULT_PORT: u16 = 20128;

#[derive(Debug, Clone, serde::Serialize)]
pub struct DataDir {
    pub path: PathBuf,
    pub db_dir: PathBuf,
    pub data_file: PathBuf,
    /// true when DATA_DIR was explicitly set in the environment
    pub from_env: bool,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Listener {
    pub host: String,
    pub port: u16,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Config {
    pub data_dir: DataDir,
    pub listener: Listener,
}

impl Config {
    /// Load from environment. Never panics: a bad PORT falls back to the
    /// default with a warning rather than aborting startup.
    pub fn from_env() -> Self {
        Self::load()
    }

    fn load() -> Self {
        let data_dir = resolve_data_dir();
        let host = std::env::var("HOSTNAME")
            .or_else(|_| std::env::var("HOST"))
            .unwrap_or_else(|_| "0.0.0.0".to_string());
        let raw_port = std::env::var("PORT").ok();
        let port = raw_port
            .as_deref()
            .and_then(|p| p.trim().parse::<u16>().ok())
            .unwrap_or(DEFAULT_PORT);
        if let Some(raw) = &raw_port {
            if raw.trim().parse::<u16>().is_err() {
                tracing::warn!(raw = %raw, "invalid PORT, falling back to {}", DEFAULT_PORT);
            }
        }
        Config {
            data_dir,
            listener: Listener { host, port },
        }
    }
}

fn default_dir() -> PathBuf {
    if cfg!(windows) {
        let appdata = std::env::var("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|_| {
                let home = std::env::var("USERPROFILE").unwrap_or_else(|_| ".".into());
                PathBuf::from(home).join("AppData").join("Roaming")
            });
        appdata.join(APP_NAME)
    } else {
        let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
        PathBuf::from(home).join(format!(".{APP_NAME}"))
    }
}

/// Mirror of upstream `defaultDir()` + `getDataDir()` in `src/lib/dataDir.js:8-30`.
fn resolve_data_dir() -> DataDir {
    let default = default_dir();
    let configured = std::env::var("DATA_DIR").ok().filter(|s| !s.is_empty());

    let (path, from_env) = match configured {
        None => (default, false),
        Some(raw) => {
            let p = PathBuf::from(&raw);
            // Upstream quirk: on Windows, ignore Unix-style absolute paths that
            // came from a Linux-targeted .env/Docker config.
            if cfg!(windows) && raw.starts_with('/') {
                tracing::warn!("DATA_DIR '{}' is a Unix path on Windows → fallback to default", raw);
                (default, false)
            } else if !ensure_writable(&p) {
                tracing::warn!("DATA_DIR '{}' not writable → fallback to default", raw);
                (default, false)
            } else {
                (p, true)
            }
        }
    };

    let db_dir = path.join("db");
    let data_file = db_dir.join("data.sqlite");
    DataDir { path, db_dir, data_file, from_env }
}

fn ensure_writable(dir: &Path) -> bool {
    std::fs::create_dir_all(dir).is_ok()
        && dir
            .metadata()
            .map(|m| !m.permissions().readonly())
            .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_dir_shape() {
        let d = default_dir();
        let s = d.to_string_lossy();
        if !cfg!(windows) {
            assert!(s.ends_with("/.9router"), "got {s}");
        }
    }

    #[test]
    fn resolve_yields_db_layout() {
        let dir = resolve_data_dir();
        assert!(dir.data_file.ends_with("db/data.sqlite"));
        assert_eq!(dir.db_dir, dir.path.join("db"));
    }
}
