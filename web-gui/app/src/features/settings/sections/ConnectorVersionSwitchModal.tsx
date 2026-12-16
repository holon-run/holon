import { useEffect, useMemo, useState } from "react";
import { X } from "lucide-react";
import { useTranslation } from "react-i18next";

import { Badge } from "../../../components/ui/Badge";
import { Button } from "../../../components/ui/Button";
import { createRuntimeClient } from "../../../runtime/client";
import type {
  ConnectorCatalogEntry,
  ConnectorDetail,
  ConnectorSwitchResult,
  CredentialStoreState,
  InstalledConnectorPackage,
  RuntimeConnection,
} from "../../../runtime/types";
import {
  buildSwitchRequest,
  canCommitSwitch,
  compatibleBearerProfiles,
  emptySwitchConfirmationDraft,
  isSwitchPlanStale,
  packageDefinitionOf,
  isMcpPackageProtocol,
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

interface ConnectorVersionSwitchModalProps {
  connectorId: string;
  connection: RuntimeConnection;
  credentialStore: CredentialStoreState;
  onCommitted: () => Promise<void> | void;
  onClose: () => void;
}

type SwitchMode = "upgrade" | "rollback";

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
      try {
        const connector = await client.getConnector(connectorId);
        const ref = packageDefinitionOf(connector.definition);
        if (!ref) {
          throw new Error(t("settings.connectors.version.notPackageInstance"));
        }
        const [installed, catalog] = await Promise.all([
          client.listConnectorPackages(),
          client.getConnectorCatalog(ref.id),
        ]);
        if (cancelled) return;
        const entry = catalog.connectors.find((item) => item.id === ref.id);
        setDetail(connector);
        setPackages(installed);
        setCatalogEntry(entry);
        const upgrades = upgradeTargets(ref.version, entry);
        const fallbacks = rollbackTargets(ref, installed);
        if (upgrades.length > 0) {
          setMode("upgrade");
          setSelectedTarget(upgrades[0].version);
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
  const upgradeOptions = upgradeTargets(currentVersion, catalogEntry);
  const rollbackOptions = rollbackTargets(detailPkg, packages);
  const bearerProfiles = compatibleBearerProfiles(credentialStore.profiles);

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
    currentInstalledPkg?.authType ?? plan?.diff.authChange?.from ?? null;
  const targetAuthType =
    mode === "upgrade"
      ? (upgradeOptions.find((entry) => entry.version === selectedTarget)?.authType ?? null)
      : (rollbackOptions.find((entry) => entry.version === selectedTarget)?.authType ?? null);
  const unsupportedAuth = unsupportedSwitchAuthType(currentAuthType, targetAuthType);
  // Transition guard: MCP stdio packages need plugin, permission, credential,
  // and binding confirmations this GUI cannot collect yet. Previews stay
  // read-only; commits are never sent for MCP packages.
  const currentProtocol = currentInstalledPkg?.protocol ?? null;
  const targetProtocol =
    mode === "upgrade"
      ? (upgradeOptions.find((entry) => entry.version === selectedTarget)?.protocol ?? null)
      : (rollbackOptions.find((entry) => entry.version === selectedTarget)?.protocol ?? null);
  const mcpInvolved =
    isMcpPackageProtocol(currentProtocol) || isMcpPackageProtocol(targetProtocol);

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
    const targets =
      next === "upgrade"
        ? upgradeTargets(currentVersion, catalogEntry).map((entry) => entry.version)
        : rollbackTargets(detailPkg, packages).map((entry) => entry.version);
    setSelectedTarget(targets[0] ?? "");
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
        diff: plan.diff,
        confirmations: plan.confirmationsRequired,
        draft: reviewedDraft,
        currentAuthType,
        targetAuthType,
      });
      if (mcpInvolved) {
        // Defense in depth: the confirm action is already disabled; a
        // confirming request is never sent for MCP packages.
        setCommitError(t("settings.connectors.version.mcpRejection"));
        return;
      }
      if (!request) {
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

  const required = requiredSwitchConfirmations(plan?.confirmationsRequired);
  const busy = planLoading || commitLoading;
  const canConfirm = Boolean(
    plan &&
      !plan.committed &&
      !unsupportedAuth &&
      !mcpInvolved &&
      canCommitSwitch(plan.confirmationsRequired, draft),
  );
  const targetOptions =
    mode === "upgrade"
      ? upgradeOptions.map((entry) => ({
          version: entry.version,
          label: `v${entry.version} · ${entry.authType} · ${entry.baseUrl}`,
        }))
      : rollbackOptions.map((entry) => ({
          version: entry.version,
          label: `v${entry.version} · ${entry.authType} · ${entry.baseUrl}`,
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

                {unsupportedAuth ? (
                  <div className="settings-error-banner">
                    {t("settings.connectors.version.unsupportedAuthRejection", {
                      authType: unsupportedAuth,
                    })}
                  </div>
                ) : null}
                {mcpInvolved ? (
                  <div className="settings-error-banner">
                    {t("settings.connectors.version.mcpRejection")}
                  </div>
                ) : null}

                <div className="settings-inline-actions">
                  <Button
                    type="button"
                    variant={mode === "upgrade" ? "accent" : "secondary"}
                    disabled={busy || upgradeOptions.length === 0}
                    onClick={() => selectMode("upgrade")}
                  >
                    {t("settings.connectors.version.upgradeHeading")}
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
                      ? t("settings.connectors.version.noUpgradeTargets")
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
                    {plan.diff.authChange ? (
                      <p>
                        {t("settings.connectors.version.authChange", {
                          from: plan.diff.authChange.from,
                          to: plan.diff.authChange.to,
                        })}
                      </p>
                    ) : null}

                    {plan.diff.operationsAdded.length > 0 ? (
                      <div>
                        <strong>{t("settings.connectors.version.operationsAdded")}</strong>
                        <ul>
                          {plan.diff.operationsAdded.map((operation) => (
                            <li key={`${operation.method} ${operation.path}`}>
                              <code>
                                {operation.method} {operation.path}
                              </code>
                            </li>
                          ))}
                        </ul>
                      </div>
                    ) : null}

                    {plan.diff.operationsRemoved.length > 0 ? (
                      <div>
                        <strong>{t("settings.connectors.version.operationsRemoved")}</strong>
                        <ul>
                          {plan.diff.operationsRemoved.map((operation) => (
                            <li key={`${operation.method} ${operation.path}`}>
                              <code>
                                {operation.method} {operation.path}
                              </code>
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
                              {t("settings.connectors.version.operationChangedLabel", {
                                operationId: change.operationId,
                                fields: change.fields.join(", "),
                              })}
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

                    {required.credential ? (
                      <label>
                        <span>{t("settings.connectors.version.credentialRequiredLabel")}</span>
                        <select
                          value={draft.credentialProfile}
                          disabled={busy}
                          onChange={(event) =>
                            updateDraft({ credentialProfile: event.target.value })
                          }
                        >
                          <option value="">{t("settings.connectors.catalog.selectProfileOption")}</option>
                          {bearerProfiles.map((profile) => (
                            <option key={profile.profile} value={profile.profile}>
                              {profile.profile}
                            </option>
                          ))}
                        </select>
                      </label>
                    ) : null}
                    {required.credential && bearerProfiles.length === 0 ? (
                      <p className="settings-muted">
                        {t("settings.connectors.version.noBearerProfiles")}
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
