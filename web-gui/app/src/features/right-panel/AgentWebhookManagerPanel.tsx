import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  AlertTriangle,
  Check,
  Copy,
  Plus,
  RefreshCw,
  RotateCw,
  ShieldAlert,
  Trash2,
  Webhook,
  X,
} from "lucide-react";
import { useTranslation } from "react-i18next";

import { Badge } from "../../components/ui/Badge";
import { Button } from "../../components/ui/Button";
import { CollapsibleInspectorCard } from "./AgentOverviewPanel";
import { createRuntimeClient, parseRfc3339Timestamp } from "../../runtime/client";
import { useRuntimeStore } from "../../runtime/runtime-store";
import type {
  AgentInboxWebhookEnsureResult,
  AgentInboxWebhookListResult,
  AgentInboxWebhookNotifyPolicy,
  AgentInboxWebhookStatus,
  AgentInboxWebhookSummary,
  RuntimeConnection,
} from "../../runtime/types";

type WebhookBadgeTone = "neutral" | "accent" | "success" | "warning" | "danger" | "muted";

export interface WebhookRuntimeIdentity {
  runtimeId?: string;
  visibilityScopeId?: string;
  eventLogEpoch?: string;
}

export function getWebhookConnectionSessionKey(
  connection?: RuntimeConnection,
  identity?: WebhookRuntimeIdentity,
): string {
  if (!connection) return "none";
  return JSON.stringify([
    connection.mode,
    connection.source,
    connection.baseUrl ?? "",
    Boolean(connection.hasToken),
    Boolean(connection.controlTokenRequired),
    Boolean(connection.authRequired),
    connection.summary ?? "",
    identity?.runtimeId ?? "",
    identity?.visibilityScopeId ?? "",
    identity?.eventLogEpoch ?? "",
  ]);
}

export function webhookStatusTone(status: AgentInboxWebhookStatus): WebhookBadgeTone {
  switch (status) {
    case "active":
      return "success";
    case "opening":
      return "accent";
    case "paused":
      return "warning";
    case "degraded":
    case "revoked":
      return "danger";
    default:
      return "neutral";
  }
}

export function isLoopbackWebhookUrl(rawUrl: string): boolean {
  try {
    const parsed = new URL(rawUrl);
    const host = parsed.hostname.toLowerCase();
    return (
      host === "localhost" ||
      host === "127.0.0.1" ||
      host === "::1" ||
      host === "[::1]" ||
      host.startsWith("127.")
    );
  } catch {
    return false;
  }
}

export function formatWebhookTimestamp(
  value: string | null | undefined,
): { display: string; dateTime?: string } {
  const parsed = parseRfc3339Timestamp(value);
  if (!parsed || typeof value !== "string") {
    return { display: "—" };
  }
  return {
    display: parsed.toLocaleString(),
    dateTime: value.trim(),
  };
}

function extractWebhookTokenFromUrl(rawUrl: string): string | null {
  const match = /\/api\/(?:inbox\/webhooks|callbacks\/wake)\/([^/?#\s"'<>]+)/i.exec(rawUrl);
  return match?.[1] ?? null;
}

export function sanitizeWebhookErrorMessage(
  err: unknown,
  fallback: string,
  secrets?: readonly (string | null | undefined)[],
): string {
  const raw = err instanceof Error ? err.message : typeof err === "string" ? err : "";
  let cleaned = raw;
  if (secrets) {
    for (const secret of secrets) {
      if (!secret) continue;
      cleaned = cleaned.split(secret).join("[redacted]");
      try {
        const encoded = encodeURIComponent(secret);
        if (encoded && encoded !== secret) {
          cleaned = cleaned.split(encoded).join("[redacted]");
        }
      } catch {
        // Ignore malformed URI sequences.
      }
    }
  }
  cleaned = cleaned
    .replace(/(\/api\/inbox\/webhooks\/)[^\s"'<>?#]+/gi, "$1[redacted]")
    .replace(/(\/api\/callbacks\/wake\/)[^\s"'<>?#]+/gi, "$1[redacted]")
    .replace(/\biwh[_-][A-Za-z0-9._-]+\b/gi, "[redacted]")
    .replace(/\b(Bearer\s+)[^\s"'<>]+/gi, "$1[redacted]")
    .replace(/([?&](?:token|access_token|secret|api_key)=)[^&\s"'<>]+/gi, "$1[redacted]")
    .replace(/[\r\n\t]+/g, " ")
    .replace(/\s{2,}/g, " ")
    .trim();
  return cleaned || fallback;
}

function parseOptionalNonNegativeInt(raw: string): number | null | "invalid" {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  if (!/^\d+$/.test(trimmed)) return "invalid";
  const parsed = Number(trimmed);
  if (!Number.isSafeInteger(parsed) || parsed < 0) return "invalid";
  return parsed;
}

type OverviewLoadStatus = "idle" | "loading" | "ready" | "error";

interface OverviewScopeState {
  scopeKey: string;
  webhooks: AgentInboxWebhookSummary[];
  loadStatus: OverviewLoadStatus;
  error?: string;
}

function createInitialOverviewState(scopeKey: string, expanded: boolean): OverviewScopeState {
  return {
    scopeKey,
    webhooks: [],
    loadStatus: expanded ? "loading" : "idle",
    error: undefined,
  };
}

export function AgentWebhooksOverviewSection({
  agentId,
  connection,
  onOpenWebhookManager,
}: {
  agentId: string;
  connection: RuntimeConnection;
  onOpenWebhookManager: () => void;
}) {
  const { t } = useTranslation();
  const tRef = useRef(t);
  tRef.current = t;
  const discoveryIdentity = useRuntimeStore((state) => state.discovery?.identity);
  const connectionSessionKey = useMemo(
    () => getWebhookConnectionSessionKey(connection, discoveryIdentity),
    [connection, discoveryIdentity],
  );
  const scopeKey = `${connectionSessionKey}\0${agentId}`;
  const client = useMemo(
    () => createRuntimeClient(connection),
    // connectionSessionKey captures every runtime connection identity field.
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [connectionSessionKey],
  );

  const [expanded, setExpanded] = useState(false);
  const [state, setState] = useState<OverviewScopeState>(() =>
    createInitialOverviewState(scopeKey, false),
  );

  const mountedRef = useRef(true);
  const scopeVersionRef = useRef(0);
  const requestSeqRef = useRef(0);
  const inFlightRef = useRef(false);

  const runRefresh = useCallback(async () => {
    if (!mountedRef.current || inFlightRef.current) return;
    const capturedScopeVersion = scopeVersionRef.current;
    const capturedReqSeq = ++requestSeqRef.current;
    inFlightRef.current = true;

    const isCurrent = () =>
      mountedRef.current &&
      scopeVersionRef.current === capturedScopeVersion &&
      requestSeqRef.current === capturedReqSeq;

    setState((prev) => ({
      scopeKey,
      webhooks: prev.scopeKey === scopeKey ? prev.webhooks : [],
      loadStatus: "loading",
      error: undefined,
    }));

    try {
      const result = await client.listAgentInboxWebhooks(agentId);
      if (!isCurrent()) return;
      setState({
        scopeKey,
        webhooks: result.items,
        loadStatus: "ready",
        error: undefined,
      });
    } catch (err) {
      if (!isCurrent()) return;
      const sanitized = sanitizeWebhookErrorMessage(
        err,
        tRef.current("rightPanel.webhooks.loadFailed"),
      );
      setState((prev) => ({
        scopeKey,
        webhooks: prev.scopeKey === scopeKey ? prev.webhooks : [],
        loadStatus: "error",
        error: sanitized,
      }));
    } finally {
      if (isCurrent()) {
        inFlightRef.current = false;
      }
    }
  }, [agentId, client, scopeKey]);

  const runRefreshRef = useRef(runRefresh);
  runRefreshRef.current = runRefresh;

  useEffect(() => {
    mountedRef.current = true;
    scopeVersionRef.current += 1;
    requestSeqRef.current += 1;
    inFlightRef.current = false;
    setState(createInitialOverviewState(scopeKey, false));
    return () => {
      mountedRef.current = false;
      scopeVersionRef.current += 1;
      requestSeqRef.current += 1;
      inFlightRef.current = false;
    };
  }, [scopeKey]);

  useEffect(() => {
    if (!expanded) return;
    void runRefreshRef.current();
  }, [expanded, scopeKey]);

  const effectiveState =
    state.scopeKey === scopeKey ? state : createInitialOverviewState(scopeKey, expanded);
  const effectiveLoadStatus: OverviewLoadStatus =
    expanded && effectiveState.loadStatus === "idle" ? "loading" : effectiveState.loadStatus;
  const isLoading = effectiveLoadStatus === "loading";
  const webhooks = effectiveState.webhooks;
  const error = effectiveState.error;
  const showNoneConfigured = effectiveLoadStatus === "ready" && !error && webhooks.length === 0;

  const activeCount = useMemo(
    () => webhooks.filter((item) => item.status !== "revoked").length,
    [webhooks],
  );
  const degradedCount = useMemo(
    () =>
      webhooks.filter(
        (item) => item.status === "degraded" || (item.status !== "revoked" && Boolean(item.lastError)),
      ).length,
    [webhooks],
  );

  const handleOpenChange = (nextOpen: boolean) => {
    setExpanded(nextOpen);
    if (nextOpen) {
      setState((prev) =>
        prev.scopeKey === scopeKey && prev.loadStatus === "ready"
          ? prev
          : {
              scopeKey,
              webhooks: prev.scopeKey === scopeKey ? prev.webhooks : [],
              loadStatus: "loading",
              error: undefined,
            },
      );
    }
  };

  return (
    <CollapsibleInspectorCard
      title={
        expanded && effectiveLoadStatus === "ready"
          ? t("rightPanel.webhooks.cardTitle", { count: activeCount })
          : t("rightPanel.webhooks.title")
      }
      defaultOpen={false}
      onOpenChange={handleOpenChange}
      badge={
        degradedCount > 0 ? (
          <Badge tone="danger">
            {t("rightPanel.webhooks.degradedBadge", { count: degradedCount })}
          </Badge>
        ) : undefined
      }
    >
      <p className="inspector-muted">{t("rightPanel.webhooks.cardDesc")}</p>
      {error ? (
        <div className="agent-webhook-notice is-error" role="alert">
          <div className="agent-webhook-notice-body">
            <AlertTriangle size={14} aria-hidden="true" />
            <span>{error}</span>
          </div>
          <div className="agent-skill-actions">
            <button
              type="button"
              className="agent-skill-refresh"
              onClick={() => void runRefresh()}
              disabled={isLoading}
            >
              {t("rightPanel.webhooks.retryAction")}
            </button>
          </div>
        </div>
      ) : null}
      {webhooks.length > 0 ? (
        <ul className="inspector-list agent-skill-list">
          {webhooks.map((item) => (
            <li key={item.bindingId}>
              <button
                type="button"
                className="agent-skill-open"
                onClick={onOpenWebhookManager}
              >
                <div className="inspector-list-head">
                  <strong>{item.webhookName}</strong>
                  <span className="agent-connector-badges">
                    <Badge tone="neutral">{item.notifyPolicy}</Badge>
                    <Badge tone={webhookStatusTone(item.status)}>{item.status}</Badge>
                  </span>
                </div>
                <small>
                  {t("rightPanel.webhooks.overviewSummary", {
                    quietMs: item.quietWindowMs,
                    maxHoldMs: item.maxHoldMs,
                    fingerprint: item.tokenFingerprint,
                  })}
                </small>
              </button>
            </li>
          ))}
        </ul>
      ) : isLoading ? (
        <p className="inspector-muted">{t("common.loading")}</p>
      ) : showNoneConfigured ? (
        <p className="inspector-muted">{t("rightPanel.webhooks.noneConfigured")}</p>
      ) : null}
      <div className="agent-skill-actions">
        <button
          type="button"
          className="agent-skill-refresh"
          onClick={() => void runRefresh()}
          disabled={isLoading}
        >
          {isLoading ? t("common.refreshing") : t("common.refresh")}
        </button>
        <button type="button" onClick={onOpenWebhookManager}>
          {t("rightPanel.webhooks.manageAction")}…
        </button>
      </div>
    </CollapsibleInspectorCard>
  );
}

interface AgentWebhookManagerPanelProps {
  agentId: string;
  connection: RuntimeConnection;
}

type PendingConfirmation =
  | { kind: "rotate"; webhookName: string }
  | { kind: "revoke"; webhookName: string };

type ManagerLoadStatus = "loading" | "ready" | "error";

type PanelOperationKind = "list" | "create" | "reactivate" | "rotate" | "revoke";

interface ActiveOperationLock {
  id: number;
  kind: PanelOperationKind;
  scopeVersion: number;
  webhookName?: string;
}

interface RevealedWebhookSecret extends AgentInboxWebhookEnsureResult {
  scopeKey: string;
}

interface WriteRefreshFailure {
  webhookName: string;
  error: string;
}

interface ManagerScopeState {
  scopeKey: string;
  webhooks: AgentInboxWebhookSummary[];
  callbackBaseUrlIsLoopback: boolean;
  loadStatus: ManagerLoadStatus;
  listError?: string;
  writeRefreshFailure: WriteRefreshFailure | null;
  activeOp: { id: number; kind: PanelOperationKind; webhookName?: string } | null;
  actionError: string | null;
  feedback: string | null;
  revealed: RevealedWebhookSecret | null;
  copiedUrl: boolean;
  pendingConfirm: PendingConfirmation | null;
  showCreateForm: boolean;
  nameInput: string;
  policyInput: AgentInboxWebhookNotifyPolicy;
  quietWindowInput: string;
  maxHoldInput: string;
}

function createInitialManagerState(scopeKey: string): ManagerScopeState {
  return {
    scopeKey,
    webhooks: [],
    callbackBaseUrlIsLoopback: false,
    loadStatus: "loading",
    listError: undefined,
    writeRefreshFailure: null,
    activeOp: null,
    actionError: null,
    feedback: null,
    revealed: null,
    copiedUrl: false,
    pendingConfirm: null,
    showCreateForm: false,
    nameInput: "",
    policyInput: "coalesced",
    quietWindowInput: "",
    maxHoldInput: "",
  };
}

function doesRevealedMatchList(
  candidate: RevealedWebhookSecret | null,
  expectedScopeKey: string,
  expectedAgentId: string,
  listResult: AgentInboxWebhookListResult,
): boolean {
  if (!candidate) return false;
  if (candidate.scopeKey !== expectedScopeKey) return false;
  if (candidate.agentId !== expectedAgentId || listResult.agentId !== expectedAgentId) {
    return false;
  }
  const match = listResult.items.find(
    (item) =>
      item.bindingId === candidate.bindingId && item.webhookName === candidate.webhookName,
  );
  if (!match) return false;
  if (match.status !== "active" && match.status !== "degraded") return false;
  if (match.generation !== candidate.generation) return false;
  if (match.tokenFingerprint !== candidate.tokenFingerprint) return false;
  return true;
}

export function AgentWebhookManagerPanel({
  agentId,
  connection,
}: AgentWebhookManagerPanelProps) {
  const { t } = useTranslation();
  const tRef = useRef(t);
  tRef.current = t;
  const discoveryIdentity = useRuntimeStore((state) => state.discovery?.identity);
  const connectionSessionKey = useMemo(
    () => getWebhookConnectionSessionKey(connection, discoveryIdentity),
    [connection, discoveryIdentity],
  );
  const scopeKey = `${connectionSessionKey}\0${agentId}`;
  const client = useMemo(
    () => createRuntimeClient(connection),
    // connectionSessionKey captures every runtime connection identity field.
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [connectionSessionKey],
  );

  const [state, setState] = useState<ManagerScopeState>(() =>
    createInitialManagerState(scopeKey),
  );

  const mountedRef = useRef(true);
  const scopeVersionRef = useRef(0);
  const operationSeqRef = useRef(0);
  const listRequestSeqRef = useRef(0);
  const copyOpSeqRef = useRef(0);
  const activeOpRef = useRef<ActiveOperationLock | null>(null);
  const revealedRef = useRef<RevealedWebhookSecret | null>(null);
  const copiedResetTimerRef = useRef<number | null>(null);

  const clearCopiedResetTimer = useCallback(() => {
    if (copiedResetTimerRef.current !== null) {
      window.clearTimeout(copiedResetTimerRef.current);
      copiedResetTimerRef.current = null;
    }
  }, []);

  const invalidateRevealed = useCallback(() => {
    revealedRef.current = null;
    copyOpSeqRef.current += 1;
    clearCopiedResetTimer();
  }, [clearCopiedResetTimer]);

  const runListRefresh = useCallback(async () => {
    if (!mountedRef.current || activeOpRef.current !== null) return;
    const capturedScopeVersion = scopeVersionRef.current;
    const opId = ++operationSeqRef.current;
    const listReqSeq = ++listRequestSeqRef.current;

    activeOpRef.current = { id: opId, kind: "list", scopeVersion: capturedScopeVersion };
    // Cancel any in-flight copy callback while a refresh is reconciling state.
    copyOpSeqRef.current += 1;
    clearCopiedResetTimer();

    const isCurrentOp = () =>
      mountedRef.current &&
      scopeVersionRef.current === capturedScopeVersion &&
      activeOpRef.current?.id === opId &&
      listRequestSeqRef.current === listReqSeq;

    const priorSecretUrl = revealedRef.current?.webhookUrl;

    setState((prev) => {
      const base = prev.scopeKey === scopeKey ? prev : createInitialManagerState(scopeKey);
      return {
        ...base,
        activeOp: { id: opId, kind: "list" },
        copiedUrl: false,
        listError: undefined,
      };
    });

    try {
      const result = await client.listAgentInboxWebhooks(agentId);
      if (!isCurrentOp()) return;

      const keptRevealed = doesRevealedMatchList(
        revealedRef.current,
        scopeKey,
        agentId,
        result,
      )
        ? revealedRef.current
        : null;
      if (!keptRevealed && revealedRef.current) {
        invalidateRevealed();
      }

      setState((prev) => {
        const base = prev.scopeKey === scopeKey ? prev : createInitialManagerState(scopeKey);
        const nextPendingConfirm =
          base.pendingConfirm &&
          result.items.some(
            (item) =>
              item.webhookName === base.pendingConfirm?.webhookName &&
              item.status !== "revoked",
          )
            ? base.pendingConfirm
            : null;
        return {
          ...base,
          webhooks: result.items,
          callbackBaseUrlIsLoopback: result.callbackBaseUrlIsLoopback,
          loadStatus: "ready",
          listError: undefined,
          writeRefreshFailure: null,
          revealed: keptRevealed,
          copiedUrl: false,
          pendingConfirm: nextPendingConfirm,
        };
      });
    } catch (err) {
      if (!isCurrentOp()) return;
      invalidateRevealed();
      const sanitized = sanitizeWebhookErrorMessage(
        err,
        tRef.current("rightPanel.webhooks.loadFailed"),
        [priorSecretUrl, priorSecretUrl ? extractWebhookTokenFromUrl(priorSecretUrl) : null],
      );
      setState((prev) => {
        const base = prev.scopeKey === scopeKey ? prev : createInitialManagerState(scopeKey);
        if (base.writeRefreshFailure) {
          return {
            ...base,
            loadStatus: base.webhooks.length > 0 ? base.loadStatus : "error",
            writeRefreshFailure: {
              webhookName: base.writeRefreshFailure.webhookName,
              error: sanitized,
            },
            listError: undefined,
            revealed: null,
            copiedUrl: false,
          };
        }
        return {
          ...base,
          loadStatus: "error",
          listError: sanitized,
          revealed: null,
          copiedUrl: false,
        };
      });
    } finally {
      if (isCurrentOp()) {
        activeOpRef.current = null;
        setState((prev) =>
          prev.scopeKey === scopeKey && prev.activeOp?.id === opId
            ? { ...prev, activeOp: null }
            : prev,
        );
      }
    }
  }, [agentId, clearCopiedResetTimer, client, invalidateRevealed, scopeKey]);

  const runListRefreshRef = useRef(runListRefresh);
  runListRefreshRef.current = runListRefresh;

  useEffect(() => {
    mountedRef.current = true;
    scopeVersionRef.current += 1;
    listRequestSeqRef.current += 1;
    copyOpSeqRef.current += 1;
    clearCopiedResetTimer();
    activeOpRef.current = null;
    revealedRef.current = null;
    setState(createInitialManagerState(scopeKey));
    void runListRefreshRef.current();

    return () => {
      mountedRef.current = false;
      scopeVersionRef.current += 1;
      listRequestSeqRef.current += 1;
      copyOpSeqRef.current += 1;
      clearCopiedResetTimer();
      activeOpRef.current = null;
      revealedRef.current = null;
    };
  }, [clearCopiedResetTimer, scopeKey]);

  const handleDismissRevealed = useCallback(() => {
    invalidateRevealed();
    setState((prev) =>
      prev.scopeKey === scopeKey ? { ...prev, revealed: null, copiedUrl: false } : prev,
    );
  }, [invalidateRevealed, scopeKey]);

  const handleCopyUrl = useCallback(
    async (url: string) => {
      if (!mountedRef.current || activeOpRef.current !== null || !revealedRef.current) {
        return;
      }
      if (revealedRef.current.webhookUrl !== url || revealedRef.current.scopeKey !== scopeKey) {
        return;
      }
      const capturedScopeVersion = scopeVersionRef.current;
      const capturedCopySeq = ++copyOpSeqRef.current;
      clearCopiedResetTimer();

      const isCurrentCopy = () =>
        mountedRef.current &&
        scopeVersionRef.current === capturedScopeVersion &&
        copyOpSeqRef.current === capturedCopySeq &&
        activeOpRef.current === null &&
        revealedRef.current?.webhookUrl === url;

      try {
        await navigator.clipboard.writeText(url);
        if (!isCurrentCopy()) return;
        setState((prev) =>
          prev.scopeKey === scopeKey && prev.revealed?.webhookUrl === url
            ? { ...prev, copiedUrl: true }
            : prev,
        );
        copiedResetTimerRef.current = window.setTimeout(() => {
          copiedResetTimerRef.current = null;
          if (!isCurrentCopy()) return;
          setState((prev) =>
            prev.scopeKey === scopeKey ? { ...prev, copiedUrl: false } : prev,
          );
        }, 2000);
      } catch (err) {
        if (!isCurrentCopy()) return;
        const sanitized = sanitizeWebhookErrorMessage(
          err,
          tRef.current("rightPanel.webhooks.copyFailed"),
          [url, extractWebhookTokenFromUrl(url)],
        );
        setState((prev) =>
          prev.scopeKey === scopeKey
            ? { ...prev, copiedUrl: false, actionError: sanitized }
            : prev,
        );
      }
    },
    [clearCopiedResetTimer, scopeKey],
  );

  const runMutation = useCallback(
    async (
      kind: Exclude<PanelOperationKind, "list">,
      webhookName: string | undefined,
      executeWrite: () => Promise<
        | { kind: "secret"; result: AgentInboxWebhookEnsureResult }
        | { kind: "revoke"; webhookName: string }
      >,
    ) => {
      // Synchronous panel-wide mutex: blocks same-frame double-clicks, cross-binding
      // mutations, and overlapping list refreshes until write + refresh finishes.
      if (!mountedRef.current || activeOpRef.current !== null) return;

      const capturedScopeVersion = scopeVersionRef.current;
      const opId = ++operationSeqRef.current;
      activeOpRef.current = {
        id: opId,
        kind,
        scopeVersion: capturedScopeVersion,
        webhookName,
      };

      const previousSecretUrl = revealedRef.current?.webhookUrl;
      invalidateRevealed();

      const isCurrentOp = () =>
        mountedRef.current &&
        scopeVersionRef.current === capturedScopeVersion &&
        activeOpRef.current?.id === opId;

      setState((prev) => {
        const base = prev.scopeKey === scopeKey ? prev : createInitialManagerState(scopeKey);
        return {
          ...base,
          activeOp: { id: opId, kind, webhookName },
          revealed: null,
          copiedUrl: false,
          pendingConfirm: null,
          actionError: null,
          feedback: null,
          writeRefreshFailure: null,
        };
      });

      let writeOutcome:
        | { kind: "secret"; result: AgentInboxWebhookEnsureResult }
        | { kind: "revoke"; webhookName: string };

      try {
        writeOutcome = await executeWrite();
      } catch (err) {
        if (isCurrentOp()) {
          const sanitized = sanitizeWebhookErrorMessage(
            err,
            tRef.current("rightPanel.webhooks.actionFailed"),
            [
              previousSecretUrl,
              previousSecretUrl ? extractWebhookTokenFromUrl(previousSecretUrl) : null,
            ],
          );
          activeOpRef.current = null;
          setState((prev) =>
            prev.scopeKey === scopeKey && prev.activeOp?.id === opId
              ? {
                  ...prev,
                  activeOp: null,
                  revealed: null,
                  copiedUrl: false,
                  actionError: sanitized,
                }
              : prev,
          );
        }
        return;
      }

      if (!isCurrentOp()) return;

      const targetName =
        writeOutcome.kind === "secret"
          ? writeOutcome.result.webhookName
          : writeOutcome.webhookName;

      if (kind === "create") {
        setState((prev) =>
          prev.scopeKey === scopeKey
            ? {
                ...prev,
                showCreateForm: false,
                nameInput: "",
                quietWindowInput: "",
                maxHoldInput: "",
              }
            : prev,
        );
      }

      const listReqSeq = ++listRequestSeqRef.current;
      const isCurrentList = () => isCurrentOp() && listRequestSeqRef.current === listReqSeq;

      try {
        const listResult = await client.listAgentInboxWebhooks(agentId);
        if (!isCurrentList()) return;

        if (writeOutcome.kind === "revoke") {
          invalidateRevealed();
          setState((prev) => {
            const base = prev.scopeKey === scopeKey ? prev : createInitialManagerState(scopeKey);
            return {
              ...base,
              webhooks: listResult.items,
              callbackBaseUrlIsLoopback: listResult.callbackBaseUrlIsLoopback,
              loadStatus: "ready",
              listError: undefined,
              writeRefreshFailure: null,
              revealed: null,
              copiedUrl: false,
              feedback: tRef.current("rightPanel.webhooks.revokedSuccess", { name: targetName }),
            };
          });
        } else {
          const candidate: RevealedWebhookSecret = {
            ...writeOutcome.result,
            scopeKey,
          };
          const verified = doesRevealedMatchList(candidate, scopeKey, agentId, listResult);
          if (verified) {
            revealedRef.current = candidate;
            const translate = tRef.current;
            const feedbackMessage =
              kind === "rotate"
                ? candidate.rotated
                  ? translate("rightPanel.webhooks.rotatedSuccess", {
                      name: candidate.webhookName,
                      generation: candidate.generation,
                    })
                  : translate("rightPanel.webhooks.reusedSuccess", {
                      name: candidate.webhookName,
                      generation: candidate.generation,
                    })
                : kind === "reactivate"
                  ? candidate.rotated
                    ? translate("rightPanel.webhooks.reactivatedSuccess", {
                        name: candidate.webhookName,
                        generation: candidate.generation,
                      })
                    : translate("rightPanel.webhooks.reusedSuccess", {
                        name: candidate.webhookName,
                        generation: candidate.generation,
                      })
                  : candidate.rotated
                    ? translate("rightPanel.webhooks.createdSuccess", {
                        name: candidate.webhookName,
                        generation: candidate.generation,
                      })
                    : translate("rightPanel.webhooks.reusedSuccess", {
                        name: candidate.webhookName,
                        generation: candidate.generation,
                      });
            setState((prev) => {
              const base = prev.scopeKey === scopeKey ? prev : createInitialManagerState(scopeKey);
              return {
                ...base,
                webhooks: listResult.items,
                callbackBaseUrlIsLoopback: listResult.callbackBaseUrlIsLoopback,
                loadStatus: "ready",
                listError: undefined,
                writeRefreshFailure: null,
                revealed: candidate,
                copiedUrl: false,
                feedback: feedbackMessage,
              };
            });
          } else {
            invalidateRevealed();
            setState((prev) => {
              const base = prev.scopeKey === scopeKey ? prev : createInitialManagerState(scopeKey);
              return {
                ...base,
                webhooks: listResult.items,
                callbackBaseUrlIsLoopback: listResult.callbackBaseUrlIsLoopback,
                loadStatus: "ready",
                listError: undefined,
                writeRefreshFailure: null,
                revealed: null,
                copiedUrl: false,
                feedback: tRef.current("rightPanel.webhooks.secretUnverifiedNotice", {
                  name: candidate.webhookName,
                }),
              };
            });
          }
        }
      } catch (refreshErr) {
        if (!isCurrentList()) return;
        // Permanently discard any unverified candidate secret on refresh failure.
        invalidateRevealed();
        const secretUrl =
          writeOutcome.kind === "secret" ? writeOutcome.result.webhookUrl : undefined;
        const sanitizedRefreshErr = sanitizeWebhookErrorMessage(
          refreshErr,
          tRef.current("rightPanel.webhooks.loadFailed"),
          [
            secretUrl,
            secretUrl ? extractWebhookTokenFromUrl(secretUrl) : null,
            previousSecretUrl,
            previousSecretUrl ? extractWebhookTokenFromUrl(previousSecretUrl) : null,
          ],
        );
        setState((prev) => {
          const base = prev.scopeKey === scopeKey ? prev : createInitialManagerState(scopeKey);
          return {
            ...base,
            loadStatus: base.webhooks.length > 0 ? base.loadStatus : "error",
            listError: undefined,
            writeRefreshFailure: {
              webhookName: targetName,
              error: sanitizedRefreshErr,
            },
            revealed: null,
            copiedUrl: false,
          };
        });
      } finally {
        if (isCurrentOp()) {
          activeOpRef.current = null;
          setState((prev) =>
            prev.scopeKey === scopeKey && prev.activeOp?.id === opId
              ? { ...prev, activeOp: null }
              : prev,
          );
        }
      }
    },
    [agentId, client, invalidateRevealed, scopeKey],
  );

  const effectiveState =
    state.scopeKey === scopeKey ? state : createInitialManagerState(scopeKey);

  const handleCreate = (event: React.FormEvent) => {
    event.preventDefault();
    if (activeOpRef.current !== null) return;
    const quietWindowMs = parseOptionalNonNegativeInt(effectiveState.quietWindowInput);
    const maxHoldMs = parseOptionalNonNegativeInt(effectiveState.maxHoldInput);
    if (quietWindowMs === "invalid" || maxHoldMs === "invalid") {
      setState((prev) =>
        prev.scopeKey === scopeKey
          ? { ...prev, actionError: t("rightPanel.webhooks.invalidDuration") }
          : prev,
      );
      return;
    }
    const name = effectiveState.nameInput.trim() || undefined;
    const policy = effectiveState.policyInput;
    void runMutation("create", name, async () => {
      const result = await client.ensureAgentInboxWebhook(agentId, {
        name,
        policy,
        quietWindowMs: quietWindowMs ?? undefined,
        maxHoldMs: maxHoldMs ?? undefined,
      });
      return { kind: "secret", result };
    });
  };

  const handleRotate = (webhookName: string) => {
    void runMutation("rotate", webhookName, async () => {
      const result = await client.rotateAgentInboxWebhook(agentId, webhookName);
      return { kind: "secret", result };
    });
  };

  const handleRevoke = (webhookName: string) => {
    void runMutation("revoke", webhookName, async () => {
      const result = await client.revokeAgentInboxWebhook(agentId, webhookName);
      return { kind: "revoke", webhookName: result.webhookName };
    });
  };

  const handleReactivate = (item: AgentInboxWebhookSummary) => {
    void runMutation("reactivate", item.webhookName, async () => {
      const result = await client.ensureAgentInboxWebhook(agentId, {
        name: item.webhookName,
        policy: item.notifyPolicy,
        quietWindowMs: item.quietWindowMs,
        maxHoldMs: item.maxHoldMs,
      });
      return { kind: "secret", result };
    });
  };

  const {
    webhooks,
    callbackBaseUrlIsLoopback,
    loadStatus,
    listError,
    writeRefreshFailure,
    activeOp,
    actionError,
    feedback,
    revealed,
    copiedUrl,
    pendingConfirm,
    showCreateForm,
    nameInput,
    policyInput,
    quietWindowInput,
    maxHoldInput,
  } = effectiveState;

  const isPanelBusy = activeOp !== null;
  const isRefreshing = activeOp?.kind === "list";
  const isSavingCreate = activeOp?.kind === "create";
  const showNoneConfigured =
    loadStatus === "ready" && !listError && !writeRefreshFailure && webhooks.length === 0;
  const showInitialLoading =
    webhooks.length === 0 &&
    !listError &&
    !writeRefreshFailure &&
    (loadStatus === "loading" || isPanelBusy);

  const revealedIsLoopback = revealed
    ? callbackBaseUrlIsLoopback || isLoopbackWebhookUrl(revealed.webhookUrl)
    : false;

  return (
    <div className="inspector-stack agent-connector-manager">
      <p className="inspector-muted">{t("rightPanel.webhooks.managerDesc")}</p>

      <div className="agent-skill-actions">
        <Button
          size="sm"
          variant="accent"
          disabled={isPanelBusy}
          onClick={() => {
            if (activeOpRef.current !== null) return;
            setState((prev) =>
              prev.scopeKey === scopeKey
                ? { ...prev, showCreateForm: !prev.showCreateForm, actionError: null }
                : prev,
            );
          }}
        >
          <Plus size={13} aria-hidden="true" /> {t("rightPanel.webhooks.createAction")}
        </Button>
        <Button
          size="sm"
          variant="secondary"
          disabled={isPanelBusy}
          onClick={() => void runListRefresh()}
        >
          <RefreshCw size={13} aria-hidden="true" />{" "}
          {isRefreshing ? t("common.refreshing") : t("common.refresh")}
        </Button>
      </div>

      {callbackBaseUrlIsLoopback ? (
        <div className="agent-webhook-notice is-warning" role="status">
          <AlertTriangle size={14} aria-hidden="true" />
          <span>{t("rightPanel.webhooks.loopbackWarning")}</span>
        </div>
      ) : null}

      {writeRefreshFailure ? (
        <div className="agent-webhook-notice is-error" role="alert">
          <div className="agent-webhook-notice-body">
            <AlertTriangle size={14} aria-hidden="true" />
            <span>
              {t("rightPanel.webhooks.writeSucceededRefreshFailed", {
                name: writeRefreshFailure.webhookName,
                error: writeRefreshFailure.error,
              })}
            </span>
          </div>
          <div className="agent-skill-actions">
            <Button
              size="sm"
              variant="secondary"
              disabled={isPanelBusy}
              onClick={() => void runListRefresh()}
            >
              {t("rightPanel.webhooks.retryAction")}
            </Button>
          </div>
        </div>
      ) : null}

      {listError ? (
        <div className="agent-webhook-notice is-error" role="alert">
          <div className="agent-webhook-notice-body">
            <AlertTriangle size={14} aria-hidden="true" />
            <span>{listError}</span>
          </div>
          <div className="agent-skill-actions">
            <Button
              size="sm"
              variant="secondary"
              disabled={isPanelBusy}
              onClick={() => void runListRefresh()}
            >
              {t("rightPanel.webhooks.retryAction")}
            </Button>
          </div>
        </div>
      ) : null}

      {actionError ? (
        <p className="inspector-error" role="alert">
          {actionError}
        </p>
      ) : null}
      {feedback ? (
        <p className="inspector-muted" role="status">
          {feedback}
        </p>
      ) : null}

      {revealed ? (
        <section
          className="agent-webhook-secret-card"
          aria-label={t("rightPanel.webhooks.secretCardLabel")}
        >
          <div className="agent-connector-card-head">
            <div className="agent-connector-title">
              <ShieldAlert size={14} aria-hidden="true" />
              <strong>
                {t("rightPanel.webhooks.secretHeading", {
                  name: revealed.webhookName,
                  generation: revealed.generation,
                })}
              </strong>
              <Badge tone={revealed.rotated ? "accent" : "neutral"}>
                {revealed.rotated
                  ? t("rightPanel.webhooks.tokenIssuedBadge")
                  : t("rightPanel.webhooks.tokenReusedBadge")}
              </Badge>
            </div>
            <button
              type="button"
              className="agent-webhook-dismiss"
              aria-label={t("common.dismiss")}
              onClick={handleDismissRevealed}
            >
              <X size={14} aria-hidden="true" />
            </button>
          </div>
          <p className="agent-webhook-secret-warning">{t("rightPanel.webhooks.secretWarning")}</p>
          <div className="agent-webhook-url-row">
            <code className="agent-webhook-url">{revealed.webhookUrl}</code>
            <Button
              size="sm"
              variant="accent"
              disabled={isPanelBusy}
              onClick={() => void handleCopyUrl(revealed.webhookUrl)}
            >
              {copiedUrl ? (
                <>
                  <Check size={13} aria-hidden="true" /> {t("rightPanel.webhooks.copied")}
                </>
              ) : (
                <>
                  <Copy size={13} aria-hidden="true" /> {t("rightPanel.webhooks.copyUrl")}
                </>
              )}
            </Button>
          </div>
          {revealedIsLoopback ? (
            <p className="agent-webhook-loopback-inline">
              <AlertTriangle size={12} aria-hidden="true" />
              <span>{t("rightPanel.webhooks.loopbackInlineWarning")}</span>
            </p>
          ) : null}
        </section>
      ) : null}

      {showCreateForm ? (
        <form className="agent-connector-scope-form" onSubmit={handleCreate}>
          <strong>{t("rightPanel.webhooks.createHeading")}</strong>
          <p className="inspector-muted">{t("rightPanel.webhooks.createFormHint")}</p>
          <label className="agent-connector-field">
            <span>{t("rightPanel.webhooks.nameLabel")}</span>
            <input
              type="text"
              value={nameInput}
              disabled={isPanelBusy}
              placeholder={t("rightPanel.webhooks.namePlaceholder")}
              onChange={(event) => {
                const value = event.target.value;
                setState((prev) =>
                  prev.scopeKey === scopeKey ? { ...prev, nameInput: value } : prev,
                );
              }}
            />
          </label>
          <label className="agent-connector-field">
            <span>{t("rightPanel.webhooks.policyLabel")}</span>
            <select
              value={policyInput}
              disabled={isPanelBusy}
              onChange={(event) => {
                const value = event.target.value as AgentInboxWebhookNotifyPolicy;
                setState((prev) =>
                  prev.scopeKey === scopeKey ? { ...prev, policyInput: value } : prev,
                );
              }}
            >
              <option value="coalesced">{t("rightPanel.webhooks.policyCoalesced")}</option>
              <option value="quiet">{t("rightPanel.webhooks.policyQuiet")}</option>
            </select>
          </label>
          <div className="agent-webhook-form-grid">
            <label className="agent-connector-field">
              <span>{t("rightPanel.webhooks.quietWindowLabel")}</span>
              <input
                type="number"
                min={0}
                step={100}
                value={quietWindowInput}
                disabled={isPanelBusy}
                placeholder="2000"
                onChange={(event) => {
                  const value = event.target.value;
                  setState((prev) =>
                    prev.scopeKey === scopeKey ? { ...prev, quietWindowInput: value } : prev,
                  );
                }}
              />
            </label>
            <label className="agent-connector-field">
              <span>{t("rightPanel.webhooks.maxHoldLabel")}</span>
              <input
                type="number"
                min={0}
                step={500}
                value={maxHoldInput}
                disabled={isPanelBusy}
                placeholder="10000"
                onChange={(event) => {
                  const value = event.target.value;
                  setState((prev) =>
                    prev.scopeKey === scopeKey ? { ...prev, maxHoldInput: value } : prev,
                  );
                }}
              />
            </label>
          </div>
          <div className="agent-skill-actions">
            <Button size="sm" variant="accent" type="submit" disabled={isPanelBusy}>
              {isSavingCreate ? t("common.saving") : t("rightPanel.webhooks.createSubmit")}
            </Button>
            <Button
              size="sm"
              variant="secondary"
              type="button"
              disabled={isPanelBusy}
              onClick={() => {
                setState((prev) =>
                  prev.scopeKey === scopeKey
                    ? { ...prev, showCreateForm: false, actionError: null }
                    : prev,
                );
              }}
            >
              {t("common.cancel")}
            </Button>
          </div>
        </form>
      ) : null}

      {webhooks.length > 0 ? (
        <div className="agent-connector-list">
          {webhooks.map((item) => {
            const isRevoked = item.status === "revoked";
            const confirmingRotate =
              pendingConfirm?.kind === "rotate" && pendingConfirm.webhookName === item.webhookName;
            const confirmingRevoke =
              pendingConfirm?.kind === "revoke" && pendingConfirm.webhookName === item.webhookName;
            const createdTs = formatWebhookTimestamp(item.createdAt);
            const updatedTs = formatWebhookTimestamp(item.updatedAt);
            const sanitizedLastError = item.lastError
              ? sanitizeWebhookErrorMessage(item.lastError, "")
              : "";

            return (
              <section key={item.bindingId} className="agent-connector-card">
                <div className="agent-connector-card-head">
                  <div className="agent-connector-title">
                    <Webhook size={14} aria-hidden="true" />
                    <strong>{item.webhookName}</strong>
                  </div>
                  <div className="agent-connector-badges">
                    <Badge tone={webhookStatusTone(item.status)}>{item.status}</Badge>
                    <Badge tone="neutral">{item.notifyPolicy}</Badge>
                    <Badge tone="muted">
                      {t("rightPanel.webhooks.generationBadge", { generation: item.generation })}
                    </Badge>
                    {item.gapDetected ? (
                      <Badge tone="warning">{t("rightPanel.webhooks.gapDetected")}</Badge>
                    ) : null}
                  </div>
                </div>

                <dl className="agent-webhook-meta">
                  <div>
                    <dt>{t("rightPanel.webhooks.quietWindowShort")}</dt>
                    <dd>{item.quietWindowMs} ms</dd>
                  </div>
                  <div>
                    <dt>{t("rightPanel.webhooks.maxHoldShort")}</dt>
                    <dd>{item.maxHoldMs} ms</dd>
                  </div>
                  <div>
                    <dt>{t("rightPanel.webhooks.fingerprintLabel")}</dt>
                    <dd>
                      <code>{item.tokenFingerprint}</code>
                    </dd>
                  </div>
                  <div>
                    <dt>{t("rightPanel.webhooks.createdAtLabel")}</dt>
                    <dd data-webhook-timestamp="created">
                      {createdTs.dateTime ? (
                        <time dateTime={createdTs.dateTime} title={createdTs.dateTime}>
                          {createdTs.display}
                        </time>
                      ) : (
                        createdTs.display
                      )}
                    </dd>
                  </div>
                  <div>
                    <dt>{t("rightPanel.webhooks.updatedAtLabel")}</dt>
                    <dd data-webhook-timestamp="updated">
                      {updatedTs.dateTime ? (
                        <time dateTime={updatedTs.dateTime} title={updatedTs.dateTime}>
                          {updatedTs.display}
                        </time>
                      ) : (
                        updatedTs.display
                      )}
                    </dd>
                  </div>
                </dl>

                {sanitizedLastError ? (
                  <p className="agent-connector-sub-error" role="status">
                    <AlertTriangle size={12} aria-hidden="true" />
                    <span>{sanitizedLastError}</span>
                  </p>
                ) : null}

                {confirmingRotate ? (
                  <div className="agent-webhook-confirm" role="region">
                    <p>{t("rightPanel.webhooks.rotateConfirm", { name: item.webhookName })}</p>
                    <div className="agent-skill-actions">
                      <Button
                        size="sm"
                        variant="accent"
                        disabled={isPanelBusy}
                        onClick={() => handleRotate(item.webhookName)}
                      >
                        {t("rightPanel.webhooks.confirmRotateAction")}
                      </Button>
                      <Button
                        size="sm"
                        variant="secondary"
                        disabled={isPanelBusy}
                        onClick={() =>
                          setState((prev) =>
                            prev.scopeKey === scopeKey ? { ...prev, pendingConfirm: null } : prev,
                          )
                        }
                      >
                        {t("common.cancel")}
                      </Button>
                    </div>
                  </div>
                ) : confirmingRevoke ? (
                  <div className="agent-webhook-confirm is-danger" role="region">
                    <p>{t("rightPanel.webhooks.revokeConfirm", { name: item.webhookName })}</p>
                    <div className="agent-skill-actions">
                      <Button
                        size="sm"
                        variant="outline"
                        className="agent-webhook-danger-btn"
                        disabled={isPanelBusy}
                        onClick={() => handleRevoke(item.webhookName)}
                      >
                        {t("rightPanel.webhooks.confirmRevokeAction")}
                      </Button>
                      <Button
                        size="sm"
                        variant="secondary"
                        disabled={isPanelBusy}
                        onClick={() =>
                          setState((prev) =>
                            prev.scopeKey === scopeKey ? { ...prev, pendingConfirm: null } : prev,
                          )
                        }
                      >
                        {t("common.cancel")}
                      </Button>
                    </div>
                  </div>
                ) : (
                  <div className="agent-skill-actions">
                    {isRevoked ? (
                      <Button
                        size="sm"
                        variant="secondary"
                        disabled={isPanelBusy}
                        onClick={() => handleReactivate(item)}
                      >
                        <RotateCw size={12} aria-hidden="true" />{" "}
                        {t("rightPanel.webhooks.reactivateAction")}
                      </Button>
                    ) : (
                      <>
                        <Button
                          size="sm"
                          variant="secondary"
                          disabled={isPanelBusy}
                          onClick={() => {
                            if (activeOpRef.current !== null) return;
                            setState((prev) =>
                              prev.scopeKey === scopeKey
                                ? {
                                    ...prev,
                                    pendingConfirm: {
                                      kind: "rotate",
                                      webhookName: item.webhookName,
                                    },
                                  }
                                : prev,
                            );
                          }}
                        >
                          <RotateCw size={12} aria-hidden="true" />{" "}
                          {t("rightPanel.webhooks.rotateAction")}
                        </Button>
                        <Button
                          size="sm"
                          variant="ghost"
                          disabled={isPanelBusy}
                          onClick={() => {
                            if (activeOpRef.current !== null) return;
                            setState((prev) =>
                              prev.scopeKey === scopeKey
                                ? {
                                    ...prev,
                                    pendingConfirm: {
                                      kind: "revoke",
                                      webhookName: item.webhookName,
                                    },
                                  }
                                : prev,
                            );
                          }}
                        >
                          <Trash2 size={12} aria-hidden="true" />{" "}
                          {t("rightPanel.webhooks.revokeAction")}
                        </Button>
                      </>
                    )}
                  </div>
                )}
              </section>
            );
          })}
        </div>
      ) : showInitialLoading ? (
        <p className="inspector-muted">{t("common.loading")}</p>
      ) : showNoneConfigured ? (
        <p className="inspector-muted">{t("rightPanel.webhooks.noneConfigured")}</p>
      ) : null}
    </div>
  );
}
