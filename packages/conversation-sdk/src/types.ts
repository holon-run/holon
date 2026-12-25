declare const opaqueToken: unique symbol;

type OpaqueToken<Name extends string> = string & {
  readonly [opaqueToken]: Name;
};

export type ConversationHistoryCursor = OpaqueToken<"conversation-history-cursor">;
export type ConversationDetailCursor = OpaqueToken<"conversation-detail-cursor">;
export type ConversationCheckpoint = OpaqueToken<"conversation-checkpoint">;

export const CONVERSATION_CAPABILITY = "agents.conversation-read.v1";
export const CONVERSATION_INCARNATION_CAPABILITY = "agents.conversation-incarnation.v1";

export interface ConversationIdentity {
  readonly agentId: string;
  readonly incarnation: number;
}
export const CONVERSATION_LOCATE_CAPABILITY = "agents.conversation-locate.v1";
export const CONVERSATION_HISTORY_BIDIRECTIONAL_CAPABILITY = "agents.conversation-history-bidirectional.v1";
export const CONVERSATION_SCHEMA_VERSION = 2;
export const CONVERSATION_QUERY_VERSION = 2;
export const HOLON_CONTROL_PROTOCOL_NAME = "holon-control";
export const HOLON_CONTROL_PROTOCOL_VERSION = 1;

export interface TurnKey {
  readonly turn_index: number;
  readonly turn_id: string;
}

export interface ActivityKey {
  readonly event_seq: number;
  readonly activity_id: string;
}

export type PendingInputState = "queued" | "assigning";

export interface TaskResultPresentation {
  readonly task_id: string;
  readonly status: "queued" | "running" | "cancelling" | "completed" | "failed" | "cancelled" | "interrupted";
  readonly summary: string | null;
  readonly preview: string;
  readonly response_message_id: string | null;
  readonly runtime_only?: boolean;
}

export interface PendingInput {
  readonly task_result?: TaskResultPresentation;
  readonly message_id: string;
  readonly revision: number;
  readonly state: PendingInputState;
  readonly preview: string;
  /** Send-time operator attribution; absent for local control and older daemons. */
  readonly actor_display_name?: string;
  /** Absent on older daemons; do not infer operator provenance from preview text. */
  readonly presentation_class?: PresentationClass;
  readonly created_at?: string | null;
}

export type TerminalOutcome =
  | "completed"
  | "aborted"
  | "interrupted"
  | "baseline_over_budget"
  | "deferred_to_fallback"
  | "provider_failed_needs_recovery";

export type ExecutionState =
  | { readonly kind: "active" }
  | {
      readonly kind: "terminal";
      readonly outcome: TerminalOutcome;
    };

export type NoBriefReason =
  | {
      readonly kind: "reducer_only";
      readonly reason: string;
    }
  | { readonly kind: "aborted" }
  | { readonly kind: "interrupted" }
  | { readonly kind: "tool_only_wait" };

export type ResultUnavailableReason =
  | "missing_canonical_linkage"
  | "retention_gap"
  | "legacy_coverage";

export type ResultState =
  | { readonly kind: "pending" }
  | { readonly kind: "available" }
  | { readonly kind: "deleted" }
  | {
      readonly kind: "none";
      readonly reason: NoBriefReason;
    }
  | {
      readonly kind: "unavailable";
      readonly reason: ResultUnavailableReason;
      readonly retryable: boolean;
    };

export type Attention =
  | {
      readonly kind: "failed";
      readonly outcome: TerminalOutcome;
    }
  | { readonly kind: "interrupted" }
  | { readonly kind: "waiting" };

export type DetailCoverageReason =
  | "retention_gap"
  | "legacy_ownership"
  | "unknown_activity_type"
  | "missing_canonical_linkage"
  | "content_deleted";

export type DetailCoverage =
  | { readonly kind: "complete" }
  | {
      readonly kind: "partial";
      readonly reason: DetailCoverageReason;
    }
  | {
      readonly kind: "unavailable";
      readonly reason: DetailCoverageReason;
    }
  | { readonly kind: "unknown" };

export type PresentationClass =
  | "operator"
  | "task"
  | "external"
  | "timer"
  | "internal"
  | "system"
  | "operational";

export interface TurnInputSummary {
  readonly task_result?: TaskResultPresentation;
  readonly message_id: string;
  readonly preview: string;
  /** Send-time operator attribution; absent for local control and older daemons. */
  readonly actor_display_name?: string;
  readonly presentation_class?: PresentationClass;
  /** Shares the immutable ordering key of this input's operator activity. */
  readonly activity_key?: ActivityKey;
  readonly interjected?: boolean;
}

export interface ConversationTurnSummary {
  readonly turn_id: string;
  readonly key: TurnKey;
  readonly revision: number;
  readonly presentation_class: PresentationClass;
  /** True when the turn's conversation content was deleted; bodies must not
   *  be rehydrated from any local cache. */
  readonly content_deleted?: boolean;
  readonly inputs: readonly TurnInputSummary[];
  readonly inputs_truncated?: boolean;
  readonly execution: ExecutionState;
  /** Canonical turn start; absent on older runtimes. */
  readonly started_at?: string | null;
  readonly completed_at?: string | null;
  /** Authoritative terminal execution duration, independent of brief delivery. */
  readonly duration_ms?: number | null;
  readonly result: ResultState;
  readonly settled: boolean;
  readonly attention: Attention | null;
  readonly detail_coverage: DetailCoverage;
  readonly brief_ids: readonly string[];
}

/** Impact scope preview for deleting one turn's content. Body-free. */
export interface TurnContentDeletionPreview {
  readonly agent_id: string;
  readonly turn_id: string;
  readonly turn_index: number;
  readonly revision: number;
  readonly input_count: number;
  readonly brief_count: number;
  readonly tool_execution_count: number;
  readonly transcript_count: number;
  readonly already_deleted: boolean;
  readonly content_deleted_at: string | null;
  readonly derived_handling: readonly string[];
}

/** Deletion outcome; idempotent retries keep the first timestamp. */
export interface TurnContentDeletion {
  readonly agent_id: string;
  readonly turn_id: string;
  readonly turn_index: number;
  readonly revision: number;
  readonly content_deleted_at: string;
  readonly already_deleted: boolean;
  readonly removed_evidence: number;
  readonly invalidated_episodes: number;
}

/** Withdrawal outcome for unexecuted operator input; retries are terminal. */
export interface InputWithdrawal {
  readonly agent_id: string;
  readonly message_id: string;
  readonly withdrawn_at: string;
  readonly first_withdrawal: boolean;
}

/** Outcome of discarding one pending queue message (#5859). */
export interface QueueMessageDiscard {
  readonly agent_id: string;
  readonly message_id: string;
  /** `withdrawn` for operator input (body deleted), `dropped` otherwise. */
  readonly status: string;
  readonly discarded_at: string;
  /** False for idempotent retries that found the terminal marker. */
  readonly first_discard: boolean;
  readonly reason: string;
}

export interface ActivityItem {
  readonly id: string;
  readonly key: ActivityKey;
  readonly revision: number;
  readonly summary: string;
}

export type ConversationActivity =
  | {
      readonly kind: "operator";
      readonly id: string;
      readonly key: ActivityKey;
      readonly revision: number;
      readonly summary: string;
    }
  | {
      readonly kind: "assistant";
      readonly id: string;
      readonly key: ActivityKey;
      readonly revision: number;
      readonly summary: string;
    }
  | {
      readonly kind: "tool";
      readonly id: string;
      readonly key: ActivityKey;
      readonly revision: number;
      readonly summary: string;
    }
  | {
      readonly kind: "wait";
      readonly id: string;
      readonly key: ActivityKey;
      readonly revision: number;
      readonly summary: string;
    }
  | {
      readonly kind: "error";
      readonly id: string;
      readonly key: ActivityKey;
      readonly revision: number;
      readonly summary: string;
    }
  | ModelRequestActivity
  | ModelSwitchActivity;

/** Bounded, credential-free status of one projected model request. */
export type ModelRequestStatus =
  | "in_flight"
  | "succeeded"
  | "failed"
  | "aborted"
  | "unfinished";

/**
 * One provider request inside a turn. The field set is the #4519 whitelist:
 * no credentials, URLs, headers, raw error bodies, or hidden reasoning.
 */
export interface ModelRequestActivity extends ActivityItem {
  readonly kind: "model_request";
  readonly provider: string;
  readonly model_ref: string;
  readonly dispatch_reason: string;
  readonly status: ModelRequestStatus;
  readonly duration_ms?: number;
  readonly failure_kind?: string;
}

/** One model route switch. Immutable: the switch never bumps its revision. */
export interface ModelSwitchActivity extends ActivityItem {
  readonly kind: "model_switch";
  readonly from_provider: string;
  readonly from_model_ref: string;
  readonly to_provider: string;
  readonly to_model_ref: string;
  readonly reason_category: string;
}

/** Narrows a decoded activity to the model activity kinds. */
export function isModelActivity(
  activity: ConversationActivity,
): activity is ModelRequestActivity | ModelSwitchActivity {
  return activity.kind === "model_request" || activity.kind === "model_switch";
}

export interface ConversationBoundary {
  readonly schema_version: number;
  readonly query_version: number;
  readonly runtime_id: string;
  readonly event_log_epoch: string;
  readonly visibility_scope_id: string;
  readonly snapshot_through_seq: number;
  readonly event_head_seq: number;
  readonly oldest_retained_seq: number;
  readonly snapshot_cursor: ConversationCheckpoint;
}

/**
 * Result of a summary fetch. `summary` is null when the server answered
 * 304 Not Modified for a conditional request; `etag` carries the response
 * ETag when the server provides one.
 */
export interface ConversationSummaryResult {
  readonly summary: ConversationSummaryResponse | null;
  readonly etag: string | null;
}

export interface ConversationSummaryResponse extends ConversationBoundary {
  readonly turns: readonly ConversationTurnSummary[];
  readonly active_turns: readonly ConversationTurnSummary[];
  readonly pending_inputs: readonly PendingInput[];
  readonly next_before_cursor: ConversationHistoryCursor | null;
  readonly has_more: boolean;
  readonly next_after_cursor?: ConversationHistoryCursor | null;
  readonly coverage?: ConversationHistoryCoverage;
}

export interface ConversationHistoryCoverage {
  readonly first_turn_key?: TurnKey | null;
  readonly last_turn_key?: TurnKey | null;
  readonly membership_upper_bound?: TurnKey | null;
  readonly has_older: boolean;
  readonly has_newer: boolean;
  readonly reaches_oldest: boolean;
  readonly reaches_latest: boolean;
}

export type ConversationLocateTarget =
  | { readonly kind: "input"; readonly message_id: string; readonly turn_id: string }
  | { readonly kind: "brief"; readonly brief_id: string; readonly turn_id: string }
  | { readonly kind: "activity"; readonly activity_id: string; readonly turn_id: string; readonly activity_key: ActivityKey; readonly output_selector?: string }
  | { readonly kind: "turn"; readonly turn_id: string; readonly turn_key: TurnKey }
  | { readonly kind: "pending_input"; readonly message_id: string };

export type ConversationLocateResponse =
  | {
      readonly status: "located" | "pending";
      readonly source_ref: string;
      readonly target: ConversationLocateTarget;
      readonly window: ConversationSummaryResponse;
      readonly runtime_id: string;
      readonly event_log_epoch: string;
      readonly visibility_scope_id: string;
      readonly reason: null;
    }
  | {
      readonly status: "source_only";
      readonly source_ref: string;
      readonly reason: string;
      readonly target: ConversationLocateTarget | null;
      readonly window: null;
      readonly runtime_id: string;
      readonly event_log_epoch: string;
      readonly visibility_scope_id: string;
    };

/** A cached bootstrap snapshot plus the ETag that conditional
 * revalidation can present back to the server. */
export interface ConversationSnapshotCacheEntry {
  readonly etag: string | null;
  readonly summary: ConversationSummaryResponse;
}

export interface ConversationActivityResponse extends ConversationBoundary {
  readonly turn: ConversationTurnSummary;
  readonly detail_revision: number;
  readonly activities: readonly ConversationActivity[];
  readonly coverage: DetailCoverage;
  readonly next_before_cursor: ConversationDetailCursor | null;
  readonly has_more: boolean;
}

export type ConversationResetReason =
  | "retention_expired"
  | "cursor_ahead"
  | "replay_limit_exceeded"
  | "schema_version_mismatch"
  | "query_version_mismatch"
  | "event_log_epoch_mismatch"
  | "cursor_rejected"
  | "agent_not_found"
  | "agent_identity_changed"
  | "stream_recovery_failed"
  | "slow_consumer";

export interface BatchBeginMessage {
  readonly type: "batch_begin";
  readonly batch_id: string;
  readonly schema_version: number;
  readonly query_version: number;
  readonly runtime_id: string;
  readonly event_log_epoch: string;
  readonly visibility_scope_id: string;
  readonly from_seq: number;
  readonly through_seq: number;
}

export interface OperatorUpsertMessage {
  readonly type: "operator_upsert";
  readonly input: PendingInput;
}

export interface OperatorRemoveMessage {
  readonly type: "operator_remove";
  readonly message_id: string;
  readonly revision: number;
}

export interface TurnSummaryUpsertMessage {
  readonly type: "turn_summary_upsert";
  readonly turn: ConversationTurnSummary;
}

export interface ActivityUpsertMessage {
  readonly type: "activity_upsert";
  readonly turn_id: string;
  readonly activity: ConversationActivity;
}

export interface DetailInvalidatedMessage {
  readonly type: "detail_invalidated";
  readonly turn_id: string;
  readonly detail_revision: number;
}

export interface CheckpointMessage {
  readonly type: "checkpoint";
  readonly batch_id: string;
  readonly event_log_epoch: string;
  readonly visibility_scope_id: string;
  readonly through_seq: number;
  readonly checkpoint: ConversationCheckpoint;
}

export interface ResetRequiredMessage {
  readonly type: "reset_required";
  readonly reason: ConversationResetReason;
  readonly oldest_retained_seq: number | null;
  readonly event_head_seq: number | null;
  readonly hint: string;
}

export type ConversationMutationMessage =
  | OperatorUpsertMessage
  | OperatorRemoveMessage
  | TurnSummaryUpsertMessage
  | ActivityUpsertMessage
  | DetailInvalidatedMessage;

export type ConversationStreamMessage =
  | BatchBeginMessage
  | ConversationMutationMessage
  | CheckpointMessage
  | ResetRequiredMessage;

export interface ConversationStreamBatch {
  readonly begin: BatchBeginMessage;
  readonly mutations: readonly ConversationMutationMessage[];
  readonly checkpoint: CheckpointMessage;
}

export type ConversationStreamItem =
  | {
      readonly type: "batch";
      readonly batch: ConversationStreamBatch;
    }
  | {
      readonly type: "reset_required";
      readonly reset: ResetRequiredMessage;
    };

export type BriefKind = "ack" | "result" | "failure";

export type BriefContentSource =
  | { readonly kind: "inline" }
  | {
      readonly kind: "transcript_entry";
      readonly entry_id: string;
      readonly relation: "derived_from" | "finalizes" | "excerpt";
    };

export interface BriefRecord {
  readonly id: string;
  readonly agent_id: string;
  readonly workspace_id: string;
  readonly work_item_id?: string;
  readonly turn_index?: number;
  readonly turn_id?: string;
  readonly kind: BriefKind;
  readonly created_at: string;
  readonly content_source: BriefContentSource;
  readonly finalizes_assistant_round_id?: string;
  readonly text: string;
  readonly citations?: readonly {
    readonly url: string;
    readonly title?: string;
  }[];
  readonly created_event_seq?: number;
  readonly attachments: readonly unknown[] | null;
  readonly related_message_id: string | null;
  readonly related_task_id: string | null;
}

export interface ConversationHandshake {
  readonly ok: true;
  readonly protocol: {
    readonly name: string;
    readonly version: number;
  };
  readonly auth: {
    readonly mode: string;
    readonly required: boolean;
  };
  readonly capabilities: readonly string[];
  readonly runtime: Readonly<Record<string, unknown>>;
}

export interface ConversationRequestIdentity {
  readonly remote_id: string;
  readonly agent_id: string;
  readonly generation: number;
}

export interface ConversationScope extends ConversationRequestIdentity {
  readonly runtime_id: string;
  readonly event_log_epoch: string;
  readonly visibility_scope_id: string;
  readonly schema_version: number;
  readonly query_version: number;
}

export interface ConversationStateLimits {
  readonly max_turns: number;
  readonly max_live_turns: number;
  readonly max_pending_inputs: number;
  readonly max_detail_turns: number;
  readonly max_activities_per_turn: number;
}
