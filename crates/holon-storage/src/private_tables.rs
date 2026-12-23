//! Canonical inventory of agent-private tables and their direct owner column.
//!
//! Cleanup, rebuild-empty checks, and the v152 preflight share this list so
//! deletion coverage and upgrade residue checks cannot drift apart.

/// runtime_sequences also holds shared counters. Only these two domains use
/// the agent as the entire scope key.
pub const PRIVATE_BIRTH_SCOPE: &str =
    "domain IN ('input_evidence_birth', 'task_birth') AND scope_key = ?1";

/// v152 removes the incarnation from these addresses. A low-level identity
/// replacement must not bypass cleanup and adopt the previous owner's rows.
pub(crate) const PRIVATE_BUSINESS_KEYS: &[(&str, &str)] = &[
    ("task_domain_current", "agent_id"),
    ("work_domain_current", "agent_id"),
    ("scheduling_domain_current", "agent_id"),
    ("work_prune_tombstones", "agent_id, family, record_id"),
    ("task_prune_tombstones", "agent_id, family, record_id"),
    ("scheduling_prune_tombstones", "agent_id, family, record_id"),
    (
        "current_read_prune_tombstones",
        "agent_id, family, record_id",
    ),
    (
        "work_domain_wait_edges",
        "agent_id, edge_kind, source_id, wait_id",
    ),
    ("work_domain_result_heads", "agent_id, work_item_id"),
];

/// Child/derived rows precede source rows. Optional memory tables share this DB.
/// Jointly owned records (reports, delegations, workspaces) are not in this list.
pub const PRIVATE_TABLES: &[(&str, &str)] = &[
    // Domain projections are private content, not retained identity fences.
    ("current_read_prune_tombstones", "agent_id"),
    ("input_evidence_prune_tombstones", "agent_id"),
    ("work_prune_tombstones", "agent_id"),
    ("work_domain_result_heads", "agent_id"),
    ("work_domain_wait_edges", "agent_id"),
    ("work_domain_current", "agent_id"),
    ("task_prune_tombstones", "agent_id"),
    ("task_domain_current", "agent_id"),
    ("task_status_child_observers", "agent_id"),
    ("scheduling_domain_current", "agent_id"),
    ("scheduling_prune_tombstones", "agent_id"),
    ("dispatch_memory_checkpoints", "agent_id"),
    ("dispatch_memory_legacy_dispatches", "agent_id"),
    ("dispatch_memory_retired_handoffs", "agent_id"),
    ("episode_memory_results", "agent_id"),
    ("control_cancellation_obligations", "agent_id"),
    ("control_command_receipts", "agent_id"),
    ("current_run_abort_intents", "agent_id"),
    ("task_stop_effects", "agent_id"),
    ("command_task_creation_sources", "agent_id"),
    ("provider_queue_parking", "agent_id"),
    ("agent_episode_continuity", "agent_id"),
    // All seed children, including unbound legacy cuts, precede these sources.
    ("episode_continuity_seeds", "agent_id"),
    ("memory_index_rebuild_seen", "agent_id"),
    ("memory_index_rebuild_jobs", "agent_id"),
    ("memory_index_cursors", "agent_id"),
    ("memory_index_checkpoints", "agent_id"),
    ("memory_index_meta", "agent_id"),
    ("memory_index_pending_sources", "agent_id"),
    ("memory_index_source_state", "agent_id"),
    ("memory_documents", "agent_id"),
    ("conversation_input_assignments", "agent_id"),
    ("conversation_source_revisions", "agent_id"),
    ("conversation_turn_revisions", "agent_id"),
    ("runtime_index_outbox", "agent_id"),
    ("runtime_index_outbox_watermarks", "agent_id"),
    ("queue_head_no_progress", "agent_id"),
    ("source_revision_repair_blocks", "agent_id"),
    ("agent_brief_read_cursors", "agent_id"),
    ("operator_notifications", "agent_id"),
    // The notification's deduplication keys cascade with its recent row.
    ("operator_inbox_recent", "agent_id"),
    ("operator_delivery_records", "agent_id"),
    ("operator_transport_bindings", "target_agent_id"),
    ("agent_message_deliveries", "target_agent_id"),
    ("agent_message_wait_outcomes", "owner_agent_id"),
    ("task_result_settlements", "agent_id"),
    ("scheduler_continuation_admissions", "agent_id"),
    ("scheduler_activation_settlements", "agent_id"),
    ("scheduler_activation_sources", "agent_id"),
    ("scheduler_activation_inputs", "agent_id"),
    ("scheduler_activations", "agent_id"),
    ("scheduler_protocol_command_results", "agent_id"),
    ("execution_protocol_command_results", "agent_id"),
    ("execution_protocol_outcomes", "agent_id"),
    ("execution_protocol_attempts", "agent_id"),
    ("execution_protocol_work_items", "agent_id"),
    ("execution_protocol_partitions", "agent_id"),
    ("work_item_continuations", "agent_id"),
    ("context_episode_anchors", "agent_id"),
    ("wait_conditions", "agent_id"),
    ("queue_entries", "agent_id"),
    ("timers", "agent_id"),
    ("tasks", "owner_agent_id"),
    ("work_items", "agent_id"),
    ("transcript_entries", "agent_id"),
    ("tool_executions", "agent_id"),
    ("model_requests", "agent_id"),
    ("model_responses", "agent_id"),
    ("acp_model_requests", "agent_id"),
    ("delivery_summaries", "agent_id"),
    ("artifact_metadata", "agent_id"),
    ("briefs", "agent_id"),
    ("messages", "agent_id"),
    ("turn_activation_attachments", "agent_id"),
    ("turn_records", "agent_id"),
    ("audit_events", "agent_id"),
    // Callback messages/audits use agent_id; capabilities use target_agent_id.
    ("external_triggers", "target_agent_id"),
    ("agent_states", "agent_id"),
    ("agent_bootstraps", "agent_id"),
    ("agent_capability_policy_rules", "agent_id"),
    ("agent_capability_policy_records", "agent_id"),
    ("agent_message_policy_rules", "agent_id"),
    ("agent_message_policy_records", "agent_id"),
    ("agent_durability_records", "agent_id"),
    ("agent_lifecycle_attachment_records", "agent_id"),
    ("agent_relation_backfill_outcomes", "agent_id"),
    ("agents", "agent_id"),
];
