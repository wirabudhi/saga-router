//! Core types for Saga Router: configuration and model resolution.

pub mod config;
pub mod model;

pub use config::{Config, ConfigError, ProviderConfig, ProviderKind};
pub use model::{ModelTarget, resolve};
