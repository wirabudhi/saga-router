//! Core routing, multi-account selection, error classification, and combo data structures.
//!
//! Mirrors upstream `open-sse/config/errorConfig.js`, `open-sse/services/accountFallback.js`,
//! `open-sse/services/combo.js`, and `src/sse/services/auth.js`.

pub mod account_selector;
pub mod combo;
pub mod error_rules;

pub use account_selector::{
    filter_available_connections, is_connection_available, select_connection,
    select_connection_with_exclusions, AccountStrategy, ConnectionFilter,
};
pub use combo::{get_rotated_models, ComboDefinition, ComboRotationState, ComboStrategy};
pub use error_rules::{
    build_model_lock_key, check_fallback_error, get_model_lock_key, get_quota_cooldown,
    format_epoch_ms_to_iso8601, is_model_lock_active, parse_iso_to_epoch_ms, FallbackDecision, BACKOFF_BASE_MS,
    BACKOFF_MAX_LEVEL, BACKOFF_MAX_MS, COOLDOWN_LONG_MS, COOLDOWN_SHORT_MS,
    MAX_RATE_LIMIT_COOLDOWN_MS, MODEL_LOCK_ALL, MODEL_LOCK_PREFIX, TRANSIENT_COOLDOWN_MS,
};
