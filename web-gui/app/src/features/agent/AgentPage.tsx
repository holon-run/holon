import {
  ArrowUp,
  ArrowDown,
  Info,
  LoaderCircle,
  Paperclip,
  RefreshCw,
  Square,
  Unplug,
  Gauge,
  Zap,
} from "lucide-react";
import {
  useEffect, useLayoutEffect, useMemo, useRef, useState,
  type ClipboardEvent, type CSSProperties, type DragEvent, type FormEvent, type MouseEvent, type MutableRefObject,
} from "react";
import { createPortal } from "react-dom";

import { ModelList } from "../../components/models/ModelList";
import { AgentMentionContext } from "../../components/agent-mentions";
import { modelSourceLabel } from "../../lib/model-presentation";
import { rememberModel } from "../../lib/model-preferences";
import { Button } from "../../components/ui/Button";
import { EmptyState } from "../../components/ui/EmptyState";
import { compactModelRouteDisplay } from "../../lib/model-route-ref";
import { ComposerOptionPicker } from "./ComposerOptionPicker";
import { ComposerTextarea } from "./ComposerTextarea";
import { CurrentWorkBar } from "./CurrentWorkBar";
import { ProviderCooldownNotice } from "./ProviderCooldownNotice";
import { isPlainLeftClick, pathForRoute } from "../../app/routes";
import { ConversationSyncStatus, ConversationTimeline, type ConversationTimelineActions } from "./ConversationTimeline";
import type { ConversationSessionModel } from "../../runtime/conversation-view-model";
import { conversationViewport, saveConversationViewport } from "../../runtime/conversation-scope-store";
import { useTranslation } from "react-i18next";
import type {
  AgentDetail,
  AgentSummary,
  TaskSummary,
  WorkItemSummary,
  RuntimeModelCatalog,
  RuntimeModelOption,
} from "../../runtime/types";
import type { OperatorPromptAttachment } from "../../runtime/client";
import type { ConversationHistoryLoadState } from "@holon/conversation-sdk";
import {
  captureConversationReadingAnchors,
  findConversationAnchor,
  positionConversationAnchor,
  revealConversationAnchor,
  restoreConversationReadingAnchor,
  type ConversationReadingAnchor,
  type ConversationLocation,
} from "./conversation-location";

export interface ConversationTimelineBundle extends ConversationTimelineActions {
  model: ConversationSessionModel;
  scopeKey?: string;
  accessRefreshNotice?: string;
  backgroundAccessCheck?: boolean;
  onRetryAccess?: () => void;
  onLoadOlderHistory: () => void;
  location?: ConversationLocation;
  browsing?: boolean;
  hasNewerHistory?: boolean;
  newerHistoryState?: ConversationHistoryLoadState;
  onLoadNewerHistory?: () => void;
  onReturnToLatest?: () => void;
  onRetryLocation?: () => void;
}

import { AcpModelOptions, acpModelName, acpThinkingChoiceMatch, acpThinkingName } from "./AcpModelOptions";

const ACP_THINKING_DEFAULT_VALUE = "__acp_default__";

interface AgentPageProps {
  agent: AgentSummary;
  agents?: AgentSummary[];
  onOpenAgent?: (id: string) => void;
  parentAgentId?: string;
  parentAgentName?: string;
  parentTaskId?: string;
  onBackToParent?: () => void;
  sendDisabledReason?: string;
  onStartAgent?: () => Promise<void>;
  /** Canonical conversation read-model projection; replaces the raw timeline. */
  conversation?: ConversationTimelineBundle;
  detail: AgentDetail | null;
  sendingPrompt: boolean;
  abortingRun?: boolean;
  abortError?: string;
  promptError?: string;
  modelCatalog: RuntimeModelCatalog;
  modelCatalogLoading: boolean;
  modelCatalogError?: string;
  syncError?: string;
  syncRetryAttempt?: number;
  /** Ledger-backed lower-bound unread state (W5 truncation indicator). */
  historyTruncated?: boolean;
  conversationReady: boolean;
  navigationPending?: boolean;
  onRefreshModels: () => Promise<void>;
  onSetAcpModel?: (modelId: string | null) => Promise<void>;
  onSetAcpThinkingLevel?: (thinkingLevel: string | null) => Promise<void>;
  onRefreshAcpModels?: () => Promise<void>;
  onSetModel: (model: string, reasoningEffort?: string, serviceTier?: string) => Promise<void>;
  onClearModel: () => Promise<void>;
  onRetrySync: () => void;
  onAcknowledgeTruncation?: () => void;
  onSendPrompt: (text: string, attachments?: OperatorPromptAttachment[]) => Promise<void>;
  onAbortCurrentRun: (runId: string) => Promise<void>;
  onConversationRead: () => boolean;
  /** Server-owned unread count for this conversation; drives read-marker retries. */
  conversationUnreadCount?: number;
  onOpenWorkItem: (work: WorkItemSummary) => void;
  onOpenTask: (task: TaskSummary) => void;
  composerFocusRequest?: { agentId: string; nonce: number };
}

const BOTTOM_SCROLL_THRESHOLD = 96;
// How long scroll intent stays active after the last user scroll input
// (wheel, touch, or scroll keys). Long enough to cover momentum scrolling.
const USER_SCROLL_INTENT_CLEAR_MS = 500;
// A reload can finish before the message list has laid out, so the first read
// attempt is retried on a short timer instead of being dropped for the whole
// page lifetime.
const READ_ATTEMPT_RETRY_MS = 250;
const READ_ATTEMPT_MAX_TRIES = 24;
// New content can arrive while the conversation stays pinned to the latest
// viewport. Retry at most once per second so streaming output cannot spam the
// read-marker gate.
const CONTENT_READ_ATTEMPT_MIN_INTERVAL_MS = 1_000;
const COMPOSER_DRAFT_STORAGE_PREFIX = "holon.webGui.composerDraft.v1";
const COMPOSER_TEXTAREA_MAX_HEIGHT = 320;

export type ComposerPrimaryAction = "send" | "stop-run";

/**
 * The composer reuses the send button slot: while the agent is executing a
 * turn and the operator has not typed anything, the button interrupts the
 * current turn; as soon as a draft exists it becomes the send button again.
 */
export function composerPrimaryAction(state: {
  currentRunId?: string | null;
  hasDraft: boolean;
  sendingPrompt: boolean;
}): ComposerPrimaryAction {
  if (state.sendingPrompt || state.hasDraft) return "send";
  return state.currentRunId ? "stop-run" : "send";
}

export function storedComposerDraftKey(agentId: string): string {
  return `${COMPOSER_DRAFT_STORAGE_PREFIX}:${encodeURIComponent(agentId)}`;
}

export function readStoredComposerDraft(agentId: string): string {
  if (typeof window === "undefined") return "";
  try {
    return window.localStorage.getItem(storedComposerDraftKey(agentId)) ?? "";
  } catch {
    return "";
  }
}

export function writeStoredComposerDraft(agentId: string, prompt: string): void {
  if (typeof window === "undefined") return;
  try {
    const key = storedComposerDraftKey(agentId);
    if (prompt.length > 0) {
      window.localStorage.setItem(key, prompt);
    } else {
      window.localStorage.removeItem(key);
    }
  } catch {
    // Ignore storage failures; the in-memory draft still applies.
  }
}

function fileToBase64(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onerror = () => reject(reader.error ?? new Error("Failed to read file."));
    reader.onload = () => {
      const result = typeof reader.result === "string" ? reader.result : "";
      resolve(result.includes(",") ? result.slice(result.indexOf(",") + 1) : result);
    };
    reader.readAsDataURL(file);
  });
}

export function attachmentKindForFile(file: Pick<File, "type">): OperatorPromptAttachment["kind"] {
  return file.type.startsWith("image/") ? "image" : "file";
}

/** Clipboard file paste shares the attachment pipeline with drop and the file input. */
export function composerPasteFiles(clipboardData: DataTransfer | null | undefined): File[] {
  const files = clipboardData?.files;
  return files ? Array.from(files) : [];
}

export function resizeComposerTextarea(textarea: HTMLTextAreaElement): void {
  textarea.style.height = "auto";
  const nextHeight = Math.min(textarea.scrollHeight, COMPOSER_TEXTAREA_MAX_HEIGHT);
  textarea.style.height = `${nextHeight}px`;
  textarea.style.overflowY = textarea.scrollHeight > COMPOSER_TEXTAREA_MAX_HEIGHT ? "auto" : "hidden";
}


function ComposerInputNotice({ reason, onStart }: { reason: string; onStart?: () => Promise<void> }) {
  const { t } = useTranslation();
  const [starting, setStarting] = useState(false);
  const [startFailed, setStartFailed] = useState(false);

  async function start() {
    if (!onStart || starting) return;
    setStarting(true);
    setStartFailed(false);
    try {
      await onStart();
    } catch {
      setStartFailed(true);
    } finally {
      setStarting(false);
    }
  }

  return (
    <div className="composer-status composer-input-notice">
      <span role="status">{reason}</span>
      {onStart ? <Button type="button" size="sm" variant="outline" disabled={starting}
        onClick={() => void start()}>{t("agent.start")}</Button> : null}
      {onStart && startFailed ? <span className="composer-start-error" role="alert">{t("agentAccess.startFailed")}</span> : null}
    </div>
  );
}

export function AgentPage({
  agent,
  agents = [],
  onOpenAgent,
  parentAgentId,
  parentAgentName,
  parentTaskId,
  onBackToParent,
  sendDisabledReason,
  onStartAgent,
  conversation,
  detail,
  sendingPrompt,
  abortingRun = false,
  abortError,
  promptError,
  modelCatalog,
  modelCatalogLoading,
  modelCatalogError,
  syncError,
  syncRetryAttempt,
  historyTruncated = false,
  conversationReady,
  navigationPending = false,
  onRefreshModels,
  onSetAcpModel,
  onSetAcpThinkingLevel,
  onRefreshAcpModels,
  onSetModel,
  onClearModel,
  onRetrySync,
  onAcknowledgeTruncation,
  onSendPrompt,
  onAbortCurrentRun,
  onConversationRead,
  conversationUnreadCount = 0,
  onOpenWorkItem,
  onOpenTask,
  composerFocusRequest,
}: AgentPageProps) {
  const { t } = useTranslation();
  const [prompt, setPrompt] = useState(() => readStoredComposerDraft(agent.id));
  const [attachments, setAttachments] = useState<OperatorPromptAttachment[]>([]);
  const [composerDragActive, setComposerDragActive] = useState(false);
  const [modelPickerOpen, setModelPickerOpen] = useState(false);
  const [changingModel, setChangingModel] = useState<string | null>(null);
  const [acpModelSaving, setAcpModelSaving] = useState(false);
  const [acpModelSaveError, setAcpModelSaveError] = useState(false);
  const [acpModelRefreshing, setAcpModelRefreshing] = useState(false);
  const [acpModelRefreshError, setAcpModelRefreshError] = useState<string | null>(null);
  const [acpSavedSelection, setAcpSavedSelection] = useState<{ previous: string; id: string | null }>();
  const [acpThinkingSaving, setAcpThinkingSaving] = useState(false);
  const [acpThinkingSaveError, setAcpThinkingSaveError] = useState(false);
  const [acpSavedThinkingSelection, setAcpSavedThinkingSelection] = useState<{ previous: string; value: string | null }>();
  const [selectedReasoningEffort, setSelectedReasoningEffort] = useState("auto");
  const [optionPopover, setOptionPopover] = useState<"speed" | "thinking" | null>(null);
  const [modelMenuStyle, setModelMenuStyle] = useState<CSSProperties | null>(null);
  const [showJumpToLatest, setShowJumpToLatest] = useState(false);
  const messageContentRef = useRef<HTMLDivElement | null>(null);
  const readingAnchorRef = useRef<ConversationReadingAnchor[]>([]);
  const restoredScrollTopRef = useRef<number | null>(null);
  const messageListRef = useRef<HTMLDivElement | null>(null);
  const composerTextareaRef = useRef<HTMLTextAreaElement | null>(null);
  const modelMenuRef = useRef<HTMLDivElement>(null);
  const modelPickerRef = useRef<HTMLDivElement | null>(null);
  const fileInputRef = useRef<HTMLInputElement | null>(null);
  const dragCounterRef = useRef(0);
  const stickToBottomRef = useRef(true);
  const autoStickToBottomRef = useRef(false);
  const userScrollIntentRef = useRef(false);
  const userScrollIntentTimerRef = useRef<number | null>(null);
  const scheduledBottomScrollRef = useRef<number | null>(null);
  const positionedRequestRef = useRef<number | null>(null);
  const positionedElementRef = useRef<HTMLElement | null>(null);
  const [positionedRequest, setPositionedRequest] = useState<number | null>(null);
  const location = conversation?.location;
  const locationRef = useRef(location);
  locationRef.current = location;
  const browsing = navigationPending || Boolean(conversation?.browsing)
    || (location !== undefined && location.kind !== "ready");
  const browsingRef = useRef(browsing);
  browsingRef.current = browsing;

  // The model menu renders through a portal with fixed positioning so narrow
  // main columns no longer clip it behind the sidebar. Track the picker anchor
  // each frame while open so resizes, panel toggles, and scroll stay aligned.
  useLayoutEffect(() => {
    if (!modelPickerOpen) {
      setModelMenuStyle(null);
      return;
    }
    let frame = 0;
    let lastKey = "";
    const position = () => {
      frame = requestAnimationFrame(position);
      const anchor = modelPickerRef.current?.querySelector<HTMLElement>(".model-button");
      if (!anchor) return;
      const rect = anchor.getBoundingClientRect();
      if (rect.width === 0 && rect.height === 0) return;
      const margin = 12;
      const width = Math.min(420, window.innerWidth - margin * 2);
      const left = Math.max(margin, Math.min(rect.right - width, window.innerWidth - width - margin));
      const spaceAbove = Math.max(0, rect.top - margin - 8);
      const spaceBelow = Math.max(0, window.innerHeight - rect.bottom - margin - 8);
      const showAbove = spaceAbove >= 260 || spaceAbove >= spaceBelow;
      const spaceOnSide = showAbove ? spaceAbove : spaceBelow;
      const maxHeight = Math.min(480, spaceOnSide);
      const next = spaceOnSide < 180
        ? { left, top: margin, width, maxHeight: window.innerHeight - margin * 2 }
        : showAbove
          ? { left, bottom: window.innerHeight - rect.top + 8, width, maxHeight }
          : { left, top: rect.bottom + 8, width, maxHeight };
      const key = JSON.stringify(next);
      if (key === lastKey) return;
      lastKey = key;
      setModelMenuStyle(next);
    };
    position();
    return () => cancelAnimationFrame(frame);
  }, [modelPickerOpen]);

  useEffect(() => {
    if (!modelPickerOpen) return;
    const outside = (event: PointerEvent) => {
      if (!modelMenuRef.current?.contains(event.target as Node) && !modelPickerRef.current?.contains(event.target as Node)) setModelPickerOpen(false);
    };
    document.addEventListener("pointerdown", outside);
    return () => document.removeEventListener("pointerdown", outside);
  }, [modelPickerOpen]);

  const activeAgent = detail?.agent ?? agent;
  const lastHandledFocusNonceRef = useRef<number>(0);

  useEffect(() => {
    if (!composerFocusRequest || composerFocusRequest.agentId !== activeAgent.id) return;
    if (composerFocusRequest.nonce <= lastHandledFocusNonceRef.current) return;
    if (sendDisabledReason || sendingPrompt) return;
    const frame = requestAnimationFrame(() => {
      const textarea = composerTextareaRef.current;
      if (!textarea || textarea.disabled) return;
      textarea.focus();
      lastHandledFocusNonceRef.current = composerFocusRequest.nonce;
    });
    return () => cancelAnimationFrame(frame);
  }, [activeAgent.id, composerFocusRequest, sendDisabledReason, sendingPrompt]);
  const isAcpDriver = activeAgent.executionDriver?.kind === "acp";
  const acpModel = isAcpDriver ? activeAgent.acpModel : undefined;
  const acpRequestKey = JSON.stringify([activeAgent.id, acpModel?.source, acpModel?.requested_model]);
  // The write acknowledges a saved preference, before the next projection arrives.
  const acpLocalSelection = acpSavedSelection?.previous === acpRequestKey ? acpSavedSelection : undefined;
  const acpOverride = acpLocalSelection ? acpLocalSelection.id !== null : acpModel?.source === "agent";
  const acpSelectedId = acpLocalSelection ? acpLocalSelection.id : acpModel?.requested_model;
  const acpDisplayId = acpLocalSelection ? acpLocalSelection.id : acpSelectedId ?? acpModel?.current_model;
  const acpTriggerLabel = t("modelUi.acpModelLabel", {
    model: acpModelName(acpModel, acpDisplayId) ?? t("modelUi.acpDefault"),
  });
  const acpSwitchFailed = acpModel?.attempt === "failed" && !acpLocalSelection;
  const acpDefaultLabel = !acpOverride
    ? acpModelName(acpModel, acpModel?.source === "profile" ? acpModel.requested_model : acpModel?.current_model)
    : undefined;
  const acpMenuVisible = isAcpDriver && modelPickerOpen && modelMenuStyle !== null;
  const acpModelSwitchInFlight = Boolean(
    acpLocalSelection
    && acpLocalSelection.id !== (acpModel?.requested_model ?? null),
  );
  const acpModelSwitchPending = Boolean(
    acpSelectedId
    && acpModel?.current_model
    && acpSelectedId !== acpModel.current_model,
  );
  const acpThinkingChoices = acpModelSwitchInFlight ? [] : (acpModel?.thinking_choices ?? []);
  const acpThinkingRequestKey = JSON.stringify([
    activeAgent.id,
    acpModel?.thinking_source,
    acpModel?.requested_thinking_level,
  ]);
  const acpThinkingLocalSelection = acpSavedThinkingSelection?.previous === acpThinkingRequestKey
    ? acpSavedThinkingSelection
    : undefined;
  const acpThinkingOverride = acpThinkingLocalSelection
    ? acpThinkingLocalSelection.value !== null
    : acpModel?.thinking_source === "agent";
  const acpThinkingSelectedValue = acpThinkingLocalSelection
    ? acpThinkingLocalSelection.value
    : (acpModel?.requested_thinking_level ?? null);
  const acpThinkingCurrentValue = acpModelSwitchPending
    ? null
    : (acpModel?.current_thinking_level ?? acpModel?.last_confirmed_thinking_level ?? null);
  const acpThinkingDefaultSourceValue = acpModel?.thinking_source === "profile"
    ? acpModel.requested_thinking_level
    : acpThinkingCurrentValue;
  const acpThinkingDefaultDisplay = acpThinkingName(acpModel, acpThinkingDefaultSourceValue);
  const acpThinkingLabel = acpThinkingOverride
    ? (acpThinkingName(acpModel, acpThinkingSelectedValue) ?? t("modelUi.acpThinkingDefault"))
    : (acpThinkingDefaultDisplay
      ? t("modelUi.acpThinkingDefaultWithValue", { level: acpThinkingDefaultDisplay })
      : t("modelUi.acpThinkingDefault"));
  const acpThinkingPickerValue = acpThinkingOverride && acpThinkingSelectedValue
    ? (acpThinkingChoiceMatch(acpModel, acpThinkingSelectedValue)?.value ?? acpThinkingSelectedValue)
    : ACP_THINKING_DEFAULT_VALUE;
  const acpThinkingFailure = !acpThinkingLocalSelection
    && acpModel?.thinking_attempt === "failed"
    && acpModel.thinking_failure
    ? acpModel.thinking_failure
    : null;
  const acpThinkingDescription = acpThinkingSaveError
    ? t("modelUi.acpThinkingSaveFailed")
    : acpThinkingFailure
      ? acpThinkingFailure
      : acpThinkingOverride
        ? t("modelUi.acpThinkingOverrideHint")
        : acpThinkingDefaultDisplay
          ? t("modelUi.acpThinkingDefaultHint", { level: acpThinkingDefaultDisplay })
          : t("modelUi.acpThinkingDefaultHintUnknown");

  useLayoutEffect(() => {
    if (!acpMenuVisible) return;
    const searchInput = modelMenuRef.current?.querySelector<HTMLInputElement>("input");
    if (searchInput) {
      searchInput.focus();
    } else {
      modelMenuRef.current?.focus();
    }
  }, [acpMenuVisible]);

  useEffect(() => {
    setAcpSavedSelection((selection) => selection?.previous === acpRequestKey ? selection : undefined);
  }, [acpRequestKey]);

  useEffect(() => {
    setAcpSavedThinkingSelection((selection) => (selection?.previous === acpThinkingRequestKey ? selection : undefined));
  }, [acpThinkingRequestKey]);

  useEffect(() => {
    if (isAcpDriver && acpThinkingChoices.length === 0) {
      setOptionPopover((current) => (current === "thinking" ? null : current));
    }
  }, [isAcpDriver, acpThinkingChoices.length]);
  const trimmedPrompt = prompt.trim();
  const composerHasDraft = trimmedPrompt.length > 0 || attachments.length > 0;
  const composerAction = composerPrimaryAction({
    currentRunId: activeAgent.currentRunId,
    hasDraft: composerHasDraft,
    sendingPrompt,
  });
  const canStopCurrentRun = composerAction === "stop-run" && Boolean(activeAgent.currentRunId) && !abortingRun;
  const canSendPrompt = composerHasDraft && !sendingPrompt && !sendDisabledReason && !acpModelSaving && !acpThinkingSaving;
  const selectedModelRoute = activeAgent.modelSelection ?? activeAgent.model;
  const selectedModelOption = modelCatalog.options.find((option) => option.routeRef === selectedModelRoute);
  const serviceTierValues = selectedModelOption?.serviceTierOptions ?? [];
  const hasServiceTier = serviceTierValues.length > 0;
  const speedValue = activeAgent.modelServiceTierOverride ?? "inherit";
  const serviceTierLabel = (value: string): string => {
    if (value === "fast") return "Fast";
    if (value === "ultrafast") return "Ultrafast";
    return t(value === "default" ? "agent.speedStandard" : "agent.speedAuto");
  };
  const speedLabel = serviceTierLabel(speedValue);
  const mentions = useMemo(() => ({
    ids: new Set(agents.map(({ id }) => id)),
    onOpenAgent,
  }), [agents, onOpenAgent]);
  const activeModelOption = useMemo(() => modelCatalog.options.find((option) => option.routeRef === activeAgent.model), [activeAgent.model, modelCatalog.options]);
  const selectionLabel = selectedModelOption ? `${selectedModelOption.displayName} · ${modelSourceLabel(selectedModelOption)}` : activeAgent.modelSelection ?? activeAgent.model;
  const activeModelSupportsReasoning = activeModelOption?.supportsReasoningEffort ?? Boolean(activeAgent.modelReasoningEffort);
  const activeReasoningBadge = activeModelSupportsReasoning ? (activeAgent.modelReasoningEffort ?? "auto") : undefined;
  const activeModelTitle = modelButtonTitle(activeAgent.model, activeReasoningBadge, activeAgent.modelSource === "agent_override");


  useEffect(() => {
    setModelPickerOpen(false);
    setOptionPopover(null);
    setAcpModelRefreshError(null);
    setAcpThinkingSaveError(false);
    setSelectedReasoningEffort(activeAgent.modelReasoningEffort ?? "auto");
  }, [activeAgent.id, activeAgent.modelReasoningEffort]);

  useEffect(() => {
    setOptionPopover(null);
  }, [selectedModelRoute]);

  useEffect(() => {
    return () => {
      if (scheduledBottomScrollRef.current !== null) {
        window.cancelAnimationFrame(scheduledBottomScrollRef.current);
      }
      clearUserScrollIntent(userScrollIntentRef, userScrollIntentTimerRef);
    };
  }, []);

  // Distinguish user-initiated scrolling from programmatic bottom scrolls by
  // input source. The auto-stick time window alone cannot tell them apart
  // while streaming keeps re-opening it, which used to drag users viewing
  // history back to the bottom on every new message.
  useEffect(() => {
    const list = messageListRef.current;
    if (!list) return;
    const markIntent = () => scheduleUserScrollIntentClear(userScrollIntentRef, userScrollIntentTimerRef);
    const handleKeyDown = (event: { key: string }) => {
      if (isScrollKey(event.key)) markIntent();
    };
    const handlePointerDown = (event: PointerEvent) => {
      if (event.clientX >= list.getBoundingClientRect().right - 18) markIntent();
    };
    list.addEventListener("pointerdown", handlePointerDown);
    list.addEventListener("wheel", markIntent, { passive: true });
    list.addEventListener("touchstart", markIntent, { passive: true });
    list.addEventListener("touchmove", markIntent, { passive: true });
    list.addEventListener("keydown", handleKeyDown);
    return () => {
      list.removeEventListener("pointerdown", handlePointerDown);
      list.removeEventListener("wheel", markIntent);
      list.removeEventListener("touchstart", markIntent);
      list.removeEventListener("touchmove", markIntent);
      list.removeEventListener("keydown", handleKeyDown);
    };
  }, []);

  useEffect(() => {
    setPrompt(readStoredComposerDraft(activeAgent.id));
    setAttachments([]);
  }, [activeAgent.id]);

  useLayoutEffect(() => {
    const textarea = composerTextareaRef.current;
    if (textarea) {
      resizeComposerTextarea(textarea);
    }
  }, [prompt, activeAgent.id]);

  function scrollToConversationBottom() {
    if (browsingRef.current) return;
    const list = messageListRef.current;
    if (!list) return;

    stickToBottomRef.current = true;
    setShowJumpToLatest(false);
    autoStickToBottomRef.current = true;

    if (scheduledBottomScrollRef.current !== null) {
      window.cancelAnimationFrame(scheduledBottomScrollRef.current);
      scheduledBottomScrollRef.current = null;
    }

    list.scrollTop = list.scrollHeight;
    scheduledBottomScrollRef.current = window.requestAnimationFrame(() => {
      scheduledBottomScrollRef.current = null;
      const currentList = messageListRef.current;
      if (currentList && stickToBottomRef.current) {
        currentList.scrollTop = currentList.scrollHeight;
      }
      autoStickToBottomRef.current = false;
    });
  }

  useLayoutEffect(() => {
    const scopeKey = conversation?.scopeKey;
    const saved = scopeKey ? conversationViewport(scopeKey) : undefined;
    const list = messageListRef.current;
    stickToBottomRef.current = saved?.stickToBottom ?? !browsing;
    readingAnchorRef.current = list && saved ? saved.anchors.flatMap((item) => {
      const element = findConversationAnchor(list, item.anchor);
      return element ? [{ ...item, element }] : [];
    }) : [];
    restoredScrollTopRef.current = null;
    // A fresh conversation view must not inherit scroll intent from the
    // previously viewed agent.
    clearUserScrollIntent(userScrollIntentRef, userScrollIntentTimerRef);
    if (saved && list) {
      list.scrollTop = saved.scrollTop;
      if (!saved.stickToBottom) restoreReadingAnchor();
      setShowJumpToLatest(!saved.stickToBottom);
    } else if (!browsing) scrollToConversationBottom();
    return () => {
      if (!scopeKey || !list) return;
      saveConversationViewport(scopeKey, {
        scrollTop: list.scrollTop,
        stickToBottom: stickToBottomRef.current,
        anchors: captureConversationReadingAnchors(list).flatMap((item) =>
          item.anchor ? [{ anchor: item.anchor, offset: item.offset }] : []),
      });
    };
  }, [activeAgent.id, conversation?.scopeKey]);

  useLayoutEffect(() => {
    if (!browsing) return;
    stickToBottomRef.current = false;
    autoStickToBottomRef.current = false;
    if (scheduledBottomScrollRef.current !== null) {
      window.cancelAnimationFrame(scheduledBottomScrollRef.current);
      scheduledBottomScrollRef.current = null;
    }
    setShowJumpToLatest(true);
  }, [browsing, location?.requestId]);

  const conversationContentVersion = conversation?.model.view?.through_seq ?? 0;
  const initialReadAttemptedRef = useRef(false);
  const lastContentReadAttemptRef = useRef(0);

  function rememberReadingAnchor() {
    const list = messageListRef.current;
    if (!list) return;
    readingAnchorRef.current = captureConversationReadingAnchors(list);
  }

  function restoreReadingAnchor() {
    const list = messageListRef.current;
    const currentLocation = locationRef.current;
    if (!list || (currentLocation && positionedRequestRef.current !== currentLocation.requestId)) return;
    if (restoreConversationReadingAnchor(list, readingAnchorRef.current)) {
      restoredScrollTopRef.current = list.scrollTop;
    }
    rememberReadingAnchor();
  }

  useLayoutEffect(() => {
    const element = positionedElementRef.current;
    if (element) delete element.dataset.locationTarget;
    positionedElementRef.current = null;
    positionedRequestRef.current = null;
    setPositionedRequest(null);
  }, [activeAgent.id, location?.requestId]);

  useLayoutEffect(() => {
    const list = messageListRef.current;
    const content = messageContentRef.current;
    const anchor = location?.anchor;
    if (!list || !content || location?.kind !== "ready" || !anchor) return;
    const position = () => {
      if (locationRef.current !== location || messageListRef.current !== list) return;
      const previous = positionedElementRef.current;
      if (previous && list.contains(previous) && previous.dataset.conversationAnchor === anchor) return;
      if (previous) delete previous.dataset.locationTarget;
      positionedElementRef.current = null;
      const element = revealConversationAnchor(list, anchor);
      if (!element) return;
      const initial = positionedRequestRef.current !== location.requestId;
      if (initial ? !positionConversationAnchor(list, element) : element.getBoundingClientRect().height <= 0) return;
      element.dataset.locationTarget = "true";
      positionedElementRef.current = element;
      if (!initial) {
        // Detail hydration can replace the DOM node without changing its source
        // or request. Keep the reading offset and restore lost, not moved, focus.
        restoreReadingAnchor();
        const { activeElement, body } = list.ownerDocument;
        if (!activeElement?.isConnected || activeElement === body || activeElement === previous) {
          element.tabIndex = -1;
          element.focus({ preventScroll: true });
        }
        return;
      }
      positionedRequestRef.current = location.requestId;
      setPositionedRequest(location.requestId);
      stickToBottomRef.current = false;
      rememberReadingAnchor();
    };
    position();
    const observer = new ResizeObserver(position);
    observer.observe(content);
    const frame = window.requestAnimationFrame(position);
    return () => { observer.disconnect(); window.cancelAnimationFrame(frame); };
  }, [location, conversation?.model]);

  // Whole-page eviction can replace membership without changing the total
  // height. Restore by canonical identity on commit, not only on resize.
  useLayoutEffect(() => {
    const list = messageListRef.current;
    if (!list || stickToBottomRef.current) return;
    // Input intent gates following the bottom, not preserving the latest
    // user-selected offset across pagination or same-turn hydration.
    restoreReadingAnchor();
  }, [conversation?.model.view, location?.requestId]);

  useLayoutEffect(() => {
    const list = messageListRef.current;
    const content = messageContentRef.current;
    if (!list || !content) return;
    restoredScrollTopRef.current = null;
    const observer = new ResizeObserver(() => {
      if (stickToBottomRef.current && !userScrollIntentRef.current) {
        scrollToConversationBottom();
      } else if (!stickToBottomRef.current) {
        restoreReadingAnchor();
      }
      setShowJumpToLatest(!stickToBottomRef.current);
      rememberReadingAnchor();
    });
    observer.observe(content);
    observer.observe(list);
    return () => { observer.disconnect(); };
  }, [activeAgent.id]);

  useEffect(() => {
    if (initialReadAttemptedRef.current) return;
    if (!conversationReady || browsing || location) return;
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let tries = 0;
    const attempt = () => {
      if (cancelled || initialReadAttemptedRef.current) return;
      const list = messageListRef.current;
      if (document.visibilityState === "visible" && list && isScrolledNearBottom(list)) {
        if (onConversationRead()) {
          initialReadAttemptedRef.current = true;
          return;
        }
      }
      tries += 1;
      if (tries < READ_ATTEMPT_MAX_TRIES) {
        timer = setTimeout(attempt, READ_ATTEMPT_RETRY_MS);
      }
    };
    attempt();
    return () => {
      cancelled = true;
      if (timer != null) clearTimeout(timer);
    };
  }, [activeAgent.id, conversationReady, onConversationRead, browsing, location]);

  // A conversation that stays open and pinned to the latest viewport should
  // never keep showing unread for a message it already rendered. The initial
  // read covers reloads; this covers content that arrives afterwards without
  // any scroll or visibility change.
  useEffect(() => {
    if (conversationUnreadCount <= 0) return;
    if (!conversationReady || browsing || location) return;
    if (document.visibilityState !== "visible") return;
    const list = messageListRef.current;
    if (!list || !isScrolledNearBottom(list)) return;
    const now = Date.now();
    if (now - lastContentReadAttemptRef.current < CONTENT_READ_ATTEMPT_MIN_INTERVAL_MS) return;
    lastContentReadAttemptRef.current = now;
    onConversationRead();
  }, [
    activeAgent.id,
    conversationContentVersion,
    conversationUnreadCount,
    conversationReady,
    browsing,
    location,
    onConversationRead,
  ]);

  useEffect(() => {
    const markReadIfVisible = () => {
      const list = messageListRef.current;
      if (
        document.visibilityState === "visible" &&
        !browsing &&
        list &&
        isScrolledNearBottom(list)
      ) {
        onConversationRead();
      }
    };
    document.addEventListener("visibilitychange", markReadIfVisible);
    return () => document.removeEventListener("visibilitychange", markReadIfVisible);
  }, [activeAgent.id, onConversationRead, browsing]);

  async function sendDraftPrompt() {
    if (!canSendPrompt) return;
    try {
      await onSendPrompt(trimmedPrompt, attachments);
      writeStoredComposerDraft(activeAgent.id, "");
      setPrompt("");
      setAttachments([]);
    } catch {
      // Keep the draft in place; runtime-store exposes the user-facing error.
    }
  }

  async function handleSubmit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    await sendDraftPrompt();
  }

  async function stopCurrentRun() {
    const runId = activeAgent.currentRunId;
    if (!runId || abortingRun) return;
    try {
      await onAbortCurrentRun(runId);
    } catch {
      // Keep the composer usable; runtime-store exposes the user-facing error.
    }
  }

  function handlePromptChange(value: string) {
    setPrompt(value);
    writeStoredComposerDraft(activeAgent.id, value);
  }

  // Shared by the file input, composer drop, and clipboard paste.
  async function handleAttachmentFiles(files: FileList | File[] | null) {
    if (!files || files.length === 0) return;
    const next: OperatorPromptAttachment[] = [];
    for (const file of Array.from(files)) {
      next.push({
        kind: attachmentKindForFile(file),
        // Pasted clipboard files can carry an empty name; undefined falls back to the kind-label chip.
        name: file.name || undefined,
        mediaType: file.type,
        dataBase64: await fileToBase64(file),
      });
    }
    if (next.length > 0) {
      setAttachments((current) => [...current, ...next]);
    }
    if (fileInputRef.current) {
      fileInputRef.current.value = "";
    }
  }

  function composerDragHasFiles(event: DragEvent<HTMLFormElement>): boolean {
    const items = event.dataTransfer?.items;
    return Boolean(items && Array.from(items).some((item) => item.kind === "file"));
  }

  function handleComposerDragEnter(event: DragEvent<HTMLFormElement>) {
    if (sendingPrompt || !composerDragHasFiles(event)) return;
    event.preventDefault();
    dragCounterRef.current += 1;
    setComposerDragActive(true);
  }

  function handleComposerDragOver(event: DragEvent<HTMLFormElement>) {
    if (sendingPrompt || !composerDragHasFiles(event)) return;
    event.preventDefault();
    if (event.dataTransfer) {
      event.dataTransfer.dropEffect = "copy";
    }
  }

  function handleComposerDragLeave(event: DragEvent<HTMLFormElement>) {
    if (sendingPrompt || !composerDragHasFiles(event)) return;
    event.preventDefault();
    dragCounterRef.current = Math.max(0, dragCounterRef.current - 1);
    if (dragCounterRef.current === 0) {
      setComposerDragActive(false);
    }
  }

  async function handleComposerDrop(event: DragEvent<HTMLFormElement>) {
    if (sendingPrompt || !composerDragHasFiles(event)) return;
    event.preventDefault();
    dragCounterRef.current = 0;
    setComposerDragActive(false);
    await handleAttachmentFiles(event.dataTransfer?.files ?? null);
  }

  function handleComposerPaste(event: ClipboardEvent<HTMLTextAreaElement>) {
    if (sendingPrompt) return;
    const files = composerPasteFiles(event.clipboardData);
    // Text-only pastes keep the browser default insertion.
    if (files.length === 0) return;
    event.preventDefault();
    void handleAttachmentFiles(files);
  }

  function handleDisclosureClick(event: MouseEvent<HTMLDivElement>) {
    const list = messageListRef.current;
    const target = event.target instanceof Element
      ? event.target.closest<HTMLElement>(".conversation-detail-toggle, .conversation-detail-older, summary")
      : null;
    if (!list || !target) return;
    // Opening evidence is a reading action: keep its trigger in place even if
    // the reader was following the bottom before clicking it.
    stickToBottomRef.current = false;
    readingAnchorRef.current = [{ element: target, offset: target.getBoundingClientRect().top - list.getBoundingClientRect().top }];
    setShowJumpToLatest(true);
  }

  function handleMessageListScroll() {
    const list = messageListRef.current;
    if (!list) return;
    // Ignore only our own correction. A real subsequent scroll (including
    // momentum in the same frame) must update the anchor and paginate.
    if (restoredScrollTopRef.current !== null && Math.abs(list.scrollTop - restoredScrollTopRef.current) < 1) return;
    restoredScrollTopRef.current = null;
    rememberReadingAnchor();
    if (userScrollIntentRef.current) {
      // Continued scrolling while intent is active (e.g. momentum after a
      // trackpad flick) keeps the intent window open so programmatic bottom
      // scrolls cannot hijack it mid-gesture.
      scheduleUserScrollIntentClear(userScrollIntentRef, userScrollIntentTimerRef);
    }
    const nearBottom = isScrolledNearBottom(list);
    if (
      looksLikeProgrammaticBottomScroll({
        autoScrollActive: autoStickToBottomRef.current,
        userScrollIntent: userScrollIntentRef.current,
        nearBottom,
      })
    ) {
      stickToBottomRef.current = true;
      return;
    }
    // Layout and result hydration can emit scroll events without user input.
    // Only an intentional scroll changes whether subsequent updates follow.
    if (!userScrollIntentRef.current) return;
    if (browsing) {
      stickToBottomRef.current = false;
      setShowJumpToLatest(true);
      if (list.scrollTop < 128 && conversation?.model.hasMoreHistory
        && conversation.model.historyState.kind === "idle") {
        conversation.onLoadOlderHistory();
      }
      if (nearBottom && conversation?.hasNewerHistory
        && conversation.newerHistoryState?.kind !== "loading"
        && conversation.newerHistoryState?.kind !== "error") {
        conversation.onLoadNewerHistory?.();
      }
      return;
    }
    stickToBottomRef.current = nearBottom;
    setShowJumpToLatest(!nearBottom);
    if (stickToBottomRef.current) onConversationRead();
  }

  function toggleModelPicker() {
    const opening = !modelPickerOpen;
    if (opening) setOptionPopover(null);
    setModelPickerOpen(opening);
    if (opening && !isAcpDriver && !modelCatalogLoading && modelCatalog.options.length === 0) {
      void onRefreshModels();
    }
  }

  function closeModelPickerAndFocusTrigger() {
    setModelPickerOpen(false);
    modelPickerRef.current?.querySelector<HTMLButtonElement>(".model-button")?.focus();
  }

  async function handleRefreshAcpModels() {
    if (!onRefreshAcpModels || acpModelRefreshing) return;
    setAcpModelRefreshError(null);
    setAcpModelRefreshing(true);
    try {
      await onRefreshAcpModels();
    } catch (error) {
      setAcpModelRefreshError(
        error instanceof Error && error.message.trim()
          ? error.message
          : t("modelUi.acpRefreshFailed"),
      );
    } finally {
      setAcpModelRefreshing(false);
    }
  }

  async function handleSelectAcpModel(id: string | null) {
    if (!onSetAcpModel || acpModelSaving || acpThinkingSaving) return;
    if (id !== null && !acpModel?.choices.some((choice) => choice.id === id)) return;
    if (acpOverride && id !== null && id === acpSelectedId) {
      closeModelPickerAndFocusTrigger();
      return;
    }
    setAcpModelSaveError(false);
    setAcpModelSaving(true);
    try {
      await onSetAcpModel(id);
      setAcpSavedSelection({ previous: acpRequestKey, id });
      if (modelMenuRef.current?.contains(document.activeElement)) closeModelPickerAndFocusTrigger();
      else setModelPickerOpen(false);
    } catch {
      setAcpModelSaveError(true);
    } finally {
      setAcpModelSaving(false);
    }
  }

  async function handleSelectAcpThinkingLevel(nextValue: string) {
    if (!onSetAcpThinkingLevel || acpThinkingSaving || acpModelSaving) return;
    const value = nextValue === ACP_THINKING_DEFAULT_VALUE ? null : nextValue;
    if (value !== null && !acpThinkingChoices.some((choice) => choice.value === value)) return;
    if (!acpThinkingOverride && !acpThinkingFailure && value === null) return;
    if (acpThinkingOverride && value !== null && value === acpThinkingPickerValue) return;
    setAcpThinkingSaveError(false);
    setAcpThinkingSaving(true);
    try {
      await onSetAcpThinkingLevel(value);
      setAcpSavedThinkingSelection({ previous: acpThinkingRequestKey, value });
    } catch {
      setAcpThinkingSaveError(true);
    } finally {
      setAcpThinkingSaving(false);
    }
  }

  async function handleSelectModel(option: RuntimeModelOption, reasoningEffort = selectedReasoningEffort) {
    if (!option.available || changingModel) return;

    // Switching models must win over a stale thinking level: fall back to auto
    // when the target model does not support the currently selected effort.
    reasoningEffort = resolveModelSwitchReasoningEffort(option, reasoningEffort);
    setSelectedReasoningEffort(reasoningEffort);

    setChangingModel(option.routeRef);
    try {
      await onSetModel(option.routeRef, option.supportsReasoningEffort && reasoningEffort !== "auto" ? reasoningEffort : undefined, option.routeRef === selectedModelRoute ? activeAgent.modelServiceTierOverride : undefined);
      rememberModel(option.routeRef);
      setModelPickerOpen(false);
    } catch {
      // Store exposes the user-facing error.
    } finally {
      setChangingModel(null);
    }
  }

  async function handleClearModel() {
    if (changingModel) return;
    setChangingModel("runtime-default");
    try {
      await onClearModel();
      setModelPickerOpen(false);
    } catch {
      // Store exposes the user-facing error.
    } finally {
      setChangingModel(null);
    }
  }

  async function handleServiceTierChange(value: string) {
    if (changingModel || !hasServiceTier) return;
    setOptionPopover(null);
    setChangingModel("service_tier:" + value);
    try {
      await onSetModel(selectedModelRoute, activeAgent.modelReasoningEffort, value === "inherit" ? undefined : value);
    } catch {
      // Store exposes the error and retains the previous selection.
    } finally {
      setChangingModel(null);
    }
  }

  async function handleReasoningChange(effort: string) {
    setSelectedReasoningEffort(effort);
    setOptionPopover(null);
    if (changingModel || !activeModelSupportsReasoning) return;
    setChangingModel("reasoning:" + effort);
    try {
      await onSetModel(selectedModelRoute, effort !== "auto" ? effort : undefined, activeAgent.modelServiceTierOverride);
    } catch {
      // Store exposes the user-facing error.
    } finally {
      setChangingModel(null);
    }
  }

  return (
    <section className="page agent-page" aria-label={t("agent.conversationAria")}>
      <div className="agent-workbench">
        <section className="conversation-pane">
          <div className="conversation-header">
            {parentAgentId ? (
              <div className="conversation-parent-status" role="note">
                <strong>{t("agentAccess.subagent")}</strong>
                {parentAgentName && parentAgentName !== parentAgentId ? (
                  <span title={parentAgentId}> · {parentAgentName}</span>
                ) : null}
                {" · "}
                <a
                  href={pathForRoute("agent", parentAgentId)}
                  onClick={(event) => {
                    if (!onBackToParent || !isPlainLeftClick(event)) return;
                    event.preventDefault();
                    onBackToParent();
                  }}
                >
                  {t("agentAccess.backToParent")}
                </a>
                {parentTaskId ? <span> · {t("agentAccess.parentTask")}: <code>{parentTaskId}</code></span> : null}
              </div>
            ) : null}
            {conversation?.accessRefreshNotice ? (
              <div className="conversation-sync-status">
                <div className="conversation-status-banner" role="status">
                  <Info size={14} aria-hidden="true" />
                  <span title={conversation.accessRefreshNotice}>
                    {conversation.accessRefreshNotice}
                  </span>
                  {conversation.onRetryAccess ? (
                    <button type="button" onClick={conversation.onRetryAccess}>
                      <RefreshCw size={13} aria-hidden="true" />
                      {t("agentPage.retry")}
                    </button>
                  ) : null}
                </div>
              </div>
            ) : conversation ? <ConversationSyncStatus model={conversation.model} onRetry={conversation.onRetry} backgroundAccessCheck={conversation.backgroundAccessCheck} /> : <div className="conversation-sync-status" />}
          </div>
          <div className="message-list" ref={messageListRef} onScroll={handleMessageListScroll} onClickCapture={handleDisclosureClick}>
            <div className="message-list-content" ref={messageContentRef}>
              {location ? (
                <div className={`conversation-location-status is-${location.kind}`} role={location.kind === "error" ? "alert" : "status"} aria-live="polite">
                  <span>{t(location.kind === "source_only" ? "agentPage.location.sourceOnly"
                    : location.kind === "error" ? location.reason === "legacy" ? "agentPage.location.legacyUnavailable"
                      : location.reason === "unsupported" ? "agentPage.location.unsupported"
                        : location.reason === "runtime" ? "agentPage.location.runtimeUnavailable" : "agentPage.location.failed"
                    : location.kind === "ready" && positionedRequest === location.requestId ? "agentPage.location.located"
                    : "agentPage.location.loading")}</span>
                  {location.error ? <span>{location.error}</span> : null}
                  {location.kind === "error" && !location.reason ? (
                    <Button type="button" size="sm" variant="secondary" onClick={conversation?.onRetryLocation}>
                      {t("agentPage.location.retry")}
                    </Button>
                  ) : null}
                </div>
              ) : null}
              {conversation !== undefined ? (
                conversation.model.hasMoreHistory ||
                conversation.model.historyState.kind === "loading" ||
                conversation.model.historyState.kind === "error" ? (
                  <div className="history-loader">
                    {conversation.model.historyState.kind === "error" ? <span role="alert">{t("agentPage.location.olderFailed")}</span> : null}
                    <Button
                      type="button"
                      size="sm"
                      variant="secondary"
                      disabled={conversation.model.historyState.kind === "loading"}
                      onClick={() => { rememberReadingAnchor(); conversation.onLoadOlderHistory(); }}
                    >
                      {conversation.model.historyState.kind === "loading"
                        ? t("agent.loadingEarlier")
                        : t("agent.loadEarlier")}
                    </Button>
                  </div>
                ) : null
              ) : null}
              {historyTruncated && onAcknowledgeTruncation ? (
                <div className="history-status truncation-notice" role="status">
                  <span>{t("app.truncationNotice")}</span>
                  <Button type="button" size="sm" variant="secondary" onClick={onAcknowledgeTruncation}>
                    {t("app.truncationAcknowledge")}
                  </Button>
                </div>
              ) : null}
              {syncError ? (
                <SyncRecoveryStatus
                  error={syncError}
                  retryAttempt={syncRetryAttempt}
                  onRetry={onRetrySync}
                />
              ) : null}
              {conversation ? (
                <AgentMentionContext.Provider value={mentions}>
                  <ConversationTimeline
                    model={conversation.model}
                    locatedAnchor={location?.kind === "ready" ? location.anchor : undefined}
                    revealTarget={location?.kind === "ready" && location.anchor && positionedRequest !== location.requestId
                      ? { anchor: location.anchor, turnId: location.turnId } : undefined}
                    onOpenWorkItemId={conversation.onOpenWorkItemId}
                    onOpenTask={onOpenTask}
                    toolDetails={conversation.toolDetails}
                    selectedActivityId={conversation.selectedActivityId}
                    onLoadToolDetail={conversation.onLoadToolDetail}
                    onInspectActivity={conversation.onInspectActivity}
                    onLoadMessageText={conversation.onLoadMessageText}
                    onLoadBrief={conversation.onLoadBrief}
                    onLoadDetail={conversation.onLoadDetail}
                    onLoadOlderActivities={conversation.onLoadOlderActivities}
                    onRetry={conversation.onRetry}
                    onPreviewTurnDeletion={conversation.onPreviewTurnDeletion}
                    onDeleteTurnContent={conversation.onDeleteTurnContent}
                    briefRecord={conversation.briefRecord}
                    briefLoadState={conversation.briefLoadState}
                    detailLoadState={conversation.detailLoadState}
                  />
                </AgentMentionContext.Provider>
              ) : (
                <div className="conversation-loading" role="status" aria-label={t("common.loading")}>
                  <LoaderCircle size={24} className="spin" />
                  <span>{t("common.syncing")}</span>
                </div>
              )}
              {conversation?.hasNewerHistory || conversation?.newerHistoryState?.kind === "loading" || conversation?.newerHistoryState?.kind === "error" ? (
                <div className="history-loader">
                  {conversation.newerHistoryState?.kind === "error" ? <span role="alert">{t("agentPage.location.newerFailed")}</span> : null}
                  <Button type="button" size="sm" variant="secondary" disabled={conversation.newerHistoryState?.kind === "loading"}
                    onClick={() => { rememberReadingAnchor(); conversation.onLoadNewerHistory?.(); }}>
                    {t(conversation.newerHistoryState?.kind === "loading" ? "agentPage.location.loadingNewer" : "agentPage.location.loadNewer")}
                  </Button>
                </div>
              ) : null}
            </div>
          </div>
          <div className={browsing ? "conversation-jump-anchor is-browsing" : "conversation-jump-anchor"}>
            {showJumpToLatest || browsing ? (
              <button type="button" className="conversation-jump" onClick={() => {
                if (location || browsing) conversation?.onReturnToLatest?.();
                browsingRef.current = false;
                scrollToConversationBottom();
              }}>
                <ArrowDown size={14} />{t("agentPage.backToLatest")}
              </button>
            ) : null}
          </div>

          <CurrentWorkBar key={activeAgent.id} agent={activeAgent}
            conversation={conversation?.model} onOpenWorkItem={onOpenWorkItem} onOpenTask={onOpenTask} />
          <ProviderCooldownNotice wait={activeAgent.providerCooldownWait}
            needsReview={activeAgent.providerNeedsReview && !activeAgent.currentRunId}
            stopping={abortingRun || !activeAgent.currentRunId}
            onStop={() => void stopCurrentRun()}
            onInterject={() => composerTextareaRef.current?.focus()} />
          {sendDisabledReason
            ? <ComposerInputNotice reason={sendDisabledReason} onStart={onStartAgent} />
            : null}
          {isAcpDriver && (acpSwitchFailed || (acpModelSaveError && !acpMenuVisible)) ? (
            <div className="composer-status acp-model-error">
              <span role="alert">{t(acpSwitchFailed ? "modelUi.acpSwitchFailed" : "modelUi.acpSaveFailed")}</span>
              <Button type="button" size="sm" variant="ghost" onClick={() => setModelPickerOpen(true)}>{t("modelUi.acpChooseAgain")}</Button>
            </div>
          ) : null}
          {isAcpDriver && acpThinkingFailure ? (
            <div className="composer-status acp-model-error">
              <span role="alert">
                {acpThinkingSaveError ? `${acpThinkingFailure} ${t("modelUi.acpThinkingSaveFailed")}` : acpThinkingFailure}
              </span>
              <Button
                type="button"
                size="sm"
                variant="ghost"
                disabled={!onSetAcpThinkingLevel || acpThinkingSaving || acpModelSaving}
                onClick={() => void handleSelectAcpThinkingLevel(ACP_THINKING_DEFAULT_VALUE)}
              >
                {t("agent.clearOverride")}
              </Button>
            </div>
          ) : null}
          <form
            className={composerDragActive ? "composer composer--drag" : "composer"}
            aria-label={t("agent.sendInputAria", { id: activeAgent.id })}
            onSubmit={handleSubmit}
            onDragEnter={handleComposerDragEnter}
            onDragOver={handleComposerDragOver}
            onDragLeave={handleComposerDragLeave}
            onDrop={handleComposerDrop}
          >
            {composerDragActive ? (
              <div className="composer-drop-overlay" aria-hidden="true">
                <span>{t("agent.dropImageHint")}</span>
              </div>
            ) : null}
            <ComposerTextarea
              ref={composerTextareaRef}
              agents={agents}
              placeholder={t("agent.sendInputPlaceholder", { id: activeAgent.id })}
              value={prompt}
              disabled={sendingPrompt}
              onChange={handlePromptChange}
              onSend={sendDraftPrompt}
              onPaste={handleComposerPaste}
            />
            <input
              ref={fileInputRef}
              className="composer-file-input"
              type="file"
              multiple
              disabled={sendingPrompt}
              onChange={(event) => void handleAttachmentFiles(event.target.files)}
            />
            {attachments.length > 0 ? (
              <div className="composer-attachments" aria-label="Attachments">
                {attachments.map((attachment, index) => (
                  <span className="composer-attachment" key={`${attachment.name ?? attachment.kind}:${index}`}>
                    {attachment.name ?? `${attachment.kind} ${index + 1}`}
                    <button
                      type="button"
                      aria-label={`Remove ${attachment.name ?? `${attachment.kind} ${index + 1}`}`}
                      onClick={() => setAttachments((current) => current.filter((_, itemIndex) => itemIndex !== index))}
                    >
                      ×
                    </button>
                  </span>
                ))}
              </div>
            ) : null}
            {promptError ? (
              <div className="composer-status" role="alert">
                {promptError}
              </div>
            ) : null}
            {abortError ? (
              <div className="composer-status" role="alert">
                {abortError}
              </div>
            ) : null}
            <div className="composer-toolbar">
              <div className="composer-right">
                <Button
                  className="attachment-button"
                  type="button"
                  size="icon"
                  variant="ghost"
                  aria-label={t("agentPage.attachFiles")}
                  title={t("agentPage.attachFiles")}
                  disabled={sendingPrompt}
                  onClick={() => fileInputRef.current?.click()}
                >
                  <Paperclip size={16} />
                </Button>
                <div className="model-picker" ref={modelPickerRef}>
                  <Button
                    className={`model-button${(isAcpDriver ? acpOverride : activeAgent.modelSource === "agent_override") ? " is-override" : ""}`}
                    type="button"
                    variant="secondary"
                    aria-expanded={modelPickerOpen}
                    aria-haspopup="dialog"
                    aria-label={isAcpDriver ? acpTriggerLabel : activeModelTitle}
                    title={isAcpDriver ? acpTriggerLabel : activeModelTitle}
                    onClick={toggleModelPicker}
                  >
                    {(isAcpDriver ? acpOverride : activeAgent.modelSource === "agent_override") ? <span className="model-override-dot" aria-hidden="true" /> : null}
                    <span className="model-button-label">{isAcpDriver ? acpTriggerLabel : shortModelLabel(activeAgent.model)}</span>
                    <span aria-hidden="true">⌄</span>
                  </Button>
                  {!isAcpDriver && hasServiceTier ? (
                    <ComposerOptionPicker
                      kind="speed"
                      title={t("agent.speedMode")}
                      label={speedLabel}
                      triggerLabel={t("agent.speedAria", { speed: speedLabel })}
                      icon={speedValue === "fast" || speedValue === "ultrafast" ? <Zap className="composer-option-icon" size={14} aria-hidden="true" /> : <Gauge size={14} aria-hidden="true" />}
                      value={speedValue}
                      options={[
                        { value: "inherit", label: t("agent.speedAuto") },
                        ...serviceTierValues.map((value) => ({ value, label: serviceTierLabel(value) })),
                      ]}
                      description={`${t("agent.speedAutoHint")} ${speedValue === "ultrafast" ? t("agent.ultrafastUsageHint") : t("agent.fastUsageHint")}`}
                      disabled={changingModel !== null}
                      open={optionPopover === "speed"}
                      onOpenChange={(open) => { if (open) setModelPickerOpen(false); setOptionPopover(open ? "speed" : null); }}
                      onChange={(value) => void handleServiceTierChange(value)}
                    />
                  ) : null}
                  {!isAcpDriver && activeModelSupportsReasoning ? (
                    <ComposerOptionPicker
                      kind="thinking"
                      title={t("agent.thinkingLevel")}
                      label={reasoningEffortLabel(activeReasoningBadge ?? "auto", t)}
                      triggerLabel={t("agent.thinkingAria", { level: reasoningEffortLabel(activeReasoningBadge ?? "auto", t) })}
                      icon={(
                        <svg className="composer-option-icon" width="14" height="14" viewBox="0 0 16 16" fill="none" aria-hidden="true">
                          <path d="M8 1.5L6 6H2.5L5.5 8.5L4 13L8 10L12 13L10.5 8.5L13.5 6H10L8 1.5Z" stroke="currentColor" strokeWidth="1.3" strokeLinejoin="round" fill="none" />
                        </svg>
                      )}
                      value={activeReasoningBadge ?? "auto"}
                      options={["auto", ...(activeModelOption?.reasoningEffortOptions ?? [])].map((effort) => ({ value: effort, label: reasoningEffortLabel(effort, t) }))}
                      disabled={changingModel !== null}
                      open={optionPopover === "thinking"}
                      onOpenChange={(open) => { if (open) setModelPickerOpen(false); setOptionPopover(open ? "thinking" : null); }}
                      onChange={(effort) => void handleReasoningChange(effort)}
                    />
                  ) : null}
                  {isAcpDriver && acpThinkingChoices.length > 0 ? (
                    <ComposerOptionPicker
                      kind="thinking"
                      title={t("agent.thinkingLevel")}
                      label={acpThinkingLabel}
                      triggerLabel={t("agent.thinkingAria", { level: acpThinkingLabel })}
                      icon={(
                        <svg className="composer-option-icon" width="14" height="14" viewBox="0 0 16 16" fill="none" aria-hidden="true">
                          <path d="M8 1.5L6 6H2.5L5.5 8.5L4 13L8 10L12 13L10.5 8.5L13.5 6H10L8 1.5Z" stroke="currentColor" strokeWidth="1.3" strokeLinejoin="round" fill="none" />
                        </svg>
                      )}
                      value={acpThinkingPickerValue}
                      options={[
                        {
                          value: ACP_THINKING_DEFAULT_VALUE,
                          label: acpThinkingDefaultDisplay
                            ? t("modelUi.acpThinkingDefaultWithValue", { level: acpThinkingDefaultDisplay })
                            : t("modelUi.acpThinkingDefault"),
                        },
                        ...acpThinkingChoices.map((choice) => ({ value: choice.value, label: choice.name })),
                      ]}
                      description={acpThinkingDescription}
                      isOverride={acpThinkingOverride}
                      disabled={!onSetAcpThinkingLevel || acpThinkingSaving || acpModelSaving}
                      open={optionPopover === "thinking"}
                      onOpenChange={(open) => { if (open) setModelPickerOpen(false); setOptionPopover(open ? "thinking" : null); }}
                      onChange={(level) => void handleSelectAcpThinkingLevel(level)}
                    />
                  ) : null}
                  {modelPickerOpen && modelMenuStyle ? (
                    createPortal(
                      <div className="model-menu" ref={modelMenuRef} tabIndex={isAcpDriver ? -1 : undefined} onKeyDown={(event) => { if (event.key === "Escape") { event.stopPropagation(); closeModelPickerAndFocusTrigger(); } }} role="dialog" aria-label={t("agent.switchModelAria")} style={modelMenuStyle}>
                      {isAcpDriver ? (
                        <AcpModelOptions
                          choices={acpModel?.choices ?? []}
                          choicesSource={acpModel?.choices_source ?? undefined}
                          override={Boolean(acpOverride)}
                          selectedId={acpSelectedId}
                          defaultModelLabel={acpDefaultLabel}
                          running={Boolean(activeAgent.currentRunId)}
                          disabled={!onSetAcpModel || acpModelSaving || acpThinkingSaving}
                          saveError={acpModelSaveError}
                          canRefresh={Boolean(acpModel?.can_refresh_choices && onRefreshAcpModels)}
                          refreshing={acpModelRefreshing}
                          refreshError={acpModelRefreshError}
                          onRefresh={() => void handleRefreshAcpModels()}
                          onSelect={(id) => void handleSelectAcpModel(id)}
                        />
                      ) : (
                      <>
                      <div className="model-menu-header">
                        <div>
                          <strong>{t("agent.switchModel")}</strong>
                          <span>{t("modelUi.scopeHint")}</span>
                        </div>
                        <Button type="button" size="sm" variant="ghost" disabled={modelCatalogLoading} onClick={() => void onRefreshModels()}>
                          {modelCatalogLoading ? t("common.loading") : t("common.refresh")}
                        </Button>
                      </div>
                      {modelCatalog.stale ? (
                        <div className="model-picker-status" role="alert">
                          {t("agent.cachedModelCatalog")}
                          {modelCatalogError ? ` ${modelCatalogError}` : ""}
                        </div>
                      ) : modelCatalogError ? (
                        <div className="model-picker-status" role="alert">
                          {modelCatalogError}
                        </div>
                      ) : null}
                      {activeAgent.currentRunId ? <p className="model-next-selection" role="status" title={activeAgent.modelSelection}>{t("modelUi.nextRunSelection", { model: selectionLabel })}</p> : null}
                      <button
                        className={`model-option ${activeAgent.modelSource !== "agent_override" ? "is-active" : ""}`}
                        type="button"
                        disabled={changingModel !== null || activeAgent.modelSource !== "agent_override"}
                        onClick={handleClearModel}
                      >
                        <span>
                          <strong>{t("agent.runtimeDefault")}</strong>
                          <small>{activeAgent.runtimeDefaultModel ?? t("agent.clearOverride")}</small>
                        </span>
                        {changingModel === "runtime-default" ? <em>{t("common.saving")}</em> : null}
                      </button>
                      <ModelList options={modelCatalog.options} value={activeAgent.modelSelection ?? activeAgent.model} autoFocus disabled={changingModel !== null}
                        onSelect={(option) => void handleSelectModel(option)} />
                      <a className="model-browser-more" href="/settings?tab=providers">{t("modelUi.manageServices")}</a>
                      {!modelCatalogLoading && modelCatalog.options.length === 0 ? (
                        <EmptyState
                          className="model-picker-empty"
                          icon={<Unplug size={20} />}
                          title={t("agent.noModelCatalog")}
                          description={t("agent.modelRefreshDesc")}
                        />
                      ) : null}
                      </>
                      )}
                      </div>,
                      document.body,
                    )
                  ) : null}
                </div>
                {composerAction === "stop-run" ? (
                  <Button
                    className="send-button send-button--stop"
                    type="button"
                    size="icon"
                    variant="accent"
                    aria-label={t("agent.stopCurrentTurn")}
                    title={t("agent.stopCurrentTurnHint")}
                    disabled={!canStopCurrentRun}
                    onClick={() => void stopCurrentRun()}
                  >
                    {abortingRun ? <LoaderCircle size={16} className="animate-spin" /> : <Square size={14} />}
                  </Button>
                ) : (
                  <Button className="send-button" type="submit" size="icon" variant="accent" aria-label={t("agentPage.send")} disabled={!canSendPrompt}>
                    {sendingPrompt ? <LoaderCircle size={16} className="animate-spin" /> : <ArrowUp size={16} />}
                  </Button>
                )}
              </div>
            </div>
          </form>
        </section>
      </div>
    </section>
  );
}

export function reasoningEffortLabel(effort: string, t: (key: string, options?: Record<string, unknown>) => string): string {
  const normalized = effort.trim().toLowerCase();
  if (
    normalized === "auto" ||
    normalized === "low" ||
    normalized === "medium" ||
    normalized === "high" ||
    normalized === "xhigh" ||
    normalized === "max"
  ) {
    return t(`agentPage.reasoningEffort.${normalized}`);
  }
  return effort.charAt(0).toUpperCase() + effort.slice(1);
}

function shortModelLabel(model: string): string {
  const parts = model.split("/");
  return parts[parts.length - 1] || model;
}

export function resolveModelSwitchReasoningEffort(option: RuntimeModelOption, requestedEffort: string): string {
  if (!option.supportsReasoningEffort) return "auto";
  if (requestedEffort !== "auto" && !option.reasoningEffortOptions.includes(requestedEffort)) return "auto";
  return requestedEffort;
}

function modelButtonTitle(model: string, reasoningEffort: string | undefined, isModelOverride: boolean): string {
  const details = [compactModelRouteDisplay(model)];
  if (reasoningEffort) details.push(`reasoning effort: ${reasoningEffort}`);
  if (isModelOverride) details.push("model override");
  return details.join(" · ");
}


function titleCase(value: string): string {
  return value.charAt(0).toUpperCase() + value.slice(1);
}

function isScrolledNearBottom(list: HTMLElement): boolean {
  return list.scrollHeight - list.scrollTop - list.clientHeight < BOTTOM_SCROLL_THRESHOLD;
}

export function isScrollKey(key: string): boolean {
  return (
    key === "ArrowUp" ||
    key === "ArrowDown" ||
    key === "PageUp" ||
    key === "PageDown" ||
    key === "Home" ||
    key === "End" ||
    key === " " ||
    key === "Spacebar"
  );
}

// A scroll event is only treated as our own programmatic bottom scroll when
// no user scroll input is active and the scroll position actually matches the
// programmatic target. Anything else reflects real user intent and must be
// evaluated against the current position.
export function looksLikeProgrammaticBottomScroll(state: {
  autoScrollActive: boolean;
  userScrollIntent: boolean;
  nearBottom: boolean;
}): boolean {
  return state.autoScrollActive && !state.userScrollIntent && state.nearBottom;
}

function scheduleUserScrollIntentClear(
  intentRef: MutableRefObject<boolean>,
  timerRef: MutableRefObject<number | null>,
): void {
  intentRef.current = true;
  if (timerRef.current !== null) {
    window.clearTimeout(timerRef.current);
  }
  timerRef.current = window.setTimeout(() => {
    timerRef.current = null;
    intentRef.current = false;
  }, USER_SCROLL_INTENT_CLEAR_MS);
}

function clearUserScrollIntent(
  intentRef: MutableRefObject<boolean>,
  timerRef: MutableRefObject<number | null>,
): void {
  if (timerRef.current !== null) {
    window.clearTimeout(timerRef.current);
    timerRef.current = null;
  }
  intentRef.current = false;
}

export function SyncRecoveryStatus({
  error,
  retryAttempt,
  onRetry,
}: {
  error: string;
  retryAttempt?: number;
  onRetry: () => void;
}) {
  const { t } = useTranslation();
  return (
    <div className="history-status history-status--recovering sync-recovery-status" role="alert">
      <span>
        {t("agent.syncRecoveryFailed", { attempt: retryAttempt ?? 1 })}: {error}
      </span>
      <Button type="button" size="sm" variant="secondary" onClick={onRetry}>
        {t("agent.retrySync")}
      </Button>
    </div>
  );
}
