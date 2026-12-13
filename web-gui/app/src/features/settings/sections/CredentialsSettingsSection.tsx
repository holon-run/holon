import { useMemo, useState } from "react";
import { KeyRound, Plus, RefreshCw, ShieldAlert, Trash2, X } from "lucide-react";
import { useTranslation } from "react-i18next";

import { Badge } from "../../../components/ui/Badge";
import { Button } from "../../../components/ui/Button";
import { Card } from "../../../components/ui/Card";
import { EmptyState } from "../../../components/ui/EmptyState";
import type {
  ConnectorSummary,
  CredentialMutationResult,
  CredentialProfileStatus,
  CredentialStoreState,
  SetCredentialOptions,
} from "../../../runtime/types";
import {
  buildCredentialSubmitPayload,
  emptyCredentialDraft,
  type CredentialDraftMode,
  type CredentialFormDraft,
  type KeyValueRow,
} from "./connector-form-helpers";

interface CredentialsSettingsSectionProps {
  credentialStore: CredentialStoreState;
  credentialStoreLoading: boolean;
  connectors: ConnectorSummary[];
  onRefreshCredentialStore: () => Promise<void>;
  onSetCredential: (
    profile: string,
    kind: string,
    material: string,
    options?: SetCredentialOptions,
  ) => Promise<CredentialMutationResult | undefined>;
  onDeleteCredential: (profile: string) => Promise<void>;
}

function updateKvRow(rows: KeyValueRow[], index: number, patch: Partial<KeyValueRow>): KeyValueRow[] {
  return rows.map((row, idx) => (idx === index ? { ...row, ...patch } : row));
}

export function CredentialsSettingsSection({
  credentialStore,
  credentialStoreLoading,
  connectors,
  onRefreshCredentialStore,
  onSetCredential,
  onDeleteCredential,
}: CredentialsSettingsSectionProps) {
  const { t } = useTranslation();
  const [query, setQuery] = useState("");
  const [modalOpen, setModalOpen] = useState(false);
  const [editingExisting, setEditingExisting] = useState(false);
  const [draft, setDraft] = useState<CredentialFormDraft>(() => emptyCredentialDraft());
  const [saving, setSaving] = useState(false);
  const [errorMessage, setErrorMessage] = useState<string | undefined>();
  const [statusMessage, setStatusMessage] = useState<string | undefined>();
  const [deleteTarget, setDeleteTarget] = useState<CredentialProfileStatus | null>(null);

  const connectorsByProfile = useMemo(() => {
    const map = new Map<string, string[]>();
    for (const connector of connectors) {
      if (!connector.credentialProfile) continue;
      const list = map.get(connector.credentialProfile) ?? [];
      list.push(connector.connectorId);
      map.set(connector.credentialProfile, list);
    }
    return map;
  }, [connectors]);

  const filteredProfiles = useMemo(() => {
    const needle = query.trim().toLowerCase();
    const sorted = [...credentialStore.profiles].sort((a, b) => a.profile.localeCompare(b.profile));
    if (!needle) return sorted;
    return sorted.filter(
      (profile) =>
        profile.profile.toLowerCase().includes(needle)
        || profile.kind.toLowerCase().includes(needle)
        || (connectorsByProfile.get(profile.profile) ?? []).some((id) => id.toLowerCase().includes(needle)),
    );
  }, [connectorsByProfile, credentialStore.profiles, query]);

  function openCreateModal() {
    setEditingExisting(false);
    setDraft(emptyCredentialDraft());
    setErrorMessage(undefined);
    setModalOpen(true);
  }

  function openRotateModal(profile: CredentialProfileStatus) {
    setEditingExisting(true);
    const kind =
      profile.kind === "api_key" || profile.kind === "bearer_token" || profile.kind === "session_token"
        ? profile.kind
        : "bearer_token";
    let mode: CredentialDraftMode = "secret";
    if ((profile.fieldKeys?.length ?? 0) > 0) mode = "fields";
    else if ((profile.headerKeys?.length ?? 0) > 0) mode = "headers";
    else if (profile.hasUsername || profile.hasPassword) mode = "basic";

    setDraft(
      emptyCredentialDraft({
        profile: profile.profile,
        kind,
        mode,
        fields:
          (profile.fieldKeys?.length ?? 0) > 0
            ? (profile.fieldKeys ?? []).map((key) => ({ key, value: "" }))
            : [{ key: "", value: "" }],
        headers:
          (profile.headerKeys?.length ?? 0) > 0
            ? (profile.headerKeys ?? []).map((key) => ({ key, value: "" }))
            : [{ key: "", value: "" }],
      }),
    );
    setErrorMessage(undefined);
    setModalOpen(true);
  }

  async function handleSave(event: React.FormEvent) {
    event.preventDefault();
    setErrorMessage(undefined);
    const built = buildCredentialSubmitPayload(draft);
    if (built.error) {
      setErrorMessage(built.error);
      return;
    }
    setSaving(true);
    try {
      await onSetCredential(built.profile, built.kind, built.material, built.options);
      setModalOpen(false);
      setStatusMessage(t("settings.credentials.saved", { profile: built.profile }));
    } catch (error) {
      setErrorMessage(error instanceof Error ? error.message : String(error));
    } finally {
      setSaving(false);
    }
  }

  async function confirmDelete() {
    if (!deleteTarget) return;
    setSaving(true);
    setErrorMessage(undefined);
    try {
      await onDeleteCredential(deleteTarget.profile);
      setStatusMessage(t("settings.credentials.deleted", { profile: deleteTarget.profile }));
      setDeleteTarget(null);
    } catch (error) {
      setErrorMessage(error instanceof Error ? error.message : String(error));
    } finally {
      setSaving(false);
    }
  }

  return (
    <div className="settings-section-stack">
      <Card className="settings-card settings-primary-card">
        <div className="settings-card-head">
          <div>
            <span className="eyebrow">{t("settings.tabCredentials")}</span>
            <h2>{t("settings.credentials.heading")}</h2>
          </div>
          <div className="settings-inline-actions">
            <Button
              type="button"
              variant="secondary"
              disabled={credentialStoreLoading}
              onClick={() => void onRefreshCredentialStore()}
            >
              <RefreshCw size={14} aria-hidden="true" />
              {credentialStoreLoading ? t("settings.refreshing") : t("common.refresh")}
            </Button>
            <Button type="button" variant="accent" onClick={openCreateModal}>
              <Plus size={14} aria-hidden="true" />
              {t("settings.credentials.addAction")}
            </Button>
          </div>
        </div>

        <p className="settings-muted">{t("settings.credentials.description")}</p>
        <div className="settings-callout">{t("settings.credentials.oauthNote")}</div>

        {credentialStore.error ? <div className="settings-error-banner">{credentialStore.error}</div> : null}
        {errorMessage && !modalOpen ? <div className="settings-error-banner">{errorMessage}</div> : null}
        {statusMessage ? <div className="settings-callout">{statusMessage}</div> : null}

        <div className="settings-form-row">
          <label>
            <span>{t("settings.credentials.filterLabel")}</span>
            <input
              type="text"
              value={query}
              placeholder={t("settings.credentials.filterPlaceholder")}
              onChange={(event) => setQuery(event.target.value)}
            />
          </label>
        </div>

        {filteredProfiles.length === 0 ? (
          <EmptyState
            title={t("settings.credentials.emptyTitle")}
            description={t("settings.credentials.emptyDescription")}
            action={
              <Button type="button" variant="accent" onClick={openCreateModal}>
                {t("settings.credentials.addAction")}
              </Button>
            }
          />
        ) : (
          <div className="settings-provider-list">
            {filteredProfiles.map((profile) => {
              const referencing = connectorsByProfile.get(profile.profile) ?? [];
              const metaBadges: string[] = [];
              if (profile.hasMaterial) metaBadges.push(t("settings.credentials.metaSecret"));
              if (profile.hasUsername || profile.hasPassword) metaBadges.push(t("settings.credentials.metaBasic"));
              if ((profile.fieldKeys?.length ?? 0) > 0) {
                metaBadges.push(t("settings.credentials.metaFields", { keys: (profile.fieldKeys ?? []).join(", ") }));
              }
              if ((profile.headerKeys?.length ?? 0) > 0) {
                metaBadges.push(t("settings.credentials.metaHeaders", { keys: (profile.headerKeys ?? []).join(", ") }));
              }
              if (profile.hasOauth) metaBadges.push("OAuth");

              return (
                <div key={profile.profile} className="settings-provider-row">
                  <div className="settings-provider-meta">
                    <div className="settings-provider-title">
                      <KeyRound size={15} aria-hidden="true" />
                      <code>{profile.profile}</code>
                      <Badge tone={profile.configured ? "success" : "warning"}>
                        {profile.configured ? t("settings.credentials.configured") : t("settings.credentials.notConfigured")}
                      </Badge>
                      <Badge tone="neutral">{profile.kind}</Badge>
                    </div>
                    {metaBadges.length > 0 ? (
                      <p className="settings-muted">{metaBadges.join(" · ")}</p>
                    ) : null}
                    {referencing.length > 0 ? (
                      <p className="settings-muted">
                        {t("settings.credentials.usedByConnectors", { connectors: referencing.join(", ") })}
                      </p>
                    ) : null}
                  </div>
                  <div className="settings-inline-actions">
                    {!profile.hasOauth ? (
                      <Button type="button" variant="secondary" onClick={() => openRotateModal(profile)}>
                        {t("settings.credentials.updateAction")}
                      </Button>
                    ) : null}
                    <Button
                      type="button"
                      variant="outline"
                      className="btn-danger-outline"
                      onClick={() => setDeleteTarget(profile)}
                    >
                      <Trash2 size={14} aria-hidden="true" />
                      {t("common.delete")}
                    </Button>
                  </div>
                </div>
              );
            })}
          </div>
        )}
      </Card>

      {modalOpen ? (
        <div
          className="modal-overlay"
          role="dialog"
          aria-modal="true"
          aria-label={editingExisting ? t("settings.credentials.updateTitle") : t("settings.credentials.addTitle")}
          onClick={(event) => {
            if (event.target === event.currentTarget && !saving) setModalOpen(false);
          }}
        >
          <div className="modal-card connector-modal-card">
            <div className="modal-head">
              <div>
                <strong>
                  {editingExisting ? t("settings.credentials.updateTitle") : t("settings.credentials.addTitle")}
                </strong>
                <p className="settings-muted">{t("settings.credentials.secretWriteOnlyHint")}</p>
              </div>
              <button
                type="button"
                className="modal-close"
                aria-label={t("common.close")}
                disabled={saving}
                onClick={() => setModalOpen(false)}
              >
                <X size={16} aria-hidden="true" />
              </button>
            </div>

            <form className="connector-modal-form" onSubmit={(event) => void handleSave(event)}>
              <div className="modal-body">
              {errorMessage ? <div className="settings-error-banner">{errorMessage}</div> : null}

              <div className="connector-form-grid">
                <label>
                  <span>{t("settings.credentials.profileIdLabel")}</span>
                  <input
                    type="text"
                    value={draft.profile}
                    disabled={editingExisting || saving}
                    placeholder="github-token"
                    onChange={(event) => setDraft((prev) => ({ ...prev, profile: event.target.value }))}
                  />
                </label>
                <label>
                  <span>{t("settings.credentials.kindLabel")}</span>
                  <select
                    value={draft.kind}
                    disabled={saving}
                    onChange={(event) =>
                      setDraft((prev) => ({ ...prev, kind: event.target.value as CredentialFormDraft["kind"] }))
                    }
                  >
                    <option value="bearer_token">bearer_token</option>
                    <option value="api_key">api_key</option>
                    <option value="session_token">session_token</option>
                  </select>
                </label>
              </div>

              <div className="settings-form-row">
                <label>
                  <span>{t("settings.credentials.shapeLabel")}</span>
                  <select
                    value={draft.mode}
                    disabled={saving}
                    onChange={(event) =>
                      setDraft((prev) => ({ ...prev, mode: event.target.value as CredentialDraftMode }))
                    }
                  >
                    <option value="secret">{t("settings.credentials.shapeSecret")}</option>
                    <option value="basic">{t("settings.credentials.shapeBasic")}</option>
                    <option value="fields">{t("settings.credentials.shapeFields")}</option>
                    <option value="headers">{t("settings.credentials.shapeHeaders")}</option>
                  </select>
                </label>
              </div>

              {draft.mode === "secret" ? (
                <div className="settings-form-row">
                  <label>
                    <span>{t("settings.credentials.secretValueLabel")}</span>
                    <input
                      type="password"
                      autoComplete="new-password"
                      value={draft.material}
                      disabled={saving}
                      placeholder={t("settings.credentials.secretValuePlaceholder")}
                      onChange={(event) => setDraft((prev) => ({ ...prev, material: event.target.value }))}
                    />
                  </label>
                </div>
              ) : null}

              {draft.mode === "basic" ? (
                <div className="settings-form-row">
                  <label>
                    <span>{t("settings.credentials.usernameLabel")}</span>
                    <input
                      type="text"
                      value={draft.username}
                      disabled={saving}
                      onChange={(event) => setDraft((prev) => ({ ...prev, username: event.target.value }))}
                    />
                  </label>
                  <label>
                    <span>{t("settings.credentials.passwordLabel")}</span>
                    <input
                      type="password"
                      autoComplete="new-password"
                      value={draft.password}
                      disabled={saving}
                      onChange={(event) => setDraft((prev) => ({ ...prev, password: event.target.value }))}
                    />
                  </label>
                </div>
              ) : null}

              {draft.mode === "fields" ? (
                <div className="settings-section-stack">
                  <span className="settings-muted">{t("settings.credentials.fieldsHint")}</span>
                  {draft.fields.map((row, index) => (
                    <div key={index} className="settings-form-row">
                      <input
                        type="text"
                        placeholder="app_id"
                        value={row.key}
                        disabled={saving}
                        onChange={(event) =>
                          setDraft((prev) => ({ ...prev, fields: updateKvRow(prev.fields, index, { key: event.target.value }) }))
                        }
                      />
                      <input
                        type="password"
                        autoComplete="new-password"
                        placeholder={t("settings.credentials.secretValuePlaceholder")}
                        value={row.value}
                        disabled={saving}
                        onChange={(event) =>
                          setDraft((prev) => ({ ...prev, fields: updateKvRow(prev.fields, index, { value: event.target.value }) }))
                        }
                      />
                      <Button
                        type="button"
                        variant="ghost"
                        disabled={saving}
                        onClick={() =>
                          setDraft((prev) => ({
                            ...prev,
                            fields: prev.fields.length > 1 ? prev.fields.filter((_, idx) => idx !== index) : [{ key: "", value: "" }],
                          }))
                        }
                      >
                        <X size={14} aria-hidden="true" />
                      </Button>
                    </div>
                  ))}
                  <div>
                    <Button
                      type="button"
                      variant="secondary"
                      disabled={saving}
                      onClick={() => setDraft((prev) => ({ ...prev, fields: [...prev.fields, { key: "", value: "" }] }))}
                    >
                      <Plus size={14} aria-hidden="true" />
                      {t("settings.credentials.addField")}
                    </Button>
                  </div>
                </div>
              ) : null}

              {draft.mode === "headers" ? (
                <div className="settings-section-stack">
                  <span className="settings-muted">{t("settings.credentials.headersHint")}</span>
                  {draft.headers.map((row, index) => (
                    <div key={index} className="settings-form-row">
                      <input
                        type="text"
                        placeholder="x-api-key"
                        value={row.key}
                        disabled={saving}
                        onChange={(event) =>
                          setDraft((prev) => ({ ...prev, headers: updateKvRow(prev.headers, index, { key: event.target.value }) }))
                        }
                      />
                      <input
                        type="password"
                        autoComplete="new-password"
                        placeholder={t("settings.credentials.secretValuePlaceholder")}
                        value={row.value}
                        disabled={saving}
                        onChange={(event) =>
                          setDraft((prev) => ({ ...prev, headers: updateKvRow(prev.headers, index, { value: event.target.value }) }))
                        }
                      />
                      <Button
                        type="button"
                        variant="ghost"
                        disabled={saving}
                        onClick={() =>
                          setDraft((prev) => ({
                            ...prev,
                            headers: prev.headers.length > 1 ? prev.headers.filter((_, idx) => idx !== index) : [{ key: "", value: "" }],
                          }))
                        }
                      >
                        <X size={14} aria-hidden="true" />
                      </Button>
                    </div>
                  ))}
                  <div>
                    <Button
                      type="button"
                      variant="secondary"
                      disabled={saving}
                      onClick={() => setDraft((prev) => ({ ...prev, headers: [...prev.headers, { key: "", value: "" }] }))}
                    >
                      <Plus size={14} aria-hidden="true" />
                      {t("settings.credentials.addHeader")}
                    </Button>
                  </div>
                </div>
              ) : null}

              </div>

              <div className="connector-modal-footer">
                <Button type="button" variant="secondary" disabled={saving} onClick={() => setModalOpen(false)}>
                  {t("common.cancel")}
                </Button>
                <Button type="submit" variant="accent" disabled={saving}>
                  {saving ? t("common.saving") : t("common.save")}
                </Button>
              </div>
            </form>
          </div>
        </div>
      ) : null}

      {deleteTarget ? (
        <div
          className="modal-overlay"
          role="dialog"
          aria-modal="true"
          aria-label={t("settings.credentials.deleteTitle")}
          onClick={(event) => {
            if (event.target === event.currentTarget && !saving) setDeleteTarget(null);
          }}
        >
          <div className="modal-card">
            <div className="modal-head">
              <strong>{t("settings.credentials.deleteTitle")}</strong>
              <button
                type="button"
                className="modal-close"
                aria-label={t("common.close")}
                disabled={saving}
                onClick={() => setDeleteTarget(null)}
              >
                <X size={16} aria-hidden="true" />
              </button>
            </div>
            <div className="modal-body settings-section-stack">
              <p>{t("settings.credentials.deleteConfirm", { profile: deleteTarget.profile })}</p>
              {(connectorsByProfile.get(deleteTarget.profile)?.length ?? 0) > 0 ? (
                <div className="settings-error-banner">
                  <ShieldAlert size={14} aria-hidden="true" />{" "}
                  {t("settings.credentials.deleteReferencedWarning", {
                    connectors: (connectorsByProfile.get(deleteTarget.profile) ?? []).join(", "),
                  })}
                </div>
              ) : null}
              <div className="modal-actions">
                <Button type="button" variant="secondary" disabled={saving} onClick={() => setDeleteTarget(null)}>
                  {t("common.cancel")}
                </Button>
                <Button type="button" variant="outline" className="btn-danger-outline" disabled={saving} onClick={() => void confirmDelete()}>
                  {saving ? t("common.deleting") : t("common.delete")}
                </Button>
              </div>
            </div>
          </div>
        </div>
      ) : null}
    </div>
  );
}
