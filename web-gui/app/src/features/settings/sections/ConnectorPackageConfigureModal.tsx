import { useState, type FormEvent } from "react";
import { PackageHttpMapping } from "./PackageHttpMapping";
import { KeyRound, X } from "lucide-react";
import { useTranslation } from "react-i18next";

import { Badge } from "../../../components/ui/Badge";
import { Button } from "../../../components/ui/Button";
import type {
  ConnectorDefinitionConfig,
  CredentialMutationResult,
  CredentialStoreState,
  InstalledConnectorPackage,
  SetCredentialOptions,
} from "../../../runtime/types";
import {
  buildPackageInstanceDefinition,
  compatibleHttpProfiles,
  packageCredentialFields,
  defaultPackageInstanceId,
  isMcpPackageProtocol,
  isAnonymousPackageAuth,
  isSupportedPackageAuth,
  packageRequiresBearerAuth,
  UNSUPPORTED_PACKAGE_AUTH_ERROR,
} from "./connector-package-helpers";

interface ConnectorPackageConfigureModalProps {
  pkg: InstalledConnectorPackage;
  existingConnectorIds: string[];
  credentialStore: CredentialStoreState;
  saving: boolean;
  onSave: (connectorId: string, definition: ConnectorDefinitionConfig) => Promise<void>;
  onCreateCredential: (
    profile: string,
    kind: string,
    material: string,
    options?: SetCredentialOptions,
  ) => Promise<CredentialMutationResult | undefined>;
  onOpenCredentials: () => void;
  onClose: () => void;
}

/**
 * Register a connector instance for an installed catalog package. This is a
 * separate, explicit step after install and before any agent binding; it
 * never grants tool permissions by itself.
 */
export function ConnectorPackageConfigureModal({
  pkg,
  existingConnectorIds,
  credentialStore,
  saving,
  onSave,
  onCreateCredential,
  onOpenCredentials,
  onClose,
}: ConnectorPackageConfigureModalProps) {
  const { t } = useTranslation();
  const profiles = compatibleHttpProfiles(credentialStore.profiles, pkg.authType, pkg.httpAuth);
  const fields = packageCredentialFields(pkg.authType, pkg.httpAuth);
  const bearer = packageRequiresBearerAuth(pkg.authType);
  const unsupportedAuth = !isSupportedPackageAuth(pkg.authType) ||
    (pkg.authType === "headers" && !fields.length);
  // Transition guard: MCP stdio packages need typed config and launch
  // approval this GUI cannot drive yet; their instances stay CLI-managed.
  const mcpPackage = isMcpPackageProtocol(pkg.protocol);

  const [connectorId, setConnectorId] = useState(() =>
    defaultPackageInstanceId(pkg.id, existingConnectorIds),
  );
  const [description, setDescription] = useState("");
  const [credentialProfile, setCredentialProfile] = useState("");
  const [formError, setFormError] = useState<string | undefined>();

  const [newProfileId, setNewProfileId] = useState(() => `${pkg.id}-${pkg.authType}`);
  const [values, setValues] = useState<Record<string, string>>({});
  const [credentialSaving, setCredentialSaving] = useState(false);
  const [credentialError, setCredentialError] = useState<string | undefined>();
  const [credentialStatus, setCredentialStatus] = useState<string | undefined>();

  const profileOptions = new Set(profiles.map((profile) => profile.profile));
  if (credentialProfile) profileOptions.add(credentialProfile);

  const busy = saving || credentialSaving;

  async function handleCreateCredential() {
    const profile = newProfileId.trim();
    setCredentialError(undefined);
    setCredentialStatus(undefined);
    if (!profile) {
      setCredentialError(t("settings.connectors.package.profileIdRequired"));
      return;
    }
    if (credentialStore.profiles.some((item) => item.profile === profile)) {
      setCredentialError(t("settings.connectors.package.profileExists"));
      return;
    }
    if (!fields.length || fields.some((key) => !Object.hasOwn(values, key) || !values[key]?.trim())) {
      setCredentialError(t(bearer ? "settings.connectors.package.tokenRequired" : "settings.connectors.package.fieldsRequired"));
      return;
    }
    setCredentialSaving(true);
    try {
      const result = bearer
        ? await onCreateCredential(profile, "bearer_token", values.token.trim())
        : await onCreateCredential(profile, "api_key", "", pkg.authType === "basic"
          ? { username: values.username, password: values.password }
          : { fields: Object.fromEntries(fields.map((key) => [key, values[key]])) });
      if (!result) {
        // The runtime store records the failure globally and resolves with
        // undefined; the profile must not be reported as saved and selected.
        setCredentialError(t("settings.connectors.package.profileSaveFailed"));
        return;
      }
      setCredentialProfile(profile);
      setCredentialStatus(t("settings.connectors.package.profileSaved", { profile }));
    } catch {
      setCredentialError(t("settings.connectors.package.profileSaveFailed"));
    } finally {
      setValues({});
      setCredentialSaving(false);
    }
  }

  async function handleSubmit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    setFormError(undefined);
    // Defense in depth: the disabled submit is already guarded; an MCP
    // package never registers through this form.
    if (mcpPackage) {
      setFormError(t("settings.connectors.package.mcpRejection"));
      return;
    }
    // Unsupported auth is rejected here even if the disabled submit button is
    // bypassed; it must never register as an anonymous instance.
    const built = buildPackageInstanceDefinition({
      connectorId,
      pkg,
      credentialProfile: isAnonymousPackageAuth(pkg.authType) ? "" : credentialProfile,
      description,
    });
    if (!built.definition) {
      setFormError(
        built.error === UNSUPPORTED_PACKAGE_AUTH_ERROR
          ? t("settings.connectors.package.unsupportedAuthRejection", { authType: pkg.authType })
          : (built.error ?? t("settings.connectors.package.invalidDefinition")),
      );
      return;
    }
    try {
      await onSave(built.connectorId, built.definition);
    } catch (error) {
      setFormError(error instanceof Error ? error.message : String(error));
    }
  }

  return (
    <div
      className="modal-overlay"
      role="dialog"
      aria-modal="true"
      aria-label={t("settings.connectors.package.configureTitle")}
      onClick={(event) => {
        if (event.target === event.currentTarget && !busy) onClose();
      }}
    >
      <div className="modal-card connector-modal-card">
        <div className="modal-head">
          <div>
            <strong>{t("settings.connectors.package.configureTitle")}</strong>
            <p className="settings-muted">
              {t("settings.connectors.package.configureSubtitle", {
                id: pkg.id,
                version: pkg.version,
              })}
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

        <form className="connector-modal-form" onSubmit={(event) => void handleSubmit(event)}>
          <div className="modal-body">
            {formError ? <div className="settings-error-banner">{formError}</div> : null}

            {unsupportedAuth && !mcpPackage ? (
              <div className="settings-error-banner">
                {t("settings.connectors.package.unsupportedAuthRejection", {
                  authType: pkg.authType,
                })}
              </div>
            ) : null}
            {mcpPackage ? (
              <div className="settings-error-banner">
                {t("settings.connectors.package.mcpRejection")}
              </div>
            ) : null}

            <div className="settings-provider-title">
              <Badge tone={pkg.source === "official" ? "accent" : "neutral"}>
                {t(`settings.connectors.package.source_${pkg.source}`)}
              </Badge>
              <code>
                {pkg.id}@{pkg.version}
              </code>
              {!mcpPackage && pkg.authType ? (
                <Badge tone="neutral">
                  {t(`settings.connectors.auth.${pkg.authType}`, { defaultValue: pkg.authType })}
                </Badge>
              ) : null}
              {mcpPackage ? <Badge tone="muted">MCP</Badge> : null}
            </div>
            <p className="settings-muted">{t("settings.connectors.package.separationHint")}</p>
            {mcpPackage && pkg.mcp ? (
              <div className="settings-callout settings-section-stack">
                <p className="settings-muted">
                  {t("settings.connectors.package.mcpCommandLabel")}:{" "}
                  <code>{pkg.mcp.command}</code>
                </p>
                <div className="settings-muted">
                  <span>{t("settings.connectors.package.mcpArgsLabel")}: </span>
                  {pkg.mcp.args.length > 0 ? (
                    <ul>
                      {pkg.mcp.args.map((arg, index) => (
                        <li key={`configure-mcp-arg-${index}`}>
                          <code>{arg}</code>
                        </li>
                      ))}
                    </ul>
                  ) : (
                    <span>{t("settings.connectors.package.mcpArgsNone")}</span>
                  )}
                </div>
                {pkg.mcp.config.length > 0 ? (
                  <p className="settings-muted">
                    {t("settings.connectors.package.mcpConfigLabel")}:{" "}
                    {pkg.mcp.config
                      .map(
                        (field) =>
                          `${field.name} (${field.type}, ${
                            field.required
                              ? t("settings.connectors.package.mcpRequiredTag")
                              : t("settings.connectors.package.mcpOptionalTag")
                          }) → ${field.env}`,
                      )
                      .join(" · ")}
                  </p>
                ) : null}
                {pkg.mcp.credentials.length > 0 ? (
                  <p className="settings-muted">
                    {t("settings.connectors.package.mcpCredentialsLabel")}:{" "}
                    {pkg.mcp.credentials
                      .map(
                        (slot) =>
                          `${slot.name} (${
                            slot.required
                              ? t("settings.connectors.package.mcpRequiredTag")
                              : t("settings.connectors.package.mcpOptionalTag")
                          }) → ${slot.env}`,
                      )
                      .join(" · ")}
                  </p>
                ) : null}
                {pkg.mcp.permissions.length > 0 ? (
                  <p className="settings-muted">
                    {t("settings.connectors.package.mcpPermissionsLabel")}:{" "}
                    {pkg.mcp.permissions.join(", ")}
                  </p>
                ) : null}
                <p className="settings-muted">
                  {t("settings.connectors.package.mcpExecutionWarning")}
                </p>
              </div>
            ) : null}

            <div className="connector-section-group">
              <div className="connector-form-grid">
                <label>
                  <span>{t("settings.connectors.package.instanceIdLabel")}</span>
                  <input
                    type="text"
                    value={connectorId}
                    disabled={busy}
                    placeholder={pkg.id}
                    onChange={(event) => setConnectorId(event.target.value)}
                  />
                </label>
                <label>
                  <span>{t("settings.connectors.descriptionLabel")}</span>
                  <input
                    type="text"
                    value={description}
                    disabled={busy}
                    placeholder={t("settings.connectors.descriptionPlaceholder")}
                    onChange={(event) => setDescription(event.target.value)}
                  />
                </label>
              </div>
              <p className="settings-muted">{t("settings.connectors.package.instanceIdHint")}</p>
              {pkg.baseUrl ? (
                <p className="settings-muted">
                  <code>{pkg.baseUrl}</code>
                </p>
              ) : null}
              <PackageHttpMapping auth={pkg.httpAuth} />
            </div>

            {isAnonymousPackageAuth(pkg.authType) ? (
              <p className="settings-muted">{t("settings.connectors.package.noCredentialNote")}</p>
            ) : null}

            {!unsupportedAuth && !isAnonymousPackageAuth(pkg.authType) ? (
              <div className="connector-section-group">
                <label>
                  <span>{t("settings.connectors.credentialProfileLabel")}</span>
                  <select
                    value={credentialProfile}
                    disabled={busy}
                    onChange={(event) => setCredentialProfile(event.target.value)}
                  >
                    <option value="">{t("settings.connectors.catalog.selectProfileOption")}</option>
                    {Array.from(profileOptions).map((profile) => (
                      <option key={profile} value={profile}>
                        {profile}
                      </option>
                    ))}
                  </select>
                </label>
                <p className="settings-muted">{t(bearer ? "settings.connectors.package.bearerProfileRequired" : "settings.connectors.package.apiProfileRequired")}</p>

                <div className="settings-callout settings-section-stack">
                  <strong>{t("settings.connectors.package.createProfileHeading")}</strong>
                  {credentialError ? (
                    <div className="settings-error-banner">{credentialError}</div>
                  ) : null}
                  {credentialStatus ? <p className="settings-muted">{credentialStatus}</p> : null}
                  <div className="connector-form-grid">
                    <label>
                      <span>{t("settings.connectors.package.profileIdLabel")}</span>
                      <input
                        type="text"
                        value={newProfileId}
                        disabled={busy}
                        placeholder={`${pkg.id}-${pkg.authType}`}
                        onChange={(event) => setNewProfileId(event.target.value)}
                      />
                    </label>
                    {fields.map((key) => (
                      <label key={key}>
                        <span>{bearer ? t("settings.connectors.package.tokenLabel") : key}</span>
                        <input
                          type="password"
                          autoComplete="off"
                          value={Object.hasOwn(values, key) ? values[key] : ""}
                          disabled={busy}
                          onChange={(event) => setValues({ ...values, [key]: event.target.value })}
                        />
                      </label>
                    ))}
                  </div>
                  <div className="settings-inline-actions">
                    <Button
                      type="button"
                      variant="secondary"
                      disabled={busy}
                      onClick={() => void handleCreateCredential()}
                    >
                      <KeyRound size={14} aria-hidden="true" />
                      {credentialSaving
                        ? t("common.saving")
                        : t("settings.connectors.package.saveProfileAction")}
                    </Button>
                    <Button type="button" variant="ghost" disabled={busy} onClick={onOpenCredentials}>
                      {t("settings.connectors.package.openCredentialsAction")}
                    </Button>
                  </div>
                </div>
              </div>
            ) : null}
          </div>

          <div className="connector-modal-footer">
            <Button type="button" variant="secondary" disabled={busy} onClick={onClose}>
              {t("common.cancel")}
            </Button>
            <Button type="submit" variant="accent" disabled={busy || unsupportedAuth || mcpPackage}>
              {saving ? t("settings.connectors.package.saving") : t("settings.connectors.package.saveAction")}
            </Button>
          </div>
        </form>
      </div>
    </div>
  );
}
