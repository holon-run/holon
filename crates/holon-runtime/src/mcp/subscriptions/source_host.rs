//! Trusted provider classification, verified exclusive host keys, and
//! consumption-declaration validation for MCP event sources (`#5620`).
//!
//! Legacy `events/resolve` and `events/collect` RPC calls and their dedicated
//! collector host have been removed from the formal candidate. Known exclusive
//! sources (`telegram-mcp`, `feishu-mcp`) run exclusively on standard MCP
//! Events Push (`server_host.rs`) with host-side upstream identity verification
//! (`exclusive_identity.rs`) and daemon-local exclusive leases
//! (`exclusive_lease.rs`).

mod keys;

#[cfg(all(test, holon_lib_test_shard = "d"))]
mod tests;

pub use keys::{
    classify_consumption_declaration, derive_trusted_provider_id, encode_key_segment,
    is_known_exclusive_provider, is_known_exclusive_source, validate_identity_segment,
    ConsumptionPath, ExclusiveHostKey,
};

use thiserror::Error;

/// Sanitized, secret-free errors from consumption classification and host-key
/// validation.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SourceHostError {
    #[error("event '{event_name}' uses removed legacy exclusive_single_consumer protocol (events/resolve and events/collect); upgrade to a standard Push plugin and explicitly migrate existing bindings")]
    LegacyExclusiveProtocolRemoved { event_name: String },
    #[error("unsupported io.holon.consumption schemaVersion: {version}")]
    UnsupportedContractVersion { version: i64 },
    #[error("invalid consumption declaration: {0}")]
    InvalidConsumptionDeclaration(&'static str),
    #[error("invalid verified upstream identity field '{field}'")]
    InvalidVerifiedIdentity { field: &'static str },
}
