import { useCopyText } from "../../components/ClipboardProvider";
import {
  conversationTimelineEntries,
  operatorActivityIsRepresented,
} from "../../runtime/conversation-timeline-entries";
import { inputInspectorActivity, inputPresentation, taskResultFailureReason, taskResultPreview } from "../../runtime/conversation-input";
import { TurnElapsedTime } from "./TurnElapsedTime";
import {
  ArrowLeftRight,
  Bot,
  ChevronDown,
  ChevronRight,
  CircleAlert,
  Check,
  Copy,
  Clock,
  Cpu,
  LoaderCircle,
  RefreshCw,
  Unplug,
  User,
  MessageSquare,
  Wrench,
  ExternalLink,
  GitBranch,
  Trash2,
} from "lucide-react";
import { Fragment, memo, useEffect, useMemo, useState, useRef, useId, type ReactNode } from "react";
import { useTranslation } from "react-i18next";

import type {
  BriefRecord,
  ConversationActivity,
  ConversationBriefLoadState,
  ConversationDetailLoadState,
  PendingInput,
  TurnContentDeletion,
  TurnContentDeletionPreview,
  TurnInputSummary,
} from "@holon/conversation-sdk";
import { TurnDeleteDialog } from "./TurnDeleteDialog";

import type { LocalPendingOperatorPrompt } from "../../runtime/conversation-view-model";
import { MarkdownContent } from "../../components/MarkdownContent";
import { EmptyState } from "../../components/ui/EmptyState";
import type { AgentTimelineActivity, TaskSummary, ToolExecutionDetailState } from "../../runtime/types";
import { toolExecutionPresentation } from "../../runtime/tool-execution-presentation";
import {
  turnResultPresentation,
  turnExecutionPresentation,
  type ConversationSessionModel,
  type ConversationTurnGroup,
} from "../../runtime/conversation-view-model";

export interface ConversationTimelineActions {
  /** Persisted execution is not proof of current execution without State. */
  historyOnly?: boolean;
  locatedAnchor?: string;
  /** Expand the precise target before the parent attempts DOM positioning. */
  revealTarget?: { readonly anchor: string; readonly turnId?: string };
  onOpenWorkItemId?: (workItemId: string) => void;
  onOpenTask?: (task: TaskSummary) => void;
  onLoadBrief: (briefId: string) => void;
  onLoadDetail: (turnId: string) => void;
  onLoadOlderActivities: (turnId: string) => void;
  onRetry: () => void;
  /** Resolves the full message text for expansion and copy; the conversation read
   *  model only carries byte-bounded previews. */
  onLoadMessageText?: (messageId: string) => Promise<string | null>;
  onInspectActivity?: (activity: AgentTimelineActivity) => void;
  onLoadToolDetail?: (id: string, revision: number) => void;
  toolDetails?: Record<string, ToolExecutionDetailState>;
  selectedActivityId?: string;
  briefRecord: (briefId: string) => BriefRecord | null;
  briefLoadState: (briefId: string) => ConversationBriefLoadState | null;
  detailLoadState: (turnId: string) => ConversationDetailLoadState;
  /** Optional turn content deletion wiring; absent hides the entry. */
  onPreviewTurnDeletion?: (turnId: string) => Promise<TurnContentDeletionPreview | null>;
  onDeleteTurnContent?: (turnId: string, expectedRevision: number) => Promise<TurnContentDeletion | null>;
}

export interface ConversationTimelineProps extends ConversationTimelineActions {
  model: ConversationSessionModel;
}

/**
 * Canonical turn-based conversation surface. Renders one card per
 * ConversationTurnGroup: assigned inputs, retained briefs, and on-demand
 * activity detail. Protocol state stays in the SDK; this component is a pure
 * projection over ConversationSessionModel.
 */
export const ConversationTimeline = memo(function ConversationTimeline({
  model,
  ...actions
}: ConversationTimelineProps) {
  const { t } = useTranslation();
  const status = model.status;
  const operatorInputs = model.pendingInputs.filter((input) => input.presentation_class === "operator");
  const backgroundInputs = model.pendingInputs.filter((input) => input.presentation_class !== "operator");
  return (
    <div className="conversation-timeline" aria-label={t("agent.conversationAria")}>
      {model.turns.map((turn, index) => (
        <Fragment key={`${model.view?.scope?.remote_id}:${model.view?.scope?.agent_id}:${model.view?.scope?.event_log_epoch}:${turn.turnId}`}>
          {index === model.turns.length - 1 ? <PendingEvents inputs={backgroundInputs} actions={actions} /> : null}
          <ConversationTurnCard turn={turn} syncing={status.kind !== "ready" || model.view?.reset_reason != null} {...actions} />
        </Fragment>
      ))}
      {model.turns.length === 0 ? <PendingEvents inputs={backgroundInputs} actions={actions} /> : null}
      {/* Server-queued operator inputs come first; local echoes stay below them so
          the newest submission never reorders above older queued prompts. */}
      {operatorInputs.length > 0 ? (
        <div className="conversation-pending-inputs" aria-label={t("agentPage.pendingInputs")}>
          {operatorInputs.map((input) => (
            <PendingInputChip key={input.message_id} input={input} />
          ))}
        </div>
      ) : null}
      {model.localPendingPrompts.length > 0 ? (
        <div className="conversation-pending-inputs" aria-label={t("agentPage.pendingSending")}>
          {model.localPendingPrompts.map((prompt) => (
            <LocalPendingPromptChip key={prompt.clientId} prompt={prompt} />
          ))}
        </div>
      ) : null}
      {!model.bootstrapLoading &&
      model.turns.length === 0 &&
      model.localPendingPrompts.length === 0 &&
      model.pendingInputs.length === 0 &&
      (status.kind === "ready" || status.kind === "reconnecting") ? (
        <EmptyState
          className="conversation-empty"
          icon="↵"
          title={t("agent.noActivity")}
          description={t("agent.conversationEmpty")}
        />
      ) : null}
      {model.bootstrapLoading ? (
        <div className="conversation-loading" role="status" aria-label={t("common.loading")}>
          <LoaderCircle size={24} className="is-spinning" />
          <span>{t("common.syncing")}</span>
        </div>
      ) : null}
    </div>
  );
});

/** Connection notices occupy a permanent row outside the scrolling transcript. */
export function ConversationSyncStatus({ model, onRetry, backgroundAccessCheck = false }: Pick<ConversationTimelineProps, "model" | "onRetry"> & { backgroundAccessCheck?: boolean }) {
  const { t } = useTranslation();
  const status = model.status;
  return (
    <div className="conversation-sync-status">
      {!backgroundAccessCheck && (status.kind === "loading" || status.kind === "paused") && model.view ? (
        <div className="conversation-status-banner" role="status">
          <RefreshCw size={14} /><span>{t("agentPage.conversationSyncing")}</span>
        </div>
      ) : null}
      {status.kind === "reconnecting" ? (
        <div className="conversation-status-banner is-reconnecting" role="status">
          <Unplug size={14} />
          <span>{t("agentPage.conversationReconnecting", { attempt: status.attempt })}</span>
        </div>
      ) : null}
      {status.kind === "unsupported" ? (
        <div className="conversation-status-banner is-error" role="alert">
          <CircleAlert size={14} />
          <span>{t("agentPage.conversationUnsupported")}</span>
        </div>
      ) : null}
      {status.kind === "recoverable_error" || status.kind === "terminal_error" ? (
        <div className="conversation-status-banner is-error" role="alert">
          <CircleAlert size={14} />
          <span>{t("agentPage.conversationError")}</span>
          <button type="button" onClick={onRetry}>
            <RefreshCw size={13} />
            {t("agentPage.retry")}
          </button>
        </div>
      ) : null}
    </div>
  );
}

type TaskResultActions = Pick<ConversationTimelineActions, "onInspectActivity" | "onOpenTask">;

function PendingEvents({ inputs, actions }: { inputs: readonly PendingInput[]; actions: TaskResultActions }) {
  const { t } = useTranslation();
  if (inputs.length === 0) return null;
  return (
    <details className="conversation-pending-events" aria-label={t("agentPage.pendingEvents")}>
      <summary><ChevronRight size={13} /><Clock size={13} />
        <span>{t("agentPage.pendingEvents")}</span><span className="conversation-pending-count">{inputs.length}</span>
      </summary>
      <div className="conversation-pending-event-list">
        {inputs.map((input) => {
          const text = input.task_result?.summary ?? inputPresentation(input.preview).summary;
          return (
            <details key={input.message_id} className="conversation-pending-event"
              data-conversation-anchor={`input:${input.message_id}`}>
              <summary>
                <Bot size={13} />
                <span className="conversation-pending-event-source">{t(input.presentation_class
                  ? `agentPage.turnSource.${input.presentation_class}` : "agentPage.pendingSourceUnknown")}</span>
                <span className="conversation-pending-event-preview">{text.split("\n")[0].slice(0, 180)}</span>
                <ChevronRight size={12} />
              </summary>
              <div className="conversation-input-status">
                {t(input.state === "assigning" ? "agentPage.pendingAssigning" : "agentPage.pendingQueued")}
                {input.created_at ? <time dateTime={input.created_at}>{new Date(input.created_at).toLocaleString()}</time> : null}
              </div>
              {input.task_result ? <TaskResultRow input={input} timestamp={input.created_at} actions={actions} />
                : <ConversationEventInput input={input} source={input.presentation_class ?? "external"} onInspectActivity={actions.onInspectActivity} />}
            </details>
          );
        })}
      </div>
    </details>
  );
}

/** A client process row: the canonical record remains a turn input. */
export function TaskResultRow({ input, timestamp, actions = {} }: {
  input: TurnInputSummary; timestamp?: string | null;
  actions?: TaskResultActions;
}) {
  const { t } = useTranslation();
  const result = input.task_result;
  if (!result) return null;
  const source = result.response_message_id
    ? { message_id: result.response_message_id, preview: "", created_at: timestamp ?? undefined }
    : input;
  return <div className={`conversation-task-result-row is-${result.status}`}
    data-conversation-anchor={`input:${input.message_id}`}>
    <div className="conversation-task-result-heading">
      <TaskResultLabel input={input} /><InputTimestamp timestamp={timestamp} />
    </div>
    {!result.response_message_id && result.preview ? <p className="conversation-task-result-preview">{taskResultPreview(result.preview)}</p> : null}
    {result.task_id && actions.onOpenTask ? <button type="button" className="conversation-event-link"
      onClick={() => actions.onOpenTask?.({
        id: result.task_id, kind: "", status: result.status, summary: result.summary ?? "",
      })}>
      {t("agentPage.openTaskResult")}
    </button> : null}
    <button type="button" className="conversation-event-link" disabled={!actions.onInspectActivity}
      onClick={() => actions.onInspectActivity?.(inputInspectorActivity(source, "task"))}>
      {t(result.response_message_id ? "agentPage.viewOriginalReply" : "agentPage.openEventDetail")}<ExternalLink size={13} />
    </button>
  </div>;
}

function TaskResultLabel({ input, showReason = false }: { input: TurnInputSummary; showReason?: boolean }) {
  const { t } = useTranslation();
  const result = input.task_result;
  if (!result) return null;
  const failed = result.status === "failed" || result.status === "interrupted";
  const label = result.response_message_id && result.status === "completed" ? t("agentPage.taskReplyReceived")
    : t(`agentPage.taskStatus.${result.status}`);
  return <span className={`conversation-task-result-label is-${result.status}`}>
    {failed ? <CircleAlert size={14} /> : result.response_message_id ? <MessageSquare size={14} /> : result.status === "completed" ? <Check size={14} /> : <Clock size={14} />}
    <span className="conversation-task-result-title">{result.summary?.trim() || t(result.response_message_id ? "agentPage.taskReplyReceived" : "agentPage.turnSource.task")}</span>
    <span>{label}</span>
    {showReason && failed && !result.response_message_id && result.preview ? <span className="conversation-task-result-reason">{taskResultFailureReason(result.preview)}</span> : null}
  </span>;
}

function ConversationEventInput({ input, source, onInspectActivity }: {
  input: TurnInputSummary; source: string; onInspectActivity?: ConversationTimelineActions["onInspectActivity"];
}) {
  const { t } = useTranslation();
  const summary = inputPresentation(input.preview).summary;
  return <button type="button" className="conversation-event-link" disabled={!onInspectActivity}
    title={t("agentPage.openEventDetail")} onClick={() => onInspectActivity?.(inputInspectorActivity(input, source))}>
    <span>{summary}</span><ExternalLink size={13} /><span className="sr-only">{t("agentPage.openEventDetail")}</span>
  </button>;
}

function PendingInputChip({ input }: { input: PendingInput }) {
  const { t } = useTranslation();
  return (
    <div className="conversation-pending-chip" data-conversation-anchor={`input:${input.message_id}`}>
      <InputSender input={input} />
      {input.preview ? <MarkdownContent text={parseInputPreview(input.preview)} /> : null}
      <span className="conversation-input-status" role="status">
        <Clock size={12} />
        {t(input.state === "assigning" ? "agentPage.pendingAssigning" : "agentPage.pendingQueued")}
      </span>
    </div>
  );
}

/** Local echo for a prompt this client just submitted; retired once the
 *  server conversation view carries the message. */
function LocalPendingPromptChip({ prompt }: { prompt: LocalPendingOperatorPrompt }) {
  const { t } = useTranslation();
  const senderName = prompt.senderName?.trim();
  return (
    <div className="conversation-pending-chip is-local" data-conversation-anchor={`local-prompt:${prompt.clientId}`}>
      {senderName ? (
        <div className="conversation-input-sender"><User size={12} aria-hidden="true" /><span>{senderName}</span></div>
      ) : null}
      {prompt.text ? <MarkdownContent text={prompt.text} /> : null}
      {prompt.attachmentCount ? (
        <span className="conversation-pending-attachment-count">
          {t("agentPage.promptAttachmentsOnly", { count: prompt.attachmentCount })}
        </span>
      ) : null}
      <span className="conversation-input-status" role="status">
        <LoaderCircle size={12} className="is-spinning" />
        {t("agentPage.pendingSending")}
      </span>
    </div>
  );
}

/**
 * One boundary per executed turn: structured source, index and start time on
 * the left, execution status and duration on the right. Task receipts,
 * commands and errors never appear here; they stay inside the execution
 * details so a failed task cannot masquerade as a failed turn.
 */
function TurnBoundaryHeader({ turn, execution, timingStatus, syncing, onInspectActivity, modelRoute, children }: {
  turn: ConversationTurnGroup;
  execution: string;
  timingStatus: string;
  syncing: boolean;
  onInspectActivity?: ConversationTimelineActions["onInspectActivity"];
  modelRoute?: string;
  children: ReactNode;
}) {
  const { t } = useTranslation();
  const trigger = turn.inputs.find((input) => !input.interjected);
  const sourceLabel = t(`agentPage.turnSource.${turn.presentationClass}`);
  // Shared source semantics: docs/ui/conversation-presentation.md.
  const SourceIcon = {
    operator: User, task: Wrench, external: MessageSquare, timer: Clock,
    internal: GitBranch, system: Bot, operational: Wrench,
  }[turn.presentationClass];
  const source = <SourceIcon size={14} aria-hidden="true" />;
  return (
    <header className="conversation-turn-header">
      {trigger && onInspectActivity ? (
        <button type="button" className="conversation-turn-header-source conversation-turn-source-button"
          title={sourceLabel} aria-label={`${sourceLabel}: ${t("agentPage.openEventDetail")}`}
          onClick={() => onInspectActivity(inputInspectorActivity(trigger, trigger.presentation_class ?? turn.presentationClass))}>
          {source}
        </button>
      ) : <span className="conversation-turn-header-source" title={sourceLabel} role="img" aria-label={sourceLabel}>{source}</span>}
      <span className="conversation-turn-header-index">#{turn.turnIndex}</span>
      {modelRoute ? (
        <span className="conversation-turn-header-route" title={t("agentPage.modelActivity.turnRoute")}>
          <Cpu size={12} aria-hidden="true" />
          <span>{modelRoute}</span>
        </span>
      ) : null}
      <InputTimestamp timestamp={turn.startedAt} />
      <span className="conversation-turn-header-actions">
        {timingStatus !== "completed" ? (
          <span className={`conversation-turn-header-status is-${execution}`}>
            {execution === "running" && !syncing ? <LoaderCircle size={12} className="is-spinning" aria-hidden="true" /> : null}
            {t(`agentPage.turnTimingStatus.${timingStatus}`)}
          </span>
        ) : null}
        {timingStatus !== "syncing" && timingStatus !== "unconfirmed" && timingStatus !== "waiting" && timingStatus !== "waitingResult"
          ? <TurnElapsedTime turn={turn} />
          : null}
        {children}
      </span>
    </header>
  );
}

const ConversationTurnCard = memo(function ConversationTurnCard({
  turn,
  syncing,
  ...actions
}: { turn: ConversationTurnGroup; syncing: boolean } & ConversationTimelineActions) {
  const { t } = useTranslation();
  const detailId = useId();
  const detailRef = useRef<HTMLDivElement>(null);
  const [manualExpanded, setManualExpanded] = useState<boolean | null>(null);
  const [readingDetail, setReadingDetail] = useState(false);
  const [deleteDialogOpen, setDeleteDialogOpen] = useState(false);
  const wasActive = useRef(turn.execution.kind === "active");
  const presentation = turnResultPresentation(turn);
  const execution = turnExecutionPresentation(turn);
  const isDeleted = presentation.kind === "deleted";
  // The entry means "this turn's content can be previewed for deletion",
  // not "the server will surely accept the DELETE": `settled` is the
  // result-settlement bit, not a deletion gate, so terminal turns with an
  // unsettled but readable result brief still show it. Preview happens on
  // click, and the DELETE transaction enforces turn-active and revision
  // conflicts, rejecting without partial deletion.
  const turnDeletionAvailable = actions.onPreviewTurnDeletion !== undefined
    && actions.onDeleteTurnContent !== undefined
    && turn.execution.kind === "terminal"
    && turn.contentDeleted !== true
    && presentation.kind !== "deleted";
  const detailState = actions.detailLoadState(turn.turnId);
  const briefReady = turn.briefIds.every((id) => actions.briefRecord(id) !== null);
  const hasReadableBrief = turn.briefIds.length > 0 && briefReady;
  const showExecutionNotice = !isDeleted
    && execution !== "running" && execution !== "completed"
    && !(execution === "waitingResult" && hasReadableBrief);
  const awaitingResult = !isDeleted && (
    (execution === "waitingResult" && !hasReadableBrief)
    || (turn.briefIds.length > 0 && !briefReady)
  );
  const timingStatus = isDeleted ? "completed"
    : actions.historyOnly && turn.execution.kind === "active" ? "unconfirmed"
    : syncing && turn.execution.kind === "active" ? "syncing"
    : execution === "waitingResult" && hasReadableBrief ? "completed"
    : execution !== "running" && turn.briefIds.length > 0 && !briefReady && turn.execution.kind === "terminal" && turn.execution.outcome === "completed"
      ? "loadingResult" : execution;
  // Keep live process visible until a readable result arrives, then snap closed
  // with .is-instant (transition: none) so the brief never shifts upward mid-read.
  const autoExpanded = execution === "running" || (wasActive.current && awaitingResult);
  const justCompletedLive = wasActive.current && !autoExpanded && manualExpanded === null;
  const initialInputs = turn.inputs.filter((input) => !input.interjected);
  const interjections = turn.inputs.filter((input) => input.interjected);
  // Only non-task interjections (operator steering / external wakes) render inline
  // when a turn is folded; mid-turn task receipts stay hidden behind the toggle.
  const visibleCollapsedInterjections = interjections.filter((input) => !input.task_result);
  const taskInputs = initialInputs.filter((input) => input.task_result);
  const operatorInputs = initialInputs.filter((input) => !input.task_result
    && (input.presentation_class ?? turn.presentationClass) === "operator");
  const eventInputs = initialInputs.filter((input) => !input.task_result
    && (input.presentation_class ?? turn.presentationClass) !== "operator");
  const failedTaskCount = taskInputs.filter((input) => input.task_result
    && ["failed", "interrupted"].includes(input.task_result.status)).length;
  const cancelledTaskCount = taskInputs.filter((input) => input.task_result?.status === "cancelled").length;
  const runtimeResultOnly = taskInputs.length > 0 && visibleCollapsedInterjections.length === 0
    && (taskInputs.some((input) => input.task_result?.runtime_only === true)
      || (turn.result.kind === "none" && turn.result.reason.kind === "reducer_only"));
  const isRuntimeTaskBrief = (id: string) => {
    const brief = actions.briefRecord(id);
    return brief !== null && turn.inputs.some((input) => input.task_result && (
      (input.task_result.runtime_only !== false && brief.related_task_id === input.task_result.task_id)
      || (input.task_result.runtime_only === true && brief.related_message_id === input.message_id)
    ));
  };
  const responseBriefIds = turn.briefIds.filter((id) => actions.locatedAnchor === `brief:${id}` || !isRuntimeTaskBrief(id));
  const deduplicatedBriefs = deduplicateTurnResponseBriefs(
    responseBriefIds,
    actions.briefRecord,
    actions.locatedAnchor,
  );
  // Observed routing only: configured intent is not proof of the route used.
  const modelRoute = useMemo(
    () => (turn.detail ? turnModelRoute(turn.detail.activities) : undefined),
    [turn.detail],
  );

  // Reveal anchors must open the execution details for machine inputs; the
  // operator bubbles above them are always visible without expansion.
  const revealNeedsExpansion = turn.inputs.some((input) => `input:${input.message_id}` === actions.revealTarget?.anchor
    && (input.interjected || input.task_result
      || (input.presentation_class ?? turn.presentationClass) !== "operator"));
  const revealTarget = actions.revealTarget?.turnId === turn.turnId
    && (actions.revealTarget.anchor.startsWith("activity:") || revealNeedsExpansion);
  const expanded = revealTarget || (manualExpanded ?? (autoExpanded || readingDetail));
  const [mounted, setMounted] = useState(expanded);
  const compact = !expanded && turn.execution.kind === "terminal" && execution === "completed"
    && operatorInputs.length === 0 && visibleCollapsedInterjections.length === 0 && responseBriefIds.length === 0
    && !turn.inputsTruncated && presentation.kind !== "unavailable";

  useEffect(() => {
    if (turn.execution.kind === "active") wasActive.current = true;
  }, [turn.execution.kind]);
  useEffect(() => {
    if (revealTarget) setManualExpanded(true);
  }, [revealTarget]);
  useEffect(() => {
    if (expanded) {
      setMounted(true);
      return;
    }
    const timer = window.setTimeout(() => setMounted(false), 240);
    return () => window.clearTimeout(timer);
  }, [expanded]);
  useEffect(() => {
    if (!syncing && expanded && (turn.detail === null || turn.detail.invalidated)
      && presentation.kind !== "deleted"
      && detailState.kind !== "loading" && detailState.kind !== "error") {
      actions.onLoadDetail(turn.turnId);
    }
  }, [syncing, expanded, turn.detail, detailState.kind, turn.turnId, presentation.kind, actions.onLoadDetail]);
  useEffect(() => {
    const updateReading = () => {
      const node = detailRef.current;
      const selection = window.getSelection();
      const isExecutionContent = (target: Node | null) => {
        const element = target instanceof Element ? target : target?.parentElement;
        return node?.contains(target) && !element?.closest(".conversation-interjection");
      };
      setReadingDetail(Boolean(node && (
        isExecutionContent(document.activeElement) ||
        (selection && !selection.isCollapsed && isExecutionContent(selection.anchorNode))
      )));
    };
    document.addEventListener("selectionchange", updateReading);
    document.addEventListener("focusin", updateReading);
    return () => {
      document.removeEventListener("selectionchange", updateReading);
      document.removeEventListener("focusin", updateReading);
    };
  }, []);

  const processStepCount = useMemo(() => {
    if (!turn.detail) return 0;
    const readableBriefs = turn.briefIds.flatMap((id) => {
      const record = actions.briefRecord(id);
      return record ? [record.text] : [];
    });
    return deduplicateWaitActivities(
      executionProcessActivities(
        turn.detail.activities,
        readableBriefs,
        turn.execution.kind === "terminal",
        turn.inputs,
      ),
    ).length + taskInputs.length;
  }, [turn.detail, turn.briefIds, turn.execution.kind, turn.inputs, taskInputs.length, actions]);

  return (
    <section className={`conversation-turn is-${execution}${compact ? " is-compact" : ""}`} data-turn-id={turn.turnId}
      data-conversation-anchor={`turn:${turn.turnId}`}
      aria-label={t("agentPage.turnAria", { index: turn.turnIndex })}>
      <TurnBoundaryHeader turn={turn} execution={execution} timingStatus={timingStatus} syncing={syncing || actions.historyOnly === true}
        onInspectActivity={actions.onInspectActivity} modelRoute={modelRoute}>
        {turnDeletionAvailable ? (
          <button type="button" className="conversation-turn-delete"
            title={t("agentPage.turnDeleteAction")} aria-label={t("agentPage.turnDeleteAction")}
            onClick={() => setDeleteDialogOpen(true)}>
            <Trash2 size={14} aria-hidden="true" />
          </button>
        ) : null}
        <button type="button" className={`conversation-detail-toggle ${expanded ? "is-expanded" : ""}`}
          data-conversation-anchor={`process:${turn.turnId}`} aria-expanded={expanded} aria-controls={detailId}
          aria-label={t(expanded ? "agentPage.hideExecutionProcess" : "agentPage.executionDetails")}
          title={t(expanded ? "agentPage.hideExecutionProcess" : "agentPage.executionProcess")}
          onClick={() => setManualExpanded(!expanded)}>
          {!compact && !expanded && processStepCount > 0 ? (
            <span className="conversation-step-count" aria-hidden="true">
              {t("agentPage.collapsedStepsSummary", { count: processStepCount })}
            </span>
          ) : null}
          <ChevronRight size={16} className="conversation-disclosure-chevron" aria-hidden="true" />
        </button>
      </TurnBoundaryHeader>
      {operatorInputs.map((input) => (
        <ConversationInputLine key={input.message_id} input={input} onLoadMessageText={actions.onLoadMessageText} />
      ))}
      <div className={runtimeResultOnly ? "conversation-process" : "conversation-response"}>
        {expanded && taskInputs.length > 0 ? <div className="conversation-task-summary">
          {taskInputs.length > 0 ? <span>{t("agentPage.executionTaskResults", { count: taskInputs.length })}</span> : null}
          {failedTaskCount > 0 ? (
            <span className="conversation-task-failure-hint">
              <CircleAlert size={13} />
              {t("agentPage.executionFailedTasks", { count: failedTaskCount })}
            </span>
          ) : null}
          {cancelledTaskCount > 0 ? (
            <span className="conversation-task-cancelled-hint">
              {t("agentPage.executionCancelledTasks", { count: cancelledTaskCount })}
            </span>
          ) : null}
        </div> : null}
        {turn.inputsTruncated ? <div className="conversation-detail-notice">{t("agentPage.inputsTruncated")}</div> : null}
        {visibleCollapsedInterjections.length > 0 ? (
          <div id={detailId} ref={detailRef}>
            <ConversationDetailPanel turn={turn} detailState={detailState} actions={actions} expanded={expanded}
              inputs={[...eventInputs, ...interjections]} taskInputs={taskInputs} />
          </div>
        ) : (
          <div id={detailId} ref={detailRef} className={`conversation-detail-collapse ${expanded ? "is-expanded" : ""}${justCompletedLive ? " is-instant" : ""}`}
            aria-hidden={!expanded} inert={!expanded}>
            <div className="conversation-detail-clip">
              {mounted || expanded ? (
                <ConversationDetailPanel turn={turn} detailState={detailState} actions={actions} expanded={expanded}
                  inputs={[...eventInputs, ...interjections]} taskInputs={taskInputs} />
              ) : null}
            </div>
          </div>
        )}
        {showExecutionNotice ? (
          <div className={`conversation-turn-notice is-${execution}`} role="status">
            {execution === "failed" ? <CircleAlert size={14} /> : <Clock size={14} />}
            {t(`agentPage.executionState.${execution === "waitingResult" && hasReadableBrief ? "finishingResult" : execution}`)}
          </div>
        ) : null}
        {!isDeleted && turn.execution.kind === "terminal" && turn.execution.outcome === "baseline_over_budget" ? (
          <div className="conversation-turn-notice is-error" role="note">{t("agentCreation.budgetFailure")}</div>
        ) : null}
        {deduplicatedBriefs.map((entry) => (
          <ConversationBriefCard
            key={entry.primaryId}
            briefId={entry.primaryId}
            anchorId={entry.anchorId}
            mergedBrief={entry.mergedBrief}
            turnStartedAt={deduplicatedBriefs.length === 1 ? turn.startedAt : undefined}
            actions={actions}
          />
        ))}
        {presentation.kind === "deleted" ? (
          <div className="conversation-turn-notice" role="note">{t("agentPage.turnContentDeleted")}</div>
        ) : null}
        {presentation.kind === "unavailable" ? (
          <div className="conversation-turn-notice is-error" role="note">{t("agentPage.turnResultUnavailable")}</div>
        ) : null}
      </div>
      {deleteDialogOpen && turnDeletionAvailable ? (
        <TurnDeleteDialog
          turn={turn}
          onPreview={actions.onPreviewTurnDeletion!}
          onDelete={actions.onDeleteTurnContent!}
          onClose={() => setDeleteDialogOpen(false)}
        />
      ) : null}
    </section>
  );
});

function InputSender({ input }: { input: TurnInputSummary }) {
  const name = input.actor_display_name?.trim();
  return name ? <div className="conversation-input-sender"><User size={12} aria-hidden="true" /><span>{name}</span></div> : null;
}

/** Same-day messages keep the compact time-only label; older ones carry
 *  their calendar date so cross-day turns stay readable. */
export function formatMessageTimestamp(created: Date): string {
  const now = new Date();
  const sameDay = created.getFullYear() === now.getFullYear()
    && created.getMonth() === now.getMonth()
    && created.getDate() === now.getDate();
  if (sameDay) {
    return created.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  }
  return created.toLocaleString([], created.getFullYear() === now.getFullYear()
    ? { month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit" }
    : { year: "numeric", month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit" });
}

function InputTimestamp({ timestamp }: { timestamp?: string | null }) {
  if (!timestamp) return null;
  const created = new Date(timestamp);
  if (Number.isNaN(created.getTime())) return null;
  return (
    <time dateTime={timestamp} title={created.toLocaleString()}>
      {formatMessageTimestamp(created)}
    </time>
  );
}

/** Operator prompt bubble. Expansion and copy share the same lazy message read. */
export function ConversationInputLine({ input, onLoadMessageText }: {
  input: TurnInputSummary;
  onLoadMessageText?: ConversationTimelineActions["onLoadMessageText"];
}) {
  const { t } = useTranslation();
  const copyText = useCopyText();
  const [copied, setCopied] = useState(false);
  const [disclosure, setDisclosure] = useState<"collapsed" | "loading" | "expanded" | "failed">("collapsed");
  const [fullText, setFullText] = useState<string | null>(null);
  const pending = useRef<Promise<string | null> | null>(null);
  const preview = parseInputPreview(input.preview);
  const canExpand = onLoadMessageText && isInputPreviewTruncated(input.preview);
  const expanded = disclosure === "expanded";
  const loadFullText = async () => {
    if (!canExpand) return null;
    if (fullText) return fullText;
    try {
      pending.current ??= onLoadMessageText(input.message_id);
      const body = await pending.current;
      if (body) setFullText(body);
      return body;
    } catch {
      return null;
    } finally {
      pending.current = null;
    }
  };
  const toggleMessage = async () => {
    if (expanded) return setDisclosure("collapsed");
    setDisclosure("loading");
    setDisclosure(await loadFullText() ? "expanded" : "failed");
  };
  const copyMessage = async () => {
    const body = canExpand ? (await loadFullText()) || preview : preview;
    try { setCopied(await copyText(body)); }
    catch { setCopied(false); }
  };
  return (
    <div className="conversation-input-line" data-conversation-anchor={`input:${input.message_id}`}>
      <InputSender input={input} />
      <MarkdownContent text={expanded && fullText ? fullText : preview} />
      {preview ? (
        <div className="conversation-input-actions">
          {canExpand ? (
            <button type="button" className="conversation-input-toggle" aria-expanded={expanded}
              disabled={disclosure === "loading"} onClick={toggleMessage}>
              {expanded ? t("agentPage.collapseMessage") : disclosure === "loading" ? t("common.loading")
                : disclosure === "failed" ? t("agentPage.retryFullMessage") : t("agentPage.expandMessage")}
            </button>
          ) : null}
          <button type="button" aria-label={t(copied ? "agentPage.messageCopied" : "agentPage.copyMessage")}
            onClick={copyMessage}>
            {copied ? <Check size={13} /> : <Copy size={13} />}
          </button>
        </div>
      ) : null}
    </div>
  );
}

/**
 * Message body previews are serialized MessageBody JSON (internally tagged).
 * Fall back to the raw string for non-JSON or unexpected shapes.
 */
export function parseInputPreview(preview: string): string {
  if (preview.length === 0) return "";
  try {
    const parsed = JSON.parse(preview) as {
      type?: string;
      text?: string;
      value?: unknown;
    };
    if (typeof parsed.text === "string") return parsed.text;
    if (parsed.type === "json" && parsed.value !== undefined) {
      return JSON.stringify(parsed.value, null, 2);
    }
  } catch {
    // Not JSON: treat as plain text preview.
  }
  const truncatedText = parseTruncatedTextBodyPreview(preview);
  if (truncatedText !== undefined) return `${truncatedText}…`;
  return preview;
}

/** Read-model previews are byte-bounded; a recoverable cut means the
 *  displayed text is only a prefix of the original message body. */
export function isInputPreviewTruncated(preview: string): boolean {
  if (preview.length === 0) return false;
  try {
    JSON.parse(preview);
    return false;
  } catch {
    return parseTruncatedTextBodyPreview(preview) !== undefined;
  }
}

const serializedTextBodyPrefix = '{"type":"text","text":"';

/** Recover the readable prefix when the runtime byte-truncates serialized MessageBody JSON. */
function parseTruncatedTextBodyPreview(preview: string): string | undefined {
  if (!preview.startsWith(serializedTextBodyPrefix)) return undefined;
  const encoded = preview.slice(serializedTextBodyPrefix.length);
  // A cut may leave one incomplete JSON escape (at most `\\uXXXX`) or the
  // closing quote without its final object brace. Trim only that bounded tail.
  for (let trim = 0; trim <= Math.min(6, encoded.length); trim += 1) {
    const candidate = encoded.slice(0, encoded.length - trim);
    try {
      const parsed: unknown = JSON.parse(`"${candidate}"`);
      if (typeof parsed === "string") return parsed;
    } catch {
      // Try again after removing one more character from the incomplete tail.
    }
  }
  return undefined;
}

export interface DeduplicatedBriefEntry {
  primaryId: string;
  anchorId: string;
  mergedBrief: BriefRecord | null;
}

function normalizeBriefBodyForDedupe(text: string): string {
  return text.replace(/\r\n/g, "\n").trim();
}

/**
 * Collapse duplicate briefs within a single turn when both carry identical
 * non-empty body text (e.g., a WorkItem completion brief and a turn reply
 * brief with the same summary), while preserving `work_item_id`, citations,
 * attachments, and any deep-linked `locatedAnchor`.
 */
export function deduplicateTurnResponseBriefs(
  briefIds: readonly string[],
  briefRecord: (briefId: string) => BriefRecord | null,
  locatedAnchor?: string,
): DeduplicatedBriefEntry[] {
  const entries: DeduplicatedBriefEntry[] = [];
  const indexByNormalizedText = new Map<string, number>();

  for (const id of briefIds) {
    const record = briefRecord(id);
    if (record === null) {
      entries.push({ primaryId: id, anchorId: id, mergedBrief: null });
      continue;
    }
    const normalized = normalizeBriefBodyForDedupe(record.text);
    const hasAttachments = Boolean(record.attachments && record.attachments.length > 0);
    if (!normalized || hasAttachments) {
      entries.push({ primaryId: id, anchorId: id, mergedBrief: record });
      continue;
    }
    const existingIndex = indexByNormalizedText.get(normalized);
    if (existingIndex === undefined) {
      indexByNormalizedText.set(normalized, entries.length);
      entries.push({ primaryId: id, anchorId: id, mergedBrief: record });
      continue;
    }
    const existing = entries[existingIndex];
    const existingBrief = existing.mergedBrief!;
    const mergedCitations = (() => {
      const a = existingBrief.citations ?? [];
      const b = record.citations ?? [];
      if (a.length === 0 && b.length === 0) return existingBrief.citations;
      const seen = new Set<string>();
      const out = [];
      for (const item of [...a, ...b]) {
        if (!seen.has(item.url)) {
          seen.add(item.url);
          out.push(item);
        }
      }
      return out;
    })();
    entries[existingIndex] = {
      primaryId: existing.primaryId,
      anchorId: locatedAnchor === `brief:${id}` ? id : existing.anchorId,
      mergedBrief: {
        ...existingBrief,
        work_item_id: existingBrief.work_item_id ?? record.work_item_id,
        ...(mergedCitations !== undefined ? { citations: mergedCitations } : {}),
      },
    };
  }
  return entries;
}

function isSameMinuteTimestamp(a?: string | null, b?: string | null): boolean {
  if (!a || !b) return false;
  const da = new Date(a);
  const db = new Date(b);
  if (Number.isNaN(da.getTime()) || Number.isNaN(db.getTime())) return false;
  return (
    da.getFullYear() === db.getFullYear()
    && da.getMonth() === db.getMonth()
    && da.getDate() === db.getDate()
    && da.getHours() === db.getHours()
    && da.getMinutes() === db.getMinutes()
  );
}

const ConversationBriefCard = memo(function ConversationBriefCard({
  briefId,
  anchorId,
  mergedBrief,
  turnStartedAt,
  actions,
}: {
  briefId: string;
  anchorId?: string;
  mergedBrief?: BriefRecord | null;
  turnStartedAt?: string | null;
  actions: ConversationTimelineActions;
}) {
  const { t } = useTranslation();
  const brief = mergedBrief ?? actions.briefRecord(briefId);
  const loadState = actions.briefLoadState(briefId);

  useEffect(() => {
    if (brief === null && loadState === null) {
      actions.onLoadBrief(briefId);
    }
  }, [brief, loadState, briefId, actions]);

  if (brief === null) {
    if (loadState?.kind === "error") {
      return (
        <div className="conversation-brief is-error" role="alert">
          <CircleAlert size={14} />
          <span>{t("agentPage.briefLoadFailed")}</span>
          <button type="button" onClick={() => actions.onLoadBrief(briefId)}>
            <RefreshCw size={13} />
            {t("agentPage.retryBrief")}
          </button>
        </div>
      );
    }
    return (
      <div className="conversation-brief is-loading" role="status">
        <LoaderCircle size={14} className="is-spinning" />
        <span>{t("agentPage.briefLoading")}</span>
      </div>
    );
  }
  return (
    <BriefCardBody
      brief={brief}
      anchorId={anchorId}
      hideTimestamp={isSameMinuteTimestamp(turnStartedAt, brief.created_at)}
      onOpenWorkItemId={actions.onOpenWorkItemId}
    />
  );
});

function BriefCardBody({
  brief,
  anchorId,
  hideTimestamp = false,
  onOpenWorkItemId,
}: {
  brief: BriefRecord;
  anchorId?: string;
  hideTimestamp?: boolean;
  onOpenWorkItemId?: (id: string) => void;
}) {
  const { t } = useTranslation();
  const copyText = useCopyText();
  const [copied, setCopied] = useState(false);
  const created = useMemo(
    () => (brief.created_at ? new Date(brief.created_at) : null),
    [brief.created_at],
  );
  return (
    <article className={`conversation-brief is-${brief.kind}`} data-conversation-anchor={`brief:${anchorId ?? brief.id}`}>
      <MarkdownContent
        text={brief.text}
        citations={brief.citations?.map((citation) => ({
          url: citation.url,
          ...(citation.title === undefined ? {} : { title: citation.title }),
        }))}
        compact={false}
      />
      <div className="conversation-brief-actions">
        {brief.work_item_id && onOpenWorkItemId ? <button type="button" className="conversation-work-link"
          onClick={() => onOpenWorkItemId(brief.work_item_id!)}>{t("currentWork.viewWork")}<ExternalLink size={12} /></button> : null}
        <button type="button" aria-label={t(copied ? "agentPage.copiedReply" : "agentPage.copyReply")}
          onClick={async () => {
            try { setCopied(await copyText(brief.text)); }
            catch { setCopied(false); }
          }}>
          {copied ? <Check size={14} /> : <Copy size={14} />}
        </button>
        {!hideTimestamp && created !== null && !Number.isNaN(created.getTime()) ? (
          <time dateTime={brief.created_at} title={created.toLocaleString()}>
            {formatMessageTimestamp(created)}
          </time>
        ) : null}
      </div>
      {brief.attachments !== null && brief.attachments.length > 0 ? (
        <span className="conversation-brief-attachments">
          {brief.attachments.length}
        </span>
      ) : null}
    </article>
  );
}

function ConversationDetailPanel({
  turn,
  detailState,
  actions,
  expanded = true,
  inputs = [],
  taskInputs = [],
}: {
  taskInputs?: readonly TurnInputSummary[];
  expanded?: boolean;
  inputs?: readonly TurnInputSummary[];
  turn: ConversationTurnGroup;
  detailState: ConversationDetailLoadState;
  actions: ConversationTimelineActions;
}) {
  const { t } = useTranslation();
  const detail = turn.detail;
  const [showEarlier, setShowEarlier] = useState(false);
  useEffect(() => {
    if (actions.revealTarget?.turnId === turn.turnId) setShowEarlier(true);
  }, [actions.revealTarget?.turnId, actions.revealTarget?.anchor, turn.turnId]);
  const inputRow = (input: TurnInputSummary) => {
    // Initial inputs inherit the turn's structured source; unclassed
    // interjections remain operator steering bubbles.
    const source = input.presentation_class ?? (input.interjected ? "operator" : turn.presentationClass);
    return (
      <li className="conversation-interjection" key={input.message_id} data-conversation-anchor={`input:${input.message_id}`}>
        {input.task_result ? <TaskResultRow input={input} actions={actions} /> : source === "operator"
          ? <ConversationInputLine input={input} onLoadMessageText={actions.onLoadMessageText} />
          : <ConversationEventInput input={input} source={source} onInspectActivity={actions.onInspectActivity} />}
      </li>
    );
  };
  const taskRows = expanded ? taskInputs.map((input) => <li key={input.message_id}>
    <TaskResultRow input={input} timestamp={turn.startedAt} actions={actions} />
  </li>) : null;
  // A folded process keeps only operator interjections visible; machine event
  // inputs and task receipts stay behind the disclosure until it is opened.
  const visibleInputs = inputs.filter((input) => expanded
    || (input.interjected && !input.task_result));
  if (detail === null) {
    return <div className="conversation-detail">
      {expanded ? detailState.kind === "error" ? (
        <div className="conversation-detail is-error" role="alert">
          <CircleAlert size={14} /><span>{t("agentPage.detailLoadFailed")}</span>
          <button type="button" onClick={() => actions.onLoadDetail(turn.turnId)}><RefreshCw size={13} />{t("agentPage.retry")}</button>
        </div>
      ) : <div className="conversation-detail is-loading" role="status"><LoaderCircle size={14} className="is-spinning" /><span>{t("agentPage.detailLoading")}</span></div> : null}
      <ol className="conversation-activities">{taskRows}{visibleInputs.map(inputRow)}</ol>
    </div>;
  }
  const rawActivities = executionProcessActivities(
    detail.activities,
    turn.briefIds.flatMap((id) => {
      const brief = actions.briefRecord(id);
      return brief ? [brief.text] : [];
    }),
    turn.execution.kind === "terminal",
    turn.inputs,
  );
  const activities = deduplicateWaitActivities(rawActivities);
  const visibleWindow = 8;
  const hiddenEarlierCount = Math.max(0, activities.length - visibleWindow);
  const isLiveActive = turn.execution.kind === "active" && !actions.historyOnly;
  const onlyResult = activities.length === 0 && detail.activities.some((activity) =>
    activity.kind === "assistant" && summarizeActivity(activity).display.trim().length > 0)
    && !detail.has_more && !detail.truncated;
  return (
    <div className="conversation-detail">
      {expanded && detail.invalidated ? (
        <div className="conversation-detail-invalidated" role="status">
          <span>{t("agentPage.detailStale")}</span>
          <button type="button" onClick={() => actions.onLoadDetail(turn.turnId)}>
            <RefreshCw size={13} />
            {t("common.refresh")}
          </button>
        </div>
      ) : null}
      {expanded && detail.truncated ? (
        <div className="conversation-detail-notice">{t("agentPage.detailTruncated")}</div>
      ) : null}
      {expanded && detail.has_more && detail.next_before_cursor !== null ? (
        <button
          type="button"
          className="conversation-detail-older"
          onClick={() => { setShowEarlier(true); actions.onLoadOlderActivities(turn.turnId); }}
        >
          <ChevronUpLoadMore />
          <span>{t("agentPage.loadOlderActivities")}</span>
        </button>
      ) : null}
      {expanded && !showEarlier && hiddenEarlierCount > 0 ? (
        <button type="button" className="conversation-detail-older" onClick={() => setShowEarlier(true)}>
          <ChevronDown size={13} />{t("agentPage.showEarlierProcess")}
        </button>
      ) : null}
      {expanded && activities.length === 0 && taskInputs.length === 0 ? (
        <div className={`conversation-detail-notice${isLiveActive ? " is-live" : ""}`} role={isLiveActive ? "status" : undefined}>
          {isLiveActive ? <LoaderCircle size={13} className="is-spinning" aria-hidden="true" /> : null}
          <span>{t(actions.historyOnly && turn.execution.kind === "active"
            ? "agentPage.turnTimingStatus.unconfirmed" : turn.execution.kind === "active"
              ? "agentPage.awaitingActivity" : onlyResult ? "agentPage.resultOnlyProcess" : "agentPage.detailEmpty")}</span>
        </div>
      ) : null}
      <ol className="conversation-activities">
        {taskRows}
        {conversationTimelineEntries(visibleInputs, expanded ? activities.filter((activity, index) =>
          showEarlier || actions.revealTarget?.anchor === `activity:${activity.id}`
            || index >= activities.length - visibleWindow || activity.kind === "error" || activity.kind === "wait"
        ) : []).map((entry) => entry.kind === "input" ? inputRow(entry.input) : (
          <ConversationActivityRow activity={entry.activity} key={entry.id}
            onInspectActivity={actions.onInspectActivity} onLoadToolDetail={actions.onLoadToolDetail}
            toolDetail={actions.toolDetails?.[entry.id.slice(5)]} selected={actions.selectedActivityId === entry.id} />
        ))}
      </ol>
      {expanded && isLiveActive && (activities.length > 0 || taskInputs.length > 0) ? (
        <div className="conversation-live-thinking" role="status">
          <span className="conversation-live-dot" aria-hidden="true" />
          <span>{t("agentPage.generatingReply")}</span>
        </div>
      ) : null}
    </div>
  );
}

function deduplicateWaitActivities(activities: readonly ConversationActivity[]): readonly ConversationActivity[] {
  if (activities.length < 2) return activities;
  return activities.filter((activity, index) => {
    if (activity.kind !== "wait") return true;
    const waitText = activity.summary.trim();
    if (!waitText) return true;
    const next = activities[index + 1];
    if (next && (next.kind === "tool" || next.kind === "wait") && next.summary.includes(waitText)) {
      return false;
    }
    return true;
  });
}

/** Hide assistant rounds without display text and final responses already delivered as Briefs. */
export function executionProcessActivities(
  activities: readonly ConversationActivity[],
  readableBriefs: readonly string[],
  terminal: boolean,
  inputs: readonly TurnInputSummary[] = [],
): readonly ConversationActivity[] {
  const process = activities.filter((activity) => !operatorActivityIsRepresented(activity, inputs)
    && (activity.kind !== "assistant" || summarizeActivity(activity).display.trim().length > 0));
  if (!terminal || readableBriefs.length === 0) return process;
  // Keep Markdown/code whitespace intact; only normalize line endings and outer space.
  const normalize = (text: string) => text.replace(/\r\n/g, "\n").trim();
  let lastAssistant = -1;
  for (let index = process.length - 1; index >= 0; index--) {
    if (process[index].kind === "assistant" && normalize(summarizeActivity(process[index]).display)) {
      lastAssistant = index;
      break;
    }
  }
  if (lastAssistant < 0) return process;
  const finalText = normalize(summarizeActivity(process[lastAssistant]).display);
  if (!readableBriefs.some((text) => normalize(text) === finalText)) return process;
  return process.filter((_, index) => index !== lastAssistant);
}

function ChevronUpLoadMore() {
  return <ChevronDown size={13} className="is-flipped" />;
}

function ConversationActivityRow({
  activity,
  onInspectActivity,
  onLoadToolDetail,
  toolDetail,
  selected,
}: {
  activity: ConversationActivity;
  onInspectActivity?: (activity: AgentTimelineActivity) => void;
  onLoadToolDetail?: (id: string, revision: number) => void;
  toolDetail?: ToolExecutionDetailState;
  selected?: boolean;
}) {
  const { t } = useTranslation();
  const toolId = activity.kind === "tool" && activity.id.startsWith("tool:") ? activity.id.slice(5) : undefined;
  useEffect(() => {
    // Mounted rows are the visible part of an expanded process. Retry stale
    // records on a new activity revision, including after an earlier failure.
    if (toolId && !toolDetail?.loading && (toolDetail?.conversationRevision ?? -1) < activity.revision) {
      onLoadToolDetail?.(toolId, activity.revision);
    }
  }, [toolId, activity.revision, toolDetail, onLoadToolDetail]);
  const tool = useMemo(() => toolId && toolDetail?.toolExecution
    ? toolExecutionPresentation(toolDetail.toolExecution) : undefined, [toolId, toolDetail?.toolExecution]);
  const summary = useMemo(
    () => summarizeActivity(activity),
    [activity],
  );
  const icon = tool?.advisoryDecision ? <GitBranch size={12} /> : activityIcon(activity);
  const label = t(`agentPage.activityKind.${activity.kind === "operator" ? "input" : activity.kind}`);
  return (
    <li className={`conversation-activity is-${activity.kind}${selected ? " is-selected" : ""}`} data-activity-id={activity.id}
      data-conversation-anchor={`activity:${activity.id}`}>
      {activity.kind === "assistant" ? (
        <div className="conversation-progress-text" onClick={(event) => {
          if (event.target instanceof Element && event.target.closest("a, button")) return;
          if (window.getSelection()?.isCollapsed === false) return;
          onInspectActivity?.(conversationActivityToInspectorActivity(activity));
        }}>
          {summary.display ? <MarkdownContent text={summary.display} /> : <span>{t("agentPage.activitySummaryUnavailable")}</span>}
          {onInspectActivity ? (
            <button type="button" className="conversation-progress-inspect"
              aria-label={t("agentPage.inspectActivity")}
              onClick={() => onInspectActivity(conversationActivityToInspectorActivity(activity))}>
              <ExternalLink size={13} />
            </button>
          ) : null}
        </div>
      ) : (
        <button type="button" className="conversation-activity-row"
          disabled={!onInspectActivity}
          onClick={() => onInspectActivity?.(conversationActivityToInspectorActivity(activity))}>
          <span className="conversation-activity-icon">{icon}</span>
          {tool?.advisoryDecision ? (
            <span className={`conversation-decision-content${tool.advisoryDecision.abstain ? " is-abstain" : " is-choice"}`}>
              <span className="conversation-decision-header">
                <span className="conversation-decision-eyebrow">{t("agentPage.advisoryDecision")}</span>
                {tool.advisoryDecision.confidence != null ? (
                  <span className="conversation-decision-confidence">
                    {t("agentPage.advisoryConfidence", {
                      value: Math.round((tool.advisoryDecision.confidence <= 1
                        ? tool.advisoryDecision.confidence * 100
                        : tool.advisoryDecision.confidence)),
                    })}
                  </span>
                ) : null}
              </span>
              {tool.advisoryDecision.question ? (
                <span className="conversation-decision-question">{tool.advisoryDecision.question}</span>
              ) : null}
              <span className="conversation-decision-outcome">
                <span aria-hidden="true">{tool.advisoryDecision.abstain ? "—" : "→"}</span>
                <strong>{tool.advisoryDecision.choice
                  ?? tool.advisoryDecision.reason
                  ?? t("agentPage.advisoryAbstained")}</strong>
              </span>
              <span className="conversation-tool-meta">
                {[tool.advisoryDecision.provider, tool.advisoryDecision.model,
                  tool.advisoryDecision.latencyMs ?? tool.durationMs]
                  .filter((value) => value !== undefined && value !== "")
                  .map((value) => typeof value === "number"
                    ? (value < 1000 ? `${value}ms` : `${(value / 1000).toFixed(1)}s`)
                    : value)
                  .join(" · ")}
              </span>
            </span>
          ) : tool ? (
            <span className="conversation-tool-content">
              <span className={`conversation-activity-summary${tool.command ? " is-command" : ""}`}>{tool.text}</span>
              <span className="conversation-tool-meta">
                {tool.toolName} · {tool.status}
                {tool.durationMs != null ? ` · ${tool.durationMs < 1000 ? `${tool.durationMs}ms` : `${(tool.durationMs / 1000).toFixed(1)}s`}` : ""}
              </span>
            </span>
          ) : activity.kind === "model_request" || activity.kind === "model_switch" ? (
            <span className="conversation-tool-content">
              <span className="conversation-activity-summary">{modelActivityRoute(activity)}</span>
              <span className="conversation-tool-meta">{modelActivityMeta(activity, t)}</span>
            </span>
          ) : <span className="conversation-activity-summary">{summary.display || label}</span>}
          <ChevronRight size={13} />
        </button>
      )}
    </li>
  );
}

/** Adapt a read-model activity into the Debug inspector's activity shape. */
export function conversationActivityToInspectorActivity(
  activity: ConversationActivity,
): AgentTimelineActivity {
  const summary = summarizeActivity(activity);
  if (activity.kind === "operator") {
    // This legacy activity kind covers all input sources, not just people.
    const messageId = activity.id.startsWith("operator:") ? activity.id.slice("operator:".length) : "";
    const input = inputInspectorActivity({ message_id: messageId, preview: activity.summary });
    return { ...input, id: activity.id, meta: `#${activity.key.event_seq} r${activity.revision}` };
  }
  return {
    id: activity.id,
    kind:
      activity.kind === "assistant" ||
      activity.kind === "tool"
        ? activity.kind
        : "event",
    label: activity.kind,
    body: summary.plain,
    timestamp: "",
    meta: `#${activity.key.event_seq} r${activity.revision}`,
    minDisplayLevel: "info",
    sourceIds: [activity.id],
    ...(activity.kind === "tool" && activity.id.startsWith("tool:") && activity.id.length > 5
      ? { stateObjectRef: { kind: "tool_execution" as const, id: activity.id.slice(5), toolName: "Tool", status: "unknown" } }
      : {}),
  };
}

function activityIcon(activity: ConversationActivity) {
  switch (activity.kind) {
    case "operator":
      return <MessageSquare size={12} />;
    case "assistant":
      return <Bot size={12} />;
    case "tool":
      return <Wrench size={12} />;
    case "wait":
      return <Clock size={12} />;
    case "error":
      return <CircleAlert size={12} />;
    case "model_request":
      return <Cpu size={12} />;
    case "model_switch":
      return <ArrowLeftRight size={12} />;
  }
}

type ModelActivity = Extract<ConversationActivity, { kind: "model_request" | "model_switch" }>;
type Translate = ReturnType<typeof useTranslation>["t"];

/** Whitelisted route text for a model activity: never provider credentials. */
function modelActivityRoute(activity: ModelActivity): string {
  if (activity.kind === "model_switch") {
    return `${activity.from_provider}/${activity.from_model_ref} → ${activity.to_provider}/${activity.to_model_ref}`;
  }
  return `${activity.provider}/${activity.model_ref}`;
}

function modelActivityMeta(activity: ModelActivity, t: Translate): string {
  if (activity.kind === "model_switch") {
    return t("agentPage.modelActivity.switchReason", { reason: activity.reason_category });
  }
  const parts = [t(`agentPage.modelActivity.status.${activity.status}`)];
  if (activity.duration_ms != null) {
    parts.push(activity.duration_ms < 1000
      ? `${activity.duration_ms}ms`
      : `${(activity.duration_ms / 1000).toFixed(1)}s`);
  }
  if (activity.failure_kind) parts.push(activity.failure_kind);
  parts.push(t("agentPage.modelActivity.dispatchReason", { reason: activity.dispatch_reason }));
  return parts.join(" · ");
}

/**
 * The last model activity describes the route the turn actually used, so the
 * header shows observed routing instead of configured intent.
 */
export function turnModelRoute(
  activities: readonly ConversationActivity[],
): string | undefined {
  for (let index = activities.length - 1; index >= 0; index -= 1) {
    const activity = activities[index];
    if (activity.kind === "model_switch") {
      return `${activity.to_provider}/${activity.to_model_ref}`;
    }
    if (activity.kind === "model_request") {
      return `${activity.provider}/${activity.model_ref}`;
    }
  }
  return undefined;
}

interface ActivitySummary {
  readonly display: string;
  readonly plain: string;
}

/**
 * Assistant/tool summaries are display text. Older daemons may send serialized
 * assistant blocks; operator previews still carry MessageBody JSON.
 */
export function summarizeActivity(activity: ConversationActivity): ActivitySummary {
  const raw = activity.summary;
  if (activity.kind === "assistant") {
    const text = summarizeAssistantSummary(raw);
    return { display: text, plain: text };
  }
  if (activity.kind === "operator") {
    const presentation = inputPresentation(raw);
    return { display: presentation.summary, plain: presentation.text };
  }
  return { display: raw, plain: raw };
}

function summarizeAssistantSummary(raw: string): string {
  // Older daemons send truncated transcript JSON. Never expose its raw
  // provider state, thinking blocks, or signatures in text or tooltips.
  if (!/^\s*\{\s*"(?:blocks|role|type|data|active_model|checkpoint|signature|thinking)"\s*:/.test(raw)) return raw;
  try {
    const parsed = JSON.parse(raw) as { blocks?: Array<{ type?: string; text?: string }> };
    if (!Array.isArray(parsed.blocks)) return "";
    return parsed.blocks.filter((block) => block && block.type === "text" && typeof block.text === "string")
      .map((block) => block.text).join("\n\n");
  } catch {
    return "";
  }
}
