import { useCallback, useEffect, useMemo, useState } from "react";
import {
  ArrowUpCircle,
  CheckCircle2,
  Package,
  Plug,
  RefreshCw,
  Search,
  Settings2,
  Trash2,
  Upload,
  X,
} from "lucide-react";
import { useTranslation } from "react-i18next";

import { Badge } from "../../../components/ui/Badge";
import { Button } from "../../../components/ui/Button";
import { Card } from "../../../components/ui/Card";
import { EmptyState } from "../../../components/ui/EmptyState";
import { SegmentedControl, SegmentedControlButton } from "../../../components/ui/SegmentedControl";
import { Skeleton } from "../../../components/ui/Skeleton";
import { createRuntimeClient } from "../../../runtime/client";
import type {
  ConnectorCatalog,
  ConnectorCatalogEntry,
  ConnectorCatalogVersion,
  ConnectorDefinitionConfig,
  ConnectorPackageImportInput,
  CredentialMutationResult,
  CredentialStoreState,
  InstalledConnectorPackage,
  RuntimeConnection,
  SetCredentialOptions,
} from "../../../runtime/types";
import {
  collectAvailableCategories,
  formatCategoryLabel,
  resolveEntryCategories,
} from "./connector-catalog-categories";
import {
  readCachedConnectorCatalog,
  readCachedConnectorDetails,
  readCachedInstalledPackages,
  writeCachedConnectorCatalog,
  writeCachedInstalledPackages,
} from "./connector-catalog-cache";
import {
  isGraphqlPackage,
  isJsonrpcPackage,
  isMcpStdioPackage,
  isRemoteMcpPackage,
  packageBranchKind,
  packageDefinitionOf,
  upgradeTargets,
} from "./connector-package-helpers";
import { ConnectorCatalogIcon } from "./ConnectorCatalogIcon";
import { ConnectorPackageConfigureModal } from "./ConnectorPackageConfigureModal";
import { ConnectorPackageImportModal } from "./ConnectorPackageImportModal";
import { ConnectorVersionSwitchModal } from "./ConnectorVersionSwitchModal";
import { PackageHttpMapping } from "./PackageHttpMapping";

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

export interface PackageInstanceRef {
  connectorId: string;
  source: "official" | "custom";
  id: string;
  version: string;
}

type CatalogViewMode = "catalog" | "installed";

interface ConnectorCatalogPanelProps {
  connection: RuntimeConnection;
  existingConnectorIds: string[];
  credentialStore: CredentialStoreState;
  /** Optional list of configured package-backed instances for in-card status & upgrade prompts. */
  packageInstances?: readonly PackageInstanceRef[];
  onSetCredential: (
    profile: string,
    kind: string,
    material: string,
    options?: SetCredentialOptions,
  ) => Promise<CredentialMutationResult | undefined>;
  onRefreshCredentialStore?: () => Promise<void>;
  onRefreshConnectors: () => Promise<void>;
  onOpenCredentials: () => void;
  onOpenConnectors?: () => void;
  onOpenBindings: (connectorId: string) => void;
  onInstalledCountChange?: (count: number) => void;
}

/**
 * Official catalog discovery, one-step package use/configuration, local
 * package maintenance, and in-place per-instance upgrade triggers. Every
 * operation is a shared host operation: the panel never fetches the catalog
 * origin directly, never verifies digests locally, and never stores
 * credentials outside the host credential store.
 */
export function ConnectorCatalogPanel({
  connection,
  existingConnectorIds,
  credentialStore,
  packageInstances,
  onSetCredential,
  onRefreshCredentialStore,
  onRefreshConnectors,
  onOpenCredentials,
  onOpenConnectors,
  onOpenBindings,
  onInstalledCountChange,
}: ConnectorCatalogPanelProps) {
  const { t, i18n } = useTranslation();
  const client = useMemo(() => createRuntimeClient(connection), [connection]);

  const initialCachedCatalog = useMemo(
    () => readCachedConnectorCatalog(connection.baseUrl),
    [connection.baseUrl],
  );
  const initialCachedPackages = useMemo(
    () => readCachedInstalledPackages(connection.baseUrl),
    [connection.baseUrl],
  );

  const [activeView, setActiveView] = useState<CatalogViewMode>("catalog");
  const [catalog, setCatalog] = useState<ConnectorCatalog | null>(
    () => initialCachedCatalog?.catalog ?? null,
  );
  const [catalogFetchedAt, setCatalogFetchedAt] = useState<number | null>(
    () => initialCachedCatalog?.fetchedAt ?? null,
  );
  const [nowMs, setNowMs] = useState<number>(() => Date.now());
  const [catalogLoading, setCatalogLoading] = useState<boolean>(
    () => !initialCachedCatalog?.isFresh,
  );
  const [catalogError, setCatalogError] = useState<string | undefined>();
  const [packages, setPackages] = useState<InstalledConnectorPackage[]>(
    () => initialCachedPackages ?? [],
  );
  const [packagesLoading, setPackagesLoading] = useState<boolean>(
    () => initialCachedPackages === null,
  );
  const [packagesError, setPackagesError] = useState<string | undefined>();
  const [busyKey, setBusyKey] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | undefined>();
  const [statusMessage, setStatusMessage] = useState<string | undefined>();
  const [recentlyConfiguredId, setRecentlyConfiguredId] = useState<string | null>(null);
  const [recentlyInstalledKey, setRecentlyInstalledKey] = useState<string | null>(null);
  const [configureTarget, setConfigureTarget] = useState<InstalledConnectorPackage | null>(null);
  const [savingInstance, setSavingInstance] = useState(false);
  const [versionSwitchTarget, setVersionSwitchTarget] = useState<{
    connectorId: string;
    targetVersion?: string;
  } | null>(null);
  const [uninstallTarget, setUninstallTarget] = useState<InstalledConnectorPackage | null>(null);
  const [uninstallError, setUninstallError] = useState<string | undefined>();
  const [importOpen, setImportOpen] = useState(false);
  const [searchQuery, setSearchQuery] = useState("");
  const [categoryFilter, setCategoryFilter] = useState<string | null>(null);
  const [protocolFilter, setProtocolFilter] = useState<
    "all" | "openapi" | "mcp" | "mcp_remote" | "graphql" | "jsonrpc"
  >("all");
  const [statusFilter, setStatusFilter] = useState<"all" | "installed" | "not_installed">("all");

  useEffect(() => {
    if (!catalogFetchedAt) return;
    setNowMs(Date.now());
    const timer = window.setInterval(() => setNowMs(Date.now()), 60_000);
    return () => window.clearInterval(timer);
  }, [catalogFetchedAt]);

  const formatOutcome = useCallback(
    (outcome: string): string =>
      t(`settings.connectors.catalog.outcome_${outcome}`, { defaultValue: outcome }),
    [t],
  );

  const loadPackages = useCallback(async (): Promise<InstalledConnectorPackage[]> => {
    setPackagesLoading(true);
    setPackagesError(undefined);
    try {
      const next = await client.listConnectorPackages();
      setPackages(next);
      writeCachedInstalledPackages(connection.baseUrl, next);
      onInstalledCountChange?.(next.length);
      return next;
    } catch (error) {
      setPackagesError(errorMessage(error));
      return [];
    } finally {
      setPackagesLoading(false);
    }
  }, [client, connection.baseUrl, onInstalledCountChange]);

  const loadCatalog = useCallback(
    async (options?: { force?: boolean }) => {
      if (!options?.force) {
        const cached = readCachedConnectorCatalog(connection.baseUrl);
        if (cached) {
          setCatalog(cached.catalog);
          setCatalogFetchedAt(cached.fetchedAt);
          if (cached.isFresh) {
            setCatalogLoading(false);
            setCatalogError(undefined);
            return;
          }
        }
      }
      setCatalogLoading(true);
      setCatalogError(undefined);
      try {
        const fresh = await client.getConnectorCatalog();
        const stored = writeCachedConnectorCatalog(connection.baseUrl, fresh);
        setCatalog(stored.catalog);
        setCatalogFetchedAt(stored.fetchedAt);
        setNowMs(stored.fetchedAt);
      } catch (error) {
        setCatalogError(errorMessage(error));
      } finally {
        setCatalogLoading(false);
      }
    },
    [client, connection.baseUrl],
  );

  useEffect(() => {
    void loadCatalog();
    void loadPackages();
  }, [loadCatalog, loadPackages]);

  const effectivePackageInstances = useMemo<readonly PackageInstanceRef[]>(() => {
    if (packageInstances) return packageInstances;
    const cachedDetails = readCachedConnectorDetails(connection.baseUrl);
    if (!cachedDetails) return [];
    const allowedIds = new Set(existingConnectorIds);
    const refs: PackageInstanceRef[] = [];
    for (const [connectorId, detail] of Object.entries(cachedDetails)) {
      if (allowedIds.size > 0 && !allowedIds.has(connectorId)) continue;
      const pkg = packageDefinitionOf(detail.definition);
      if (pkg) {
        refs.push({
          connectorId,
          source: pkg.source,
          id: pkg.id,
          version: pkg.version,
        });
      }
    }
    return refs;
  }, [connection.baseUrl, existingConnectorIds, packageInstances]);

  const installedByKey = useMemo(
    () => new Map(packages.map((pkg) => [`${pkg.source}/${pkg.id}@${pkg.version}`, pkg])),
    [packages],
  );

  const installedKeys = useMemo(() => new Set(installedByKey.keys()), [installedByKey]);

  const recentlyInstalledPkg = useMemo(
    () =>
      recentlyInstalledKey
        ? packages.find(
            (pkg) => `${pkg.source}/${pkg.id}@${pkg.version}` === recentlyInstalledKey && !pkg.lockError,
          ) ?? null
        : null,
    [packages, recentlyInstalledKey],
  );

  const availableCategories = useMemo(
    () => collectAvailableCategories(catalog?.connectors ?? [], catalog?.origin),
    [catalog],
  );

  useEffect(() => {
    if (categoryFilter !== null && !availableCategories.includes(categoryFilter)) {
      setCategoryFilter(null);
    }
  }, [availableCategories, categoryFilter]);

  const filteredCatalogConnectors = useMemo(() => {
    const entries = catalog?.connectors ?? [];
    const normalizedQuery = searchQuery.trim().toLowerCase();
    return entries.filter((entry) => {
      const entryCategories = resolveEntryCategories(entry, catalog?.origin);
      if (categoryFilter !== null && !entryCategories.includes(categoryFilter)) return false;
      const hasInstalledVersion = entry.versions.some((version) =>
        installedKeys.has(`official/${entry.id}@${version.version}`),
      );
      const hasInstance = effectivePackageInstances.some(
        (inst) => inst.source === "official" && inst.id === entry.id,
      );
      const activeInHost = hasInstalledVersion || hasInstance;
      if (statusFilter === "installed" && !activeInHost) return false;
      if (statusFilter === "not_installed" && activeInHost) return false;
      if (protocolFilter !== "all") {
        const matchesProtocol = entry.versions.some((version) => {
          const branch = packageBranchKind(version);
          if (protocolFilter === "openapi") return branch === "openapi3";
          if (protocolFilter === "mcp") return branch === "mcp_stdio";
          if (protocolFilter === "mcp_remote") return branch === "mcp_streamable_http";
          if (protocolFilter === "graphql") return branch === "graphql";
          if (protocolFilter === "jsonrpc") return branch === "jsonrpc";
          return true;
        });
        if (!matchesProtocol) return false;
      }
      if (!normalizedQuery) return true;
      const haystack = [
        entry.id,
        entry.name,
        entry.summary ?? "",
        ...entryCategories,
        ...entryCategories.map((slug) => formatCategoryLabel(slug, i18n.language)),
        ...entry.versions.flatMap((version) => [
          version.version,
          version.protocol,
          version.transport ?? "",
          version.baseUrl ?? "",
          version.apiSchema ?? "",
          version.command ?? "",
          ...(version.args ?? []),
          ...version.capabilities,
          ...(version.methods ?? []),
          ...version.operations.flatMap((op) => [op.method, op.path, op.operationId]),
        ]),
      ]
        .join(" ")
        .toLowerCase();
      return haystack.includes(normalizedQuery);
    });
  }, [
    catalog,
    categoryFilter,
    effectivePackageInstances,
    i18n.language,
    installedKeys,
    protocolFilter,
    searchQuery,
    statusFilter,
  ]);

  const hasActiveFilter =
    searchQuery.trim().length > 0
    || categoryFilter !== null
    || protocolFilter !== "all"
    || statusFilter !== "all";

  const cacheFreshnessText = useMemo(() => {
    if (!catalogFetchedAt) return null;
    const elapsedMs = Math.max(0, nowMs - catalogFetchedAt);
    const minutes = Math.floor(elapsedMs / 60_000);
    if (minutes < 1) return t("settings.connectors.catalog.cachedJustNow");
    if (minutes < 60) return t("settings.connectors.catalog.cachedMinutesAgo", { count: minutes });
    return t("settings.connectors.catalog.cachedHoursAgo", { count: Math.floor(minutes / 60) });
  }, [catalogFetchedAt, nowMs, t]);

  /**
   * One-step catalog usage: ensures the exact version is verified and locked
   * in the local store (reusing an existing local lock when already present),
   * then opens the instance registration modal. Installing alone grants no
   * credentials, instances, launch approvals, or agent bindings.
   */
  async function handleUseVersion(id: string, version: string) {
    const existing = installedByKey.get(`official/${id}@${version}`);
    if (existing) {
      if (existing.lockError) {
        setActionError(t("settings.connectors.catalog.lockError", { error: existing.lockError }));
        return;
      }
      setActionError(undefined);
      setConfigureTarget(existing);
      return;
    }

    setBusyKey(`use:${id}@${version}`);
    setActionError(undefined);
    setRecentlyConfiguredId(null);
    setRecentlyInstalledKey(null);
    try {
      const result = await client.installConnectorPackage({ id, version });
      setStatusMessage(
        t("settings.connectors.catalog.installResult", {
          id: result.id,
          version: result.version,
          outcome: formatOutcome(result.outcome),
        }),
      );
      setRecentlyInstalledKey(`official/${result.id}@${result.version}`);
      const refreshed = await loadPackages();
      const locked =
        refreshed.find(
          (pkg) =>
            pkg.source === "official" && pkg.id === result.id && pkg.version === result.version,
        ) ?? result;
      if (!locked.lockError) {
        setConfigureTarget(locked);
      }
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
    setRecentlyInstalledKey(null);
    const result = await client.importConnectorPackage(input);
    setStatusMessage(
      t("settings.connectors.import.result", {
        id: result.id,
        version: result.version,
        outcome: formatOutcome(result.outcome),
      }),
    );
    setRecentlyInstalledKey(`${result.source}/${result.id}@${result.version}`);
    setActiveView("installed");
    await loadPackages();
    return result;
  }

  async function handleSaveInstance(connectorId: string, definition: ConnectorDefinitionConfig) {
    setSavingInstance(true);
    try {
      await client.putConnector(connectorId, definition);
      const pkg = configureTarget;
      setConfigureTarget(null);
      setRecentlyInstalledKey(null);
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
    setRecentlyInstalledKey(null);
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

  function renderCatalogVersionRow(
    entry: ConnectorCatalogEntry,
    version: ConnectorCatalogVersion,
    isLatest: boolean,
  ) {
    const key = `use:${entry.id}@${version.version}`;
    const installedPkg = installedByKey.get(`official/${entry.id}@${version.version}`);
    const isMcpStdio = isMcpStdioPackage(version);
    const isRemoteMcp = isRemoteMcpPackage(version);
    const isGraphql = isGraphqlPackage(version.protocol);
    const isJsonrpc = isJsonrpcPackage(version.protocol);
    const isBusy = busyKey === key;

    return (
      <div key={version.version} className="connector-version-item">
        <div className="connector-version-main">
          <div className="connector-version-head">
            <span className="connector-version-tag">v{version.version}</span>
            <Badge tone="muted">{version.protocol}</Badge>
            {(isMcpStdio || isRemoteMcp) && version.transport ? (
              <Badge tone="muted">{version.transport}</Badge>
            ) : null}
            {!isMcpStdio && version.authType ? (
              <Badge tone="neutral">
                {t(`settings.connectors.auth.${version.authType}`, {
                  defaultValue: version.authType,
                })}
              </Badge>
            ) : null}
            {isRemoteMcp || isGraphql ? (
              <Badge tone="muted">{t("settings.connectors.catalog.dynamicToolsBadge")}</Badge>
            ) : null}
          </div>
          {version.baseUrl ? (
            <code className="connector-version-endpoint">{version.baseUrl}</code>
          ) : null}
          {isJsonrpc && version.apiSchema ? (
            <p className="settings-muted">
              {t("settings.connectors.package.apiSchemaLabel")}:{" "}
              <code>{version.apiSchema}</code>
            </p>
          ) : null}
          {isRemoteMcp && version.permissions && version.permissions.length > 0 ? (
            <p className="settings-muted">
              {t("settings.connectors.package.mcpPermissionsLabel")}:{" "}
              {version.permissions.join(", ")}
            </p>
          ) : null}
          {isRemoteMcp ? (
            <p className="settings-muted">
              {t("settings.connectors.catalog.remoteMcpDynamicNote")}
            </p>
          ) : null}
          {isGraphql ? (
            <p className="settings-muted">
              {t("settings.connectors.catalog.graphqlDynamicNote")}
            </p>
          ) : null}
          {isMcpStdio && version.command ? (
            <details className="connector-disclosure">
              <summary>
                <span>{t("settings.connectors.catalog.mcpDetailsToggle")}</span>
                <code className="connector-disclosure-preview">{version.command}</code>
              </summary>
              <div className="connector-disclosure-body">
                <p className="settings-muted">
                  {t("settings.connectors.package.mcpCommandLabel")}:{" "}
                  <code>{version.command}</code>
                </p>
                <div className="settings-muted connector-audit-args">
                  <span>{t("settings.connectors.package.mcpArgsLabel")}: </span>
                  {version.args && version.args.length > 0 ? (
                    <ul className="connector-audit-arg-list">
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
            </details>
          ) : null}
          <PackageHttpMapping auth={version.httpAuth} />
          {version.operations.length > 0 ? (
            <details className="connector-disclosure">
              <summary>
                {t("settings.connectors.catalog.operationsToggle", {
                  count: version.operations.length,
                })}
              </summary>
              <div className="connector-disclosure-body">
                <p className="settings-muted">
                  {version.operations
                    .map(
                      (operation) =>
                        `${operation.method} ${operation.path} (${operation.operationId})`,
                    )
                    .join(" · ")}
                </p>
              </div>
            </details>
          ) : null}
          {version.methods && version.methods.length > 0 ? (
            <details className="connector-disclosure">
              <summary>
                {t("settings.connectors.catalog.methodsToggle", {
                  count: version.methods.length,
                })}
              </summary>
              <div className="connector-disclosure-body">
                <p className="settings-muted">{version.methods.join(" · ")}</p>
              </div>
            </details>
          ) : null}
        </div>

        <div className="connector-version-action">
          <Button
            type="button"
            variant={isLatest ? "accent" : "secondary"}
            size="sm"
            disabled={Boolean(installedPkg?.lockError) || busyKey !== null}
            onClick={() => void handleUseVersion(entry.id, version.version)}
          >
            <Settings2 size={13} aria-hidden="true" />
            {isBusy
              ? t("settings.connectors.catalog.preparing")
              : isLatest
                ? t("settings.connectors.catalog.useAction")
                : t("settings.connectors.catalog.useVersionAction", {
                    version: version.version,
                  })}
          </Button>
        </div>
      </div>
    );
  }

  return (
    <div className="settings-section-stack connector-catalog-page">
      <div className="connector-catalog-header">
        <div className="connector-catalog-header-copy">
          <span className="eyebrow">{t("settings.connectors.catalog.eyebrow")}</span>
          <h2>{t("settings.connectors.catalog.heading")}</h2>
          <p className="settings-muted">{t("settings.connectors.catalog.description")}</p>
          {catalog?.origin || cacheFreshnessText ? (
            <p className="connector-catalog-meta-line">
              {catalog?.origin ? (
                <span>{t("settings.connectors.catalog.origin", { origin: catalog.origin })}</span>
              ) : null}
              {catalog?.origin && cacheFreshnessText ? <span aria-hidden="true">·</span> : null}
              {cacheFreshnessText ? <span>{cacheFreshnessText}</span> : null}
            </p>
          ) : null}
        </div>
        <div className="settings-inline-actions">
          {onOpenConnectors ? (
            <Button type="button" variant="ghost" onClick={onOpenConnectors}>
              <Plug size={14} aria-hidden="true" />
              {t("settings.connectors.catalog.openConnectorsAction")}
              {existingConnectorIds.length > 0 ? (
                <span className="connector-count-pill">{existingConnectorIds.length}</span>
              ) : null}
            </Button>
          ) : null}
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
          <Button
            type="button"
            variant="secondary"
            disabled={catalogLoading}
            onClick={() => void loadCatalog({ force: true })}
          >
            <RefreshCw
              size={14}
              className={catalogLoading ? "animate-spin" : undefined}
              aria-hidden="true"
            />
            {catalogLoading
              ? t("settings.connectors.catalog.refreshing")
              : t("settings.connectors.catalog.refresh")}
          </Button>
        </div>
      </div>

      <div className="connector-catalog-subnav">
        <SegmentedControl label={t("settings.connectors.catalog.tabsAriaLabel")}>
          <SegmentedControlButton
            active={activeView === "catalog"}
            aria-pressed={activeView === "catalog"}
            onClick={() => setActiveView("catalog")}
          >
            {t("settings.connectors.catalog.tabCatalog")}
            <span className="connector-tab-count">{catalog?.connectors.length ?? 0}</span>
          </SegmentedControlButton>
          <SegmentedControlButton
            active={activeView === "installed"}
            aria-pressed={activeView === "installed"}
            onClick={() => setActiveView("installed")}
          >
            {t("settings.connectors.catalog.tabInstalled")}
            <span className="connector-tab-count">{packages.length}</span>
          </SegmentedControlButton>
        </SegmentedControl>

        {activeView === "installed" ? (
          <Button
            type="button"
            variant="ghost"
            size="sm"
            disabled={packagesLoading}
            onClick={() => void loadPackages()}
          >
            <RefreshCw
              size={13}
              className={packagesLoading ? "animate-spin" : undefined}
              aria-hidden="true"
            />
            {packagesLoading ? t("common.refreshing") : t("common.refresh")}
          </Button>
        ) : null}
      </div>

      {actionError || statusMessage ? (
        <div className="connector-catalog-feedback" role="status" aria-live="polite">
          {actionError ? <div className="settings-error-banner">{actionError}</div> : null}
          {statusMessage ? (
            <div className="settings-callout connector-catalog-status-callout">
              <span className="connector-catalog-status-text">
                <CheckCircle2 size={15} className="connector-status-icon" aria-hidden="true" />
                <span>{statusMessage}</span>
              </span>
              <div className="settings-inline-actions">
                {recentlyInstalledPkg ? (
                  <Button
                    type="button"
                    variant="accent"
                    size="sm"
                    onClick={() => {
                      const target = recentlyInstalledPkg;
                      setRecentlyInstalledKey(null);
                      setConfigureTarget(target);
                    }}
                  >
                    <Settings2 size={14} aria-hidden="true" />
                    {t("settings.connectors.catalog.configureNowAction")}
                  </Button>
                ) : null}
                {recentlyConfiguredId ? (
                  <>
                    {onOpenConnectors ? (
                      <Button
                        type="button"
                        variant="ghost"
                        size="sm"
                        onClick={() => {
                          setRecentlyConfiguredId(null);
                          onOpenConnectors();
                        }}
                      >
                        <Plug size={14} aria-hidden="true" />
                        {t("settings.connectors.catalog.viewConnectorsAction")}
                      </Button>
                    ) : null}
                    <Button
                      type="button"
                      variant="secondary"
                      size="sm"
                      onClick={() => {
                        const id = recentlyConfiguredId;
                        setRecentlyConfiguredId(null);
                        onOpenBindings(id);
                      }}
                    >
                      {t("settings.connectors.bindNowAction")}
                    </Button>
                  </>
                ) : null}
                <button
                  type="button"
                  className="modal-close"
                  aria-label={t("common.dismiss")}
                  onClick={() => {
                    setStatusMessage(undefined);
                    setRecentlyConfiguredId(null);
                    setRecentlyInstalledKey(null);
                  }}
                >
                  <X size={14} aria-hidden="true" />
                </button>
              </div>
            </div>
          ) : null}
        </div>
      ) : null}

      {activeView === "catalog" ? (
        <Card className="settings-card connector-catalog-surface">
          {catalogError ? <div className="settings-error-banner">{catalogError}</div> : null}

          {catalog && catalog.connectors.length > 0 ? (
            <div className="connector-catalog-toolbar" role="search">
              <div className="connector-preset-search connector-catalog-search">
                <Search size={14} aria-hidden="true" />
                <input
                  type="search"
                  value={searchQuery}
                  onChange={(event) => setSearchQuery(event.target.value)}
                  placeholder={t("settings.connectors.catalog.searchPlaceholder")}
                  aria-label={t("settings.connectors.catalog.searchLabel")}
                />
                {searchQuery ? (
                  <button
                    type="button"
                    className="provider-directory-search-clear"
                    aria-label={t("common.close")}
                    onClick={() => setSearchQuery("")}
                  >
                    <X size={13} aria-hidden="true" />
                  </button>
                ) : null}
              </div>
              <label className="connector-catalog-filter">
                <span>{t("settings.connectors.catalog.protocolLabel")}</span>
                <select
                  value={protocolFilter}
                  onChange={(event) =>
                    setProtocolFilter(
                      event.target.value as
                        | "all"
                        | "openapi"
                        | "mcp"
                        | "mcp_remote"
                        | "graphql"
                        | "jsonrpc",
                    )
                  }
                >
                  <option value="all">{t("settings.connectors.catalog.protocolAll")}</option>
                  <option value="openapi">{t("settings.connectors.catalog.protocolOpenApi")}</option>
                  <option value="mcp">{t("settings.connectors.catalog.protocolMcp")}</option>
                  <option value="mcp_remote">
                    {t("settings.connectors.catalog.protocolRemoteMcp")}
                  </option>
                  <option value="graphql">{t("settings.connectors.catalog.protocolGraphql")}</option>
                  <option value="jsonrpc">{t("settings.connectors.catalog.protocolJsonrpc")}</option>
                </select>
              </label>
              <label className="connector-catalog-filter">
                <span>{t("settings.connectors.catalog.statusLabel")}</span>
                <select
                  value={statusFilter}
                  onChange={(event) =>
                    setStatusFilter(event.target.value as "all" | "installed" | "not_installed")
                  }
                >
                  <option value="all">{t("settings.connectors.catalog.statusAll")}</option>
                  <option value="installed">{t("settings.connectors.catalog.statusInstalled")}</option>
                  <option value="not_installed">
                    {t("settings.connectors.catalog.statusNotInstalled")}
                  </option>
                </select>
              </label>
            </div>
          ) : null}

          {catalog && catalog.connectors.length > 0 ? (
            <div
              className="connector-catalog-category-bar"
              role="group"
              aria-label={t("settings.connectors.catalog.categoriesAriaLabel")}
            >
              <button
                type="button"
                className={`connector-category-pill${categoryFilter === null ? " is-active" : ""}`}
                aria-pressed={categoryFilter === null}
                data-category-filter=""
                onClick={() => setCategoryFilter(null)}
              >
                {t("settings.connectors.catalog.categoryAll")}
              </button>
              {availableCategories.map((slug) => (
                <button
                  key={slug}
                  type="button"
                  className={`connector-category-pill${categoryFilter === slug ? " is-active" : ""}`}
                  aria-pressed={categoryFilter === slug}
                  data-category-filter={slug}
                  onClick={() => setCategoryFilter(slug)}
                >
                  {formatCategoryLabel(slug, i18n.language)}
                </button>
              ))}
            </div>
          ) : null}

          {catalogLoading && !catalog ? (
            <div className="connector-catalog-skeleton-grid" aria-busy="true">
              <p className="sr-only">{t("settings.connectors.catalog.loading")}</p>
              {[0, 1, 2, 3].map((idx) => (
                <div key={idx} className="connector-catalog-card connector-catalog-skeleton">
                  <div className="connector-card-head">
                    <Skeleton className="h-9 w-9 rounded-lg" />
                    <div className="flex-1 space-y-2">
                      <Skeleton className="h-4 w-36" />
                      <Skeleton className="h-3 w-24" />
                    </div>
                  </div>
                  <Skeleton className="h-3 w-full" />
                  <Skeleton className="h-3 w-3/4" />
                  <Skeleton className="h-8 w-28" />
                </div>
              ))}
            </div>
          ) : null}

          {catalog && catalog.connectors.length === 0 ? (
            <EmptyState
              icon={<Package size={20} />}
              title={
                catalog.upgradeNotice
                  ? t("settings.connectors.catalog.upgradeRequiredTitle")
                  : t("settings.connectors.catalog.empty")
              }
              description={catalog.upgradeNotice ?? t("settings.connectors.catalog.description")}
            />
          ) : null}

          {catalog && catalog.connectors.length > 0 && filteredCatalogConnectors.length === 0 ? (
            <div className="connector-catalog-empty-filter">
              <p className="settings-muted">{t("settings.connectors.catalog.noMatches")}</p>
              {hasActiveFilter ? (
                <Button
                  type="button"
                  variant="secondary"
                  size="sm"
                  onClick={() => {
                    setSearchQuery("");
                    setCategoryFilter(null);
                    setProtocolFilter("all");
                    setStatusFilter("all");
                  }}
                >
                  {t("settings.connectors.catalog.clearFilters")}
                </Button>
              ) : null}
            </div>
          ) : null}

          {catalog && filteredCatalogConnectors.length > 0 ? (
            <>
              {hasActiveFilter ? (
                <p className="settings-muted">
                  {t("settings.connectors.catalog.showingCatalog", {
                    visible: filteredCatalogConnectors.length,
                    total: catalog.connectors.length,
                  })}
                </p>
              ) : null}
              <div className="connector-catalog-grid">
                {filteredCatalogConnectors.map((entry) => {
                  const latestVersion =
                    entry.versions.find((v) => v.version === entry.latestVersion) ??
                    entry.versions[entry.versions.length - 1];
                  const olderVersions = entry.versions
                    .filter((v) => v.version !== latestVersion?.version)
                    .slice()
                    .reverse();
                  const entryBranch = latestVersion ? packageBranchKind(latestVersion) : "openapi3";
                  const entryIsMcpStdio = entryBranch === "mcp_stdio";
                  const entryProtocolLabel =
                    entryBranch === "mcp_stdio"
                      ? t("settings.connectors.catalog.protocolMcp")
                      : entryBranch === "mcp_streamable_http"
                        ? t("settings.connectors.catalog.protocolRemoteMcp")
                        : entryBranch === "graphql"
                          ? t("settings.connectors.catalog.protocolGraphql")
                          : entryBranch === "jsonrpc"
                            ? t("settings.connectors.catalog.protocolJsonrpc")
                            : t("settings.connectors.catalog.protocolOpenApi");
                  const entryInstances = effectivePackageInstances.filter(
                    (inst) => inst.source === "official" && inst.id === entry.id,
                  );
                  const outdatedInstances = entryInstances
                    .map((inst) => {
                      const upgrades = upgradeTargets(inst.version, entry);
                      return upgrades.length > 0
                        ? { inst, targetVersion: upgrades[0].version }
                        : null;
                    })
                    .filter(
                      (item): item is { inst: PackageInstanceRef; targetVersion: string } =>
                        Boolean(item),
                    );
                  const anyVersionInstalled = entry.versions.some((v) =>
                    installedKeys.has(`official/${entry.id}@${v.version}`),
                  );
                  const entryCategories = resolveEntryCategories(entry, catalog?.origin);

                  return (
                    <article key={entry.id} className="settings-provider-row connector-catalog-card">
                      <div className="connector-card-head">
                        <ConnectorCatalogIcon
                          client={client}
                          connectorId={entry.id}
                          hasIcon={Boolean(entry.iconUrl)}
                          isMcpStdio={entryIsMcpStdio}
                          size={17}
                        />
                        <div className="connector-card-title-group">
                          <div className="connector-card-title-row">
                            <strong>{entry.name}</strong>
                            <Badge tone={entryIsMcpStdio ? "accent" : "neutral"}>
                              {entryProtocolLabel}
                            </Badge>
                            {entryInstances.length > 0 ? (
                              <Badge tone="success">
                                {t("settings.connectors.catalog.inUseBadge", {
                                  count: entryInstances.length,
                                })}
                              </Badge>
                            ) : anyVersionInstalled ? (
                              <Badge tone="success">
                                {t("settings.connectors.catalog.installedBadge")}
                              </Badge>
                            ) : null}
                          </div>
                          <div className="connector-card-subtitle-row">
                            <code>{entry.id}</code>
                            <span aria-hidden="true">·</span>
                            <span>
                              {t("settings.connectors.catalog.latestBadge", {
                                version: entry.latestVersion,
                              })}
                            </span>
                            {entry.versions.length > 1 ? (
                              <>
                                <span aria-hidden="true">·</span>
                                <span>
                                  {t("settings.connectors.catalog.versionsCount", {
                                    count: entry.versions.length,
                                  })}
                                </span>
                              </>
                            ) : null}
                          </div>
                        </div>
                      </div>

                      {entry.summary ? <p className="connector-card-summary">{entry.summary}</p> : null}

                      {entryCategories.length > 0 ? (
                        <div className="connector-card-categories">
                          {entryCategories.map((slug) => (
                            <Badge key={slug} tone="muted" data-category-slug={slug}>
                              {formatCategoryLabel(slug, i18n.language)}
                            </Badge>
                          ))}
                        </div>
                      ) : null}

                      {outdatedInstances.length > 0 ? (
                        <div className="connector-card-upgrade-strip">
                          {outdatedInstances.map(({ inst, targetVersion }) => (
                            <div key={inst.connectorId} className="connector-card-upgrade-row">
                              <span className="connector-card-upgrade-label">
                                <ArrowUpCircle size={14} aria-hidden="true" />
                                <span>
                                  {t("settings.connectors.catalog.upgradeBannerLabel", {
                                    connectorId: inst.connectorId,
                                    from: inst.version,
                                    to: targetVersion,
                                  })}
                                </span>
                              </span>
                              <Button
                                type="button"
                                variant="secondary"
                                size="sm"
                                onClick={() =>
                                  setVersionSwitchTarget({
                                    connectorId: inst.connectorId,
                                    targetVersion,
                                  })
                                }
                              >
                                {t("settings.connectors.catalog.upgradeAction")}
                              </Button>
                            </div>
                          ))}
                        </div>
                      ) : null}

                      <div className="connector-version-list">
                        {latestVersion ? renderCatalogVersionRow(entry, latestVersion, true) : null}
                        {olderVersions.length > 0 ? (
                          <details className="connector-disclosure connector-older-versions">
                            <summary>
                              {t("settings.connectors.catalog.olderVersionsToggle", {
                                count: olderVersions.length,
                              })}
                            </summary>
                            <div className="connector-older-versions-list">
                              {olderVersions.map((version) =>
                                renderCatalogVersionRow(entry, version, false),
                              )}
                            </div>
                          </details>
                        ) : null}
                      </div>
                    </article>
                  );
                })}
              </div>
            </>
          ) : null}
        </Card>
      ) : (
        <Card className="settings-card connector-catalog-surface">
          <p className="settings-muted">{t("settings.connectors.catalog.localPackagesHint")}</p>
          {packagesError ? <div className="settings-error-banner">{packagesError}</div> : null}
          {packagesLoading && packages.length === 0 ? (
            <p className="settings-muted">{t("settings.connectors.catalog.packagesLoading")}</p>
          ) : null}
          {!packagesLoading && packages.length === 0 ? (
            <EmptyState
              icon={<Package size={20} />}
              title={t("settings.connectors.catalog.installedEmpty")}
              description={t("settings.connectors.catalog.description")}
              action={
                <Button type="button" variant="secondary" onClick={() => setActiveView("catalog")}>
                  {t("settings.connectors.catalog.tabCatalog")}
                </Button>
              }
            />
          ) : null}
          {packages.length > 0 ? (
            <div className="connector-installed-list">
              {packages.map((pkg) => {
                const rowKey = `${pkg.source}/${pkg.id}@${pkg.version}`;
                const branch = packageBranchKind(pkg);
                const isMcpStdio = branch === "mcp_stdio";
                const catalogEntry = catalog?.connectors.find((entry) => entry.id === pkg.id);
                const protocolBadgeLabel =
                  branch === "mcp_stdio"
                    ? t("settings.connectors.catalog.protocolMcp")
                    : branch === "mcp_streamable_http"
                      ? t("settings.connectors.catalog.protocolRemoteMcp")
                      : branch === "graphql"
                        ? t("settings.connectors.catalog.protocolGraphql")
                        : branch === "jsonrpc"
                          ? t("settings.connectors.catalog.protocolJsonrpc")
                          : t("settings.connectors.catalog.protocolOpenApi");
                return (
                  <article key={rowKey} className="settings-provider-row connector-installed-card">
                    <div className="connector-installed-main">
                      <div className="connector-card-head">
                        <ConnectorCatalogIcon
                          client={client}
                          connectorId={pkg.id}
                          hasIcon={Boolean(catalogEntry?.iconUrl)}
                          isMcpStdio={isMcpStdio}
                          size={16}
                        />
                        <div className="connector-card-title-group">
                          <div className="connector-card-title-row">
                            <strong>{pkg.name || pkg.id}</strong>
                            <code>{pkg.id}</code>
                            <Badge tone="neutral">v{pkg.version}</Badge>
                            <Badge tone={pkg.source === "official" ? "accent" : "neutral"}>
                              {t(`settings.connectors.package.source_${pkg.source}`)}
                            </Badge>
                            <Badge tone="muted">{protocolBadgeLabel}</Badge>
                            {!isMcpStdio && pkg.authType ? (
                              <Badge tone="neutral">
                                {t(`settings.connectors.auth.${pkg.authType}`, {
                                  defaultValue: pkg.authType,
                                })}
                              </Badge>
                            ) : null}
                          </div>
                          <p className="connector-card-subtitle-row">
                            {pkg.baseUrl ? (
                              <>
                                <code>{pkg.baseUrl}</code>
                                <span aria-hidden="true">·</span>
                              </>
                            ) : null}
                            {pkg.apiSchema ? (
                              <>
                                <code>{pkg.apiSchema}</code>
                                <span aria-hidden="true">·</span>
                              </>
                            ) : null}
                            <span>{t("settings.connectors.catalog.files", { count: pkg.files })}</span>
                          </p>
                        </div>
                      </div>

                      {pkg.summary ? <p className="connector-card-summary">{pkg.summary}</p> : null}
                      <PackageHttpMapping auth={pkg.httpAuth} />

                      {pkg.mcp ? (
                        <details className="connector-disclosure">
                          <summary>
                            <span>{t("settings.connectors.catalog.mcpDetailsToggle")}</span>
                            <code className="connector-disclosure-preview">{pkg.mcp.command}</code>
                          </summary>
                          <div className="connector-disclosure-body">
                            <p className="settings-muted">
                              {t("settings.connectors.package.mcpCommandLabel")}:{" "}
                              <code>{pkg.mcp.command}</code>
                            </p>
                            <div className="settings-muted connector-audit-args">
                              <span>{t("settings.connectors.package.mcpArgsLabel")}: </span>
                              {pkg.mcp.args.length > 0 ? (
                                <ul className="connector-audit-arg-list">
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
                        </details>
                      ) : null}

                      {pkg.lockError ? (
                        <div className="settings-error-banner">
                          {t("settings.connectors.catalog.lockError", { error: pkg.lockError })}
                        </div>
                      ) : null}
                    </div>

                    <div className="settings-inline-actions connector-installed-actions">
                      <Button
                        type="button"
                        variant="secondary"
                        size="sm"
                        disabled={Boolean(pkg.lockError) || busyKey !== null}
                        onClick={() => setConfigureTarget(pkg)}
                      >
                        <Settings2 size={14} aria-hidden="true" />
                        {t("settings.connectors.catalog.configureAction")}
                      </Button>
                      <Button
                        type="button"
                        variant="outline"
                        size="sm"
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
                  </article>
                );
              })}
            </div>
          ) : null}
        </Card>
      )}

      {configureTarget ? (
        <ConnectorPackageConfigureModal
          key={`${configureTarget.source}/${configureTarget.id}@${configureTarget.version}`}
          connection={connection}
          pkg={configureTarget}
          existingConnectorIds={existingConnectorIds}
          credentialStore={credentialStore}
          saving={savingInstance}
          onSave={handleSaveInstance}
          onCreateCredential={onSetCredential}
          onRefreshCredentials={onRefreshCredentialStore}
          onOpenCredentials={onOpenCredentials}
          onClose={() => setConfigureTarget(null)}
        />
      ) : null}

      {versionSwitchTarget ? (
        <ConnectorVersionSwitchModal
          key={`${versionSwitchTarget.connectorId}:${versionSwitchTarget.targetVersion ?? ""}`}
          connectorId={versionSwitchTarget.connectorId}
          initialTargetVersion={versionSwitchTarget.targetVersion}
          connection={connection}
          credentialStore={credentialStore}
          onCommitted={async () => {
            await loadPackages();
            await onRefreshConnectors();
          }}
          onClose={() => setVersionSwitchTarget(null)}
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
