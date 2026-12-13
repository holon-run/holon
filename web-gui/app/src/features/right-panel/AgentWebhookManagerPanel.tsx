import { useCallback, useEffect, useMemo, useState } from "react";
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
import { createRuntimeClient } from "../../runtime/client";
import type {
  AgentInboxWebhookEnsureResult,
  AgentInboxWebhookNotifyPolicy,
  AgentInboxWebhookStatus,
  AgentInboxWebhookSummary,
  RuntimeConnection,
} from "../../runtime/types";

type WebhookBadgeTone = "neutral" | "accent" | "success" | "warning" | "danger" | "muted";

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
    return host === "localhost" || host === "127.0.0.1" || host === "::1" || host === "[::1]" || host.startsWith("127.");
  } catch {
    return false;
  }
}

interface AgentWebhooksDataState {
  webhooks: AgentInboxWebhookSummary[];
  callbackBaseUrlIsLoopback: boolean;
  loading: boolean;
  error?: string;
  refresh: () => Promise<void>;
}

function useAgentWebhooksData(
  agentId: string,
  connection?: RuntimeConnection,
  autoLoad = true,
): AgentWebhooksDataState {
  const client = useMemo(
    () => (connection ? createRuntimeClient(connection) : null),
    [connection],
  );
  const [webhooks, setWebhooks] = useState<AgentInboxWebhookSummary[]>([]);
  const [callbackBaseUrlIsLoopback, setCallbackBaseUrlIsLoopback] = useState(false);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | undefined>();

  const refresh = useCallback(async () => {
    if (!client) return;
    setLoading(true);
    setError(undefined);
    try {
      const result = await client.listAgentInboxWebhooks(agentId);
      setWebhooks(result.items);
      setCallbackBaseUrlIsLoopback(result.callbackBaseUrlIsLoopback);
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

  return { webhooks, callbackBaseUrlIsLoopback, loading, error, refresh };
}

function parseOptionalNonNegativeInt(raw: string): number | null | "invalid" {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  if (!/^\d+$/.test(trimmed)) return "invalid";
  const parsed = Number(trimmed);
  if (!Number.isSafeInteger(parsed) || parsed < 0) return "invalid";
  return parsed;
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
  const [expanded, setExpanded] = useState(false);
  const { webhooks, loading, error, refresh } = useAgentWebhooksData(
    agentId,
    connection,
    expanded,
  );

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

  return (
    <CollapsibleInspectorCard
      title={
        expanded
          ? t("rightPanel.webhooks.cardTitle", { count: activeCount })
          : t("rightPanel.webhooks.title")
      }
      defaultOpen={false}
      onOpenChange={setExpanded}
      badge={
        degradedCount > 0 ? (
          <Badge tone="danger">
            {t("rightPanel.webhooks.degradedBadge", { count: degradedCount })}
          </Badge>
        ) : undefined
      }
    >
      <p className="inspector-muted">{t("rightPanel.webhooks.cardDesc")}</p>
      {error ? <p className="inspector-error">{error}</p> : null}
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
      ) : (
        <p className="inspector-muted">
          {loading ? t("common.loading") : t("rightPanel.webhooks.noneConfigured")}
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

export function AgentWebhookManagerPanel({
  agentId,
  connection,
}: AgentWebhookManagerPanelProps) {
  const { t } = useTranslation();
  const client = useMemo(() => createRuntimeClient(connection), [connection]);
  const { webhooks, callbackBaseUrlIsLoopback, loading, error, refresh } = useAgentWebhooksData(
    agentId,
    connection,
    true,
  );

  const [showCreateForm, setShowCreateForm] = useState(false);
  const [nameInput, setNameInput] = useState("");
  const [policyInput, setPolicyInput] = useState<AgentInboxWebhookNotifyPolicy>("coalesced");
  const [quietWindowInput, setQuietWindowInput] = useState("");
  const [maxHoldInput, setMaxHoldInput] = useState("");
  const [busyKey, setBusyKey] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [feedback, setFeedback] = useState<string | null>(null);
  const [revealed, setRevealed] = useState<AgentInboxWebhookEnsureResult | null>(null);
  const [copiedUrl, setCopiedUrl] = useState(false);
  const [pendingConfirm, setPendingConfirm] = useState<PendingConfirmation | null>(null);

  // Clear one-time secret URL and confirmation state when switching agents.
  useEffect(() => {
    setRevealed(null);
    setCopiedUrl(false);
    setPendingConfirm(null);
    setActionError(null);
    setFeedback(null);
  }, [agentId]);

  const handleCopyUrl = async (url: string) => {
    try {
      await navigator.clipboard.writeText(url);
      setCopiedUrl(true);
      window.setTimeout(() => setCopiedUrl(false), 2000);
    } catch (err) {
      setActionError(err instanceof Error ? err.message : t("rightPanel.webhooks.copyFailed"));
    }
  };

  const handleCreate = async (event: React.FormEvent) => {
    event.preventDefault();
    const quietWindowMs = parseOptionalNonNegativeInt(quietWindowInput);
    const maxHoldMs = parseOptionalNonNegativeInt(maxHoldInput);
    if (quietWindowMs === "invalid" || maxHoldMs === "invalid") {
      setActionError(t("rightPanel.webhooks.invalidDuration"));
      return;
    }

    setBusyKey("create");
    setActionError(null);
    setFeedback(null);
    setPendingConfirm(null);
    try {
      const result = await client.ensureAgentInboxWebhook(agentId, {
        name: nameInput.trim() || undefined,
        policy: policyInput,
        quietWindowMs: quietWindowMs ?? undefined,
        maxHoldMs: maxHoldMs ?? undefined,
      });
      setRevealed(result);
      setCopiedUrl(false);
      setShowCreateForm(false);
      setNameInput("");
      setQuietWindowInput("");
      setMaxHoldInput("");
      setFeedback(t("rightPanel.webhooks.createdSuccess", { name: result.webhookName }));
      await refresh();
    } catch (err) {
      setActionError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyKey(null);
    }
  };

  const handleRotate = async (webhookName: string) => {
    setBusyKey(`rotate:${webhookName}`);
    setActionError(null);
    setFeedback(null);
    try {
      const result = await client.rotateAgentInboxWebhook(agentId, webhookName);
      setRevealed(result);
      setCopiedUrl(false);
      setPendingConfirm(null);
      setFeedback(t("rightPanel.webhooks.rotatedSuccess", { name: result.webhookName }));
      await refresh();
    } catch (err) {
      setActionError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyKey(null);
    }
  };

  const handleRevoke = async (webhookName: string) => {
    setBusyKey(`revoke:${webhookName}`);
    setActionError(null);
    setFeedback(null);
    try {
      const result = await client.revokeAgentInboxWebhook(agentId, webhookName);
      setPendingConfirm(null);
      if (revealed?.webhookName === webhookName) {
        setRevealed(null);
        setCopiedUrl(false);
      }
      setFeedback(t("rightPanel.webhooks.revokedSuccess", { name: result.webhookName }));
      await refresh();
    } catch (err) {
      setActionError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyKey(null);
    }
  };

  const handleReactivate = async (item: AgentInboxWebhookSummary) => {
    setBusyKey(`reactivate:${item.webhookName}`);
    setActionError(null);
    setFeedback(null);
    setPendingConfirm(null);
    try {
      const result = await client.ensureAgentInboxWebhook(agentId, {
        name: item.webhookName,
        policy: item.notifyPolicy,
        quietWindowMs: item.quietWindowMs,
        maxHoldMs: item.maxHoldMs,
      });
      setRevealed(result);
      setCopiedUrl(false);
      setFeedback(t("rightPanel.webhooks.reactivatedSuccess", { name: result.webhookName }));
      await refresh();
    } catch (err) {
      setActionError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyKey(null);
    }
  };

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
          onClick={() => {
            setShowCreateForm((current) => !current);
            setActionError(null);
          }}
        >
          <Plus size={13} aria-hidden="true" /> {t("rightPanel.webhooks.createAction")}
        </Button>
        <Button size="sm" variant="secondary" disabled={loading} onClick={() => void refresh()}>
          <RefreshCw size={13} aria-hidden="true" /> {loading ? t("common.refreshing") : t("common.refresh")}
        </Button>
      </div>

      {callbackBaseUrlIsLoopback ? (
        <div className="agent-webhook-notice is-warning" role="status">
          <AlertTriangle size={14} aria-hidden="true" />
          <span>{t("rightPanel.webhooks.loopbackWarning")}</span>
        </div>
      ) : null}

      {error ? <p className="inspector-error">{error}</p> : null}
      {actionError ? <p className="inspector-error" role="alert">{actionError}</p> : null}
      {feedback ? <p className="inspector-muted" role="status">{feedback}</p> : null}

      {revealed ? (
        <section className="agent-webhook-secret-card" aria-label={t("rightPanel.webhooks.secretCardLabel")}>
          <div className="agent-connector-card-head">
            <div className="agent-connector-title">
              <ShieldAlert size={14} aria-hidden="true" />
              <strong>
                {t("rightPanel.webhooks.secretHeading", {
                  name: revealed.webhookName,
                  generation: revealed.generation,
                })}
              </strong>
            </div>
            <button
              type="button"
              className="agent-webhook-dismiss"
              aria-label={t("common.dismiss")}
              onClick={() => {
                setRevealed(null);
                setCopiedUrl(false);
              }}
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
        <form className="agent-connector-scope-form" onSubmit={(event) => void handleCreate(event)}>
          <strong>{t("rightPanel.webhooks.createHeading")}</strong>
          <label className="agent-connector-field">
            <span>{t("rightPanel.webhooks.nameLabel")}</span>
            <input
              type="text"
              value={nameInput}
              placeholder={t("rightPanel.webhooks.namePlaceholder")}
              onChange={(event) => setNameInput(event.target.value)}
            />
          </label>
          <label className="agent-connector-field">
            <span>{t("rightPanel.webhooks.policyLabel")}</span>
            <select
              value={policyInput}
              onChange={(event) => setPolicyInput(event.target.value as AgentInboxWebhookNotifyPolicy)}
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
                placeholder="2000"
                onChange={(event) => setQuietWindowInput(event.target.value)}
              />
            </label>
            <label className="agent-connector-field">
              <span>{t("rightPanel.webhooks.maxHoldLabel")}</span>
              <input
                type="number"
                min={0}
                step={500}
                value={maxHoldInput}
                placeholder="10000"
                onChange={(event) => setMaxHoldInput(event.target.value)}
              />
            </label>
          </div>
          <div className="agent-skill-actions">
            <Button size="sm" variant="accent" type="submit" disabled={busyKey === "create"}>
              {busyKey === "create" ? t("common.saving") : t("rightPanel.webhooks.createSubmit")}
            </Button>
            <Button
              size="sm"
              variant="secondary"
              type="button"
              onClick={() => {
                setShowCreateForm(false);
                setActionError(null);
              }}
            >
              {t("common.cancel")}
            </Button>
          </div>
        </form>
      ) : null}

      {webhooks.length === 0 ? (
        <p className="inspector-muted">
          {loading ? t("common.loading") : t("rightPanel.webhooks.noneConfigured")}
        </p>
      ) : (
        <div className="agent-connector-list">
          {webhooks.map((item) => {
            const isRevoked = item.status === "revoked";
            const confirmingRotate =
              pendingConfirm?.kind === "rotate" && pendingConfirm.webhookName === item.webhookName;
            const confirmingRevoke =
              pendingConfirm?.kind === "revoke" && pendingConfirm.webhookName === item.webhookName;
            const isBusy =
              busyKey === `rotate:${item.webhookName}` ||
              busyKey === `revoke:${item.webhookName}` ||
              busyKey === `reactivate:${item.webhookName}`;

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
                </dl>

                {item.lastError ? (
                  <p className="agent-connector-sub-error" role="status">
                    <AlertTriangle size={12} aria-hidden="true" />
                    <span>{item.lastError}</span>
                  </p>
                ) : null}

                {confirmingRotate ? (
                  <div className="agent-webhook-confirm" role="region">
                    <p>{t("rightPanel.webhooks.rotateConfirm", { name: item.webhookName })}</p>
                    <div className="agent-skill-actions">
                      <Button
                        size="sm"
                        variant="accent"
                        disabled={isBusy}
                        onClick={() => void handleRotate(item.webhookName)}
                      >
                        {t("rightPanel.webhooks.confirmRotateAction")}
                      </Button>
                      <Button
                        size="sm"
                        variant="secondary"
                        disabled={isBusy}
                        onClick={() => setPendingConfirm(null)}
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
                        disabled={isBusy}
                        onClick={() => void handleRevoke(item.webhookName)}
                      >
                        {t("rightPanel.webhooks.confirmRevokeAction")}
                      </Button>
                      <Button
                        size="sm"
                        variant="secondary"
                        disabled={isBusy}
                        onClick={() => setPendingConfirm(null)}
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
                        disabled={isBusy}
                        onClick={() => void handleReactivate(item)}
                      >
                        <RotateCw size={12} aria-hidden="true" />{" "}
                        {t("rightPanel.webhooks.reactivateAction")}
                      </Button>
                    ) : (
                      <>
                        <Button
                          size="sm"
                          variant="secondary"
                          disabled={isBusy}
                          onClick={() =>
                            setPendingConfirm({ kind: "rotate", webhookName: item.webhookName })
                          }
                        >
                          <RotateCw size={12} aria-hidden="true" />{" "}
                          {t("rightPanel.webhooks.rotateAction")}
                        </Button>
                        <Button
                          size="sm"
                          variant="ghost"
                          disabled={isBusy}
                          onClick={() =>
                            setPendingConfirm({ kind: "revoke", webhookName: item.webhookName })
                          }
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
      )}
    </div>
  );
}
