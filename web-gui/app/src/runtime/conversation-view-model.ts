import type {
  BriefRecord,
  ConversationBriefLoadState,
  ConversationDetailView,
  ConversationDetailLoadState,
  ConversationHistoryLoadState,
  ConversationStateView,
  ConversationStatus,
  ConversationTurnSummary,
  ExecutionState,
  NoBriefReason,
  PendingInput,
  PresentationClass,
  ResultState,
  ResultUnavailableReason,
  TerminalOutcome,
  Attention,
  TurnInputSummary,
} from "@holon/conversation-sdk";

/**
 * UI-facing projection of one canonical conversation turn. Protocol decoding
 * stays in the SDK; this shape is what rendering components consume.
 */
export interface ConversationTurnGroup {
  readonly turnId: string;
  readonly turnIndex: number;
  readonly revision: number;
  readonly presentationClass: PresentationClass;
  /** True when the turn's conversation content was deleted server-side. */
  readonly contentDeleted?: boolean;
  readonly inputs: readonly TurnInputSummary[];
  readonly inputsTruncated?: boolean;
  readonly execution: ExecutionState;
  readonly startedAt?: string | null;
  readonly completedAt?: string | null;
  readonly durationMs?: number | null;
  readonly result: ResultState;
  readonly settled: boolean;
  readonly attention: Attention | null;
  readonly detailCoverage: ConversationTurnSummary["detail_coverage"];
  readonly briefIds: readonly string[];
  readonly detail: ConversationDetailView | null;
}

export interface ConversationSessionModel {
  readonly status: ConversationStatus;
  readonly view: ConversationStateView | null;
  readonly turns: readonly ConversationTurnGroup[];
  /**
   * Operator prompts submitted from this client whose server echo (pending
   * input or assigned turn input) has not arrived yet. Rendered as a local
   * echo so the sent message never disappears while sync is in flight.
   */
  readonly localPendingPrompts: readonly LocalPendingOperatorPrompt[];
  readonly pendingInputs: readonly PendingInput[];
  readonly hasMoreHistory: boolean;
  readonly historyState: ConversationHistoryLoadState;
  readonly briefs: ReadonlyMap<string, BriefRecord>;
  readonly briefLoadStates: ReadonlyMap<string, ConversationBriefLoadState>;
  readonly detailLoadStates: ReadonlyMap<string, ConversationDetailLoadState>;
  /** Turn currently executing, if any. */
  readonly activeTurn: ConversationTurnGroup | null;
  /** True while the turn list itself is not yet materialized. */
  readonly bootstrapLoading: boolean;
}

export interface BuildConversationSessionModelInput {
  /** An explicitly located canonical turn must not be hidden as background-only. */
  readonly locatedTurnId?: string;
  readonly status: ConversationStatus;
  readonly view: ConversationStateView | null;
  readonly historyState: ConversationHistoryLoadState;
  /** Client-echoed prompts for this agent, already server-deduped upstream. */
  readonly localPendingPrompts?: readonly LocalPendingOperatorPrompt[];
  readonly briefs: ReadonlyMap<string, BriefRecord>;
  readonly briefLoadStates: ReadonlyMap<string, ConversationBriefLoadState>;
  readonly detailLoadStates: ReadonlyMap<string, ConversationDetailLoadState>;
}

/** Render shape of a locally echoed operator prompt. */
export interface LocalPendingOperatorPrompt {
  readonly clientId: string;
  readonly text: string;
  readonly senderName?: string;
  readonly createdAt: string;
  readonly attachmentCount?: number;
  /** Server message id once the enqueue is accepted; enables echo dedupe. */
  readonly messageId?: string;
}

export function buildConversationSessionModel(
  input: BuildConversationSessionModelInput,
): ConversationSessionModel {
  const view = input.view;
  const turns: ConversationTurnGroup[] =
    view?.turns.map((turn) => ({
      turnId: turn.turn_id,
      turnIndex: turn.key.turn_index,
      revision: turn.revision,
      presentationClass: turn.presentation_class,
      contentDeleted: turn.content_deleted,
      inputs: turn.inputs,
      inputsTruncated: turn.inputs_truncated,
      execution: turn.execution,
      startedAt: turn.started_at,
      completedAt: turn.completed_at,
      durationMs: turn.duration_ms,
      result: turn.result,
      settled: turn.settled,
      attention: turn.attention,
      detailCoverage: turn.detail_coverage,
      briefIds: turn.brief_ids,
      detail: view.details.find((detail) => detail.turn_id === turn.turn_id) ?? null,
    })) ?? [];
  turns.sort((left, right) =>
    left.turnIndex - right.turnIndex ||
    left.turnId.localeCompare(right.turnId),
  );
  const activeTurn =
    [...turns].reverse().find((turn) => turn.execution.kind === "active") ?? null;
  const serverEchoedMessageIds = new Set([
    ...(view?.pending_inputs ?? []).map((input) => input.message_id),
    ...turns.flatMap((turn) => turn.inputs.map((assigned) => assigned.message_id)),
  ]);
  return {
    status: input.status,
    view,
    // Task receipts that never triggered a model turn (reducer-only result,
    // no brief, no attention) update runtime state without anything to show.
    // Keep them in the canonical view and input deduplication, out of chat
    // history. Receipts with a linked reply or an explicit non-runtime-only
    // provenance stay visible, as do failures that may need operator action.
    turns: turns.filter((turn) => turn.turnId === input.locatedTurnId || !(turn.presentationClass === "task"
      && turn.execution.kind === "terminal" && turn.execution.outcome === "completed"
      && turn.settled && !turn.attention && turn.briefIds.length === 0
      && turn.result.kind === "none" && turn.result.reason.kind === "reducer_only"
      && turn.inputs.every((input) => input.task_result === undefined
        || (input.task_result.status === "completed" && input.task_result.response_message_id == null
          && input.task_result.runtime_only !== false)))),
    localPendingPrompts: (input.localPendingPrompts ?? []).filter(
      (entry) => entry.messageId === undefined || !serverEchoedMessageIds.has(entry.messageId),
    ),
    pendingInputs: (view?.pending_inputs ?? []).filter(
      (input) => !turns.some((turn) => turn.inputs.some((assigned) => assigned.message_id === input.message_id)),
    ),
    hasMoreHistory: view?.has_more ?? false,
    historyState: input.historyState,
    briefs: input.briefs,
    briefLoadStates: input.briefLoadStates,
    detailLoadStates: input.detailLoadStates,
    activeTurn,
    // The SDK emits a scope-less empty view object before the first
    // bootstrap (and after a stream reset clears state). Only a scoped view
    // carries renderable content, so a scope-less view must render the
    // loading state too; otherwise a cold cache miss shows a blank pane
    // behind the sync banner while the network bootstrap is in flight.
    bootstrapLoading:
      (input.status.kind === "loading" || input.status.kind === "idle") &&
      view?.scope == null,
  };
}

/**
 * Result presentation classifier shared by turn rendering: separates "a
 * deliverable result exists" from terminal-without-result states that need
 * distinct affordances.
 */
export type TurnResultPresentation =
  | { readonly kind: "pending" }
  | { readonly kind: "deleted" }
  | { readonly kind: "available"; readonly briefIds: readonly string[] }
  | {
      readonly kind: "terminal_without_result";
      readonly outcome: TerminalOutcome;
      readonly reason?: NoBriefReason;
    }
  | {
      readonly kind: "unavailable";
      readonly reason: ResultUnavailableReason;
      readonly retryable: boolean;
    };

export function turnResultPresentation(
  turn: ConversationTurnGroup,
): TurnResultPresentation {
  if (turn.contentDeleted === true || turn.result.kind === "deleted") {
    return { kind: "deleted" };
  }
  if (turn.briefIds.length > 0) {
    return { kind: "available", briefIds: turn.briefIds };
  }
  if (turn.result.kind === "unavailable") {
    return {
      kind: "unavailable",
      reason: turn.result.reason,
      retryable: turn.result.retryable,
    };
  }
  if (turn.result.kind === "pending") {
    // Terminal execution with a still-pending result record: the brief may
    // arrive shortly after terminal; render an explicit waiting state.
    return { kind: "pending" };
  }
  if (turn.execution.kind === "active") return { kind: "pending" };
  if (turn.result.kind === "none") {
    return {
      kind: "terminal_without_result",
      outcome: turn.execution.outcome,
      reason: turn.result.reason,
    };
  }
  return { kind: "terminal_without_result", outcome: turn.execution.outcome };
}

/** Execution state is independent of Brief arrival and loading. */
export function turnExecutionPresentation(turn: ConversationTurnGroup) {
  if (turn.contentDeleted === true || turn.result.kind === "deleted") return "completed";
  if (turn.execution.kind === "active") return "running";
  if (
    turn.execution.outcome === "aborted"
    || turn.execution.outcome === "interrupted"
    || turn.attention?.kind === "interrupted"
  ) return "interrupted";
  if (turn.execution.outcome === "deferred_to_fallback") return "recovering";
  if (turn.attention?.kind === "failed" || turn.execution.outcome !== "completed") return "failed";
  if (turn.attention?.kind === "waiting") return "waiting";
  if (turn.result.kind !== "unavailable" && (turn.result.kind === "pending" || !turn.settled)) return "waitingResult";
  return "completed";
}
