import { connectionLocation } from "../runtime/connection-location";
import { agentAvatarResources } from "../runtime/agent-avatar-resources";
import type { AgentCreationResult, AgentDriverOverride } from "../runtime/agent-creation";
import { CreateAgentDriverFields } from "./CreateAgentDriverFields";
import { shouldDismissAgentCreation } from "../runtime/agent-creation-dismiss";
import { BLANK_AGENT_TEMPLATE, canSubmitCreateAgent, resolveCreateAgentTemplate } from "./create-agent-template";
import { HeaderPendingReminder } from "./HeaderPendingReminder";
import { AgentCreationError, AgentCreationStatus } from "../features/agent/AgentCreationFeedback";
import { useCopyText } from "../components/ClipboardProvider";
import { NotificationCenter } from "../features/notifications/NotificationCenter";
import { runtimeNotificationSync, useRuntimeNotifications } from "../runtime/runtime-notifications";
import { clearConversationCaches } from "../runtime/conversation-cache-lifecycle";
import { useI18nSettings } from "../i18n";
import { initialResponseLanguage } from "../runtime/initial-language";
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore, type CSSProperties } from "react";
import type { TFunction } from "i18next";
import { useTranslation } from "react-i18next";
import {
  ArrowLeft,
  Boxes,
  ChevronDown,
  ChevronLeft,
  ChevronRight,
  ChevronUp,
  Command,
  Copy,
  Check,
  Folder,
  Keyboard,
  LayoutDashboard,
  LayoutTemplate,
  Library,
  LoaderCircle,
  LogOut,
  Menu,
  PanelRight,
  RefreshCw,
  Search as SearchIcon,
  Settings as SettingsIcon,
  type LucideIcon,
} from "lucide-react";
import {
  buildSidebarRosterModel,
  deriveSidebarSubtreeState,
  resolveAgentDisplayName,
  resolveSidebarAgentRootId,
  SIDEBAR_SUBAGENT_INITIAL_LIMIT,
  SIDEBAR_SUBAGENT_LOAD_STEP,
} from "./sidebar-roster";
import { isAgentRenameable } from "../features/right-panel/agent-rename";

import holonMarkUrl from "../assets/holon-mark.png";
import { AgentPage } from "../features/agent/AgentPage";
import { HistoryOnlyAgentPage } from "../features/agent/HistoryOnlyAgentPage";
import type { ConversationNavigation } from "../features/agent/conversation-location";
import { setConversationNavigationActive } from "../runtime/conversation-scope-store";
import { OnboardingModal } from "../features/onboarding/OnboardingModal";
import { setupIsReady } from "../features/onboarding/SetupStatusCard";
import { FilePreviewPage } from "../features/right-panel/FilePreviewPage";
import { DeviceAuthPage } from "../features/auth/DeviceAuthPage";
import { LoginPage } from "../features/auth/LoginPage";
import { Button } from "../components/ui/Button";
import { AgentAvatar } from "../components/ui/AgentAvatar";
import { EmptyState } from "../components/ui/EmptyState";
import { AgentStatusIndicator, StatusBadge } from "../components/ui/StatusChip";
import { DashboardPage } from "../features/dashboard/DashboardPage";
import { RightSidePanel, resolvePrimaryAgentWorkspace } from "../features/right-panel/RightSidePanel";
import { AgentOverviewPlaceholder } from "../features/right-panel/AgentOverviewPlaceholder";
import { usePanelLayout } from "../features/right-panel/usePanelLayout";
import { NAV_WIDTH, PANEL_DEFAULT, panelLayout as computePanelLayout } from "../features/right-panel/panel-layout";
import {
  ALL_WORKSPACES_FILTER,
  agentMatchesWorkspaceFilter,
  buildWorkspaceFilterOptions,
} from "../lib/agent-workspaces";
import { SearchPage } from "../features/search/SearchPage";
import { QuickSwitcherModal } from "../features/shortcuts/QuickSwitcherModal";
import { ShortcutHelpModal } from "../features/shortcuts/ShortcutHelpModal";
import { SettingsPage } from "../features/settings/SettingsPage";
import {
  flattenSidebarNavigableAgents,
  formatShortcutHint,
  hasOpenDialog,
  isApplePlatform,
  isImeComposing,
  matchGlobalShortcut,
  readRecentAgentIds,
  recordRecentAgentId,
  stepAgentSelection,
  stepAttentionAgentSelection,
} from "../lib/keyboard-shortcuts";
import {
  readSettingsTab,
  rememberSettingsTab,
  SETTINGS_TAB_LABEL_KEYS,
  type SettingsTabKey,
} from "../features/settings/settings-preferences";
import { SkillDetailPage, SkillsPage } from "../features/skills/SkillsPage";
import { TemplateDetailPage, TemplatesPage } from "../features/templates/TemplatesPage";
import { deriveAgentAvatarExpression, deriveAgentDisplayStatus, type AgentDisplayStatus } from "../runtime/agent-status";
import {
  getRuntimeTraceRevision,
  isRuntimeTraceEnabled,
  subscribeRuntimeTrace,
} from "../runtime/runtime-trace";
import { selectSelectedAgent } from "../runtime/runtime-selectors";
import {
  clearStoredRuntimeConnectionToken,
  skillDetailCacheKey,
  useRuntimeStore,
} from "../runtime/runtime-store";
import { useAgentDetail } from "../runtime/useAgentDetail";
import { useAgentAccess, type AgentAccessStatus } from "../runtime/useAgentAccess";
import { useConversationSession } from "../runtime/useConversationSession";
import { useSelectedAgentRefresh } from "../runtime/useSelectedAgentRefresh";
import { useRuntimeDashboard } from "../runtime/useRuntimeDashboard";
import { useRosterHintStream } from "../runtime/useRosterHintStream";
import type { AgentSummary, RouteKey, RuntimeConnection, RuntimeSearchOptions } from "../runtime/types";
import { truncateToWidth } from "../lib/utils";
import { isPlainLeftClick, pathForRoute, pushBrowserRoute, replaceBrowserRoute, routeFromLocation, searchQueryForLocation } from "./routes";

const primaryGlobalRoutes: Array<{ key: RouteKey; activeRoutes: RouteKey[]; labelKey: string; icon: LucideIcon }> = [
  { key: "dashboard", activeRoutes: ["dashboard"], labelKey: "nav.dashboard", icon: LayoutDashboard },
  { key: "search", activeRoutes: ["search"], labelKey: "nav.search", icon: SearchIcon },
];

const APP_WINDOW_TITLE = "Holon";

function sidebarAgentDomId(agentId: string): string {
  return `sidebar-agent-${encodeURIComponent(agentId).replace(/%/g, "_")}`;
}

// Keep the optional work objective compact below the agent name.
// 40 units ~= 40 latin or 20 CJK glyphs at the 11px meta font.
const AGENT_ROW_SUMMARY_MAX_WIDTH = 40;

export function App() {
  const { bootstrap, loading, refresh } = useRuntimeDashboard();
  useRosterHintStream();
  const discovery = useRuntimeStore((state) => state.discovery);
  const previousPanelIdentity = useRef<string | undefined>(undefined);
  const [panelScopeGeneration, setPanelScopeGeneration] = useState(0);
  const panelIdentity = discovery.identity ? JSON.stringify(discovery.identity) : undefined;
  useLayoutEffect(() => {
    // Initial discovery adopts the already-open local UI. A subsequent scope
    // replacement must discard cached file content before the next paint.
    if (panelIdentity && previousPanelIdentity.current && panelIdentity !== previousPanelIdentity.current) {
      setPanelScopeGeneration((generation) => generation + 1);
    }
    if (panelIdentity) previousPanelIdentity.current = panelIdentity;
  }, [panelIdentity]);
  const { t } = useTranslation();
  const { languageMode } = useI18nSettings();
  useSyncExternalStore(subscribeRuntimeTrace, getRuntimeTraceRevision, getRuntimeTraceRevision);
  const developerDiagnosticsEnabled = isRuntimeTraceEnabled();
  const [showOnboardingModal, setShowOnboardingModal] = useState(false);
  const [activeSettingsTab, setActiveSettingsTab] = useState<SettingsTabKey>(() =>
    readSettingsTab(window.location.search),
  );
  const [onboardingSuspended, setOnboardingSuspended] = useState(false);
  const [setupTarget, setSetupTarget] = useState<{ action: string; provider: string | null }>();
  const [showCreateAgentModal, setShowCreateAgentModal] = useState(false);
  const [createAgentId, setCreateAgentId] = useState("");
  const [createAgentName, setCreateAgentName] = useState("");
  const [createAgentTemplate, setCreateAgentTemplate] = useState("");
  const [createAgentDriver, setCreateAgentDriver] = useState<AgentDriverOverride>();
  useLayoutEffect(() => {
    if (!showCreateAgentModal) setCreateAgentDriver(undefined);
  }, [showCreateAgentModal]);
  const [createAgentError, setCreateAgentError] = useState<AgentCreationResult>();
  const [createAgentBusy, setCreateAgentBusy] = useState(false);
  const createAgentSubmitting = useRef(false);
  const [agentFilter, setAgentFilter] = useState("");
  const [sidebarFilterActiveIndex, setSidebarFilterActiveIndex] = useState(0);
  const [sidebarFilterFocused, setSidebarFilterFocused] = useState(false);
  const [sidebarFilterKeyNav, setSidebarFilterKeyNav] = useState(false);
  const agentFilterInputRef = useRef<HTMLInputElement>(null);
  const [quickSwitcherOpen, setQuickSwitcherOpen] = useState(false);
  const [shortcutHelpOpen, setShortcutHelpOpen] = useState(false);
  const [recentAgentIds, setRecentAgentIds] = useState<string[]>(() => readRecentAgentIds());
  const [composerFocusRequest, setComposerFocusRequest] = useState<{ agentId: string; nonce: number } | undefined>();
  const [externalSearchQuery, setExternalSearchQuery] = useState<{ text: string; nonce: number } | undefined>();
  const externalSearchNonceRef = useRef(0);
  const applePlatform = useMemo(() => isApplePlatform(), []);
  const [sidebarWorkspaceFilter, setSidebarWorkspaceFilter] = useState(ALL_WORKSPACES_FILTER);
  const [subtreeOpenByRootId, setSubtreeOpenByRootId] = useState<Record<string, boolean>>({});
  const [subagentLimitByRootId, setSubagentLimitByRootId] = useState<Record<string, number>>({});
  const [mobileNavOpen, setMobileNavOpen] = useState(false);
  const agentListRef = useRef<HTMLDivElement>(null);
  const route = useRuntimeStore((state) => state.route);
  const navigationRequestId = useRef(0);
  const searchRouteQuery = useRef<Record<string, string | undefined>>({});
  const [agentNavigation, setAgentNavigation] = useState<{ agentId: string; navigation: ConversationNavigation } | null>(() => {
    const initial = routeFromLocation(window.location);
    return initial.agentId && (initial.sourceRef || initial.eventSeq)
      ? { agentId: initial.agentId, navigation: { requestId: 0, sourceRef: initial.sourceRef, eventSeq: initial.eventSeq, runtimeId: initial.runtimeId } }
      : null;
  });
  const selectedAgentId = useRuntimeStore((state) => state.selectedAgentId);
  const selectedSkillId = useRuntimeStore((state) => state.selectedSkillId);
  const selectedSkillAgentId = useRuntimeStore((state) => state.selectedSkillAgentId);
  const selectedTemplateId = useRuntimeStore((state) => state.selectedTemplateId);
  const rightPanelOpen = useRuntimeStore((state) => state.rightPanelOpen);
  const rightPanelView = useRuntimeStore((state) => state.rightPanelView);
  const rightPanelMode = useRuntimeStore((state) => state.rightPanelMode);
  const toggleRightPanelExpanded = useRuntimeStore((state) => state.toggleRightPanelExpanded);
  const navPreference = useRuntimeStore((state) => state.navCollapsed);
  const effectiveRightPanelOpen = route === "agent" && rightPanelOpen;
  const panelLayout = usePanelLayout(effectiveRightPanelOpen, rightPanelMode === "expanded", navPreference);
  const navCollapsed = panelLayout.navCollapsed;
  const setRoute = useRuntimeStore((state) => state.setRoute);
  const openAgent = useRuntimeStore((state) => state.openAgent);
  const markAgentConversationRead = useRuntimeStore((state) => state.markAgentConversationRead);
  const openSkill = useRuntimeStore((state) => state.openSkill);
  const openTemplate = useRuntimeStore((state) => state.openTemplate);
  const setRightPanelOpen = useRuntimeStore((state) => state.setRightPanelOpen);
  const inspectActivity = useRuntimeStore((state) => state.inspectActivity);
  const fetchAgentMessageText = useRuntimeStore((state) => state.fetchAgentMessageText);
  const loadAgentToolExecutionDetail = useRuntimeStore((state) => state.loadAgentToolExecutionDetail);
  const showAgentOverview = useRuntimeStore((state) => state.showAgentOverview);
  const retryAgentSync = useRuntimeStore((state) => state.retryAgentSync);
  const showWorkItemDetail = useRuntimeStore((state) => state.showWorkItemDetail);
  const showTaskDetail = useRuntimeStore((state) => state.showTaskDetail);
  const showFileBrowser = useRuntimeStore((state) => state.showFileBrowser);
  const navigateBack = useRuntimeStore((state) => state.navigateBack);
  const restoreRightPanelView = useRuntimeStore((state) => state.restoreRightPanelView);
  const toggleRightPanel = useRuntimeStore((state) => state.toggleRightPanel);
  const toggleNavCollapsed = useRuntimeStore((state) => state.toggleNavCollapsed);
  const rosterAgent = useRuntimeStore(selectSelectedAgent);
  const incarnationParam = new URLSearchParams(window.location.search).get("incarnation");
  const fromAgentParam = new URLSearchParams(window.location.search).get("from") || undefined;
  const expectedIncarnation = incarnationParam === null ? undefined
    : /^\d+$/.test(incarnationParam) && Number.isSafeInteger(Number(incarnationParam)) && Number(incarnationParam) > 0
      ? Number(incarnationParam) : -1;
  const agentAccess = useAgentAccess(route === "agent" ? selectedAgentId : undefined, expectedIncarnation);
  const sharedAgent = useRuntimeStore((state) => {
    const agent = state.sessionsByAgentId[selectedAgentId]?.detail?.agent;
    return agentAccess.agent && agent?.id === agentAccess.agent.id
      && agent.incarnation === agentAccess.agent.incarnation ? agent : undefined;
  });
  const selectedAgent = route === "agent"
    ? agentAccess.agent && (sharedAgent ?? (rosterAgent?.id === agentAccess.agent.id
      && rosterAgent.incarnation === agentAccess.agent.incarnation ? rosterAgent : agentAccess.agent))
    : rosterAgent;
  const rosterActivityByAgentId = useRuntimeStore((state) => state.rosterActivityByAgentId);
  const briefReadStateByAgentId = useRuntimeStore((state) => state.briefReadStateByAgentId);
  const discoveryFreshness = useRuntimeStore((state) => state.discovery.freshness);
  const activeAgentId = route === "agent" ? selectedAgent?.id ?? selectedAgentId : undefined;
  const activeAgentBriefReadState = activeAgentId
    ? briefReadStateByAgentId[activeAgentId]
    : undefined;
  const sidePanelAgentId = selectedAgent?.id ?? selectedAgentId;
  const selectedAgentSession = useRuntimeStore((state) =>
    sidePanelAgentId ? state.sessionsByAgentId[sidePanelAgentId] : undefined,
  );
  const modelCatalog = useRuntimeStore((state) => state.modelCatalog);
  const modelCatalogLoading = useRuntimeStore((state) => state.modelCatalogLoading);
  const modelCatalogError = useRuntimeStore((state) => state.modelCatalogError);
  const runtimeConfig = useRuntimeStore((state) => state.runtimeConfig);
  const runtimeConfigLoading = useRuntimeStore((state) => state.runtimeConfigLoading);
  const runtimeConfigSaving = useRuntimeStore((state) => state.runtimeConfigSaving);
  const runtimeConfigError = useRuntimeStore((state) => state.runtimeConfigError);
  const search = useRuntimeStore((state) => state.search);
  const searchLoading = useRuntimeStore((state) => state.searchLoading);
  const searchError = useRuntimeStore((state) => state.searchError);
  const searchResultContentBySourceRef = useRuntimeStore((state) => state.searchResultContentBySourceRef);
  const searchResultContentLoadingBySourceRef = useRuntimeStore((state) => state.searchResultContentLoadingBySourceRef);
  const searchResultContentErrorBySourceRef = useRuntimeStore((state) => state.searchResultContentErrorBySourceRef);
  const skillCatalog = useRuntimeStore((state) => state.skillCatalog);
  const skillCatalogLoading = useRuntimeStore((state) => state.skillCatalogLoading);
  const skillCatalogError = useRuntimeStore((state) => state.skillCatalogError);
  const skillCatalogContext = useRuntimeStore((state) => JSON.stringify([
    state.discovery.identity, state.currentUser, state.currentUserLoaded,
    state.bootstrap.connection.authRequired, state.discovery.freshness === "unauthorized",
  ]));
  const selectedSkillCacheKey = selectedSkillId
    ? skillDetailCacheKey(selectedSkillId, selectedSkillAgentId || undefined)
    : "";
  const skillDetail = useRuntimeStore((state) =>
    selectedSkillCacheKey ? state.skillDetailById[selectedSkillCacheKey] : undefined,
  );
  const skillDetailLoading = useRuntimeStore((state) =>
    selectedSkillCacheKey ? state.skillDetailLoadingById[selectedSkillCacheKey] ?? false : false,
  );
  const skillDetailError = useRuntimeStore((state) =>
    selectedSkillCacheKey ? state.skillDetailErrorById[selectedSkillCacheKey] : undefined,
  );
  const templateCatalog = useRuntimeStore((state) => state.templateCatalog);
  const templateCatalogLoading = useRuntimeStore((state) => state.templateCatalogLoading);
  const templateCatalogError = useRuntimeStore((state) => state.templateCatalogError);
 const templateSyncInProgress = useRuntimeStore((state) => state.templateSyncInProgress);
 const templateSyncMessage = useRuntimeStore((state) => state.templateSyncMessage);
  const templateDetail = useRuntimeStore((state) =>
    selectedTemplateId ? state.templateDetailById[selectedTemplateId] : undefined,
  );
  const templateDetailLoading = useRuntimeStore((state) =>
    selectedTemplateId ? state.templateDetailLoadingById[selectedTemplateId] ?? false : false,
  );
  const templateDetailError = useRuntimeStore((state) =>
    selectedTemplateId ? state.templateDetailErrorById[selectedTemplateId] : undefined,
  );
  const addSkillToCatalog = useRuntimeStore((state) => state.addSkillToCatalog);
  const removeSkillFromCatalog = useRuntimeStore((state) => state.removeSkillFromCatalog);
  const updateSkillCatalog = useRuntimeStore((state) => state.updateSkillCatalog);
  const skillInstallJobs = useRuntimeStore((state) => state.skillInstallJobs);
  const dismissSkillJob = useRuntimeStore((state) => state.dismissSkillJob);
  const agentSkillCatalog = useRuntimeStore((state) =>
    sidePanelAgentId ? state.agentSkillCatalogByAgentId[sidePanelAgentId] : undefined,
  );
  const agentSkillCatalogLoading = useRuntimeStore((state) =>
    sidePanelAgentId ? state.agentSkillCatalogLoadingByAgentId[sidePanelAgentId] ?? false : false,
  );
  const agentSkillCatalogError = useRuntimeStore((state) =>
    sidePanelAgentId ? state.agentSkillCatalogErrorByAgentId[sidePanelAgentId] : undefined,
  );
  const runSearch = useRuntimeStore((state) => state.runSearch);
  const loadSearchResultContent = useRuntimeStore((state) => state.loadSearchResultContent);
  const refreshSkillCatalog = useRuntimeStore((state) => state.refreshSkillCatalog);
  const refreshSkillDetail = useRuntimeStore((state) => state.refreshSkillDetail);
  const refreshTemplateCatalog = useRuntimeStore((state) => state.refreshTemplateCatalog);
  const refreshTemplateDetail = useRuntimeStore((state) => state.refreshTemplateDetail);
  const installTemplate = useRuntimeStore((state) => state.installTemplate);
  const removeTemplate = useRuntimeStore((state) => state.removeTemplate);
  const syncTemplateRemoteSources = useRuntimeStore((state) => state.syncTemplateRemoteSources);
 const dismissTemplateDiagnostics = useRuntimeStore((state) => state.dismissTemplateDiagnostics);
 const dismissTemplateError = useRuntimeStore((state) => state.dismissTemplateError);
  const createAgentFromTemplate = useRuntimeStore((state) => state.createAgentFromTemplate);
  const agentCreationContext = useRuntimeStore((state) => state.agentCreationContext);
  useLayoutEffect(() => {
    setShowCreateAgentModal(false);
    setCreateAgentError(undefined);
  }, [agentCreationContext]);
  const lookupCreatedAgent = useRuntimeStore((state) => state.lookupCreatedAgent);
  const refreshAgentCreation = useRuntimeStore((state) => state.refreshAgentCreation);
  const dismissAgentCreation = useRuntimeStore((state) => state.dismissAgentCreation);
  const agentCreation = useRuntimeStore((state) => state.selectedAgentId ? state.agentCreations[state.selectedAgentId] : undefined);
  const refreshAgentSkillCatalog = useRuntimeStore((state) => state.refreshAgentSkillCatalog);
  const enableAgentSkill = useRuntimeStore((state) => state.enableAgentSkill);
  const disableAgentSkill = useRuntimeStore((state) => state.disableAgentSkill);
  const refreshModelCatalog = useRuntimeStore((state) => state.refreshModelCatalog);
  const refreshRuntimeConfig = useRuntimeStore((state) => state.refreshRuntimeConfig);
  const updateRuntimeConfig = useRuntimeStore((state) => state.updateRuntimeConfig);
  const downloadLocalOnnxPreset = useRuntimeStore((state) => state.downloadLocalOnnxPreset);
  const cancelLocalOnnxPreset = useRuntimeStore((state) => state.cancelLocalOnnxPreset);
  const credentialStore = useRuntimeStore((state) => state.credentialStore);
  const credentialStoreLoading = useRuntimeStore((state) => state.credentialStoreLoading);
  const refreshCredentialStore = useRuntimeStore((state) => state.refreshCredentialStore);
  const setCredential = useRuntimeStore((state) => state.setCredential);
  const deleteCredential = useRuntimeStore((state) => state.deleteCredential);
  const codexDeviceLogin = useRuntimeStore((state) => state.codexDeviceLogin);
  const startCodexDeviceLogin = useRuntimeStore((state) => state.startCodexDeviceLogin);
  const clearCodexDeviceLogin = useRuntimeStore((state) => state.clearCodexDeviceLogin);
  const sendOperatorPrompt = useRuntimeStore((state) => state.sendOperatorPrompt);
  const abortCurrentRun = useRuntimeStore((state) => state.abortCurrentRun);
  const setAgentAcpModel = useRuntimeStore((state) => state.setAgentAcpModel);
  const setAgentAcpThinkingLevel = useRuntimeStore((state) => state.setAgentAcpThinkingLevel);
  const refreshAgentAcpModels = useRuntimeStore((state) => state.refreshAgentAcpModels);
  const setAgentModel = useRuntimeStore((state) => state.setAgentModel);
  const clearAgentModel = useRuntimeStore((state) => state.clearAgentModel);
  const controlAgent = useRuntimeStore((state) => state.controlAgent);
  const deleteAgent = useRuntimeStore((state) => state.deleteAgent);
  const renameAgentAction = useRuntimeStore((state) => state.renameAgent);
  const foldedSubagentsByRootId = useRuntimeStore((state) => state.foldedSubagentsByRootId);
  const loadFoldedSubagents = useRuntimeStore((state) => state.loadFoldedSubagents);
  const {
    detail: selectedAgentDetail,
    loading: agentDetailLoading,
    refresh: refreshAgentDetail,
  } = useAgentDetail(activeAgentId);
  const conversationIncarnation = agentAccess.agent?.incarnation ?? agentAccess.historyRead?.incarnation;
  const conversationSession = useConversationSession(
    route === "agent" && conversationIncarnation !== undefined ? activeAgentId : undefined,
    route === "agent" && agentNavigation && agentNavigation.agentId === activeAgentId ? agentNavigation.navigation : undefined,
    conversationIncarnation,
    agentAccess.status !== "available",
    agentAccess.historyRead !== undefined,
  );
  const stateRefreshDelayed = useSelectedAgentRefresh(
    route === "agent" ? agentAccess.agent : undefined,
    conversationSession.scopeKey,
    route === "agent" && agentAccess.status === "available",
    agentAccess.rejectInput,
  );
  // The creation banner reports that the agent was created, not that its
  // first turn succeeded. It retires once this agent's conversation proves a
  // settled successful turn; a failed first turn keeps it visible so
  // "created" never reads as "run failed".
  const createdAgentId = agentCreation?.creation.identity.agent_id;
  const createdIncarnation = agentCreation?.creation.identity.incarnation;
  const agentCreationRetired = createdAgentId !== undefined
    && createdAgentId === activeAgentId
    && createdIncarnation === agentAccess.agent?.incarnation
    && shouldDismissAgentCreation(agentCreation, conversationSession.model.turns);
  useEffect(() => {
    if (!agentCreationRetired || !agentCreation) return;
    dismissAgentCreation(agentCreation.creation.identity.agent_id);
  }, [agentCreationRetired, agentCreation, dismissAgentCreation]);

  const markSelectedAgentConversationRead = useCallback(() => {
    if (!activeAgentId || panelLayout.full || !conversationSession.conversationReady) return false;
    // Called only by a physically visible latest viewport, never by locating
    // or completing a page fetch. Joined history can now use the normal gate.
    if (conversationSession.scopeKey) setConversationNavigationActive(conversationSession.scopeKey, false);
    // Report the gate's real outcome: a reload can settle before the list has
    // laid out, and the caller must be able to retry in that case.
    return markAgentConversationRead(activeAgentId, conversationSession.scopeKey ?? undefined);
  }, [
    activeAgentId,
    markAgentConversationRead,
    panelLayout.full,
    conversationSession.conversationReady,
    conversationSession.scopeKey,
  ]);
  const activeAgent = selectedAgent;
  const stateReadId = selectedAgentSession?.resourceRefresh?.state?.dataRequestId;
  // Warm presentation can render the composer, but only online state can
  // report a lifecycle block. A new route admission supersedes old sessions.
  const inputAgent = agentAccess.status === "available" && agentAccess.stateReadId !== undefined
    ? sharedAgent && stateReadId !== undefined && stateReadId > agentAccess.stateReadId
      ? sharedAgent : agentAccess.agent
    : undefined;
  const inputStopped = inputAgent?.lifecycle === "stopped" && inputAgent.acceptsInput === false;
  const inputInitializing = agentCreation?.status === "initializing"
    && createdAgentId === activeAgent?.id && createdIncarnation === activeAgent?.incarnation;
  const sendDisabledReason = inputAgent?.acceptsInput !== false ? undefined
    : inputStopped && !inputInitializing ? t("agentAccess.stopped")
      : t("agentAccess.inputUnavailable");
  const selectedAgentLiveStatus = selectedAgentSession?.liveStatus ?? "idle";
  const selectedAgentLiveTitle = liveStatusTitle(selectedAgentLiveStatus, t, selectedAgentSession?.lastStreamActivityAt, selectedAgentSession?.error);
  const agentStateIsCurrent = !bootstrap.connection.error && discovery.freshness === "fresh";
  const isInitialBootstrapping = loading && bootstrap.agents.length === 0 && !bootstrap.connection.error;
  const visibleAgents = bootstrap.agents.filter((a) => a.lifecycle.toLowerCase() !== "deleting");
  const pendingNotifications = useRuntimeNotifications((state) => state.pending);
  const pendingNotificationsByAgentId = useMemo(() => {
    const map = new Map<string, typeof pendingNotifications>();
    for (const item of pendingNotifications) {
      const list = map.get(item.target.agent_id);
      if (list) list.push(item);
      else map.set(item.target.agent_id, [item]);
    }
    return map;
  }, [pendingNotifications]);
  const activeAgentPendingReminders = activeAgent ? (pendingNotificationsByAgentId.get(activeAgent.id) ?? []) : [];
  const selectedAgentStatus = route === "agent" && activeAgent
    ? deriveAgentDisplayStatus(activeAgent, t, agentStateIsCurrent)
    : undefined;
  const selectedAgentSourceStatus =
    agentDetailLoading && !selectedAgentDetail
      ? "syncing"
      : selectedAgentDetail?.source === "http" && !selectedAgentDetail.error
        ? "live"
        : "preview";
  const showDegradedStreamBadge =
    selectedAgentLiveStatus === "reconnecting"
    || selectedAgentLiveStatus === "recovering"
    || selectedAgentLiveStatus === "error"
    || selectedAgentLiveStatus === "stale";
  const agentTopControls =
    route === "agent" ? (
      <div className="agent-top-controls" aria-label={t("app.conversationControls")}>
        <div className="agent-stream-controls" aria-label={t("app.streamStatus")}>
          {selectedAgentSourceStatus === "preview" ? (
            <StatusBadge
              kind="connection"
              value="preview"
              showLabel
              className="source-chip preview"
              data-tooltip-pos="bottom"
            />
          ) : null}
          {showDegradedStreamBadge ? (
            <StatusBadge
              kind="stream"
              value={selectedAgentLiveStatus}
              showLabel
              className={`source-chip live-status ${selectedAgentLiveStatus}`}
              title={selectedAgentLiveTitle}
              data-tooltip-pos="bottom"
            />
          ) : null}
          <Button
            type="button"
            size="icon"
            variant="ghost"
            aria-label={agentDetailLoading ? t("app.refreshingAgent") : t("app.refreshAgent")}
            title={agentDetailLoading ? t("common.refreshing") : t("app.refreshAgent")}
            disabled={agentDetailLoading}
            onClick={() => { conversationSession.retry(); void refreshAgentDetail(); }}
          >
            <RefreshCw size={16} />
          </Button>
        </div>
      </div>
    ) : null;
  const effectiveAttentionAgentCount = pendingNotificationsByAgentId.size;
  const effectiveAttentionCount = pendingNotifications.length;
  const dashboardMetrics = useMemo(
    () =>
      bootstrap.metrics.map((metric) =>
        metric.label === "dashboard.needsAttention"
          ? {
              ...metric,
              value: String(effectiveAttentionAgentCount),
              tone: effectiveAttentionAgentCount > 0 ? ("attention" as const) : ("muted" as const),
            }
          : metric,
      ),
    [bootstrap.metrics, effectiveAttentionAgentCount],
  );
  const unreadByAgentId = useMemo(() => {
    const out: Record<string, number> = {};
    for (const [id, entry] of Object.entries(briefReadStateByAgentId)) {
      if (entry && entry.unread_count > 0) out[id] = entry.unread_count;
    }
    return out;
  }, [briefReadStateByAgentId]);

  const sidebarWorkspaceOptions = useMemo(
    () => buildWorkspaceFilterOptions(visibleAgents, t("app.standaloneWorkspace")),
    [t, visibleAgents],
  );

  useEffect(() => {
    if (sidebarWorkspaceFilter === ALL_WORKSPACES_FILTER) return;
    if (!sidebarWorkspaceOptions.some((opt) => opt.key === sidebarWorkspaceFilter)) {
      setSidebarWorkspaceFilter(ALL_WORKSPACES_FILTER);
    }
  }, [sidebarWorkspaceFilter, sidebarWorkspaceOptions]);

  // Build the unified activity-ordered sidebar roster:
  // 1) Level 0 independent roots sorted by operator-facing signal (attention or direct operator chat) first,
  //    then a coarse routine-activity bucket -> display name -> stopped last
  //    (running state renders in-place without reordering; no hardcoded default pinning)
  // 2) Strictly max 1-level active subagents + 1-click on-demand folded subagents per root
  // 3) Inline attention indicators instead of a duplicated floating Needs You section
  const sidebarRoster = useMemo(
    () =>
      buildSidebarRosterModel(visibleAgents, {
        filterText: agentFilter,
        workspaceMatcher: (agent) => agentMatchesWorkspaceFilter(agent, sidebarWorkspaceFilter),
        navCollapsed,
        mobileNavOpen,
        foldedByRootId: foldedSubagentsByRootId,
        rosterActivityByAgentId,
        extraAgents: [selectedAgent],
      }),
    [
      agentFilter,
      foldedSubagentsByRootId,
      mobileNavOpen,
      navCollapsed,
      rosterActivityByAgentId,
      selectedAgent,
      sidebarWorkspaceFilter,
      visibleAgents,
    ],
  );

  // Lazily fetch or refresh idle subagents whenever an expanded root has visible slots
  // for unloaded or snapshot-invalidated (`stale`) subagents.
  useEffect(() => {
    const navCompact = navCollapsed && !mobileNavOpen;
    for (const group of sidebarRoster.roots) {
      const rootId = group.root.id;
      const visibleLimit = subagentLimitByRootId[rootId] ?? SIDEBAR_SUBAGENT_INITIAL_LIMIT;
      const subtree = deriveSidebarSubtreeState(group, {
        openOverride: subtreeOpenByRootId[rootId],
        visibleLimit,
        navCompact,
      });
      if (subtree.needsFoldedLoad) {
        const refresh = Boolean(group.foldedState?.stale);
        const limit = Math.min(100, Math.max(20, visibleLimit));
        void loadFoldedSubagents(rootId, refresh ? { refresh: true, limit } : { limit });
      }
    }
  }, [
    loadFoldedSubagents,
    mobileNavOpen,
    navCollapsed,
    sidebarRoster.roots,
    subagentLimitByRootId,
    subtreeOpenByRootId,
  ]);

  const navigableSidebarAgents = useMemo(
    () =>
      flattenSidebarNavigableAgents(sidebarRoster, {
        subtreeOpenByRootId,
        subagentLimitByRootId,
        navCompact: navCollapsed && !mobileNavOpen,
      }),
    [mobileNavOpen, navCollapsed, sidebarRoster, subagentLimitByRootId, subtreeOpenByRootId],
  );

  const selectedSidebarRootId = useMemo(() => {
    if (route !== "agent" || !selectedAgentId) return undefined;
    return (
      resolveSidebarAgentRootId(sidebarRoster, selectedAgentId)
      ?? selectedAgent?.rootSupervisorAgentId
      ?? selectedAgent?.directSupervisorAgentId
    );
  }, [route, selectedAgentId, selectedAgent, sidebarRoster]);

  const pendingSidebarSelectionRef = useRef<string | undefined>(undefined);
  const lastAutoLocatedSelectionRef = useRef<string | undefined>(undefined);

  // Opening a subagent should make its parent subtree visible before trying
  // to locate the row. This keeps the selected conversation reachable even
  // when activity sorting or folded-subagent pagination changed the list.
  useLayoutEffect(() => {
    if (route !== "agent" || !selectedAgentId) {
      pendingSidebarSelectionRef.current = undefined;
      lastAutoLocatedSelectionRef.current = undefined;
      return;
    }

    const selectionChanged = lastAutoLocatedSelectionRef.current !== selectedAgentId;
    if (selectionChanged) {
      lastAutoLocatedSelectionRef.current = selectedAgentId;
      pendingSidebarSelectionRef.current = selectedAgentId;
    }
    if (pendingSidebarSelectionRef.current !== selectedAgentId || !selectedSidebarRootId) return;

    const group = sidebarRoster.roots.find((entry) => entry.root.id === selectedSidebarRootId);
    if (!group) return;

    const subtree = deriveSidebarSubtreeState(group, {
      openOverride: subtreeOpenByRootId[selectedSidebarRootId],
      visibleLimit: subagentLimitByRootId[selectedSidebarRootId] ?? SIDEBAR_SUBAGENT_INITIAL_LIMIT,
      navCompact: navCollapsed && !mobileNavOpen,
    });
    if (selectionChanged && subtree.subtreeCollapsed && !subtree.lockedOpenByFilter) {
      setSubtreeOpenByRootId((current) => ({ ...current, [selectedSidebarRootId]: true }));
    }

    if (selectionChanged) {
      const foldedIndex = group.foldedChildren.findIndex((entry) => entry.item.agentId === selectedAgentId);
      if (foldedIndex >= 0) {
        const requiredLimit = group.activeChildren.length + foldedIndex + 1;
        const currentLimit = subagentLimitByRootId[selectedSidebarRootId] ?? SIDEBAR_SUBAGENT_INITIAL_LIMIT;
        if (currentLimit < requiredLimit) {
          setSubagentLimitByRootId((current) => ({
            ...current,
            [selectedSidebarRootId]: requiredLimit,
          }));
        }
      }
    }

    const target = agentListRef.current?.querySelector<HTMLElement>(
      `[data-sidebar-agent-id="${CSS.escape(selectedAgentId)}"]`,
    );
    if (target) {
      target.scrollIntoView({ block: "center" });
      pendingSidebarSelectionRef.current = undefined;
      return;
    }

    // Folded subagents are loaded on demand. Fetch a bounded first page when
    // the selected row is not present yet, then the effect retries after the
    // roster updates.
    if (
      selectedAgentId !== selectedSidebarRootId
      && group.foldedCount > 0
      && !group.foldedState?.loading
      && !group.foldedState?.error
      && (!group.foldedState?.loaded || group.foldedState.stale)
    ) {
      void loadFoldedSubagents(selectedSidebarRootId, { limit: 100 });
    }
  }, [
    loadFoldedSubagents,
    mobileNavOpen,
    navCollapsed,
    route,
    selectedAgentId,
    selectedAgent,
    selectedSidebarRootId,
    sidebarRoster,
    subagentLimitByRootId,
    subtreeOpenByRootId,
  ]);

  const orderedLiveAgents = useMemo(() => {
    const out: AgentSummary[] = [];
    const seen = new Set<string>();
    const add = (agent: AgentSummary) => {
      if (seen.has(agent.id)) return;
      seen.add(agent.id);
      out.push(agent);
    };
    for (const group of sidebarRoster.roots) {
      add(group.root);
      for (const child of group.activeChildren) add(child.agent);
    }
    for (const orphan of sidebarRoster.orphanSubagents) add(orphan.agent);
    for (const agent of visibleAgents) add(agent);
    return out;
  }, [sidebarRoster, visibleAgents]);

  useEffect(() => {
    if (route === "agent" && selectedAgentId) {
      setRecentAgentIds((current) => recordRecentAgentId(current, selectedAgentId));
    }
  }, [route, selectedAgentId]);

  useEffect(() => {
    setSidebarFilterActiveIndex(0);
    setSidebarFilterKeyNav(false);
  }, [agentFilter, sidebarWorkspaceFilter]);

  useEffect(() => {
    if (navigableSidebarAgents.length === 0) {
      if (sidebarFilterActiveIndex !== 0) setSidebarFilterActiveIndex(0);
      return;
    }
    if (sidebarFilterActiveIndex >= navigableSidebarAgents.length) {
      setSidebarFilterActiveIndex(navigableSidebarAgents.length - 1);
    }
  }, [navigableSidebarAgents.length, sidebarFilterActiveIndex]);

  const requestComposerFocus = useCallback((agentId: string) => {
    setComposerFocusRequest((prev) => ({ agentId, nonce: (prev?.nonce ?? 0) + 1 }));
  }, []);

  const openMessageSearch = useCallback(
    (initialQuery?: string) => {
      setMobileNavOpen(false);
      setAgentNavigation(null);
      if (initialQuery !== undefined) {
        const trimmed = initialQuery.trim();
        searchRouteQuery.current = trimmed ? { q: trimmed } : {};
        const nextNonce = ++externalSearchNonceRef.current;
        setExternalSearchQuery({ text: trimmed, nonce: nextNonce });
      } else if (route === "search") {
        searchRouteQuery.current = searchQueryForLocation(window.location);
      }
      setRoute("search");
      pushBrowserRoute("search", selectedAgentId, undefined, searchRouteQuery.current);
    },
    [route, selectedAgentId, setRoute],
  );

  const consumeExternalSearchQuery = useCallback((nonce: number) => {
    setExternalSearchQuery((prev) => (prev?.nonce === nonce ? undefined : prev));
  }, []);

  const handleSearchPageSearch = useCallback(
    async (query: string, options?: RuntimeSearchOptions) => {
      searchRouteQuery.current = searchQueryForLocation(window.location);
      await runSearch(query, options);
    },
    [runSearch],
  );

  const handleToggleSidebarShortcut = useCallback(() => {
    if (mobileNavOpen) setMobileNavOpen(false);
    else if (panelLayout.full || (navCollapsed && !navPreference)) setRightPanelOpen(false);
    else toggleNavCollapsed();
  }, [mobileNavOpen, navCollapsed, navPreference, panelLayout.full, setRightPanelOpen, toggleNavCollapsed]);

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.defaultPrevented) return;
      const action = matchGlobalShortcut(event);
      if (!action) return;

      if (action === "quickSwitcher") {
        if (showCreateAgentModal || showOnboardingModal) return;
        if (quickSwitcherOpen) {
          event.preventDefault();
          setQuickSwitcherOpen(false);
          return;
        }
        if (shortcutHelpOpen || hasOpenDialog()) return;
        event.preventDefault();
        setQuickSwitcherOpen(true);
        return;
      }

      if (action === "shortcutHelp") {
        if (showCreateAgentModal || showOnboardingModal) return;
        if (shortcutHelpOpen) {
          event.preventDefault();
          setShortcutHelpOpen(false);
          return;
        }
        if (quickSwitcherOpen || hasOpenDialog()) return;
        event.preventDefault();
        setShortcutHelpOpen(true);
        return;
      }

      if (showCreateAgentModal || showOnboardingModal || quickSwitcherOpen || shortcutHelpOpen || hasOpenDialog()) {
        return;
      }

      if (action === "messageSearch") {
        event.preventDefault();
        openMessageSearch();
        return;
      }

      if (action === "toggleSidebar") {
        event.preventDefault();
        handleToggleSidebarShortcut();
        return;
      }

      if (action === "toggleRightPanel") {
        if (route !== "agent") return;
        event.preventDefault();
        toggleRightPanel();
        return;
      }

      if (action === "focusComposer") {
        if (route !== "agent" || !selectedAgentId) return;
        event.preventDefault();
        requestComposerFocus(selectedAgentId);
        return;
      }

      if (action === "prevAgent" || action === "nextAgent") {
        const direction = action === "nextAgent" ? 1 : -1;
        const target = stepAgentSelection(
          navigableSidebarAgents,
          route === "agent" ? selectedAgentId : undefined,
          direction,
        );
        if (!target) return;
        event.preventDefault();
        navigateAgent(target.agentId, undefined, {
          incarnation: target.incarnation,
          fromAgentId: target.fromAgentId,
          focusComposer: true,
        });
        return;
      }

      if (action === "prevAttentionAgent" || action === "nextAttentionAgent") {
        const direction = action === "nextAttentionAgent" ? 1 : -1;
        const target = stepAttentionAgentSelection(
          orderedLiveAgents,
          route === "agent" ? selectedAgentId : undefined,
          direction,
          briefReadStateByAgentId,
          rosterActivityByAgentId,
        );
        if (!target) return;
        event.preventDefault();
        navigateAgent(target.id, undefined, {
          incarnation: target.incarnation,
          fromAgentId: target.directSupervisorAgentId ?? target.rootSupervisorAgentId ?? undefined,
          focusComposer: true,
        });
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [
    briefReadStateByAgentId,
    handleToggleSidebarShortcut,
    navigableSidebarAgents,
    openMessageSearch,
    orderedLiveAgents,
    quickSwitcherOpen,
    rosterActivityByAgentId,
    requestComposerFocus,
    route,
    selectedAgentId,
    shortcutHelpOpen,
    showCreateAgentModal,
    showOnboardingModal,
    toggleRightPanel,
  ]);

  useEffect(() => {
    if (route !== "agent" || !selectedAgentId) return;
    const selectedRow = agentListRef.current?.querySelector<HTMLElement>(".agent-row.is-selected");
    selectedRow?.scrollIntoView({ block: "nearest" });
  }, [selectedAgentId, route]);

  useLayoutEffect(() => {
    const applyBrowserRoute = () => {
      const nextRoute = routeFromLocation(window.location);
      if (nextRoute.route === "search") {
        searchRouteQuery.current = searchQueryForLocation(window.location);
      } else {
        setExternalSearchQuery(undefined);
      }
      if (nextRoute.route === "agent" && nextRoute.agentId) {
        setAgentNavigation(nextRoute.sourceRef || nextRoute.eventSeq ? {
          agentId: nextRoute.agentId,
          navigation: { requestId: ++navigationRequestId.current, sourceRef: nextRoute.sourceRef, eventSeq: nextRoute.eventSeq, runtimeId: nextRoute.runtimeId },
        } : null);
        openAgent(nextRoute.agentId);
        return;
      }
      setAgentNavigation(null);
      if (nextRoute.route === "skills") {
        rememberSettingsTab("skills");
        setActiveSettingsTab("skills");
        setRoute("settings");
        replaceBrowserRoute("settings", undefined, undefined, { tab: "skills" });
        return;
      }
      if (nextRoute.route === "templates") {
        rememberSettingsTab("templates");
        setActiveSettingsTab("templates");
        setRoute("settings");
        replaceBrowserRoute("settings", undefined, undefined, { tab: "templates" });
        return;
      }
      if (nextRoute.route === "connectorCatalog") {
        rememberSettingsTab("connectorCatalog");
        setActiveSettingsTab("connectorCatalog");
        setRoute("settings");
        replaceBrowserRoute("settings", undefined, undefined, { tab: "connectorCatalog" });
        return;
      }
      if (nextRoute.route === "settings") {
        setActiveSettingsTab(readSettingsTab(window.location.search));
        setRoute("settings");
        return;
      }
      if (nextRoute.route === "skillDetail" && nextRoute.skillId) {
        openSkill(nextRoute.skillId, nextRoute.agentId);
        return;
      }
      if (nextRoute.route === "templateDetail" && nextRoute.templateId) {
        openTemplate(nextRoute.templateId);
        return;
      }
      setRoute(nextRoute.route);
    };

    applyBrowserRoute();
    window.addEventListener("popstate", applyBrowserRoute);
    return () => window.removeEventListener("popstate", applyBrowserRoute);
  }, [openAgent, openSkill, openTemplate, setRoute]);

  useEffect(() => {
    if (
      (route !== "agent" && route !== "settings") ||
      modelCatalogLoading ||
      modelCatalog.source === "http" ||
      (modelCatalog.source !== "cache" && modelCatalog.cachedAt !== undefined) ||
      Boolean(modelCatalog.error)
    ) return;
    void refreshModelCatalog({ refresh: false });
  }, [
    modelCatalog.cachedAt,
    modelCatalog.error,
    modelCatalog.source,
    modelCatalog.stale,
    modelCatalogLoading,
    refreshModelCatalog,
    route,
  ]);

  useEffect(() => {
    if (route !== "settings" || runtimeConfigLoading || runtimeConfig.surface) return;
    void refreshRuntimeConfig();
  }, [refreshRuntimeConfig, route, runtimeConfig.surface, runtimeConfigLoading]);

  useEffect(() => {
    if (route !== "skills" && !(route === "settings" && activeSettingsTab === "skills")) return;
    void refreshSkillCatalog({ force: false });
  }, [activeSettingsTab, refreshSkillCatalog, route, skillCatalogContext]);

  useEffect(() => {
    if (route !== "skillDetail" || !selectedSkillId || skillDetailLoading || skillDetail) return;
    void refreshSkillDetail(selectedSkillId, selectedSkillAgentId || undefined);
  }, [refreshSkillDetail, route, selectedSkillAgentId, selectedSkillId, skillDetail, skillDetailLoading]);

  useEffect(() => {
    const viewingTemplates =
      route === "templates"
      || route === "templateDetail"
      || (route === "settings" && activeSettingsTab === "templates");
    if (!viewingTemplates || templateCatalogLoading || templateCatalog.source !== "fixture") return;
    void refreshTemplateCatalog();
  }, [activeSettingsTab, refreshTemplateCatalog, route, templateCatalog.source, templateCatalogLoading]);

  useEffect(() => {
    if (route !== "templateDetail" || !selectedTemplateId || templateDetailLoading || templateDetail) return;
    void refreshTemplateDetail(selectedTemplateId);
  }, [refreshTemplateDetail, route, selectedTemplateId, templateDetail, templateDetailLoading]);

  useEffect(() => {
    if (route !== "agent" || !rightPanelOpen || !sidePanelAgentId
      || (rightPanelView?.agentId === sidePanelAgentId && rightPanelView.kind !== "agent_overview")) return;
    void refreshAgentSkillCatalog(sidePanelAgentId, { force: false });
    void refreshSkillCatalog({ force: false });
  }, [
    refreshAgentSkillCatalog, refreshSkillCatalog, rightPanelOpen, rightPanelView?.agentId,
    rightPanelView?.kind, route, selectedAgent?.incarnation, sidePanelAgentId, skillCatalogContext,
  ]);

  useEffect(() => {
    document.title = browserWindowTitle();
  }, []);

  useEffect(() => {
    const closeForDesktop = () => {
      if (window.innerWidth > 760) setMobileNavOpen(false);
    };
    window.addEventListener("resize", closeForDesktop);
    return () => window.removeEventListener("resize", closeForDesktop);
  }, []);

  function openSettingsTab(tab: SettingsTabKey, options?: { replace?: boolean }) {
    if (route === "search") {
      searchRouteQuery.current = searchQueryForLocation(window.location);
      setExternalSearchQuery(undefined);
    }
    rememberSettingsTab(tab);
    setActiveSettingsTab(tab);
    setAgentNavigation(null);
    setMobileNavOpen(false);
    setRoute("settings");
    if (options?.replace) {
      replaceBrowserRoute("settings", undefined, undefined, { tab });
    } else {
      pushBrowserRoute("settings", undefined, undefined, { tab });
    }
  }

  function navigateRoute(nextRoute: RouteKey) {
    if (nextRoute === "skills") {
      openSettingsTab("skills");
      return;
    }
    if (nextRoute === "templates") {
      openSettingsTab("templates");
      return;
    }
    if (nextRoute === "connectorCatalog") {
      openSettingsTab("connectorCatalog");
      return;
    }
    if (route === "search") searchRouteQuery.current = searchQueryForLocation(window.location);
    if (nextRoute !== "search") setExternalSearchQuery(undefined);
    setAgentNavigation(null);
    setMobileNavOpen(false);
    setRoute(nextRoute);
    pushBrowserRoute(nextRoute, selectedAgentId, undefined, nextRoute === "search" ? searchRouteQuery.current : undefined);
  }

  function navigateSkill(skillId: string, agentId?: string) {
    if (route === "search") searchRouteQuery.current = searchQueryForLocation(window.location);
    setExternalSearchQuery(undefined);
    setMobileNavOpen(false);
    openSkill(skillId, agentId);
    pushBrowserRoute("skillDetail", skillId, undefined, undefined, agentId);
  }

  function navigateTemplate(catalogId: string) {
    if (route === "search") searchRouteQuery.current = searchQueryForLocation(window.location);
    setExternalSearchQuery(undefined);
    setMobileNavOpen(false);
    openTemplate(catalogId);
    pushBrowserRoute("templateDetail", undefined, catalogId);
  }

  function navigateAgent(
    agentId: string,
    sourceRef?: string,
    context?: { incarnation?: number; fromAgentId?: string; focusComposer?: boolean },
  ) {
    if (route === "search") {
      searchRouteQuery.current = searchQueryForLocation(window.location);
      setExternalSearchQuery(undefined);
    }
    setMobileNavOpen(false);
    if (computePanelLayout(window.innerWidth, true, false, navPreference, PANEL_DEFAULT).full) {
      setRightPanelOpen(false);
    }
    setAgentNavigation(sourceRef ? {
      agentId,
      navigation: { requestId: ++navigationRequestId.current, sourceRef, runtimeId: discovery.identity?.runtimeId },
    } : null);
    openAgent(agentId);
    if (context?.focusComposer) {
      requestComposerFocus(agentId);
    }
    const query = {
      source_ref: sourceRef,
      runtime_id: sourceRef ? discovery.identity?.runtimeId : undefined,
      incarnation: context?.incarnation,
      from: context?.fromAgentId,
    };
    pushBrowserRoute("agent", agentId, undefined, query);
  }

  function openNotificationTarget(target: { agent_id: string; work_item_id?: string | null }) {
    navigateAgent(target.agent_id);
    if (target.work_item_id) {
      const id = target.work_item_id;
      const work = useRuntimeStore.getState().sessionsByAgentId[target.agent_id]?.workItemDetailsById[id]?.workItem;
      showWorkItemDetail(target.agent_id, work ?? { id, objective: id, state: "unknown" });
    }
  }

  async function handleCreateAgentSubmit(): Promise<void> {
    const id = createAgentId.trim();
    const canSubmit = canSubmitCreateAgent({
      agentId: id,
      templateSelection: createAgentTemplate,
      busy: createAgentBusy,
      uncertain: createAgentError?.kind === "uncertain",
    });
    if (!canSubmit || createAgentSubmitting.current) return;
    const tmpl = resolveCreateAgentTemplate(createAgentTemplate);
    createAgentSubmitting.current = true;
    setCreateAgentBusy(true);
    setCreateAgentError(undefined);
    try {
      const result = await createTemplateAgent(id, tmpl, createAgentName.trim() || undefined, createAgentDriver);
      if (result.kind === "accepted") {
        setCreateAgentId("");
        setCreateAgentName("");
        setCreateAgentTemplate("");
        setShowCreateAgentModal(false);
      } else if (result.kind !== "stale") setCreateAgentError(result);
    } catch {
      setCreateAgentError({ kind: "uncertain" });
    } finally {
      createAgentSubmitting.current = false;
      setCreateAgentBusy(false);
    }
  }

  async function addTemplateRemoteSource(sourceId: string, url: string, gitRef?: string): Promise<boolean> {
    try {
      const configValue = JSON.stringify({ url, ref: gitRef ?? null });
      const result = await updateRuntimeConfig([{ key: `agent_templates.remote_sources.${sourceId}`, value: configValue }]);
      if (result) {
        await refreshRuntimeConfig();
        await syncTemplateRemoteSources();
        await refreshTemplateCatalog();
        return true;
      }
      return false;
    } catch {
      return false;
    }
  }

  async function removeTemplateRemoteSource(sourceId: string): Promise<boolean> {
    try {
      const result = await updateRuntimeConfig([{ key: `agent_templates.remote_sources.${sourceId}`, unset: true }]);
      if (result) {
        await refreshRuntimeConfig();
        await refreshTemplateCatalog();
        return true;
      }
      return false;
    } catch {
      return false;
    }
  }

  async function createTemplateAgent(agentId: string, template: string | undefined, name?: string, driver?: AgentDriverOverride): Promise<AgentCreationResult> {
    // One-time hint so the new agent's first default reply follows the UI
    // language selected at creation time.
    const result = await createAgentFromTemplate(agentId, template, name, initialResponseLanguage(languageMode), driver);
    if (result.kind === "accepted") navigateAgent(agentId, undefined, { incarnation: result.creation.identity.incarnation });
    return result;
  }

  function openOnboarding(): void {
    setShowOnboardingModal(true);
    void Promise.all([
      refreshModelCatalog({ refresh: true }),
      refreshRuntimeConfig(),
      refreshTemplateCatalog(),
    ]);
  }

  async function saveOnboardingModel(model: string): Promise<boolean> {
    const result = await updateRuntimeConfig([{ key: "model.default", value: model }]);
    return Boolean(result && !result.results?.some((entry) => entry.effect === "rejected")
      && setupIsReady(result) && result.setup?.defaultModel === model);
  }

  if (isInitialBootstrapping) {
    return <BootstrappingPage />;
  }
  if (bootstrap.connection.authRequired) {
    return <LoginPage />;
  }

  if (route === "device") return <DeviceAuthPage />;
  if (route === "files") return <FilePreviewPage />;

  const attentionKindLabel = (kind: NonNullable<AgentSummary["operatorAttention"]>["kind"]): string => {
    switch (kind) {
      case "waiting_for_operator":
        return t("app.attentionWaitingForOperator");
      case "blocked":
        return t("app.attentionBlocked");
      case "cleanup_required":
        return t("app.attentionCleanupRequired");
      case "deletion_needs_attention":
        return t("app.attentionDeletionNeedsAttention");
    }
  };

  const attentionKindTone = (kind: NonNullable<AgentSummary["operatorAttention"]>["kind"]): "attention" | "danger" =>
    kind === "blocked" || kind === "deletion_needs_attention" ? "danger" : "attention";

  const renderSidebarAgentEntry = (
    agent: AgentSummary,
    entryOptions?: {
      isSubagent?: boolean;
      viaLabel?: string;
      fromAgentId?: string;
      subagentCount?: number;
      hasSubtree?: boolean;
      subtreeCollapsed?: boolean;
      subtreeToggleDisabled?: boolean;
      collapsedChildAttention?: { count: number; tone: "attention" | "danger" };
      onToggleSubtree?: () => void;
    },
  ) => {
    const status = deriveAgentDisplayStatus(agent, t, agentStateIsCurrent);
    const workSummary = agent.currentWork?.objective;
    const attention = agent.operatorAttention ?? undefined;
    const attentionTone = attention ? attentionKindTone(attention.kind) : undefined;
    const attentionText = attention ? attentionKindLabel(attention.kind) : undefined;
    const childAttention = entryOptions?.collapsedChildAttention;
    const childAttentionText = childAttention
      ? t("app.subagentAttentionCount", { count: childAttention.count })
      : undefined;
    const isSubagent = entryOptions?.isSubagent === true;
    const viaLabel = entryOptions?.viaLabel;
    const viaText = viaLabel ? t("app.viaAgent", { name: viaLabel }) : undefined;
    const baseSecondary =
      workSummary
      || attention?.reason
      || (agent.name && agent.name !== agent.id ? agent.id : undefined);
    const secondaryText = viaText && baseSecondary ? `${viaText} · ${baseSecondary}` : (viaText ?? baseSecondary);
    const unreadView = briefReadStateByAgentId[agent.id]
      ? { mode: "exact" as const, count: briefReadStateByAgentId[agent.id].unread_count }
      : null;
    const isSelected = route === "agent" && selectedAgentId === agent.id;
    const isKbActive =
      sidebarFilterFocused
      && (agentFilter.trim().length > 0 || sidebarFilterKeyNav)
      && navigableSidebarAgents[sidebarFilterActiveIndex]?.agentId === agent.id;
    const showSubtreeToggle = Boolean(entryOptions?.hasSubtree && entryOptions?.onToggleSubtree && !(navCollapsed && !mobileNavOpen));
    const toggleBaseLabel = entryOptions?.subtreeCollapsed
      ? t("app.expandSubagents", { count: entryOptions?.subagentCount ?? 0 })
      : t("app.collapseSubagents", { count: entryOptions?.subagentCount ?? 0 });
    const toggleLabel = childAttentionText ? `${toggleBaseLabel} · ${childAttentionText}` : toggleBaseLabel;

    const sidebarStatus: AgentDisplayStatus =
      status.kind === "ready" && attention
        ? {
            ...status,
            kind: attentionTone === "danger" ? "blocked" : "needs-input",
            icon: attentionTone === "danger" ? "lock" : "circle-alert",
            tone: attentionTone ?? "attention",
            label: attentionText ?? status.label,
            title: attention.reason
              ? `${attentionText ?? status.label} · ${attention.reason}`
              : (attentionText ?? status.title),
          }
        : status;
    const showStatusIndicator = sidebarStatus.kind !== "ready";
    return (
      <div
        className={`agent-list-entry${isSubagent ? " is-subagent" : ""}${isSelected ? " is-selected" : ""}${showSubtreeToggle ? " has-subtree-toggle" : ""}`}
        data-subagent-depth={isSubagent ? "1" : "0"}
        data-attention-tone={attentionTone}
        key={agent.id}
      >
        <button
          id={sidebarAgentDomId(agent.id)}
          className={`agent-row${isSubagent ? " is-subagent" : ""}${isSelected ? " is-selected" : ""}${isKbActive ? " is-kb-active" : ""} ${agent.lifecycle}`}
          aria-current={isSelected ? "page" : undefined}
          data-kb-active={isKbActive ? "true" : undefined}
          data-sidebar-agent-id={agent.id}
          title={`${agent.name ? `${agent.name} (${agent.id})` : agent.id}${viaText ? ` · ${viaText}` : ""}${attentionText ? ` · ${attentionText}${attention?.reason ? `: ${attention.reason}` : ""}` : ""}${childAttentionText ? ` · ${childAttentionText}` : ""} · ${agent.focusSummary} · ${status.title}${workSummary ? ` · ${workSummary}` : ""}`}
          type="button"
          onClick={() =>
            navigateAgent(
              agent.id,
              undefined,
              isSubagent
                ? { incarnation: agent.incarnation, fromAgentId: entryOptions?.fromAgentId }
                : undefined,
            )
          }
        >
          <span className="agent-avatar-wrap">
            <AgentAvatar
              agentId={agent.id}
              expression={deriveAgentAvatarExpression(agent, agentStateIsCurrent)}
            />
            {unreadView && unreadView.count > 0 ? (
              <span
                className="agent-row-unread"
                aria-label={unreadTitle(unreadView.count, t)}
                title={unreadTitle(unreadView.count, t)}
              >
                {formatUnreadBadge(unreadView.count, false)}
              </span>
            ) : null}
          </span>
          <span className="agent-row-main">
            <span className="agent-row-title">
              <strong>{agent.name ?? agent.id}</strong>
            </span>
            {secondaryText ? (
              <span
                className="agent-row-meta"
                title={attentionText ? `${attentionText} · ${secondaryText}` : secondaryText}
              >
                <span>{workSummary && !viaText ? truncateToWidth(workSummary, AGENT_ROW_SUMMARY_MAX_WIDTH) : secondaryText}</span>
              </span>
            ) : null}
          </span>
          {showStatusIndicator ? (
            <span className="agent-row-indicators">
              <AgentStatusIndicator className="agent-row-status-dot" status={sidebarStatus} />
            </span>
          ) : null}
        </button>
        {showSubtreeToggle ? (
          <button
            className={`agent-subtree-toggle${childAttention ? ` has-attention tone-${childAttention.tone}` : ""}`}
            type="button"
            disabled={entryOptions?.subtreeToggleDisabled}
            aria-expanded={!entryOptions?.subtreeCollapsed}
            aria-label={toggleLabel}
            title={toggleLabel}
            data-subagent-count={entryOptions?.subagentCount ?? 0}
            data-child-attention-count={childAttention?.count}
            data-child-attention-tone={childAttention?.tone}
            onClick={(event) => {
              event.stopPropagation();
              entryOptions?.onToggleSubtree?.();
            }}
          >
            {entryOptions?.subtreeCollapsed ? <ChevronRight size={14} /> : <ChevronDown size={14} />}
            {childAttention ? <span className="agent-subtree-attention-dot" aria-hidden="true" /> : null}
          </button>
        ) : null}
        <AgentIdCopyButton agentId={agent.id} />
      </div>
    );
  };

  const sidebarKbActiveTarget =
    sidebarFilterFocused && (agentFilter.trim().length > 0 || sidebarFilterKeyNav)
      ? navigableSidebarAgents[sidebarFilterActiveIndex]
      : undefined;
  const sidebarKbActiveDomId = sidebarKbActiveTarget ? sidebarAgentDomId(sidebarKbActiveTarget.agentId) : undefined;
  const sidebarKbActiveLabel = sidebarKbActiveTarget
    ? (sidebarRoster.displayNameById.get(sidebarKbActiveTarget.agentId) ?? sidebarKbActiveTarget.agentId)
    : "";

  const management = selectedAgent && agentAccess.management?.agentId === selectedAgent.id
    && agentAccess.management.incarnation === selectedAgent.incarnation
    && selectedAgent.lifecycle.toLowerCase() !== "deleted"
    ? agentAccess.management : undefined;

  return (
    <div
      className="app-shell"
      data-panel={effectiveRightPanelOpen ? "open" : "closed"}
      data-panel-mode={rightPanelMode}
      data-nav-collapsed={navCollapsed}
      data-panel-full={panelLayout.full}
      data-mobile-nav-open={mobileNavOpen}
      style={{ "--panel-w": `${panelLayout.width}px`, "--nav-w": `${NAV_WIDTH}px` } as CSSProperties}
    >
      <aside className="sidebar" aria-label="Holon navigation">
        <div className="sidebar-brand">
          <a
            className="brand-link"
            href="https://holon.run"
            target="_blank"
            rel="noreferrer"
            aria-label={t("common.openWebsite")}
            title={t("common.openWebsite")}
          >
            <span className="brand-mark" aria-hidden="true">
              <img src={holonMarkUrl} alt="" />
            </span>
            <span className="brand-name">Holon</span>
          </a>
          <a
            className="brand-icon-link"
            href="https://github.com/holon-run/holon"
            target="_blank"
            rel="noreferrer"
            aria-label={t("common.openGithub")}
            title={t("common.openGithub")}
          >
            <svg aria-hidden="true" viewBox="0 0 16 16" width="16" height="16">
              <path
                fill="currentColor"
                fillRule="evenodd"
                d="M8 0C3.58 0 0 3.58 0 8c0 3.54 2.29 6.53 5.47 7.59.4.07.55-.17.55-.38 0-.19-.01-.82-.01-1.49-2.01.37-2.53-.49-2.69-.94-.09-.23-.48-.94-.82-1.13-.28-.15-.68-.52-.01-.53.63-.01 1.08.58 1.23.82.72 1.21 1.87.87 2.33.66.07-.52.28-.87.51-1.07-1.78-.2-3.64-.89-3.64-3.95 0-.87.31-1.59.82-2.15-.08-.2-.36-1.02.08-2.12 0 0 .67-.21 2.2.82a7.6 7.6 0 0 1 4 0c1.53-1.03 2.2-.82 2.2-.82.44 1.1.16 1.92.08 2.12.51.56.82 1.28.82 2.15 0 3.07-1.87 3.75-3.65 3.95.29.25.54.73.54 1.48 0 1.07-.01 1.93-.01 2.2 0 .21.15.46.55.38A8.01 8.01 0 0 0 16 8c0-4.42-3.58-8-8-8Z"
                clipRule="evenodd"
              />
            </svg>
          </a>
          <button
            className="nav-collapse"
            type="button"
            aria-label={mobileNavOpen ? t("app.collapseNav") : navCollapsed ? t("app.expandNav") : t("app.collapseNav")}
            title={`${mobileNavOpen ? t("app.collapseNav") : navCollapsed ? t("app.expandNav") : t("app.collapseNav")} (${formatShortcutHint("toggleSidebar", applePlatform)})`}
            onClick={handleToggleSidebarShortcut}
          >
            <ChevronLeft size={18} />
          </button>
        </div>

        <nav className="global-nav primary-global-nav" aria-label="Global navigation">
          {primaryGlobalRoutes.filter((item) => item.key === "dashboard").map((item) => {
            const isActive = item.activeRoutes.includes(route);
            return (
              <button
                className={isActive ? "is-active" : ""}
                key={item.key}
                type="button"
                aria-label={t(item.labelKey)}
                title={t(item.labelKey)}
                onClick={() => navigateRoute(item.key)}
              >
                <item.icon size={16} />
                <strong>{t(item.labelKey)}</strong>
                {effectiveAttentionCount > 0 ? (
                  <span className="nav-attention-badge">{effectiveAttentionCount}</span>
                ) : null}
              </button>
            );
          })}
          <button
            type="button"
            className="nav-quick-switcher-trigger"
            aria-label={t("shortcuts.quickSwitcher")}
            title={`${t("shortcuts.quickSwitcher")} (${formatShortcutHint("quickSwitcher", applePlatform)})`}
            onClick={() => setQuickSwitcherOpen(true)}
          >
            <Command size={16} />
            <strong>{t("shortcuts.quickSwitchNav")}</strong>
            <kbd className="nav-shortcut" aria-hidden="true">{formatShortcutHint("quickSwitcher", applePlatform)}</kbd>
          </button>
          {primaryGlobalRoutes.filter((item) => item.key !== "dashboard").map((item) => {
            const isActive = item.activeRoutes.includes(route);
            return (
              <button
                className={isActive ? "is-active" : ""}
                key={item.key}
                type="button"
                aria-label={t(item.labelKey)}
                title={
                  item.key === "search"
                    ? `${t(item.labelKey)} (${formatShortcutHint("messageSearch", applePlatform)})`
                    : t(item.labelKey)
                }
                onClick={() => navigateRoute(item.key)}
              >
                <item.icon size={16} />
                <strong>{t(item.labelKey)}</strong>
                {item.key === "search" ? (
                  <kbd className="nav-shortcut" aria-hidden="true">{formatShortcutHint("messageSearch", applePlatform)}</kbd>
                ) : null}
              </button>
            );
          })}
        </nav>

        <section className="side-section agent-switcher" aria-label={t("app.agents")}>
          <div className="side-heading">
            <span>{t("app.agents")}</span>
            <strong>{sidebarRoster.totalRootCount}</strong>
            <button
              className="side-heading-add"
              type="button"
              aria-label={t("app.createAgentTitle")}
              title={t("app.createAgentTitle")}
              onClick={async () => {
                if (templateCatalog.source === "fixture" && !templateCatalogLoading) {
                  await refreshTemplateCatalog();
                }
                setShowCreateAgentModal(true);
              }}
            >
              +
            </button>
          </div>
          <div className="agent-sidebar-filters">
            <input
              ref={agentFilterInputRef}
              className="agent-filter"
              aria-label={t("rightPanel.filterAgents")}
              aria-controls="sidebar-agent-list"
              aria-activedescendant={sidebarKbActiveDomId}
              placeholder={t("rightPanel.filterAgents")}
              value={agentFilter}
              onFocus={() => setSidebarFilterFocused(true)}
              onBlur={() => {
                setSidebarFilterFocused(false);
                setSidebarFilterKeyNav(false);
              }}
              onChange={(event) => setAgentFilter(event.target.value)}
              onKeyDown={(event) => {
                if (event.defaultPrevented || isImeComposing(event)) return;
                const hasNavModifier = event.altKey || event.ctrlKey || event.metaKey || event.shiftKey;
                if (event.key === "ArrowDown") {
                  if (hasNavModifier || navigableSidebarAgents.length === 0) return;
                  event.preventDefault();
                  const nextIdx = sidebarFilterKeyNav
                    ? (sidebarFilterActiveIndex + 1) % navigableSidebarAgents.length
                    : (agentFilter.trim() && navigableSidebarAgents.length > 1 ? 1 : 0);
                  setSidebarFilterKeyNav(true);
                  setSidebarFilterActiveIndex(nextIdx);
                  const targetId = navigableSidebarAgents[nextIdx]?.agentId;
                  if (targetId) {
                    agentListRef.current
                      ?.querySelector<HTMLElement>(`[data-sidebar-agent-id="${CSS.escape(targetId)}"]`)
                      ?.scrollIntoView({ block: "nearest" });
                  }
                  return;
                }
                if (event.key === "ArrowUp") {
                  if (hasNavModifier || navigableSidebarAgents.length === 0) return;
                  event.preventDefault();
                  const prevIdx = sidebarFilterKeyNav
                    ? (sidebarFilterActiveIndex - 1 + navigableSidebarAgents.length) % navigableSidebarAgents.length
                    : navigableSidebarAgents.length - 1;
                  setSidebarFilterKeyNav(true);
                  setSidebarFilterActiveIndex(prevIdx);
                  const targetId = navigableSidebarAgents[prevIdx]?.agentId;
                  if (targetId) {
                    agentListRef.current
                      ?.querySelector<HTMLElement>(`[data-sidebar-agent-id="${CSS.escape(targetId)}"]`)
                      ?.scrollIntoView({ block: "nearest" });
                  }
                  return;
                }
                if (event.key === "Enter") {
                  if (hasNavModifier) return;
                  const target = navigableSidebarAgents[sidebarFilterActiveIndex];
                  if (!target) return;
                  event.preventDefault();
                  navigateAgent(target.agentId, undefined, {
                    incarnation: target.incarnation,
                    fromAgentId: target.fromAgentId,
                    focusComposer: true,
                  });
                  setAgentFilter("");
                  setSidebarFilterKeyNav(false);
                  agentFilterInputRef.current?.blur();
                  return;
                }
                if (event.key === "Escape") {
                  if (hasNavModifier) return;
                  event.preventDefault();
                  if (agentFilter) {
                    setAgentFilter("");
                    setSidebarFilterKeyNav(false);
                  } else {
                    agentFilterInputRef.current?.blur();
                  }
                }
              }}
            />
            <span className="sr-only" role="status" aria-live="polite" aria-atomic="true">
              {sidebarKbActiveLabel}
            </span>
            {sidebarWorkspaceOptions.length > 1 ? (
              <select
                className="agent-workspace-filter"
                aria-label={t("app.filterByWorkspace")}
                value={sidebarWorkspaceFilter}
                onChange={(event) => setSidebarWorkspaceFilter(event.target.value)}
              >
                <option value={ALL_WORKSPACES_FILTER}>{t("app.allWorkspaces")}</option>
                {sidebarWorkspaceOptions.map((opt) => (
                  <option key={opt.key} value={opt.key}>
                    {opt.label} ({opt.count})
                  </option>
                ))}
              </select>
            ) : null}
          </div>
          {route === "agent"
          && selectedAgent
          && !navigableSidebarAgents.some((target) => target.agentId === selectedAgent.id) ? (
            <button
              className="current-agent-shortcut"
              type="button"
              data-sidebar-current-agent="true"
              onClick={() => {
                navigateAgent(selectedAgent.id, undefined, {
                  incarnation: selectedAgent.incarnation,
                  fromAgentId: selectedAgent.directSupervisorAgentId ?? undefined,
                });
                setAgentFilter("");
                setSidebarWorkspaceFilter(ALL_WORKSPACES_FILTER);
              }}
            >
              <span className="current-agent-shortcut-label">{t("shortcuts.currentAgent")}</span>
              <strong>{selectedAgent.name ?? selectedAgent.id}</strong>
            </button>
          ) : null}
          <div id="sidebar-agent-list" className="agent-list" ref={agentListRef}>
            {bootstrap.agents.length === 0 ? (
              <div className="agent-list-state" role="status">
                <strong>{loading ? t("status.syncing") : t("dashboard.noAgentsTitle")}</strong>
                <span>{loading ? t("boot.body") : t("dashboard.startAgent")}</span>
                {!loading ? (
                  <button
                    className="button button-primary"
                    type="button"
                    onClick={openOnboarding}
                  >
                    {t("dashboard.createFirstAgent")}
                  </button>
                ) : null}
              </div>
            ) : sidebarRoster.roots.length === 0 && sidebarRoster.orphanSubagents.length === 0 ? (
              <div className="agent-list-state" role="status">
                <strong>{t("dashboard.noMatchingAgents")}</strong>
              </div>
            ) : (
              <>
                {sidebarRoster.roots.map((group) => {
                  const rootId = group.root.id;
                  const currentLimit = subagentLimitByRootId[rootId] ?? SIDEBAR_SUBAGENT_INITIAL_LIMIT;
                  const subtree = deriveSidebarSubtreeState(group, {
                    openOverride: subtreeOpenByRootId[rootId],
                    visibleLimit: currentLimit,
                    navCompact: navCollapsed && !mobileNavOpen,
                  });
                  const toggleSubtree = () => {
                    const nextOpen = subtree.subtreeCollapsed;
                    setSubtreeOpenByRootId((current) => ({ ...current, [rootId]: nextOpen }));
                    if (!nextOpen) {
                      setSubagentLimitByRootId((current) => {
                        if (!(rootId in current)) return current;
                        const next = { ...current };
                        delete next[rootId];
                        return next;
                      });
                    }
                  };
                  const showMoreSubagents = () => {
                    const nextLimit = Math.max(currentLimit, group.activeChildren.length) + SIDEBAR_SUBAGENT_LOAD_STEP;
                    setSubagentLimitByRootId((current) => ({ ...current, [rootId]: nextLimit }));
                    if (!group.foldedState?.loaded || group.foldedState.stale) {
                      void loadFoldedSubagents(rootId, {
                        refresh: Boolean(group.foldedState?.stale),
                        limit: Math.min(100, Math.max(20, nextLimit)),
                      });
                    } else if (subtree.shouldFetchNextPageOnMore) {
                      void loadFoldedSubagents(rootId, { append: true });
                    }
                  };
                  return (
                    <div className="agent-root-group" data-root-agent-id={rootId} key={rootId}>
                      {renderSidebarAgentEntry(group.root, {
                        hasSubtree: subtree.hasSubtree,
                        subagentCount: subtree.badgeCount,
                        subtreeCollapsed: subtree.subtreeCollapsed,
                        subtreeToggleDisabled: subtree.lockedOpenByFilter,
                        collapsedChildAttention: subtree.collapsedChildAttention,
                        onToggleSubtree: toggleSubtree,
                      })}
                      {subtree.showSubtree ? (
                        <div className="agent-subagent-tree" data-depth="1" role="group" aria-label={group.root.name ?? rootId}>
                          {group.activeChildren.map((child) =>
                            renderSidebarAgentEntry(child.agent, {
                              isSubagent: true,
                              viaLabel: child.viaLabel,
                              fromAgentId: child.agent.directSupervisorAgentId ?? rootId,
                            }),
                          )}
                          {subtree.visibleFoldedChildren.map(({ item, viaLabel }) => {
                            const isSelected = route === "agent" && selectedAgentId === item.agentId;
                            const viaText = viaLabel ? t("app.viaAgent", { name: viaLabel }) : undefined;
                            const secondary = [
                              viaText,
                              item.latestBriefPreview || (item.name && item.name !== item.agentId ? item.agentId : undefined),
                            ]
                              .filter(Boolean)
                              .join(" · ");
                              const isFoldedKbActive =
                                sidebarFilterFocused
                                && (agentFilter.trim().length > 0 || sidebarFilterKeyNav)
                                && navigableSidebarAgents[sidebarFilterActiveIndex]?.agentId === item.agentId;
                              return (
                              <button
                                key={`folded:${item.agentId}`}
                                id={sidebarAgentDomId(item.agentId)}
                                type="button"
                                className={`agent-folded-row${isSelected ? " is-selected" : ""}${isFoldedKbActive ? " is-kb-active" : ""}`}
                                aria-current={isSelected ? "page" : undefined}
                                data-kb-active={isFoldedKbActive ? "true" : undefined}
                                data-sidebar-agent-id={item.agentId}
                                data-subagent-depth="1"
                                title={`${item.name ? `${item.name} (${item.agentId})` : item.agentId}${viaText ? ` · ${viaText}` : ""} · ${item.postureReason}`}
                                onClick={() =>
                                  navigateAgent(item.agentId, undefined, {
                                    incarnation: item.incarnation,
                                    fromAgentId: item.directSupervisorAgentId ?? rootId,
                                  })
                                }
                              >
                                <AgentAvatar agentId={item.agentId} expression="sleeping" />
                                <span className="agent-folded-main">
                                  <strong>{item.name ?? item.agentId}</strong>
                                  {secondary ? (
                                    <span className="agent-folded-meta" title={secondary}>
                                      {truncateToWidth(secondary, AGENT_ROW_SUMMARY_MAX_WIDTH)}
                                    </span>
                                  ) : null}
                                </span>
                              </button>
                            );
                          })}
                          {group.foldedState?.loading && subtree.visibleFoldedChildren.length === 0 && !subtree.hasActiveChildren ? (
                            <div className="agent-folded-status" role="status">
                              <LoaderCircle size={12} className="spin" aria-hidden="true" />
                              <span>{t("app.foldedSubagentsLoading")}</span>
                            </div>
                          ) : group.foldedState?.error && subtree.visibleFoldedChildren.length === 0 ? (
                            <div className="agent-folded-status is-error" role="alert">
                              <span>{group.foldedState.error}</span>
                              <button
                                type="button"
                                className="agent-folded-action"
                                onClick={() => void loadFoldedSubagents(rootId, { refresh: true })}
                              >
                                {t("app.foldedSubagentsRetry")}
                              </button>
                            </div>
                          ) : !subtree.hasActiveChildren && subtree.visibleFoldedChildren.length === 0 && group.foldedState?.loaded ? (
                            <div className="agent-folded-status">{t("app.foldedSubagentsEmpty")}</div>
                          ) : null}
                          {subtree.hasMore
                            && !(group.foldedState?.loading && subtree.visibleFoldedChildren.length === 0 && !subtree.hasActiveChildren)
                            && !(group.foldedState?.error && subtree.visibleFoldedChildren.length === 0) ? (
                            <button
                              type="button"
                              className="agent-folded-more"
                              disabled={Boolean(group.foldedState?.loading)}
                              onClick={showMoreSubagents}
                            >
                              {group.foldedState?.loading
                                ? t("app.foldedSubagentsLoading")
                                : subtree.remainingCount > 0
                                  ? t("app.subagentsShowMoreCount", { count: subtree.remainingCount })
                                  : t("app.subagentsShowMore")}
                            </button>
                          ) : null}
                        </div>
                      ) : null}
                    </div>
                  );
                })}
                {sidebarRoster.orphanSubagents.map((child) =>
                  renderSidebarAgentEntry(child.agent, {
                    isSubagent: true,
                    viaLabel: child.viaLabel,
                    fromAgentId: child.agent.directSupervisorAgentId ?? child.agent.rootSupervisorAgentId ?? undefined,
                  }),
                )}
              </>
            )}
          </div>
        </section>

        <div className="sidebar-bottom">
          <ConnectionStatus
            connection={bootstrap.connection}
            loading={loading}
            route={route}
            activeSettingsTab={activeSettingsTab}
            onRetry={() => refresh()}
            onOpenSettings={() => {
              if (
                route === "settings"
                && (activeSettingsTab === "skills" || activeSettingsTab === "templates" || activeSettingsTab === "connectorCatalog")
              ) {
                openSettingsTab("general");
              } else {
                navigateRoute("settings");
              }
            }}
            onOpenSkills={() => openSettingsTab("skills")}
            onOpenTemplates={() => openSettingsTab("templates")}
            onOpenConnectorCatalog={() => openSettingsTab("connectorCatalog")}
          />
        </div>
      </aside>
      {mobileNavOpen ? (
        <button
          className="mobile-nav-scrim"
          type="button"
          aria-label={t("app.collapseNav")}
          onClick={() => setMobileNavOpen(false)}
        />
      ) : null}

      <main className="main-shell" inert={effectiveRightPanelOpen && panelLayout.full}>
        <NotificationCenter onNavigate={openNotificationTarget} allowPermissionPrompt={route === "dashboard"} />
        <header className="topbar">
          <div className="topbar-primary">
            <div className="top-title">
              <Button
                className="mobile-nav-toggle"
                type="button"
                size="icon"
                variant="ghost"
                aria-label={mobileNavOpen ? t("app.collapseNav") : t("app.expandNav")}
                aria-expanded={mobileNavOpen}
                onClick={() => setMobileNavOpen((open) => !open)}
              >
                <Menu size={18} />
                {effectiveAttentionCount > 0 ? (
                  <span className="mobile-nav-attention-dot" aria-hidden="true" />
                ) : null}
              </Button>
              {route === "agent" ? (
                <Button
                  className="back-button"
                  type="button"
                  size="icon"
                  variant="ghost"
                  aria-label={t("nav.dashboard")}
                  onClick={() => navigateRoute("dashboard")}
                >
                  <ArrowLeft size={16} />
                </Button>
              ) : null}
              <div>
                <strong title={route === "agent" && selectedAgent?.name ? `${selectedAgent.name} (${selectedAgent.id})` : undefined}>{route === "agent" ? (selectedAgent?.name ?? selectedAgent?.id ?? selectedAgentId) || t("rightPanel.agent") : route === "search" ? t("nav.search") : route === "skills" || route === "skillDetail" ? t("nav.skills") : route === "templates" || route === "templateDetail" ? t("nav.templates") : route === "settings" ? `${t("nav.settings")} · ${t(SETTINGS_TAB_LABEL_KEYS[activeSettingsTab])}` : t("nav.dashboard")}</strong>
                {route === "agent" && selectedAgentStatus ? (
                  <>
                    <AgentStatusIndicator
                      className="header-status"
                      status={selectedAgentStatus}
                      showLabel={selectedAgentStatus.kind !== "ready"}
                      data-tooltip-pos="bottom"
                    />
                    {(() => {
                      const primaryWs = selectedAgent ? resolvePrimaryAgentWorkspace(selectedAgent) : null;
                      if (!primaryWs || !selectedAgent) return null;
                      const chipLabel = primaryWs.branch ? `${primaryWs.name} · ${primaryWs.branch}` : primaryWs.name;
                      const chipTitle = primaryWs.path ? `${chipLabel} — ${primaryWs.path}` : chipLabel;
                      return (
                        <button
                          type="button"
                          className="topbar-workspace-chip"
                          title={chipTitle}
                          onClick={() =>
                            showFileBrowser(selectedAgent.id, {
                              workspaceId: primaryWs.workspaceId,
                              path: "",
                              executionRootId: primaryWs.executionRootId,
                            })
                          }
                        >
                          <Folder size={12} aria-hidden="true" />
                          <span className="topbar-workspace-name">{chipLabel}</span>
                        </button>
                      );
                    })()}
                    {activeAgent && activeAgentPendingReminders.length > 0 ? (
                      <HeaderPendingReminder
                        reminders={activeAgentPendingReminders}
                        onOpenWorkItem={(id) => {
                          const work = useRuntimeStore.getState().sessionsByAgentId[activeAgent.id]?.workItemDetailsById[id]?.workItem;
                          showWorkItemDetail(activeAgent.id, work ?? { id, objective: id, state: "unknown" });
                        }}
                      />
                    ) : null}
                  </>
                ) : route === "dashboard" ? (
                  <span>
                    {effectiveAttentionCount > 0
                      ? t("app.subtitleDashboard", { count: bootstrap.agents.length, attention: effectiveAttentionCount })
                      : t("app.subtitleDashboardAllClear", { count: bootstrap.agents.length })}
                  </span>
                ) : null}
              </div>
            </div>
            <div className="top-actions">
              {developerDiagnosticsEnabled ? (
                <button
                  className="runtime-trace-global-indicator"
                  type="button"
                  onClick={() => navigateRoute("settings")}
                >
                  <span aria-hidden="true" />
                  {t("runtimeTrace.recording")}
                </button>
              ) : null}
              {agentTopControls}
              <Button
                type="button"
                size="icon"
                variant="ghost"
                className="topbar-shortcut-help-btn"
                aria-label={t("shortcuts.shortcutHelp")}
                title={`${t("shortcuts.shortcutHelp")} (${formatShortcutHint("shortcutHelp", applePlatform)})`}
                onClick={() => setShortcutHelpOpen(true)}
              >
                <Keyboard size={16} aria-hidden="true" />
              </Button>
              {route === "agent" ? (
                <Button
                  type="button"
                  size="icon"
                  variant={effectiveRightPanelOpen ? "secondary" : "ghost"}
                  aria-label={t("rightPanel.contextPanel")}
                  aria-pressed={effectiveRightPanelOpen}
                  title={`${t("rightPanel.contextPanel")} (${formatShortcutHint("toggleRightPanel", applePlatform)})`}
                  onClick={toggleRightPanel}
                >
                  <PanelRight size={16} aria-hidden="true" />
                </Button>
              ) : null}
            </div>
          </div>
        </header>

        {route === "dashboard" ? (
          <DashboardPage
            agents={visibleAgents}
            metrics={dashboardMetrics}
            pendingNotifications={pendingNotifications}
            unreadByAgentId={unreadByAgentId}
            onIgnoreNotification={(id) => runtimeNotificationSync.ignorePending(id)}
            onIgnoreAllNotifications={() => runtimeNotificationSync.ignoreAllPending()}
            onOpenNotificationTarget={openNotificationTarget}
            connection={bootstrap.connection}
            discovery={discovery}
            loading={loading}
            onRefresh={() => {
              void refresh();
            }}
            onOpenAgent={navigateAgent}
          />
        ) : null}
        {route === "agent" && agentCreation && agentCreation.creation.identity.incarnation === agentAccess.agent?.incarnation ? (
          <AgentCreationStatus key={`${agentCreationContext}:${agentCreation.creation.receipt.receipt_id}`}
            progress={agentCreation} onRefresh={() => refreshAgentCreation(agentCreation.creation.identity.agent_id)} />
        ) : null}
        {route === "agent" && activeAgent ? (
          <AgentPage
            key={activeAgent.id}
            agent={activeAgent}
            agents={visibleAgents}
            onOpenAgent={navigateAgent}
            sendDisabledReason={sendDisabledReason}
            onStartAgent={management && inputStopped && !inputInitializing && rosterAgent?.id === activeAgent.id
              && rosterAgent.incarnation === activeAgent.incarnation
              ? () => controlAgent(management, "start") : undefined}
            parentAgentId={agentAccess.parentAgentId ?? fromAgentParam}
            parentAgentName={resolveAgentDisplayName(agentAccess.parentAgentId ?? fromAgentParam, sidebarRoster.displayNameById)}
            parentTaskId={agentAccess.parentTaskId}
            onBackToParent={(agentAccess.parentAgentId ?? fromAgentParam)
              ? () => navigateAgent(agentAccess.parentAgentId ?? fromAgentParam!)
              : undefined}
            conversation={
              conversationSession.scopeKey === null
                ? undefined
                : {
                    model: conversationSession.model,
                    scopeKey: conversationSession.scopeKey,
                    backgroundAccessCheck: agentAccess.status === "revalidating",
                    accessRefreshNotice: agentAccess.error || stateRefreshDelayed
                      ? t("agentAccess.refreshDelayed") : undefined,
                    onRetryAccess: agentAccess.status === "error" ? agentAccess.retry : undefined,
                    location: conversationSession.location,
                    browsing: conversationSession.browsing,
                    hasNewerHistory: conversationSession.hasNewerHistory,
                    newerHistoryState: conversationSession.newerHistoryState,
                    onLoadNewerHistory: conversationSession.loadNewerHistory,
                    onRetryLocation: conversationSession.locateSource,
                    onReturnToLatest: () => {
                      setAgentNavigation(null);
                      conversationSession.returnToLatest();
                      replaceBrowserRoute("agent", activeAgent.id);
                    },
                    toolDetails: selectedAgentSession?.toolExecutionDetailsById,
                    selectedActivityId: rightPanelOpen && rightPanelView && rightPanelView.agentId === activeAgentId
                      ? rightPanelView.kind === "tool_execution_detail" ? `tool:${rightPanelView.toolExecutionId}`
                        : rightPanelView.kind === "activity_inspector" ? rightPanelView.activity.id : undefined
                      : undefined,
                    onLoadToolDetail: (id, revision) => {
                      void loadAgentToolExecutionDetail(activeAgentId, id, undefined, revision);
                    },
                    onLoadOlderHistory: conversationSession.loadOlderHistory,
                    onInspectActivity: (activity) => {
                      if (activeAgentId !== undefined) {
                        inspectActivity(activeAgentId, activity);
                      }
                    },
                    onLoadMessageText: (messageId) => activeAgentId !== undefined
                      ? fetchAgentMessageText(activeAgentId, messageId)
                      : Promise.resolve(null),
                    onLoadBrief: conversationSession.loadBrief,
                    onLoadDetail: conversationSession.loadDetail,
                    onLoadOlderActivities: conversationSession.loadOlderActivities,
                    onPreviewTurnDeletion: conversationSession.previewTurnDeletion,
                    onDeleteTurnContent: conversationSession.deleteTurnContent,
                    onRetry: conversationSession.retry,
                    onOpenWorkItemId: (id) => {
                      const state = useRuntimeStore.getState();
                      if (state.selectedAgentId !== activeAgent.id) return;
                      const work = state.sessionsByAgentId[activeAgent.id]?.workItemDetailsById[id]?.workItem;
                      showWorkItemDetail(activeAgent.id, work ?? { id, objective: id, state: "unknown" });
                    },
                    briefRecord: conversationSession.briefRecord,
                    briefLoadState: conversationSession.briefState,
                    detailLoadState: conversationSession.detailState,
                  }
            }
            detail={selectedAgentDetail}
            sendingPrompt={selectedAgentSession?.sendingPrompt ?? false}
            abortingRun={selectedAgentSession?.abortingRun ?? false}
            abortError={selectedAgentSession?.abortError}
            promptError={selectedAgentSession?.promptError}
            modelCatalog={modelCatalog}
            modelCatalogLoading={modelCatalogLoading}
            modelCatalogError={selectedAgentSession?.modelError ?? modelCatalogError}
            syncError={selectedAgentSession?.syncError}
            syncRetryAttempt={selectedAgentSession?.syncRetryAttempt}
            historyTruncated={false}
            conversationReady={conversationSession.conversationReady}
            navigationPending={agentNavigation?.agentId === activeAgent.id && conversationSession.location?.kind !== "ready"}
            onRefreshModels={refreshModelCatalog}
            onSetAcpModel={(modelId) => setAgentAcpModel(activeAgent.id, modelId)}
            onSetAcpThinkingLevel={(level) => setAgentAcpThinkingLevel(activeAgent.id, level)}
            onRefreshAcpModels={() => refreshAgentAcpModels(activeAgent.id)}
            onSetModel={(model, reasoningEffort, serviceTier) => setAgentModel(activeAgent.id, model, reasoningEffort, serviceTier)}
            onClearModel={() => clearAgentModel(activeAgent.id)}
            onRetrySync={() => retryAgentSync(activeAgent.id)}
            onSendPrompt={async (text, attachments) => {
              // Read admission is separate from an explicit, server-validated send.
              try {
                await sendOperatorPrompt(activeAgent.id, text, attachments, activeAgent.incarnation);
              } catch (error) {
                agentAccess.rejectInput(error);
                throw error;
              }
            }}
            onAbortCurrentRun={(runId) => abortCurrentRun(activeAgent.id, runId)}
            onConversationRead={markSelectedAgentConversationRead}
            conversationUnreadCount={activeAgentBriefReadState?.unread_count ?? 0}
            onOpenWorkItem={(work) => {
              showWorkItemDetail(activeAgent.id, work);
            }}
            onOpenTask={(task) => {
              showTaskDetail(activeAgent.id, task);
            }}
            composerFocusRequest={composerFocusRequest}
          />
        ) : null}
        {route === "agent" && !activeAgent && agentAccess.historyRead ? (
          <HistoryOnlyAgentPage
            key={conversationSession.scopeKey}
            agentId={agentAccess.historyRead.agentId}
            session={conversationSession}
            onRetryAccess={agentAccess.retry}
            onReturnToLatest={() => {
              setAgentNavigation(null);
              conversationSession.returnToLatest();
              replaceBrowserRoute("agent", agentAccess.historyRead!.agentId);
            }}
          />
        ) : null}
        {route === "agent" && !activeAgent && !agentAccess.historyRead ? (
          <MissingAgentPage
            agentId={selectedAgentId}
            status={agentAccess.status}
            error={agentAccess.error}
            parentAgentId={agentAccess.parentAgentId ?? fromAgentParam}
            onBackToParent={(agentAccess.parentAgentId ?? fromAgentParam)
              ? () => navigateAgent(agentAccess.parentAgentId ?? fromAgentParam!)
              : undefined}
            onRetry={agentAccess.retry}
          />
        ) : null}
        {route === "search" ? (
          <SearchPage
            agents={bootstrap.agents}
            selectedAgentId={selectedAgentId}
            search={search}
            loading={searchLoading}
            error={searchError}
            resultContentBySourceRef={searchResultContentBySourceRef}
            resultContentLoadingBySourceRef={searchResultContentLoadingBySourceRef}
            resultContentErrorBySourceRef={searchResultContentErrorBySourceRef}
            onSearch={handleSearchPageSearch}
            onLoadResultContent={loadSearchResultContent}
            onOpenAgent={navigateAgent}
            externalQuery={externalSearchQuery}
            onConsumeExternalQuery={consumeExternalSearchQuery}
          />
        ) : null}
        {route === "skillDetail" ? (
          <SkillDetailPage
            skillId={selectedSkillId}
            detail={skillDetail}
            loading={skillDetailLoading}
            error={skillDetailError}
            onBack={() => openSettingsTab("skills")}
            onRefresh={() => refreshSkillDetail(selectedSkillId, selectedSkillAgentId || undefined)}
          />
        ) : null}
        {route === "templateDetail" ? (
          <TemplateDetailPage
            catalogId={selectedTemplateId}
            detail={templateDetail}
            loading={templateDetailLoading}
            error={templateDetailError}
            onBack={() => openSettingsTab("templates")}
            onRefresh={() => refreshTemplateDetail(selectedTemplateId)}
            onRemoveTemplate={removeTemplate}
            onCreateAgent={(template) => { setCreateAgentTemplate(template); setShowCreateAgentModal(true); }}
          />
        ) : null}
        {route === "settings" || route === "skills" || route === "templates" || route === "connectorCatalog" ? (
          <SettingsPage
            connection={bootstrap.connection}
            modelCatalog={modelCatalog}
            modelCatalogLoading={modelCatalogLoading}
            modelCatalogError={modelCatalogError}
            runtimeConfig={runtimeConfig}
            runtimeConfigLoading={runtimeConfigLoading}
            runtimeConfigSaving={runtimeConfigSaving}
            runtimeConfigError={runtimeConfigError}
            onStartOnboarding={bootstrap.agents.length === 0 ? openOnboarding : undefined}
            setupTarget={setupTarget}
            onRefreshModels={refreshModelCatalog}
            onRefreshRuntimeConfig={refreshRuntimeConfig}
            onUpdateRuntimeConfig={updateRuntimeConfig}
            onDownloadLocalOnnxPreset={downloadLocalOnnxPreset}
            onCancelLocalOnnxPreset={cancelLocalOnnxPreset}
            credentialStore={credentialStore}
            credentialStoreLoading={credentialStoreLoading}
            onRefreshCredentialStore={refreshCredentialStore}
            onSetCredential={setCredential}
            onDeleteCredential={deleteCredential}
            agents={bootstrap.agents}
            codexDeviceLogin={codexDeviceLogin}
            onStartCodexDeviceLogin={startCodexDeviceLogin}
            onClearCodexDeviceLogin={clearCodexDeviceLogin}
            activeTab={route === "skills" ? "skills" : route === "templates" ? "templates" : route === "connectorCatalog" ? "connectorCatalog" : activeSettingsTab}
            onActiveTabChange={setActiveSettingsTab}
            skillsCount={skillCatalog.source === "http" ? skillCatalog.catalog.length : undefined}
            templatesCount={templateCatalog.source === "http" ? templateCatalog.catalog.length : undefined}
            skillsSection={
              <SkillsPage
                embedded
                catalog={skillCatalog}
                loading={skillCatalogLoading}
                error={skillCatalogError}
                installJobs={skillInstallJobs}
                onRefresh={refreshSkillCatalog}
                onUpdateSkill={updateSkillCatalog}
                onDismissJob={dismissSkillJob}
                onAddSkill={addSkillToCatalog}
                onRemoveSkill={removeSkillFromCatalog}
                onOpenSkill={navigateSkill}
              />
            }
            templatesSection={
              <TemplatesPage
                embedded
                catalog={templateCatalog}
                loading={templateCatalogLoading}
                syncInProgress={templateSyncInProgress}
                syncMessage={templateSyncMessage}
                error={templateCatalogError}
                onRefresh={refreshTemplateCatalog}
                onSyncSources={syncTemplateRemoteSources}
                onInstallTemplate={installTemplate}
                onRemoveTemplate={removeTemplate}
                onOpenTemplate={navigateTemplate}
                onCreateAgent={(template) => { setCreateAgentTemplate(template); setShowCreateAgentModal(true); }}
                onAddRemoteSource={addTemplateRemoteSource}
                onRemoveRemoteSource={removeTemplateRemoteSource}
                onDismissDiagnostics={dismissTemplateDiagnostics}
                onDismissError={dismissTemplateError}
              />
            }
          />
        ) : null}
      </main>

      {route === "agent" && selectedAgent ? (
        <RightSidePanel
          key={`${bootstrap.connection.mode}:${bootstrap.connection.baseUrl}:${panelScopeGeneration}:${selectedAgent.id}`}
          full={panelLayout.full}
          width={panelLayout.width}
          onResize={panelLayout.resizePanel}
          agent={selectedAgent}
          onControlAgent={management ? (action) => controlAgent(management, action) : undefined}
          onDeleteAgent={management ? async () => {
            if (await deleteAgent(management, true) && useRuntimeStore.getState().route === "dashboard") {
              pushBrowserRoute("dashboard");
            }
          } : undefined}
          onRenameAgent={management && isAgentRenameable(selectedAgent) ? (name) => renameAgentAction(management, name) : undefined}
          connection={bootstrap.connection}
          skillCatalog={agentSkillCatalog}
          availableSkillCatalog={skillCatalog}
          skillCatalogLoading={agentSkillCatalogLoading}
          availableSkillCatalogLoading={skillCatalogLoading}
          skillCatalogError={agentSkillCatalogError}
          workItemDetailsById={selectedAgentSession?.workItemDetailsById ?? {}}
          taskDetailsById={selectedAgentSession?.taskDetailsById ?? {}}
          toolExecutionDetailsById={selectedAgentSession?.toolExecutionDetailsById ?? {}}
          view={rightPanelView?.agentId === selectedAgent.id ? rightPanelView : undefined}
          open={effectiveRightPanelOpen}
          mode={rightPanelMode}
          onToggleMode={toggleRightPanelExpanded}
          onOpenWorkItemDetail={(workItem) => {
            showWorkItemDetail(selectedAgent.id, workItem);
          }}
          onOpenTask={(task) => {
            showTaskDetail(selectedAgent.id, task);
          }}
          onOpenConversation={(target) => {
            navigateAgent(target.agent_id, undefined, {
              incarnation: target.incarnation ?? undefined,
              fromAgentId: selectedAgent.id,
            });
          }}
          onRefreshAgentSkills={() => refreshAgentSkillCatalog(selectedAgent.id)}
          onRefreshAvailableSkills={(options) => {
            void refreshSkillCatalog(options);
          }}
          onEnableAgentSkill={management ? (name) => { void enableAgentSkill(management, name); } : undefined}
          onDisableAgentSkill={management ? (name) => { void disableAgentSkill(management, name); } : undefined}
          onOpenSkill={(skillId) => navigateSkill(skillId, selectedAgent.id)}
          onOpenConnectorSettings={() => openSettingsTab("connectors")}
          onShowAgentOverview={showAgentOverview}
          onNavigateBack={navigateBack}
          onSelectView={restoreRightPanelView}
          onBrowseFiles={(location) => {
            showFileBrowser(selectedAgent.id, location);
          }}
          onOpenPlanFile={(location) => {
            const slash = location.path.lastIndexOf("/");
            showFileBrowser(selectedAgent.id, {
              ...location,
              path: slash >= 0 ? location.path.slice(0, slash) : "",
              initialFilePath: location.path,
            });
          }}
          onClose={() => setRightPanelOpen(false)}
        />
      ) : route === "agent" && selectedAgentId ? (
        <AgentOverviewPlaceholder
          status={agentAccess.status}
          error={agentAccess.error}
          open={effectiveRightPanelOpen}
          mode={rightPanelMode}
          full={panelLayout.full}
          onClose={() => setRightPanelOpen(false)}
          onToggleMode={toggleRightPanelExpanded}
          onRetry={agentAccess.retry}
        />
      ) : null}

      <QuickSwitcherModal
        open={quickSwitcherOpen}
        agents={orderedLiveAgents}
        agentStateIsCurrent={agentStateIsCurrent}
        foldedByRootId={foldedSubagentsByRootId}
        displayNameById={sidebarRoster.displayNameById}
        briefReadStateByAgentId={briefReadStateByAgentId}
        recentAgentIds={recentAgentIds}
        rosterActivityByAgentId={rosterActivityByAgentId}
        currentAgentId={route === "agent" ? selectedAgentId : undefined}
        onAgentPage={route === "agent"}
        onSelectAgent={(agentId, context) => {
          navigateAgent(agentId, undefined, { ...context, focusComposer: true });
        }}
        onSearchMessages={(query) => {
          openMessageSearch(query);
        }}
        onNavigateDashboard={() => navigateRoute("dashboard")}
        onOpenCreateAgent={() => {
          if (templateCatalog.source === "fixture" && !templateCatalogLoading) {
            void refreshTemplateCatalog();
          }
          setShowCreateAgentModal(true);
        }}
        onOpenSettingsTab={(tab) => openSettingsTab(tab)}
        onToggleSidebar={handleToggleSidebarShortcut}
        onToggleRightPanel={toggleRightPanel}
        onOpenShortcutHelp={() => setShortcutHelpOpen(true)}
        onClose={() => setQuickSwitcherOpen(false)}
      />

      <ShortcutHelpModal
        open={shortcutHelpOpen}
        onClose={() => setShortcutHelpOpen(false)}
      />

      {showOnboardingModal || onboardingSuspended ? (
        <div hidden={!showOnboardingModal}>
        <OnboardingModal
          key={agentCreationContext}
          active={showOnboardingModal}
          modelCatalog={modelCatalog}
          modelCatalogLoading={modelCatalogLoading}
          runtimeConfig={runtimeConfig}
          runtimeConfigLoading={runtimeConfigLoading}
          templateCatalog={templateCatalog}
          templateCatalogLoading={templateCatalogLoading}
          onSaveModel={saveOnboardingModel}
          onCreateAgent={createTemplateAgent}
          onLookupAgent={lookupCreatedAgent}
          existingAgents={visibleAgents}
          onOpenAgent={(id, incarnation) => { setShowOnboardingModal(false); setOnboardingSuspended(false); navigateAgent(id, undefined, { incarnation }); }}
          onRefresh={() => void refreshRuntimeConfig()}
          onConfigure={(action, provider) => {
            setSetupTarget({ action, provider });
            setOnboardingSuspended(true);
            setShowOnboardingModal(false);
            navigateRoute("settings");
          }}
          onClose={() => { setShowOnboardingModal(false); setOnboardingSuspended(false); }}
        />
        </div>
      ) : null}

      {showCreateAgentModal ? (
        <div className="modal-overlay" role="dialog" aria-modal="true" aria-label={t("app.createAgentTitle")} onClick={(e) => { if (e.target === e.currentTarget && !createAgentBusy) setShowCreateAgentModal(false); }}>
          <div className="modal-card">
            <div className="modal-head">
              <strong>{t("app.createAgentTitle")}</strong>
              <button type="button" className="modal-close" disabled={createAgentBusy} aria-label={t("common.close")} onClick={() => setShowCreateAgentModal(false)}>×</button>
            </div>
            <form className="modal-body" onSubmit={(e) => { e.preventDefault(); void handleCreateAgentSubmit(); }}>
              <label>
                <span>{t("app.agentId")}</span>
                <input
                  value={createAgentId}
                  onChange={(e) => { setCreateAgentId(e.target.value); setCreateAgentError(undefined); }}
                  placeholder="new-agent-id"
                  autoFocus
                  disabled={createAgentBusy || createAgentError?.kind === "uncertain"}
                />
              </label>
              <label>
                <span>{t("app.agentDisplayNameOptional")}</span>
                <input
                  value={createAgentName}
                  onChange={(e) => setCreateAgentName(e.target.value)}
                  placeholder={t("app.agentDisplayNamePlaceholder")}
                  disabled={createAgentBusy || createAgentError?.kind === "uncertain"}
                />
              </label>
              <label>
                <span>{t("app.template")}</span>
                <select
                  value={createAgentTemplate}
                  onChange={(e) => setCreateAgentTemplate(e.target.value)}
                  disabled={createAgentBusy || createAgentError?.kind === "uncertain"}
                >
                  <option value="">{t("app.chooseTemplate")}</option>
                  <option value={BLANK_AGENT_TEMPLATE}>{t("app.blankAgentTemplate")}</option>
                  {templateCatalog.catalog.map((t) => (
                    <option key={t.catalogId} value={t.template}>
                      {t.name} ({t.source})
                    </option>
                  ))}
                </select>
              </label>
              <CreateAgentDriverFields
                driver={createAgentDriver}
                disabled={createAgentBusy || createAgentError?.kind === "uncertain"}
                surface={runtimeConfig.surface}
                loading={runtimeConfigLoading}
                onChange={(driver) => {
                  if (driver?.kind === "acp" && createAgentDriver?.kind !== "acp" && !runtimeConfigLoading) {
                    void refreshRuntimeConfig();
                  }
                  setCreateAgentDriver(driver);
                }}
              />
              {createAgentError ? <AgentCreationError key={`${agentCreationContext}:${createAgentId}:${createAgentError.kind}`} result={createAgentError}
                onCheck={() => lookupCreatedAgent(createAgentId.trim())}
                onOpen={(identity) => { setShowCreateAgentModal(false); navigateAgent(identity.agent_id, undefined, { incarnation: identity.incarnation }); }} /> : null}
              <div className="modal-actions">
                <Button type="button" variant="outline" disabled={createAgentBusy} onClick={() => setShowCreateAgentModal(false)}>
                  {t("common.cancel")}
                </Button>
                <Button type="submit" variant="accent" disabled={!canSubmitCreateAgent({ agentId: createAgentId, templateSelection: createAgentTemplate, busy: createAgentBusy, uncertain: createAgentError?.kind === "uncertain" })}>
                  {createAgentBusy ? t("common.creating") : t("common.create")}
                </Button>
              </div>
            </form>
          </div>
        </div>
      ) : null}
    </div>
  );
}

function BootstrappingPage() {
  const { t } = useTranslation();
  return (
    <main className="boot-page" aria-label={t("boot.title")}>
      <section className="boot-card" role="status" aria-live="polite">
        <img className="boot-mark" src={holonMarkUrl} alt="Holon" />
        <h1>{t("boot.preparing")}</h1>
        <p>{t("boot.body")}</p>
        <span className="site-address">{window.location.host}</span>
        <LoaderCircle className="boot-spinner" size={18} aria-hidden="true" />
      </section>
    </main>
  );
}

function ConnectionStatus({
  connection,
  loading,
  route,
  activeSettingsTab,
  onRetry,
  onOpenSettings,
  onOpenSkills,
  onOpenTemplates,
  onOpenConnectorCatalog,
}: {
  connection: RuntimeConnection;
  loading: boolean;
  route: RouteKey;
  activeSettingsTab: SettingsTabKey;
  onRetry: () => Promise<void>;
  onOpenSettings: () => void;
  onOpenSkills: () => void;
  onOpenTemplates: () => void;
  onOpenConnectorCatalog: () => void;
}) {
  const { t } = useTranslation();
  const currentUser = useRuntimeStore((state) => state.currentUser);
  // OIDC sessions may exist even when the control token is not required.
  const unauthenticatedLocal = currentUser?.authMethod === "local_control"
    && connection.controlTokenRequired === false && !connection.hasToken;
  const [open, setOpen] = useState(false);
  const [retryError, setRetryError] = useState(false);
  const panelRef = useRef<HTMLDivElement>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const closeRef = useRef<HTMLButtonElement>(null);
  const location = connectionLocation(connection, window.location.origin);
  const addressLabel = location.loopback ? `${t("connection.localAddress")} · ${location.host}` : location.host;
  const status = loading ? t("connection.connecting")
    : connection.error ? t("connection.disconnected") : t("connection.connected");
  const isSkillsActive = (route === "settings" && activeSettingsTab === "skills") || route === "skills" || route === "skillDetail";
  const isTemplatesActive = (route === "settings" && activeSettingsTab === "templates") || route === "templates" || route === "templateDetail";
  const isConnectorCatalogActive = route === "settings" && activeSettingsTab === "connectorCatalog";
  const isSettingsActive = route === "settings" && !isSkillsActive && !isTemplatesActive && !isConnectorCatalogActive;
  const isSystemRoute = isSettingsActive || isSkillsActive || isTemplatesActive || isConnectorCatalogActive;

  useEffect(() => {
    if (!open) return;
    closeRef.current?.focus();
    const outside = (event: MouseEvent) => {
      if (!panelRef.current?.contains(event.target as Node)) setOpen(false);
    };
    const escape = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      setOpen(false);
      triggerRef.current?.focus();
    };
    document.addEventListener("mousedown", outside);
    document.addEventListener("keydown", escape);
    return () => {
      document.removeEventListener("mousedown", outside);
      document.removeEventListener("keydown", escape);
    };
  }, [open]);

  return (
    <div className="connection-switcher is-popover" ref={panelRef}>
      <button
        className={`connection-status${connection.error ? " is-error" : ""}${isSystemRoute ? " is-active" : ""}`}
        type="button"
        ref={triggerRef}
        aria-expanded={open}
        aria-haspopup="dialog"
        aria-controls="connection-panel"
        aria-label={`${t("nav.settings")} · ${t("connection.title")}: ${status} · ${addressLabel}`}
        title={`${t("nav.settings")} · ${status} · ${addressLabel}`}
        onClick={() => setOpen(!open)}
      >
        <span className="connection-status-lead">
          <SettingsIcon size={15} aria-hidden="true" />
          <span className="connection-status-title">{t("nav.settings")}</span>
        </span>
        <span className="connection-status-tail">
          <span className={`runtime-dot ${loading ? "connecting" : connection.error ? "error" : ""}`} />
          {connection.error || loading ? (
            <span className="connection-status-label">{status}</span>
          ) : null}
          <ChevronUp size={13} aria-hidden="true" className={`connection-status-chevron${open ? " is-open" : ""}`} />
        </span>
      </button>
      {open ? (
        <div className="connection-panel" id="connection-panel" role="dialog" aria-label={t("connection.title")}>
          <nav className="connection-panel-nav" aria-label={t("app.systemNav")}>
            <button
              type="button"
              className={`connection-panel-nav-item${isSettingsActive ? " is-active" : ""}`}
              onClick={() => { setOpen(false); onOpenSettings(); }}
            >
              <SettingsIcon size={15} aria-hidden="true" />
              <span>{t("nav.settings")}</span>
            </button>
            <button
              type="button"
              className={`connection-panel-nav-item${isSkillsActive ? " is-active" : ""}`}
              onClick={() => { setOpen(false); onOpenSkills(); }}
            >
              <Boxes size={15} aria-hidden="true" />
              <span>{t("nav.skills")}</span>
            </button>
            <button
              type="button"
              className={`connection-panel-nav-item${isTemplatesActive ? " is-active" : ""}`}
              onClick={() => { setOpen(false); onOpenTemplates(); }}
            >
              <LayoutTemplate size={15} aria-hidden="true" />
              <span>{t("nav.templates")}</span>
            </button>
            <button
              type="button"
              className={`connection-panel-nav-item${isConnectorCatalogActive ? " is-active" : ""}`}
              onClick={() => { setOpen(false); onOpenConnectorCatalog(); }}
            >
              <Library size={15} aria-hidden="true" />
              <span>{t("nav.connectorCatalog")}</span>
            </button>
          </nav>

          <div className="connection-panel-section">
            <div className="connection-panel-head">
              <div><strong>{t("connection.title")}</strong><span>{t("connection.locked")}</span></div>
              <button type="button" ref={closeRef} aria-label={t("connection.closePanel")}
                onClick={() => { setOpen(false); triggerRef.current?.focus(); }}>×</button>
            </div>
            <div className="connection-site">
              <span>{t("connection.currentServer")}</span>
              <strong>{location.origin}</strong>
            </div>
            <div className="connection-health" role="status">
              <span className={`runtime-dot ${loading ? "connecting" : connection.error ? "error" : ""}`} />
              <span>{status}</span>
            </div>
            {connection.error ? <p className="connection-error">{t("connection.unavailable")}</p> : null}
            {retryError ? <p className="connection-error" role="alert">{t("connection.retryFailed")}</p> : null}
            <Button variant="outline" size="sm" disabled={loading} onClick={() => {
              setRetryError(false);
              void onRetry().catch(() => setRetryError(true));
            }}><RefreshCw size={14} />{t("connection.retry")}</Button>
            {!unauthenticatedLocal ? <SessionLogout /> : null}
          </div>
        </div>
      ) : null}
    </div>
  );
}

function AgentIdCopyButton({ agentId }: { agentId: string }) {
  const copyText = useCopyText();
  const { t } = useTranslation();
  const [state, setState] = useState<"idle" | "copied" | "error">("idle");
  useEffect(() => {
    if (state === "idle") return;
    const timer = window.setTimeout(() => setState("idle"), 2000);
    return () => window.clearTimeout(timer);
  }, [state]);
  const label = t(state === "copied" ? "app.agentIdCopied" : state === "error" ? "app.agentIdCopyFailed" : "app.copyAgentId", { id: agentId });
  return <button type="button" className="agent-id-copy" aria-label={label} title={label}
    onClick={async () => {
      try {
        setState(await copyText(agentId) ? "copied" : "error");
      } catch {
        setState("error");
      }
    }}>
    {state === "copied" ? <Check size={13} /> : <Copy size={13} />}
    <span className="sr-only" role="status">{state !== "idle" ? label : ""}</span>
  </button>;
}

function SessionLogout() {
  const { t } = useTranslation();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState(false);

  async function logout() {
    agentAvatarResources.reset();
    setBusy(true);
    setError(false);
    try {
      const response = await fetch("/api/auth/session/logout", {
        method: "POST",
        credentials: "include",
        headers: { Accept: "application/json" },
      });
      if (!response.ok) throw new Error("Logout failed");
      await clearConversationCaches({ notifySiblingTabs: true });
      clearStoredRuntimeConnectionToken();
      const returnTo = `${window.location.pathname}${window.location.search}${window.location.hash}`;
      window.location.replace(`/login?return_to=${encodeURIComponent(returnTo || "/")}`);
    } catch {
      setError(true);
      setBusy(false);
    }
  }

  return (
    <div className="session-logout">
      <button
        className="session-logout-button"
        type="button"
        onClick={() => void logout()}
        disabled={busy}
        aria-label={t("connection.logout")}
        title={t("connection.logout")}
      >
        <LogOut size={16} />
        <span>{busy ? t("connection.loggingOut") : t("connection.logout")}</span>
      </button>
      {error ? <span className="session-logout-error" role="alert">{t("connection.logoutFailed")}</span> : null}
    </div>
  );
}

function browserWindowTitle(): string {
  const host = typeof window === "undefined" ? "" : window.location.host;
  return host ? `${APP_WINDOW_TITLE} · ${host}` : APP_WINDOW_TITLE;
}

function MissingAgentPage({ agentId, status, error, parentAgentId, onBackToParent, onRetry }: {
  agentId: string;
  status: AgentAccessStatus;
  error?: string;
  parentAgentId?: string;
  onBackToParent?: () => void;
  onRetry: () => void;
}) {
  const { t } = useTranslation();
  return (
    <section className="page agent-page" aria-label="Agent conversation">
      <div className="agent-workbench">
        <section className="conversation-pane conversation-access-state" aria-live="polite" aria-busy={status === "loading"}>
          <EmptyState
            className="conversation-empty"
            title={t(`agentAccess.${status}`)}
            description={error ?? (agentId || t("app.noAgentId"))}
          />
          {status !== "loading" ? <Button onClick={onRetry}>{t("common.refresh")}</Button> : null}
          {parentAgentId ? (
            <a
              href={pathForRoute("agent", parentAgentId)}
              onClick={(event) => {
                if (!onBackToParent || !isPlainLeftClick(event)) return;
                event.preventDefault();
                onBackToParent();
              }}
            >
              {t("agentAccess.backToParent")}
            </a>
          ) : null}
        </section>
      </div>
    </section>
  );
}

function unreadTitle(
  count: number,
  t: (key: string, options?: { count?: number }) => string,
): string {
  return t("app.unreadUpdates", { count });
}
export function formatUnreadBadge(count: number, truncated: boolean): string {
  if (count > 99) return "99+";
  return truncated ? `${count}+` : String(count);
}

function liveStatusLabel(status: string, t: TFunction): string {
  if (status === "connecting") return t("status.connecting");
  if (status === "streaming") return t("status.streaming");
  if (status === "reconnecting") return t("status.reconnecting");
  if (status === "recovering") return t("status.recovering");
  if (status === "stale") return t("status.stale");
  if (status === "error") return t("status.streamError");
  return t("status.idle");
}

function liveStatusTitle(status: string, t: TFunction, lastActivityAt?: string, error?: string): string {
  const parts = [liveStatusLabel(status, t)];
  if (lastActivityAt) parts.push(`${t("common.lastActivity")} ${formatRelativeTime(lastActivityAt, t)}`);
  if (error) parts.push(error);
  return parts.join(" · ");
}

function formatRelativeTime(value: string, t: TFunction): string {
  const timestamp = Date.parse(value);
  if (!Number.isFinite(timestamp)) return value;
  const seconds = Math.max(0, Math.round((Date.now() - timestamp) / 1000));
  if (seconds < 60) return t("common.secondsAgo", { seconds });
  const minutes = Math.round(seconds / 60);
  if (minutes < 60) return t("common.minutesAgo", { minutes });
  return new Date(timestamp).toLocaleString();
}
