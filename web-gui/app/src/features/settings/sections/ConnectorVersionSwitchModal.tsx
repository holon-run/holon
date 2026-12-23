import { PackageHttpMapping } from "./PackageHttpMapping";
import { useEffect, useMemo, useState } from "react";
import { X } from "lucide-react";
import { useTranslation } from "react-i18next";

import { Badge } from "../../../components/ui/Badge";
import { Button } from "../../../components/ui/Button";
import { createRuntimeClient } from "../../../runtime/client";
import type {
  ConnectorCatalogEntry,
  ConnectorDetail,
  ConnectorSwitchOperation,
  ConnectorSwitchOperationChange,
  ConnectorSwitchResult,
  CredentialStoreState,
  InstalledConnectorPackage,
  RuntimeConnection,
} from "../../../runtime/types";
import {
  buildSwitchRequest,
  canCommitSwitch,
  compatibleHttpProfiles,
  compatibleMcpProfiles,
  packageCredentialFields,
  emptySwitchConfirmationDraft,
  isGraphqlPackage,
  isMcpStdioPackage,
  isSwitchPlanStale,
  packageDefinitionOf,
  localUpgradeTargets,
  requiredSwitchConfirmations,
  rollbackTargets,
  switchPlanSnapshot,
  unsupportedSwitchAuthType,
  upgradeTargets,
  type SwitchConfirmationDraft,
  type SwitchPlanSnapshot,
} from "./connector-package-helpers";

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

type ModalTranslate = ReturnType<typeof useTranslation>["t"];

function hasParametersValue(value: unknown): boolean {
  return value !== null && value !== undefined && (!Array.isArray(value) || value.length > 0);
}

function hasRequestBodyValue(value: unknown): boolean {
  return value !== null && value !== undefined;
}

function formatOperationJson(value: unknown, noneLabel: string): string {
  if (value === null || value === undefined) {
    return noneLabel;
  }
  return JSON.stringify(value, null, 2);
}

function OperationPayloadDetails({
  operation,
  t,
}: {
  operation: ConnectorSwitchOperation;
  t: ModalTranslate;
}) {
  const hasParams = hasParametersValue(operation.parameters);
  const hasBody = hasRequestBodyValue(operation.requestBody);
  if (!hasParams && !hasBody) {
    return null;
  }
  const summaryKey =
    hasParams && hasBody
      ? "settings.connectors.version.parametersAndBodySummary"
      : hasParams
        ? "settings.connectors.version.parametersSummary"
        : "settings.connectors.version.requestBodySummary";
  const noneLabel = t("settings.connectors.version.diffNone");
  return (
    <details className="connector-op-details">
      <summary>{t(summaryKey)}</summary>
      <div className="connector-op-details-body">
        {hasParams ? (
          <div className="connector-op-section">
            <span className="connector-op-label">
              {t("settings.connectors.version.parametersLabel")}
            </span>
            <pre className="connector-op-json">
              {formatOperationJson(operation.parameters, noneLabel)}
            </pre>
          </div>
        ) : null}
        {hasBody ? (
          <div className="connector-op-section">
            <span className="connector-op-label">
              {t("settings.connectors.version.requestBodyLabel")}
            </span>
            <pre className="connector-op-json">
              {formatOperationJson(operation.requestBody, noneLabel)}
            </pre>
          </div>
        ) : null}
      </div>
    </details>
  );
}

function OperationChangeDiffDetails({
  change,
  t,
}: {
  change: ConnectorSwitchOperationChange;
  t: ModalTranslate;
}) {
  if (!change.from && !change.to) {
    return null;
  }
  const endpointChanged = change.fields.includes("method") || change.fields.includes("path");
  const parametersChanged = change.fields.includes("parameters");
  const requestBodyChanged = change.fields.includes("request_body");
  if (!endpointChanged && !parametersChanged && !requestBodyChanged) {
    return null;
  }
  const noneLabel = t("settings.connectors.version.diffNone");
  const beforeLabel = t("settings.connectors.version.diffBefore");
  const afterLabel = t("settings.connectors.version.diffAfter");
  return (
    <details className="connector-op-details" open>
      <summary>{t("settings.connectors.version.operationDiffSummary")}</summary>
      <div className="connector-op-details-body">
        {endpointChanged ? (
          <div className="connector-op-section">
            <span className="connector-op-label">
              {t("settings.connectors.version.endpointLabel")}
            </span>
            <div className="connector-op-diff-grid">
              <div className="connector-op-diff-side">
                <span className="connector-op-diff-heading">{beforeLabel}</span>
                <pre className="connector-op-json">
                  {change.from ? `${change.from.method} ${change.from.path}` : noneLabel}
                </pre>
              </div>
              <div className="connector-op-diff-side">
                <span className="connector-op-diff-heading">{afterLabel}</span>
                <pre className="connector-op-json">
                  {change.to ? `${change.to.method} ${change.to.path}` : noneLabel}
                </pre>
              </div>
            </div>
          </div>
        ) : null}
        {parametersChanged ? (
          <div className="connector-op-section">
            <span className="connector-op-label">
              {t("settings.connectors.version.parametersLabel")}
            </span>
            <div className="connector-op-diff-grid">
              <div className="connector-op-diff-side">
                <span className="connector-op-diff-heading">{beforeLabel}</span>
                <pre className="connector-op-json">
                  {formatOperationJson(change.from?.parameters, noneLabel)}
                </pre>
              </div>
              <div className="connector-op-diff-side">
                <span className="connector-op-diff-heading">{afterLabel}</span>
                <pre className="connector-op-json">
                  {formatOperationJson(change.to?.parameters, noneLabel)}
                </pre>
              </div>
            </div>
          </div>
        ) : null}
        {requestBodyChanged ? (
          <div className="connector-op-section">
            <span className="connector-op-label">
              {t("settings.connectors.version.requestBodyLabel")}
            </span>
            <div className="connector-op-diff-grid">
              <div className="connector-op-diff-side">
                <span className="connector-op-diff-heading">{beforeLabel}</span>
                <pre className="connector-op-json">
                  {formatOperationJson(change.from?.requestBody, noneLabel)}
                </pre>
              </div>
              <div className="connector-op-diff-side">
                <span className="connector-op-diff-heading">{afterLabel}</span>
                <pre className="connector-op-json">
                  {formatOperationJson(change.to?.requestBody, noneLabel)}
                </pre>
              </div>
            </div>
          </div>
        ) : null}
      </div>
    </details>
  );
}

interface ConnectorVersionSwitchModalProps {
  connectorId: string;
  connection: RuntimeConnection;
  credentialStore: CredentialStoreState;
  /** Optional upgrade version to pre-select when opened from an update badge. */
  initialTargetVersion?: string;
  onCommitted: () => Promise<void> | void;
  onClose: () => void;
}

type SwitchMode = "upgrade" | "rollback";

/** A selectable switch target, normalized across catalog and local entries. */
interface SwitchTargetOption {
  version: string;
  authType: string;
  baseUrl: string;
  protocol: string;
  transport?: string | null;
  command?: string | null;
}

function toTargetOption(target: {
  version: string;
  authType: string;
  baseUrl: string;
  protocol: string;
  transport?: string | null;
  command?: string | null;
  mcp?: { command: string } | null;
}): SwitchTargetOption {
  return {
    version: target.version,
    authType: target.authType,
    baseUrl: target.baseUrl,
    protocol: target.protocol,
    transport: target.transport ?? null,
    command: target.command ?? target.mcp?.command ?? null,
  };
}

/**
 * Explicit, confirmed version switch for a package-backed connector instance.
 * The plan phase never installs or switches anything; the commit phase sends
 * only the confirmations the operator actually granted. A concurrent change to
 * the instance invalidates the preview and requires a fresh review.
 * During the transition, auth the GUI cannot confirm (anything but none or
 * bearer) is rejected without sending a commit request.
 */
export function ConnectorVersionSwitchModal({
  connectorId,
  connection,
  credentialStore,
  initialTargetVersion,
  onCommitted,
  onClose,
}: ConnectorVersionSwitchModalProps) {
  const { t } = useTranslation();
  const client = useMemo(() => createRuntimeClient(connection), [connection]);

  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState<string | undefined>();
  const [detail, setDetail] = useState<ConnectorDetail | null>(null);
  const [packages, setPackages] = useState<InstalledConnectorPackage[]>([]);
  const [catalogEntry, setCatalogEntry] = useState<ConnectorCatalogEntry | undefined>();
  const [catalogNotice, setCatalogNotice] = useState<string | undefined>();

  const [mode, setMode] = useState<SwitchMode>("upgrade");
  const [selectedTarget, setSelectedTarget] = useState("");
  const [plan, setPlan] = useState<ConnectorSwitchResult | null>(null);
  const [planSnapshot, setPlanSnapshot] = useState<SwitchPlanSnapshot | null>(null);
  const [draft, setDraft] = useState<SwitchConfirmationDraft>(() => emptySwitchConfirmationDraft());
  const [planLoading, setPlanLoading] = useState(false);
  const [planError, setPlanError] = useState<string | undefined>();
  const [commitLoading, setCommitLoading] = useState(false);
  const [commitError, setCommitError] = useState<string | undefined>();
  const [committedMessage, setCommittedMessage] = useState<string | undefined>();

  useEffect(() => {
    let cancelled = false;
    async function load() {
      setLoading(true);
      setLoadError(undefined);
      setCatalogNotice(undefined);
      try {
        const connector = await client.getConnector(connectorId);
        const ref = packageDefinitionOf(connector.definition);
        if (!ref) {
          throw new Error(t("settings.connectors.version.notPackageInstance"));
        }
        const installed = await client.listConnectorPackages();
        if (cancelled) return;
        setDetail(connector);
        setPackages(installed);
        setCatalogEntry(undefined);
        let entry: ConnectorCatalogEntry | undefined;
        // Custom packages never consult the official catalog: the host
        // switches them only between locally imported versions.
        if (ref.source !== "custom") {
          try {
            const catalog = await client.getConnectorCatalog(ref.id);
            if (cancelled) return;
            entry = catalog.connectors.find((item) => item.id === ref.id);
          } catch (error) {
            if (cancelled) return;
            // Degrade instead of blocking: rollback needs only the local
            // store, and catalog upgrade offers stay hidden until refresh.
            setCatalogNotice(errorMessage(error));
          }
        }
        if (cancelled) return;
        setCatalogEntry(entry);
        const upgrades =
          ref.source === "custom"
            ? localUpgradeTargets(ref, installed)
            : upgradeTargets(ref.version, entry);
        const fallbacks = rollbackTargets(ref, installed);
        if (upgrades.length > 0) {
          setMode("upgrade");
          const preferred =
            initialTargetVersion
              ? upgrades.find((item) => item.version === initialTargetVersion)?.version
              : undefined;
          setSelectedTarget(preferred ?? upgrades[0].version);
        } else if (fallbacks.length > 0) {
          setMode("rollback");
          setSelectedTarget(fallbacks[0].version);
        } else {
          setMode("upgrade");
          setSelectedTarget("");
        }
      } catch (error) {
        if (!cancelled) setLoadError(errorMessage(error));
      } finally {
        if (!cancelled) setLoading(false);
      }
    }
    void load();
    return () => {
      cancelled = true;
    };
    // t is only used for a static error message; reload on connector change only.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [client, connectorId]);

  const detailPkg = packageDefinitionOf(detail?.definition ?? null);
  const currentVersion = detailPkg?.version ?? "";
  const customInstance = detailPkg?.source === "custom";
  // Custom instances upgrade only to newer locally imported versions; the
  // official catalog is never consulted for them.
  const upgradeOptions: SwitchTargetOption[] = customInstance
    ? localUpgradeTargets(detailPkg, packages).map(toTargetOption)
    : upgradeTargets(currentVersion, catalogEntry).map(toTargetOption);
  const rollbackOptions: SwitchTargetOption[] = rollbackTargets(detailPkg, packages).map(
    toTargetOption,
  );

  // Transition guard derived from the reviewed versions themselves, not from
  // the diff: a same-type switch without an authChange is still rejected, and
  // the rejection survives previews and target selection changes.
  const currentInstalledPkg = detailPkg
    ? (packages.find(
        (item) =>
          item.source === detailPkg.source &&
          item.id === detailPkg.id &&
          item.version === detailPkg.version,
      ) ?? null)
    : null;
  const currentAuthType =
    plan?.diff.fromHttp?.authType ?? currentInstalledPkg?.authType ?? plan?.diff.authChange?.from ?? null;
  const selectedTargetOption =
    (mode === "upgrade" ? upgradeOptions : rollbackOptions).find(
      (entry) => entry.version === selectedTarget,
    ) ?? null;
  const targetAuthType = plan?.diff.toHttp?.authType ?? selectedTargetOption?.authType ?? null;
  const mcpInvolved =
    (currentInstalledPkg ? isMcpStdioPackage(currentInstalledPkg) : false) ||
    (selectedTargetOption ? isMcpStdioPackage(selectedTargetOption) : false);
  const graphqlInvolved =
    isGraphqlPackage(currentInstalledPkg?.protocol) ||
    isGraphqlPackage(selectedTargetOption?.protocol);
  const targetMcpSpec = useMemo(() => {
    if (!detailPkg || !selectedTarget) return null;
    const installedTarget = packages.find(
      (item) =>
        item.source === detailPkg.source &&
        item.id === detailPkg.id &&
        item.version === selectedTarget,
    );
    if (installedTarget?.mcp) return installedTarget.mcp;
    const catalogTarget = catalogEntry?.versions.find((item) => item.version === selectedTarget);
    if (catalogTarget && isMcpStdioPackage(catalogTarget)) {
      return { credentials: catalogTarget.credentials ?? [] };
    }
    return null;
  }, [catalogEntry, detailPkg, packages, selectedTarget]);
  const missingMapping =
    !mcpInvolved &&
    plan &&
    ((currentAuthType === "headers" && !packageCredentialFields("headers", plan.diff.fromHttp).length) ||
      (targetAuthType === "headers" && !packageCredentialFields("headers", plan.diff.toHttp).length));
  const unsupportedAuth = mcpInvolved
    ? null
    : missingMapping
      ? "headers"
      : unsupportedSwitchAuthType(currentAuthType, targetAuthType);
  const required = requiredSwitchConfirmations(plan?.confirmationsRequired);
  // The host checked the actual values; cached profile metadata can be stale.
  const profiles = (
    mcpInvolved
      ? compatibleMcpProfiles(credentialStore.profiles, targetMcpSpec)
      : compatibleHttpProfiles(credentialStore.profiles, targetAuthType ?? "", plan?.diff.toHttp)
  ).filter((profile) => !required.credential || profile.profile !== detail?.definition.credential_profile);

  function resetPlan() {
    setPlan(null);
    setPlanSnapshot(null);
    setDraft(emptySwitchConfirmationDraft());
    setPlanError(undefined);
    setCommitError(undefined);
  }

  function selectMode(next: SwitchMode) {
    setMode(next);
    resetPlan();
    const targets = next === "upgrade" ? upgradeOptions : rollbackOptions;
    setSelectedTarget(targets[0]?.version ?? "");
  }

  function selectTarget(version: string) {
    setSelectedTarget(version);
    resetPlan();
  }

  function snapshotOf(connector: ConnectorDetail): SwitchPlanSnapshot | null {
    const ref = packageDefinitionOf(connector.definition);
    if (!ref) return null;
    return switchPlanSnapshot({
      version: ref.version,
      credentialProfile: connector.definition.credential_profile ?? null,
      bindings: connector.bindings,
    });
  }

  async function handlePlan() {
    if (!selectedTarget) return;
    setPlanLoading(true);
    setPlanError(undefined);
    setCommitError(undefined);
    setPlan(null);
    setPlanSnapshot(null);
    setDraft(emptySwitchConfirmationDraft());
    try {
      const current = await client.getConnector(connectorId);
      setDetail(current);
      const request = buildSwitchRequest({
        targetVersion: selectedTarget,
        confirm: false,
        draft: emptySwitchConfirmationDraft(),
      });
      if (!request) return;
      const result =
        mode === "upgrade"
          ? await client.upgradeConnectorPackage(connectorId, request)
          : await client.rollbackConnectorPackage(connectorId, request);
      setPlan(result);
      setPlanSnapshot(snapshotOf(current));
    } catch (error) {
      setPlanError(errorMessage(error));
    } finally {
      setPlanLoading(false);
    }
  }

  async function handleCommit() {
    if (!plan) {
      setCommitError(t("settings.connectors.version.planRequired"));
      return;
    }
    const reviewedDraft = draft;
    setCommitLoading(true);
    setCommitError(undefined);
    try {
      // Re-read the instance before committing: a concurrent version, auth, or
      // binding change invalidates the reviewed preview.
      const current = await client.getConnector(connectorId);
      setDetail(current);
      const currentSnapshot = snapshotOf(current);
      if (!currentSnapshot || isSwitchPlanStale(planSnapshot, currentSnapshot)) {
        resetPlan();
        setCommitError(t("settings.connectors.version.planChanged"));
        return;
      }
      const request = buildSwitchRequest({
        targetVersion: selectedTarget,
        confirm: true,
        isMcp: mcpInvolved,
        diff: plan.diff,
        confirmations: plan.confirmationsRequired,
        draft: reviewedDraft,
        currentAuthType,
        targetAuthType,
      });
      if (!request || unsupportedAuth) {
        // Defense in depth: the confirm action is already disabled; a
        // confirming request is never sent for auth the GUI cannot confirm.
        setCommitError(
          t("settings.connectors.version.unsupportedAuthRejection", {
            authType: unsupportedAuth ?? "",
          }),
        );
        return;
      }
      const result =
        mode === "upgrade"
          ? await client.upgradeConnectorPackage(connectorId, request)
          : await client.rollbackConnectorPackage(connectorId, request);
      if (!result.committed) {
        setPlan(result);
        setPlanSnapshot(currentSnapshot);
        setDraft(emptySwitchConfirmationDraft());
        setCommitError(t("settings.connectors.version.planChanged"));
        return;
      }
      setPlan(result);
      setCommittedMessage(
        t("settings.connectors.version.committed", {
          connectorId,
          from: result.diff.fromVersion,
          to: result.diff.toVersion,
        }),
      );
      try {
        await onCommitted();
      } catch (error) {
        setCommitError(errorMessage(error));
      }
    } catch (error) {
      // A rejected or failed switch leaves the old version active; require a
      // fresh review before another attempt.
      resetPlan();
      setCommitError(errorMessage(error));
    } finally {
      setCommitLoading(false);
    }
  }

  const busy = planLoading || commitLoading;
  const canConfirm = Boolean(
    plan &&
      !plan.committed &&
      !unsupportedAuth &&
      canCommitSwitch(plan.confirmationsRequired, draft),
  );
  const targetOptions =
    (mode === "upgrade" ? upgradeOptions : rollbackOptions).map((entry) => ({
      version: entry.version,
      label: isMcpStdioPackage(entry)
        ? [`v${entry.version}`, entry.protocol, entry.command].filter(Boolean).join(" · ")
        : [`v${entry.version}`, entry.authType, entry.baseUrl].filter(Boolean).join(" · "),
    }));

  function updateDraft(patch: Partial<SwitchConfirmationDraft>) {
    setDraft((prev) => ({ ...prev, ...patch }));
  }

  function toggleOperation(operation: string, checked: boolean) {
    setDraft((prev) => ({
      ...prev,
      allowedOperations: checked
        ? [...prev.allowedOperations.filter((item) => item !== operation), operation]
        : prev.allowedOperations.filter((item) => item !== operation),
    }));
  }

  return (
    <div
      className="modal-overlay"
      role="dialog"
      aria-modal="true"
      aria-label={t("settings.connectors.version.title")}
      onClick={(event) => {
        if (event.target === event.currentTarget && !busy) onClose();
      }}
    >
      <div className="modal-card connector-modal-card connector-modal-card--wide">
        <div className="modal-head">
          <div>
            <strong>{t("settings.connectors.version.title")}</strong>
            <p className="settings-muted">
              {t("settings.connectors.version.subtitle", { connectorId })}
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

        <div className="modal-body settings-section-stack">
          {loading ? <p className="settings-muted">{t("settings.connectors.version.loading")}</p> : null}
          {loadError ? <div className="settings-error-banner">{loadError}</div> : null}

          {!loading && !loadError && detail ? (
            committedMessage ? (
              <>
                <div className="settings-callout">{committedMessage}</div>
                {commitError ? <div className="settings-error-banner">{commitError}</div> : null}
                <div className="modal-actions">
                  <Button type="button" variant="secondary" onClick={onClose}>
                    {t("common.close")}
                  </Button>
                </div>
              </>
            ) : (
              <>
                <div className="settings-provider-title">
                  <Badge tone="accent">
                    {t(`settings.connectors.package.source_${detailPkg?.source ?? "official"}`)}
                  </Badge>
                  <code>{detailPkg?.id}</code>
                  <Badge tone="neutral">
                    {t("settings.connectors.version.currentBadge", { version: currentVersion })}
                  </Badge>
                </div>

                {catalogNotice ? (
                  <p className="settings-muted">
                    {t("settings.connectors.version.catalogUnavailable", { error: catalogNotice })}
                  </p>
                ) : null}

                {unsupportedAuth && !mcpInvolved ? (
                  <div className="settings-error-banner">
                    {t("settings.connectors.version.unsupportedAuthRejection", {
                      authType: unsupportedAuth,
                    })}
                  </div>
                ) : null}
                {mcpInvolved ? (
                  <p className="settings-muted">
                    {t("settings.connectors.version.mcpReapprovalHint")}
                  </p>
                ) : null}

                <div className="settings-inline-actions">
                  <Button
                    type="button"
                    variant={mode === "upgrade" ? "accent" : "secondary"}
                    disabled={busy || upgradeOptions.length === 0}
                    onClick={() => selectMode("upgrade")}
                  >
                    {t(
                      customInstance
                        ? "settings.connectors.version.upgradeHeadingImported"
                        : "settings.connectors.version.upgradeHeading",
                    )}
                  </Button>
                  <Button
                    type="button"
                    variant={mode === "rollback" ? "accent" : "secondary"}
                    disabled={busy || rollbackOptions.length === 0}
                    onClick={() => selectMode("rollback")}
                  >
                    {t("settings.connectors.version.rollbackHeading")}
                  </Button>
                </div>

                {targetOptions.length === 0 ? (
                  <p className="settings-muted">
                    {mode === "upgrade"
                      ? t(
                          customInstance
                            ? "settings.connectors.version.noUpgradeTargetsImported"
                            : "settings.connectors.version.noUpgradeTargets",
                        )
                      : t("settings.connectors.version.noRollbackTargets")}
                  </p>
                ) : (
                  <>
                    <label>
                      <span>{t("settings.connectors.version.targetLabel")}</span>
                      <select
                        value={selectedTarget}
                        disabled={busy}
                        onChange={(event) => selectTarget(event.target.value)}
                      >
                        {targetOptions.map((option) => (
                          <option key={option.version} value={option.version}>
                            {option.label}
                          </option>
                        ))}
                      </select>
                    </label>

                    <div className="settings-inline-actions">
                      <Button
                        type="button"
                        variant="secondary"
                        disabled={busy || !selectedTarget}
                        onClick={() => void handlePlan()}
                      >
                        {planLoading
                          ? t("settings.connectors.version.planning")
                          : t("settings.connectors.version.planAction")}
                      </Button>
                    </div>
                  </>
                )}

                {planError ? <div className="settings-error-banner">{planError}</div> : null}

                {plan && !plan.committed ? (
                  <div className="settings-section-stack">
                    <h3>{t("settings.connectors.version.planTitle")}</h3>
                    <p className="settings-muted">
                      {t("settings.connectors.version.fromTo", {
                        from: plan.diff.fromVersion,
                        to: plan.diff.toVersion,
                      })}
                    </p>

                    {plan.diff.targetChange ? (
                      <p>
                        {t("settings.connectors.version.targetChange", {
                          from: plan.diff.targetChange.from,
                          to: plan.diff.targetChange.to,
                        })}
                      </p>
                    ) : null}
                    {plan.diff.fromHttp && plan.diff.toHttp ? (
                      <div className="connector-op-diff-grid">
                        {[plan.diff.fromHttp, plan.diff.toHttp].map((auth, index) => (
                          <div key={index} className="settings-callout settings-section-stack">
                            <strong>v{index ? plan.diff.toVersion : plan.diff.fromVersion} · {auth.authType}</strong>
                            <code>{auth.target}</code>
                            <PackageHttpMapping auth={auth} />
                          </div>
                        ))}
                      </div>
                    ) : null}
                    {plan.diff.authChange && plan.diff.authChange.from !== plan.diff.authChange.to ? (
                      <p>
                        {t("settings.connectors.version.authChange", {
                          from: plan.diff.authChange.from,
                          to: plan.diff.authChange.to,
                        })}
                      </p>
                    ) : null}
                    {plan.diff.schemaChange ? (
                      <p>
                        {t("settings.connectors.version.schemaChange", {
                          from:
                            [
                              plan.diff.schemaChange.fromFile,
                              plan.diff.schemaChange.fromSha256?.slice(0, 12),
                            ]
                              .filter(Boolean)
                              .join(" @ ") || t("settings.connectors.version.diffNone"),
                          to:
                            [
                              plan.diff.schemaChange.toFile,
                              plan.diff.schemaChange.toSha256?.slice(0, 12),
                            ]
                              .filter(Boolean)
                              .join(" @ ") || t("settings.connectors.version.diffNone"),
                        })}
                      </p>
                    ) : null}
                    {plan.diff.toolsUnknown && !mcpInvolved ? (
                      <div className="settings-callout">
                        <p className="settings-muted">
                          {t("settings.connectors.version.dynamicToolsWarning")}
                        </p>
                        {graphqlInvolved && targetAuthType === "bearer" ? (
                          <p className="settings-muted">
                            {t("settings.connectors.version.graphqlIntrospectionWarning")}
                          </p>
                        ) : null}
                      </div>
                    ) : null}
                    {plan.diff.commandChange ? (
                      <div className="settings-callout settings-section-stack">
                        <strong>{t("settings.connectors.version.commandChangeHeading")}</strong>
                        <div className="connector-op-diff-grid">
                          <div className="connector-op-diff-side">
                            <span className="connector-op-diff-heading">
                              {t("settings.connectors.version.diffBefore")}
                            </span>
                            <p className="settings-muted">
                              {t("settings.connectors.package.mcpCommandLabel")}:{" "}
                              <code>{plan.diff.commandChange.fromCommand}</code>
                            </p>
                            <div className="settings-muted">
                              <span>{t("settings.connectors.package.mcpArgsLabel")}: </span>
                              {plan.diff.commandChange.fromArgs.length > 0 ? (
                                <ul>
                                  {plan.diff.commandChange.fromArgs.map((arg, index) => (
                                    <li key={`from-arg-${index}`}>
                                      <code>{arg}</code>
                                    </li>
                                  ))}
                                </ul>
                              ) : (
                                <span>{t("settings.connectors.package.mcpArgsNone")}</span>
                              )}
                            </div>
                          </div>
                          <div className="connector-op-diff-side">
                            <span className="connector-op-diff-heading">
                              {t("settings.connectors.version.diffAfter")}
                            </span>
                            <p className="settings-muted">
                              {t("settings.connectors.package.mcpCommandLabel")}:{" "}
                              <code>{plan.diff.commandChange.toCommand}</code>
                            </p>
                            <div className="settings-muted">
                              <span>{t("settings.connectors.package.mcpArgsLabel")}: </span>
                              {plan.diff.commandChange.toArgs.length > 0 ? (
                                <ul>
                                  {plan.diff.commandChange.toArgs.map((arg, index) => (
                                    <li key={`to-arg-${index}`}>
                                      <code>{arg}</code>
                                    </li>
                                  ))}
                                </ul>
                              ) : (
                                <span>{t("settings.connectors.package.mcpArgsNone")}</span>
                              )}
                            </div>
                          </div>
                        </div>
                        <p className="settings-muted">
                          {t("settings.connectors.package.mcpExecutionWarning")}
                        </p>
                      </div>
                    ) : null}
                    {plan.diff.permissionsChange ? (
                      <p>
                        {t("settings.connectors.version.permissionsChange", {
                          added: plan.diff.permissionsChange.added.join(", "),
                          removed: plan.diff.permissionsChange.removed.join(", "),
                        })}
                      </p>
                    ) : null}
                    {plan.diff.credentialSlotsChange ? (
                      <p>
                        {t("settings.connectors.version.credentialSlotsChange", {
                          added: plan.diff.credentialSlotsChange.added.join(", "),
                          removed: plan.diff.credentialSlotsChange.removed.join(", "),
                          mappingChanged: plan.diff.credentialSlotsChange.mappingChanged
                            ? t("settings.connectors.version.mappingChangedWord")
                            : t("settings.connectors.version.mappingUnchangedWord"),
                        })}
                      </p>
                    ) : null}
                    {plan.diff.configChange ? (
                      <p>
                        {t("settings.connectors.version.configChange", {
                          added: plan.diff.configChange.added.join(", "),
                          removed: plan.diff.configChange.removed.join(", "),
                          changed: plan.diff.configChange.changed.join(", "),
                        })}
                      </p>
                    ) : null}

                    {plan.diff.operationsAdded.length > 0 ? (
                      <div>
                        <strong>{t("settings.connectors.version.operationsAdded")}</strong>
                        <ul>
                          {plan.diff.operationsAdded.map((operation, index) => (
                            <li key={`${operation.method} ${operation.path}-${index}`}>
                              <code>
                                {operation.method} {operation.path}
                              </code>
                              <OperationPayloadDetails operation={operation} t={t} />
                            </li>
                          ))}
                        </ul>
                      </div>
                    ) : null}

                    {plan.diff.operationsRemoved.length > 0 ? (
                      <div>
                        <strong>{t("settings.connectors.version.operationsRemoved")}</strong>
                        <ul>
                          {plan.diff.operationsRemoved.map((operation, index) => (
                            <li key={`${operation.method} ${operation.path}-${index}`}>
                              <code>
                                {operation.method} {operation.path}
                              </code>
                              <OperationPayloadDetails operation={operation} t={t} />
                            </li>
                          ))}
                        </ul>
                      </div>
                    ) : null}

                    {plan.diff.operationsChanged.length > 0 ? (
                      <div>
                        <strong>{t("settings.connectors.version.operationsChanged")}</strong>
                        <ul>
                          {plan.diff.operationsChanged.map((change) => (
                            <li key={change.operationId}>
                              <span>
                                {t("settings.connectors.version.operationChangedLabel", {
                                  operationId: change.operationId,
                                  fields: change.fields.join(", "),
                                })}
                              </span>
                              <OperationChangeDiffDetails change={change} t={t} />
                            </li>
                          ))}
                        </ul>
                      </div>
                    ) : null}

                    {plan.diff.grantsBecomingInert.length > 0 ? (
                      <div>
                        <strong>{t("settings.connectors.version.grantsBecomingInert")}</strong>
                        <ul>
                          {plan.diff.grantsBecomingInert.map((grant) => (
                            <li key={grant}>
                              <code>{grant}</code>
                            </li>
                          ))}
                        </ul>
                      </div>
                    ) : null}

                    {plan.diff.bindings.length > 0 ? (
                      <div>
                        <strong>{t("settings.connectors.version.affectedBindings")}</strong>
                        <ul>
                          {plan.diff.bindings.map((binding) => (
                            <li key={binding.agentId}>
                              {t("settings.connectors.version.bindingRow", {
                                agentId: binding.agentId,
                                tools: binding.wildcard
                                  ? t("settings.connectors.version.wildcardAll")
                                  : binding.tools.join(", "),
                              })}
                            </li>
                          ))}
                        </ul>
                      </div>
                    ) : null}

                    {required.target ? (
                      <label className="connector-inline-check">
                        <input
                          type="checkbox"
                          checked={draft.confirmTarget}
                          disabled={busy}
                          onChange={(event) => updateDraft({ confirmTarget: event.target.checked })}
                        />
                        <span>
                          {t("settings.connectors.version.confirmTargetLabel", {
                            to: plan.diff.targetChange?.to ?? "",
                          })}
                        </span>
                      </label>
                    ) : null}

                    {required.auth ? (
                      <label className="connector-inline-check">
                        <input
                          type="checkbox"
                          checked={draft.confirmAuth}
                          disabled={busy}
                          onChange={(event) => updateDraft({ confirmAuth: event.target.checked })}
                        />
                        <span>
                          {t("settings.connectors.version.confirmAuthLabel", {
                            to: plan.diff.authChange?.to ?? "",
                          })}
                        </span>
                      </label>
                    ) : null}

                    {required.command && plan.diff.commandChange ? (
                      <label className="connector-inline-check">
                        <input
                          type="checkbox"
                          checked={draft.confirmCommand}
                          disabled={busy}
                          onChange={(event) => updateDraft({ confirmCommand: event.target.checked })}
                        />
                        <span>
                          {t("settings.connectors.version.confirmCommandLabel", {
                            command: plan.diff.commandChange.toCommand,
                            args: plan.diff.commandChange.toArgs.join(" "),
                          })}
                        </span>
                      </label>
                    ) : null}

                    {required.permissions.length > 0 ? (
                      <label className="connector-inline-check">
                        <input
                          type="checkbox"
                          checked={draft.confirmPermissions}
                          disabled={busy}
                          onChange={(event) =>
                            updateDraft({ confirmPermissions: event.target.checked })
                          }
                        />
                        <span>
                          {t("settings.connectors.version.confirmPermissionsLabel", {
                            permissions: required.permissions.join(", "),
                          })}
                        </span>
                      </label>
                    ) : null}

                    {required.credentials ? (
                      <label className="connector-inline-check">
                        <input
                          type="checkbox"
                          checked={draft.confirmCredentials}
                          disabled={busy}
                          onChange={(event) =>
                            updateDraft({ confirmCredentials: event.target.checked })
                          }
                        />
                        <span>{t("settings.connectors.version.confirmCredentialsLabel")}</span>
                      </label>
                    ) : null}

                    {required.bindings.length > 0 ? (
                      <label className="connector-inline-check">
                        <input
                          type="checkbox"
                          checked={draft.confirmBindings}
                          disabled={busy}
                          onChange={(event) => updateDraft({ confirmBindings: event.target.checked })}
                        />
                        <span>
                          {t("settings.connectors.version.confirmBindingsLabel", {
                            agents: required.bindings.join(", "),
                          })}
                        </span>
                      </label>
                    ) : null}

                    {required.credential || (plan.diff.toHttp && targetAuthType !== "none") ? (
                      <label>
                        <span>{t("settings.connectors.version.credentialRequiredLabel")}</span>
                        <select
                          value={draft.credentialProfile}
                          disabled={busy}
                          onChange={(event) =>
                            updateDraft({ credentialProfile: event.target.value })
                          }
                        >
                          <option value="">{required.credential
                            ? t("settings.connectors.catalog.selectProfileOption")
                            : t("settings.connectors.version.keepProfile", { profile: detail.definition.credential_profile })}</option>
                          {profiles.map((profile) => (
                            <option key={profile.profile} value={profile.profile}>
                              {profile.profile}
                            </option>
                          ))}
                        </select>
                      </label>
                    ) : null}
                    {required.credential && profiles.length === 0 ? (
                      <p className="settings-muted">
                        {t("settings.connectors.version.noCompatibleProfiles")}
                      </p>
                    ) : null}

                    {required.allowOperations.length > 0 ? (
                      <div>
                        <strong>{t("settings.connectors.version.newlyCovered")}</strong>
                        {required.allowOperations.map((operation) => (
                          <label key={operation} className="connector-inline-check">
                            <input
                              type="checkbox"
                              checked={draft.allowedOperations.includes(operation)}
                              disabled={busy}
                              onChange={(event) => toggleOperation(operation, event.target.checked)}
                            />
                            <span>
                              {t("settings.connectors.version.allowOperationLabel", { operation })}
                            </span>
                          </label>
                        ))}
                      </div>
                    ) : null}

                    {commitError ? <div className="settings-error-banner">{commitError}</div> : null}

                    <div className="modal-actions">
                      <Button type="button" variant="secondary" disabled={busy} onClick={onClose}>
                        {t("common.cancel")}
                      </Button>
                      <Button
                        type="button"
                        variant="accent"
                        disabled={busy || !canConfirm}
                        onClick={() => void handleCommit()}
                      >
                        {commitLoading
                          ? t("settings.connectors.version.committing")
                          : t("settings.connectors.version.confirmCommitAction")}
                      </Button>
                    </div>
                  </div>
                ) : null}

                {commitError && !plan ? (
                  <div className="settings-error-banner">{commitError}</div>
                ) : null}
              </>
            )
          ) : null}
        </div>
      </div>
    </div>
  );
}
