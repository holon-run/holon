//! SQLite infrastructure for Holon's runtime storage.

/// SQL predicate (against `agent_identities` aliased as `i`) matching the
/// host's persistent-independent eligibility rule (#5183):
/// - canonical `LifecycleAttachment::Independent` (when absent, mirrors
///   `AgentIdentityRecord::ownership()` including legacy `NULL` ownership rows);
/// - canonical `Durability != Ephemeral` (when absent, mirrors legacy
///   `payload_json.durability`, defaulting to `'persistent'`).
macro_rules! persistent_independent_agent_sql {
    () => {
        "(COALESCE(
             (SELECT _ala.attachment FROM agent_lifecycle_attachment_records _ala
              WHERE _ala.agent_id = i.agent_id ORDER BY _ala.revision DESC LIMIT 1),
             CASE
                 WHEN i.ownership = 'parent_supervised' THEN 'supervision_attached'
                 WHEN i.ownership = 'self_owned' THEN 'independent'
                 WHEN CASE WHEN json_valid(i.payload_json)
                           THEN json_extract(i.payload_json, '$.durability') END = 'ephemeral'
                      THEN 'supervision_attached'
                 WHEN CASE WHEN json_valid(i.payload_json)
                           THEN json_extract(i.payload_json, '$.durability') END = 'persistent'
                      THEN 'independent'
                 WHEN i.kind = 'child'
                      OR i.parent_agent_id IS NOT NULL
                      OR i.delegated_from_task_id IS NOT NULL
                      THEN 'supervision_attached'
                 ELSE 'independent'
             END
         ) = 'independent'
         AND COALESCE(
             (SELECT _adr.durability FROM agent_durability_records _adr
              WHERE _adr.agent_id = i.agent_id ORDER BY _adr.revision DESC LIMIT 1),
             CASE WHEN json_valid(i.payload_json)
                  THEN json_extract(i.payload_json, '$.durability') END,
             'persistent'
         ) != 'ephemeral')"
    };
}
pub(crate) use persistent_independent_agent_sql;

pub mod agent_message_delivery;
pub mod agent_registry;
pub mod agent_state;
pub mod audit;
pub mod authentication;
pub mod blocking;
pub mod codec;
pub mod connection;
pub mod content_reports;
pub mod conversation;
pub mod diagnostics;
pub mod dispatch_memory;
pub mod episode_continuity;
pub mod evidence;
pub mod execution;
pub mod external_trigger;
pub mod index_outbox;
pub mod input_mutation_receipts;
#[doc(hidden)]
pub mod legacy_scheduler_wire;
pub mod maintenance;
pub mod migrations;
pub mod notifications;
pub mod observer_sync;
pub mod persistence;
pub mod private_tables;
pub mod provider_admission;
pub mod read_block;
mod read_scope;
mod reader_config;
pub mod reader_pool;
pub mod reclamation;
pub mod retention_config;
pub mod retired_scheduler_cleanup;
pub mod schema;
pub mod sequences;
pub mod task;
pub mod task_result_settlement;
pub mod turn;
pub mod unread;
pub mod usage;
pub mod wait;
pub mod work_item;
pub mod workspace_context;
pub mod write_callback_phases;
pub mod write_queue;

mod errors;

use std::time::Duration;

pub use errors::{
    ReaderReprepareRequested, RuntimeDbProtectionError, RuntimeDbProtectionState,
    RuntimeDbProtectionStatus, RuntimeDbReadContext, RuntimeDbRetryableError,
    RuntimeStateTransitionConflict,
};
pub use read_scope::RuntimeDbReadScope;
pub use reader_config::{
    RuntimeDbReaderConfig, DEFAULT_ORDINARY_MAX_CONNECTIONS, DEFAULT_PREPARATION_MAX_CONNECTIONS,
    LEGACY_PREPARATION_MAX_CONNECTIONS, MAX_READER_CONNECTIONS,
};

pub const RUNTIME_DB_BUSY_TIMEOUT: Duration = Duration::from_millis(30_000);
const RUNTIME_DB_TRANSACTION_RETRY_INITIAL_DELAY: Duration = Duration::from_millis(25);
const RUNTIME_DB_TRANSACTION_RETRY_MAX_DELAY: Duration = Duration::from_millis(1_000);
const RUNTIME_DB_BEGIN_RETRY_WARN_INTERVAL: Duration = Duration::from_secs(30);
const RUNTIME_DB_TRANSACTION_RETRY_WARN_INTERVAL: Duration = Duration::from_secs(30);
const RUNTIME_DB_APPEND_RETRY_MAX_DELAY: Duration = Duration::from_millis(5_000);
const RUNTIME_DB_WRITE_QUEUE_CAPACITY: usize = 1024;

#[cfg(test)]
mod tests;
