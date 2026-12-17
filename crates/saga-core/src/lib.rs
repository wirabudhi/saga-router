//! saga-core — chat/routing pipeline, static model catalog, format translators.
//!
//! Two surfaces live here, both consumed by `saga-server`:
//!
//! - [`model_catalog`] — the static half of `GET /v1/models`, parsed once from
//!   the embedded registry.
//! - The M1 proxy pipeline, mirroring the stages of docs/01 §3:
//!
//! ```text
//! wire          serde types for OpenAI Chat Completions + Anthropic Messages
//! resolver      model string → (provider, upstream model), alias + marker aware
//! catalog       embedded provider registry (routing fields only)
//! translator    format pairs: openai↔claude, openai→openai
//! executor      Executor trait + reqwest HTTP implementation
//! stream        SSE decode → per-event translate → re-serialize (no buffering)
//! pipeline      resolve → translate → execute, the entry point saga-server calls
//! ```
//!
//! Two rules from docs/07 §3 are structural rather than conventional:
//!
//! - **Zero-copy stream**: [`stream::translate_stream`] yields frames as it
//!   decodes them. Nothing in the crate accumulates response content except
//!   [`pipeline::execute_non_streaming`], which by definition must return one
//!   JSON body.
//! - **No full-body buffering**: [`executor::Executor`] hands back a byte
//!   stream for streaming requests; error bodies are the only bounded read.
//!
//! ```
//! use saga_core::resolver::ModelResolver;
//!
//! let resolver = ModelResolver::default();
//! let resolved = resolver.resolve("openai/gpt-4o").unwrap();
//! assert_eq!(resolved.provider, "openai");
//! assert_eq!(resolved.model, "gpt-4o");
//! ```

pub mod catalog;
pub mod error;
pub mod executor;
pub mod model_catalog;
pub mod pipeline;
pub mod resolver;
pub mod stream;
pub mod translator;
pub mod wire;
pub mod routing;
pub mod quirks;

pub use error::CoreError;
pub use executor::{ByteStream, Executor, HttpExecutor, RequestSpec, UpstreamResponse};
pub use model_catalog::{global as global_catalog, CatalogError, ModelCatalog, ModelEntry};
pub use pipeline::{
    execute_non_streaming, execute_streaming, prepare_anthropic, prepare_openai, ClientDialect,
    CompletedResponse, PreparedRequest, ProxyContext, StreamingResponse,
};
pub use resolver::{ModelResolver, ModelTarget, ResolvedModel};
pub use stream::{translate_stream, StreamMeter, StreamStatsSnapshot, StreamTranslator};
pub use wire::Format;
pub use routing::{
    build_model_lock_key, check_fallback_error, format_epoch_ms_to_iso8601, get_model_lock_key,
    get_rotated_models, is_model_lock_active, select_connection_with_exclusions, AccountStrategy,
    ComboDefinition, ComboRotationState, ComboStrategy, FallbackDecision,
};
pub use translator::{gemini_response_to_openai, openai_request_to_gemini};
