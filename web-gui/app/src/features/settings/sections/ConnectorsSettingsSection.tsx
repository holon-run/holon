import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { ArrowUpCircle, KeyRound, Library, Link2, Pencil, Plug, Plus, RefreshCw, Settings2, ShieldAlert, ShieldCheck, Trash2, X } from "lucide-react";
import { useTranslation } from "react-i18next";

import { Badge } from "../../../components/ui/Badge";
import { Button } from "../../../components/ui/Button";
import { Card } from "../../../components/ui/Card";
import { EmptyState } from "../../../components/ui/EmptyState";
import { createRuntimeClient } from "../../../runtime/client";
import type {
  AgentSummary,
  ConnectorBindingUpsertInput,
  ConnectorCatalog,
  ConnectorDefinitionConfig,
  ConnectorDetail,
  ConnectorSummary,
  CredentialMutationResult,
  CredentialStoreState,
  InstalledConnectorPackage,
  RuntimeConnection,
  SetCredentialOptions,
} from "../../../runtime/types";
import { ConnectorCatalogPanel } from "./ConnectorCatalogPanel";
import { ConnectorCatalogIcon } from "./ConnectorCatalogIcon";
import { ConnectorBindingsModal } from "./ConnectorBindingsModal";
import { ConnectorEditorModal } from "./ConnectorEditorModal";
import { ConnectorPackageConfigureModal } from "./ConnectorPackageConfigureModal";
import { ConnectorPresetPickerModal } from "./ConnectorPresetPickerModal";
import { ConnectorVersionSwitchModal } from "./ConnectorVersionSwitchModal";
import {
  readCachedConnectorCatalog,
  readCachedConnectorDetails,
  readCachedInstalledPackages,
  writeCachedConnectorCatalog,
  writeCachedConnectorDetails,
  writeCachedInstalledPackages,
} from "./connector-catalog-cache";
import {
  draftFromConnectorDefinition,
  emptyConnectorDraft,
  type ConnectorFormDraft,
  type CredentialFormDraft,
} from "./connector-form-helpers";
import { identifyConnectorPreset, type ConnectorPreset } from "./connector-presets";
import {
  localUpgradeTargets,
  packageDefinitionOf,
  upgradeTargets,
} from "./connector-package-helpers";

interface ConnectorsSettingsSectionProps {
  connection: RuntimeConnection;
  agents: AgentSummary[];
  credentialStore: CredentialStoreState;
  connectors: ConnectorSummary[];
  connectorsLoading: boolean;
  connectorsError?: string;
  onRefreshConnectors: () => Promise<void>;
  onSetCredential: (
    profile: string,
    kind: string,
    material: string,
    options?: SetCredentialOptions,
  ) => Promise<CredentialMutationResult | undefined>;
  onRefreshCredentialStore?: () => Promise<void>;
  onOpenCredentials: () => void;
  /** Opens the global Connector Catalog library view when hosted inside SettingsPage. */
  onOpenCatalog?: () => void;
  /** Opens bindings for a connector immediately after jumping from Connector Catalog. */
  initialBindingsConnectorId?: string | null;
  onClearInitialBindingsConnectorId?: () => void;
  /** Optional custom launcher for Add Connector (used by Phase 3 preset picker). */
  renderAddLauncher?: (openEditor: (draft: ConnectorFormDraft, credDraft?: CredentialFormDraft) => void) => React.ReactNode;
}

export function ConnectorsSettingsSection({
  connection,
  agents,
  credentialStore,
  connectors,
  connectorsLoading,
  connectorsError,
  onRefreshConnectors,
  onSetCredential,
  onRefreshCredentialStore,
  onOpenCredentials,
  onOpenCatalog,
  initialBindingsConnectorId,
  onClearInitialBindingsConnectorId,
  renderAddLauncher,
}: ConnectorsSettingsSectionProps) {
  const { t } = useTranslation();
  const client = useMemo(() => createRuntimeClient(connection), [connection]);

  const [busyId, setBusyId] = useState<string | null>(null);
  const [syncingAll, setSyncingAll] = useState(false);
  const [actionError, setActionError] = useState<string | undefined>();
  const [statusMessage, setStatusMessage] = useState<string | undefined>();
  const [recentlySavedId, setRecentlySavedId] = useState<string | null>(null);

  const [presetPickerOpen, setPresetPickerOpen] = useState(false);
  const [editorOpen, setEditorOpen] = useState(false);
  const [editorMode, setEditorMode] = useState<"create" | "edit">("create");
  const [editorPreset, setEditorPreset] = useState<ConnectorPreset | undefined>();
  const [editorDraft, setEditorDraft] = useState<ConnectorFormDraft>(() => emptyConnectorDraft());
  const [editorCredDraft, setEditorCredDraft] = useState<CredentialFormDraft | undefined>();
  const [editorSaving, setEditorSaving] = useState(false);
  const [detailsById, setDetailsById] = useState<Record<string, ConnectorDetail>>(
    () => readCachedConnectorDetails(connection.baseUrl) ?? {},
  );

  const [bindingsOpen, setBindingsOpen] = useState(false);
  const [bindingsDetail, setBindingsDetail] = useState<ConnectorDetail | null>(null);
  const [bindingsSaving, setBindingsSaving] = useState(false);

  const [deleteTarget, setDeleteTarget] = useState<ConnectorSummary | null>(null);
  const [catalogOpen, setCatalogOpen] = useState(false);
  const catalogSectionRef = useRef<HTMLDivElement>(null);
  const [versionTarget, setVersionTarget] = useState<{
    connectorId: string;
    targetVersion?: string;
  } | null>(null);
  const [cachedCatalog, setCachedCatalog] = useState<ConnectorCatalog | null>(
    () => readCachedConnectorCatalog(connection.baseUrl)?.catalog ?? null,
  );
  const [cachedPackages, setCachedPackages] = useState<InstalledConnectorPackage[]>(
    () => readCachedInstalledPackages(connection.baseUrl) ?? [],
  );
  const [checkingUpdates, setCheckingUpdates] = useState(false);
  const [mcpConfigureTarget, setMcpConfigureTarget] = useState<{
    pkg: InstalledConnectorPackage;
    existingInstance: {
      connectorId: string;
      description?: string | null;
      credentialProfile?: string | null;
      config?: Record<string, string>;
    };
  } | null>(null);

  const configuredProfiles = useMemo(
    () => new Set(credentialStore.profiles.filter((p) => p.configured).map((p) => p.profile)),
    [credentialStore.profiles],
  );

  const hasPackageConnectors = useMemo(
    () =>
      connectors.some(
        (connector) =>
          connector.transport === "package"
          || Boolean(packageDefinitionOf(detailsById[connector.connectorId]?.definition)),
      ),
    [connectors, detailsById],
  );

  const catalogById = useMemo(
    () => new Map((cachedCatalog?.connectors ?? []).map((entry) => [entry.id, entry])),
    [cachedCatalog],
  );

  const computeUpgradeVersion = useCallback(
    (
      pkg: ReturnType<typeof packageDefinitionOf>,
      catalogMap: ReadonlyMap<string, ConnectorCatalog["connectors"][number]>,
      installedList: readonly InstalledConnectorPackage[],
    ): string | undefined => {
      if (!pkg) return undefined;
      const targets =
        pkg.source === "custom"
          ? localUpgradeTargets(pkg, installedList)
          : upgradeTargets(pkg.version, catalogMap.get(pkg.id));
      return targets[0]?.version;
    },
    [],
  );

  async function handleCheckUpdates() {
    setCheckingUpdates(true);
    setActionError(undefined);
    try {
      const [freshCatalog, freshPackages] = await Promise.all([
        client.getConnectorCatalog(),
        client.listConnectorPackages(),
      ]);
      writeCachedConnectorCatalog(connection.baseUrl, freshCatalog);
      writeCachedInstalledPackages(connection.baseUrl, freshPackages);
      setCachedCatalog(freshCatalog);
      setCachedPackages(freshPackages);
      const nextCatalogById = new Map(freshCatalog.connectors.map((entry) => [entry.id, entry]));
      let updatableCount = 0;
      for (const connector of connectors) {
        const pkg = packageDefinitionOf(detailsById[connector.connectorId]?.definition);
        if (computeUpgradeVersion(pkg, nextCatalogById, freshPackages)) {
          updatableCount += 1;
        }
      }
      setStatusMessage(
        updatableCount > 0
          ? t("settings.connectors.catalog.updatesFound", { count: updatableCount })
          : t("settings.connectors.catalog.updatesUpToDate"),
      );
    } catch (error) {
      setActionError(error instanceof Error ? error.message : String(error));
    } finally {
      setCheckingUpdates(false);
    }
  }

  useEffect(() => {
    void onRefreshConnectors();
  }, [onRefreshConnectors]);

  useEffect(() => {
    if (connectors.length === 0) {
      setDetailsById({});
      writeCachedConnectorDetails(connection.baseUrl, {});
      return;
    }
    let cancelled = false;
    void Promise.all(
      connectors.map(async (item) => {
        try {
          const detail = await client.getConnector(item.connectorId);
          return [item.connectorId, detail] as const;
        } catch {
          return null;
        }
      }),
    ).then((entries) => {
      if (cancelled) return;
      const next: Record<string, ConnectorDetail> = {};
      for (const entry of entries) {
        if (entry) next[entry[0]] = entry[1];
      }
      setDetailsById(next);
      writeCachedConnectorDetails(connection.baseUrl, next);
    });
    return () => {
      cancelled = true;
    };
  }, [client, connection.baseUrl, connectors]);

  const openCreateEditor = useCallback(
    (draft?: ConnectorFormDraft, credDraft?: CredentialFormDraft, preset?: ConnectorPreset) => {
      setEditorMode("create");
      setEditorPreset(preset);
      setEditorDraft(draft ?? emptyConnectorDraft());
      setEditorCredDraft(credDraft);
      setEditorOpen(true);
    },
    [],
  );

  async function openEditEditor(connectorId: string) {
    setBusyId(connectorId);
    setActionError(undefined);
    try {
      const detail = await client.getConnector(connectorId);
      setDetailsById((prev) => ({ ...prev, [connectorId]: detail }));
      setEditorMode("edit");
      setEditorPreset(undefined);
      setEditorDraft(draftFromConnectorDefinition(connectorId, detail.definition));
      setEditorCredDraft(undefined);
      setEditorOpen(true);
    } catch (error) {
      setActionError(error instanceof Error ? error.message : String(error));
    } finally {
      setBusyId(null);
    }
  }

  const openBindings = useCallback(async (connectorId: string) => {
    setBusyId(connectorId);
    setActionError(undefined);
    try {
      const detail = await client.getConnector(connectorId);
      setBindingsDetail(detail);
      setBindingsOpen(true);
    } catch (error) {
      setActionError(error instanceof Error ? error.message : String(error));
    } finally {
      setBusyId(null);
    }
  }, [client]);

  useEffect(() => {
    if (!initialBindingsConnectorId) return;
    const connectorId = initialBindingsConnectorId;
    onClearInitialBindingsConnectorId?.();
    void openBindings(connectorId);
  }, [initialBindingsConnectorId, onClearInitialBindingsConnectorId, openBindings]);

  useEffect(() => {
    if (!catalogOpen || onOpenCatalog) return;
    requestAnimationFrame(() => {
      catalogSectionRef.current?.scrollIntoView({ behavior: "smooth", block: "start" });
    });
  }, [catalogOpen, onOpenCatalog]);

  function handleOpenCatalogTrigger() {
    if (onOpenCatalog) {
      onOpenCatalog();
      return;
    }
    setCatalogOpen((open) => !open);
  }

  async function handleSaveConnector(connectorId: string, definition: ConnectorDefinitionConfig) {
    setEditorSaving(true);
    setActionError(undefined);
    try {
      await client.putConnector(connectorId, definition);
      setEditorOpen(false);
      setRecentlySavedId(connectorId);
      setStatusMessage(t("settings.connectors.saved", { connectorId }));
      await onRefreshConnectors();
    } finally {
      setEditorSaving(false);
    }
  }

  async function handleToggleEnabled(connector: ConnectorSummary) {
    setBusyId(connector.connectorId);
    setActionError(undefined);
    try {
      await client.setConnectorEnabled(connector.connectorId, !connector.enabled);
      await onRefreshConnectors();
    } catch (error) {
      setActionError(error instanceof Error ? error.message : String(error));
    } finally {
      setBusyId(null);
    }
  }

  async function handleSetLaunchApproval(connector: ConnectorSummary, allowLaunch: boolean) {
    setBusyId(connector.connectorId);
    setActionError(undefined);
    try {
      await client.setConnectorLaunchApproval(connector.connectorId, allowLaunch);
      setStatusMessage(
        t(
          allowLaunch
            ? "settings.connectors.package.launchApprovedStatus"
            : "settings.connectors.package.launchRevokedStatus",
          { connectorId: connector.connectorId },
        ),
      );
      await onRefreshConnectors();
    } catch (error) {
      setActionError(error instanceof Error ? error.message : String(error));
    } finally {
      setBusyId(null);
    }
  }

  async function openMcpConfigure(connectorId: string) {
    setBusyId(connectorId);
    setActionError(undefined);
    try {
      const detail = await client.getConnector(connectorId);
      setDetailsById((prev) => ({ ...prev, [connectorId]: detail }));
      const ref = packageDefinitionOf(detail.definition);
      if (!ref || detail.definition.transport !== "package") {
        throw new Error(t("settings.connectors.version.notPackageInstance"));
      }
      const installed = await client.listConnectorPackages();
      const pkg = installed.find(
        (item) =>
          item.source === ref.source && item.id === ref.id && item.version === ref.version,
      );
      if (!pkg || pkg.lockError || !pkg.mcp) {
        throw new Error(
          pkg?.lockError ?? t("settings.connectors.package.mcpMetadataMissing"),
        );
      }
      setMcpConfigureTarget({
        pkg,
        existingInstance: {
          connectorId,
          description: detail.definition.description ?? null,
          credentialProfile: detail.definition.credential_profile ?? null,
          config: detail.definition.config ?? {},
        },
      });
    } catch (error) {
      setActionError(error instanceof Error ? error.message : String(error));
    } finally {
      setBusyId(null);
    }
  }

  async function handleSaveMcpPackageConfig(
    connectorId: string,
    definition: ConnectorDefinitionConfig,
  ) {
    setEditorSaving(true);
    setActionError(undefined);
    try {
      await client.putConnector(connectorId, definition);
      setMcpConfigureTarget(null);
      setRecentlySavedId(connectorId);
      setStatusMessage(t("settings.connectors.saved", { connectorId }));
      await onRefreshConnectors();
    } finally {
      setEditorSaving(false);
    }
  }

  async function handleSync(connectorId?: string) {
    setActionError(undefined);
    setStatusMessage(undefined);
    if (connectorId) setBusyId(connectorId);
    else setSyncingAll(true);
    try {
      const rows = await client.syncConnectors(connectorId);
      const okCount = rows.filter((r) => r.synced).length;
      const failedRows = rows.filter((r) => !r.synced);
      const failedCount = failedRows.length;
      const skippedCount = rows.reduce(
        (acc, row) => acc + Object.keys(row.skippedOperations ?? {}).length,
        0,
      );
      if (failedCount > 0) {
        const details = failedRows
          .map(
            (row) =>
              `${row.connectorId}: ${row.error?.message ?? t("settings.connectors.syncFailedFallback")}`,
          )
          .join("; ");
        setActionError(t("settings.connectors.syncFailedDetail", { details }));
      }
      if (okCount > 0 || failedCount === 0) {
        setStatusMessage(
          t("settings.connectors.syncResult", {
            ok: okCount,
            failed: failedCount,
            skipped: skippedCount,
          }),
        );
        await onRefreshConnectors();
      }
    } catch (error) {
      setActionError(error instanceof Error ? error.message : String(error));
    } finally {
      setBusyId(null);
      setSyncingAll(false);
    }
  }

  async function handleConfirmDelete() {
    if (!deleteTarget) return;
    setBusyId(deleteTarget.connectorId);
    setActionError(undefined);
    try {
      const result = await client.deleteConnector(deleteTarget.connectorId);
      setStatusMessage(
        t("settings.connectors.deleted", {
          connectorId: result.connectorId,
          removedBindings: result.removedBindings,
        }),
      );
      setDeleteTarget(null);
      await onRefreshConnectors();
    } catch (error) {
      setActionError(error instanceof Error ? error.message : String(error));
    } finally {
      setBusyId(null);
    }
  }

  async function handleUpsertBinding(
    agentId: string,
    connectorId: string,
    input: ConnectorBindingUpsertInput,
  ) {
    setBindingsSaving(true);
    try {
      await client.upsertAgentConnectorBinding(agentId, connectorId, input);
      const refreshed = await client.getConnector(connectorId);
      setBindingsDetail(refreshed);
      await onRefreshConnectors();
    } finally {
      setBindingsSaving(false);
    }
  }

  async function handleRemoveBinding(agentId: string, connectorId: string) {
    setBindingsSaving(true);
    try {
      await client.removeAgentConnectorBinding(agentId, connectorId);
      const refreshed = await client.getConnector(connectorId);
      setBindingsDetail(refreshed);
      await onRefreshConnectors();
    } finally {
      setBindingsSaving(false);
    }
  }

  return (
    <div className="settings-section-stack">
      <Card className="settings-card settings-primary-card">
        <div className="settings-card-head">
          <div>
            <span className="eyebrow">{t("settings.tabConnectors")}</span>
            <h2>{t("settings.connectors.heading")}</h2>
          </div>
          <div className="settings-inline-actions">
            <Button type="button" variant="ghost" onClick={onOpenCredentials}>
              <KeyRound size={14} aria-hidden="true" />
              {t("settings.tabCredentials")}
            </Button>
            <Button
              type="button"
              variant={!onOpenCatalog && catalogOpen ? "accent" : "secondary"}
              aria-expanded={onOpenCatalog ? undefined : catalogOpen}
              onClick={handleOpenCatalogTrigger}
            >
              <Library size={14} aria-hidden="true" />
              {t("settings.connectors.catalog.toggle")}
            </Button>
            {hasPackageConnectors ? (
              <Button
                type="button"
                variant="secondary"
                disabled={checkingUpdates}
                onClick={() => void handleCheckUpdates()}
              >
                <ArrowUpCircle size={14} aria-hidden="true" />
                {checkingUpdates
                  ? t("settings.connectors.catalog.checkingUpdates")
                  : t("settings.connectors.catalog.checkUpdatesAction")}
              </Button>
            ) : null}
            <Button
              type="button"
              variant="secondary"
              disabled={syncingAll || connectors.length === 0}
              onClick={() => void handleSync()}
            >
              <RefreshCw size={14} aria-hidden="true" />
              {syncingAll ? t("settings.connectors.syncing") : t("settings.connectors.syncAll")}
            </Button>
            {renderAddLauncher ? (
              renderAddLauncher(openCreateEditor)
            ) : (
              <Button type="button" variant="accent" className="bg-accent" onClick={() => setPresetPickerOpen(true)}>
                <Plus size={14} aria-hidden="true" />
                {t("settings.connectors.addAction")}
              </Button>
            )}
          </div>
        </div>

        <p className="settings-muted">{t("settings.connectors.description")}</p>

        {connectorsError ? <div className="settings-error-banner">{connectorsError}</div> : null}
        {actionError ? <div className="settings-error-banner">{actionError}</div> : null}
        {statusMessage ? (
          <div className="settings-callout" style={{ display: "flex", justifyContent: "space-between", alignItems: "center", gap: 12 }}>
            <span>{statusMessage}</span>
            {recentlySavedId ? (
              <Button
                type="button"
                variant="secondary"
                onClick={() => {
                  const id = recentlySavedId;
                  setRecentlySavedId(null);
                  void openBindings(id);
                }}
              >
                <Link2 size={14} aria-hidden="true" />
                {t("settings.connectors.bindNowAction")}
              </Button>
            ) : null}
          </div>
        ) : null}

        {connectorsLoading && connectors.length === 0 ? (
          <p className="settings-muted">{t("common.loading")}</p>
        ) : connectors.length === 0 ? (
          <EmptyState
            title={t("settings.connectors.emptyTitle")}
            description={t("settings.connectors.emptyDescription")}
            action={
              renderAddLauncher ? (
                renderAddLauncher(openCreateEditor)
              ) : (
                <div className="settings-inline-actions">
                  {onOpenCatalog ? (
                    <Button type="button" variant="secondary" onClick={onOpenCatalog}>
                      <Library size={14} aria-hidden="true" />
                      {t("settings.connectors.catalog.openLibraryAction")}
                    </Button>
                  ) : null}
                  <Button type="button" variant="accent" onClick={() => setPresetPickerOpen(true)}>
                    {t("settings.connectors.addAction")}
                  </Button>
                </div>
              )
            }
          />
        ) : (
          <div className="settings-provider-list">
            {connectors.map((connector) => {
              const isBusy = busyId === connector.connectorId;
              const detail = detailsById[connector.connectorId];
              const matchedPreset = identifyConnectorPreset(connector, detail);
              const bindings = detail?.bindings ?? [];
              const packageDetail = packageDefinitionOf(detail?.definition);
              const catalogEntry = catalogById.get(packageDetail?.id ?? connector.connectorId);
              const isPackageBacked = connector.transport === "package" || Boolean(packageDetail);
              const latestUpgradeVersion = computeUpgradeVersion(
                packageDetail,
                catalogById,
                cachedPackages,
              );
              const missingCredential = Boolean(
                connector.credentialProfile && !configuredProfiles.has(connector.credentialProfile),
              );
              const isMcpLike =
                connector.transport === "stdio"
                || connector.transport === "streamable_http"
                || typeof connector.allowLaunch === "boolean";
              const launchPreviewContent = detail?.launchPreview ? (
                <>
                  <p className="settings-muted">
                    {t("settings.connectors.package.mcpCommandLabel")}:{" "}
                    <code>{detail.launchPreview.command}</code>
                  </p>
                  <div className="settings-muted connector-audit-args">
                    <span>{t("settings.connectors.package.mcpArgsLabel")}: </span>
                    {detail.launchPreview.args.length > 0 ? (
                      <ul className="connector-audit-arg-list">
                        {detail.launchPreview.args.map((arg, index) => (
                          <li key={`${connector.connectorId}-arg-${index}`}>
                            <code>{arg}</code>
                          </li>
                        ))}
                      </ul>
                    ) : (
                      <span>{t("settings.connectors.package.mcpArgsNone")}</span>
                    )}
                  </div>
                  {detail.launchPreview.configMappings.length > 0 ? (
                    <p className="settings-muted">
                      {t("settings.connectors.package.mcpConfigLabel")}:{" "}
                      {detail.launchPreview.configMappings
                        .map(
                          (item) =>
                            `${item.name} (${item.type}, ${
                              item.required
                                ? t("settings.connectors.package.mcpRequiredTag")
                                : t("settings.connectors.package.mcpOptionalTag")
                            }) → ${item.env} = ${
                              item.configured && item.effectiveValue !== null && item.effectiveValue !== undefined
                                ? item.effectiveValue
                                : t("settings.connectors.package.mcpUnsetValue")
                            }`,
                        )
                        .join(" · ")}
                    </p>
                  ) : null}
                  {detail.launchPreview.credentialMappings.length > 0 ? (
                    <p className="settings-muted">
                      {t("settings.connectors.package.mcpCredentialsLabel")}:{" "}
                      {detail.launchPreview.credentialMappings
                        .map(
                          (item) =>
                            `${item.name} (${
                              item.required
                                ? t("settings.connectors.package.mcpRequiredTag")
                                : t("settings.connectors.package.mcpOptionalTag")
                            }) → ${item.env} (${
                              item.credentialProfile
                                ? item.credentialProfile
                                : t("settings.connectors.package.mcpUnsetValue")
                            })`,
                        )
                        .join(" · ")}
                    </p>
                  ) : null}
                  {detail.launchPreview.permissions.length > 0 ? (
                    <p className="settings-muted">
                      {t("settings.connectors.package.mcpPermissionsLabel")}:{" "}
                      {detail.launchPreview.permissions.join(", ")}
                    </p>
                  ) : null}
                  <p className="settings-muted">{detail.launchPreview.executionWarning}</p>
                </>
              ) : null;
              return (
                <article key={connector.connectorId} className="settings-provider-row connector-instance-card">
                  <div className="connector-instance-body">
                    <div className="connector-card-head">
                      <ConnectorCatalogIcon
                        client={client}
                        connectorId={packageDetail?.id ?? connector.connectorId}
                        hasIcon={Boolean(catalogEntry?.iconUrl)}
                        isMcpStdio={isMcpLike}
                        size={16}
                      />
                      <div className="connector-card-title-group">
                        <div className="connector-card-title-row">
                          <strong className="connector-instance-id">{connector.connectorId}</strong>
                          {matchedPreset ? (
                            <Badge tone="accent">{t(matchedPreset.titleKey)}</Badge>
                          ) : null}
                          <Badge tone="neutral">
                            {t(`settings.connectors.transport.${connector.transport}`, {
                              defaultValue: connector.transport,
                            })}
                          </Badge>
                          {packageDetail ? (
                            <Badge tone="accent">
                              {t("settings.connectors.package.badge", {
                                id: packageDetail.id,
                                version: packageDetail.version,
                              })}
                            </Badge>
                          ) : null}
                          <Badge tone={connector.enabled ? "success" : "warning"}>
                            {connector.enabled ? t("common.enabled") : t("common.disabled")}
                          </Badge>
                          {typeof connector.allowLaunch === "boolean" ? (
                            <Badge tone={connector.allowLaunch ? "success" : "warning"}>
                              {connector.allowLaunch
                                ? t("settings.connectors.package.launchApprovedBadge")
                                : t("settings.connectors.package.launchUnapprovedBadge")}
                            </Badge>
                          ) : null}
                          {connector.credentialProfile ? (
                            <Badge tone={missingCredential ? "danger" : "success"}>
                              {missingCredential ? <ShieldAlert size={12} aria-hidden="true" /> : <KeyRound size={12} aria-hidden="true" />}
                              {missingCredential
                                ? t("settings.connectors.missingCredentialBadge", {
                                    profile: connector.credentialProfile,
                                  })
                                : t("settings.connectors.readyCredentialBadge", {
                                    profile: connector.credentialProfile,
                                  })}
                            </Badge>
                          ) : null}
                        </div>
                        <p className="connector-card-subtitle-row">
                          {connector.description ? (
                            <>
                              <span>{connector.description}</span>
                              <span aria-hidden="true">·</span>
                            </>
                          ) : null}
                          <span>
                            {connector.hasCachedCatalog
                              ? t("settings.connectors.catalogCounts", {
                                  tools: connector.cachedToolCount,
                                  events: connector.cachedEventCount,
                                })
                              : t("settings.connectors.notSyncedYet")}
                          </span>
                          <span aria-hidden="true">·</span>
                          <span>{t("settings.connectors.bindingCount", { count: connector.bindingCount })}</span>
                        </p>
                      </div>
                    </div>

                    {detail?.launchPreview ? (
                      connector.allowLaunch === true ? (
                        <details className="connector-disclosure">
                          <summary>
                            <span>
                              {t("settings.connectors.package.launchPreviewSummary", {
                                command: detail.launchPreview.command,
                              })}
                            </span>
                            <span className="connector-disclosure-link">
                              {t("settings.connectors.package.launchPreviewToggle")}
                            </span>
                          </summary>
                          <div className="connector-disclosure-body">{launchPreviewContent}</div>
                        </details>
                      ) : (
                        <div className="connector-audit-box is-pending-approval">{launchPreviewContent}</div>
                      )
                    ) : null}
                    {detail?.launchPreviewError ? (
                      <div className="settings-error-banner">{detail.launchPreviewError}</div>
                    ) : null}
                    {bindings.length > 0 ? (
                      <div className="connector-bound-chips">
                        <span className="settings-muted">{t("settings.connectors.boundAgentsLabel")}</span>
                        {bindings.map((binding) => (
                          <button
                            key={binding.agentId}
                            type="button"
                            className="connector-bound-chip"
                            onClick={() => void openBindings(connector.connectorId)}
                          >
                            <code>{binding.agentId === "*" ? "* (all)" : binding.agentId}</code>
                            <span>
                              {binding.tools.includes("*")
                                ? "all tools"
                                : `${binding.tools.length} tool(s)`}
                              {binding.events.length > 0 ? `, ${binding.events.length} event(s)` : ""}
                            </span>
                          </button>
                        ))}
                      </div>
                    ) : null}
                  </div>

                  <div className="connector-instance-footer">
                    <div className="settings-inline-actions">
                      {isPackageBacked && typeof connector.allowLaunch === "boolean" ? (
                        <Button
                          type="button"
                          size="sm"
                          variant={connector.allowLaunch ? "secondary" : "accent"}
                          disabled={isBusy || (!connector.allowLaunch && Boolean(detail?.launchPreviewError))}
                          onClick={() => void handleSetLaunchApproval(connector, !connector.allowLaunch)}
                        >
                          <ShieldCheck size={14} aria-hidden="true" />
                          {connector.allowLaunch
                            ? t("settings.connectors.package.revokeLaunchAction")
                            : t("settings.connectors.package.approveLaunchAction")}
                        </Button>
                      ) : null}
                      <Button
                        type="button"
                        size="sm"
                        variant="secondary"
                        disabled={isBusy}
                        onClick={() => void handleToggleEnabled(connector)}
                      >
                        {connector.enabled ? t("common.disable") : t("common.enable")}
                      </Button>
                      <Button
                        type="button"
                        size="sm"
                        variant="secondary"
                        disabled={isBusy || !connector.enabled || connector.allowLaunch === false}
                        onClick={() => void handleSync(connector.connectorId)}
                      >
                        <RefreshCw size={14} aria-hidden="true" />
                        {t("settings.connectors.syncAction")}
                      </Button>
                      <Button
                        type="button"
                        size="sm"
                        variant="secondary"
                        disabled={isBusy}
                        onClick={() => void openBindings(connector.connectorId)}
                      >
                        <Link2 size={14} aria-hidden="true" />
                        {t("settings.connectors.bindingsAction")}
                      </Button>
                      {isPackageBacked && typeof connector.allowLaunch === "boolean" ? (
                        <Button
                          type="button"
                          size="sm"
                          variant="secondary"
                          disabled={isBusy || Boolean(detail?.launchPreviewError)}
                          onClick={() => void openMcpConfigure(connector.connectorId)}
                        >
                          <Settings2 size={14} aria-hidden="true" />
                          {t("settings.connectors.package.configureMcpAction")}
                        </Button>
                      ) : null}
                      {isPackageBacked && latestUpgradeVersion ? (
                        <Button
                          type="button"
                          size="sm"
                          variant="accent"
                          disabled={isBusy}
                          onClick={() =>
                            setVersionTarget({
                              connectorId: connector.connectorId,
                              targetVersion: latestUpgradeVersion,
                            })
                          }
                        >
                          <ArrowUpCircle size={14} aria-hidden="true" />
                          {t("settings.connectors.catalog.upgradeAvailableBadge", {
                            version: latestUpgradeVersion,
                          })}
                        </Button>
                      ) : null}
                      {isPackageBacked ? (
                        <Button
                          type="button"
                          size="sm"
                          variant="secondary"
                          disabled={isBusy}
                          onClick={() => setVersionTarget({ connectorId: connector.connectorId })}
                        >
                          <Library size={14} aria-hidden="true" />
                          {t("settings.connectors.package.versionsAction")}
                        </Button>
                      ) : (
                        <Button
                          type="button"
                          size="sm"
                          variant="secondary"
                          disabled={isBusy}
                          onClick={() => void openEditEditor(connector.connectorId)}
                        >
                          <Pencil size={14} aria-hidden="true" />
                          {t("common.edit")}
                        </Button>
                      )}
                    </div>
                    <Button
                      type="button"
                      size="sm"
                      variant="outline"
                      className="btn-danger-outline"
                      disabled={isBusy}
                      onClick={() => setDeleteTarget(connector)}
                    >
                      <Trash2 size={14} aria-hidden="true" />
                      {t("common.delete")}
                    </Button>
                  </div>
                </article>
              );
            })}
          </div>
        )}
      </Card>

      {!onOpenCatalog && catalogOpen ? (
        <div ref={catalogSectionRef}>
          <ConnectorCatalogPanel
            connection={connection}
            existingConnectorIds={connectors.map((connector) => connector.connectorId)}
            credentialStore={credentialStore}
            onSetCredential={onSetCredential}
            onRefreshCredentialStore={onRefreshCredentialStore}
            onRefreshConnectors={onRefreshConnectors}
            onOpenCredentials={onOpenCredentials}
            onOpenBindings={(connectorId) => void openBindings(connectorId)}
          />
        </div>
      ) : null}

      {versionTarget ? (
        <ConnectorVersionSwitchModal
          key={`${versionTarget.connectorId}:${versionTarget.targetVersion ?? ""}`}
          connectorId={versionTarget.connectorId}
          initialTargetVersion={versionTarget.targetVersion}
          connection={connection}
          credentialStore={credentialStore}
          onCommitted={onRefreshConnectors}
          onClose={() => setVersionTarget(null)}
        />
      ) : null}

      {mcpConfigureTarget ? (
        <ConnectorPackageConfigureModal
          key={`edit-mcp-${mcpConfigureTarget.existingInstance.connectorId}`}
          connection={connection}
          pkg={mcpConfigureTarget.pkg}
          existingConnectorIds={connectors.map((connector) => connector.connectorId)}
          existingInstance={mcpConfigureTarget.existingInstance}
          credentialStore={credentialStore}
          saving={editorSaving}
          onSave={handleSaveMcpPackageConfig}
          onCreateCredential={onSetCredential}
          onRefreshCredentials={onRefreshCredentialStore}
          onOpenCredentials={onOpenCredentials}
          onClose={() => setMcpConfigureTarget(null)}
        />
      ) : null}

      <ConnectorPresetPickerModal
        open={presetPickerOpen}
        existingConnectorIds={connectors.map((connector) => connector.connectorId)}
        onSelect={(draft, credentialDraft, preset) => {
          setPresetPickerOpen(false);
          openCreateEditor(draft, credentialDraft, preset);
        }}
        onOpenCatalog={() => {
          setPresetPickerOpen(false);
          if (onOpenCatalog) {
            onOpenCatalog();
          } else {
            setCatalogOpen(true);
          }
        }}
        onClose={() => setPresetPickerOpen(false)}
      />

      <ConnectorEditorModal
        open={editorOpen}
        mode={editorMode}
        preset={editorPreset}
        initialDraft={editorDraft}
        initialCredentialDraft={editorCredDraft}
        credentialProfiles={credentialStore.profiles}
        saving={editorSaving}
        onSave={handleSaveConnector}
        onCreateCredential={onSetCredential}
        onClose={() => setEditorOpen(false)}
      />

      <ConnectorBindingsModal
        open={bindingsOpen}
        detail={bindingsDetail}
        agents={agents}
        saving={bindingsSaving}
        onUpsertBinding={handleUpsertBinding}
        onRemoveBinding={handleRemoveBinding}
        onClose={() => setBindingsOpen(false)}
      />

      {deleteTarget ? (
        <div
          className="modal-overlay"
          role="dialog"
          aria-modal="true"
          aria-label={t("settings.connectors.deleteTitle")}
          onClick={(event) => {
            if (event.target === event.currentTarget && !busyId) setDeleteTarget(null);
          }}
        >
          <div className="modal-card">
            <div className="modal-head">
              <strong>{t("settings.connectors.deleteTitle")}</strong>
              <button
                type="button"
                className="modal-close"
                aria-label={t("common.close")}
                disabled={Boolean(busyId)}
                onClick={() => setDeleteTarget(null)}
              >
                <X size={16} aria-hidden="true" />
              </button>
            </div>
            <div className="modal-body settings-section-stack">
              <p>
                {t("settings.connectors.deleteConfirm", {
                  connectorId: deleteTarget.connectorId,
                  bindingCount: deleteTarget.bindingCount,
                })}
              </p>
              <div className="modal-actions">
                <Button type="button" variant="secondary" disabled={Boolean(busyId)} onClick={() => setDeleteTarget(null)}>
                  {t("common.cancel")}
                </Button>
                <Button type="button" variant="outline" className="btn-danger-outline" disabled={Boolean(busyId)} onClick={() => void handleConfirmDelete()}>
                  {busyId ? t("common.deleting") : t("common.delete")}
                </Button>
              </div>
            </div>
          </div>
        </div>
      ) : null}
    </div>
  );
}
