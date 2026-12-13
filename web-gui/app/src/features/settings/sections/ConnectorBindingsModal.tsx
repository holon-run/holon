import { useEffect, useMemo, useState } from "react";
import { Plus, Trash2, X } from "lucide-react";
import { useTranslation } from "react-i18next";

import { Badge } from "../../../components/ui/Badge";
import { Button } from "../../../components/ui/Button";
import type {
  AgentSummary,
  ConnectorBindingEventInput,
  ConnectorBindingUpsertInput,
  ConnectorDetail,
} from "../../../runtime/types";
import { isMcpTransport, type ConnectorTransportKind, type KeyValueRow } from "./connector-form-helpers";

interface ConnectorBindingsModalProps {
  open: boolean;
  detail: ConnectorDetail | null;
  agents: AgentSummary[];
  saving: boolean;
  onUpsertBinding: (agentId: string, connectorId: string, input: ConnectorBindingUpsertInput) => Promise<void>;
  onRemoveBinding: (agentId: string, connectorId: string) => Promise<void>;
  onClose: () => void;
}

interface EventGrantDraft {
  eventName: string;
  allowPoll: boolean;
  allowStream: boolean;
  args: KeyValueRow[];
}

export function ConnectorBindingsModal({
  open,
  detail,
  agents,
  saving,
  onUpsertBinding,
  onRemoveBinding,
  onClose,
}: ConnectorBindingsModalProps) {
  const { t } = useTranslation();
  const [agentSelector, setAgentSelector] = useState("*");
  const [customAgentId, setCustomAgentId] = useState("");
  const [toolMode, setToolMode] = useState<"all" | "selected">("all");
  const [selectedTools, setSelectedTools] = useState<string[]>([]);
  const [customToolInput, setCustomToolInput] = useState("");
  const [toolFilter, setToolFilter] = useState("");
  const [eventDrafts, setEventDrafts] = useState<EventGrantDraft[]>([]);
  const [customEventInput, setCustomEventInput] = useState("");
  const [errorMessage, setErrorMessage] = useState<string | undefined>();

  useEffect(() => {
    if (!open) return;
    setAgentSelector("*");
    setCustomAgentId("");
    setToolMode("all");
    setSelectedTools([]);
    setCustomToolInput("");
    setToolFilter("");
    setEventDrafts([]);
    setCustomEventInput("");
    setErrorMessage(undefined);
  }, [open, detail?.instance.connectorId]);

  const catalogTools = useMemo(() => detail?.catalog?.tools ?? [], [detail]);
  const catalogEvents = useMemo(() => detail?.catalog?.events ?? [], [detail]);

  const filteredTools = useMemo(() => {
    const needle = toolFilter.trim().toLowerCase();
    if (!needle) return catalogTools;
    return catalogTools.filter(
      (tool) =>
        tool.name.toLowerCase().includes(needle)
        || (tool.description ?? "").toLowerCase().includes(needle),
    );
  }, [catalogTools, toolFilter]);

  if (!open || !detail) return null;

  const connectorId = detail.instance.connectorId;
  const mcp = isMcpTransport(detail.definition.transport as ConnectorTransportKind);

  function toggleTool(toolName: string) {
    setSelectedTools((prev) =>
      prev.includes(toolName) ? prev.filter((item) => item !== toolName) : [...prev, toolName],
    );
  }

  function addCustomTool() {
    const trimmed = customToolInput.trim();
    if (!trimmed) return;
    if (!selectedTools.includes(trimmed)) {
      setSelectedTools((prev) => [...prev, trimmed]);
    }
    setCustomToolInput("");
  }

  function addEventDraft(name: string) {
    const trimmed = name.trim();
    if (!trimmed) return;
    if (eventDrafts.some((item) => item.eventName === trimmed)) return;
    setEventDrafts((prev) => [...prev, { eventName: trimmed, allowPoll: true, allowStream: true, args: [] }]);
    setCustomEventInput("");
  }

  async function handleSubmit(event: React.FormEvent) {
    event.preventDefault();
    setErrorMessage(undefined);
    const targetAgent = agentSelector === "__custom__" ? customAgentId.trim() : agentSelector;
    if (!targetAgent) {
      setErrorMessage(t("settings.connectors.bindingAgentRequired"));
      return;
    }

    const tools = toolMode === "all" ? ["*"] : selectedTools;
    const events: ConnectorBindingEventInput[] = mcp
      ? eventDrafts.map((item) => {
          const allowedDelivery: string[] = [];
          if (item.allowPoll) allowedDelivery.push("poll");
          if (item.allowStream) allowedDelivery.push("stream");
          const allowedArguments: Record<string, unknown> = {};
          for (const row of item.args) {
            const key = row.key.trim();
            if (!key) continue;
            try {
              allowedArguments[key] = JSON.parse(row.value);
            } catch {
              allowedArguments[key] = row.value;
            }
          }
          return {
            event_name: item.eventName,
            ...(Object.keys(allowedArguments).length > 0 ? { allowed_arguments: allowedArguments } : {}),
            ...(allowedDelivery.length > 0 && allowedDelivery.length < 2
              ? { allowed_delivery: allowedDelivery }
              : {}),
          };
        })
      : [];

    if (tools.length === 0 && events.length === 0) {
      setErrorMessage(t("settings.connectors.bindingScopeRequired"));
      return;
    }

    try {
      await onUpsertBinding(targetAgent, connectorId, { tools, events });
    } catch (error) {
      setErrorMessage(error instanceof Error ? error.message : String(error));
    }
  }

  return (
    <div
      className="modal-overlay"
      role="dialog"
      aria-modal="true"
      aria-label={t("settings.connectors.bindingsTitle", { connectorId })}
      onClick={(event) => {
        if (event.target === event.currentTarget && !saving) onClose();
      }}
    >
      <div className="modal-card connector-modal-card">
        <div className="modal-head">
          <div>
            <strong>{t("settings.connectors.bindingsTitle", { connectorId })}</strong>
            <p className="settings-muted">{t("settings.connectors.boundaryNote")}</p>
          </div>
          <button
            type="button"
            className="modal-close"
            aria-label={t("common.close")}
            disabled={saving}
            onClick={onClose}
          >
            <X size={16} aria-hidden="true" />
          </button>
        </div>

        <form className="connector-modal-form" onSubmit={(event) => void handleSubmit(event)}>
          <div className="modal-body">
            {errorMessage ? <div className="settings-error-banner">{errorMessage}</div> : null}

            <div className="connector-section-group">
              <strong>{t("settings.connectors.currentBindingsHeading")}</strong>
              {detail.bindings.length === 0 ? (
                <p className="settings-muted">{t("settings.connectors.noBindingsYet")}</p>
              ) : (
                detail.bindings.map((binding) => (
                  <div key={binding.agentId} className="settings-provider-row">
                    <div className="settings-provider-meta">
                      <div className="settings-provider-title">
                        <code>{binding.agentId === "*" ? "* (All agents)" : binding.agentId}</code>
                        {binding.tools.length > 0 ? (
                          <Badge tone="neutral">
                            {t("settings.connectors.toolsBadge", { tools: binding.tools.join(", ") })}
                          </Badge>
                        ) : null}
                        {binding.events.length > 0 ? (
                          <Badge tone="accent">
                            {t("settings.connectors.eventsBadge", {
                              events: binding.events.map((e) => e.eventName).join(", "),
                            })}
                          </Badge>
                        ) : null}
                      </div>
                    </div>
                    <Button
                      type="button"
                      variant="outline"
                      size="sm"
                      className="btn-danger-outline"
                      disabled={saving}
                      onClick={() => void onRemoveBinding(binding.agentId, connectorId)}
                    >
                      <Trash2 size={14} aria-hidden="true" />
                      {t("settings.connectors.unbindAction")}
                    </Button>
                  </div>
                ))
              )}
            </div>

            <div className="connector-subpanel">
              <strong className="connector-subpanel-title">
                {t("settings.connectors.addOrUpdateBindingHeading")}
              </strong>

              <div className="connector-form-grid">
                <label>
                  <span>{t("settings.connectors.targetAgentLabel")}</span>
                  <select
                    value={agentSelector}
                    disabled={saving}
                    onChange={(event) => setAgentSelector(event.target.value)}
                  >
                    <option value="*">{t("settings.connectors.allAgentsOption")}</option>
                    {agents.map((agent) => (
                      <option key={agent.id} value={agent.id}>
                        {agent.name ? `${agent.name} (${agent.id})` : agent.id}
                      </option>
                    ))}
                    <option value="__custom__">{t("settings.connectors.customAgentOption")}</option>
                  </select>
                </label>
                {agentSelector === "__custom__" ? (
                  <label>
                    <span>{t("settings.connectors.customAgentIdLabel")}</span>
                    <input
                      type="text"
                      value={customAgentId}
                      disabled={saving}
                      placeholder="agent-id"
                      onChange={(event) => setCustomAgentId(event.target.value)}
                    />
                  </label>
                ) : (
                  <label>
                    <span>{t("settings.connectors.toolScopeLabel")}</span>
                    <select
                      value={toolMode}
                      disabled={saving}
                      onChange={(event) => setToolMode(event.target.value as "all" | "selected")}
                    >
                      <option value="all">{t("settings.connectors.allToolsOption")}</option>
                      <option value="selected">{t("settings.connectors.selectedToolsOption")}</option>
                    </select>
                  </label>
                )}
              </div>

              {agentSelector === "__custom__" ? (
                <label>
                  <span>{t("settings.connectors.toolScopeLabel")}</span>
                  <select
                    value={toolMode}
                    disabled={saving}
                    onChange={(event) => setToolMode(event.target.value as "all" | "selected")}
                  >
                    <option value="all">{t("settings.connectors.allToolsOption")}</option>
                    <option value="selected">{t("settings.connectors.selectedToolsOption")}</option>
                  </select>
                </label>
              ) : null}

              {toolMode === "selected" ? (
                <div className="connector-section-group">
                  {catalogTools.length > 0 ? (
                    <>
                      <input
                        type="text"
                        value={toolFilter}
                        placeholder={t("settings.connectors.filterToolsPlaceholder")}
                        onChange={(event) => setToolFilter(event.target.value)}
                      />
                      <div className="connector-checklist-box">
                        {filteredTools.map((tool) => (
                          <label key={tool.name} className="connector-inline-check">
                            <input
                              type="checkbox"
                              checked={selectedTools.includes(tool.name)}
                              onChange={() => toggleTool(tool.name)}
                            />
                            <code>{tool.name}</code>
                            {tool.description ? <span className="settings-muted">{tool.description}</span> : null}
                          </label>
                        ))}
                      </div>
                    </>
                  ) : (
                    <p className="settings-muted">{t("settings.connectors.noCachedToolsHint")}</p>
                  )}

                  <div className="connector-inline-add">
                    <input
                      type="text"
                      value={customToolInput}
                      placeholder={t("settings.connectors.manualToolPlaceholder")}
                      onChange={(event) => setCustomToolInput(event.target.value)}
                    />
                    <Button type="button" variant="secondary" size="sm" disabled={saving} onClick={addCustomTool}>
                      <Plus size={14} aria-hidden="true" />
                      {t("settings.connectors.addToolAction")}
                    </Button>
                  </div>

                  {selectedTools.length > 0 ? (
                    <div className="settings-inline-actions">
                      {selectedTools.map((toolName) => (
                        <Badge key={toolName} tone="neutral">
                          {toolName}{" "}
                          <button
                            type="button"
                            aria-label={`Remove ${toolName}`}
                            onClick={() => toggleTool(toolName)}
                            style={{ background: "none", border: "none", cursor: "pointer", padding: 0, color: "inherit" }}
                          >
                            ×
                          </button>
                        </Badge>
                      ))}
                    </div>
                  ) : null}
                </div>
              ) : null}

              {mcp ? (
                <div className="connector-section-group">
                  <strong>{t("settings.connectors.eventScopeLabel")}</strong>
                  <p className="settings-muted">{t("settings.connectors.eventScopeArgHint")}</p>
                  {catalogEvents.length > 0 ? (
                    <div className="settings-inline-actions">
                      {catalogEvents.map((ev) => (
                        <Button
                          key={ev.name}
                          type="button"
                          variant="secondary"
                          size="sm"
                          disabled={saving || eventDrafts.some((item) => item.eventName === ev.name)}
                          onClick={() => addEventDraft(ev.name)}
                        >
                          <Plus size={12} aria-hidden="true" />
                          {ev.name}
                        </Button>
                      ))}
                    </div>
                  ) : null}
                  <div className="connector-inline-add">
                    <input
                      type="text"
                      value={customEventInput}
                      placeholder={t("settings.connectors.manualEventPlaceholder")}
                      onChange={(event) => setCustomEventInput(event.target.value)}
                    />
                    <Button
                      type="button"
                      variant="secondary"
                      size="sm"
                      disabled={saving}
                      onClick={() => addEventDraft(customEventInput)}
                    >
                      <Plus size={14} aria-hidden="true" />
                      {t("settings.connectors.addEventAction")}
                    </Button>
                  </div>

                  {eventDrafts.map((ev, evIndex) => (
                    <div key={ev.eventName} className="connector-event-card">
                      <div className="connector-kv-head">
                        <code>{ev.eventName}</code>
                        <Button
                          type="button"
                          variant="ghost"
                          size="sm"
                          onClick={() =>
                            setEventDrafts((prev) => prev.filter((_, idx) => idx !== evIndex))
                          }
                        >
                          <X size={14} aria-hidden="true" />
                        </Button>
                      </div>
                      <div className="settings-inline-actions">
                        <label className="connector-inline-check">
                          <input
                            type="checkbox"
                            checked={ev.allowPoll}
                            onChange={(event) =>
                              setEventDrafts((prev) =>
                                prev.map((item, idx) =>
                                  idx === evIndex ? { ...item, allowPoll: event.target.checked } : item,
                                ),
                              )
                            }
                          />
                          <span>poll</span>
                        </label>
                        <label className="connector-inline-check">
                          <input
                            type="checkbox"
                            checked={ev.allowStream}
                            onChange={(event) =>
                              setEventDrafts((prev) =>
                                prev.map((item, idx) =>
                                  idx === evIndex ? { ...item, allowStream: event.target.checked } : item,
                                ),
                              )
                            }
                          />
                          <span>stream</span>
                        </label>
                        <Button
                          type="button"
                          variant="secondary"
                          size="sm"
                          onClick={() =>
                            setEventDrafts((prev) =>
                              prev.map((item, idx) =>
                                idx === evIndex
                                  ? { ...item, args: [...item.args, { key: "", value: "" }] }
                                  : item,
                              ),
                            )
                          }
                        >
                          <Plus size={12} aria-hidden="true" />
                          {t("settings.connectors.addEventArg")}
                        </Button>
                      </div>
                      {ev.args.map((arg, argIdx) => (
                        <div key={argIdx} className="connector-kv-row">
                          <input
                            type="text"
                            placeholder="repo"
                            value={arg.key}
                            onChange={(event) =>
                              setEventDrafts((prev) =>
                                prev.map((item, idx) =>
                                  idx === evIndex
                                    ? {
                                        ...item,
                                        args: item.args.map((a, aIdx) =>
                                          aIdx === argIdx ? { ...a, key: event.target.value } : a,
                                        ),
                                      }
                                    : item,
                                ),
                              )
                            }
                          />
                          <input
                            type="text"
                            placeholder="owner/repo"
                            value={arg.value}
                            onChange={(event) =>
                              setEventDrafts((prev) =>
                                prev.map((item, idx) =>
                                  idx === evIndex
                                    ? {
                                        ...item,
                                        args: item.args.map((a, aIdx) =>
                                          aIdx === argIdx ? { ...a, value: event.target.value } : a,
                                        ),
                                      }
                                    : item,
                                ),
                              )
                            }
                          />
                          <Button
                            type="button"
                            variant="ghost"
                            size="sm"
                            onClick={() =>
                              setEventDrafts((prev) =>
                                prev.map((item, idx) =>
                                  idx === evIndex
                                    ? { ...item, args: item.args.filter((_, aIdx) => aIdx !== argIdx) }
                                    : item,
                                ),
                              )
                            }
                          >
                            <X size={14} aria-hidden="true" />
                          </Button>
                        </div>
                      ))}
                    </div>
                  ))}
                </div>
              ) : null}
            </div>
          </div>

          <div className="connector-modal-footer">
            <Button type="button" variant="secondary" disabled={saving} onClick={onClose}>
              {t("common.close")}
            </Button>
            <Button type="submit" variant="accent" disabled={saving}>
              {saving ? t("common.saving") : t("settings.connectors.saveBindingAction")}
            </Button>
          </div>
        </form>
      </div>
    </div>
  );
}
