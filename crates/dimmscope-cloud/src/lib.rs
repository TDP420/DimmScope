//! DimmScope Cloud - opt-in report upload.
//!
//! DimmScope never sends data anywhere on its own. This crate is used only
//! when the user explicitly runs `dimmscope cloud upload` against a server
//! they control. There is no hosted DimmScope service; the expected HTTP API
//! is small (see `docs/cloud.md`):
//!
//! - `POST {server}/reports` with a JSON [`dimmscope_report::Report`] body;
//!   a 2xx response may return `{"id": "..."}`.
//! - `GET {server}/reports?limit=N` returning a JSON array of reports.
//!
//! Requests carry `Authorization: Bearer <api key>` and
//! `X-DimmScope-Organization: <org>` when configured. API keys are only sent
//! over HTTPS (or plain HTTP to localhost, for testing).

#![warn(missing_docs)]

pub mod client;

pub use client::{CloudClient, CloudClientConfig};

/// Result of a successful upload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudUploadResult {
    /// Identifier returned by the server (empty if none was returned).
    pub upload_id: String,
    /// HTTP status code.
    pub status: u16,
    /// Round-trip time in milliseconds.
    pub duration_ms: u64,
}

/// Errors from cloud operations.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CloudError {
    /// Invalid client configuration (URL, insecure transport, ...).
    #[error("configuration error: {0}")]
    Config(String),
    /// Could not reach the server.
    #[error("network error: {0}")]
    Network(String),
    /// The server rejected the credentials (401/403).
    #[error("authentication failed (HTTP {0})")]
    Authentication(u16),
    /// Any other non-success HTTP status.
    #[error("server returned HTTP {status}: {body}")]
    Http {
        /// Status code.
        status: u16,
        /// Response body (truncated).
        body: String,
    },
    /// Invalid JSON sent or received.
    #[error("serialization error: {0}")]
    Serialization(String),
}
