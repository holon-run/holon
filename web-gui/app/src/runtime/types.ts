import type { SessionEventEnvelope } from "./session-events";
import type { ConversationSummaryResponse } from "@holon/conversation-sdk";
import type { components } from "./generated/openapi";

export type ProviderCooldownWait = NonNullable<
  components["schemas"]["AgentStateSnapshotDto"]["agent"]["agent"]["provider_cooldown_wait"]
>;
export type AcpModelView = NonNullable<
  components["schemas"]["AgentStateSnapshotDto"]["agent"]["agent"]["acp_model"]
>;

export type DisplayLevel = "info" | "verbose" | "debug";

export type RouteKey = "files" | "device" | "dashboard" | "agent" | "search" | "skills" | "skillDetail" | "templates" | "templateDetail" | "connectorCatalog" | "settings";

export interface RuntimeConnection {
  mode: "local" | "remote";
  summary: string;
  baseUrl?: string;
  hasToken?: boolean;
  controlTokenRequired?: boolean;
  authRequired?: boolean;
  source: "http" | "fixture";
  error?: string;
}

export interface RuntimeConnectionConfig {
  mode: "local" | "remote";
  baseUrl?: string;
  token?: string;
}

export type SkillScope = "user" | "user_global" | "agent" | "workspace";

export interface SkillCatalogEntry {
  skillId: string;
  rootId: string;
  skillDir: string;
  name: string;
  description: string;
  path: string;
  scope: SkillScope;
}

export interface SkillDetailState {
  source: "http" | "fixture";
  skill?: SkillCatalogEntry;
  content?: string;
  error?: string;
}

export interface SkillCatalogState {
  source: "http" | "fixture";
  agentId?: string;
  catalog: SkillCatalogEntry[];
  error?: string;
  scopeKey?: string;
  incarnation?: number;
  lastSuccessAt?: number;
  stale?: boolean;
}

export type AgentTemplateSourceKind = "builtin" | "user_global" | "agent_home" | "remote";

export interface AgentTemplateCatalogEntry {
  catalogId: string;
  template: string;
  templateId: string;
  source: AgentTemplateSourceKind;
  path?: string;
  name: string;
  schemaVersion?: string;
  description: string;
  includedSkills: string[];
  sourceId?: string;
  resolvedRef?: string;
  resolvedRevision?: string;
  sourceUrl?: string;
}

export interface AgentTemplateRemoteSource {
  sourceId: string;
  kind: string;
  enabled: boolean;
  status?: string;
  url?: string;
  resolvedRef?: string;
  resolvedRevision?: string;
  lastSyncedAt?: string;
}

export interface AgentTemplateCatalogDiagnostic {
  level?: string;
  message: string;
  sourceId?: string;
}

export interface AgentTemplateCatalogState {
  source: "http" | "fixture";
  catalog: AgentTemplateCatalogEntry[];
  sources: AgentTemplateRemoteSource[];
  diagnostics: AgentTemplateCatalogDiagnostic[];
  error?: string;
}

export interface AgentTemplateSkillDependency {
  kind: string;
  reference: string;
}

export interface AgentTemplateDetail {
  catalogId: string;
  template: string;
  templateId: string;
  source: AgentTemplateSourceKind;
  sourceLocation?: string;
  name: string;
  summary: string;
  schemaVersion?: string;
  agentsMd: string;
  skills: AgentTemplateSkillDependency[];
}

export interface AgentTemplateDetailState {
  source: "http" | "fixture";
  detail?: AgentTemplateDetail;
  error?: string;
}

export type SkillInstallMode = "linked" | "copied";

export type AddSkillInput =
  | { kind: "builtin"; name: string }
  | { kind: "named"; name: string; mode?: SkillInstallMode }
  | { kind: "local"; path: string; mode?: SkillInstallMode }
  | { kind: "remote"; package: string; skill?: string; mode?: SkillInstallMode };

export interface WorkItemSummary {
  id: string;
  objective: string;
  state: string;
  readiness?: string;
  schedulingState?: string;
  focus?: string;
  planStatus?: string;
  current?: boolean;
  revision?: number;
  createdAt?: string;
  updatedAt?: string;
  blockedBy?: string;
  recheckAt?: string;
  resultBriefId?: string;
  resultSummary?: string;
  planArtifact?: WorkItemPlanArtifactSummary;
  todoList?: WorkItemTodoItem[];
  workRefs?: WorkItemRefSummary[];
}

export interface WorkItemPlanArtifactSummary {
  path?: string;
  relativePath?: string;
  hash?: string;
  workspaceAlias?: string;
  workspaceId?: string;
  preview?: string;
  previewComplete?: boolean;
  updatedAt?: string;
}

export interface WorkItemTodoItem {
  text: string;
  state: string;
}

export interface WorkItemRefSummary {
  kind: string;
  ref: string;
  title?: string;
  reason?: string;
  status?: string;
  lastSeenAt?: string;
}

export interface WorkspaceSummary {
  id: string;
  name: string;
  anchor: string;
  executionRootId?: string;
  projectionKind?: string;
  intent?: "read" | "write" | string;
  exclusive?: boolean;
  effectiveAccess?: "unauthorized" | "read_only" | "read_write" | string;
  accessMode?: string;
  executionRoot?: string;
  cwd?: string;
  worktree?: {
    branch?: string;
    path?: string;
    originalBranch?: string;
    originalCwd?: string;
  };
}

export interface AttachedWorkspaceEntry {
  workspaceId: string;
  name: string;
  anchor: string;
  executionRootId?: string;
  repoName?: string;
}

export interface WorkWaitSummary {
  id: string;
  work_item_id?: string | null;
  kind: string;
  status: string;
  created_at: string;
  task_ids: string[];
}

export interface TaskTargetRef {
  kind: "child_agent" | "agent_message_wait";
  agent_id: string;
  incarnation?: number | null;
}

export interface TaskSummary {
  target?: TaskTargetRef | null;
  workItemId?: string;
  createdAt?: string;
  updatedAt?: string;
  id: string;
  kind: string;
  status: string;
  summary: string;
  command?: string;
  workdir?: string;
}

export interface TaskTokenUsage {
  total: { input_tokens: number; output_tokens: number; total_tokens: number };
  last_turn?: { input_tokens: number; output_tokens: number; total_tokens: number } | null;
  total_model_rounds: number;
}

export interface SpawnAgentModelRequest {
  provider: string;
  model: string;
  reasoning_effort?: string | null;
  temperature?: number | null;
  max_output_tokens?: number | null;
  allow_fallback?: boolean | null;
}

export interface SpawnAgentModelResolution {
  requested?: SpawnAgentModelRequest | null;
  resolved_provider: string;
  resolved_model: string;
  resolution_status: "inherited" | "accepted" | "normalized" | "fallback_used" | "rejected";
  policy_notes?: string[];
}

export interface TaskChildObservability {
  phase: "running" | "blocked" | "waiting" | "terminal";
  blocked_reason?: string | null;
  waiting_reason?: string | null;
  current_work_item_id?: string | null;
  work_summary?: string | null;
  last_progress_brief?: string | null;
  last_result_brief?: string | null;
}

export interface TaskChildSupervision {
  child_agent_id: string;
  child_work_item_id?: string | null;
  cleanup_owner: string;
  cleanup_status?: string | null;
  delegation_id?: string | null;
  followup_target: string;
  parent_agent_id: string;
  parent_work_item_id?: string | null;
  supervision_task_id: string;
  workspace_mode?: "inherit" | "worktree" | null;
  worktree?: {
    worktree_path?: string | null;
    worktree_branch?: string | null;
    actual_branch?: string | null;
    original_branch?: string | null;
    original_cwd?: string | null;
    projection_kind?: string | null;
    changed_files?: string[];
    cleanup_status?: string | null;
    cleanup_reason?: string | null;
    cleanup_error?: string | null;
    branch_cleanup_status?: string | null;
    branch_cleanup_error?: string | null;
    auto_cleaned_up?: boolean | null;
    retained_for_review?: boolean | null;
  } | null;
}

export interface TaskCommandInfo {
  cmd?: string | null;
  workdir?: string | null;
  shell?: string | null;
  login?: boolean | null;
  tty?: boolean | null;
  exit_status?: number | null;
  output_path?: string | null;
  accepts_input?: boolean | null;
  input_target?: string | null;
  terminal_reentry?: boolean | null;
  promoted_from_exec_command?: boolean | null;
  result_summary?: string | null;
  cmd_digest?: string | null;
}

export interface TaskFailureArtifact {
  category: string;
  kind: string;
  summary: string;
  domain?: string | null;
  retryable?: boolean | null;
  recovery_hint?: string | null;
  status?: number | null;
  exit_status?: number | null;
  provider?: string | null;
  model_ref?: string | null;
  task_id?: string | null;
  source_chain?: string[];
  context?: Record<string, unknown>;
  metadata?: Record<string, string>;
}

export interface TaskStatusSnapshot {
  task_id: string;
  target?: TaskTargetRef | null;
  kind: string;
  status: string;
  summary?: string | null;
  created_at: string;
  updated_at: string;
  wait_policy: string;
  parent_message_id?: string | null;
  command?: TaskCommandInfo | null;
  child_agent_id?: string | null;
  child_observability?: TaskChildObservability | null;
  child_supervision?: TaskChildSupervision | null;
  token_usage?: TaskTokenUsage | null;
  model_resolution?: SpawnAgentModelResolution | null;
}

export interface DashboardMetric {
  label: string;
  value: string;
  tone?: "default" | "attention" | "muted";
}

export type AgentLifecycleAttachment = "independent" | "supervision_attached";

export type OperatorAttentionKind =
  | "waiting_for_operator"
  | "blocked"
  | "cleanup_required"
  | "deletion_needs_attention";

export interface OperatorAttention {
  kind: OperatorAttentionKind;
  reason: string;
  since: string;
}

export interface SubagentSummary {
  agentId: string;
  name?: string;
  canRename?: boolean;
  incarnation?: number;
  directSupervisorAgentId?: string | null;
  status: string;
  posture: string;
  postureReason: string;
  updatedAt: string;
  latestBriefPreview?: string;
}

export interface SubagentListPageResult {
  subagents: SubagentSummary[];
  nextCursor: string | null;
  limit: number;
}

export interface AgentSummary {
  id: string;
  /** Operator-facing display name; the technical identity stays `id`. */
  name?: string;
  /** Backend-computed rename eligibility; the rename endpoint stays authoritative. */
  canRename?: boolean;
  /** Monotonic incarnation counter; 1 unless the id was recreated after a completed deletion. */
  incarnation?: number;
  /** Server-projected lifecycle attachment (`independent` vs `supervision_attached`). */
  lifecycleAttachment?: AgentLifecycleAttachment;
  /** Direct supervising agent id when `supervision_attached`. */
  directSupervisorAgentId?: string | null;
  /** Top-level independent root supervisor id for 1-level sidebar flattening. */
  rootSupervisorAgentId?: string | null;
  /** Authoritative operator-attention projection driving the `Needs You` section. */
  operatorAttention?: OperatorAttention | null;
  /** Count of folded (inactive, non-attention) subagents under this root. */
  foldedSubagentCount?: number;
  badge: string;
  badgeTone?: "muted";
  badgeHue?: number;
  profile: string;
  lifecycle: string;
  acceptsInput?: boolean;
  inputDisabledReason?: string;
  focusSummary: string;
  workspace: string;
  attention: string;
  model: string;
  /** Configured route for future runs, distinct from the reported active route. */
  modelSelection?: string;
  runtimeDefaultModel?: string;
  modelSource?: "runtime_default" | "agent_override";
  modelReasoningEffort?: string;
  modelServiceTier?: string;
  modelServiceTierOverride?: string;
  /** Configuration-level execution driver; omitted means unknown on legacy payloads. */
  acpModel?: AcpModelView;
  executionDriver?: {
    kind: "native" | "acp" | (string & {});
    harnessProfile?: string | null;
    role?: string | null;
  };
  footer: string;
  subtitle: string;
  lastBrief: string;
  /** ISO-8601 timestamp of the latest canonical brief from roster snapshots or live events. */
  latestBriefAt?: string;
  lastTurnTime: string;
  pending: number;
  activeTaskCount: number;
  activeWorkItemCount?: number;
  activeTimerCount?: number;
  waitingCount: number;
  posture: string;
  postureReason: string;
  currentRunId?: string | null;
  /** Canonical state focus, even when the embedded WorkItem record is absent. */
  currentWorkItemId?: string | null;
  currentWork?: WorkItemSummary;
  providerCooldownWait?: ProviderCooldownWait | null;
  providerNeedsReview?: boolean;
  workspaceSummary?: WorkspaceSummary;
  attachedWorkspaces?: AttachedWorkspaceEntry[];
  tasks?: TaskSummary[];
  timers?: import("./generated/openapi").components["schemas"]["TimerRecord"][];
  waits?: WorkWaitSummary[];
  waitingReason?: string;
  workItems?: WorkItemSummary[];
}

export interface RuntimeModelOption {
  model: string;
  routeRef: string;
  provider: string;
  providerFamily: string;
  endpoint: string;
  routeProvider: string;
  displayName: string;
  available: boolean;
  unavailableReason?: string;
  availabilityWarning?: string;
  decisionCapable?: boolean;
  decisionProtocol?: "jev" | "open_ai_compatible";
  supportsImageInput: boolean;
  supportsImageGeneration: boolean;
  /**
   * Operation-level selectability from the runtime media projection
   * (`media.view_image.call_selectable`): capability + transport +
   * provider/credential readiness in one flag. Undefined when the runtime
   * did not send media data.
   */
  viewImageSelectable?: boolean;
  generateImageSelectable?: boolean;
  supportsReasoningEffort: boolean;
  reasoningEffortOptions: string[];
  serviceTierOptions?: string[];
}

export interface RuntimeModelCatalog {
  source: "http" | "cache" | "fixture";
  options: RuntimeModelOption[];
  stale?: boolean;
  cachedAt?: number;
  error?: string;
}

export interface RuntimeBriefRecord {
  id?: string;
  created_at?: string;
  text?: string;
  kind?: string;
  citations?: RuntimeCitation[];
}

export interface RuntimeCitation {
  url: string;
  title?: string;
}

export interface RuntimeProviderSummary {
  id: string;
  transport: string;
  baseUrl: string;
  oauthSupported: boolean;
  apiKeySupported: boolean;
  credentialSource: string;
  credentialKind: string;
  credentialEnv?: string;
  credentialProfile?: string;
  credentialExternal?: string;
  credentialConfigured: boolean;
  configuredInConfig: boolean;
  /** Effective model-discovery config; `null`/absent means the built-in or
   * transport default still applies. */
  discovery?: RuntimeProviderDiscovery | null;
}

export interface RuntimeProviderDiscovery {
  kind: string;
  path?: string;
  /** Resolved decoder name (`openai_compatible`, `magpie`, ...). */
  decoder?: string;
}

export interface RuntimeConfigSurface {
  availableAcpHarnessProfiles?: string[];
  defaultAcpHarnessProfile?: string;
  modelDefault: string;
  modelFallbacks: string[];
  visionDefault?: string;
  imageGenerationDefault?: string;
  decision: RuntimeDecisionSurface;
  modelCatalog: string[];
  unknownModelFallbackConfigured: boolean;
  defaultToolOutputTokens: number;
  maxToolOutputTokens: number;
  disableProviderFallback: boolean;
  providers: RuntimeProviderSummary[];
  webSearch?: RuntimeWebSearchSummary;
  availableSearchProviderKinds: RuntimeWebSearchProviderKindSummary[];
  webSearchProviders: RuntimeWebSearchProviderSummary[];
}

export interface RuntimeDecisionSurface {
  enabled: boolean;
  model?: string;
  protocol?: string;
  provider?: string;
  endpoint?: string;
  routeProvider?: string;
  transport?: string;
  decisionCapable?: boolean;
  credentialConfigured?: boolean;
  available?: boolean;
  unavailableReason?: string;
  localOnnx: RuntimeDecisionLocalOnnxSurface;
  tools: RuntimeDecisionToolsSurface;
}

export interface RuntimeDecisionLocalOnnxSurface {
  enabled: boolean;
  preset?: string;
  modelDir?: string;
  variant?: string;
  numThreads?: number;
  checksum?: string;
}

export interface RuntimeLocalOnnxPresetFileStatus {
  name: string;
  path: string;
  sha256: string;
  present: boolean;
  verified: boolean;
}

export interface RuntimeLocalOnnxPresetStatus {
  preset: string;
  directory: string;
  phase: "complete" | "partial" | "missing" | "corrupt" | string;
  complete: boolean;
  downloadedBytes: number;
  bytesTotal?: number;
  retryable: boolean;
  cancellable: boolean;
  files: RuntimeLocalOnnxPresetFileStatus[];
}

export interface RuntimeDecisionToolsSurface {
  enabled: boolean;
  maxCallsPerTurn: number;
  timeoutMs: number;
  minConfidencePercent: number;
}

export interface RuntimeWebSearchSummary {
  enabled: boolean;
  builtinProviderEnabled: boolean;
  provider: string;
  mode: "single" | "fallback" | "aggregate";
  providers: string[];
  maxResults: number;
  maxProviderAttempts: number;
}

export interface RuntimeWebSearchProviderSummary {
  id: string;
  kind: string;
  baseUrl?: string;
  engineId?: string;
  credentialProfile?: string;
  credentialConfigured: boolean;
}

export interface RuntimeWebSearchProviderKindSummary {
  kind: string;
  capabilities: RuntimeWebSearchProviderCapabilities;
}

export interface RuntimeWebSearchProviderCapabilities {
  auth: "none" | "api_key" | "api_key_optional" | "native_provider" | "self_hosted";
  costClass: "free" | "self_hosted" | "paid" | "provider_metered";
  qualityHint: "html_fallback" | "keyword" | "semantic" | "research" | "native";
  supportsDomainFilter: boolean;
  supportsFreshness: boolean;
  supportsRegionOrLanguage: boolean;
  supportsFullContent: boolean;
  supportsNativeCitations: boolean;
  defaultPriority: number;
  status: "supported" | "unsupported" | "native_only";
}

export interface RuntimeConfigUpdateResult {
  key: string;
  effect: "accepted_requires_restart" | "accepted_reload_scheduled" | "accepted_no_change" | "rejected";
  reason: string;
}

export interface RuntimeConfigReloadStatus {
  requestedGeneration: number;
  completedGeneration: number;
  state: "idle" | "applying" | "completed" | "failed";
  lastError?: string;
}

export interface RuntimeConfigState {
  source: "http" | "fixture";
  configFilePath?: string;
  surface?: RuntimeConfigSurface;
  changed?: boolean;
  results?: RuntimeConfigUpdateResult[];
  reload?: RuntimeConfigReloadStatus;
  setup?: {
    status: "ready" | "blocked";
    defaultModel: string | null;
    provider: string | null;
    actions: string[];
  };
  error?: string;
}


export interface CredentialProfileStatus {
  profile: string;
  kind: string;
  configured: boolean;
  hasMaterial?: boolean;
  hasUsername?: boolean;
  hasPassword?: boolean;
  hasOauth?: boolean;
  fieldKeys?: string[];
  headerKeys?: string[];
}

export interface SetCredentialOptions {
  username?: string;
  password?: string;
  fields?: Record<string, string>;
  headers?: Record<string, string>;
}

export interface CredentialMutationResult {
  profile?: CredentialProfileStatus;
  reloadGeneration: number;
}

export interface CredentialStoreState {
  profiles: CredentialProfileStatus[];
  error?: string;
}

export type ConnectorTransportKind =
  | "stdio"
  | "streamable_http"
  | "openapi"
  | "graphql"
  | "jsonrpc";

export type ConnectorSessionScope = "per_agent" | "shared";

export type ConnectorPackageSource = "official" | "custom";

export type ConnectorDefinitionConfig = (
  | {
      transport: "stdio";
      program: string;
      args?: string[];
    }
  | {
      transport: "streamable_http";
      url: string;
    }
  | {
      transport: "openapi";
      url: string;
      schema_url?: string | null;
      headers?: Record<string, string>;
    }
  | {
      transport: "graphql";
      url: string;
    }
  | {
      transport: "jsonrpc";
      url: string;
      schema_url?: string | null;
    }
  | {
      /**
       * Connector driven by an installed catalog package (OpenAPI or MCP stdio).
       * The instance pins the exact locked version; upgrades and rollbacks switch
       * it only through an explicit, confirmed configuration transaction.
       */
      transport: "package";
      source: ConnectorPackageSource;
      /** Connector package id from the catalog. */
      id: string;
      version: string;
      /** Declared package protocol (`openapi3`, `mcp`, `graphql`, or `jsonrpc`). */
      protocol?: "openapi3" | "mcp" | "graphql" | "jsonrpc" | null;
      /** Declared MCP package transport (`stdio` or `streamable_http`). */
      mcp_transport?: "stdio" | "streamable_http" | null;
      /** Non-secret typed config values mapped to declared env vars (MCP stdio packages). */
      config?: Record<string, string>;
      /** Explicit launch approval state (MCP stdio packages only; defaults to false on configure). */
      allow_launch?: boolean;
    }
) & {
  enabled: boolean;
  description?: string | null;
  credential_profile?: string | null;
  env?: Record<string, string>;
  min_poll_interval_ms?: number | null;
  connect_timeout_ms?: number | null;
  request_timeout_ms?: number | null;
  close_timeout_ms?: number | null;
  idle_ttl_secs?: number | null;
  session_scope?: ConnectorSessionScope | null;
  exclusive_keys?: string[];
};

export interface ConnectorSummary {
  connectorId: string;
  enabled: boolean;
  description: string | null;
  transport: string;
  credentialProfile: string | null;
  envKeys: string[];
  minPollIntervalMs: number | null;
  connectTimeoutMs: number | null;
  requestTimeoutMs: number | null;
  closeTimeoutMs: number | null;
  idleTtlSecs: number | null;
  hasCachedCatalog: boolean;
  cachedToolCount: number;
  cachedEventCount: number;
  bindingCount: number;
  allowLaunch?: boolean | null;
}

export interface ConnectorBindingEventScope {
  eventName: string;
  allowedArgumentKeys: string[];
  allowedArguments: Record<string, unknown>;
  allowedDelivery: string[];
}

export type ConnectorAccessSource = "canonical" | "legacy_migrated";
export type ConnectorAccessScope = "direct" | "inherited" | "direct_and_inherited";

export interface ConnectorBindingSummary {
  agentId: string;
  tools: string[];
  events: ConnectorBindingEventScope[];
  source?: ConnectorAccessSource;
  accessScope?: ConnectorAccessScope;
}

export interface ConnectorCachedCatalogItem {
  name: string;
  description: string | null;
}

export interface ConnectorCachedCatalog {
  synced: boolean;
  syncedAt: string | null;
  serverName: string | null;
  serverVersion: string | null;
  tools: ConnectorCachedCatalogItem[];
  events: ConnectorCachedCatalogItem[];
  eventsEnumerated: boolean;
}

export type McpConfigFieldType = "string" | "integer" | "boolean" | "enum";

export interface McpConfigFieldSpec {
  name: string;
  type: McpConfigFieldType;
  env: string;
  required: boolean;
  values?: string[];
  default?: string | null;
}

export interface McpCredentialSlotSpec {
  name: string;
  sensitive: boolean;
  env: string;
  required: boolean;
}

export type McpPermission = "tools" | "resources" | "prompts";

export interface McpPackageSpec {
  transport: string;
  command: string;
  args: string[];
  config: McpConfigFieldSpec[];
  credentials: McpCredentialSlotSpec[];
  permissions: McpPermission[];
}

export interface RemoteMcpPackageSpec {
  transport: string;
  permissions: McpPermission[];
}

export interface McpPackageConfigMappingPreview {
  name: string;
  type: McpConfigFieldType;
  env: string;
  required: boolean;
  configured: boolean;
  effectiveValue?: string | null;
}

export interface McpPackageCredentialMappingPreview {
  name: string;
  env: string;
  required: boolean;
  credentialProfile?: string | null;
}

export interface McpPackageLaunchPreview {
  source: string;
  packageId: string;
  version: string;
  origin: string;
  command: string;
  args: string[];
  configMappings: McpPackageConfigMappingPreview[];
  credentialMappings: McpPackageCredentialMappingPreview[];
  permissions: McpPermission[];
  allowLaunch: boolean;
  executionWarning: string;
}

export interface ConnectorDetail {
  instance: ConnectorSummary;
  definition: ConnectorDefinitionConfig;
  bindings: ConnectorBindingSummary[];
  catalog: ConnectorCachedCatalog | null;
  launchPreview?: McpPackageLaunchPreview | null;
  launchPreviewError?: string | null;
}

export interface ConnectorRemoveResult {
  connectorId: string;
  removed: boolean;
  removedBindings: number;
}

export interface ConnectorSyncError {
  code: string;
  message: string;
}

export interface ConnectorSyncRow {
  connectorId: string;
  synced: boolean;
  skippedOperations?: Record<string, string>;
  error?: ConnectorSyncError;
}

export interface ConnectorCatalogOperation {
  method: string;
  path: string;
  operationId: string;
}

export interface ConnectorHttpAuth {
  target: string;
  authType: string;
  headers: { name: string; template: string }[];
}

export interface ConnectorCatalogVersion {
  httpAuth?: ConnectorHttpAuth;
  version: string;
  protocol: string;
  baseUrl: string;
  /** Version-local OpenRPC schema file path (JSON-RPC packages). */
  apiSchema?: string | null;
  authType: string;
  capabilities: string[];
  operations: ConnectorCatalogOperation[];
  /** Declared OpenRPC method names (JSON-RPC packages). */
  methods?: string[];
  /** Transport declared by MCP catalog versions (`stdio` or `streamable_http`). */
  transport?: string | null;
  /** Literal executable command declared by MCP stdio catalog versions. */
  command?: string | null;
  /** Literal argv elements declared by MCP stdio catalog versions. */
  args?: string[];
  /** Typed config fields declared by MCP stdio catalog versions. */
  config?: McpConfigFieldSpec[];
  /** Credential slots declared by MCP stdio catalog versions. */
  credentials?: McpCredentialSlotSpec[];
  /** Requested MCP feature areas declared by MCP catalog versions. */
  permissions?: McpPermission[];
}

export interface ConnectorCatalogEntry {
  id: string;
  name: string;
  summary: string;
  /** Authenticated control-plane URL for the optional catalog logo. */
  iconUrl?: string;
  categories?: string[];
  latestVersion: string;
  versions: ConnectorCatalogVersion[];
}

export interface ConnectorCatalog {
  origin: string;
  connectors: ConnectorCatalogEntry[];
  /** Present when every entry in the catalog uses an unknown protocol/transport. */
  upgradeNotice?: string | null;
}

export interface InstalledConnectorPackage {
  httpAuth?: ConnectorHttpAuth;
  source: ConnectorPackageSource;
  id: string;
  version: string;
  name: string;
  summary: string;
  protocol: string;
  /** Transport declared by MCP packages (`stdio` or `streamable_http`). */
  transport?: string | null;
  baseUrl: string;
  /** Version-local OpenRPC schema file path (JSON-RPC packages). */
  apiSchema?: string | null;
  authType: string;
  capabilities: string[];
  mcp?: McpPackageSpec | null;
  remoteMcp?: RemoteMcpPackageSpec | null;
  files: number;
  installedAt: string | null;
  /** Present when the store directory exists but its lock is unreadable. */
  lockError: string | null;
}

export interface ConnectorPackageInstallResult extends InstalledConnectorPackage {
  /** `installed` or `already_present` (same digests; idempotent). */
  outcome: string;
}

export type ConnectorPackageImportEntrance = "paste" | "file" | "url";

export interface ConnectorPackageImportInput {
  id: string;
  version: string;
  baseUrl: string;
  authType: "none" | "bearer";
  entrance: ConnectorPackageImportEntrance;
  /** Full document text (paste entrance or a browser-read file). */
  document?: string;
  /** Anonymous HTTPS (or loopback HTTP) URL fetched once by the host. */
  url?: string;
  name?: string;
  summary?: string;
}

export interface ConnectorPackageImportResult extends InstalledConnectorPackage {
  /** `installed` or `already_present` (same content; idempotent). */
  outcome: string;
}

export interface ConnectorPackageUninstallResult {
  source: string;
  id: string;
  version: string;
  removed: boolean;
}

export interface ConnectorPackageOAuthAuthCodeCapabilities {
  supported: boolean;
  providerSupported: boolean;
  callbackConfigured: boolean;
  callbackBaseUrlIsLoopback: boolean;
  redirectUri?: string | null;
  unavailableCode?: string | null;
  unavailableReason?: string | null;
  issuer?: string | null;
  scopesSupported?: string[];
}

export interface ConnectorPackageOAuthAuthCodeStartInput {
  profile: string;
  scopes?: string[];
}

export interface ConnectorPackageOAuthAuthCodeStartResult {
  ok: boolean;
  sessionId: string;
  profile: string;
  authorizationUrl: string;
  redirectUri: string;
  scopes: string[];
  expiresAt: string;
}

export interface ConnectorPackageOAuthAuthCodeCompleteInput {
  sessionId: string;
  profile: string;
  authorizationResponse: string;
}

export interface ConnectorPackageOAuthAuthCodeCompleteResult {
  ok: boolean;
  profile: string;
  kind: string;
  configured: boolean;
  scopes: string[];
  expiresAt?: string | null;
  reloadGeneration: number;
}

export interface ConnectorPackageOAuthDeviceCapabilities {
  supported: boolean;
  issuer?: string | null;
  scopesSupported?: string[];
  defaultScopes?: string[];
  defaultRegistrationRedirectUri?: string | null;
}

export interface ConnectorPackageOAuthDeviceStartInput {
  profile: string;
  scopes?: string[];
  registrationRedirectUri?: string;
}

export interface ConnectorPackageOAuthDeviceStartResult {
  ok: boolean;
  loginId: string;
  profile: string;
  verificationUri: string;
  verificationUriComplete?: string | null;
  userCode: string;
  interval: number;
  expiresAt: string;
  jobId: string;
}

export interface ConnectorPackageOAuthDeviceCancelResult {
  ok: boolean;
  cancelled: boolean;
  jobId: string;
  status?: "queued" | "running" | "completed" | "failed";
  phase?: string;
  error?: string | null;
}

export interface ConnectorSwitchRequest {
  to?: string;
  latest?: boolean;
  confirm?: boolean;
  confirmTarget?: string | null;
  confirmAuth?: string | null;
  credential?: string | null;
  allowOperations?: string[];
  /** Updated non-secret typed MCP config values (MCP stdio packages). */
  config?: Record<string, string> | null;
  /** Exact target command confirmation (MCP stdio packages). */
  confirmCommand?: string | null;
  /** Exact target args array confirmation (MCP stdio packages). */
  confirmArgs?: string[] | null;
  /** Target permissions set confirmation (MCP stdio packages). */
  confirmPermissions?: string[];
  /** Confirm credential slot / env mapping changes (MCP stdio packages). */
  confirmCredentials?: boolean;
  /** Affected agent IDs confirmation (MCP stdio packages). */
  confirmBindings?: string[];
}

export interface ConnectorSwitchEndpointChange {
  from: string;
  to: string;
}

export interface ConnectorSwitchBindingEffect {
  agentId: string;
  tools: string[];
  wildcard: boolean;
}

export interface ConnectorSwitchOperation {
  method: string;
  path: string;
  parameters?: unknown;
  requestBody?: unknown;
}

export interface ConnectorSwitchOperationChange {
  operationId: string;
  fields: string[];
  from: ConnectorSwitchOperation | null;
  to: ConnectorSwitchOperation | null;
}

export interface ConnectorSwitchConfirmations {
  target: boolean;
  auth: boolean;
  credential: boolean;
  allowOperations: string[];
  /** Require confirming new command/args (MCP stdio packages). */
  command?: boolean;
  /** Require confirming target permissions set (MCP stdio packages). */
  permissions?: string[];
  /** Require confirming credential slot / env mapping changes (MCP stdio packages). */
  credentials?: boolean;
  /** Require confirming affected bound agent IDs (MCP stdio packages). */
  bindings?: string[];
}

export interface ConnectorSwitchCommandChange {
  fromCommand: string;
  fromArgs: string[];
  toCommand: string;
  toArgs: string[];
}

export interface ConnectorSwitchSchemaChange {
  fromFile?: string | null;
  fromSha256?: string | null;
  toFile?: string | null;
  toSha256?: string | null;
}

export interface ConnectorSwitchDiff {
  fromHttp?: ConnectorHttpAuth;
  toHttp?: ConnectorHttpAuth;
  connectorId: string;
  fromVersion: string;
  toVersion: string;
  targetChange: ConnectorSwitchEndpointChange | null;
  authChange: ConnectorSwitchEndpointChange | null;
  schemaChange?: ConnectorSwitchSchemaChange | null;
  /** True when the connector discovers tools dynamically at runtime. */
  toolsUnknown?: boolean;
  /** Declared stdio command or args change, if any (MCP stdio packages). */
  commandChange: ConnectorSwitchCommandChange | null;
  /** Requested MCP permissions change, if any (MCP stdio packages). */
  permissionsChange: {
    from: string[];
    to: string[];
    added: string[];
    removed: string[];
  } | null;
  /** Declared MCP credential slot or host mapping change, if any. */
  credentialSlotsChange: {
    from: string[];
    to: string[];
    added: string[];
    removed: string[];
    mappingChanged: boolean;
  } | null;
  /** Declared typed MCP config schema change, if any. */
  configChange: {
    added: string[];
    removed: string[];
    changed: string[];
  } | null;
  operationsAdded: ConnectorSwitchOperation[];
  operationsRemoved: ConnectorSwitchOperation[];
  operationsChanged: ConnectorSwitchOperationChange[];
  newlyCoveredOperations: string[];
  grantsBecomingInert: string[];
  bindings: ConnectorSwitchBindingEffect[];
}

export interface ConnectorSwitchResult {
  committed: boolean;
  diff: ConnectorSwitchDiff;
  confirmationsRequired: ConnectorSwitchConfirmations | null;
}

export interface ConnectorBindingEventInput {
  event_name: string;
  allowed_arguments?: Record<string, unknown>;
  allowed_delivery?: string[];
}

export interface ConnectorBindingUpsertInput {
  tools: string[];
  events: ConnectorBindingEventInput[];
}

export interface ConnectorBindingRemoveInput {
  tools?: string[];
  events?: string[];
}

export interface AgentConnectorSummary {
  connectorId: string;
  transport: string;
  hasCredentialProfile: boolean;
  grantedTools: string[];
  grantedEvents: string[];
  source?: ConnectorAccessSource;
  accessScope?: ConnectorAccessScope;
}

export interface AgentConnectorToolSummary {
  name: string;
  title: string | null;
  description: string | null;
  inputSchema?: unknown;
  outputSchema?: unknown;
}

export type AgentInboxSubscriptionStopReason =
  | "retired_on_terminal"
  | "expired"
  | "authorization_revoked"
  | "revoked";

export interface AgentInboxSubscriptionSummary {
  bindingId: string;
  ownerAgentId: string;
  connectorId: string;
  eventName: string;
  deliveryMode: string;
  status: "opening" | "active" | "paused" | "revoked" | "degraded";
  stopReason: AgentInboxSubscriptionStopReason | null;
  generation: number;
  notifyPolicy: "coalesced" | "quiet";
  gapDetected: boolean;
  lastError: string | null;
  remoteCheckpoint: string | null;
  createdAt: string;
  updatedAt: string;
  expiresAt: string | null;
}

export type AgentInboxWebhookStatus = "opening" | "active" | "paused" | "revoked" | "degraded";
export type AgentInboxWebhookNotifyPolicy = "coalesced" | "quiet";

export interface AgentInboxWebhookSummary {
  bindingId: string;
  webhookName: string;
  status: AgentInboxWebhookStatus;
  generation: number;
  notifyPolicy: AgentInboxWebhookNotifyPolicy;
  quietWindowMs: number;
  maxHoldMs: number;
  tokenFingerprint: string;
  callbackBaseUrlIsLoopback: boolean;
  gapDetected: boolean;
  lastError: string | null;
  createdAt: string | null;
  updatedAt: string | null;
}

export interface AgentInboxWebhookListResult {
  agentId: string;
  callbackBaseUrlIsLoopback: boolean;
  items: AgentInboxWebhookSummary[];
}

export interface AgentInboxWebhookEnsureInput {
  name?: string | null;
  policy?: AgentInboxWebhookNotifyPolicy | null;
  quietWindowMs?: number | null;
  maxHoldMs?: number | null;
}

export interface AgentInboxWebhookEnsureResult {
  agentId: string;
  bindingId: string;
  webhookName: string;
  status: AgentInboxWebhookStatus;
  generation: number;
  rotated: boolean;
  tokenFingerprint: string;
  webhookUrl: string;
}

export interface AgentInboxWebhookRevokeResult {
  agentId: string;
  bindingId: string;
  webhookName: string;
  status: AgentInboxWebhookStatus;
  generation: number;
}

export interface CodexDeviceLoginResponse {
  ok: boolean;
  loginId: string;
  verificationUrl: string;
  userCode: string;
  interval: number;
  expiresAt: string;
  jobId: string;
}

export type CodexDeviceLoginStatus =
  | "idle"
  | "starting"
  | "waiting"
  | "completed"
  | "failed"
  | "cancelled";

export interface CodexDeviceLoginState {
  status: CodexDeviceLoginStatus;
  verificationUrl?: string;
  userCode?: string;
  jobId?: string;
  expiresAt?: string;
  error?: string;
}

export interface SearchResultLocator {
  evidenceId?: string;
  sourceRef?: string;
  messageId?: string;
  turnId?: string;
  taskId?: string;
  workItemId?: string;
  eventSeq?: number;
}

export interface SearchResultItem {
  resultType: string;
  agentId: string;
  locator: SearchResultLocator;
  createdAt?: string;
  kind: string;
  preview: string;
}

export interface SearchResponse {
  query: string;
  limit: number;
  indexStatus: SearchIndexStatus;
  results: SearchResultItem[];
}

export interface SearchIndexStatus {
  freshness: string;
  cursor: number;
  highWatermark: number;
  lag: number;
  lastIndexedAt?: string;
  indexingNeeded: boolean;
  resultsMayBeIncomplete: boolean;
  consumptionWasLimited: boolean;
  skippedErrorCount: number;
}

export interface MemorySourceContent {
  kind: string;
  sourceRef: string;
  title: string;
  content: string;
  truncated: boolean;
  updatedAt?: string;
}

export interface RuntimeSearchOptions {
  agentIds?: string[];
  includeAllWorkspaces?: boolean;
  limit?: number;
  /** Source kinds filtered by the server before applying the result limit. Empty means all kinds. */
  types?: string[];
}

export interface RuntimeMessageEnvelope {
  id?: string;
  agent_id?: string;
  origin?: unknown;
  body?: unknown;
  routing_context?: RuntimeMessageRoutingContext | null;
  [key: string]: unknown;
}

export interface RuntimeMessageRoutingContext {
  message_id: string;
  sender_agent_id?: string | null;
  recipient_agent_id: string;
  reply_to_agent_id?: string | null;
  correlation_id?: string | null;
  in_reply_to_message_id?: string | null;
  original_sender_agent_id?: string | null;
  original_reply_to_agent_id?: string | null;
}

export interface RuntimeTranscriptEntry {
  id?: string;
  agent_id?: string;
  data?: unknown;
  [key: string]: unknown;
}

export type AgentTimelineItemKind = "operator" | "assistant" | "tool" | "event" | "system";

export interface AgentTimelineItemDetail {
  label: string;
  text: string;
  tone?: "command" | "output" | "data" | "diff";
}

export type TimelineExecutionOutcome =
  | "queued"
  | "running"
  | "cancelling"
  | "completed"
  | "failed"
  | "cancelled"
  | "interrupted"
  | "promoted";

export interface TimelineExecutionMeta {
  outcome?: TimelineExecutionOutcome;
  exitStatus?: number;
  durationMs?: number;
  outputTruncated?: boolean;
  taskId?: string;
}

export interface TimelineStatusStep {
  status: TimelineExecutionOutcome;
  timestamp?: string;
}

export type TimelineStateObjectRef =
  | {
      kind: "work_item";
      id: string;
      objective?: string;
      state?: string;
    }
  | {
      kind: "tool_execution";
      id: string;
      toolName: string;
      status: string;
    }
  | {
      kind: "task";
      id: string;
      status: string;
      summary?: string;
    };

export interface AgentTimelineActivity {
  /** Canonical message to hydrate when the bounded input preview is inspected. */
  messageId?: string;
  id: string;
  kind: AgentTimelineItemKind;
  label: string;
  body: string;
  timestamp: string;
  meta: string;
  minDisplayLevel: DisplayLevel;
  sourceIds: string[];
  stateObjectRef?: TimelineStateObjectRef;
  relatedStateObjectRef?: TimelineStateObjectRef;
  detail?: AgentTimelineItemDetail;
  executionMeta?: TimelineExecutionMeta;
  statusTrail?: TimelineStatusStep[];
  rawEvent?: unknown;
  debug?: string;
}

export interface RuntimeToolExecutionRecord {
  id?: string;
  agent_id?: string;
  tool_call_id?: string;
  tool_name?: string;
  status?: string;
  summary?: string;
  input?: unknown;
  output?: unknown;
  result?: unknown;
  error?: unknown;
  duration_ms?: number;
  created_at?: string;
  completed_at?: string;
  [key: string]: unknown;
}

export interface ToolExecutionArtifactContent {
  artifactIndex: number;
  size: number;
  content: string;
}

export interface RuntimeTaskOutputResult {
  retrieval_status?: string;
  task?: {
    task_id?: string;
    kind?: string;
    status?: string;
    summary?: string;
    output_preview?: string;
    output_truncated?: boolean;
    result_summary?: string;
    exit_status?: number;
    [key: string]: unknown;
  };
  status?: string;
  stdout?: string;
  stderr?: string;
  output?: string;
  summary?: string;
  truncated?: boolean;
  [key: string]: unknown;
}

export interface InspectorActivityDetailState {
  loading?: boolean;
  error?: string;
  toolExecution?: RuntimeToolExecutionRecord;
  taskOutput?: RuntimeTaskOutputResult;
}

export interface ObjectDetailRefreshState {
  loading?: boolean;
  refreshing?: boolean;
  stale?: boolean;
  lastSuccessAt?: number;
  scopeKey?: string;
  dataRequestId?: number;
  error?: string;
}

export interface WorkItemDetailState extends ObjectDetailRefreshState {
  workItem?: WorkItemSummary;
}

export interface TaskDetailState extends ObjectDetailRefreshState {
  output?: RuntimeTaskOutputResult;
  status?: TaskStatusSnapshot;
}

export interface ToolExecutionDetailState extends ObjectDetailRefreshState {
  toolExecution?: RuntimeToolExecutionRecord;
  conversationRevision?: number;
}

export interface WorkspaceFileEntry {
  name: string;
  type: "directory" | "file" | "symlink";
  size: number;
  modified?: number;
  mimeType?: string;
}

export interface WorkspaceFileLocation {
  workspaceId: string;
  path: string;
  executionRootId?: string;
}

export interface WorkspaceFileIdentity extends WorkspaceFileLocation {
  executionRootId: string;
  absolutePath: string;
  kind: "file" | "directory";
  rootKind: string;
}

export interface WorkspaceBrowserLocation extends WorkspaceFileLocation {
  fragment?: string;
  initialFilePath?: string;
}

export type FileReference =
  | { type: "absolute_path"; absolutePath: string }
  | { type: "workspace_uri"; workspaceUri: string }
  | { type: "relative_path"; relativePath: string; baseFile: ResolvedFileLocation };

export interface ResolvedFileLocation extends WorkspaceFileIdentity {}
export interface FileOpenTarget extends ResolvedFileLocation { fragment?: string }

export type ResolveFileReferenceResult =
  | { status: "resolved"; location: ResolvedFileLocation }
  | { status: "unresolved"; reason: string; message: string };

export interface ResolveFileReferencesResponse {
  results: ResolveFileReferenceResult[];
}

export interface WorkspaceDirectoryListing extends WorkspaceFileIdentity {
  type: "directory";
  kind: "directory";
  entries: WorkspaceFileEntry[];
}

export interface WorkspaceFileContent extends WorkspaceFileIdentity {
  type: "file";
  kind: "file";
  size: number;
  mimeType: string;
  truncated: boolean;
  modified?: number;
  lineCount?: number;
  totalSize?: number;
  content?: string;
}

/** Metadata-only view of a workspace file (`?meta=true` responses). */
export interface WorkspaceFileMeta extends WorkspaceFileIdentity {
  type: "file";
  kind: "file";
  size: number;
  mimeType: string;
  truncated: boolean;
  modified?: number;
  lineCount?: number;
  totalSize?: number;
}

/** A workspace path stat: a directory listing for directories, file metadata otherwise. */
export type WorkspacePathInfo = WorkspaceDirectoryListing | WorkspaceFileMeta;

export type RightPanelView =
  | {
      kind: "agent_overview";
      agentId: string;
    }
  | {
      kind: "work_item_detail";
      agentId: string;
      workItem: WorkItemSummary;
    }
  | {
      kind: "activity_inspector";
      agentId: string;
      activity: AgentTimelineActivity;
      detailState?: InspectorActivityDetailState;
    }
  | {
      kind: "task_detail";
      agentId: string;
      task: TaskSummary;
      detailState?: TaskDetailState;
    }
  | {
      kind: "tool_execution_detail";
      agentId: string;
      toolExecutionId: string;
      toolName?: string;
      relatedStateObjectRef?: TimelineStateObjectRef;
      fallbackActivity?: AgentTimelineActivity;
      detailState?: ToolExecutionDetailState;
    }
  | {
      kind: "file_browser";
      agentId: string;
      workspaceId: string;
      executionRootId?: string;
      initialFilePath?: string;
      fragment?: string;
      initialPath?: string;
    };

export interface AgentTimelineItem {
  id: string;
  kind: AgentTimelineItemKind;
  label: string;
  /** Sender display name for user-attributed operator messages; absent for local control identity. */
  senderName?: string;
  routingContext?: RuntimeMessageRoutingContext;
  body: string;
  timestamp: string;
  meta: string;
  minDisplayLevel: DisplayLevel;
  sourceIds: string[];
  citations?: RuntimeCitation[];
  stateObjectRef?: TimelineStateObjectRef;
  relatedStateObjectRef?: TimelineStateObjectRef;
  detail?: AgentTimelineItemDetail;
  executionMeta?: TimelineExecutionMeta;
  statusTrail?: TimelineStatusStep[];
  activities?: AgentTimelineActivity[];
  rawEvent?: unknown;
  debug?: string;
  briefHydration?: BriefHydrationViewState;
}

export type BriefHydrationStatus = "pending" | "loading" | "resolved" | "not_found" | "failed";

export interface BriefHydrationViewState {
  briefId: string;
  status: BriefHydrationStatus;
  attempt: number;
  errorKind?: string;
}

export interface AgentDetail {
  agent: AgentSummary;
  timeline: AgentTimelineItem[];
  source: "http" | "fixture";
  error?: string;
  conversation?: ConversationSummaryResponse;
  eventLogEpoch?: string;
  events?: SessionEventEnvelope[];
  eventCursorSeq?: number;
  newestEventSeq?: number;
  oldestEventSeq?: number;
  hasOlderEvents?: boolean;
  briefRecordsById?: Record<string, RuntimeBriefRecord>;
  transcriptEntriesById?: Record<string, RuntimeTranscriptEntry>;
}

export type AgentControlAction = "stop" | "start";

export interface AgentDeletionJob {
  deletionId: string;
  status: "pending" | "running" | "retryable_failed" | "completed" | "needs_attention";
  phase: "fence" | "quiesce" | "ingress" | "scheduler" | "workspace" | "index" | "home" | "finalize";
  attempts: number;
  lastError?: string | null;
  createdAt: string;
  updatedAt: string;
  completedAt?: string | null;
}

export interface AgentDeletionResult {
  created: boolean;
  ok: boolean;
  identityStatus: string;
  job: AgentDeletionJob;
}

export interface AgentDeletionStatus {
  identityStatus: string;
  job: AgentDeletionJob | null;
}

export interface RuntimeBootstrap {
  attentionCount: number;
  /** Capabilities advertised by the remote handshake, when known. */
  capabilities?: string[];
  connection: RuntimeConnection;
  metrics: DashboardMetric[];
  agents: AgentSummary[];
}

/** How the Web GUI currently discovers the Agent roster. */
export type RosterDiscoveryMode =
  | "pending"
  | "authoritative";

/**
 * Roster discovery health. `stale` keeps the last complete roster visible
 * while a transient snapshot failure retries; `unauthorized` stops
 * presenting the cached roster as currently authorized data until the
 * operator reauthenticates.
 */
export type RosterDiscoveryFreshness = "fresh" | "stale" | "unauthorized";

/** Roster identity anchors from the last applied authoritative snapshot. */
export interface RosterDiscoveryIdentity {
  runtimeId: string;
  visibilityScopeId: string;
  eventLogEpoch: string;
}

export interface RosterDiscoveryState {
  mode: RosterDiscoveryMode;
  freshness: RosterDiscoveryFreshness;
  identity?: RosterDiscoveryIdentity;
  /** Transient snapshot failure message; the roster stays visible but stale. */
  staleReason?: string;
  /** Authorization failure message; cached data is not currently authorized. */
  unauthorizedReason?: string;
  retryAttempt: number;
  retryAt?: number;
}
