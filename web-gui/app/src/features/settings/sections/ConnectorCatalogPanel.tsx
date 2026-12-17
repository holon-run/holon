import { PackageHttpMapping } from "./PackageHttpMapping";
import { useCallback, useEffect, useMemo, useState } from "react";
import { Package, RefreshCw, Settings2, Trash2, Upload, X } from "lucide-react";
import { useTranslation } from "react-i18next";

import { Badge } from "../../../components/ui/Badge";
import { Button } from "../../../components/ui/Button";
import { Card } from "../../../components/ui/Card";
import { createRuntimeClient } from "../../../runtime/client";
import type {
  ConnectorCatalog,
  ConnectorDefinitionConfig,
  ConnectorPackageImportInput,
  CredentialMutationResult,
  CredentialStoreState,
  InstalledConnectorPackage,
  RuntimeConnection,
  SetCredentialOptions,
} from "../../../runtime/types";
import { isMcpPackageProtocol } from "./connector-package-helpers";
import { ConnectorPackageConfigureModal } from "./ConnectorPackageConfigureModal";
import { ConnectorPackageImportModal } from "./ConnectorPackageImportModal";

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

interface ConnectorCatalogPanelProps {
  connection: RuntimeConnection;
  existingConnectorIds: string[];
  credentialStore: CredentialStoreState;
  onSetCredential: (
    profile: string,
    kind: string,
    material: string,
    options?: SetCredentialOptions,
  ) => Promise<CredentialMutationResult | undefined>;
  onRefreshConnectors: () => Promise<void>;
  onOpenCredentials: () => void;
  onOpenBindings: (connectorId: string) => void;
}

/**
 * Official catalog discovery, exact-version install, installed package list,
 * and instance registration. Every operation is a shared host operation: the
 * panel never fetches the catalog origin directly, never verifies digests
 * locally, and never stores credentials outside the host credential store.
 */
export function ConnectorCatalogPanel({
  connection,
  existingConnectorIds,
  credentialStore,
  onSetCredential,
  onRefreshConnectors,
  onOpenCredentials,
  onOpenBindings,
}: ConnectorCatalogPanelProps) {
  const { t } = useTranslation();
  const client = useMemo(() => createRuntimeClient(connection), [connection]);

  const [catalog, setCatalog] = useState<ConnectorCatalog | null>(null);
  const [catalogLoading, setCatalogLoading] = useState(true);
  const [catalogError, setCatalogError] = useState<string | undefined>();
  const [packages, setPackages] = useState<InstalledConnectorPackage[]>([]);
  const [packagesLoading, setPackagesLoading] = useState(true);
  const [packagesError, setPackagesError] = useState<string | undefined>();
  const [busyKey, setBusyKey] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | undefined>();
  const [statusMessage, setStatusMessage] = useState<string | undefined>();
  const [recentlyConfiguredId, setRecentlyConfiguredId] = useState<string | null>(null);
  const [configureTarget, setConfigureTarget] = useState<InstalledConnectorPackage | null>(null);
  const [savingInstance, setSavingInstance] = useState(false);
  const [uninstallTarget, setUninstallTarget] = useState<InstalledConnectorPackage | null>(null);
  const [uninstallError, setUninstallError] = useState<string | undefined>();
  const [importOpen, setImportOpen] = useState(false);

  const loadPackages = useCallback(async () => {
    setPackagesLoading(true);
    setPackagesError(undefined);
    try {
      setPackages(await client.listConnectorPackages());
    } catch (error) {
      setPackagesError(errorMessage(error));
    } finally {
      setPackagesLoading(false);
    }
  }, [client]);

  const loadCatalog = useCallback(async () => {
    setCatalogLoading(true);
    setCatalogError(undefined);
    try {
      setCatalog(await client.getConnectorCatalog());
    } catch (error) {
      setCatalogError(errorMessage(error));
    } finally {
      setCatalogLoading(false);
    }
  }, [client]);

  useEffect(() => {
    void loadCatalog();
    void loadPackages();
  }, [loadCatalog, loadPackages]);

  const installedKeys = useMemo(
    () => new Set(packages.map((pkg) => `${pkg.source}/${pkg.id}@${pkg.version}`)),
    [packages],
  );

  async function handleInstall(id: string, version: string) {
    setBusyKey(`install:${id}@${version}`);
    setActionError(undefined);
    setRecentlyConfiguredId(null);
    try {
      const result = await client.installConnectorPackage({ id, version });
      setStatusMessage(
        t("settings.connectors.catalog.installResult", {
          id: result.id,
          version: result.version,
          outcome: result.outcome,
        }),
      );
      await loadPackages();
    } catch (error) {
      setActionError(errorMessage(error));
    } finally {
      setBusyKey(null);
    }
  }

  async function handleImport(input: ConnectorPackageImportInput) {
    // A new status message must not keep the stale "Manage bindings"
    // action of a previously registered instance.
    setRecentlyConfiguredId(null);
    const result = await client.importConnectorPackage(input);
    setStatusMessage(
      t("settings.connectors.import.result", {
        id: result.id,
        version: result.version,
        outcome: result.outcome,
      }),
    );
    await loadPackages();
    return result;
  }

  async function handleSaveInstance(connectorId: string, definition: ConnectorDefinitionConfig) {
    setSavingInstance(true);
    try {
      await client.putConnector(connectorId, definition);
      const pkg = configureTarget;
      setConfigureTarget(null);
      setRecentlyConfiguredId(connectorId);
      if (pkg) {
        setStatusMessage(
          t("settings.connectors.package.configured", {
            connectorId,
            id: pkg.id,
            version: pkg.version,
          }),
        );
      }
      await onRefreshConnectors();
    } finally {
      setSavingInstance(false);
    }
  }

  async function handleUninstall() {
    if (!uninstallTarget) return;
    const target = uninstallTarget;
    setBusyKey(`uninstall:${target.source}:${target.id}@${target.version}`);
    setUninstallError(undefined);
    // The registered instance this action pointed to may be gone; never
    // keep a stale "Manage bindings" action on the uninstall message.
    setRecentlyConfiguredId(null);
    try {
      await client.uninstallConnectorPackage(target.source, target.id, target.version);
      setUninstallTarget(null);
      setStatusMessage(
        t("settings.connectors.catalog.uninstalled", {
          id: target.id,
          version: target.version,
        }),
      );
      await loadPackages();
    } catch (error) {
      setUninstallError(errorMessage(error));
    } finally {
      setBusyKey(null);
    }
  }

  return (
    <div className="settings-section-stack">
      <Card className="settings-card">
        <div className="settings-card-head">
          <div>
            <span className="eyebrow">{t("settings.connectors.catalog.eyebrow")}</span>
            <h2>{t("settings.connectors.catalog.heading")}</h2>
          </div>
          <div className="settings-inline-actions">
            <Button
              type="button"
              variant="secondary"
              disabled={catalogLoading}
              onClick={() => void loadCatalog()}
            >
              <RefreshCw size={14} aria-hidden="true" />
              {catalogLoading
                ? t("settings.connectors.catalog.refreshing")
                : t("settings.connectors.catalog.refresh")}
            </Button>
          </div>
        </div>

        <p className="settings-muted">{t("settings.connectors.catalog.description")}</p>
        {catalog?.origin ? (
          <p className="settings-muted">
            {t("settings.connectors.catalog.origin", { origin: catalog.origin })}
          </p>
        ) : null}
        {catalogError ? <div className="settings-error-banner">{catalogError}</div> : null}
        {actionError ? <div className="settings-error-banner">{actionError}</div> : null}
        {statusMessage ? (
          <div
            className="settings-callout"
            style={{ display: "flex", justifyContent: "space-between", alignItems: "center", gap: 12 }}
          >
            <span>{statusMessage}</span>
            {recentlyConfiguredId ? (
              <Button
                type="button"
                variant="secondary"
                onClick={() => {
                  const id = recentlyConfiguredId;
                  setRecentlyConfiguredId(null);
                  onOpenBindings(id);
                }}
              >
                {t("settings.connectors.bindNowAction")}
              </Button>
            ) : null}
          </div>
        ) : null}

        {catalogLoading && !catalog ? (
          <p className="settings-muted">{t("settings.connectors.catalog.loading")}</p>
        ) : null}
        {catalog && catalog.connectors.length === 0 ? (
          <p className="settings-muted">{t("settings.connectors.catalog.empty")}</p>
        ) : null}
        {catalog && catalog.connectors.length > 0 ? (
          <div className="settings-provider-list">
            {catalog.connectors.map((entry) => (
              <div key={entry.id} className="settings-provider-row">
                <div className="settings-provider-meta">
                  <div className="settings-provider-title">
                    <Package size={15} aria-hidden="true" />
                    <strong>{entry.name}</strong>
                    <code>{entry.id}</code>
                    <Badge tone="accent">
                      {t("settings.connectors.catalog.latestBadge", {
                        version: entry.latestVersion,
                      })}
                    </Badge>
                  </div>
                  {entry.summary ? <p className="settings-muted">{entry.summary}</p> : null}
                  {entry.versions.map((version) => {
                    const key = `install:${entry.id}@${version.version}`;
                    const installed = installedKeys.has(`official/${entry.id}@${version.version}`);
                    const isMcp = isMcpPackageProtocol(version.protocol);
                    return (
                      <div key={version.version} className="settings-provider-row">
                        <div className="settings-provider-meta">
                          <div className="settings-provider-title">
                            <Badge tone="neutral">v{version.version}</Badge>
                            <Badge tone="muted">{version.protocol}</Badge>
                            {isMcp && version.transport ? (
                              <Badge tone="muted">{version.transport}</Badge>
                            ) : null}
                            {!isMcp && version.authType ? (
                              <Badge tone="neutral">
                                {t(`settings.connectors.auth.${version.authType}`, {
                                  defaultValue: version.authType,
                                })}
                              </Badge>
                            ) : null}
                            {version.baseUrl ? <code>{version.baseUrl}</code> : null}
                          </div>
                          <PackageHttpMapping auth={version.httpAuth} />
                          {isMcp && version.command ? (
                            <div className="settings-section-stack">
                              <p className="settings-muted">
                                {t("settings.connectors.package.mcpCommandLabel")}:{" "}
                                <code>{version.command}</code>
                              </p>
                              <div className="settings-muted">
                                <span>{t("settings.connectors.package.mcpArgsLabel")}: </span>
                                {version.args && version.args.length > 0 ? (
                                  <ul>
                                    {version.args.map((arg, index) => (
                                      <li key={`${version.version}-arg-${index}`}>
                                        <code>{arg}</code>
                                      </li>
                                    ))}
                                  </ul>
                                ) : (
                                  <span>{t("settings.connectors.package.mcpArgsNone")}</span>
                                )}
                              </div>
                              {version.config && version.config.length > 0 ? (
                                <p className="settings-muted">
                                  {t("settings.connectors.package.mcpConfigLabel")}:{" "}
                                  {version.config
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
                              {version.credentials && version.credentials.length > 0 ? (
                                <p className="settings-muted">
                                  {t("settings.connectors.package.mcpCredentialsLabel")}:{" "}
                                  {version.credentials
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
                              {version.permissions && version.permissions.length > 0 ? (
                                <p className="settings-muted">
                                  {t("settings.connectors.package.mcpPermissionsLabel")}:{" "}
                                  {version.permissions.join(", ")}
                                </p>
                              ) : null}
                              <p className="settings-muted">
                                {t("settings.connectors.package.mcpExecutionWarning")}
                              </p>
                            </div>
                          ) : null}
                          {version.capabilities.length > 0 ? (
                            <p className="settings-muted">{version.capabilities.join(" · ")}</p>
                          ) : null}
                          {version.operations.length > 0 ? (
                            <p className="settings-muted">
                              {version.operations
                                .map(
                                  (operation) =>
                                    `${operation.method} ${operation.path} (${operation.operationId})`,
                                )
                                .join(" · ")}
                            </p>
                          ) : null}
                        </div>
                        <div className="settings-inline-actions">
                          {installed ? (
                            <Badge tone="success">
                              {t("settings.connectors.catalog.installedBadge")}
                            </Badge>
                          ) : (
                            <Button
                              type="button"
                              variant="accent"
                              disabled={busyKey !== null}
                              onClick={() => void handleInstall(entry.id, version.version)}
                            >
                              {busyKey === key
                                ? t("settings.connectors.catalog.installing")
                                : t("settings.connectors.catalog.installAction", {
                                    version: version.version,
                                  })}
                            </Button>
                          )}
                        </div>
                      </div>
                    );
                  })}
                </div>
              </div>
            ))}
          </div>
        ) : null}
      </Card>

      <Card className="settings-card">
        <div className="settings-card-head">
          <div>
            <h2>{t("settings.connectors.catalog.installedHeading")}</h2>
          </div>
          <div className="settings-inline-actions">
            <Button
              type="button"
              variant="secondary"
              disabled={packagesLoading}
              onClick={() => void loadPackages()}
            >
              <RefreshCw size={14} aria-hidden="true" />
              {packagesLoading ? t("common.refreshing") : t("common.refresh")}
            </Button>
            <Button
              type="button"
              variant="secondary"
              disabled={packagesLoading}
              onClick={() => {
                setActionError(undefined);
                setImportOpen(true);
              }}
            >
              <Upload size={14} aria-hidden="true" />
              {t("settings.connectors.import.openAction")}
            </Button>
          </div>
        </div>

        {packagesError ? <div className="settings-error-banner">{packagesError}</div> : null}
        {packagesLoading && packages.length === 0 ? (
          <p className="settings-muted">{t("settings.connectors.catalog.packagesLoading")}</p>
        ) : null}
        {!packagesLoading && packages.length === 0 ? (
          <p className="settings-muted">{t("settings.connectors.catalog.installedEmpty")}</p>
        ) : null}
        {packages.length > 0 ? (
          <div className="settings-provider-list">
            {packages.map((pkg) => {
              const rowKey = `${pkg.source}/${pkg.id}@${pkg.version}`;
              const isMcp = isMcpPackageProtocol(pkg.protocol);
              return (
                <div key={rowKey} className="settings-provider-row">
                  <div className="settings-provider-meta">
                    <div className="settings-provider-title">
                      <Badge tone={pkg.source === "official" ? "accent" : "neutral"}>
                        {t(`settings.connectors.package.source_${pkg.source}`)}
                      </Badge>
                      <code>{pkg.id}</code>
                      <Badge tone="neutral">v{pkg.version}</Badge>
                      {!isMcp && pkg.authType ? (
                        <Badge tone="neutral">
                          {t(`settings.connectors.auth.${pkg.authType}`, {
                            defaultValue: pkg.authType,
                          })}
                        </Badge>
                      ) : null}
                      {isMcp ? <Badge tone="muted">MCP</Badge> : null}
                    </div>
                    {pkg.name || pkg.summary ? (
                      <p className="settings-muted">{[pkg.name, pkg.summary].filter(Boolean).join(" · ")}</p>
                    ) : null}
                    <p className="settings-muted">
                      {pkg.baseUrl ? (
                        <>
                          <code>{pkg.baseUrl}</code> ·{" "}
                        </>
                      ) : null}
                      {t("settings.connectors.catalog.files", { count: pkg.files })}
                    </p>
                    <PackageHttpMapping auth={pkg.httpAuth} />
                    {pkg.mcp ? (
                      <div className="settings-section-stack">
                        <p className="settings-muted">
                          {t("settings.connectors.package.mcpCommandLabel")}:{" "}
                          <code>{pkg.mcp.command}</code>
                        </p>
                        <div className="settings-muted">
                          <span>{t("settings.connectors.package.mcpArgsLabel")}: </span>
                          {pkg.mcp.args.length > 0 ? (
                            <ul>
                              {pkg.mcp.args.map((arg, index) => (
                                <li key={`${rowKey}-arg-${index}`}>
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
                      </div>
                    ) : null}
                    {pkg.lockError ? (
                      <div className="settings-error-banner">
                        {t("settings.connectors.catalog.lockError", { error: pkg.lockError })}
                      </div>
                    ) : null}
                  </div>
                  <div className="settings-inline-actions">
                    <Button
                      type="button"
                      variant="secondary"
                      disabled={Boolean(pkg.lockError) || busyKey !== null}
                      onClick={() => setConfigureTarget(pkg)}
                    >
                      <Settings2 size={14} aria-hidden="true" />
                      {t("settings.connectors.catalog.configureAction")}
                    </Button>
                    <Button
                      type="button"
                      variant="outline"
                      className="btn-danger-outline"
                      disabled={busyKey !== null}
                      onClick={() => {
                        setUninstallError(undefined);
                        setUninstallTarget(pkg);
                      }}
                    >
                      <Trash2 size={14} aria-hidden="true" />
                      {t("settings.connectors.catalog.uninstallAction")}
                    </Button>
                  </div>
                </div>
              );
            })}
          </div>
        ) : null}
      </Card>

      {configureTarget ? (
        <ConnectorPackageConfigureModal
          key={`${configureTarget.source}/${configureTarget.id}@${configureTarget.version}`}
          pkg={configureTarget}
          existingConnectorIds={existingConnectorIds}
          credentialStore={credentialStore}
          saving={savingInstance}
          onSave={handleSaveInstance}
          onCreateCredential={onSetCredential}
          onOpenCredentials={onOpenCredentials}
          onClose={() => setConfigureTarget(null)}
        />
      ) : null}

      {importOpen ? (
        <ConnectorPackageImportModal
          onImport={handleImport}
          onClose={() => setImportOpen(false)}
        />
      ) : null}

      {uninstallTarget ? (
        <div
          className="modal-overlay"
          role="dialog"
          aria-modal="true"
          aria-label={t("settings.connectors.catalog.uninstallTitle")}
          onClick={(event) => {
            if (event.target === event.currentTarget && busyKey === null) {
              setUninstallTarget(null);
            }
          }}
        >
          <div className="modal-card">
            <div className="modal-head">
              <strong>{t("settings.connectors.catalog.uninstallTitle")}</strong>
              <button
                type="button"
                className="modal-close"
                aria-label={t("common.close")}
                disabled={busyKey !== null}
                onClick={() => setUninstallTarget(null)}
              >
                <X size={16} aria-hidden="true" />
              </button>
            </div>
            <div className="modal-body settings-section-stack">
              <p>
                {t("settings.connectors.catalog.uninstallConfirm", {
                  source: uninstallTarget.source,
                  id: uninstallTarget.id,
                  version: uninstallTarget.version,
                })}
              </p>
              {uninstallError ? <div className="settings-error-banner">{uninstallError}</div> : null}
              <div className="modal-actions">
                <Button
                  type="button"
                  variant="secondary"
                  disabled={busyKey !== null}
                  onClick={() => setUninstallTarget(null)}
                >
                  {t("common.cancel")}
                </Button>
                <Button
                  type="button"
                  variant="outline"
                  className="btn-danger-outline"
                  disabled={busyKey !== null}
                  onClick={() => void handleUninstall()}
                >
                  {busyKey?.startsWith("uninstall:")
                    ? t("settings.connectors.catalog.uninstalling")
                    : t("settings.connectors.catalog.uninstallAction")}
                </Button>
              </div>
            </div>
          </div>
        </div>
      ) : null}
    </div>
  );
}
