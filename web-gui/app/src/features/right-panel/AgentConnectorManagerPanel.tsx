import { useCallback, useEffect, useMemo, useState } from "react";
import {
  AlertTriangle,
  ChevronDown,
  ChevronRight,
  ExternalLink,
  Pencil,
  Plug,
  Plus,
  Radio,
  RefreshCw,
  Trash2,
  Wrench,
} from "lucide-react";
import { useTranslation } from "react-i18next";

import { Badge } from "../../components/ui/Badge";
import { Button } from "../../components/ui/Button";
import { CollapsibleInspectorCard } from "./AgentOverviewPanel";

type SubscriptionBadgeTone = "neutral" | "accent" | "success" | "warning" | "danger" | "muted";
import { createRuntimeClient } from "../../runtime/client";
import type {
  AgentConnectorSummary,
  AgentConnectorToolSummary,
  AgentInboxSubscriptionSummary,
  ConnectorBindingSummary,
  ConnectorDetail,
  ConnectorSummary,
  RuntimeConnection,
} from "../../runtime/types";

export interface AgentBindingClassification {
  hasDirect: boolean;
  hasWildcard: boolean;
  isLegacyMigrated: boolean;
  directBinding?: ConnectorBindingSummary;
  wildcardBinding?: ConnectorBindingSummary;
}

export function classifyAgentConnectorBinding(
  agentId: string,
  detail?: ConnectorDetail,
  connector?: AgentConnectorSummary,
): AgentBindingClassification {
  const directBinding = detail?.bindings.find((binding) => binding.agentId === agentId);
  const wildcardBinding = detail?.bindings.find((binding) => binding.agentId === "*");
  const scope = connector?.accessScope;
  const hasDirect =
    scope === "direct" || scope === "direct_and_inherited"
      ? true
      : scope === "inherited"
        ? false
        : Boolean(directBinding);
  const hasWildcard =
    scope === "inherited" || scope === "direct_and_inherited"
      ? true
      : scope === "direct"
        ? false
        : Boolean(wildcardBinding);
  const isLegacyMigrated =
    connector?.source === "legacy_migrated" ||
    directBinding?.source === "legacy_migrated" ||
    wildcardBinding?.source === "legacy_migrated";
  return {
    hasDirect,
    hasWildcard,
    isLegacyMigrated,
    directBinding,
    wildcardBinding,
  };
}

export interface ConnectorCapabilityCounts {
  tools: number;
  events: number;
}

export function resolveConnectorCapabilityCounts(
  detail?: ConnectorDetail,
): ConnectorCapabilityCounts {
  if (detail?.catalog) {
    return {
      tools: detail.catalog.tools.length,
      events: detail.catalog.events.length,
    };
  }
  return {
    tools: detail?.instance?.cachedToolCount ?? 0,
    events: detail?.instance?.cachedEventCount ?? 0,
  };
}

export interface ConnectorSubscriptionSummaryCounts {
  total: number;
  active: number;
  degraded: number;
  stopped: number;
}

export function summarizeConnectorSubscriptions(
  subs: AgentInboxSubscriptionSummary[],
): ConnectorSubscriptionSummaryCounts {
  let active = 0;
  let degraded = 0;
  let stopped = 0;
  for (const sub of subs) {
    if (isSubscriptionDegradedOrError(sub)) {
      degraded += 1;
    } else if (sub.status === "active" || sub.status === "opening") {
      active += 1;
    } else {
      stopped += 1;
    }
  }
  return {
    total: subs.length,
    active,
    degraded,
    stopped,
  };
}

export function isNormalStoppedSubscription(sub: AgentInboxSubscriptionSummary): boolean {
  if (sub.status === "revoked") {
    return true;
  }
  return (
    sub.status === "paused" &&
    (sub.stopReason === "retired_on_terminal" || sub.stopReason === "expired")
  );
}

export function isSubscriptionDegradedOrError(sub: AgentInboxSubscriptionSummary): boolean {
  if (isNormalStoppedSubscription(sub)) {
    return false;
  }
  if (sub.status === "degraded") {
    return true;
  }
  if (sub.status === "paused" && sub.stopReason === "authorization_revoked") {
    return true;
  }
  return Boolean(sub.lastError);
}

export function shouldCollapseSubscriptionToHistory(sub: AgentInboxSubscriptionSummary): boolean {
  return isNormalStoppedSubscription(sub) && !sub.gapDetected;
}

export function subscriptionStatusTone(
  status: AgentInboxSubscriptionSummary["status"],
  stopReason?: AgentInboxSubscriptionSummary["stopReason"],
): SubscriptionBadgeTone {
  switch (status) {
    case "active":
      return "success";
    case "opening":
      return "accent";
    case "paused":
      if (stopReason === "retired_on_terminal" || stopReason === "expired") {
        return "muted";
      }
      if (stopReason === "authorization_revoked") {
        return "danger";
      }
      return "warning";
    case "degraded":
      return "danger";
    case "revoked":
      return "muted";
    default:
      return "neutral";
  }
}

interface AgentConnectorsDataState {
  connectors: AgentConnectorSummary[];
  detailsById: Record<string, ConnectorDetail>;
  subscriptions: AgentInboxSubscriptionSummary[];
  loading: boolean;
  error?: string;
  refresh: () => Promise<void>;
}

function useAgentConnectorsData(
  agentId: string,
  connection?: RuntimeConnection,
  autoLoad = true,
): AgentConnectorsDataState {
  const client = useMemo(
    () => (connection ? createRuntimeClient(connection) : null),
    [connection],
  );
  const [connectors, setConnectors] = useState<AgentConnectorSummary[]>([]);
  const [detailsById, setDetailsById] = useState<Record<string, ConnectorDetail>>({});
  const [subscriptions, setSubscriptions] = useState<AgentInboxSubscriptionSummary[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | undefined>();

  const refresh = useCallback(async () => {
    if (!client) return;
    setLoading(true);
    setError(undefined);
    try {
      const [boundList, subList] = await Promise.all([
        client.listAgentConnectors(agentId),
        client.listAgentInboxSubscriptions(agentId).catch(() => [] as AgentInboxSubscriptionSummary[]),
      ]);
      setConnectors(boundList);
      setSubscriptions(subList);

      const detailEntries = await Promise.all(
        boundList.map(async (item) => {
          try {
            const detail = await client.getConnector(item.connectorId);
            return [item.connectorId, detail] as const;
          } catch {
            return null;
          }
        }),
      );
      const nextDetails: Record<string, ConnectorDetail> = {};
      for (const entry of detailEntries) {
        if (entry) nextDetails[entry[0]] = entry[1];
      }
      setDetailsById(nextDetails);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setLoading(false);
    }
  }, [agentId, client]);

  useEffect(() => {
    if (!autoLoad) return;
    void refresh();
  }, [autoLoad, refresh]);

  return { connectors, detailsById, subscriptions, loading, error, refresh };
}

interface ScopeEditorState {
  connectorId: string;
  allTools: boolean;
  selectedTools: string[];
  manualTool: string;
  selectedEvents: string[];
  manualEvent: string;
}

function createScopeEditorState(
  connectorId: string,
  directBinding?: ConnectorBindingSummary,
): ScopeEditorState {
  if (!directBinding) {
    return {
      connectorId,
      allTools: true,
      selectedTools: [],
      manualTool: "",
      selectedEvents: [],
      manualEvent: "",
    };
  }
  const allTools = directBinding.tools.includes("*");
  return {
    connectorId,
    allTools,
    selectedTools: allTools ? [] : [...directBinding.tools],
    manualTool: "",
    selectedEvents: directBinding.events.map((event) => event.eventName),
    manualEvent: "",
  };
}

function stopReasonTranslationKey(
  stopReason: NonNullable<AgentInboxSubscriptionSummary["stopReason"]>,
): string {
  switch (stopReason) {
    case "retired_on_terminal":
      return "rightPanel.connectors.stopReasonRetiredOnTerminal";
    case "expired":
      return "rightPanel.connectors.stopReasonExpired";
    case "authorization_revoked":
      return "rightPanel.connectors.stopReasonAuthorizationRevoked";
    case "revoked":
      return "rightPanel.connectors.stopReasonRevoked";
  }
}

function SubscriptionDiagnosticItem({ sub }: { sub: AgentInboxSubscriptionSummary }) {
  const { t } = useTranslation();
  const hasIssue = isSubscriptionDegradedOrError(sub);
  const alertMessage = hasIssue
    ? (sub.lastError
        ?? (sub.stopReason === "authorization_revoked"
          ? t("rightPanel.connectors.authorizationRevokedAlert")
          : null))
    : null;

  return (
    <li className="agent-connector-sub-item">
      <div className="agent-connector-sub-row">
        <code>{sub.eventName}</code>
        <Badge tone="neutral">{sub.deliveryMode}</Badge>
        <Badge tone={subscriptionStatusTone(sub.status, sub.stopReason)}>{sub.status}</Badge>
        {sub.stopReason ? (
          <Badge tone={sub.stopReason === "authorization_revoked" ? "danger" : "muted"}>
            {t(stopReasonTranslationKey(sub.stopReason))}
          </Badge>
        ) : null}
        {sub.gapDetected ? (
          <Badge tone="warning">{t("rightPanel.connectors.gapDetected")}</Badge>
        ) : null}
      </div>
      {alertMessage ? (
        <p className="agent-connector-sub-error" role="status">
          <AlertTriangle size={12} aria-hidden="true" />
          <span>{alertMessage}</span>
        </p>
      ) : null}
    </li>
  );
}

function SubscriptionDiagnosticsList({
  subscriptions,
}: {
  subscriptions: AgentInboxSubscriptionSummary[];
}) {
  const { t } = useTranslation();
  const [historyOpen, setHistoryOpen] = useState(false);
  if (subscriptions.length === 0) return null;

  const visibleSubscriptions = subscriptions.filter(
    (sub) => !shouldCollapseSubscriptionToHistory(sub),
  );
  const historySubscriptions = subscriptions.filter((sub) =>
    shouldCollapseSubscriptionToHistory(sub),
  );

  return (
    <div className="agent-connector-subscriptions">
      {visibleSubscriptions.length > 0 ? (
        <>
          <div className="agent-connector-sub-head">
            <Radio size={12} aria-hidden="true" />
            <span>
              {t("rightPanel.connectors.subscriptionsHeading", {
                count: visibleSubscriptions.length,
              })}
            </span>
          </div>
          <ul className="agent-connector-sub-list">
            {visibleSubscriptions.map((sub) => (
              <SubscriptionDiagnosticItem key={sub.bindingId} sub={sub} />
            ))}
          </ul>
        </>
      ) : null}
      {historySubscriptions.length > 0 ? (
        <div className="agent-connector-sub-history">
          <button
            type="button"
            className="agent-connector-sub-history-toggle"
            aria-expanded={historyOpen}
            onClick={() => setHistoryOpen((prev) => !prev)}
          >
            {historyOpen ? (
              <ChevronDown size={12} aria-hidden="true" />
            ) : (
              <ChevronRight size={12} aria-hidden="true" />
            )}
            <span>
              {t("rightPanel.connectors.subscriptionHistoryToggle", {
                count: historySubscriptions.length,
              })}
            </span>
          </button>
          {historyOpen ? (
            <ul className="agent-connector-sub-list">
              {historySubscriptions.map((sub) => (
                <SubscriptionDiagnosticItem key={sub.bindingId} sub={sub} />
              ))}
            </ul>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}

export function AgentConnectorsOverviewSection({
  agentId,
  connection,
  onOpenConnectorManager,
}: {
  agentId: string;
  connection: RuntimeConnection;
  onOpenConnectorManager: () => void;
}) {
  const { t } = useTranslation();
  const [expanded, setExpanded] = useState(false);
  const { connectors, detailsById, subscriptions, loading, error, refresh } = useAgentConnectorsData(
    agentId,
    connection,
    expanded,
  );
  const degradedCount = useMemo(
    () => subscriptions.filter((sub) => isSubscriptionDegradedOrError(sub)).length,
    [subscriptions],
  );

  return (
    <CollapsibleInspectorCard
      title={
        expanded
          ? t("rightPanel.connectors.cardTitle", { count: connectors.length })
          : t("settings.tabConnectors")
      }
      defaultOpen={false}
      onOpenChange={setExpanded}
      badge={
        degradedCount > 0 ? (
          <Badge tone="danger">
            {t("rightPanel.connectors.degradedBadge", { count: degradedCount })}
          </Badge>
        ) : undefined
      }
    >
      <p className="inspector-muted">{t("rightPanel.connectors.cardDesc")}</p>
      {error ? <p className="inspector-error">{error}</p> : null}
      {connectors.length > 0 ? (
        <ul className="inspector-list agent-skill-list">
          {connectors.map((connector) => {
            const detail = detailsById[connector.connectorId];
            const cls = classifyAgentConnectorBinding(agentId, detail, connector);
            const capabilities = resolveConnectorCapabilityCounts(detail);
            const subs = subscriptions.filter((sub) => sub.connectorId === connector.connectorId);
            const subSummary = summarizeConnectorSubscriptions(subs);
            const connectorDisabled = detail?.instance?.enabled === false;
            const launchPending = detail?.instance?.allowLaunch === false;
            return (
              <li key={connector.connectorId}>
                <button
                  type="button"
                  className="agent-skill-open"
                  onClick={onOpenConnectorManager}
                >
                  <div className="inspector-list-head">
                    <strong>{connector.connectorId}</strong>
                    <span className="agent-connector-badges">
                      <Badge tone="neutral">{connector.transport}</Badge>
                      {connectorDisabled ? (
                        <Badge tone="danger">{t("rightPanel.connectors.healthDisabled")}</Badge>
                      ) : launchPending ? (
                        <Badge tone="warning">
                          {t("rightPanel.connectors.healthApprovalPending")}
                        </Badge>
                      ) : (
                        <Badge tone="success">{t("rightPanel.connectors.healthReady")}</Badge>
                      )}
                      {cls.hasDirect ? (
                        <Badge tone="success">{t("rightPanel.connectors.directBadge")}</Badge>
                      ) : null}
                      {cls.hasWildcard ? (
                        <Badge tone="accent">{t("rightPanel.connectors.inheritedBadge")}</Badge>
                      ) : null}
                      {cls.isLegacyMigrated ? (
                        <Badge tone="warning" title={t("rightPanel.connectors.migratedTooltip")}>
                          <AlertTriangle size={10} aria-hidden="true" />{" "}
                          {t("rightPanel.connectors.migratedBadge")}
                        </Badge>
                      ) : null}
                    </span>
                  </div>
                  <small>
                    {t("rightPanel.connectors.overviewSummary", {
                      tools: capabilities.tools,
                      events: capabilities.events,
                    })}
                  </small>
                  <div className="agent-connector-badges">
                    {subSummary.total === 0 ? (
                      <Badge tone="muted">{t("rightPanel.connectors.subscriptionsZero")}</Badge>
                    ) : (
                      <>
                        {subSummary.active > 0 ? (
                          <Badge tone="success">
                            {t("rightPanel.connectors.subscriptionsActive", {
                              count: subSummary.active,
                            })}
                          </Badge>
                        ) : null}
                        {subSummary.degraded > 0 ? (
                          <Badge tone="danger">
                            {t("rightPanel.connectors.subscriptionsDegraded", {
                              count: subSummary.degraded,
                            })}
                          </Badge>
                        ) : null}
                        {subSummary.stopped > 0 ? (
                          <Badge tone="muted">
                            {t("rightPanel.connectors.subscriptionsStopped", {
                              count: subSummary.stopped,
                            })}
                          </Badge>
                        ) : null}
                      </>
                    )}
                  </div>
                </button>
              </li>
            );
          })}
        </ul>
      ) : (
        <p className="inspector-muted">
          {loading ? t("common.loading") : t("rightPanel.connectors.noneBound")}
        </p>
      )}
      <div className="agent-skill-actions">
        <button
          type="button"
          className="agent-skill-refresh"
          onClick={() => void refresh()}
          disabled={loading}
        >
          {loading ? t("common.refreshing") : t("common.refresh")}
        </button>
        <button type="button" onClick={onOpenConnectorManager}>
          {t("rightPanel.connectors.manageAction")}…
        </button>
      </div>
    </CollapsibleInspectorCard>
  );
}

export function AgentConnectorManagerPanel({
  agentId,
  connection,
  onOpenConnectorSettings,
}: {
  agentId: string;
  connection: RuntimeConnection;
  onOpenConnectorSettings?: () => void;
}) {
  const { t } = useTranslation();
  const client = useMemo(() => createRuntimeClient(connection), [connection]);
  const { connectors, detailsById, subscriptions, loading, error, refresh } = useAgentConnectorsData(
    agentId,
    connection,
  );

  const [hostConnectors, setHostConnectors] = useState<ConnectorSummary[]>([]);
  const [hostConnectorsLoading, setHostConnectorsLoading] = useState(false);
  const [bindOpen, setBindOpen] = useState(false);
  const [bindDraft, setBindDraft] = useState<ScopeEditorState>({
    connectorId: "",
    allTools: true,
    selectedTools: [],
    manualTool: "",
    selectedEvents: [],
    manualEvent: "",
  });
  const [bindDetail, setBindDetail] = useState<ConnectorDetail | undefined>();
  const [editingScope, setEditingScope] = useState<ScopeEditorState | null>(null);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [savingBind, setSavingBind] = useState(false);
  const [actionError, setActionError] = useState<string | undefined>();
  const [statusMessage, setStatusMessage] = useState<string | undefined>();

  // On-demand live tools preview state per connector
  const [expandedTools, setExpandedTools] = useState<Record<string, boolean>>({});
  const [toolsByConnector, setToolsByConnector] = useState<Record<string, AgentConnectorToolSummary[]>>({});
  const [toolsLoadingByConnector, setToolsLoadingByConnector] = useState<Record<string, boolean>>({});
  const [toolsErrorByConnector, setToolsErrorByConnector] = useState<Record<string, string | undefined>>({});

  const boundConnectorIds = useMemo(
    () => new Set(connectors.map((c) => c.connectorId)),
    [connectors],
  );

  const orphanSubscriptions = useMemo(
    () => subscriptions.filter((sub) => !boundConnectorIds.has(sub.connectorId)),
    [boundConnectorIds, subscriptions],
  );
  const hasVisibleOrphanSubscriptions = useMemo(
    () => orphanSubscriptions.some((sub) => !shouldCollapseSubscriptionToHistory(sub)),
    [orphanSubscriptions],
  );

  async function openQuickBind() {
    setBindOpen((prev) => !prev);
    if (bindOpen) return;
    setActionError(undefined);
    setHostConnectorsLoading(true);
    try {
      const list = await client.listConnectors();
      setHostConnectors(list);
      const firstCandidate =
        list.find((item) => !boundConnectorIds.has(item.connectorId)) ?? list[0];
      const nextId = firstCandidate?.connectorId ?? "";
      setBindDraft(createScopeEditorState(nextId));
      if (nextId) {
        const detail = await client.getConnector(nextId).catch(() => undefined);
        setBindDetail(detail);
      } else {
        setBindDetail(undefined);
      }
    } catch (err) {
      setActionError(err instanceof Error ? err.message : String(err));
    } finally {
      setHostConnectorsLoading(false);
    }
  }

  async function handleSelectBindConnector(nextConnectorId: string) {
    setBindDraft(createScopeEditorState(nextConnectorId));
    if (!nextConnectorId) {
      setBindDetail(undefined);
      return;
    }
    const detail = detailsById[nextConnectorId]
      ?? (await client.getConnector(nextConnectorId).catch(() => undefined));
    setBindDetail(detail);
  }

  async function submitScopeState(state: ScopeEditorState) {
    const tools = state.allTools ? ["*"] : state.selectedTools;
    const events = state.selectedEvents.map((eventName) => ({ event_name: eventName }));
    if (!state.connectorId) {
      setActionError(t("rightPanel.connectors.selectConnectorRequired"));
      return;
    }
    if (tools.length === 0 && events.length === 0) {
      setActionError(t("settings.connectors.bindingScopeRequired"));
      return;
    }
    setSavingBind(true);
    setActionError(undefined);
    setStatusMessage(undefined);
    try {
      await client.upsertAgentConnectorBinding(agentId, state.connectorId, { tools, events });
      setStatusMessage(t("rightPanel.connectors.boundSuccess", { connectorId: state.connectorId }));
      setBindOpen(false);
      setEditingScope(null);
      // Invalidate cached live tool list for this connector
      setToolsByConnector((prev) => {
        const next = { ...prev };
        delete next[state.connectorId];
        return next;
      });
      await refresh();
    } catch (err) {
      setActionError(err instanceof Error ? err.message : String(err));
    } finally {
      setSavingBind(false);
    }
  }

  async function handleUnbindDirect(connectorId: string) {
    setBusyId(connectorId);
    setActionError(undefined);
    setStatusMessage(undefined);
    try {
      await client.removeAgentConnectorBinding(agentId, connectorId);
      setStatusMessage(t("rightPanel.connectors.unboundSuccess", { connectorId }));
      setExpandedTools((prev) => ({ ...prev, [connectorId]: false }));
      setToolsByConnector((prev) => {
        const next = { ...prev };
        delete next[connectorId];
        return next;
      });
      await refresh();
    } catch (err) {
      setActionError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyId(null);
    }
  }

  async function handleSyncConnector(connectorId: string) {
    setBusyId(connectorId);
    setActionError(undefined);
    setStatusMessage(undefined);
    try {
      const rows = await client.syncAgentConnector(agentId, connectorId);
      const failedRows = rows.filter((row) => !row.synced);
      if (failedRows.length > 0) {
        const details = failedRows
          .map(
            (row) =>
              `${row.connectorId}: ${row.error?.message ?? t("settings.connectors.syncFailedFallback")}`,
          )
          .join("; ");
        setActionError(t("rightPanel.connectors.syncFailed", { details }));
        if (rows.some((row) => row.synced)) {
          setToolsByConnector((prev) => {
            const next = { ...prev };
            delete next[connectorId];
            return next;
          });
          await refresh();
        }
        return;
      }
      const skipped = rows.reduce(
        (acc, row) => acc + Object.keys(row.skippedOperations ?? {}).length,
        0,
      );
      setStatusMessage(
        t("rightPanel.connectors.syncSuccess", {
          connectorId,
          skipped,
        }),
      );
      setToolsByConnector((prev) => {
        const next = { ...prev };
        delete next[connectorId];
        return next;
      });
      await refresh();
    } catch (err) {
      setActionError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyId(null);
    }
  }

  async function toggleToolsPreview(connectorId: string) {
    const nextOpen = !expandedTools[connectorId];
    setExpandedTools((prev) => ({ ...prev, [connectorId]: nextOpen }));
    if (!nextOpen || toolsByConnector[connectorId]) return;
    setToolsLoadingByConnector((prev) => ({ ...prev, [connectorId]: true }));
    setToolsErrorByConnector((prev) => ({ ...prev, [connectorId]: undefined }));
    try {
      const tools = await client.listAgentConnectorTools(agentId, connectorId);
      setToolsByConnector((prev) => ({ ...prev, [connectorId]: tools }));
    } catch (err) {
      setToolsErrorByConnector((prev) => ({
        ...prev,
        [connectorId]: err instanceof Error ? err.message : String(err),
      }));
    } finally {
      setToolsLoadingByConnector((prev) => ({ ...prev, [connectorId]: false }));
    }
  }

  function renderScopeControls(
    state: ScopeEditorState,
    setState: (updater: (prev: ScopeEditorState) => ScopeEditorState) => void,
    detail: ConnectorDetail | undefined,
    onCancel: () => void,
  ) {
    const cachedTools = detail?.catalog?.tools ?? [];
    const cachedEvents = detail?.catalog?.events ?? [];
    return (
      <div className="agent-connector-scope-form">
        <div className="settings-inline-actions">
          <label className="agent-connector-radio">
            <input
              type="radio"
              checked={state.allTools}
              onChange={() => setState((prev) => ({ ...prev, allTools: true }))}
            />
            <span>{t("settings.connectors.allToolsOption")}</span>
          </label>
          <label className="agent-connector-radio">
            <input
              type="radio"
              checked={!state.allTools}
              onChange={() => setState((prev) => ({ ...prev, allTools: false }))}
            />
            <span>{t("settings.connectors.selectedToolsOption")}</span>
          </label>
        </div>

        {!state.allTools ? (
          <div className="agent-connector-scope-picks">
            {cachedTools.length > 0 ? (
              <div className="agent-connector-chip-list">
                {cachedTools.map((tool) => {
                  const checked = state.selectedTools.includes(tool.name);
                  return (
                    <label key={tool.name} className="agent-connector-check-chip">
                      <input
                        type="checkbox"
                        checked={checked}
                        onChange={() =>
                          setState((prev) => ({
                            ...prev,
                            selectedTools: checked
                              ? prev.selectedTools.filter((n) => n !== tool.name)
                              : [...prev.selectedTools, tool.name],
                          }))
                        }
                      />
                      <code>{tool.name}</code>
                    </label>
                  );
                })}
              </div>
            ) : null}
            <div className="settings-inline-actions">
              <input
                type="text"
                value={state.manualTool}
                onChange={(e) => setState((prev) => ({ ...prev, manualTool: e.target.value }))}
                placeholder={t("settings.connectors.manualToolPlaceholder")}
              />
              <Button
                type="button"
                variant="secondary"
                size="sm"
                onClick={() => {
                  const trimmed = state.manualTool.trim();
                  if (!trimmed) return;
                  setState((prev) => ({
                    ...prev,
                    selectedTools: prev.selectedTools.includes(trimmed)
                      ? prev.selectedTools
                      : [...prev.selectedTools, trimmed],
                    manualTool: "",
                  }));
                }}
              >
                {t("settings.connectors.addToolAction")}
              </Button>
            </div>
            {state.selectedTools.length > 0 ? (
              <p className="inspector-muted">
                {t("settings.connectors.toolsBadge", { tools: state.selectedTools.join(", ") })}
              </p>
            ) : null}
          </div>
        ) : null}

        <div className="agent-connector-scope-picks">
          <span className="inspector-muted">{t("settings.connectors.eventScopeLabel")}</span>
          {cachedEvents.length > 0 ? (
            <div className="agent-connector-chip-list">
              {cachedEvents.map((ev) => {
                const checked = state.selectedEvents.includes(ev.name);
                return (
                  <label key={ev.name} className="agent-connector-check-chip">
                    <input
                      type="checkbox"
                      checked={checked}
                      onChange={() =>
                        setState((prev) => ({
                          ...prev,
                          selectedEvents: checked
                            ? prev.selectedEvents.filter((n) => n !== ev.name)
                            : [...prev.selectedEvents, ev.name],
                        }))
                      }
                    />
                    <code>{ev.name}</code>
                  </label>
                );
              })}
            </div>
          ) : null}
          <div className="settings-inline-actions">
            <input
              type="text"
              value={state.manualEvent}
              onChange={(e) => setState((prev) => ({ ...prev, manualEvent: e.target.value }))}
              placeholder={t("settings.connectors.manualEventPlaceholder")}
            />
            <Button
              type="button"
              variant="secondary"
              size="sm"
              onClick={() => {
                const trimmed = state.manualEvent.trim();
                if (!trimmed) return;
                setState((prev) => ({
                  ...prev,
                  selectedEvents: prev.selectedEvents.includes(trimmed)
                    ? prev.selectedEvents
                    : [...prev.selectedEvents, trimmed],
                  manualEvent: "",
                }));
              }}
            >
              {t("settings.connectors.addEventAction")}
            </Button>
          </div>
        </div>

        <div className="settings-inline-actions">
          <Button
            type="button"
            variant="accent"
            size="sm"
            disabled={savingBind}
            onClick={() => void submitScopeState(state)}
          >
            {savingBind ? t("common.saving") : t("settings.connectors.saveBindingAction")}
          </Button>
          <Button type="button" variant="ghost" size="sm" disabled={savingBind} onClick={onCancel}>
            {t("common.cancel")}
          </Button>
        </div>
      </div>
    );
  }

  return (
    <section className="agent-skill-manager agent-connector-manager" aria-label={t("rightPanel.connectors.managerTitle")}>
      <div className="agent-skill-manager-head">
        <div>
          <span className="eyebrow">{t("settings.tabConnectors")}</span>
          <h2>{t("rightPanel.connectors.managerTitle")}</h2>
          <p className="inspector-muted">{t("rightPanel.connectors.managerDesc")}</p>
        </div>
      </div>

      <div className="settings-inline-actions">
        <Button type="button" variant="accent" size="sm" onClick={() => void openQuickBind()}>
          <Plus size={14} aria-hidden="true" />
          {t("rightPanel.connectors.bindConnectorAction")}
        </Button>
        <Button type="button" variant="secondary" size="sm" disabled={loading} onClick={() => void refresh()}>
          <RefreshCw size={14} aria-hidden="true" />
          {loading ? t("common.refreshing") : t("common.refresh")}
        </Button>
        {onOpenConnectorSettings ? (
          <Button type="button" variant="ghost" size="sm" onClick={onOpenConnectorSettings}>
            <ExternalLink size={14} aria-hidden="true" />
            {t("rightPanel.connectors.openSettingsAction")}
          </Button>
        ) : null}
      </div>

      {error ? <p className="inspector-error">{error}</p> : null}
      {actionError ? <p className="inspector-error">{actionError}</p> : null}
      {statusMessage ? <p className="inspector-muted" role="status">{statusMessage}</p> : null}

      {bindOpen ? (
        <div className="agent-connector-card">
          <strong>{t("rightPanel.connectors.bindConnectorHeading")}</strong>
          {hostConnectorsLoading ? (
            <p className="inspector-muted">{t("common.loading")}</p>
          ) : hostConnectors.length === 0 ? (
            <div className="settings-section-stack">
              <p className="inspector-muted">{t("rightPanel.connectors.noHostConnectors")}</p>
              {onOpenConnectorSettings ? (
                <Button type="button" variant="secondary" size="sm" onClick={onOpenConnectorSettings}>
                  <ExternalLink size={14} aria-hidden="true" />
                  {t("rightPanel.connectors.openSettingsAction")}
                </Button>
              ) : null}
            </div>
          ) : (
            <>
              <label className="agent-connector-field">
                <span>{t("settings.connectors.connectorIdLabel")}</span>
                <select
                  aria-label={t("settings.connectors.connectorIdLabel")}
                  value={bindDraft.connectorId}
                  onChange={(e) => void handleSelectBindConnector(e.target.value)}
                >
                  {hostConnectors.map((item) => (
                    <option key={item.connectorId} value={item.connectorId}>
                      {item.connectorId} ({item.transport})
                    </option>
                  ))}
                </select>
              </label>
              {renderScopeControls(
                bindDraft,
                (updater) => setBindDraft(updater),
                bindDetail,
                () => setBindOpen(false),
              )}
            </>
          )}
        </div>
      ) : null}

      {connectors.length === 0 && !loading ? (
        <p className="inspector-muted">{t("rightPanel.connectors.noneBound")}</p>
      ) : (
        <div className="agent-connector-list">
          {connectors.map((connector) => {
            const detail = detailsById[connector.connectorId];
            const cls = classifyAgentConnectorBinding(agentId, detail, connector);
            const capabilities = resolveConnectorCapabilityCounts(detail);
            const isBusy = busyId === connector.connectorId;
            const isEditing = editingScope?.connectorId === connector.connectorId;
            const toolsOpen = Boolean(expandedTools[connector.connectorId]);
            const loadedTools = toolsByConnector[connector.connectorId];
            const toolsLoading = Boolean(toolsLoadingByConnector[connector.connectorId]);
            const toolsError = toolsErrorByConnector[connector.connectorId];
            const connectorSubs = subscriptions.filter((sub) => sub.connectorId === connector.connectorId);
            const subSummary = summarizeConnectorSubscriptions(connectorSubs);

            return (
              <div key={connector.connectorId} className="agent-connector-card">
                <div className="agent-connector-card-head">
                  <div className="agent-connector-title">
                    <Plug size={14} aria-hidden="true" />
                    <code>{connector.connectorId}</code>
                    <Badge tone="neutral">{connector.transport}</Badge>
                    {cls.hasDirect ? (
                      <Badge tone="success">{t("rightPanel.connectors.directBadge")}</Badge>
                    ) : null}
                    {cls.hasWildcard ? (
                      <Badge tone="accent">{t("rightPanel.connectors.inheritedBadge")}</Badge>
                    ) : null}
                    {cls.isLegacyMigrated ? (
                      <Badge tone="warning" title={t("rightPanel.connectors.migratedTooltip")}>
                        <AlertTriangle size={10} aria-hidden="true" />{" "}
                        {t("rightPanel.connectors.migratedBadge")}
                      </Badge>
                    ) : null}
                  </div>
                </div>

                <p className="inspector-muted">
                  {t("rightPanel.connectors.overviewSummary", {
                    tools: capabilities.tools,
                    events: capabilities.events,
                  })}
                  {" · "}
                  {subSummary.total === 0
                    ? t("rightPanel.connectors.subscriptionsZero")
                    : [
                        subSummary.active > 0
                          ? t("rightPanel.connectors.subscriptionsActive", {
                              count: subSummary.active,
                            })
                          : null,
                        subSummary.degraded > 0
                          ? t("rightPanel.connectors.subscriptionsDegraded", {
                              count: subSummary.degraded,
                            })
                          : null,
                        subSummary.stopped > 0
                          ? t("rightPanel.connectors.subscriptionsStopped", {
                              count: subSummary.stopped,
                            })
                          : null,
                      ]
                        .filter(Boolean)
                        .join(" · ")}
                </p>

                {cls.hasWildcard && !cls.hasDirect ? (
                  <p className="inspector-muted">
                    {t("rightPanel.connectors.inheritedNotice")}
                  </p>
                ) : null}

                <div className="settings-inline-actions">
                  <Button
                    type="button"
                    variant="secondary"
                    size="sm"
                    disabled={isBusy}
                    onClick={() =>
                      setEditingScope(
                        isEditing
                          ? null
                          : createScopeEditorState(connector.connectorId, cls.directBinding),
                      )
                    }
                  >
                    <Pencil size={12} aria-hidden="true" />
                    {cls.hasDirect
                      ? t("rightPanel.connectors.editScopeAction")
                      : t("rightPanel.connectors.addDirectOverrideAction")}
                  </Button>
                  <Button
                    type="button"
                    variant="secondary"
                    size="sm"
                    disabled={isBusy}
                    onClick={() => void handleSyncConnector(connector.connectorId)}
                  >
                    <RefreshCw size={12} aria-hidden="true" />
                    {t("settings.connectors.syncAction")}
                  </Button>
                  <Button
                    type="button"
                    variant="secondary"
                    size="sm"
                    onClick={() => void toggleToolsPreview(connector.connectorId)}
                  >
                    {toolsOpen ? <ChevronDown size={12} aria-hidden="true" /> : <Wrench size={12} aria-hidden="true" />}
                    {t("rightPanel.connectors.toolsAction")}
                  </Button>
                  {cls.hasDirect ? (
                    <Button
                      type="button"
                      variant="outline"
                      size="sm"
                      className="btn-danger-outline"
                      disabled={isBusy}
                      onClick={() => void handleUnbindDirect(connector.connectorId)}
                    >
                      <Trash2 size={12} aria-hidden="true" />
                      {t("settings.connectors.unbindAction")}
                    </Button>
                  ) : onOpenConnectorSettings ? (
                    <Button type="button" variant="ghost" size="sm" onClick={onOpenConnectorSettings}>
                      <ExternalLink size={12} aria-hidden="true" />
                      {t("rightPanel.connectors.manageWildcardInSettings")}
                    </Button>
                  ) : null}
                </div>

                {isEditing && editingScope ? (
                  renderScopeControls(
                    editingScope,
                    (updater) => setEditingScope((prev) => (prev ? updater(prev) : prev)),
                    detail,
                    () => setEditingScope(null),
                  )
                ) : null}

                {toolsOpen ? (
                  <div className="agent-connector-tools-preview">
                    {toolsLoading ? (
                      <p className="inspector-muted">{t("common.loading")}</p>
                    ) : toolsError ? (
                      <p className="inspector-error">{toolsError}</p>
                    ) : !loadedTools || loadedTools.length === 0 ? (
                      <p className="inspector-muted">{t("rightPanel.connectors.noGrantedTools")}</p>
                    ) : (
                      <ul className="agent-connector-tool-list">
                        {loadedTools.map((tool) => (
                          <li key={tool.name} className="agent-connector-tool-item">
                            <div>
                              <code>{tool.name}</code>
                              {tool.description ? <p className="inspector-muted">{tool.description}</p> : null}
                            </div>
                            {tool.inputSchema ? (
                              <details className="agent-connector-schema">
                                <summary>{t("rightPanel.connectors.inputSchema")}</summary>
                                <pre>{JSON.stringify(tool.inputSchema, null, 2)}</pre>
                              </details>
                            ) : null}
                          </li>
                        ))}
                      </ul>
                    )}
                  </div>
                ) : null}

                <SubscriptionDiagnosticsList subscriptions={connectorSubs} />
              </div>
            );
          })}
        </div>
      )}

      {orphanSubscriptions.length > 0 ? (
        <div className="agent-connector-card">
          {hasVisibleOrphanSubscriptions ? (
            <strong>{t("rightPanel.connectors.otherSubscriptionsHeading")}</strong>
          ) : null}
          <SubscriptionDiagnosticsList subscriptions={orphanSubscriptions} />
        </div>
      ) : null}
    </section>
  );
}
