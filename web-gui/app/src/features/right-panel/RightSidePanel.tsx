import { rememberPanelFileLocation } from "../../runtime/panel-preferences";
import { useCallback, useEffect, useLayoutEffect, useRef, useState, useSyncExternalStore } from "react";
import { createPortal } from "react-dom";
import { CONVERSATION_MIN, PANEL_MIN } from "./panel-layout";

import type { AgentSummary, RightPanelView, RuntimeConnection, SkillCatalogState, TaskDetailState, ToolExecutionDetailState, WorkItemDetailState, WorkItemSummary } from "../../runtime/types";
import type { AgentControlAction, AgentDeletionStatus } from "../../runtime/types";
import { getRuntimeTraceRevision, isRuntimeTraceEnabled, subscribeRuntimeTrace } from "../../runtime/runtime-trace";
import type { TaskSummary, TaskTargetRef } from "../../runtime/types";
import { ArrowLeft, Minimize2, X } from "lucide-react";
import { ActivityInspectorPanel, activityInspectorTitle } from "../inspector/ActivityInspectorPanel";
import { AgentConnectorManagerPanel } from "./AgentConnectorManagerPanel";
import { AgentWebhookManagerPanel, getWebhookConnectionSessionKey } from "./AgentWebhookManagerPanel";
import { AgentOverviewPanel, AgentSkillManagerPanel, ToolExecutionDetailPanel, WorkItemDetailPanel } from "./AgentOverviewPanel";
import { TaskDetailPanel } from "./TaskDetailPanel";
import { FileBrowserPanel, type FileBrowserSnapshot, type FileRevision } from "./FileBrowserPanel";
import { FloatingFileBrowser } from "./FloatingFileBrowser";
import { RuntimeTracePanel } from "./RuntimeTracePanel";
import { useTranslation } from "react-i18next";
import { useRuntimeStore } from "../../runtime/runtime-store";
import { refreshSelectedAgentResources } from "../../runtime/useSelectedAgentRefresh";
import { resolveWorkItemDetail } from "./object-detail-selection";

interface RightSidePanelProps {
  agent: AgentSummary;
  deletionStatus?: AgentDeletionStatus | null;
  connection: RuntimeConnection;
  skillCatalog?: SkillCatalogState;
  availableSkillCatalog?: SkillCatalogState;
  skillCatalogLoading?: boolean;
  availableSkillCatalogLoading?: boolean;
  skillCatalogError?: string;
  workItemDetailsById?: Record<string, WorkItemDetailState>;
  taskDetailsById?: Record<string, TaskDetailState>;
  toolExecutionDetailsById?: Record<string, ToolExecutionDetailState>;
  view?: RightPanelView;
  open: boolean;
  mode: "normal" | "expanded";
  full: boolean;
  width: number;
  onResize: (width: number, save?: boolean) => void;
  onToggleMode: () => void;
  onOpenWorkItemDetail: (workItem: WorkItemSummary) => void;
  onOpenTask: (task: TaskSummary) => void;
  onOpenConversation?: (target: TaskTargetRef) => void;
  onRefreshAgentSkills: () => void;
  onRefreshAvailableSkills: (options?: { force?: boolean }) => void;
  onEnableAgentSkill?: (name: string) => void;
  onDisableAgentSkill?: (name: string) => void;
  onOpenSkill: (skillId: string) => void;
  onOpenConnectorSettings?: () => void;
  onShowAgentOverview: () => void;
  onNavigateBack: () => void;
  onSelectView: (view: RightPanelView) => void;
  onBrowseFiles: (location: import("../../runtime/types").WorkspaceFileLocation) => void;
  onOpenPlanFile?: (location: import("../../runtime/types").WorkspaceFileLocation) => void;
  onControlAgent?: (action: AgentControlAction) => Promise<void>;
  onDeleteAgent?: () => Promise<void>;
  onRenameAgent?: (name: string) => Promise<void>;
  onClose: () => void;
}

export function isAgentHomeWorkspace(ws: { workspaceId: string; name?: string; anchor?: string }): boolean {
  return (
    ws.workspaceId.startsWith("agent_home:")
    || ws.name === "agent_home"
    || Boolean(ws.anchor?.includes("/.holon/agents/"))
  );
}

export interface ResolvedPrimaryWorkspace {
  workspaceId: string;
  name: string;
  branch?: string;
  path?: string;
  executionRootId?: string;
}

export function resolvePrimaryAgentWorkspace(agent: AgentSummary): ResolvedPrimaryWorkspace | null {
  const summary = agent.workspaceSummary;
  if (summary?.id) {
    return {
      workspaceId: summary.id,
      name: summary.name ?? (agent.workspace || summary.id),
      branch: summary.worktree?.branch,
      path: summary.worktree?.path ?? summary.executionRoot ?? summary.anchor,
      executionRootId: summary.executionRootId ?? undefined,
    };
  }
  const firstAttached = agent.attachedWorkspaces?.[0];
  if (!firstAttached) return null;
  return {
    workspaceId: firstAttached.workspaceId,
    name: firstAttached.name,
    path: firstAttached.anchor,
    executionRootId: firstAttached.executionRootId,
  };
}

export function RightSidePanel({
  agent,
  deletionStatus,
  connection,
  skillCatalog,
  availableSkillCatalog,
  skillCatalogLoading,
  availableSkillCatalogLoading,
  skillCatalogError,
  workItemDetailsById = {},
  taskDetailsById = {},
  toolExecutionDetailsById = {},
  view,
  open,
  mode,
  full,
  width,
  onResize,
  onToggleMode,
  onOpenWorkItemDetail,
  onOpenTask,
  onOpenConversation,
  onRefreshAgentSkills,
  onRefreshAvailableSkills,
  onEnableAgentSkill,
  onDisableAgentSkill,
  onOpenSkill,
  onOpenConnectorSettings,
  onShowAgentOverview,
  onNavigateBack,
  onSelectView,
  onBrowseFiles,
  onOpenPlanFile,
  onControlAgent,
  onDeleteAgent,
  onRenameAgent,
  onClose,
}: RightSidePanelProps) {
  const { t } = useTranslation();
  const resourceRefresh = useRuntimeStore((state) => state.sessionsByAgentId[agent.id]?.resourceRefresh);
  const discoveryIdentity = useRuntimeStore((state) => state.discovery?.identity);
  const connectionSessionKey = getWebhookConnectionSessionKey(connection, discoveryIdentity);
  useEffect(() => {
    if (open) refreshSelectedAgentResources(agent.id);
  }, [open, agent.id, agent.incarnation]);
  const panelRef = useRef<HTMLElement>(null);
  const [dragging, setDragging] = useState(false);
  const returnFocus = useRef<HTMLElement | null>(null);
  useLayoutEffect(() => {
    if (open) {
      const focused = document.activeElement;
      if (focused instanceof HTMLElement && !panelRef.current?.contains(focused)) returnFocus.current = focused;
      panelRef.current?.focus({ preventScroll: true });
    } else if (returnFocus.current?.isConnected) {
      returnFocus.current.focus({ preventScroll: true });
    } else if (returnFocus.current) {
      document.querySelector<HTMLTextAreaElement>(".composer textarea")?.focus({ preventScroll: true });
    }
  }, [open]);
  useLayoutEffect(() => {
    if (full && !panelRef.current?.contains(document.activeElement)) panelRef.current?.focus({ preventScroll: true });
  }, [full]);

  const startResize = useCallback(
    (e: React.MouseEvent) => {
      e.preventDefault();
      setDragging(true);
      const startX = e.clientX;
      const startWidth = width;
      let finalWidth = startWidth;
      const onMove = (ev: MouseEvent) => {
        const delta = startX - ev.clientX;
        finalWidth = Math.max(PANEL_MIN, Math.min(window.innerWidth - 72 - CONVERSATION_MIN, startWidth + delta));
        onResize(finalWidth);
      };
      const onUp = () => {
        setDragging(false);
        onResize(finalWidth, true);
        document.removeEventListener("mousemove", onMove);
        document.removeEventListener("mouseup", onUp);
      };
      document.addEventListener("mousemove", onMove);
      document.addEventListener("mouseup", onUp);
    },
    [onResize, width],
  );

  // Global shortcuts while the panel is open: Cmd/Ctrl+. toggles the expanded
  // overlay; Escape steps down the ladder expanded -> normal -> closed.
  useEffect(() => {
    if (!open) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.isComposing) return;
      if ((event.metaKey || event.ctrlKey) && event.key === ".") {
        event.preventDefault();
        onToggleMode();
        return;
      }
      if (event.key !== "Escape") return;
      // Let dialogs (e.g. modals) consume Escape first.
      if (document.querySelector('[role="dialog"]')) return;
      event.preventDefault();
      if (mode === "expanded") {
        onToggleMode();
      } else {
        onClose();
      }
    };
    document.addEventListener("keydown", onKeyDown);
    return () => document.removeEventListener("keydown", onKeyDown);
  }, [open, mode, onToggleMode, onClose]);

  const [showSkillManager, setShowSkillManager] = useState(false);
  const [showConnectorManager, setShowConnectorManager] = useState(false);
  const [showWebhookManager, setShowWebhookManager] = useState(false);
  const [showRuntimeTrace, setShowRuntimeTrace] = useState(false);
  useSyncExternalStore(subscribeRuntimeTrace, getRuntimeTraceRevision, getRuntimeTraceRevision);
  const runtimeTraceEnabled = isRuntimeTraceEnabled();
  const activeView = view?.agentId === agent.id ? view : { kind: "agent_overview" as const, agentId: agent.id };
  const lastFile = useRef<Extract<RightPanelView, { kind: "file_browser" }>>(undefined);
  const lastDetail = useRef<RightPanelView>(undefined);
  const fileSnapshots = useRef(new Map<string, FileBrowserSnapshot>());
  const [floatingFileBrowserOpen, setFloatingFileBrowserOpen] = useState(false);
  const floatingFileInitial = useRef<{
    workspaceId: string; executionRootId?: string; initialPath?: string; initialFilePath?: string; fragment?: string;
  } | null>(null);
  const floatingFileSnapshot = useRef<FileBrowserSnapshot | null>(null);
  const [fileTitle, setFileTitle] = useState<{ viewKey: string; path?: string }>();
  const bodyRef = useRef<HTMLDivElement>(null);
  const fileBackAction = useRef<(() => void) | null>(null);
  const bodyPositions = useRef(new Map<string, { top: number; expanded: boolean[] }>());
  const viewKey = JSON.stringify(activeView.kind === "file_browser" ? activeView : {
    kind: activeView.kind,
    id: activeView.kind === "tool_execution_detail" ? activeView.toolExecutionId
      : activeView.kind === "task_detail" ? activeView.task.id
      : activeView.kind === "work_item_detail" ? activeView.workItem.id
      : activeView.kind === "activity_inspector" ? activeView.activity.id : agent.id,
  });
  useLayoutEffect(() => {
    if (activeView.kind === "file_browser") lastFile.current = activeView;
    else if (activeView.kind !== "agent_overview") lastDetail.current = activeView;
  }, [activeView]);
  useLayoutEffect(() => {
    const node = bodyRef.current;
    if (!node || !open) return;
    const restore = bodyPositions.current.get(viewKey);
    node.scrollTop = restore?.top ?? 0;
    node.querySelectorAll("details").forEach((item, i) => { if (restore?.expanded[i] !== undefined) item.open = restore.expanded[i]; });
    return () => {
      bodyPositions.current.set(viewKey, { top: node.scrollTop, expanded: Array.from(node.querySelectorAll("details"), (item) => item.open) });
      if (bodyPositions.current.size > 32) bodyPositions.current.delete(bodyPositions.current.keys().next().value!);
    };
  }, [viewKey, open]);
  const workspace = agent.workspaceSummary;
  const workspaces = agent.attachedWorkspaces?.length
    ? agent.attachedWorkspaces
    : workspace?.id
      ? [{ workspaceId: workspace.id, name: workspace.name ?? workspace.id, anchor: workspace.anchor, executionRootId: workspace.executionRootId ?? undefined }]
      : [];
  const projectWorkspaces = workspaces.filter((ws) => !isAgentHomeWorkspace(ws));
  const homeWorkspaces = workspaces.filter((ws) => isAgentHomeWorkspace(ws));
  const openFiles = () => {
    if (lastFile.current) {
      onSelectView(lastFile.current);
      return;
    }
    const primaryWs = resolvePrimaryAgentWorkspace(agent);
    if (primaryWs) {
      onBrowseFiles({ workspaceId: primaryWs.workspaceId, path: "", executionRootId: primaryWs.executionRootId });
    }
  };
  const openFloatingFileBrowser = () => {
    if (activeView.kind !== "file_browser") return;
    const prior = floatingFileInitial.current;
    // Reopening the same workspace keeps the floating window's own position; a
    // new target restarts from the panel's current file or directory.
    if (!prior || prior.workspaceId !== activeView.workspaceId
      || (prior.executionRootId ?? null) !== (activeView.executionRootId ?? null)) {
      const snapshot = fileSnapshots.current.get(viewKey);
      floatingFileInitial.current = {
        workspaceId: activeView.workspaceId,
        executionRootId: activeView.executionRootId,
        initialPath: snapshot?.currentPath ?? activeView.initialPath,
        initialFilePath: snapshot?.selectedFile?.path ?? activeView.initialFilePath,
        fragment: snapshot?.selectedFile ? snapshot.fragment : activeView.fragment,
      };
      floatingFileSnapshot.current = null;
    }
    setFloatingFileBrowserOpen(true);
  };
  const skillManagerActive = activeView.kind === "agent_overview" && showSkillManager;
  const connectorManagerActive = activeView.kind === "agent_overview" && showConnectorManager;
  const webhookManagerActive = activeView.kind === "agent_overview" && showWebhookManager;
  const runtimeTraceActive = activeView.kind === "agent_overview" && showRuntimeTrace && runtimeTraceEnabled;
  const isDetailView = activeView.kind !== "agent_overview" && activeView.kind !== "file_browser";
  const isOverviewRoot = activeView.kind === "agent_overview" && !skillManagerActive && !connectorManagerActive && !webhookManagerActive && !runtimeTraceActive;
  const title =
    runtimeTraceActive
      ? t("runtimeTrace.title")
      : skillManagerActive
      ? t("rightPanel.manageSkills")
      : connectorManagerActive
      ? t("rightPanel.connectors.managerTitle")
      : webhookManagerActive
      ? t("rightPanel.webhooks.managerTitle")
      : activeView.kind === "activity_inspector"
      ? activityInspectorTitle(activeView.activity)
      : activeView.kind === "work_item_detail"
        ? t("rightPanel.workItemDetail")
        : activeView.kind === "task_detail"
          ? t("rightPanel.taskDetail")
          : activeView.kind === "tool_execution_detail"
            ? (toolExecutionDetailsById[activeView.toolExecutionId]?.toolExecution?.tool_name ?? activeView.toolName ?? t("inspector.toolExecution"))
          : activeView.kind === "file_browser"
            ? ((fileTitle?.viewKey === viewKey ? fileTitle.path : activeView.initialFilePath)?.split("/").pop() ?? t("rightPanel.fileBrowser"))
          : t("rightPanel.agentOverview");
  const detailState = activeView.kind === "work_item_detail" ? workItemDetailsById[activeView.workItem.id] : undefined;
  const listReadId = useRuntimeStore((state) => state.sessionsByAgentId[agent.id]?.resourceRefresh?.state?.dataRequestId);
  const listedWorkItem = activeView.kind === "work_item_detail"
    ? agent.workItems?.find((wi) => wi.id === activeView.workItem.id)
    : undefined;
  const detailWorkItem = activeView.kind === "work_item_detail"
    ? resolveWorkItemDetail(activeView.workItem, listedWorkItem, detailState, listReadId) : undefined;
  // The file view refreshes only its visible plan's descriptor.
  const planFileRevisions = activeView.kind === "file_browser"
    ? [...new Set([...Object.keys(workItemDetailsById), ...(agent.workItems ?? []).map((item) => item.id)])].flatMap((id): FileRevision[] => {
        const listed = agent.workItems?.find((item) => item.id === id);
        const detail = workItemDetailsById[id];
        const fallback = listed ?? detail?.workItem;
        const plan = fallback ? resolveWorkItemDetail(fallback, listed, detail, listReadId).planArtifact : undefined;
        return plan?.hash && plan.workspaceId && plan.relativePath
          ? [{ workspaceId: plan.workspaceId, path: plan.relativePath, hash: plan.hash, workItemId: id }]
          : [];
      })
    : undefined;
  const taskDetailState = activeView.kind === "task_detail" ? taskDetailsById[activeView.task.id] ?? activeView.detailState : undefined;
  const toolExecutionDetailState = activeView.kind === "tool_execution_detail"
    ? toolExecutionDetailsById[activeView.toolExecutionId] ?? activeView.detailState
    : undefined;
  const refreshDetail = () => {
    if (refreshSelectedAgentResources(agent.id)) return;
    const store = useRuntimeStore.getState();
    if (activeView.kind === "work_item_detail") void store.loadAgentWorkItemDetail(agent.id, activeView.workItem.id, { force: true });
    if (activeView.kind === "tool_execution_detail") void store.loadAgentToolExecutionDetail(agent.id, activeView.toolExecutionId, undefined, undefined, { force: true });
  };

  useEffect(() => {
    setShowSkillManager(false);
    setShowConnectorManager(false);
    setShowWebhookManager(false);
    setShowRuntimeTrace(false);
  }, [agent.id, activeView.kind, connectionSessionKey]);

  useEffect(() => {
    if (!runtimeTraceEnabled) setShowRuntimeTrace(false);
  }, [runtimeTraceEnabled]);

  const openSkillManager = () => {
    setShowConnectorManager(false);
    setShowWebhookManager(false);
    setShowSkillManager(true);
    onRefreshAvailableSkills({ force: false });
  };

  const openConnectorManager = () => {
    setShowSkillManager(false);
    setShowWebhookManager(false);
    setShowConnectorManager(true);
  };

  const openWebhookManager = () => {
    setShowSkillManager(false);
    setShowConnectorManager(false);
    setShowWebhookManager(true);
  };

  return (
    <aside className="side-panel" data-mode={mode} data-full={full} tabIndex={-1} aria-label={t("rightPanel.contextPanel")} hidden={!open} ref={panelRef}>
      {open && !full ? (
        <div className="panel-resizer" role="separator" aria-orientation="vertical" aria-label={t("rightPanel.resizePanel")} tabIndex={0}
          aria-valuenow={width} aria-valuemin={PANEL_MIN} aria-valuemax={Math.max(PANEL_MIN, window.innerWidth - 72 - CONVERSATION_MIN)}
          onKeyDown={(e) => { if (e.key === "ArrowLeft" || e.key === "ArrowRight") { e.preventDefault(); onResize(Math.max(PANEL_MIN, Math.min(window.innerWidth - 72 - CONVERSATION_MIN, width + (e.key === "ArrowLeft" ? 32 : -32))), true); } }}
          data-dragging={dragging} onMouseDown={startResize} onDoubleClick={onToggleMode} />
      ) : null}
      <header className="panel-header">
        <div className="panel-topbar">
          <nav className="panel-sections" aria-label={t("rightPanel.contextPanel")}>
            <button
              type="button"
              data-panel-tab="overview"
              aria-current={isOverviewRoot ? "page" : undefined}
              onClick={() => {
                setShowSkillManager(false);
                setShowConnectorManager(false);
                setShowWebhookManager(false);
                setShowRuntimeTrace(false);
                onShowAgentOverview();
              }}
            >
              <span>{t("rightPanel.overviewTab")}</span>
            </button>
            <button
              type="button"
              data-panel-tab="files"
              aria-current={activeView.kind === "file_browser" ? "page" : undefined}
              disabled={!lastFile.current && !workspaces.length}
              onClick={() => {
                setShowSkillManager(false);
                setShowConnectorManager(false);
                setShowWebhookManager(false);
                setShowRuntimeTrace(false);
                openFiles();
              }}
            >
              <span>{t("fileBrowser.files")}</span>
            </button>
            {isDetailView || Boolean(lastDetail.current) ? (
              <button
                type="button"
                data-panel-tab="details"
                aria-current={isDetailView ? "page" : undefined}
                onClick={() => {
                  if (lastDetail.current) onSelectView(lastDetail.current);
                }}
              >
                <span>{t("rightPanel.detailTab")}</span>
              </button>
            ) : null}
          </nav>
          <div className="panel-actions">
            {full ? <button type="button" onClick={onClose}>{t("rightPanel.backToConversation")}</button> : null}
            {activeView.kind === "agent_overview" && runtimeTraceEnabled ? (
              <button
                type="button"
                aria-label={t("runtimeTrace.open")}
                onClick={() => {
                  setShowSkillManager(false);
                  setShowConnectorManager(false);
                  setShowWebhookManager(false);
                  setShowRuntimeTrace((current) => !current);
                }}
              >
                {runtimeTraceActive ? t("rightPanel.agentOverview") : t("runtimeTrace.shortTitle")}
              </button>
            ) : null}
            {mode === "expanded" ? (
              <button
                type="button"
                aria-label={t("rightPanel.restorePanel")}
                title={t("rightPanel.restorePanel")}
                onClick={onToggleMode}
              >
                <Minimize2 size={14} aria-hidden="true" />
              </button>
            ) : null}
            <button type="button" aria-label={t("panel.closePanel")} onClick={onClose}>
              <X size={16} aria-hidden="true" />
            </button>
          </div>
        </div>
        {!isOverviewRoot ? (
          <div className="panel-subhead">
            <button
              type="button"
              className="panel-back-btn"
              aria-label={t("rightPanel.backToSource")}
              title={t("rightPanel.backToSource")}
              onClick={() => {
                setShowSkillManager(false);
                setShowConnectorManager(false);
                setShowWebhookManager(false);
                setShowRuntimeTrace(false);
                if (activeView.kind === "file_browser" && fileBackAction.current) fileBackAction.current();
                else onNavigateBack();
              }}
            >
              <ArrowLeft size={15} />
            </button>
            <strong>{title}</strong>
          </div>
        ) : null}
      </header>
      {open && (["state", "workItems"] as const).map((resource) => {
        const status = resourceRefresh?.[resource];
        return status?.stale ? (
          <p className="detail-error" role="status" key={resource} title={status.error}>
            {t(resource === "state" ? "rightPanel.stateRefreshStale" : "rightPanel.workItemsRefreshStale")}
            {status.lastSuccessAt !== undefined ? ` · ${new Date(status.lastSuccessAt).toLocaleTimeString()}` : ""}
          </p>
        ) : null;
      })}
      <div className="panel-body" ref={bodyRef} key={viewKey}>
        {open && (runtimeTraceActive ? (
          <RuntimeTracePanel agentId={agent.id} connection={connection} />
        ) : skillManagerActive ? (
          <AgentSkillManagerPanel
            skillCatalog={skillCatalog}
            availableSkillCatalog={availableSkillCatalog}
            skillCatalogLoading={skillCatalogLoading}
            availableSkillCatalogLoading={availableSkillCatalogLoading}
            onRefreshAvailableSkills={() => onRefreshAvailableSkills()}
            onEnableAgentSkill={onEnableAgentSkill}
          />
        ) : connectorManagerActive ? (
          <AgentConnectorManagerPanel
            key={`${connectionSessionKey}::${agent.id}`}
            agentId={agent.id}
            connection={connection}
            onOpenConnectorSettings={onOpenConnectorSettings}
          />
        ) : webhookManagerActive ? (
          <AgentWebhookManagerPanel
            key={`${connectionSessionKey}::${agent.id}`}
            agentId={agent.id}
            connection={connection}
          />
        ) : activeView.kind === "activity_inspector" ? (
          <ActivityInspectorPanel activity={activeView.activity} detailState={activeView.detailState} />
        ) : activeView.kind === "work_item_detail" && detailWorkItem ? (
          <div className="inspector-stack">
            <WorkItemDetailPanel workItem={detailWorkItem} detailState={detailState} onOpenPlanFile={onOpenPlanFile} onRefresh={refreshDetail} />
          </div>
        ) : activeView.kind === "task_detail" ? (
          <div className="inspector-stack">
            <TaskDetailPanel
              task={agent.tasks?.find((task) => task.id === activeView.task.id) ?? activeView.task}
              detailState={taskDetailState}
              agentId={agent.id}
              onOpenWorkItem={onOpenWorkItemDetail}
              onOpenConversation={onOpenConversation}
            />
          </div>
        ) : activeView.kind === "tool_execution_detail" ? (
          <div className="inspector-stack">
            <ToolExecutionDetailPanel toolExecutionId={activeView.toolExecutionId} toolName={activeView.toolName} detailState={toolExecutionDetailState} relatedStateObjectRef={activeView.relatedStateObjectRef} onOpenWorkItem={onOpenWorkItemDetail} onOpenTask={onOpenTask} onBrowseFiles={onBrowseFiles} onRefresh={refreshDetail} />
          </div>
        ) : activeView.kind === "file_browser" ? (
          <FileBrowserPanel
            backActionRef={fileBackAction}
            workspaceControl={
              activeView.kind === "file_browser" && workspaces.length > 1 ? (
                <select
                  className="panel-workspace-select"
                  aria-label={t("rightPanel.workspaces")}
                  value={JSON.stringify([activeView.workspaceId, activeView.executionRootId ?? null])}
                  onChange={(event) => {
                    const selected = workspaces.find(
                      (ws) => JSON.stringify([ws.workspaceId, ws.executionRootId ?? null]) === event.target.value,
                    );
                    if (selected) {
                      onBrowseFiles({
                        workspaceId: selected.workspaceId,
                        path: "",
                        executionRootId: selected.executionRootId,
                      });
                    }
                  }}
                >
                  {projectWorkspaces.length > 0 && homeWorkspaces.length > 0 ? (
                    <>
                      <optgroup label={t("rightPanel.projectWorkspaces")}>
                        {projectWorkspaces.map((ws) => (
                          <option
                            key={JSON.stringify([ws.workspaceId, ws.executionRootId ?? null])}
                            value={JSON.stringify([ws.workspaceId, ws.executionRootId ?? null])}
                          >
                            {ws.name}
                            {workspaces.filter((other) => other.workspaceId === ws.workspaceId).length > 1
                              ? ` · ${ws.executionRootId ?? "root"}`
                              : ""}
                          </option>
                        ))}
                      </optgroup>
                      <optgroup label={t("rightPanel.agentHomeWorkspaces")}>
                        {homeWorkspaces.map((ws) => (
                          <option
                            key={JSON.stringify([ws.workspaceId, ws.executionRootId ?? null])}
                            value={JSON.stringify([ws.workspaceId, ws.executionRootId ?? null])}
                          >
                            {ws.name}
                          </option>
                        ))}
                      </optgroup>
                    </>
                  ) : (
                    workspaces.map((ws) => (
                      <option
                        key={JSON.stringify([ws.workspaceId, ws.executionRootId ?? null])}
                        value={JSON.stringify([ws.workspaceId, ws.executionRootId ?? null])}
                      >
                        {ws.name}
                        {workspaces.filter((other) => other.workspaceId === ws.workspaceId).length > 1
                          ? ` · ${ws.executionRootId ?? "root"}`
                          : ""}
                      </option>
                    ))
                  )}
                </select>
              ) : null
            }
            key={viewKey}
            agentId={agent.id}
            workspaceId={activeView.workspaceId}
            executionRootId={activeView.executionRootId}
            initialPath={activeView.initialPath}
            initialFilePath={activeView.initialFilePath}
            initialFragment={activeView.fragment}
            workspaceLabel={workspaces.find((ws) => ws.workspaceId === activeView.workspaceId)?.name}
            onClose={onNavigateBack}
            onOpenFloating={openFloatingFileBrowser}
            snapshot={fileSnapshots.current.get(viewKey)}
            onSnapshot={(snapshot) => {
              if (snapshot.selectedFile?.loading || !snapshot.listing) return;
              rememberPanelFileLocation({
                ...activeView,
                initialPath: snapshot.currentPath,
                initialFilePath: snapshot.selectedFile?.path,
                fragment: snapshot.fragment,
              });
              if (fileTitle?.viewKey !== viewKey || fileTitle.path !== snapshot.selectedFile?.path) {
                setFileTitle({ viewKey, path: snapshot.selectedFile?.path });
              }
              fileSnapshots.current.delete(viewKey);
              fileSnapshots.current.set(viewKey, snapshot);
              while (fileSnapshots.current.size > 6) fileSnapshots.current.delete(fileSnapshots.current.keys().next().value!);
            }}
            fileRevisions={planFileRevisions}
          />
        ) : (
          <AgentOverviewPanel
            agent={agent}
            deletionStatus={deletionStatus}
            skillCatalog={skillCatalog}
            availableSkillCatalog={availableSkillCatalog}
            skillCatalogLoading={skillCatalogLoading}
            skillCatalogError={skillCatalogError}
            onOpenWorkItemDetail={onOpenWorkItemDetail}
            onOpenTask={onOpenTask}
            onOpenConversation={onOpenConversation}
            onRefreshAgentSkills={onRefreshAgentSkills}
            onDisableAgentSkill={onDisableAgentSkill}
            onOpenSkill={onOpenSkill}
            onOpenSkillManager={openSkillManager}
            connection={connection}
            onOpenConnectorManager={openConnectorManager}
            onOpenWebhookManager={openWebhookManager}
            onOpenConnectorSettings={onOpenConnectorSettings}
            onBrowseFiles={onBrowseFiles}
            onControlAgent={onControlAgent}
            onDeleteAgent={onDeleteAgent}
            onRenameAgent={onRenameAgent}
          />
        ))}
      </div>
      {floatingFileBrowserOpen && floatingFileInitial.current ? createPortal(
        <FloatingFileBrowser
          agentId={agent.id}
          workspaceId={floatingFileInitial.current.workspaceId}
          executionRootId={floatingFileInitial.current.executionRootId}
          initialPath={floatingFileInitial.current.initialPath}
          initialFilePath={floatingFileInitial.current.initialFilePath}
          initialFragment={floatingFileInitial.current.fragment}
          workspaceLabel={workspaces.find((ws) => ws.workspaceId === floatingFileInitial.current!.workspaceId)?.name}
          snapshot={floatingFileSnapshot.current ?? undefined}
          onSnapshot={(snapshot) => {
            // A pending selection stays the restore target: the reopened
            // browser reads the file again instead of reviving the read that
            // was interrupted when the window closed.
            if (!snapshot.listing) return;
            floatingFileSnapshot.current = snapshot;
          }}
          fileRevisions={planFileRevisions}
          onClose={() => setFloatingFileBrowserOpen(false)}
        />,
        document.body,
      ) : null}
    </aside>
  );
}
