//! saga-core: the request engine of Saga Router.
//!
//! ```text
//! upstream   build the provider request from the client's OpenAI body, send it
//! sse        fold a streamed answer into one JSON completion, or tap its usage
//! fallback   classify a failure: next account? how long should this one rest?
//! quirks     provider-specific shaping (CodeBuddy CN / intl)
//! ```
//!
//! Nothing here touches disk or configuration; `saga-server` wires it up.

pub mod error;
pub mod fallback;
pub mod quirks;
pub mod shape;
pub mod sse;
pub mod time;
pub mod upstream;

pub use error::CoreError;
pub use upstream::{build_request, ByteStream, ProviderKind, RequestSpec, Upstream, UpstreamResponse};
