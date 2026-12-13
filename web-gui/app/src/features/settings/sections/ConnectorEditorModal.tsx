import { useEffect, useState } from "react";
import { ChevronDown, ChevronRight, KeyRound, Plus, X } from "lucide-react";
import { useTranslation } from "react-i18next";

import { Button } from "../../../components/ui/Button";
import type {
  ConnectorDefinitionConfig,
  ConnectorSessionScope,
  ConnectorTransportKind,
  CredentialMutationResult,
  CredentialProfileStatus,
  SetCredentialOptions,
} from "../../../runtime/types";
import {
  buildConnectorDefinitionFromDraft,
  buildCredentialSubmitPayload,
  CONNECTOR_TRANSPORT_KINDS,
  emptyConnectorDraft,
  emptyCredentialDraft,
  isMcpTransport,
  type ConnectorFormDraft,
  type CredentialDraftMode,
  type CredentialFormDraft,
  type KeyValueRow,
} from "./connector-form-helpers";

interface ConnectorEditorModalProps {
  open: boolean;
  mode: "create" | "edit";
  initialDraft: ConnectorFormDraft;
  initialCredentialDraft?: CredentialFormDraft;
  credentialProfiles: CredentialProfileStatus[];
  saving: boolean;
  onSave: (connectorId: string, definition: ConnectorDefinitionConfig) => Promise<void>;
  onCreateCredential: (
    profile: string,
    kind: string,
    material: string,
    options?: SetCredentialOptions,
  ) => Promise<CredentialMutationResult | undefined>;
  onClose: () => void;
}

function updateRow(rows: KeyValueRow[], index: number, patch: Partial<KeyValueRow>): KeyValueRow[] {
  return rows.map((row, idx) => (idx === index ? { ...row, ...patch } : row));
}

export function ConnectorEditorModal({
  open,
  mode,
  initialDraft,
  initialCredentialDraft,
  credentialProfiles,
  saving,
  onSave,
  onCreateCredential,
  onClose,
}: ConnectorEditorModalProps) {
  const { t } = useTranslation();
  const [draft, setDraft] = useState<ConnectorFormDraft>(initialDraft);
  const [advancedOpen, setAdvancedOpen] = useState(false);
  const [inlineCredOpen, setInlineCredOpen] = useState(false);
  const [credDraft, setCredDraft] = useState<CredentialFormDraft>(() =>
    initialCredentialDraft ?? emptyCredentialDraft(),
  );
  const [credSaving, setCredSaving] = useState(false);
  const [credError, setCredError] = useState<string | undefined>();
  const [formError, setFormError] = useState<string | undefined>();

  useEffect(() => {
    if (!open) return;
    setDraft(initialDraft);
    setAdvancedOpen(
      Boolean(
        initialDraft.connectTimeoutMs
          || initialDraft.requestTimeoutMs
          || initialDraft.closeTimeoutMs
          || initialDraft.minPollIntervalMs
          || initialDraft.idleTtlSecs
          || initialDraft.sessionScope
          || initialDraft.exclusiveKeysText,
      ),
    );
    setInlineCredOpen(mode === "create" && Boolean(initialCredentialDraft));
    setCredDraft(initialCredentialDraft ?? emptyCredentialDraft());
    setCredError(undefined);
    setFormError(undefined);
  }, [initialCredentialDraft, initialDraft, mode, open]);

  if (!open) return null;

  const busy = saving || credSaving;
  const mcp = isMcpTransport(draft.transport);

  async function handleSaveConnector(event: React.FormEvent) {
    event.preventDefault();
    setFormError(undefined);
    const built = buildConnectorDefinitionFromDraft(draft);
    if (built.error || !built.definition) {
      setFormError(built.error ?? "Invalid connector configuration.");
      return;
    }
    try {
      await onSave(built.connectorId, built.definition);
    } catch (error) {
      setFormError(error instanceof Error ? error.message : String(error));
    }
  }

  async function handleCreateInlineCredential() {
    setCredError(undefined);
    const built = buildCredentialSubmitPayload(credDraft);
    if (built.error) {
      setCredError(built.error);
      return;
    }
    setCredSaving(true);
    try {
      await onCreateCredential(built.profile, built.kind, built.material, built.options);
      setDraft((prev) => ({ ...prev, credentialProfile: built.profile }));
      setInlineCredOpen(false);
    } catch (error) {
      setCredError(error instanceof Error ? error.message : String(error));
    } finally {
      setCredSaving(false);
    }
  }

  return (
    <div
      className="modal-overlay"
      role="dialog"
      aria-modal="true"
      aria-label={mode === "edit" ? t("settings.connectors.editTitle") : t("settings.connectors.addTitle")}
      onClick={(event) => {
        if (event.target === event.currentTarget && !busy) onClose();
      }}
    >
      <div className="modal-card" style={{ maxWidth: 680 }}>
        <div className="modal-head">
          <div>
            <strong>
              {mode === "edit" ? t("settings.connectors.editTitle") : t("settings.connectors.addTitle")}
            </strong>
            <p className="settings-muted">{t("settings.connectors.editorSubtitle")}</p>
          </div>
          <button
            type="button"
            className="modal-close"
            aria-label={t("common.close")}
            disabled={busy}
            onClick={onClose}
          >
            <X size={16} aria-hidden="true" />
          </button>
        </div>

        <form className="modal-body settings-section-stack" onSubmit={(event) => void handleSaveConnector(event)}>
          {formError ? <div className="settings-error-banner">{formError}</div> : null}

          <div className="settings-form-row">
            <label>
              <span>{t("settings.connectors.connectorIdLabel")}</span>
              <input
                type="text"
                value={draft.connectorId}
                disabled={mode === "edit" || busy}
                placeholder="github-work"
                onChange={(event) => setDraft((prev) => ({ ...prev, connectorId: event.target.value }))}
              />
            </label>
            <label>
              <span>{t("settings.connectors.transportLabel")}</span>
              <select
                value={draft.transport}
                disabled={busy}
                onChange={(event) =>
                  setDraft((prev) => ({
                    ...prev,
                    transport: event.target.value as ConnectorTransportKind,
                  }))
                }
              >
                {CONNECTOR_TRANSPORT_KINDS.map((kind) => (
                  <option key={kind} value={kind}>
                    {t(`settings.connectors.transport.${kind}`)}
                  </option>
                ))}
              </select>
            </label>
          </div>

          <div className="settings-form-row">
            <label>
              <span>{t("settings.connectors.descriptionLabel")}</span>
              <input
                type="text"
                value={draft.description}
                disabled={busy}
                placeholder={t("settings.connectors.descriptionPlaceholder")}
                onChange={(event) => setDraft((prev) => ({ ...prev, description: event.target.value }))}
              />
            </label>
          </div>

          {draft.transport === "stdio" ? (
            <>
              <div className="settings-form-row">
                <label>
                  <span>{t("settings.connectors.programLabel")}</span>
                  <input
                    type="text"
                    value={draft.program}
                    disabled={busy}
                    placeholder="agentinbox-github-mcp"
                    onChange={(event) => setDraft((prev) => ({ ...prev, program: event.target.value }))}
                  />
                </label>
              </div>
              <div className="settings-form-row">
                <label>
                  <span>{t("settings.connectors.argsLabel")}</span>
                  <textarea
                    rows={3}
                    value={draft.argsText}
                    disabled={busy}
                    placeholder={t("settings.connectors.argsPlaceholder")}
                    onChange={(event) => setDraft((prev) => ({ ...prev, argsText: event.target.value }))}
                  />
                </label>
              </div>
              <div className="settings-section-stack">
                <div className="settings-card-head">
                  <span>{t("settings.connectors.envLabel")}</span>
                  <Button
                    type="button"
                    variant="secondary"
                    disabled={busy}
                    onClick={() => setDraft((prev) => ({ ...prev, env: [...prev.env, { key: "", value: "" }] }))}
                  >
                    <Plus size={14} aria-hidden="true" />
                    {t("settings.connectors.addEnv")}
                  </Button>
                </div>
                <p className="settings-muted">{t("settings.connectors.envHint")}</p>
                {draft.env.map((row, index) => (
                  <div key={index} className="settings-form-row">
                    <input
                      type="text"
                      placeholder="GITHUB_TOKEN"
                      value={row.key}
                      disabled={busy}
                      onChange={(event) =>
                        setDraft((prev) => ({ ...prev, env: updateRow(prev.env, index, { key: event.target.value }) }))
                      }
                    />
                    <input
                      type="text"
                      placeholder="{{secret}}"
                      value={row.value}
                      disabled={busy}
                      onChange={(event) =>
                        setDraft((prev) => ({ ...prev, env: updateRow(prev.env, index, { value: event.target.value }) }))
                      }
                    />
                    <Button
                      type="button"
                      variant="ghost"
                      disabled={busy}
                      onClick={() =>
                        setDraft((prev) => ({ ...prev, env: prev.env.filter((_, idx) => idx !== index) }))
                      }
                    >
                      <X size={14} aria-hidden="true" />
                    </Button>
                  </div>
                ))}
              </div>
            </>
          ) : (
            <>
              <div className="settings-form-row">
                <label>
                  <span>{t("settings.connectors.urlLabel")}</span>
                  <input
                    type="url"
                    value={draft.url}
                    disabled={busy}
                    placeholder="https://api.example.com"
                    onChange={(event) => setDraft((prev) => ({ ...prev, url: event.target.value }))}
                  />
                </label>
              </div>
              {draft.transport === "openapi" || draft.transport === "jsonrpc" ? (
                <div className="settings-form-row">
                  <label>
                    <span>{t("settings.connectors.schemaUrlLabel")}</span>
                    <input
                      type="url"
                      value={draft.schemaUrl}
                      disabled={busy}
                      placeholder="https://api.example.com/openapi.json"
                      onChange={(event) => setDraft((prev) => ({ ...prev, schemaUrl: event.target.value }))}
                    />
                  </label>
                </div>
              ) : null}
              {draft.transport === "openapi" ? (
                <div className="settings-section-stack">
                  <div className="settings-card-head">
                    <span>{t("settings.connectors.headersLabel")}</span>
                    <Button
                      type="button"
                      variant="secondary"
                      disabled={busy}
                      onClick={() =>
                        setDraft((prev) => ({ ...prev, headers: [...prev.headers, { key: "", value: "" }] }))
                      }
                    >
                      <Plus size={14} aria-hidden="true" />
                      {t("settings.connectors.addHeader")}
                    </Button>
                  </div>
                  <p className="settings-muted">{t("settings.connectors.headersHint")}</p>
                  {draft.headers.map((row, index) => (
                    <div key={index} className="settings-form-row">
                      <input
                        type="text"
                        placeholder="x-client-version"
                        value={row.key}
                        disabled={busy}
                        onChange={(event) =>
                          setDraft((prev) => ({
                            ...prev,
                            headers: updateRow(prev.headers, index, { key: event.target.value }),
                          }))
                        }
                      />
                      <input
                        type="text"
                        placeholder="1.0"
                        value={row.value}
                        disabled={busy}
                        onChange={(event) =>
                          setDraft((prev) => ({
                            ...prev,
                            headers: updateRow(prev.headers, index, { value: event.target.value }),
                          }))
                        }
                      />
                      <Button
                        type="button"
                        variant="ghost"
                        disabled={busy}
                        onClick={() =>
                          setDraft((prev) => ({ ...prev, headers: prev.headers.filter((_, idx) => idx !== index) }))
                        }
                      >
                        <X size={14} aria-hidden="true" />
                      </Button>
                    </div>
                  ))}
                </div>
              ) : null}
            </>
          )}

          {/* Credential Profile Selection + Inline Creation */}
          <div className="settings-section-stack">
            <div className="settings-form-row">
              <label>
                <span>{t("settings.connectors.credentialProfileLabel")}</span>
                <select
                  value={draft.credentialProfile}
                  disabled={busy}
                  onChange={(event) => setDraft((prev) => ({ ...prev, credentialProfile: event.target.value }))}
                >
                  <option value="">{t("settings.connectors.noCredential")}</option>
                  {credentialProfiles.map((profile) => (
                    <option key={profile.profile} value={profile.profile}>
                      {profile.profile} ({profile.kind})
                    </option>
                  ))}
                  {draft.credentialProfile
                    && !credentialProfiles.some((p) => p.profile === draft.credentialProfile) ? (
                      <option value={draft.credentialProfile}>
                        {draft.credentialProfile} ({t("settings.connectors.missingCredentialOption")})
                      </option>
                    ) : null}
                </select>
              </label>
              <div style={{ alignSelf: "end" }}>
                <Button
                  type="button"
                  variant="secondary"
                  disabled={busy}
                  onClick={() => {
                    setInlineCredOpen((prev) => !prev);
                    setCredError(undefined);
                  }}
                >
                  <KeyRound size={14} aria-hidden="true" />
                  {t("settings.connectors.createCredentialInline")}
                </Button>
              </div>
            </div>

            {inlineCredOpen ? (
              <div className="settings-callout settings-section-stack">
                <strong>{t("settings.connectors.inlineCredentialHeading")}</strong>
                {credError ? <div className="settings-error-banner">{credError}</div> : null}
                <div className="settings-form-row">
                  <label>
                    <span>{t("settings.credentials.profileIdLabel")}</span>
                    <input
                      type="text"
                      value={credDraft.profile}
                      disabled={credSaving}
                      placeholder={draft.connectorId ? `${draft.connectorId}-cred` : "connector-token"}
                      onChange={(event) => setCredDraft((prev) => ({ ...prev, profile: event.target.value }))}
                    />
                  </label>
                  <label>
                    <span>{t("settings.credentials.kindLabel")}</span>
                    <select
                      value={credDraft.kind}
                      disabled={credSaving}
                      onChange={(event) =>
                        setCredDraft((prev) => ({ ...prev, kind: event.target.value as CredentialFormDraft["kind"] }))
                      }
                    >
                      <option value="bearer_token">bearer_token</option>
                      <option value="api_key">api_key</option>
                      <option value="session_token">session_token</option>
                    </select>
                  </label>
                  <label>
                    <span>{t("settings.credentials.shapeLabel")}</span>
                    <select
                      value={credDraft.mode}
                      disabled={credSaving}
                      onChange={(event) =>
                        setCredDraft((prev) => ({ ...prev, mode: event.target.value as CredentialDraftMode }))
                      }
                    >
                      <option value="secret">{t("settings.credentials.shapeSecret")}</option>
                      <option value="basic">{t("settings.credentials.shapeBasic")}</option>
                      <option value="fields">{t("settings.credentials.shapeFields")}</option>
                      <option value="headers">{t("settings.credentials.shapeHeaders")}</option>
                    </select>
                  </label>
                </div>

                {credDraft.mode === "secret" ? (
                  <div className="settings-form-row">
                    <label>
                      <span>{t("settings.credentials.secretValueLabel")}</span>
                      <input
                        type="password"
                        autoComplete="new-password"
                        value={credDraft.material}
                        disabled={credSaving}
                        onChange={(event) => setCredDraft((prev) => ({ ...prev, material: event.target.value }))}
                      />
                    </label>
                  </div>
                ) : null}

                {credDraft.mode === "basic" ? (
                  <div className="settings-form-row">
                    <label>
                      <span>{t("settings.credentials.usernameLabel")}</span>
                      <input
                        type="text"
                        value={credDraft.username}
                        disabled={credSaving}
                        onChange={(event) => setCredDraft((prev) => ({ ...prev, username: event.target.value }))}
                      />
                    </label>
                    <label>
                      <span>{t("settings.credentials.passwordLabel")}</span>
                      <input
                        type="password"
                        autoComplete="new-password"
                        value={credDraft.password}
                        disabled={credSaving}
                        onChange={(event) => setCredDraft((prev) => ({ ...prev, password: event.target.value }))}
                      />
                    </label>
                  </div>
                ) : null}

                {credDraft.mode === "fields" ? (
                  <div className="settings-section-stack">
                    {credDraft.fields.map((row, index) => (
                      <div key={index} className="settings-form-row">
                        <input
                          type="text"
                          placeholder="app_id"
                          value={row.key}
                          disabled={credSaving}
                          onChange={(event) =>
                            setCredDraft((prev) => ({
                              ...prev,
                              fields: updateRow(prev.fields, index, { key: event.target.value }),
                            }))
                          }
                        />
                        <input
                          type="password"
                          autoComplete="new-password"
                          placeholder={t("settings.credentials.secretValuePlaceholder")}
                          value={row.value}
                          disabled={credSaving}
                          onChange={(event) =>
                            setCredDraft((prev) => ({
                              ...prev,
                              fields: updateRow(prev.fields, index, { value: event.target.value }),
                            }))
                          }
                        />
                      </div>
                    ))}
                    <Button
                      type="button"
                      variant="secondary"
                      disabled={credSaving}
                      onClick={() => setCredDraft((prev) => ({ ...prev, fields: [...prev.fields, { key: "", value: "" }] }))}
                    >
                      <Plus size={14} aria-hidden="true" />
                      {t("settings.credentials.addField")}
                    </Button>
                  </div>
                ) : null}

                {credDraft.mode === "headers" ? (
                  <div className="settings-section-stack">
                    {credDraft.headers.map((row, index) => (
                      <div key={index} className="settings-form-row">
                        <input
                          type="text"
                          placeholder="x-api-key"
                          value={row.key}
                          disabled={credSaving}
                          onChange={(event) =>
                            setCredDraft((prev) => ({
                              ...prev,
                              headers: updateRow(prev.headers, index, { key: event.target.value }),
                            }))
                          }
                        />
                        <input
                          type="password"
                          autoComplete="new-password"
                          placeholder={t("settings.credentials.secretValuePlaceholder")}
                          value={row.value}
                          disabled={credSaving}
                          onChange={(event) =>
                            setCredDraft((prev) => ({
                              ...prev,
                              headers: updateRow(prev.headers, index, { value: event.target.value }),
                            }))
                          }
                        />
                      </div>
                    ))}
                    <Button
                      type="button"
                      variant="secondary"
                      disabled={credSaving}
                      onClick={() => setCredDraft((prev) => ({ ...prev, headers: [...prev.headers, { key: "", value: "" }] }))}
                    >
                      <Plus size={14} aria-hidden="true" />
                      {t("settings.credentials.addHeader")}
                    </Button>
                  </div>
                ) : null}

                <div className="settings-inline-actions">
                  <Button
                    type="button"
                    variant="accent"
                    disabled={credSaving}
                    onClick={() => void handleCreateInlineCredential()}
                  >
                    {credSaving ? t("common.saving") : t("settings.connectors.saveCredentialInline")}
                  </Button>
                  <Button
                    type="button"
                    variant="ghost"
                    disabled={credSaving}
                    onClick={() => setInlineCredOpen(false)}
                  >
                    {t("common.cancel")}
                  </Button>
                </div>
              </div>
            ) : null}
          </div>

          {/* Collapsed Advanced Options */}
          <div>
            <Button
              type="button"
              variant="ghost"
              onClick={() => setAdvancedOpen((prev) => !prev)}
            >
              {advancedOpen ? <ChevronDown size={14} aria-hidden="true" /> : <ChevronRight size={14} aria-hidden="true" />}
              {t("settings.connectors.advancedOptions")}
            </Button>
          </div>

          {advancedOpen ? (
            <div className="settings-section-stack">
              <div className="settings-form-row">
                <label>
                  <span>{t("settings.connectors.connectTimeoutLabel")}</span>
                  <input
                    type="number"
                    min={100}
                    value={draft.connectTimeoutMs}
                    disabled={busy}
                    onChange={(event) => setDraft((prev) => ({ ...prev, connectTimeoutMs: event.target.value }))}
                  />
                </label>
                <label>
                  <span>{t("settings.connectors.requestTimeoutLabel")}</span>
                  <input
                    type="number"
                    min={100}
                    value={draft.requestTimeoutMs}
                    disabled={busy}
                    onChange={(event) => setDraft((prev) => ({ ...prev, requestTimeoutMs: event.target.value }))}
                  />
                </label>
              </div>
              <div className="settings-form-row">
                <label>
                  <span>{t("settings.connectors.closeTimeoutLabel")}</span>
                  <input
                    type="number"
                    min={100}
                    value={draft.closeTimeoutMs}
                    disabled={busy}
                    onChange={(event) => setDraft((prev) => ({ ...prev, closeTimeoutMs: event.target.value }))}
                  />
                </label>
                <label>
                  <span>{t("settings.connectors.minPollIntervalLabel")}</span>
                  <input
                    type="number"
                    min={100}
                    value={draft.minPollIntervalMs}
                    disabled={busy}
                    onChange={(event) => setDraft((prev) => ({ ...prev, minPollIntervalMs: event.target.value }))}
                  />
                </label>
              </div>
              {mcp ? (
                <div className="settings-form-row">
                  <label>
                    <span>{t("settings.connectors.idleTtlLabel")}</span>
                    <input
                      type="number"
                      min={0}
                      value={draft.idleTtlSecs}
                      disabled={busy}
                      onChange={(event) => setDraft((prev) => ({ ...prev, idleTtlSecs: event.target.value }))}
                    />
                  </label>
                  <label>
                    <span>{t("settings.connectors.sessionScopeLabel")}</span>
                    <select
                      value={draft.sessionScope}
                      disabled={busy}
                      onChange={(event) =>
                        setDraft((prev) => ({
                          ...prev,
                          sessionScope: event.target.value as "" | ConnectorSessionScope,
                        }))
                      }
                    >
                      <option value="">{t("settings.connectors.sessionScopeDefault")}</option>
                      <option value="per_agent">per_agent</option>
                      <option value="shared">shared</option>
                    </select>
                  </label>
                  <label>
                    <span>{t("settings.connectors.exclusiveKeysLabel")}</span>
                    <input
                      type="text"
                      value={draft.exclusiveKeysText}
                      disabled={busy}
                      placeholder="key-a, key-b"
                      onChange={(event) => setDraft((prev) => ({ ...prev, exclusiveKeysText: event.target.value }))}
                    />
                  </label>
                </div>
              ) : null}
            </div>
          ) : null}

          <div className="modal-actions">
            <Button type="button" variant="secondary" disabled={busy} onClick={onClose}>
              {t("common.cancel")}
            </Button>
            <Button type="submit" variant="accent" disabled={busy}>
              {saving ? t("common.saving") : t("common.save")}
            </Button>
          </div>
        </form>
      </div>
    </div>
  );
}

export { emptyConnectorDraft };
