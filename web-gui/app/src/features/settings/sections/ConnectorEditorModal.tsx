import { useEffect, useState } from "react";
import { ChevronDown, ChevronRight, Info, KeyRound, Plus, X } from "lucide-react";
import { useTranslation } from "react-i18next";

import { Badge } from "../../../components/ui/Badge";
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
  emptyCredentialDraft,
  isMcpTransport,
  type ConnectorFormDraft,
  type CredentialDraftMode,
  type CredentialFormDraft,
  type KeyValueRow,
} from "./connector-form-helpers";
import type { ConnectorPreset } from "./connector-presets";

type GuidedAuthChoice = "new" | "existing" | "none";

interface ConnectorEditorModalProps {
  open: boolean;
  mode: "create" | "edit";
  preset?: ConnectorPreset;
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

function getEnvValue(rows: KeyValueRow[], key: string): string {
  return rows.find((row) => row.key === key)?.value ?? "";
}

function setEnvValue(rows: KeyValueRow[], key: string, value: string): KeyValueRow[] {
  const index = rows.findIndex((row) => row.key === key);
  if (index >= 0) {
    return updateRow(rows, index, { value });
  }
  return [...rows, { key, value }];
}

export function ConnectorEditorModal({
  open,
  mode,
  preset,
  initialDraft,
  initialCredentialDraft,
  credentialProfiles,
  saving,
  onSave,
  onCreateCredential,
  onClose,
}: ConnectorEditorModalProps) {
  const { t } = useTranslation();
  const guided = mode === "create" ? preset?.guidedSetup : undefined;

  const [draft, setDraft] = useState<ConnectorFormDraft>(initialDraft);
  const [runtimeOpen, setRuntimeOpen] = useState(false);
  const [advancedOpen, setAdvancedOpen] = useState(false);

  // Guided auth state (unified single-button save)
  const [guidedAuthChoice, setGuidedAuthChoice] = useState<GuidedAuthChoice>("new");
  const [guidedExistingProfile, setGuidedExistingProfile] = useState("");
  const [guidedSecret, setGuidedSecret] = useState("");
  const [guidedUsername, setGuidedUsername] = useState("");
  const [guidedPassword, setGuidedPassword] = useState("");
  const [guidedFields, setGuidedFields] = useState<Record<string, string>>({});

  // Custom / Edit inline credential creator state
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
    setRuntimeOpen(false);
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
    setGuidedAuthChoice("new");
    setGuidedExistingProfile(credentialProfiles[0]?.profile ?? "");
    setGuidedSecret("");
    setGuidedUsername("");
    setGuidedPassword("");
    const fieldInit: Record<string, string> = {};
    for (const f of preset?.guidedSetup?.credentialFields ?? []) {
      fieldInit[f.key] = "";
    }
    setGuidedFields(fieldInit);
    setInlineCredOpen(false);
    setCredDraft(initialCredentialDraft ?? emptyCredentialDraft());
    setCredError(undefined);
    setFormError(undefined);
  }, [credentialProfiles, initialCredentialDraft, initialDraft, mode, open, preset]);

  if (!open) return null;

  const busy = saving || credSaving;
  const mcp = isMcpTransport(draft.transport);

  async function handleSaveConnector(event: React.FormEvent) {
    event.preventDefault();
    setFormError(undefined);

    let effectiveDraft: ConnectorFormDraft = draft;

    if (guided) {
      const trimmedId = draft.connectorId.trim();
      if (!trimmedId) {
        setFormError(t("settings.connectors.connectorIdRequired"));
        return;
      }

      if (guidedAuthChoice === "new") {
        // Validate & save the credential profile as part of the single Save flow
        const credPayload = buildCredentialSubmitPayload(
          emptyCredentialDraft({
            profile: trimmedId,
            kind: guided.credentialKind,
            mode: guided.authMode,
            material: guidedSecret,
            username: guidedUsername,
            password: guidedPassword,
            fields: (guided.credentialFields ?? []).map((field) => ({
              key: field.key,
              value: guidedFields[field.key] ?? "",
            })),
          }),
        );

        const isEmptyOptionalSecret =
          Boolean(guided.credentialOptional)
          && guided.authMode === "secret"
          && !guidedSecret.trim();

        if (isEmptyOptionalSecret) {
          effectiveDraft = {
            ...draft,
            credentialProfile: "",
            env: draft.env.filter((row) => !row.value.includes("{{secret}}")),
          };
        } else if (credPayload.error) {
          setFormError(credPayload.error);
          return;
        } else {
          setCredSaving(true);
          try {
            const result = await onCreateCredential(
              credPayload.profile,
              credPayload.kind,
              credPayload.material,
              credPayload.options,
            );
            if (!result) {
              // The runtime store records the failure globally and resolves
              // with undefined; the profile was not saved.
              setFormError(t("settings.connectors.package.profileSaveFailed"));
              return;
            }
            effectiveDraft = { ...draft, credentialProfile: credPayload.profile };
          } catch (error) {
            setFormError(error instanceof Error ? error.message : String(error));
            return;
          } finally {
            setCredSaving(false);
          }
        }
      } else if (guidedAuthChoice === "existing") {
        if (!guidedExistingProfile) {
          setFormError(t("settings.connectors.presets.selectExistingCredentialRequired"));
          return;
        }
        effectiveDraft = { ...draft, credentialProfile: guidedExistingProfile };
      } else {
        effectiveDraft = {
          ...draft,
          credentialProfile: "",
          env: draft.env.filter((row) => !/\{\{[^}]+\}\}/.test(row.value)),
        };
      }
    }

    const built = buildConnectorDefinitionFromDraft(effectiveDraft);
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
      const result = await onCreateCredential(built.profile, built.kind, built.material, built.options);
      if (!result) {
        // The runtime store records the failure globally and resolves with
        // undefined; the profile was not saved.
        setCredError(t("settings.connectors.package.profileSaveFailed"));
        return;
      }
      setDraft((prev) => ({ ...prev, credentialProfile: built.profile }));
      setInlineCredOpen(false);
    } catch (error) {
      setCredError(error instanceof Error ? error.message : String(error));
    } finally {
      setCredSaving(false);
    }
  }

  function renderTransportAndRuntimeFields() {
    return (
      <div className="connector-section-group">
        <div className="connector-form-grid">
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
          <div className="connector-checkbox-field">
            <label className="connector-inline-check">
              <input
                type="checkbox"
                checked={draft.enabled}
                disabled={busy}
                onChange={(event) => setDraft((prev) => ({ ...prev, enabled: event.target.checked }))}
              />
              <span>{t("common.enabled")}</span>
            </label>
          </div>
        </div>

        {draft.transport === "stdio" ? (
          <>
            <label>
              <span>{t("settings.connectors.programLabel")}</span>
              <input
                type="text"
                value={draft.program}
                disabled={busy}
                placeholder="npx"
                onChange={(event) => setDraft((prev) => ({ ...prev, program: event.target.value }))}
              />
            </label>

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

            <div className="connector-kv-section">
              <div className="connector-kv-head">
                <strong>{t("settings.connectors.envLabel")}</strong>
                <Button
                  type="button"
                  variant="secondary"
                  size="sm"
                  disabled={busy}
                  onClick={() =>
                    setDraft((prev) => ({ ...prev, env: [...prev.env, { key: "", value: "" }] }))
                  }
                >
                  <Plus size={14} aria-hidden="true" />
                  {t("settings.connectors.addEnv")}
                </Button>
              </div>
              <p className="settings-muted">{t("settings.connectors.envHint")}</p>
              {draft.env.map((row, idx) => (
                <div key={`env-${idx}`} className="connector-kv-row">
                  <input
                    type="text"
                    value={row.key}
                    disabled={busy}
                    placeholder="ENV_KEY"
                    aria-label={`Env key ${idx + 1}`}
                    onChange={(event) =>
                      setDraft((prev) => ({
                        ...prev,
                        env: updateRow(prev.env, idx, { key: event.target.value }),
                      }))
                    }
                  />
                  <input
                    type="text"
                    value={row.value}
                    disabled={busy}
                    placeholder="{{secret}}"
                    aria-label={`Env value ${idx + 1}`}
                    onChange={(event) =>
                      setDraft((prev) => ({
                        ...prev,
                        env: updateRow(prev.env, idx, { value: event.target.value }),
                      }))
                    }
                  />
                  <Button
                    type="button"
                    variant="ghost"
                    size="sm"
                    disabled={busy}
                    aria-label={t("common.remove")}
                    onClick={() =>
                      setDraft((prev) => ({
                        ...prev,
                        env: prev.env.filter((_, rowIdx) => rowIdx !== idx),
                      }))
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
            <label>
              <span>{t("settings.connectors.urlLabel")}</span>
              <input
                type="url"
                value={draft.url}
                disabled={busy}
                placeholder="https://api.example.com/mcp"
                onChange={(event) => setDraft((prev) => ({ ...prev, url: event.target.value }))}
              />
            </label>

            {draft.transport === "openapi" || draft.transport === "jsonrpc" ? (
              <label>
                <span>{t("settings.connectors.schemaUrlLabel")}</span>
                <input
                  type="text"
                  value={draft.schemaUrl}
                  disabled={busy}
                  placeholder="https://api.example.com/openapi.json"
                  onChange={(event) =>
                    setDraft((prev) => ({ ...prev, schemaUrl: event.target.value }))
                  }
                />
              </label>
            ) : null}

            <div className="connector-kv-section">
              <div className="connector-kv-head">
                <strong>{t("settings.connectors.headersLabel")}</strong>
                <Button
                  type="button"
                  variant="secondary"
                  size="sm"
                  disabled={busy}
                  onClick={() =>
                    setDraft((prev) => ({
                      ...prev,
                      headers: [...prev.headers, { key: "", value: "" }],
                    }))
                  }
                >
                  <Plus size={14} aria-hidden="true" />
                  {t("settings.connectors.addHeader")}
                </Button>
              </div>
              <p className="settings-muted">{t("settings.connectors.headersHint")}</p>
              {draft.headers.map((row, idx) => (
                <div key={`hdr-${idx}`} className="connector-kv-row">
                  <input
                    type="text"
                    value={row.key}
                    disabled={busy}
                    placeholder="X-Header-Name"
                    aria-label={`Header name ${idx + 1}`}
                    onChange={(event) =>
                      setDraft((prev) => ({
                        ...prev,
                        headers: updateRow(prev.headers, idx, { key: event.target.value }),
                      }))
                    }
                  />
                  <input
                    type="text"
                    value={row.value}
                    disabled={busy}
                    placeholder="value or Bearer {{secret}}"
                    aria-label={`Header value ${idx + 1}`}
                    onChange={(event) =>
                      setDraft((prev) => ({
                        ...prev,
                        headers: updateRow(prev.headers, idx, { value: event.target.value }),
                      }))
                    }
                  />
                  <Button
                    type="button"
                    variant="ghost"
                    size="sm"
                    disabled={busy}
                    aria-label={t("common.remove")}
                    onClick={() =>
                      setDraft((prev) => ({
                        ...prev,
                        headers: prev.headers.filter((_, rowIdx) => rowIdx !== idx),
                      }))
                    }
                  >
                    <X size={14} aria-hidden="true" />
                  </Button>
                </div>
              ))}
            </div>
          </>
        )}
      </div>
    );
  }

  function renderAdvancedTimeouts() {
    return (
      <div className="connector-section-group">
        <div className="connector-form-grid">
          <label>
            <span>{t("settings.connectors.connectTimeoutLabel")}</span>
            <input
              type="number"
              min={1}
              value={draft.connectTimeoutMs}
              disabled={busy}
              placeholder="10000"
              onChange={(event) =>
                setDraft((prev) => ({ ...prev, connectTimeoutMs: event.target.value }))
              }
            />
          </label>
          <label>
            <span>{t("settings.connectors.requestTimeoutLabel")}</span>
            <input
              type="number"
              min={1}
              value={draft.requestTimeoutMs}
              disabled={busy}
              placeholder="30000"
              onChange={(event) =>
                setDraft((prev) => ({ ...prev, requestTimeoutMs: event.target.value }))
              }
            />
          </label>
          <label>
            <span>{t("settings.connectors.closeTimeoutLabel")}</span>
            <input
              type="number"
              min={1}
              value={draft.closeTimeoutMs}
              disabled={busy}
              placeholder="5000"
              onChange={(event) =>
                setDraft((prev) => ({ ...prev, closeTimeoutMs: event.target.value }))
              }
            />
          </label>
          <label>
            <span>{t("settings.connectors.idleTtlLabel")}</span>
            <input
              type="number"
              min={1}
              value={draft.idleTtlSecs}
              disabled={busy}
              placeholder="300"
              onChange={(event) =>
                setDraft((prev) => ({ ...prev, idleTtlSecs: event.target.value }))
              }
            />
          </label>
          <label>
            <span>{t("settings.connectors.minPollIntervalLabel")}</span>
            <input
              type="number"
              min={1}
              value={draft.minPollIntervalMs}
              disabled={busy}
              placeholder="15000"
              onChange={(event) =>
                setDraft((prev) => ({ ...prev, minPollIntervalMs: event.target.value }))
              }
            />
          </label>
          {mcp ? (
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
                <option value="shared">shared</option>
                <option value="per_agent">per_agent</option>
              </select>
            </label>
          ) : null}
        </div>
        {mcp ? (
          <label>
            <span>{t("settings.connectors.exclusiveKeysLabel")}</span>
            <input
              type="text"
              value={draft.exclusiveKeysText}
              disabled={busy}
              placeholder="key1, key2"
              onChange={(event) =>
                setDraft((prev) => ({ ...prev, exclusiveKeysText: event.target.value }))
              }
            />
          </label>
        ) : null}
      </div>
    );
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
      <div className="modal-card connector-modal-card">
        <div className="modal-head">
          <div>
            <strong>
              {guided && preset
                ? t("settings.connectors.presets.addPresetTitle", { name: t(preset.titleKey) })
                : mode === "edit"
                  ? t("settings.connectors.editTitle")
                  : t("settings.connectors.addTitle")}
            </strong>
            <p className="settings-muted">
              {guided && preset ? t(preset.summaryKey) : t("settings.connectors.editorSubtitle")}
            </p>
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

        <form className="connector-modal-form" onSubmit={(event) => void handleSaveConnector(event)}>
          <div className="modal-body">
            {formError ? <div className="settings-error-banner">{formError}</div> : null}

            {guided && preset ? (
              <>
                <div className="connector-guided-banner">
                  <Info size={15} aria-hidden="true" className="connector-guided-banner-icon" />
                  <div className="connector-guided-banner-text">
                    {preset.packageName ? (
                      <div className="connector-guided-meta">
                        <Badge tone="accent">{t(preset.titleKey)}</Badge>
                        <code>{preset.packageName}</code>
                      </div>
                    ) : null}
                    <p>{t(guided.granularityHintKey)}</p>
                  </div>
                </div>

                <div className="connector-form-grid">
                  <label>
                    <span>{t("settings.connectors.connectorIdLabel")}</span>
                    <input
                      type="text"
                      value={draft.connectorId}
                      disabled={busy}
                      placeholder={preset.defaultConnectorId}
                      onChange={(event) =>
                        setDraft((prev) => ({ ...prev, connectorId: event.target.value }))
                      }
                    />
                  </label>
                  <label>
                    <span>{t("settings.connectors.descriptionLabel")}</span>
                    <input
                      type="text"
                      value={draft.description}
                      disabled={busy}
                      placeholder={t("settings.connectors.descriptionPlaceholder")}
                      onChange={(event) =>
                        setDraft((prev) => ({ ...prev, description: event.target.value }))
                      }
                    />
                  </label>
                </div>

                {guided.configEnvFields && guided.configEnvFields.length > 0 ? (
                  <div className="connector-subpanel">
                    <strong className="connector-subpanel-title">
                      {t("settings.connectors.presets.serviceSettingsHeading")}
                    </strong>
                    <div className="connector-form-grid">
                      {guided.configEnvFields.map((field) => (
                        <label key={field.envKey}>
                          <span>{t(field.labelKey)}</span>
                          {field.options ? (
                            <select
                              value={getEnvValue(draft.env, field.envKey)}
                              disabled={busy}
                              onChange={(event) =>
                                setDraft((prev) => ({
                                  ...prev,
                                  env: setEnvValue(prev.env, field.envKey, event.target.value),
                                }))
                              }
                            >
                              {field.options.map((opt) => (
                                <option key={opt.value} value={opt.value}>
                                  {opt.label}
                                </option>
                              ))}
                            </select>
                          ) : (
                            <input
                              type="text"
                              value={getEnvValue(draft.env, field.envKey)}
                              disabled={busy}
                              placeholder={field.placeholder}
                              onChange={(event) =>
                                setDraft((prev) => ({
                                  ...prev,
                                  env: setEnvValue(prev.env, field.envKey, event.target.value),
                                }))
                              }
                            />
                          )}
                        </label>
                      ))}
                    </div>
                  </div>
                ) : null}

                <div className="connector-subpanel">
                  <div className="connector-subpanel-head">
                    <strong className="connector-subpanel-title">
                      <KeyRound size={14} aria-hidden="true" />
                      {t("settings.connectors.presets.authHeading")}
                    </strong>
                    <div className="connector-auth-tabs" role="radiogroup" aria-label={t("settings.connectors.presets.authHeading")}>
                      <button
                        type="button"
                        className={guidedAuthChoice === "new" ? "is-active" : undefined}
                        disabled={busy}
                        onClick={() => setGuidedAuthChoice("new")}
                      >
                        {t("settings.connectors.presets.authModeNew")}
                      </button>
                      {credentialProfiles.length > 0 ? (
                        <button
                          type="button"
                          className={guidedAuthChoice === "existing" ? "is-active" : undefined}
                          disabled={busy}
                          onClick={() => setGuidedAuthChoice("existing")}
                        >
                          {t("settings.connectors.presets.authModeExisting")}
                        </button>
                      ) : null}
                      {guided.credentialOptional ? (
                        <button
                          type="button"
                          className={guidedAuthChoice === "none" ? "is-active" : undefined}
                          disabled={busy}
                          onClick={() => setGuidedAuthChoice("none")}
                        >
                          {t("settings.connectors.presets.authModeNone")}
                        </button>
                      ) : null}
                    </div>
                  </div>

                  {guidedAuthChoice === "new" ? (
                    <div className="connector-section-group">
                      {guided.authMode === "secret" ? (
                        <label>
                          <span>
                            {guided.secretLabelKey
                              ? t(guided.secretLabelKey)
                              : t("settings.credentials.secretValueLabel")}
                          </span>
                          <input
                            type="password"
                            autoComplete="off"
                            value={guidedSecret}
                            disabled={busy}
                            placeholder={
                              guided.secretPlaceholderKey
                                ? t(guided.secretPlaceholderKey)
                                : t("settings.credentials.secretValuePlaceholder")
                            }
                            onChange={(event) => setGuidedSecret(event.target.value)}
                          />
                        </label>
                      ) : null}

                      {guided.authMode === "basic" ? (
                        <div className="connector-form-grid">
                          <label>
                            <span>{t("settings.credentials.usernameLabel")}</span>
                            <input
                              type="text"
                              value={guidedUsername}
                              disabled={busy}
                              placeholder="user@example.com"
                              onChange={(event) => setGuidedUsername(event.target.value)}
                            />
                          </label>
                          <label>
                            <span>{t("settings.credentials.passwordLabel")}</span>
                            <input
                              type="password"
                              autoComplete="off"
                              value={guidedPassword}
                              disabled={busy}
                              onChange={(event) => setGuidedPassword(event.target.value)}
                            />
                          </label>
                        </div>
                      ) : null}

                      {guided.authMode === "fields" ? (
                        <div className="connector-form-grid">
                          {(guided.credentialFields ?? []).map((field) => (
                            <label key={field.key}>
                              <span>{t(field.labelKey)}</span>
                              <input
                                type={field.secret ? "password" : "text"}
                                autoComplete="off"
                                value={guidedFields[field.key] ?? ""}
                                disabled={busy}
                                placeholder={t(field.placeholderKey)}
                                onChange={(event) =>
                                  setGuidedFields((prev) => ({
                                    ...prev,
                                    [field.key]: event.target.value,
                                  }))
                                }
                              />
                            </label>
                          ))}
                        </div>
                      ) : null}

                      <p className="settings-muted">
                        {guided.secretHintKey
                          ? t(guided.secretHintKey)
                          : t("settings.connectors.presets.autoCredentialHint", {
                              profile: draft.connectorId.trim() || preset.defaultConnectorId,
                            })}
                      </p>
                    </div>
                  ) : null}

                  {guidedAuthChoice === "existing" ? (
                    <label>
                      <span>{t("settings.connectors.credentialProfileLabel")}</span>
                      <select
                        value={guidedExistingProfile}
                        disabled={busy}
                        onChange={(event) => setGuidedExistingProfile(event.target.value)}
                      >
                        {credentialProfiles.map((profile) => (
                          <option key={profile.profile} value={profile.profile}>
                            {profile.profile} ({profile.kind})
                          </option>
                        ))}
                      </select>
                    </label>
                  ) : null}

                  {guidedAuthChoice === "none" ? (
                    <p className="settings-muted">{t("settings.connectors.presets.authNoneHint")}</p>
                  ) : null}
                </div>

                <div>
                  <button
                    type="button"
                    className="connector-collapse-toggle"
                    onClick={() => setRuntimeOpen((prev) => !prev)}
                  >
                    {runtimeOpen ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
                    <span>{t("settings.connectors.presets.runtimeAdvancedToggle")}</span>
                  </button>
                  {runtimeOpen ? (
                    <div className="connector-subpanel" style={{ marginTop: 8 }}>
                      {renderTransportAndRuntimeFields()}
                      {renderAdvancedTimeouts()}
                    </div>
                  ) : null}
                </div>
              </>
            ) : (
              <>
                <div className="connector-form-grid">
                  <label>
                    <span>{t("settings.connectors.connectorIdLabel")}</span>
                    <input
                      type="text"
                      value={draft.connectorId}
                      disabled={mode === "edit" || busy}
                      placeholder="github-work"
                      onChange={(event) =>
                        setDraft((prev) => ({ ...prev, connectorId: event.target.value }))
                      }
                    />
                  </label>
                  <label>
                    <span>{t("settings.connectors.descriptionLabel")}</span>
                    <input
                      type="text"
                      value={draft.description}
                      disabled={busy}
                      placeholder={t("settings.connectors.descriptionPlaceholder")}
                      onChange={(event) =>
                        setDraft((prev) => ({ ...prev, description: event.target.value }))
                      }
                    />
                  </label>
                </div>

                {renderTransportAndRuntimeFields()}

                <div className="connector-subpanel">
                  <div className="connector-kv-head">
                    <strong className="connector-subpanel-title">
                      <KeyRound size={14} aria-hidden="true" />
                      {t("settings.connectors.credentialProfileLabel")}
                    </strong>
                    <Button
                      type="button"
                      variant="secondary"
                      size="sm"
                      disabled={busy}
                      onClick={() => setInlineCredOpen((prev) => !prev)}
                    >
                      <Plus size={14} aria-hidden="true" />
                      {t("settings.connectors.createCredentialInline")}
                    </Button>
                  </div>

                  <select
                    aria-label={t("settings.connectors.credentialProfileLabel")}
                    value={draft.credentialProfile}
                    disabled={busy}
                    onChange={(event) =>
                      setDraft((prev) => ({ ...prev, credentialProfile: event.target.value }))
                    }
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

                  {inlineCredOpen ? (
                    <div className="connector-inline-cred-box">
                      <strong>{t("settings.connectors.inlineCredentialHeading")}</strong>
                      {credError ? <div className="settings-error-banner">{credError}</div> : null}

                      <div className="connector-form-grid">
                        <label>
                          <span>{t("settings.credentials.profileIdLabel")}</span>
                          <input
                            type="text"
                            value={credDraft.profile}
                            disabled={credSaving}
                            placeholder="github-pat"
                            onChange={(event) =>
                              setCredDraft((prev) => ({ ...prev, profile: event.target.value }))
                            }
                          />
                        </label>
                        <label>
                          <span>{t("settings.credentials.kindLabel")}</span>
                          <select
                            value={credDraft.kind}
                            disabled={credSaving}
                            onChange={(event) =>
                              setCredDraft((prev) => ({
                                ...prev,
                                kind: event.target.value as CredentialFormDraft["kind"],
                              }))
                            }
                          >
                            <option value="bearer_token">bearer_token</option>
                            <option value="api_key">api_key</option>
                            <option value="session_token">session_token</option>
                          </select>
                        </label>
                      </div>

                      <label>
                        <span>{t("settings.credentials.shapeLabel")}</span>
                        <select
                          value={credDraft.mode}
                          disabled={credSaving}
                          onChange={(event) =>
                            setCredDraft((prev) => ({
                              ...prev,
                              mode: event.target.value as CredentialDraftMode,
                            }))
                          }
                        >
                          <option value="secret">{t("settings.credentials.shapeSecret")}</option>
                          <option value="basic">{t("settings.credentials.shapeBasic")}</option>
                          <option value="headers">{t("settings.credentials.shapeHeaders")}</option>
                          <option value="fields">{t("settings.credentials.shapeFields")}</option>
                        </select>
                      </label>

                      {credDraft.mode === "secret" ? (
                        <label>
                          <span>{t("settings.credentials.secretValueLabel")}</span>
                          <input
                            type="password"
                            autoComplete="off"
                            value={credDraft.material}
                            disabled={credSaving}
                            placeholder={t("settings.credentials.secretValuePlaceholder")}
                            onChange={(event) =>
                              setCredDraft((prev) => ({ ...prev, material: event.target.value }))
                            }
                          />
                        </label>
                      ) : null}

                      {credDraft.mode === "basic" ? (
                        <div className="connector-form-grid">
                          <label>
                            <span>{t("settings.credentials.usernameLabel")}</span>
                            <input
                              type="text"
                              value={credDraft.username}
                              disabled={credSaving}
                              onChange={(event) =>
                                setCredDraft((prev) => ({ ...prev, username: event.target.value }))
                              }
                            />
                          </label>
                          <label>
                            <span>{t("settings.credentials.passwordLabel")}</span>
                            <input
                              type="password"
                              autoComplete="off"
                              value={credDraft.password}
                              disabled={credSaving}
                              onChange={(event) =>
                                setCredDraft((prev) => ({ ...prev, password: event.target.value }))
                              }
                            />
                          </label>
                        </div>
                      ) : null}

                      {credDraft.mode === "fields" ? (
                        <div className="connector-kv-section">
                          {credDraft.fields.map((row, idx) => (
                            <div key={`cf-${idx}`} className="connector-kv-row">
                              <input
                                type="text"
                                value={row.key}
                                disabled={credSaving}
                                placeholder="app_id"
                                onChange={(event) =>
                                  setCredDraft((prev) => ({
                                    ...prev,
                                    fields: updateRow(prev.fields, idx, { key: event.target.value }),
                                  }))
                                }
                              />
                              <input
                                type="password"
                                autoComplete="off"
                                value={row.value}
                                disabled={credSaving}
                                placeholder="value"
                                onChange={(event) =>
                                  setCredDraft((prev) => ({
                                    ...prev,
                                    fields: updateRow(prev.fields, idx, { value: event.target.value }),
                                  }))
                                }
                              />
                              <Button
                                type="button"
                                variant="ghost"
                                size="sm"
                                disabled={credSaving}
                                onClick={() =>
                                  setCredDraft((prev) => ({
                                    ...prev,
                                    fields: prev.fields.filter((_, rowIdx) => rowIdx !== idx),
                                  }))
                                }
                              >
                                <X size={14} aria-hidden="true" />
                              </Button>
                            </div>
                          ))}
                          <Button
                            type="button"
                            variant="secondary"
                            size="sm"
                            disabled={credSaving}
                            onClick={() =>
                              setCredDraft((prev) => ({
                                ...prev,
                                fields: [...prev.fields, { key: "", value: "" }],
                              }))
                            }
                          >
                            <Plus size={14} aria-hidden="true" />
                            {t("settings.credentials.addField")}
                          </Button>
                        </div>
                      ) : null}

                      {credDraft.mode === "headers" ? (
                        <div className="connector-kv-section">
                          {credDraft.headers.map((row, idx) => (
                            <div key={`ch-${idx}`} className="connector-kv-row">
                              <input
                                type="text"
                                value={row.key}
                                disabled={credSaving}
                                placeholder="Authorization"
                                onChange={(event) =>
                                  setCredDraft((prev) => ({
                                    ...prev,
                                    headers: updateRow(prev.headers, idx, { key: event.target.value }),
                                  }))
                                }
                              />
                              <input
                                type="password"
                                autoComplete="off"
                                value={row.value}
                                disabled={credSaving}
                                placeholder="Bearer ..."
                                onChange={(event) =>
                                  setCredDraft((prev) => ({
                                    ...prev,
                                    headers: updateRow(prev.headers, idx, { value: event.target.value }),
                                  }))
                                }
                              />
                              <Button
                                type="button"
                                variant="ghost"
                                size="sm"
                                disabled={credSaving}
                                onClick={() =>
                                  setCredDraft((prev) => ({
                                    ...prev,
                                    headers: prev.headers.filter((_, rowIdx) => rowIdx !== idx),
                                  }))
                                }
                              >
                                <X size={14} aria-hidden="true" />
                              </Button>
                            </div>
                          ))}
                          <Button
                            type="button"
                            variant="secondary"
                            size="sm"
                            disabled={credSaving}
                            onClick={() =>
                              setCredDraft((prev) => ({
                                ...prev,
                                headers: [...prev.headers, { key: "", value: "" }],
                              }))
                            }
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
                          size="sm"
                          disabled={credSaving}
                          onClick={() => void handleCreateInlineCredential()}
                        >
                          {credSaving ? t("common.saving") : t("settings.connectors.saveCredentialInline")}
                        </Button>
                        <Button
                          type="button"
                          variant="ghost"
                          size="sm"
                          disabled={credSaving}
                          onClick={() => setInlineCredOpen(false)}
                        >
                          {t("common.cancel")}
                        </Button>
                      </div>
                    </div>
                  ) : null}
                </div>

                <div>
                  <button
                    type="button"
                    className="connector-collapse-toggle"
                    onClick={() => setAdvancedOpen((prev) => !prev)}
                  >
                    {advancedOpen ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
                    <span>{t("settings.connectors.advancedOptions")}</span>
                  </button>
                  {advancedOpen ? (
                    <div className="connector-subpanel" style={{ marginTop: 8 }}>
                      {renderAdvancedTimeouts()}
                    </div>
                  ) : null}
                </div>
              </>
            )}
          </div>

          <div className="connector-modal-footer">
            <Button type="button" variant="secondary" disabled={busy} onClick={onClose}>
              {t("common.cancel")}
            </Button>
            <Button type="submit" variant="accent" disabled={busy}>
              {busy ? t("common.saving") : t("common.save")}
            </Button>
          </div>
        </form>
      </div>
    </div>
  );
}
