import { creationDriverFields, type AgentDriverOverride } from "./agent-creation";
import { agentDetailFixtures } from "./fixtures";
import { ApiClient, ApiHttpError, type ApiBinaryResponse } from "@holon/api-sdk";
import { AGENT_AVATAR_VERSION, type AgentAvatarExpression } from "../lib/agent-avatar";
import type { ConversationSummaryResponse } from "@holon/conversation-sdk";
import type { components } from "./generated/openapi";
import type {
  AcpModelView,
  AddSkillInput,
  AgentDetail,
  AgentLifecycleAttachment,
  AgentSummary,
  AgentControlAction,
  AgentConnectorSummary,
  AgentConnectorToolSummary,
  AgentInboxSubscriptionSummary,
  AgentInboxWebhookEnsureInput,
  AgentInboxWebhookEnsureResult,
  AgentInboxWebhookListResult,
  AgentInboxWebhookRevokeResult,
  AgentDeletionResult,
  AgentDeletionStatus,
  AgentTemplateCatalogDiagnostic,
  AgentTemplateCatalogEntry,
  AgentTemplateCatalogState,
  AgentTemplateDetail,
  AgentTemplateDetailState,
  AgentTemplateRemoteSource,
  ConnectorBindingRemoveInput,
  ConnectorBindingUpsertInput,
  ConnectorCatalog,
  ConnectorDefinitionConfig,
  ConnectorDetail,
  ConnectorPackageInstallResult,
  ConnectorPackageImportInput,
  ConnectorPackageImportResult,
  ConnectorPackageOAuthAuthCodeCapabilities,
  ConnectorPackageOAuthAuthCodeCompleteInput,
  ConnectorPackageOAuthAuthCodeCompleteResult,
  ConnectorPackageOAuthAuthCodeStartInput,
  ConnectorPackageOAuthAuthCodeStartResult,
  ConnectorPackageOAuthDeviceCancelResult,
  ConnectorPackageOAuthDeviceCapabilities,
  ConnectorPackageOAuthDeviceStartInput,
  ConnectorPackageOAuthDeviceStartResult,
  ConnectorPackageUninstallResult,
  ConnectorRemoveResult,
  ConnectorSummary,
  ConnectorSyncRow,
  ConnectorSwitchRequest,
  ConnectorSwitchResult,
  CredentialProfileStatus,
  CredentialMutationResult,
  CredentialStoreState,
  SetCredentialOptions,
  InstalledConnectorPackage,
  McpConfigFieldSpec,
  McpCredentialSlotSpec,
  McpPackageLaunchPreview,
  McpPackageSpec,
  McpPermission,
  CodexDeviceLoginResponse,
  DashboardMetric,
  MemorySourceContent,
  OperatorAttention,
  RuntimeBootstrap,
  RuntimeConfigState,
  RuntimeConfigSurface,
  RuntimeConnection,
  RuntimeLocalOnnxPresetStatus,
  RuntimeBriefRecord,
  RuntimeMessageEnvelope,
  RuntimeModelCatalog,
  RuntimeModelOption,
  RuntimeSearchOptions,
  SkillCatalogState,
  SubagentListPageResult,
  SubagentSummary,
  SkillDetailState,
  SkillScope,
  SkillInstallMode,
  RuntimeTaskOutputResult,
  RuntimeTranscriptEntry,
  RuntimeToolExecutionRecord,
  ToolExecutionArtifactContent,
  SearchResponse,
  TaskStatusSnapshot,
  TaskSummary,
  TaskTargetRef,
  WorkItemSummary,
  WorkspaceSummary,
  DisplayLevel,
  FileReference,
  ResolveFileReferencesResponse,
  WorkspaceDirectoryListing,
  WorkspaceFileContent,
  WorkspaceFileLocation,
  WorkspaceFileMeta,
  WorkspaceFileEntry,
  WorkspacePathInfo,
} from "./types";

export interface RuntimeClientOptions {
  mode?: "local" | "remote";
  baseUrl?: string;
  token?: string;
  fetchImpl?: typeof fetch;
}

export interface OperatorPromptAttachment {
  kind: "image" | "file";
  name?: string;
  mediaType: string;
  dataBase64: string;
}

export interface OperatorPromptResponse {
  messageId: string;
}

interface OperatorPromptResponseDto {
  message_id?: string;
}

const SAME_ORIGIN_API_BASE = "/api";
const DEFAULT_REQUEST_TIMEOUT_MS = 8000;
const OPTIONAL_DETAIL_TIMEOUT_MS = 4000;
const CONFIG_UPDATE_TIMEOUT_MS = 30_000;
// Timeout classes (Web GUI daemon-load observation, 2026-09): a flat 8s abort
// discarded slow-but-legitimate responses (agent state 4-7.7s, roster
// snapshots multiple seconds under load) and churned retry load. Polled
// projection reads get the widest window; retry loops (roster refresh,
// per-agent backfill) already apply bounded backoff once a request fails.
const PROJECTION_READ_TIMEOUT_MS = 20_000;
const HYDRATION_READ_TIMEOUT_MS = 15_000;
const USER_ACTION_TIMEOUT_MS = 15_000;
const CONTROL_MUTATION_TIMEOUT_MS = 30_000;
// POST /models/refresh sweeps every opted-in provider serially on the server
// (each provider discovery GET is capped at 30s) and then returns the whole
// catalog, so remote refreshes legitimately run tens of seconds. The flat 8s
// default aborted the sweep mid-flight while the UI reported a timeout.
const MODEL_REFRESH_TIMEOUT_MS = 120_000;

/**
 * True when the error is a client-side timeout abort (a per-class timeout
 * fired) rather than a protocol or transport failure. Callers with bounded
 * backoff (roster refresh, per-agent backfill, hydration retry) treat these
 * as retryable.
 */
export function isTimeoutAbortError(error: unknown): boolean {
  if (error instanceof DOMException && error.name === "AbortError") return true;
  return error instanceof Error && /timeout|timed out|aborted/i.test(error.message);
}

function fixtureAgentDetail(agentId: string): AgentDetail {
  return agentDetailFixtures[agentId] ?? agentDetailFixtures[Object.keys(agentDetailFixtures)[0]];
}

function disconnectedAgentDetail(agentId: string, error: string): AgentDetail {
  return {
    agent: {
      id: agentId,
      badge: "!",
      badgeTone: "muted",
      profile: "unavailable",
      lifecycle: "unknown",
      focusSummary: "Runtime API unavailable",
      workspace: "unavailable",
      attention: "API disconnected",
      model: "unavailable",
      modelReasoningEffort: undefined,
      footer: "disconnected",
      subtitle: "Runtime API unavailable",
      lastBrief: "",
      lastTurnTime: "",
      pending: 0,
      activeTaskCount: 0,
      waitingCount: 0,
      posture: "disconnected",
      postureReason: error,
      tasks: [],
      workItems: [],
    },
    source: "fixture",
    timeline: [],
    error,
  };
}

async function fetchAgentDetail(
  baseUrl: string,
  fetchImpl: typeof fetch,
  headers: Record<string, string>,
  agentId: string,
): Promise<AgentDetail> {
  const encodedAgentId = encodeURIComponent(agentId);
  const [state, conversation] = await Promise.all([
    getJson<AgentStateDto>(fetchImpl, baseUrl, `/agents/${encodedAgentId}/state`, { headers, timeoutMs: PROJECTION_READ_TIMEOUT_MS }),
    getJson<ConversationSummaryResponse>(fetchImpl, baseUrl, `/agents/${encodedAgentId}/conversation?limit=50`, { headers, timeoutMs: PROJECTION_READ_TIMEOUT_MS }).catch(() => undefined),
  ]);
  const agent = projectAgent(
    { identity: state.agent?.identity ?? { agent_id: agentId } },
    state,
  );
  return {
    agent,
    source: "http",
    timeline: [],
    conversation,
  };
}

async function fetchAgentState(
  baseUrl: string,
  fetchImpl: typeof fetch,
  headers: Record<string, string>,
  agentId: string,
  signal?: AbortSignal,
): Promise<AgentSummary> {
  const encodedAgentId = encodeURIComponent(agentId);
  const state = await getJson<AgentStateDto>(
    fetchImpl,
    baseUrl,
    `/agents/${encodedAgentId}/state`,
    { headers, timeoutMs: PROJECTION_READ_TIMEOUT_MS, signal, cache: "no-store" },
  );
  return projectAgent({ identity: state.agent?.identity ?? { agent_id: agentId } }, state);
}

interface AgentListModelDto {
  source?: "runtime_default" | "agent_override";
  effective_model?: string;
  runtime_default_model?: string;
  active_model?: string | null;
  override_reasoning_effort?: string | null;
  override_service_tier?: string | null;
  effective_service_tier?: string | null;
}

interface AgentRuntimeModelDto {
  kind: string;
  native?: AgentListModelDto | null;
  acp?: AcpModelView | null;
}

interface AgentListEntryDto {
  identity?: {
    agent_id?: string;
    name?: string | null;
    /** Backend-computed rename eligibility; the rename endpoint stays authoritative. */
    can_rename?: boolean;
    incarnation?: number;
  };
  status?: string;
  scheduling_posture?: {
    posture?: string;
    reason?: string;
  };
  lifecycle?: string | Record<string, unknown>;
  pending?: number;
  current_run_id?: string | null;
  waiting_reason?: unknown;
  model?: AgentListModelDto;
  execution_driver?: {
    kind: "native" | "acp" | (string & {});
    harness_profile?: string | null;
    role?: string | null;
  } | null;
  runtime_model?: AgentRuntimeModelDto | null;
  active_workspace_entry?: {
    workspace_id?: string;
    workspace_alias?: string | null;
    execution_root_id?: string;
    workspace_anchor?: string;
    execution_root?: string;
    cwd?: string;
    projection_kind?: string;
    intent?: string | null;
    exclusive?: boolean | null;
    effective_access?: string | null;
    access_mode?: string | null;
    projection_metadata?: {
      worktree_branch?: string;
      worktree_path?: string;
    };
  } | null;
  attached_workspaces?: Array<{
    workspace_id: string;
    workspace_alias?: string | null;
    workspace_anchor: string;
    workspace_kind?: string | null;
    repo_name?: string | null;
  }>;
  lifecycle_attachment?: AgentLifecycleAttachment;
  direct_supervisor_agent_id?: string | null;
  root_supervisor_agent_id?: string | null;
  operator_attention?: OperatorAttention | null;
  folded_subagent_count?: number;
}

type AgentStateDto = components["schemas"]["AgentStateSnapshotDto"] & {
  active_work_item_count?: number;
  active_timer_count?: number;
};
type AgentDetailDto = components["schemas"]["AgentDetail"];
type SlimWorkItemDto = components["schemas"]["SlimWorkItemDto"];
type WorkItemDto = components["schemas"]["WorkItemRecord"];
type WorkItemTransportDto = SlimWorkItemDto | WorkItemDto;
export type BriefReadStateDto = components["schemas"]["BriefReadState"];
type BriefReadStatesDto = components["schemas"]["BriefReadStates"];
type MarkBriefReadResultDto = components["schemas"]["MarkBriefReadResult"];

type BriefRecordDto = RuntimeBriefRecord;
type AgentRosterSnapshotGeneratedDto = components["schemas"]["AgentRosterSnapshot"];

export type AgentProjectionSnapshotDto = components["schemas"]["AgentProjectionSnapshot"];
export type AgentRosterSnapshotDto = AgentRosterSnapshotGeneratedDto;
/**
 * Roster snapshot result carrying the runtime's projection-freshness marker:
 * `projectionStale` is true when the runtime answered with the last good
 * projection instead of a fresh build (`x-holon-projection-stale`).
 */
export interface AgentRosterSnapshotResult {
  snapshot: AgentRosterSnapshotDto;
  projectionStale: boolean;
}
type GeneratedStreamEventEnvelopeDto = components["schemas"]["StreamEventEnvelope"];
export type StreamEventEnvelopeDto = Partial<GeneratedStreamEventEnvelopeDto>;

interface RuntimeModelsDto {
  available_models?: Array<string | RuntimeAvailableModelDto>;
  model_availability?: ModelAvailabilityDto[];
}

interface RuntimeAvailableModelDto {
  parameter_contracts?: Array<{ name: string; allowed_values?: string[] }>;
  resolved_capabilities?: { endpoint?: { accepted_parameters?: Array<{ name: string; allowed_values?: string[] }> } };
  model?: string;
  provider?: string;
  provider_family?: string;
  endpoint?: string;
  route_provider?: string;
  display_name?: string;
  capabilities?: {
    image_input?: boolean;
    image_generation?: boolean;
    reasoning_summaries?: boolean;
    supports_reasoning?: boolean;
  };
  policy?: {
    supported_parameters?: string[];
    reasoning_effort_options?: string[];
    decision_capable?: boolean;
    decision_protocol?: "jev" | "open_ai_compatible";
    capabilities?: {
      image_input?: boolean;
      image_generation?: boolean;
      reasoning_summaries?: boolean;
      supports_reasoning?: boolean;
    };
  };
  supported_parameters?: string[];
}

interface ModelAvailabilityDto {
  parameter_contracts?: Array<{ name: string; allowed_values?: string[] }>;
  model?: string;
  provider?: string;
  provider_family?: string;
  endpoint?: string;
  route_provider?: string;
  display_name?: string;
  available?: boolean;
  unavailable_reason?: string;
  failure_kind?: string;
  failure_disposition?: "retryable" | "fail_fast";
  resolved_capabilities?: {
    endpoint?: { accepted_parameters?: Array<{ name: string; allowed_values?: string[] }> };
    decision_capable?: boolean;
  };
  policy?: {
    supported_parameters?: string[];
    reasoning_effort_options?: string[];
    decision_capable?: boolean;
    decision_protocol?: "jev" | "open_ai_compatible";
    capabilities?: {
      image_input?: boolean;
      image_generation?: boolean;
      reasoning_summaries?: boolean;
      supports_reasoning?: boolean;
    };
  };
  media?: {
    view_image?: { call_selectable?: boolean };
    generate_image?: { call_selectable?: boolean };
  };
}

interface AgentModelStateDto {
  runtime_default_model?: string;
  source?: "runtime_default" | "agent_override";
  effective_model?: string;
  active_model?: string | null;
  override_reasoning_effort?: string | null;
  override_service_tier?: string | null;
  effective_service_tier?: string | null;
}

interface AgentModelResponseDto {
  model?: AgentModelStateDto;
}

interface AgentDeletionIdentityDto {
  agent_id: string;
  status: string;
}

interface AgentDeletionJobDto {
  deletion_id: string;
  status: string;
  phase: string;
  attempts: number;
  last_error?: string | null;
  created_at: string;
  updated_at: string;
  completed_at?: string | null;
}

interface AgentDeletionResultDto {
  created: boolean;
  ok: boolean;
  identity: AgentDeletionIdentityDto;
  job: AgentDeletionJobDto;
}

interface AgentDeletionStatusDto {
  identity: AgentDeletionIdentityDto;
  job?: AgentDeletionJobDto | null;
}

interface RuntimeConfigResponseDto {
  ok?: boolean;
  changed?: boolean;
  config_file_path?: string;
  runtime_surface?: RuntimeConfigSurfaceDto;
  results?: RuntimeConfigUpdateResultDto[];
  reload?: RuntimeConfigReloadStatusDto;
  setup?: {
    status: "ready" | "blocked";
    default_model: string | null;
    provider: string | null;
    actions: string[];
  };
}

interface RuntimeConfigReloadStatusDto {
  requested_generation?: number;
  completed_generation?: number;
  state?: "idle" | "applying" | "completed" | "failed";
  last_error?: string;
}

interface RuntimeConfigSurfaceDto {
  available_acp_harness_profiles?: string[];
  default_acp_harness_profile?: string | null;
  model_default?: string;
  model_fallbacks?: string[];
  vision_default?: string | null;
  image_generation_default?: string | null;
  decision?: RuntimeDecisionSurfaceDto;
  model_catalog?: string[];
  unknown_model_fallback_configured?: boolean;
  runtime_max_output_tokens?: number;
  default_tool_output_tokens?: number;
  max_tool_output_tokens?: number;
  disable_provider_fallback?: boolean;
  providers?: RuntimeProviderSummaryDto[];
  web_search?: RuntimeWebSearchSummaryDto;
  available_search_provider_kinds?: RuntimeWebSearchProviderKindSummaryDto[];
  web_search_providers?: RuntimeWebSearchProviderSummaryDto[];
}

interface RuntimeDecisionSurfaceDto {
  enabled?: boolean;
  model?: string | null;
  protocol?: string | null;
  provider?: string | null;
  endpoint?: string | null;
  route_provider?: string | null;
  transport?: string | null;
  decision_capable?: boolean;
  credential_configured?: boolean;
  available?: boolean;
  unavailable_reason?: string | null;
  local_onnx?: RuntimeDecisionLocalOnnxSurfaceDto;
  tools?: RuntimeDecisionToolsSurfaceDto;
}

interface RuntimeDecisionLocalOnnxSurfaceDto {
  enabled?: boolean;
  preset?: string | null;
  model_dir?: string | null;
  variant?: string | null;
  num_threads?: number | null;
  checksum?: string | null;
}

interface RuntimeLocalOnnxPresetFileStatusDto {
  name?: string;
  path?: string;
  sha256?: string;
  present?: boolean;
  verified?: boolean;
}

interface RuntimeLocalOnnxPresetStatusDto {
  preset?: string;
  directory?: string;
  phase?: string;
  complete?: boolean;
  downloaded_bytes?: number;
  bytes_total?: number | null;
  retryable?: boolean;
  cancellable?: boolean;
  files?: RuntimeLocalOnnxPresetFileStatusDto[];
}

interface RuntimeDecisionToolsSurfaceDto {
  enabled?: boolean;
  max_calls_per_turn?: number;
  timeout_ms?: number;
  min_confidence_percent?: number;
}

interface RuntimeProviderSummaryDto {
  id?: string;
  transport?: string;
  oauth_supported?: boolean;
  api_key_supported?: boolean;
  base_url?: string;
  credential_source?: string;
  credential_kind?: string;
  credential_env?: string;
  credential_profile?: string;
  credential_external?: string;
  credential_configured?: boolean;
  configured_in_config?: boolean;
  discovery?: RuntimeProviderDiscoveryDto | null;
}

interface RuntimeProviderDiscoveryDto {
  kind?: string;
  path?: string | null;
  decoder?: string | null;
}

interface RuntimeConfigUpdateResultDto {
  key?: string;
  effect?: NonNullable<RuntimeConfigState["results"]>[number]["effect"];
  reason?: string;
}


interface CredentialProfileStatusDto {
  profile?: string;
  kind?: string;
  configured?: boolean;
  has_material?: boolean;
  has_username?: boolean;
  has_password?: boolean;
  has_oauth?: boolean;
  field_keys?: string[];
  header_keys?: string[];
}

function mapCredentialProfileStatus(dto: CredentialProfileStatusDto | undefined, fallbackProfile?: string, fallbackKind?: string): CredentialProfileStatus {
  return {
    profile: dto?.profile ?? fallbackProfile ?? "unknown",
    kind: dto?.kind ?? fallbackKind ?? "unknown",
    configured: dto?.configured ?? false,
    hasMaterial: dto?.has_material ?? false,
    hasUsername: dto?.has_username ?? false,
    hasPassword: dto?.has_password ?? false,
    hasOauth: dto?.has_oauth ?? false,
    fieldKeys: dto?.field_keys ?? [],
    headerKeys: dto?.header_keys ?? [],
  };
}

type ConnectorDefinitionListDto = components["schemas"]["ConnectorDefinitionListResponse"];
type ConnectorDefinitionShowDto = components["schemas"]["ConnectorDefinitionShowResponse"];
type ConnectorDefinitionWriteDto = components["schemas"]["ConnectorDefinitionWriteResponse"];
type ConnectorDefinitionRemoveDto = components["schemas"]["ConnectorDefinitionRemoveResponse"];
type ConnectorSyncResponseDto = components["schemas"]["ConnectorSyncResponse"];
type ConnectorCatalogListDto = components["schemas"]["ConnectorCatalogListResponse"];
type ConnectorPackageInstallDto = components["schemas"]["ConnectorPackageInstallResponse"];
type ConnectorPackageImportRequestDto = components["schemas"]["ConnectorPackageImportRequest"];
type ConnectorPackageImportDto = components["schemas"]["ConnectorPackageImportResponse"];
type ConnectorPackageListDto = components["schemas"]["ConnectorPackageListResponse"];
type ConnectorPackageUninstallDto = components["schemas"]["ConnectorPackageUninstallResponse"];
type ConnectorPackageSwitchRequestDto = components["schemas"]["ConnectorPackageSwitchRequest"];
type ConnectorPackageSwitchDto = components["schemas"]["ConnectorPackageSwitchResponse"];
type ConnectorPackageOAuthAuthCodeCapabilitiesDto =
  components["schemas"]["ConnectorPackageOAuthAuthCodeCapabilitiesResponse"];
type ConnectorPackageOAuthAuthCodeStartRequestDto =
  components["schemas"]["ConnectorPackageOAuthAuthCodeStartRequest"];
type ConnectorPackageOAuthAuthCodeStartResponseDto =
  components["schemas"]["ConnectorPackageOAuthAuthCodeStartResponse"];
type ConnectorPackageOAuthAuthCodeCompleteRequestDto =
  components["schemas"]["ConnectorPackageOAuthAuthCodeCompleteRequest"];
type ConnectorPackageOAuthAuthCodeCompleteResponseDto =
  components["schemas"]["ConnectorPackageOAuthAuthCodeCompleteResponse"];
type ConnectorPackageOAuthDeviceCapabilitiesDto =
  components["schemas"]["ConnectorPackageOAuthDeviceCapabilitiesResponse"];
type ConnectorPackageOAuthDeviceStartRequestDto =
  components["schemas"]["ConnectorPackageOAuthDeviceStartRequest"];
type ConnectorPackageOAuthDeviceStartResponseDto =
  components["schemas"]["ConnectorPackageOAuthDeviceStartResponse"];
type ConnectorPackageOAuthDeviceCancelResponseDto =
  components["schemas"]["ConnectorPackageOAuthDeviceCancelResponse"];
type ConnectorBindingWriteDto = components["schemas"]["ConnectorBindingWriteResponse"];
type ConnectorBindingRemoveDto = components["schemas"]["ConnectorBindingRemoveResponse"];
type AgentConnectorListDto = components["schemas"]["McpInstallationListResponse"];
type AgentConnectorToolListDto = components["schemas"]["McpToolListResponse"];
type InboxSubscriptionListDto = components["schemas"]["InboxMcpSubscriptionListResponse"];
const RFC3339_TIMESTAMP_RE =
  /^(\d{4})-(\d{2})-(\d{2})[Tt](\d{2}):(\d{2}):(\d{2})(?:\.(\d{1,9}))?(?:[Zz]|([+-])(\d{2}):(\d{2}))$/;

export function parseRfc3339Timestamp(value: unknown): Date | null {
  if (typeof value !== "string") return null;
  const trimmed = value.trim();
  const match = RFC3339_TIMESTAMP_RE.exec(trimmed);
  if (!match) return null;
  const year = Number(match[1]);
  const month = Number(match[2]);
  const day = Number(match[3]);
  const hour = Number(match[4]);
  const minute = Number(match[5]);
  const second = Number(match[6]);
  const offsetSign = match[8];
  const offsetHours = match[9] ? Number(match[9]) : 0;
  const offsetMinutes = match[10] ? Number(match[10]) : 0;
  if (
    month < 1 ||
    month > 12 ||
    day < 1 ||
    day > 31 ||
    hour > 23 ||
    minute > 59 ||
    second > 59 ||
    offsetHours > 23 ||
    offsetMinutes > 59
  ) {
    return null;
  }
  const calendarCheck = new Date(Date.UTC(year, month - 1, day));
  if (
    calendarCheck.getUTCFullYear() !== year ||
    calendarCheck.getUTCMonth() !== month - 1 ||
    calendarCheck.getUTCDate() !== day
  ) {
    return null;
  }
  const milliseconds = match[7] ? Number(match[7].slice(0, 3).padEnd(3, "0")) : 0;
  let epochMs = Date.UTC(year, month - 1, day, hour, minute, second, milliseconds);
  if (offsetSign) {
    const offsetMs = (offsetHours * 60 + offsetMinutes) * 60_000;
    epochMs += offsetSign === "+" ? -offsetMs : offsetMs;
  }
  const parsed = new Date(epochMs);
  return Number.isNaN(parsed.getTime()) ? null : parsed;
}

export function normalizeOptionalRfc3339Timestamp(value: unknown): string | null {
  if (typeof value !== "string") return null;
  const trimmed = value.trim();
  return parseRfc3339Timestamp(trimmed) ? trimmed : null;
}

type InboxWebhookListDto = components["schemas"]["InboxWebhookListResponse"];
type InboxWebhookEnsureDto = components["schemas"]["InboxWebhookEnsureResponse"];
type InboxWebhookRevokeDto = components["schemas"]["InboxWebhookRevokeResponse"];

function mapConnectorSummary(dto: ConnectorDefinitionListDto["instances"][number]): ConnectorSummary {
  return {
    connectorId: dto.connector_id,
    enabled: dto.enabled,
    description: dto.description ?? null,
    transport: dto.transport,
    credentialProfile: dto.credential_profile ?? null,
    envKeys: dto.env_keys ?? [],
    minPollIntervalMs: dto.min_poll_interval_ms ?? null,
    connectTimeoutMs: dto.connect_timeout_ms ?? null,
    requestTimeoutMs: dto.request_timeout_ms ?? null,
    closeTimeoutMs: dto.close_timeout_ms ?? null,
    idleTtlSecs: dto.idle_ttl_secs ?? null,
    hasCachedCatalog: dto.has_cached_catalog ?? false,
    cachedToolCount: dto.cached_tool_count ?? 0,
    cachedEventCount: dto.cached_event_count ?? 0,
    bindingCount: dto.binding_count ?? 0,
    ...(typeof dto.allow_launch === "boolean" ? { allowLaunch: dto.allow_launch } : {}),
  };
}

function mapMcpConfigField(dto: {
  name: string;
  type: McpConfigFieldSpec["type"];
  env: string;
  required?: boolean;
  values?: string[];
  default?: string | null;
}): McpConfigFieldSpec {
  return {
    name: dto.name,
    type: dto.type,
    env: dto.env,
    required: dto.required ?? false,
    ...(dto.values && dto.values.length > 0 ? { values: dto.values } : {}),
    ...(dto.default !== undefined && dto.default !== null ? { default: dto.default } : {}),
  };
}

function mapMcpCredentialSlot(dto: {
  name: string;
  sensitive: boolean;
  env: string;
  required?: boolean;
}): McpCredentialSlotSpec {
  return {
    name: dto.name,
    sensitive: dto.sensitive,
    env: dto.env,
    required: dto.required ?? true,
  };
}

function mapMcpPackageSpec(dto: {
  transport: string;
  command: string;
  args?: string[];
  config?: Array<{
    name: string;
    type: McpConfigFieldSpec["type"];
    env: string;
    required?: boolean;
    values?: string[];
    default?: string | null;
  }>;
  credentials?: Array<{
    name: string;
    sensitive: boolean;
    env: string;
    required?: boolean;
  }>;
  permissions?: McpPermission[];
}): McpPackageSpec {
  return {
    transport: dto.transport,
    command: dto.command,
    args: dto.args ?? [],
    config: (dto.config ?? []).map(mapMcpConfigField),
    credentials: (dto.credentials ?? []).map(mapMcpCredentialSlot),
    permissions: dto.permissions ?? [],
  };
}

function mapMcpLaunchPreview(dto: {
  source: string;
  package_id: string;
  version: string;
  origin: string;
  command: string;
  args?: string[];
  config_mappings?: Array<{
    name: string;
    type: McpConfigFieldSpec["type"];
    env: string;
    required: boolean;
    configured: boolean;
    effective_value?: string | null;
  }>;
  credential_mappings?: Array<{
    name: string;
    env: string;
    required: boolean;
    credential_profile?: string | null;
  }>;
  permissions?: McpPermission[];
  allow_launch: boolean;
  execution_warning: string;
}): McpPackageLaunchPreview {
  return {
    source: dto.source,
    packageId: dto.package_id,
    version: dto.version,
    origin: dto.origin,
    command: dto.command,
    args: dto.args ?? [],
    configMappings: (dto.config_mappings ?? []).map((item) => ({
      name: item.name,
      type: item.type,
      env: item.env,
      required: item.required,
      configured: item.configured,
      effectiveValue: item.effective_value ?? null,
    })),
    credentialMappings: (dto.credential_mappings ?? []).map((item) => ({
      name: item.name,
      env: item.env,
      required: item.required,
      credentialProfile: item.credential_profile ?? null,
    })),
    permissions: dto.permissions ?? [],
    allowLaunch: dto.allow_launch,
    executionWarning: dto.execution_warning,
  };
}

function mapConnectorSyncRows(dto: ConnectorSyncResponseDto): ConnectorSyncRow[] {
  return (dto.instances ?? []).map((row) => ({
    connectorId: row.connector_id,
    synced: row.synced,
    ...(row.skipped_operations ? { skippedOperations: row.skipped_operations } : {}),
    ...(row.error ? { error: { code: row.error.code, message: row.error.message } } : {}),
  }));
}

function mapHttpAuth(auth: NonNullable<ConnectorPackageSwitchDto["from_http"]>) {
  return { target: auth.target, authType: auth.auth_type, headers: auth.headers };
}

function mapInstalledConnectorPackage(
  dto: ConnectorPackageListDto["packages"][number],
): InstalledConnectorPackage {
  return {
    source: dto.source === "custom" ? "custom" : "official",
    id: dto.id,
    version: dto.version,
    name: dto.name,
    summary: dto.summary,
    protocol: dto.protocol,
    ...(dto.transport ? { transport: dto.transport } : {}),
    baseUrl: dto.base_url,
    ...(dto.api_schema ? { apiSchema: dto.api_schema } : {}),
    authType: dto.auth_type,
    ...(dto.http_auth ? { httpAuth: mapHttpAuth(dto.http_auth) } : {}),
    capabilities: dto.capabilities ?? [],
    ...(dto.mcp ? { mcp: mapMcpPackageSpec(dto.mcp) } : {}),
    ...(dto.remote_mcp
      ? {
          remoteMcp: {
            transport: dto.remote_mcp.transport,
            permissions: dto.remote_mcp.permissions ?? [],
          },
        }
      : {}),
    files: dto.files,
    installedAt: normalizeOptionalRfc3339Timestamp(dto.installed_at) ?? dto.installed_at ?? null,
    lockError: dto.lock_error ?? null,
  };
}

function mapConnectorCatalog(dto: ConnectorCatalogListDto): ConnectorCatalog {
  return {
    origin: dto.origin,
    ...(dto.upgrade_notice ? { upgradeNotice: dto.upgrade_notice } : {}),
    connectors: (dto.connectors ?? []).map((connector) => ({
      id: connector.id,
      name: connector.name,
      summary: connector.summary,
      ...(connector.icon_url ? { iconUrl: connector.icon_url } : {}),
      ...(connector.categories?.length ? { categories: connector.categories } : {}),
      latestVersion: connector.latest_version,
      versions: (connector.versions ?? []).map((version) => ({
        version: version.version,
        protocol: version.protocol,
        baseUrl: version.base_url,
        ...(version.api_schema ? { apiSchema: version.api_schema } : {}),
        authType: version.auth_type,
        ...(version.http_auth ? { httpAuth: mapHttpAuth(version.http_auth) } : {}),
        capabilities: version.capabilities ?? [],
        ...(version.transport ? { transport: version.transport } : {}),
        ...(version.command ? { command: version.command } : {}),
        ...(version.args ? { args: version.args } : {}),
        ...(version.config ? { config: version.config.map(mapMcpConfigField) } : {}),
        ...(version.credentials
          ? { credentials: version.credentials.map(mapMcpCredentialSlot) }
          : {}),
        ...(version.permissions ? { permissions: version.permissions } : {}),
        ...(version.methods?.length ? { methods: version.methods } : {}),
        operations: (version.operations ?? []).map((operation) => ({
          method: operation.method,
          path: operation.path,
          operationId: operation.operation_id,
        })),
      })),
    })),
  };
}

function connectorSwitchRequestDto(request: ConnectorSwitchRequest): ConnectorPackageSwitchRequestDto {
  return {
    to: request.to ?? null,
    latest: request.latest ?? false,
    confirm: request.confirm ?? false,
    confirm_target: request.confirmTarget ?? null,
    confirm_auth: request.confirmAuth ?? null,
    credential: request.credential ?? null,
    allow_operations: request.allowOperations ?? [],
    config: request.config ?? null,
    confirm_command: request.confirmCommand ?? null,
    confirm_args: request.confirmArgs ?? null,
    confirm_permissions: request.confirmPermissions ?? [],
    confirm_credentials: request.confirmCredentials ?? false,
    confirm_bindings: request.confirmBindings ?? [],
  };
}

function mapConnectorSwitchOperation(dto: {
  method: string;
  path: string;
  parameters?: unknown;
  request_body?: unknown;
}) {
  return {
    method: dto.method,
    path: dto.path,
    parameters: dto.parameters,
    requestBody: dto.request_body,
  };
}

function mapConnectorPackageSwitch(dto: ConnectorPackageSwitchDto): ConnectorSwitchResult {
  return {
    committed: dto.committed,
    diff: {
      connectorId: dto.connector_id,
      fromVersion: dto.from_version,
      toVersion: dto.to_version,
      targetChange: dto.target_change ?? null,
      authChange: dto.auth_change ?? null,
      ...(dto.schema_change
        ? {
            schemaChange: {
              fromFile: dto.schema_change.from_file ?? null,
              fromSha256: dto.schema_change.from_sha256 ?? null,
              toFile: dto.schema_change.to_file ?? null,
              toSha256: dto.schema_change.to_sha256 ?? null,
            },
          }
        : {}),
      ...(dto.tools_unknown ? { toolsUnknown: true } : {}),
      ...(dto.from_http ? { fromHttp: mapHttpAuth(dto.from_http) } : {}),
      ...(dto.to_http ? { toHttp: mapHttpAuth(dto.to_http) } : {}),
      commandChange: dto.command_change
        ? {
            fromCommand: dto.command_change.from_command,
            fromArgs: dto.command_change.from_args ?? [],
            toCommand: dto.command_change.to_command,
            toArgs: dto.command_change.to_args ?? [],
          }
        : null,
      permissionsChange: dto.permissions_change
        ? {
            from: dto.permissions_change.from ?? [],
            to: dto.permissions_change.to ?? [],
            added: dto.permissions_change.added ?? [],
            removed: dto.permissions_change.removed ?? [],
          }
        : null,
      credentialSlotsChange: dto.credential_slots_change
        ? {
            from: dto.credential_slots_change.from ?? [],
            to: dto.credential_slots_change.to ?? [],
            added: dto.credential_slots_change.added ?? [],
            removed: dto.credential_slots_change.removed ?? [],
            mappingChanged: dto.credential_slots_change.mapping_changed ?? false,
          }
        : null,
      configChange: dto.config_change
        ? {
            added: dto.config_change.added ?? [],
            removed: dto.config_change.removed ?? [],
            changed: dto.config_change.changed ?? [],
          }
        : null,
      operationsAdded: (dto.operations_added ?? []).map(mapConnectorSwitchOperation),
      operationsRemoved: (dto.operations_removed ?? []).map(mapConnectorSwitchOperation),
      operationsChanged: (dto.operations_changed ?? []).map((change) => ({
        operationId: change.operation_id,
        fields: change.fields ?? [],
        from: change.from ? mapConnectorSwitchOperation(change.from) : null,
        to: change.to ? mapConnectorSwitchOperation(change.to) : null,
      })),
      newlyCoveredOperations: dto.newly_covered_operations ?? [],
      grantsBecomingInert: dto.grants_becoming_inert ?? [],
      bindings: (dto.bindings ?? []).map((binding) => ({
        agentId: binding.agent_id,
        tools: binding.tools ?? [],
        wildcard: binding.wildcard,
      })),
    },
    confirmationsRequired: dto.confirmations_required
      ? {
          target: dto.confirmations_required.target,
          auth: dto.confirmations_required.auth,
          credential: dto.confirmations_required.credential,
          allowOperations: dto.confirmations_required.allow_operations ?? [],
          ...(dto.confirmations_required.command ? { command: true } : {}),
          ...(dto.confirmations_required.permissions?.length
            ? { permissions: dto.confirmations_required.permissions }
            : {}),
          ...(dto.confirmations_required.credentials ? { credentials: true } : {}),
          ...(dto.confirmations_required.bindings?.length
            ? { bindings: dto.confirmations_required.bindings }
            : {}),
        }
      : null,
  };
}

interface CredentialListResponseDto {
  ok?: boolean;
  profiles?: CredentialProfileStatusDto[];
}

interface SetCredentialResponseDto {
  ok?: boolean;
  profile?: CredentialProfileStatusDto;
  reload_generation?: number;
}

interface DeleteCredentialResponseDto {
  ok?: boolean;
  reload_generation?: number;
}

interface CodexDeviceStartDto {
  ok?: boolean;
  login_id?: string;
  verification_url?: string;
  user_code?: string;
  interval?: number;
  expires_at?: string;
  job?: JobDto;
}

interface RuntimeWebSearchSummaryDto {
  enabled?: boolean;
  builtin_provider_enabled?: boolean;
  provider?: string;
  mode?: "single" | "fallback" | "aggregate";
  providers?: string[];
  max_results?: number;
  max_provider_attempts?: number;
}

interface RuntimeWebSearchProviderSummaryDto {
  id?: string;
  kind?: string;
  base_url?: string;
  engine_id?: string;
  credential_profile?: string;
  credential_configured?: boolean;
}

interface RuntimeWebSearchProviderKindSummaryDto {
  kind?: string;
  capabilities?: RuntimeWebSearchProviderCapabilitiesDto;
}

interface RuntimeWebSearchProviderCapabilitiesDto {
  auth?: "none" | "api_key" | "api_key_optional" | "native_provider" | "self_hosted";
  cost_class?: "free" | "self_hosted" | "paid" | "provider_metered";
  quality_hint?: "html_fallback" | "keyword" | "semantic" | "research" | "native";
  supports_domain_filter?: boolean;
  supports_freshness?: boolean;
  supports_region_or_language?: boolean;
  supports_full_content?: boolean;
  supports_native_citations?: boolean;
  default_priority?: number;
  status?: "supported" | "unsupported" | "native_only";
}

interface SearchResponseDto {
  query?: string;
  limit?: number;
  index_status?: {
    freshness?: string;
    cursor?: number;
    high_watermark?: number;
    lag?: number;
    last_indexed_at?: string | null;
    indexing_needed?: boolean;
    results_may_be_incomplete?: boolean;
    consumption_was_limited?: boolean;
    skipped_error_count?: number;
  };
  results?: SearchResultItemDto[];
}

interface SearchResultItemDto {
  type?: string;
  result_type?: string;
  agent_id?: string;
  source_ref?: string;
  title?: string;
  snippet?: string;
  updated_at?: string;
  metadata?: {
    message_id?: string;
    turn_id?: string;
    task_id?: string;
    work_item_id?: string;
    message_seq?: number;
  };
  locator?: {
    evidence_id?: string;
    source_ref?: string;
    message_id?: string;
    turn_id?: string;
    task_id?: string;
    work_item_id?: string;
    event_seq?: number;
  };
  created_at?: string;
  kind?: string;
  preview?: string;
}

interface MemorySourceContentDto {
  kind?: string;
  source_ref?: string;
  title?: string;
  content?: string;
  truncated?: boolean;
  updated_at?: string;
}

interface AgentMessagesBatchGetResponseDto {
  messages?: RuntimeMessageEnvelope[];
  missing_message_ids?: string[];
}

interface AgentTranscriptEntriesBatchGetResponseDto {
  entries?: RuntimeTranscriptEntry[];
  missing_entry_ids?: string[];
}

interface AgentBriefsBatchGetResponseDto {
  briefs?: RuntimeBriefRecord[];
  missing_brief_ids?: string[];
}

interface SkillCatalogEntryDto {
  skill_id?: string;
  root_id?: string;
  skill_dir?: string;
  name?: string;
  description?: string;
  path?: string;
  scope?: "user" | "user_global" | "agent" | "workspace";
}

interface SkillCatalogResponseDto {
  catalog?: SkillCatalogEntryDto[];
}

interface SkillDetailResponseDto {
  skill?: SkillCatalogEntryDto;
  content?: string;
}

interface AgentTemplateCatalogEntryDto {
  catalog_id?: string;
  template?: string;
  template_id?: string;
  source?: AgentTemplateCatalogEntry["source"];
  path?: string;
  name?: string;
  schema_version?: string;
  description?: string;
  included_skills?: string[];
  source_id?: string;
  resolved_ref?: string;
  resolved_revision?: string;
  source_url?: string;
}

interface AgentTemplateRemoteSourceDto {
  source_id?: string;
  kind?: string;
  enabled?: boolean;
  status?: string;
  url?: string;
  resolved_ref?: string;
  resolved_revision?: string | null;
  last_synced_at?: string;
}

interface AgentTemplateCatalogDiagnosticDto {
  level?: string;
  message?: string;
  source_id?: string;
}

interface AgentTemplateCatalogResponseDto {
  catalog?: AgentTemplateCatalogEntryDto[];
  sources?: AgentTemplateRemoteSourceDto[];
  diagnostics?: AgentTemplateCatalogDiagnosticDto[];
}

interface AgentTemplateDetailDto {
  catalog_id?: string;
  template?: string;
  template_id?: string;
  source?: AgentTemplateCatalogEntry["source"];
  source_location?: string;
  name?: string;
  summary?: string;
  schema_version?: string;
  agents_md?: string;
  skills?: Array<{ kind?: string; reference?: string }>;
}

interface AgentTemplateDetailResponseDto {
  detail?: AgentTemplateDetailDto;
}

interface AgentSkillsResponseDto {
  skills?: SkillCatalogEntryDto[];
}

interface CurrentUserResponseDto {
  ok?: boolean;
  user_id?: string;
  display_name?: string | null;
  auth_method?: string;
}

export interface CurrentUser {
  userId: string;
  displayName?: string;
  authMethod: string;
}

interface JobResponseDto {
  job?: JobDto;
}

interface JobDto {
  id?: string;
  kind?: string;
  status?: "queued" | "running" | "completed" | "failed";
  phase?: string;
  summary?: string;
  error?: string | null;
  result?: { reload_generation?: number } | null;
}

interface WorkspaceDirectoryEntryDto {
  name: string;
  type: string;
  size: number;
  modified?: number;
  mime_type?: string;
}

interface WorkspaceDirectoryListingDto {
  type: string;
  path: string;
  workspace_id: string;
  execution_root_id: string;
  absolute_path: string;
  kind: "directory";
  root_kind: string;
  entries: WorkspaceDirectoryEntryDto[];
}

interface WorkspaceFileContentDto {
  type: string;
  path: string;
  workspace_id: string;
  execution_root_id: string;
  absolute_path: string;
  kind: "file";
  root_kind: string;
  size: number;
  mime_type: string;
  truncated: boolean;
  modified?: number;
  line_count?: number;
  total_size?: number;
  content?: string;
}

/**
 * `?meta=true` metadata response. Directory paths respond with a listing
 * regardless, so both DTO shapes arrive from the same endpoint.
 */
interface WorkspaceFileMetaDto {
  type: string;
  path: string;
  workspace_id: string;
  execution_root_id: string;
  absolute_path: string;
  kind: "file";
  root_kind: string;
  size: number;
  mime_type: string;
  truncated: boolean;
  modified?: number;
  line_count?: number;
  total_size?: number;
}

interface ResolveFileReferencesResponseDto {
  results: Array<
    | {
        status: "resolved";
        location: {
          workspace_id: string;
          execution_root_id: string;
          path: string;
          absolute_path: string;
          kind: "file" | "directory";
          root_kind: string;
        };
      }
    | { status: "unresolved"; reason: string; message: string }
  >;
}

interface ToolExecutionArtifactContentDto {
  artifact_index: number;
  size: number;
  content: string;
}

export interface RuntimeConfigUpdateEntry {
  key: string;
  value?: unknown;
  unset?: boolean;
}

export interface WorkspaceFileUrlOptions {
  download?: boolean;
}

/**
 * Build the direct-access URL for a workspace file. The URL targets the raw
 * byte endpoint and relies on the browser session cookie (or an attached
 * bearer token) for authorization. `baseUrl` must be the normalized API base
 * (origin + "/api"), matching the value used by data requests. Returns a
 * relative path when no base URL is configured so callers can resolve it
 * against the app origin.
 */
export function buildWorkspaceFileUrl(
  baseUrl: string | undefined,
  location: WorkspaceFileLocation,
  options?: WorkspaceFileUrlOptions,
): string {
  const { workspaceId, path, executionRootId } = location;
  const encodedPath = path.split("/").map(encodeURIComponent).join("/");
  const params = new URLSearchParams();
  if (options?.download) params.set("download", "true");
  if (executionRootId) params.set("execution_root_id", executionRootId);
  const query = params.toString();
  return `${baseUrl ?? ""}/workspaces/${encodeURIComponent(workspaceId)}/files/${encodedPath}${query ? `?${query}` : ""}`;
}

function projectDirectoryEntry(entry: WorkspaceDirectoryEntryDto): WorkspaceFileEntry {
  return {
    name: entry.name,
    type: entry.type as WorkspaceFileEntry["type"],
    size: entry.size,
    modified: entry.modified,
    mimeType: entry.mime_type,
  };
}

function projectDirectoryListing(response: WorkspaceDirectoryListingDto): WorkspaceDirectoryListing {
  return {
    type: "directory",
    path: response.path,
    workspaceId: response.workspace_id,
    executionRootId: response.execution_root_id,
    absolutePath: response.absolute_path,
    kind: response.kind,
    rootKind: response.root_kind,
    entries: (response.entries ?? []).map(projectDirectoryEntry),
  };
}

function projectFileMeta(response: WorkspaceFileMetaDto): WorkspaceFileMeta {
  return {
    type: "file",
    path: response.path,
    workspaceId: response.workspace_id,
    executionRootId: response.execution_root_id,
    absolutePath: response.absolute_path,
    kind: response.kind,
    rootKind: response.root_kind,
    size: response.size,
    mimeType: response.mime_type,
    truncated: response.truncated,
    modified: response.modified,
    lineCount: response.line_count,
    totalSize: response.total_size,
  };
}

/** Shared base for the main client, conversation streams, and file links. */
export function resolveRuntimeApiBase(
  config: Pick<RuntimeClientOptions, "mode" | "baseUrl">,
): string | undefined {
  const connectionMode = config.mode ?? (config.baseUrl ? "remote" : "local");
  return connectionMode === "local" ? SAME_ORIGIN_API_BASE : normalizeBaseUrl(config.baseUrl);
}

export function createRuntimeClient(options: RuntimeClientOptions = {}) {
  const connectionMode = options.mode ?? (options.baseUrl ? "remote" : "local");
  const baseUrl = resolveRuntimeApiBase(options);
  const rawFetchImpl = options.fetchImpl ?? fetch;
  const fetchImpl = ((input: RequestInfo | URL, init?: RequestInit) =>
    rawFetchImpl(input, { ...init, credentials: "include" })) as typeof fetch;
  const requestHeaders = authorizationHeaders(options.token);
  const hasToken = Boolean(options.token?.trim());

  return {
    async getAgentAvatar(
      agentId: string,
      options: {
        version?: string;
        expression?: AgentAvatarExpression;
        size?: 32 | 64 | 128 | 256 | 512;
        signal?: AbortSignal;
      } = {},
    ): Promise<ApiBinaryResponse> {
      if (!baseUrl) throw new Error("Agent avatars require a runtime connection.");
      const query = new URLSearchParams({
        version: options.version ?? AGENT_AVATAR_VERSION,
        expression: options.expression ?? "neutral",
        format: "png",
        size: String(options.size ?? 128),
      });
      const path = `/agents/${encodeURIComponent(agentId)}/avatar?${query}`;
      const controller = new AbortController();
      const timeout = globalThis.setTimeout(() => controller.abort(), DEFAULT_REQUEST_TIMEOUT_MS);
      const transport = new ApiClient({
        baseUrl: new URL(`${baseUrl}/`, globalThis.location?.href ?? "http://localhost/"),
        fetch: fetchImpl,
        headers: requestHeaders,
      });
      try {
        return await transport.requestBinary(path.slice(1), {
          headers: { Accept: "image/png" },
          signal: options.signal ? AbortSignal.any([controller.signal, options.signal]) : controller.signal,
        });
      } catch (error) {
        if (error instanceof ApiHttpError) {
          throw await httpRequestError("GET", path, {
            status: error.status, headers: error.headers, json: async () => error.body,
          });
        }
        throw error;
      } finally {
        globalThis.clearTimeout(timeout);
      }
    },
    async getBootstrap(): Promise<RuntimeBootstrap> {
      if (!baseUrl) {
        return buildDisconnectedBootstrap(undefined, "Holon API base URL is not configured.", connectionMode, hasToken);
      }

      try {
        return await fetchRuntimeBootstrap(baseUrl, fetchImpl, requestHeaders, connectionMode, hasToken);
      } catch (error) {
        if (isProjectionBusyError(error)) throw error;
        const message = error instanceof Error ? error.message : String(error);
        return buildDisconnectedBootstrap(baseUrl, message, connectionMode, hasToken, isAuthRequiredError(error));
      }
    },
    async getBriefReadStates(): Promise<BriefReadStatesDto> {
      if (!baseUrl) {
        throw new Error("Brief read state requires a runtime connection.");
      }
      return getJson<BriefReadStatesDto>(
        fetchImpl,
        baseUrl,
        "/agents/brief-read-states",
        { headers: requestHeaders, timeoutMs: PROJECTION_READ_TIMEOUT_MS },
      );
    },
    async markBriefRead(agentId: string, readThroughEventSeq: number): Promise<MarkBriefReadResultDto> {
      if (!baseUrl) {
        throw new Error("Brief read state requires a runtime connection.");
      }
      return postJson<MarkBriefReadResultDto>(
        fetchImpl,
        baseUrl,
        `/agents/${encodeURIComponent(agentId)}/brief-read-cursor`,
        { read_through_event_seq: readThroughEventSeq },
        requestHeaders,
        { timeoutMs: USER_ACTION_TIMEOUT_MS },
      );
    },
    // Fire-and-forget variant for page teardown: `keepalive` lets the browser
    // deliver the POST after the page goes away, so the quiet-window debounce
    // cannot lose an already-read boundary to a reload or close (#3851).
    markBriefReadKeepalive(agentId: string, readThroughEventSeq: number): void {
      if (!baseUrl) return;
      void fetchImpl(`${baseUrl}/agents/${encodeURIComponent(agentId)}/brief-read-cursor`, {
        method: "POST",
        headers: {
          Accept: "application/json",
          "Content-Type": "application/json",
          ...requestHeaders,
        },
        body: JSON.stringify({ read_through_event_seq: readThroughEventSeq }),
        keepalive: true,
      }).catch(() => undefined);
    },
    async getCurrentUser(options: { strict?: boolean } = {}): Promise<CurrentUser | null> {
      if (!baseUrl) {
        return null;
      }
      try {
        const payload = await getJson<CurrentUserResponseDto>(fetchImpl, baseUrl, "/auth/session/me", { headers: requestHeaders });
        if (!payload.user_id) {
          return null;
        }
        return {
          userId: payload.user_id,
          displayName: payload.display_name?.trim() ? payload.display_name : undefined,
          authMethod: payload.auth_method ?? "unknown",
        };
      } catch (error) {
        if (options.strict) throw error;
        // The current user is advisory metadata for message attribution; auth
        // or connectivity failures leave it unset rather than failing the app.
        return null;
      }
    },
    async getAgentDetail(agentId: string, _displayLevel: DisplayLevel = "info"): Promise<AgentDetail> {
      if (!baseUrl) {
        return disconnectedAgentDetail(agentId, "Holon API base URL is not configured.");
      }

      try {
        return await fetchAgentDetail(baseUrl, fetchImpl, requestHeaders, agentId);
      } catch (error) {
        if (isProjectionBusyError(error)) throw error;
        const message = error instanceof Error ? error.message : String(error);
        return disconnectedAgentDetail(agentId, message);
      }
    },
    async getAgentState(agentId: string, signal?: AbortSignal): Promise<AgentSummary> {
      if (!baseUrl) {
        throw new Error("Agent state requires a runtime connection.");
      }
      // Failures propagate instead of returning a synthetic disconnected
      // summary: a fabricated summary would overwrite the last-known-good
      // roster row and detail agent held in the store.
      return fetchAgentState(baseUrl, fetchImpl, requestHeaders, agentId, signal);
    },
    async getAgentIdentity(agentId: string, signal?: AbortSignal): Promise<AgentDetailDto> {
      if (!baseUrl) throw new Error("Agent identity requires a runtime connection.");
      return getJson<AgentDetailDto>(
        fetchImpl, baseUrl, `/control/agents/${encodeURIComponent(agentId)}/detail`,
        { headers: requestHeaders, timeoutMs: PROJECTION_READ_TIMEOUT_MS, signal, cache: "no-store" },
      );
    },
    async listAgentSubagents(
      agentId: string,
      options: { filter?: "folded" | "active" | "all"; limit?: number; cursor?: string; signal?: AbortSignal } = {},
    ): Promise<SubagentListPageResult> {
      if (!baseUrl) {
        return { subagents: [], nextCursor: null, limit: options.limit ?? 20 };
      }
      const params = new URLSearchParams();
      if (options.filter) params.set("filter", options.filter);
      if (options.limit !== undefined) params.set("limit", String(options.limit));
      if (options.cursor) params.set("cursor", options.cursor);
      const query = params.toString();
      const response = await getJson<components["schemas"]["SubagentListPage"]>(
        fetchImpl,
        baseUrl,
        `/agents/${encodeURIComponent(agentId)}/subagents${query ? `?${query}` : ""}`,
        { headers: requestHeaders, timeoutMs: PROJECTION_READ_TIMEOUT_MS, signal: options.signal, cache: "no-store" },
      );
      const subagents: SubagentSummary[] = (response.subagents ?? []).map((item) => ({
        agentId: item.identity.agent_id,
        name: item.identity.name ?? undefined,
        canRename: item.identity.can_rename,
        incarnation: item.identity.incarnation,
        directSupervisorAgentId: item.direct_supervisor_agent_id ?? null,
        status: item.status,
        posture: item.scheduling_posture.posture,
        postureReason: item.scheduling_posture.reason,
        updatedAt: item.updated_at,
        latestBriefPreview: item.latest_brief?.preview || undefined,
      }));
      return {
        subagents,
        nextCursor: response.next_cursor ?? null,
        limit: response.limit,
      };
    },
    async getAgentWorkItems(agentId: string, options: { limit?: number; status?: "all" | "active" | "terminal"; signal?: AbortSignal; incarnation?: number } = {}): Promise<WorkItemSummary[]> {
      if (!baseUrl) {
        return [];
      }
      const workItems = await fetchAgentWorkItems(baseUrl, fetchImpl, requestHeaders, agentId, options);
      return projectWorkItems(workItems);
    },
    async getAgentWorkItem(
      agentId: string,
      workItemId: string,
      options: { incarnation?: number; signal?: AbortSignal } = {},
    ): Promise<WorkItemSummary | undefined> {
      if (!baseUrl || !workItemId) {
        return undefined;
      }
      const workItem = await fetchAgentWorkItem(baseUrl, fetchImpl, requestHeaders, agentId, workItemId, options);
      return projectWorkItem(workItem);
    },
    async getAgentTimers(agentId: string, options: { status?: "active" | "terminal"; limit?: number; incarnation?: number; signal?: AbortSignal } = {}): Promise<components["schemas"]["TimerRecord"][]> {
      if (!baseUrl) {
        return [];
      }
      const limit = options.limit ?? 50;
      const status = options.status ?? "active";
      return getJson<components["schemas"]["TimerRecord"][]>(
        fetchImpl,
        baseUrl,
        `/agents/${encodeURIComponent(agentId)}/timers?status=${status}&limit=${encodeURIComponent(limit)}`,
        { timeoutMs: OPTIONAL_DETAIL_TIMEOUT_MS, ...identityFencedGetOptions(requestHeaders, agentId, options) },
      );
    },
    async editAgentTimerContent(agentId: string, timerId: string, patch: components["schemas"]["TimerContentPatch"]): Promise<components["schemas"]["TimerRecord"]> {
      if (!baseUrl) throw new Error("Timer control requires a runtime connection.");
      return patchJson<components["schemas"]["TimerRecord"]>(
        fetchImpl,
        baseUrl,
        `/control/agents/${encodeURIComponent(agentId)}/timers/${encodeURIComponent(timerId)}`,
        patch,
        requestHeaders,
      );
    },
    async controlAgentTimer(agentId: string, timerId: string, action: "pause" | "resume" | "cancel"): Promise<components["schemas"]["TimerRecord"]> {
      if (!baseUrl) {
        throw new Error("Timer control requires a runtime connection.");
      }
      return postJson<components["schemas"]["TimerRecord"]>(
        fetchImpl,
        baseUrl,
        `/control/agents/${encodeURIComponent(agentId)}/timers/${encodeURIComponent(timerId)}/${action}`,
        {},
        requestHeaders,
      );
    },
    async getAgentProjectionSnapshot(agentId: string): Promise<AgentProjectionSnapshotDto | null> {
      if (!baseUrl) {
        return null;
      }
      return getJson<AgentProjectionSnapshotDto>(
        fetchImpl,
        baseUrl,
        `/agents/${encodeURIComponent(agentId)}/projection-snapshot`,
        { headers: requestHeaders, timeoutMs: PROJECTION_READ_TIMEOUT_MS },
      );
    },
    /** Authoritative roster snapshot owned by the embedded daemon contract. */
    async getAgentRosterSnapshot(): Promise<AgentRosterSnapshotResult> {
      if (!baseUrl) {
        throw new Error("The authoritative roster snapshot requires a runtime connection.");
      }
      const { value, responseHeaders } = await getJsonWithResponseBytes<AgentRosterSnapshotDto>(
        fetchImpl,
        baseUrl,
        "/agents/snapshot",
        { headers: requestHeaders, timeoutMs: PROJECTION_READ_TIMEOUT_MS },
      );
      return {
        snapshot: value,
        projectionStale: responseHeaders.get("x-holon-projection-stale") === "true",
      };
    },
    async getAgentMessagesBatch(agentId: string, messageIds: string[]): Promise<AgentMessagesBatchGetResponseDto> {
      if (!baseUrl || !messageIds.length) {
        return { messages: [], missing_message_ids: [] };
      }
      return postJson<AgentMessagesBatchGetResponseDto>(
        fetchImpl,
        baseUrl,
        `/agents/${encodeURIComponent(agentId)}/messages:batchGet`,
        { message_ids: messageIds },
        requestHeaders,
        { timeoutMs: HYDRATION_READ_TIMEOUT_MS },
      );
    },
    async getAgentTranscriptEntriesBatch(agentId: string, entryIds: string[]): Promise<AgentTranscriptEntriesBatchGetResponseDto> {
      if (!baseUrl || !entryIds.length) {
        return { entries: [], missing_entry_ids: [] };
      }
      return postJson<AgentTranscriptEntriesBatchGetResponseDto>(
        fetchImpl,
        baseUrl,
        `/agents/${encodeURIComponent(agentId)}/transcript:batchGet`,
        { entry_ids: entryIds },
        requestHeaders,
        { timeoutMs: HYDRATION_READ_TIMEOUT_MS },
      );
    },
    async getAgentBriefsById(agentId: string, briefIds: string[]): Promise<BriefFetchResult> {
      if (!baseUrl || !briefIds.length) {
        return { recordsById: {}, notFoundIds: [] };
      }
      return fetchBriefRecordsById(baseUrl, fetchImpl, requestHeaders, agentId, briefIds);
    },
    async getToolExecution(
      agentId: string,
      toolExecutionId: string,
      options: { incarnation?: number; signal?: AbortSignal } = {},
    ): Promise<RuntimeToolExecutionRecord> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      return getJson<RuntimeToolExecutionRecord>(
        fetchImpl,
        baseUrl,
        `/agents/${encodeURIComponent(agentId)}/tool-executions/${encodeURIComponent(toolExecutionId)}`,
        identityFencedGetOptions(requestHeaders, agentId, options),
      );
    },
    async getTaskOutput(
      agentId: string,
      taskId: string,
      options: { incarnation?: number; signal?: AbortSignal } = {},
    ): Promise<RuntimeTaskOutputResult> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      return getJson<RuntimeTaskOutputResult>(
        fetchImpl,
        baseUrl,
        `/agents/${encodeURIComponent(agentId)}/tasks/${encodeURIComponent(taskId)}/output?block=false`,
        { timeoutMs: OPTIONAL_DETAIL_TIMEOUT_MS, ...identityFencedGetOptions(requestHeaders, agentId, options) },
      );
    },
    async getTaskStatus(
      agentId: string,
      taskId: string,
      options: { incarnation?: number; signal?: AbortSignal } = {},
    ): Promise<TaskStatusSnapshot> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      return getJson<TaskStatusSnapshot>(
        fetchImpl,
        baseUrl,
        `/agents/${encodeURIComponent(agentId)}/tasks/${encodeURIComponent(taskId)}`,
        { timeoutMs: OPTIONAL_DETAIL_TIMEOUT_MS, ...identityFencedGetOptions(requestHeaders, agentId, options) },
      );
    },
    async getAgentRecentTasks(
      agentId: string,
      options: { incarnation?: number; signal?: AbortSignal } = {},
    ): Promise<TaskSummary[]> {
      if (!baseUrl) throw new Error("Task history requires a runtime connection.");
      const tasks = await getJson<NonNullable<AgentStateDto["tasks"]>>(
        fetchImpl, baseUrl, `/agents/${encodeURIComponent(agentId)}/tasks?status=terminal&limit=20`,
        { timeoutMs: OPTIONAL_DETAIL_TIMEOUT_MS, ...identityFencedGetOptions(requestHeaders, agentId, options) },
      );
      return projectTasks(tasks).slice(0, 20);
    },
    async getModels(): Promise<RuntimeModelCatalog> {
      if (!baseUrl) {
        return { source: "fixture", options: [] };
      }
      const response = await getJson<RuntimeModelsDto>(fetchImpl, baseUrl, "/models", { headers: requestHeaders });
      return {
        source: "http",
        options: projectModelOptions(response),
      };
    },
    async refreshModels(): Promise<RuntimeModelCatalog> {
      if (!baseUrl) {
        return { source: "fixture", options: [] };
      }
      const response = await postJson<RuntimeModelsDto>(
        fetchImpl,
        baseUrl,
        "/models/refresh",
        {},
        requestHeaders,
        { timeoutMs: MODEL_REFRESH_TIMEOUT_MS },
      );
      return {
        source: "http",
        options: projectModelOptions(response),
      };
    },
    async getRuntimeConfig(): Promise<RuntimeConfigState> {
      if (!baseUrl) {
        return { source: "fixture" };
      }
      const response = await getJson<RuntimeConfigResponseDto>(fetchImpl, baseUrl, "/control/runtime/config", { headers: requestHeaders });
      return projectRuntimeConfigState(response);
    },
    async getSkillCatalog(agentId?: string): Promise<SkillCatalogState> {
      if (!baseUrl) {
        return { source: "fixture", agentId, catalog: [] };
      }
      if (agentId) {
        const response = await getJson<AgentSkillsResponseDto>(
          fetchImpl,
          baseUrl,
          `/agents/${encodeURIComponent(agentId)}/skills`,
          { headers: requestHeaders },
        );
        return projectSkillCatalog({ catalog: response.skills }, agentId);
      }
      const response = await getJson<SkillCatalogResponseDto>(fetchImpl, baseUrl, "/skills/catalog", { headers: requestHeaders });
      return projectSkillCatalog(response, agentId);
    },
    async getSkillDetail(skillId: string, agentId?: string): Promise<SkillDetailState> {
      if (!baseUrl) {
        return { source: "fixture", error: "Holon API base URL is not configured." };
      }
      const path = agentId
        ? `/agents/${encodeURIComponent(agentId)}/skills/${encodeURIComponent(skillId)}`
        : `/skills/catalog/${encodeURIComponent(skillId)}`;
      const response = await getJson<SkillDetailResponseDto>(
        fetchImpl,
        baseUrl,
        path,
        { headers: requestHeaders },
      );
      return {
        source: "http",
        skill: response.skill ? projectSkillCatalogEntry(response.skill) : undefined,
        content: response.content ?? "",
      };
    },
    async getTemplateCatalog(): Promise<AgentTemplateCatalogState> {
      if (!baseUrl) {
        return { source: "fixture", catalog: [], sources: [], diagnostics: [] };
      }
      const response = await getJson<AgentTemplateCatalogResponseDto>(fetchImpl, baseUrl, "/templates/catalog", { headers: requestHeaders });
      return projectTemplateCatalog(response);
    },
    async getTemplateDetail(catalogId: string): Promise<AgentTemplateDetailState> {
      if (!baseUrl) {
        return { source: "fixture", error: "Holon API base URL is not configured." };
      }
      const response = await getJson<AgentTemplateDetailResponseDto>(
        fetchImpl,
        baseUrl,
        `/templates/catalog/${encodeURIComponent(catalogId)}`,
        { headers: requestHeaders },
      );
      return {
        source: "http",
        detail: response.detail ? projectTemplateDetail(response.detail) : undefined,
      };
    },
    async installTemplate(githubUrl: string): Promise<void> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      await postJson<unknown>(fetchImpl, baseUrl, "/control/templates/install", { github_url: githubUrl }, requestHeaders);
    },
    async removeTemplate(templateId: string): Promise<void> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      await postJson<unknown>(fetchImpl, baseUrl, "/control/templates/remove", { template_id: templateId }, requestHeaders);
    },
    async syncTemplateRemoteSources(): Promise<string> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const response = await postJson<JobResponseDto>(fetchImpl, baseUrl, "/templates/remote-sources/sync", {}, requestHeaders);
      const jobId = response.job?.id;
      if (!jobId) {
        throw new Error("Template sync response did not include a job id.");
      }
      return jobId;
    },
    async createAgentFromTemplate(
      agentId: string,
      template?: string,
      name?: string,
      initialResponseLanguage?: string,
      driver?: AgentDriverOverride,
    ): Promise<import("./agent-creation").AgentCreateResponse> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      return postJson<import("./agent-creation").AgentCreateResponse>(
        fetchImpl,
        baseUrl,
        `/control/agents/${encodeURIComponent(agentId)}/create`,
        {
          ...(template === undefined ? {} : { template }),
          ...(name === undefined ? {} : { name }),
          ...(initialResponseLanguage === undefined ? {} : { initial_response_language: initialResponseLanguage }),
          ...creationDriverFields(driver),
        },
        requestHeaders,
      );
    },
    async addSkillToCatalog(input: AddSkillInput): Promise<string> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const response = await postJson<JobResponseDto>(
        fetchImpl,
        baseUrl,
        "/jobs",
        { kind: "skill.install", params: { kind: input } },
        requestHeaders,
      );
      const jobId = response.job?.id;
      if (!jobId) {
        throw new Error("Skill install job response did not include a job id.");
      }
      return jobId;
    },
    async getJob(jobId: string): Promise<JobDto> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const response = await getJson<JobResponseDto>(
        fetchImpl,
        baseUrl,
        `/jobs/${encodeURIComponent(jobId)}`,
        { headers: requestHeaders },
      );
      if (!response.job) {
        throw new Error(`Job ${jobId} not found.`);
      }
      return response.job;
    },
    async removeSkillFromCatalog(name: string): Promise<void> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      await postJson<unknown>(fetchImpl, baseUrl, "/skills/catalog/remove", { name }, requestHeaders);
    },
    async updateSkillCatalog(name?: string): Promise<string> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const response = await postJson<JobResponseDto>(
        fetchImpl,
        baseUrl,
        "/skills/catalog/update",
        { name },
        requestHeaders,
      );
      const jobId = response.job?.id;
      if (!jobId) {
        throw new Error("Skill update job response did not include a job id.");
      }
      return jobId;
    },
    async checkSkillCatalog(name?: string): Promise<void> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      await postJson<unknown>(fetchImpl, baseUrl, "/skills/catalog/check", { name }, requestHeaders);
    },
    async enableAgentSkill(agentId: string, name: string, mode: SkillInstallMode = "linked"): Promise<void> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      await postJson<unknown>(
        fetchImpl,
        baseUrl,
        `/control/agents/${encodeURIComponent(agentId)}/skills/enable`,
        { name, mode },
        requestHeaders,
      );
    },
    async disableAgentSkill(agentId: string, name: string): Promise<void> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      await postJson<unknown>(
        fetchImpl,
        baseUrl,
        `/control/agents/${encodeURIComponent(agentId)}/skills/disable`,
        { name },
        requestHeaders,
      );
    },
    async updateRuntimeConfig(updates: RuntimeConfigUpdateEntry[]): Promise<RuntimeConfigState> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const response = await patchJson<RuntimeConfigResponseDto>(fetchImpl, baseUrl, "/control/runtime/config", { updates }, requestHeaders, { timeoutMs: CONFIG_UPDATE_TIMEOUT_MS });
      return projectRuntimeConfigState(response);
    },
    async downloadLocalOnnxPreset(preset: string): Promise<RuntimeLocalOnnxPresetStatus> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const response = await postJson<RuntimeLocalOnnxPresetStatusDto>(
        fetchImpl,
        baseUrl,
        `/control/runtime/decision/local-onnx/preset/${encodeURIComponent(preset)}`,
        {},
        requestHeaders,
        { timeoutMs: CONFIG_UPDATE_TIMEOUT_MS },
      );
      return {
        preset: response.preset ?? preset,
        directory: response.directory ?? "",
        phase: response.phase ?? (response.complete ? "complete" : "missing"),
        complete: response.complete ?? false,
        downloadedBytes: response.downloaded_bytes ?? 0,
        bytesTotal: response.bytes_total ?? undefined,
        retryable: response.retryable ?? true,
        cancellable: response.cancellable ?? false,
        files: (response.files ?? []).map((file) => ({
          name: file.name ?? "",
          path: file.path ?? "",
          sha256: file.sha256 ?? "",
          present: file.present ?? false,
          verified: file.verified ?? false,
        })),
      };
    },
    async cancelLocalOnnxPreset(preset: string): Promise<RuntimeLocalOnnxPresetStatus> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const response = await deleteJson<RuntimeLocalOnnxPresetStatusDto>(
        fetchImpl,
        baseUrl,
        `/control/runtime/decision/local-onnx/preset/${encodeURIComponent(preset)}`,
        requestHeaders,
      );
      return {
        preset: response.preset ?? preset,
        directory: response.directory ?? "",
        phase: response.phase ?? (response.complete ? "complete" : "missing"),
        complete: response.complete ?? false,
        downloadedBytes: response.downloaded_bytes ?? 0,
        bytesTotal: response.bytes_total ?? undefined,
        retryable: response.retryable ?? true,
        cancellable: response.cancellable ?? false,
        files: (response.files ?? []).map((file) => ({
          name: file.name ?? "",
          path: file.path ?? "",
          sha256: file.sha256 ?? "",
          present: file.present ?? false,
          verified: file.verified ?? false,
        })),
      };
    },
    async listCredentials(): Promise<CredentialStoreState> {
      if (!baseUrl) {
        return { profiles: [] };
      }
      try {
        const response = await getJson<CredentialListResponseDto>(fetchImpl, baseUrl, "/control/runtime/credentials", { headers: requestHeaders });
        return {
          profiles: (response.profiles ?? []).map((p) => mapCredentialProfileStatus(p)),
        };
      } catch (error) {
        return { profiles: [], error: error instanceof Error ? error.message : String(error) };
      }
    },
    async setCredential(
      profile: string,
      kind: string,
      material: string,
      options?: SetCredentialOptions,
    ): Promise<CredentialMutationResult> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const payload: Record<string, unknown> = { kind, material };
      if (options?.username !== undefined) payload.username = options.username;
      if (options?.password !== undefined) payload.password = options.password;
      if (options?.fields && Object.keys(options.fields).length > 0) payload.fields = options.fields;
      if (options?.headers && Object.keys(options.headers).length > 0) payload.headers = options.headers;
      const response = await putJson<SetCredentialResponseDto>(
        fetchImpl,
        baseUrl,
        `/control/runtime/credentials/${encodeURIComponent(profile)}`,
        payload,
        requestHeaders,
        { timeoutMs: CONTROL_MUTATION_TIMEOUT_MS },
      );
      return {
        profile: mapCredentialProfileStatus(response.profile, profile, kind),
        reloadGeneration: response.reload_generation ?? 0,
      };
    },
    async deleteCredential(profile: string): Promise<CredentialMutationResult> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const response = await deleteJson<DeleteCredentialResponseDto>(
        fetchImpl,
        baseUrl,
        `/control/runtime/credentials/${encodeURIComponent(profile)}`,
        null,
        requestHeaders,
        { timeoutMs: CONTROL_MUTATION_TIMEOUT_MS },
      );
      return {
        reloadGeneration: response.reload_generation ?? 0,
      };
    },
    async listConnectors(): Promise<ConnectorSummary[]> {
      if (!baseUrl) {
        return [];
      }
      const response = await getJson<ConnectorDefinitionListDto>(
        fetchImpl,
        baseUrl,
        "/control/connectors",
        { headers: requestHeaders, timeoutMs: USER_ACTION_TIMEOUT_MS },
      );
      return (response.instances ?? []).map(mapConnectorSummary);
    },
    async getConnector(connectorId: string): Promise<ConnectorDetail> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const response = await getJson<ConnectorDefinitionShowDto>(
        fetchImpl,
        baseUrl,
        `/control/connectors/${encodeURIComponent(connectorId)}`,
        { headers: requestHeaders, timeoutMs: USER_ACTION_TIMEOUT_MS },
      );
      return {
        instance: mapConnectorSummary(response.instance),
        definition: response.definition as unknown as ConnectorDefinitionConfig,
        bindings: (response.bindings ?? []).map((binding) => ({
          agentId: binding.agent_id,
          tools: binding.tools ?? [],
          events: (binding.events ?? []).map((event) => ({
            eventName: event.event_name,
            allowedArgumentKeys: event.allowed_argument_keys ?? [],
            allowedArguments: event.allowed_arguments ?? {},
            allowedDelivery: event.allowed_delivery ?? [],
          })),
          ...(binding.source ? { source: binding.source } : {}),
          ...(binding.access_scope ? { accessScope: binding.access_scope } : {}),
        })),
        catalog: response.catalog
          ? {
              synced: response.catalog.synced,
              syncedAt: response.catalog.synced_at ?? null,
              serverName: response.catalog.server_name ?? null,
              serverVersion: response.catalog.server_version ?? null,
              tools: (response.catalog.tools ?? []).map((tool) => ({
                name: tool.name,
                description: tool.description ?? null,
              })),
              events: (response.catalog.events ?? []).map((event) => ({
                name: event.name,
                description: event.description ?? null,
              })),
              eventsEnumerated: response.catalog.events_enumerated,
            }
          : null,
        ...(response.launch_preview
          ? { launchPreview: mapMcpLaunchPreview(response.launch_preview) }
          : {}),
        ...(response.launch_preview_error
          ? { launchPreviewError: response.launch_preview_error }
          : {}),
      };
    },
    async putConnector(
      connectorId: string,
      definition: ConnectorDefinitionConfig,
    ): Promise<ConnectorSummary> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const response = await putJson<ConnectorDefinitionWriteDto>(
        fetchImpl,
        baseUrl,
        `/control/connectors/${encodeURIComponent(connectorId)}`,
        definition as unknown as Record<string, unknown>,
        requestHeaders,
        { timeoutMs: CONTROL_MUTATION_TIMEOUT_MS },
      );
      return mapConnectorSummary(response);
    },
    async setConnectorEnabled(
      connectorId: string,
      enabled: boolean,
    ): Promise<ConnectorSummary> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const response = await putJson<ConnectorDefinitionWriteDto>(
        fetchImpl,
        baseUrl,
        `/control/connectors/${encodeURIComponent(connectorId)}/enabled`,
        { enabled },
        requestHeaders,
        { timeoutMs: CONTROL_MUTATION_TIMEOUT_MS },
      );
      return mapConnectorSummary(response);
    },
    async setConnectorLaunchApproval(
      connectorId: string,
      allowLaunch: boolean,
    ): Promise<ConnectorSummary> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const response = await putJson<ConnectorDefinitionWriteDto>(
        fetchImpl,
        baseUrl,
        `/control/connectors/${encodeURIComponent(connectorId)}/launch-approval`,
        { allow_launch: allowLaunch },
        requestHeaders,
        { timeoutMs: CONTROL_MUTATION_TIMEOUT_MS },
      );
      return mapConnectorSummary(response);
    },
    async deleteConnector(connectorId: string): Promise<ConnectorRemoveResult> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const response = await deleteJson<ConnectorDefinitionRemoveDto>(
        fetchImpl,
        baseUrl,
        `/control/connectors/${encodeURIComponent(connectorId)}`,
        null,
        requestHeaders,
        { timeoutMs: CONTROL_MUTATION_TIMEOUT_MS },
      );
      return {
        connectorId: response.connector_id,
        removed: response.removed,
        removedBindings: response.removed_bindings,
      };
    },
    async syncConnectors(connectorId?: string): Promise<ConnectorSyncRow[]> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const response = await postJson<ConnectorSyncResponseDto>(
        fetchImpl,
        baseUrl,
        "/control/connectors",
        connectorId ? { connector_id: connectorId } : {},
        requestHeaders,
        { timeoutMs: MODEL_REFRESH_TIMEOUT_MS },
      );
      return mapConnectorSyncRows(response);
    },
    async getConnectorCatalog(id?: string): Promise<ConnectorCatalog> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const query = id ? `?id=${encodeURIComponent(id)}` : "";
      const response = await getJson<ConnectorCatalogListDto>(
        fetchImpl,
        baseUrl,
        `/control/connector-packages/catalog${query}`,
        { headers: requestHeaders, timeoutMs: MODEL_REFRESH_TIMEOUT_MS },
      );
      return mapConnectorCatalog(response);
    },
    async getConnectorCatalogIcon(
      connectorId: string,
      options: { signal?: AbortSignal } = {},
    ): Promise<ApiBinaryResponse> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const path = `/control/connector-packages/catalog/${encodeURIComponent(connectorId)}/icon`;
      const controller = new AbortController();
      const timeout = globalThis.setTimeout(() => controller.abort(), DEFAULT_REQUEST_TIMEOUT_MS);
      const transport = new ApiClient({
        baseUrl: new URL(`${baseUrl}/`, globalThis.location?.href ?? "http://localhost/"),
        fetch: fetchImpl,
        headers: requestHeaders,
      });
      try {
        return await transport.requestBinary(path.slice(1), {
          headers: { Accept: "image/png" },
          signal: options.signal ? AbortSignal.any([controller.signal, options.signal]) : controller.signal,
        });
      } catch (error) {
        if (error instanceof ApiHttpError) {
          throw await httpRequestError("GET", path, {
            status: error.status, headers: error.headers, json: async () => error.body,
          });
        }
        throw error;
      } finally {
        globalThis.clearTimeout(timeout);
      }
    },
    async installConnectorPackage(input: {
      id: string;
      version?: string;
    }): Promise<ConnectorPackageInstallResult> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const response = await postJson<ConnectorPackageInstallDto>(
        fetchImpl,
        baseUrl,
        "/control/connector-packages/install",
        { id: input.id, version: input.version ?? null },
        requestHeaders,
        { timeoutMs: MODEL_REFRESH_TIMEOUT_MS },
      );
      return { ...mapInstalledConnectorPackage(response), outcome: response.outcome };
    },
    async listConnectorPackages(): Promise<InstalledConnectorPackage[]> {
      if (!baseUrl) {
        return [];
      }
      const response = await getJson<ConnectorPackageListDto>(
        fetchImpl,
        baseUrl,
        "/control/connector-packages",
        { headers: requestHeaders, timeoutMs: USER_ACTION_TIMEOUT_MS },
      );
      return (response.packages ?? []).map(mapInstalledConnectorPackage);
    },
    async importConnectorPackage(
      input: ConnectorPackageImportInput,
    ): Promise<ConnectorPackageImportResult> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const request: ConnectorPackageImportRequestDto = {
        id: input.id,
        version: input.version,
        baseUrl: input.baseUrl,
        authType: input.authType,
        ...(input.entrance === "url" ? { url: input.url ?? null } : { document: input.document ?? null }),
        ...(input.name ? { name: input.name } : { name: null }),
        ...(input.summary ? { summary: input.summary } : { summary: null }),
      };
      const response = await postJson<ConnectorPackageImportDto>(
        fetchImpl,
        baseUrl,
        "/control/connector-packages/import",
        request,
        requestHeaders,
        { timeoutMs: CONTROL_MUTATION_TIMEOUT_MS },
      );
      return { ...mapInstalledConnectorPackage(response), outcome: response.outcome };
    },
    async uninstallConnectorPackage(
      source: string,
      id: string,
      version: string,
    ): Promise<ConnectorPackageUninstallResult> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const response = await deleteJson<ConnectorPackageUninstallDto>(
        fetchImpl,
        baseUrl,
        `/control/connector-packages/${encodeURIComponent(source)}/${encodeURIComponent(id)}/${encodeURIComponent(version)}`,
        null,
        requestHeaders,
        { timeoutMs: CONTROL_MUTATION_TIMEOUT_MS },
      );
      return {
        source: response.source,
        id: response.id,
        version: response.version,
        removed: response.removed,
      };
    },
    async getConnectorPackageOAuthAuthorizationCodeCapabilities(
      source: string,
      id: string,
      version: string,
      options: { signal?: AbortSignal } = {},
    ): Promise<ConnectorPackageOAuthAuthCodeCapabilities> {
      if (!baseUrl) {
        return {
          supported: false,
          providerSupported: false,
          callbackConfigured: false,
          callbackBaseUrlIsLoopback: false,
        };
      }
      const response = await getJson<ConnectorPackageOAuthAuthCodeCapabilitiesDto>(
        fetchImpl,
        baseUrl,
        `/control/connector-packages/${encodeURIComponent(source)}/${encodeURIComponent(id)}/${encodeURIComponent(version)}/oauth/authorization-code`,
        {
          headers: requestHeaders,
          timeoutMs: MODEL_REFRESH_TIMEOUT_MS,
          signal: options.signal,
        },
      );
      return {
        supported: Boolean(response.supported),
        providerSupported: Boolean(response.provider_supported),
        callbackConfigured: Boolean(response.callback_configured),
        callbackBaseUrlIsLoopback: Boolean(response.callback_base_url_is_loopback),
        redirectUri: response.redirect_uri ?? null,
        unavailableCode: response.unavailable_code ?? null,
        unavailableReason: response.unavailable_reason ?? null,
        issuer: response.issuer ?? null,
        scopesSupported: response.scopes_supported ?? undefined,
      };
    },
    async startConnectorPackageOAuthAuthorizationCodeLogin(
      source: string,
      id: string,
      version: string,
      input: ConnectorPackageOAuthAuthCodeStartInput,
    ): Promise<ConnectorPackageOAuthAuthCodeStartResult> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const request: ConnectorPackageOAuthAuthCodeStartRequestDto = {
        profile: input.profile,
        scopes: input.scopes ?? [],
      };
      const response = await postJson<ConnectorPackageOAuthAuthCodeStartResponseDto>(
        fetchImpl,
        baseUrl,
        `/control/connector-packages/${encodeURIComponent(source)}/${encodeURIComponent(id)}/${encodeURIComponent(version)}/oauth/authorization-code/start`,
        request,
        requestHeaders,
        { timeoutMs: MODEL_REFRESH_TIMEOUT_MS },
      );
      return {
        ok: response.ok ?? false,
        sessionId: response.session_id ?? "",
        profile: response.profile ?? input.profile,
        authorizationUrl: response.authorization_url ?? "",
        redirectUri: response.redirect_uri ?? "",
        scopes: response.scopes ?? [],
        expiresAt: response.expires_at ?? "",
      };
    },
    async completeConnectorPackageOAuthAuthorizationCodeLogin(
      source: string,
      id: string,
      version: string,
      input: ConnectorPackageOAuthAuthCodeCompleteInput,
    ): Promise<ConnectorPackageOAuthAuthCodeCompleteResult> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const request: ConnectorPackageOAuthAuthCodeCompleteRequestDto = {
        session_id: input.sessionId,
        profile: input.profile,
        authorization_response: input.authorizationResponse,
      };
      const response = await postJson<ConnectorPackageOAuthAuthCodeCompleteResponseDto>(
        fetchImpl,
        baseUrl,
        `/control/connector-packages/${encodeURIComponent(source)}/${encodeURIComponent(id)}/${encodeURIComponent(version)}/oauth/authorization-code/complete`,
        request,
        requestHeaders,
        { timeoutMs: MODEL_REFRESH_TIMEOUT_MS },
      );
      return {
        ok: response.ok ?? false,
        profile: response.profile ?? input.profile,
        kind: response.kind ?? "oauth",
        configured: response.configured ?? false,
        scopes: response.scopes ?? [],
        expiresAt: response.expires_at ?? null,
        reloadGeneration: response.reload_generation ?? 0,
      };
    },
    async getConnectorPackageOAuthDeviceCapabilities(
      source: string,
      id: string,
      version: string,
      options: { signal?: AbortSignal } = {},
    ): Promise<ConnectorPackageOAuthDeviceCapabilities> {
      if (!baseUrl) {
        return { supported: false };
      }
      const response = await getJson<ConnectorPackageOAuthDeviceCapabilitiesDto>(
        fetchImpl,
        baseUrl,
        `/control/connector-packages/${encodeURIComponent(source)}/${encodeURIComponent(id)}/${encodeURIComponent(version)}/oauth/device`,
        {
          headers: requestHeaders,
          timeoutMs: MODEL_REFRESH_TIMEOUT_MS,
          signal: options.signal,
        },
      );
      return {
        supported: Boolean(response.supported),
        issuer: response.issuer ?? null,
        scopesSupported: response.scopes_supported ?? undefined,
        defaultScopes: response.default_scopes ?? undefined,
        defaultRegistrationRedirectUri: response.default_registration_redirect_uri ?? null,
      };
    },
    async startConnectorPackageOAuthDeviceLogin(
      source: string,
      id: string,
      version: string,
      input: ConnectorPackageOAuthDeviceStartInput,
    ): Promise<ConnectorPackageOAuthDeviceStartResult> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const request: ConnectorPackageOAuthDeviceStartRequestDto = {
        profile: input.profile,
        scopes: input.scopes ?? [],
        registration_redirect_uri: input.registrationRedirectUri?.trim() || null,
      };
      const response = await postJson<ConnectorPackageOAuthDeviceStartResponseDto>(
        fetchImpl,
        baseUrl,
        `/control/connector-packages/${encodeURIComponent(source)}/${encodeURIComponent(id)}/${encodeURIComponent(version)}/oauth/device/start`,
        request,
        requestHeaders,
        { timeoutMs: MODEL_REFRESH_TIMEOUT_MS },
      );
      return {
        ok: response.ok ?? false,
        loginId: response.login_id ?? "",
        profile: response.profile ?? input.profile,
        verificationUri: response.verification_uri ?? "",
        verificationUriComplete: response.verification_uri_complete ?? null,
        userCode: response.user_code ?? "",
        interval: response.interval ?? 5,
        expiresAt: response.expires_at ?? "",
        jobId: response.job?.id ?? response.login_id ?? "",
      };
    },
    async cancelConnectorPackageOAuthDeviceLogin(
      jobId: string,
    ): Promise<ConnectorPackageOAuthDeviceCancelResult> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const response = await postJson<ConnectorPackageOAuthDeviceCancelResponseDto>(
        fetchImpl,
        baseUrl,
        `/control/connector-packages/oauth/device/${encodeURIComponent(jobId)}/cancel`,
        {},
        requestHeaders,
        { timeoutMs: CONTROL_MUTATION_TIMEOUT_MS },
      );
      return {
        ok: response.ok ?? false,
        cancelled: response.cancelled ?? false,
        jobId: response.job?.id ?? jobId,
        status: response.job?.status,
        phase: response.job?.phase,
        error: response.job?.error ?? null,
      };
    },
    async upgradeConnectorPackage(
      connectorId: string,
      request: ConnectorSwitchRequest = {},
    ): Promise<ConnectorSwitchResult> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const response = await postJson<ConnectorPackageSwitchDto>(
        fetchImpl,
        baseUrl,
        `/control/connectors/${encodeURIComponent(connectorId)}/upgrade`,
        connectorSwitchRequestDto(request),
        requestHeaders,
        { timeoutMs: MODEL_REFRESH_TIMEOUT_MS },
      );
      return mapConnectorPackageSwitch(response);
    },
    async rollbackConnectorPackage(
      connectorId: string,
      request: ConnectorSwitchRequest = {},
    ): Promise<ConnectorSwitchResult> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const response = await postJson<ConnectorPackageSwitchDto>(
        fetchImpl,
        baseUrl,
        `/control/connectors/${encodeURIComponent(connectorId)}/rollback`,
        connectorSwitchRequestDto(request),
        requestHeaders,
        { timeoutMs: MODEL_REFRESH_TIMEOUT_MS },
      );
      return mapConnectorPackageSwitch(response);
    },
    async listAgentConnectors(agentId: string): Promise<AgentConnectorSummary[]> {
      if (!baseUrl) {
        return [];
      }
      const response = await getJson<AgentConnectorListDto>(
        fetchImpl,
        baseUrl,
        `/control/agents/${encodeURIComponent(agentId)}/connectors`,
        { headers: requestHeaders, timeoutMs: USER_ACTION_TIMEOUT_MS },
      );
      return (response.items ?? []).map((item) => ({
        connectorId: item.connector_id,
        transport: item.transport,
        hasCredentialProfile: item.has_credential_profile,
        grantedTools: item.granted_tools ?? [],
        grantedEvents: item.granted_events ?? [],
        ...(item.source ? { source: item.source } : {}),
        ...(item.access_scope ? { accessScope: item.access_scope } : {}),
      }));
    },
    async upsertAgentConnectorBinding(
      agentId: string,
      connectorId: string,
      input: ConnectorBindingUpsertInput,
    ): Promise<{ agentId: string; connectorId: string; bound: boolean }> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const response = await putJson<ConnectorBindingWriteDto>(
        fetchImpl,
        baseUrl,
        `/control/agents/${encodeURIComponent(agentId)}/connectors/${encodeURIComponent(connectorId)}/binding`,
        { tools: input.tools, events: input.events },
        requestHeaders,
        { timeoutMs: CONTROL_MUTATION_TIMEOUT_MS },
      );
      return {
        agentId: response.agent_id,
        connectorId: response.connector_id,
        bound: response.bound,
      };
    },
    async removeAgentConnectorBinding(
      agentId: string,
      connectorId: string,
      input: ConnectorBindingRemoveInput = {},
    ): Promise<{ agentId: string; connectorId: string; unbound: boolean }> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const response = await deleteJson<ConnectorBindingRemoveDto>(
        fetchImpl,
        baseUrl,
        `/control/agents/${encodeURIComponent(agentId)}/connectors/${encodeURIComponent(connectorId)}/binding`,
        { tools: input.tools ?? [], events: input.events ?? [] },
        requestHeaders,
        { timeoutMs: CONTROL_MUTATION_TIMEOUT_MS },
      );
      return {
        agentId: response.agent_id,
        connectorId: response.connector_id,
        unbound: response.unbound,
      };
    },
    async syncAgentConnector(agentId: string, connectorId: string): Promise<ConnectorSyncRow[]> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const response = await postJson<ConnectorSyncResponseDto>(
        fetchImpl,
        baseUrl,
        `/control/agents/${encodeURIComponent(agentId)}/connectors/${encodeURIComponent(connectorId)}/sync`,
        {},
        requestHeaders,
        { timeoutMs: MODEL_REFRESH_TIMEOUT_MS },
      );
      return mapConnectorSyncRows(response);
    },
    async listAgentConnectorTools(
      agentId: string,
      connectorId: string,
    ): Promise<AgentConnectorToolSummary[]> {
      if (!baseUrl) {
        return [];
      }
      const response = await getJson<AgentConnectorToolListDto>(
        fetchImpl,
        baseUrl,
        `/control/agents/${encodeURIComponent(agentId)}/connectors/${encodeURIComponent(connectorId)}/tools`,
        { headers: requestHeaders, timeoutMs: CONTROL_MUTATION_TIMEOUT_MS },
      );
      return (response.tools ?? []).map((tool) => ({
        name: tool.name,
        title: tool.title ?? null,
        description: tool.description ?? null,
        inputSchema: tool.input_schema,
        outputSchema: tool.output_schema,
      }));
    },
    async listAgentInboxSubscriptions(agentId: string): Promise<AgentInboxSubscriptionSummary[]> {
      if (!baseUrl) {
        return [];
      }
      const response = await getJson<InboxSubscriptionListDto>(
        fetchImpl,
        baseUrl,
        `/control/agents/${encodeURIComponent(agentId)}/inbox/subscriptions`,
        { headers: requestHeaders, timeoutMs: USER_ACTION_TIMEOUT_MS },
      );
      return (response.items ?? []).map((item) => ({
        bindingId: item.binding_id,
        ownerAgentId: item.owner_agent_id,
        connectorId: item.connector_id,
        eventName: item.event_name,
        deliveryMode: item.delivery_mode,
        status: item.status,
        stopReason: item.stop_reason ?? null,
        generation: item.generation,
        notifyPolicy: item.notify_policy,
        gapDetected: item.gap_detected,
        lastError: item.last_error ?? null,
        remoteCheckpoint: item.remote_checkpoint ?? null,
        createdAt: item.created_at,
        updatedAt: item.updated_at,
        expiresAt: item.expires_at ?? null,
      }));
    },
    async listAgentInboxWebhooks(agentId: string): Promise<AgentInboxWebhookListResult> {
      if (!baseUrl) {
        return { agentId, callbackBaseUrlIsLoopback: false, items: [] };
      }
      const response = await getJson<InboxWebhookListDto>(
        fetchImpl,
        baseUrl,
        `/control/agents/${encodeURIComponent(agentId)}/inbox/webhooks`,
        { headers: requestHeaders, timeoutMs: USER_ACTION_TIMEOUT_MS },
      );
      return {
        agentId: response.agent_id,
        callbackBaseUrlIsLoopback: response.callback_base_url_is_loopback,
        items: (response.items ?? []).map((item) => ({
          bindingId: item.binding_id,
          webhookName: item.webhook_name,
          status: item.status,
          generation: item.generation,
          notifyPolicy: item.notify_policy,
          quietWindowMs: item.quiet_window_ms,
          maxHoldMs: item.max_hold_ms,
          tokenFingerprint: item.token_fingerprint,
          callbackBaseUrlIsLoopback: item.callback_base_url_is_loopback,
          gapDetected: item.gap_detected,
          lastError: item.last_error ?? null,
          createdAt: normalizeOptionalRfc3339Timestamp(item.created_at),
          updatedAt: normalizeOptionalRfc3339Timestamp(item.updated_at),
        })),
      };
    },
    async ensureAgentInboxWebhook(
      agentId: string,
      input: AgentInboxWebhookEnsureInput = {},
    ): Promise<AgentInboxWebhookEnsureResult> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const payload: Record<string, unknown> = {};
      if (input.name !== undefined && input.name !== null && input.name.trim() !== "") {
        payload.name = input.name.trim();
      }
      if (input.policy !== undefined && input.policy !== null) {
        payload.policy = input.policy;
      }
      if (input.quietWindowMs !== undefined && input.quietWindowMs !== null) {
        payload.quiet_window_ms = input.quietWindowMs;
      }
      if (input.maxHoldMs !== undefined && input.maxHoldMs !== null) {
        payload.max_hold_ms = input.maxHoldMs;
      }
      const response = await postJson<InboxWebhookEnsureDto>(
        fetchImpl,
        baseUrl,
        `/control/agents/${encodeURIComponent(agentId)}/inbox/webhooks/ensure`,
        payload,
        requestHeaders,
        { timeoutMs: CONTROL_MUTATION_TIMEOUT_MS },
      );
      return {
        agentId: response.agent_id,
        bindingId: response.binding_id,
        webhookName: response.webhook_name,
        status: response.status,
        generation: response.generation,
        rotated: response.rotated,
        tokenFingerprint: response.token_fingerprint,
        webhookUrl: response.webhook_url,
      };
    },
    async rotateAgentInboxWebhook(
      agentId: string,
      name: string,
    ): Promise<AgentInboxWebhookEnsureResult> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const response = await postJson<InboxWebhookEnsureDto>(
        fetchImpl,
        baseUrl,
        `/control/agents/${encodeURIComponent(agentId)}/inbox/webhooks/rotate`,
        { name },
        requestHeaders,
        { timeoutMs: CONTROL_MUTATION_TIMEOUT_MS },
      );
      return {
        agentId: response.agent_id,
        bindingId: response.binding_id,
        webhookName: response.webhook_name,
        status: response.status,
        generation: response.generation,
        rotated: response.rotated,
        tokenFingerprint: response.token_fingerprint,
        webhookUrl: response.webhook_url,
      };
    },
    async revokeAgentInboxWebhook(
      agentId: string,
      name: string,
    ): Promise<AgentInboxWebhookRevokeResult> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const response = await postJson<InboxWebhookRevokeDto>(
        fetchImpl,
        baseUrl,
        `/control/agents/${encodeURIComponent(agentId)}/inbox/webhooks/revoke`,
        { name },
        requestHeaders,
        { timeoutMs: CONTROL_MUTATION_TIMEOUT_MS },
      );
      return {
        agentId: response.agent_id,
        bindingId: response.binding_id,
        webhookName: response.webhook_name,
        status: response.status,
        generation: response.generation,
      };
    },
    async startCodexDeviceLogin(providerId = "openai-codex"): Promise<CodexDeviceLoginResponse> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const response = await postJson<CodexDeviceStartDto>(
        fetchImpl,
        baseUrl,
        `/auth/${encodeURIComponent(providerId)}/device/start`,
        {},
        requestHeaders,
      );
      return {
        ok: response.ok ?? false,
        loginId: response.login_id ?? "",
        verificationUrl: response.verification_url ?? "",
        userCode: response.user_code ?? "",
        interval: response.interval ?? 5,
        expiresAt: response.expires_at ?? "",
        jobId: response.job?.id ?? "",
      };
    },
    async search(query: string, options: RuntimeSearchOptions = {}): Promise<SearchResponse> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const response = await postJson<SearchResponseDto>(fetchImpl, baseUrl, "/search", {
        query,
        agent_ids: options.agentIds,
        include_all_workspaces: options.includeAllWorkspaces,
        limit: options.limit,
        types: options.types ?? ["message", "brief"],
      }, requestHeaders, { timeoutMs: USER_ACTION_TIMEOUT_MS });
      return projectSearchResponse(response);
    },
    async getMemorySource(sourceRef: string, maxChars?: number): Promise<MemorySourceContent> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const response = await postJson<MemorySourceContentDto>(fetchImpl, baseUrl, "/memory/get", {
        source_ref: sourceRef,
        max_chars: maxChars,
      }, requestHeaders, { timeoutMs: USER_ACTION_TIMEOUT_MS });
      return projectMemorySourceContent(response);
    },
    async sendOperatorPrompt(
      agentId: string,
      text: string,
      attachments: OperatorPromptAttachment[] = [],
      expectedIncarnation?: number,
    ): Promise<OperatorPromptResponse> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const response = await postJson<OperatorPromptResponseDto>(
        fetchImpl,
        baseUrl,
        `/control/agents/${encodeURIComponent(agentId)}/prompt`,
        {
          text,
          expected_incarnation: expectedIncarnation,
          attachments: attachments.map((attachment) => ({
            kind: attachment.kind,
            name: attachment.name,
            media_type: attachment.mediaType,
            data_base64: attachment.dataBase64,
          })),
        },
        requestHeaders,
        { timeoutMs: CONTROL_MUTATION_TIMEOUT_MS },
      );
      if (!response?.message_id) {
        throw new Error("Operator prompt response did not include message_id.");
      }
      return { messageId: response.message_id };
    },
    async abortCurrentRun(agentId: string, runId: string): Promise<void> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      await postJson<unknown>(
        fetchImpl,
        baseUrl,
        `/control/agents/${encodeURIComponent(agentId)}/current-run/abort`,
        {
          // Turn-scoped interrupt: the agent stays schedulable so the next
          // operator prompt does not require a lifecycle start.
          run_id: runId,
          mode: "idle_after_abort",
          authority_class: "operator_instruction",
        },
        requestHeaders,
        { timeoutMs: CONTROL_MUTATION_TIMEOUT_MS },
      );
    },
    async setAgentAcpModel(agentId: string, modelId: string | null): Promise<void> {
      if (!baseUrl) throw new Error("Holon API base URL is not configured.");
      const request: components["schemas"]["SetAgentAcpModelRequest"] = modelId === null
        ? { action: "clear", target: "model" }
        : { action: "set", model_id: modelId };
      await postJson<unknown>(fetchImpl, baseUrl, `/control/agents/${encodeURIComponent(agentId)}/acp-model`,
        request, requestHeaders, { timeoutMs: CONTROL_MUTATION_TIMEOUT_MS });
    },
    async setAgentAcpThinkingLevel(agentId: string, thinkingLevel: string | null): Promise<void> {
      if (!baseUrl) throw new Error("Holon API base URL is not configured.");
      const request: components["schemas"]["SetAgentAcpModelRequest"] = thinkingLevel === null
        ? { action: "clear", target: "thinking_level" }
        : { action: "set", thinking_level: thinkingLevel };
      await postJson<unknown>(fetchImpl, baseUrl, `/control/agents/${encodeURIComponent(agentId)}/acp-model`,
        request, requestHeaders, { timeoutMs: CONTROL_MUTATION_TIMEOUT_MS });
    },
    async refreshAgentAcpModels(agentId: string): Promise<void> {
      if (!baseUrl) throw new Error("Holon API base URL is not configured.");
      await postJson<unknown>(fetchImpl, baseUrl, `/control/agents/${encodeURIComponent(agentId)}/acp-model/refresh`,
        {}, requestHeaders, { timeoutMs: 25_000 });
    },
    async setAgentModel(agentId: string, model: string, reasoningEffort?: string, serviceTier?: string): Promise<AgentModelStateDto | undefined> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const response = await postJson<AgentModelResponseDto>(
        fetchImpl,
        baseUrl,
        `/control/agents/${encodeURIComponent(agentId)}/model`,
        { model, reasoning_effort: reasoningEffort, service_tier: serviceTier, authority_class: "operator_instruction" },
        requestHeaders,
        { timeoutMs: CONTROL_MUTATION_TIMEOUT_MS },
      );
      return response.model;
    },
    async clearAgentModel(agentId: string): Promise<AgentModelStateDto | undefined> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const response = await postJson<AgentModelResponseDto>(
        fetchImpl,
        baseUrl,
        `/control/agents/${encodeURIComponent(agentId)}/model/clear`,
        { authority_class: "operator_instruction" },
        requestHeaders,
        { timeoutMs: CONTROL_MUTATION_TIMEOUT_MS },
      );
      return response.model;
    },
    async controlAgent(agentId: string, action: AgentControlAction): Promise<void> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      await postJson<unknown>(
        fetchImpl,
        baseUrl,
        `/control/agents/${encodeURIComponent(agentId)}/control`,
        { action },
        requestHeaders,
        { timeoutMs: CONTROL_MUTATION_TIMEOUT_MS },
      );
    },
    async renameAgent(agentId: string, name: string): Promise<AgentDetailDto> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      return patchJson<AgentDetailDto>(
        fetchImpl,
        baseUrl,
        `/control/agents/${encodeURIComponent(agentId)}/name`,
        { name },
        requestHeaders,
        { timeoutMs: CONTROL_MUTATION_TIMEOUT_MS },
      );
    },
    async deleteAgent(agentId: string, cascadeSupervisedChildren = true): Promise<AgentDeletionResult> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const response = await deleteJson<AgentDeletionResultDto>(
        fetchImpl,
        baseUrl,
        `/control/agents/${encodeURIComponent(agentId)}`,
        { cascade_supervised_children: cascadeSupervisedChildren },
        requestHeaders,
      );
      return projectDeletionResult(response);
    },
    async getAgentDeletionStatus(agentId: string): Promise<AgentDeletionStatus | null> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      try {
        const response = await getJson<AgentDeletionStatusDto>(
          fetchImpl,
          baseUrl,
          `/control/agents/${encodeURIComponent(agentId)}/delete-status`,
          { headers: requestHeaders },
        );
        return projectDeletionStatus(response);
      } catch {
        return null;
      }
    },
    async browseWorkspaceDir(location: WorkspaceFileLocation): Promise<WorkspaceDirectoryListing> {
      const { workspaceId, path, executionRootId } = location;
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const encodedPath = path ? path.split("/").map(encodeURIComponent).join("/") : "";
      const urlPath = encodedPath
        ? `/workspaces/${encodeURIComponent(workspaceId)}/files/${encodedPath}`
        : `/workspaces/${encodeURIComponent(workspaceId)}/files`;
      const query = executionRootId ? `?execution_root_id=${encodeURIComponent(executionRootId)}` : "";
      const response = await getJson<WorkspaceDirectoryListingDto>(fetchImpl, baseUrl, `${urlPath}${query}`, { headers: requestHeaders, timeoutMs: USER_ACTION_TIMEOUT_MS });
      return projectDirectoryListing(response);
    },
    async readWorkspaceFile(location: WorkspaceFileLocation): Promise<WorkspaceFileContent> {
      const { workspaceId, path, executionRootId } = location;
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const encodedPath = path.split("/").map(encodeURIComponent).join("/");
      const query = executionRootId ? `?execution_root_id=${encodeURIComponent(executionRootId)}` : "";
      const response = await getJson<WorkspaceFileContentDto>(
        fetchImpl,
        baseUrl,
        `/workspaces/${encodeURIComponent(workspaceId)}/files/${encodedPath}${query}`,
        { headers: requestHeaders, timeoutMs: USER_ACTION_TIMEOUT_MS },
      );
      return {
        type: "file",
        path: response.path,
        workspaceId: response.workspace_id,
        executionRootId: response.execution_root_id,
        absolutePath: response.absolute_path,
        kind: response.kind,
        rootKind: response.root_kind,
        size: response.size,
        mimeType: response.mime_type,
        truncated: response.truncated,
        modified: response.modified,
        lineCount: response.line_count,
        totalSize: response.total_size,
        content: response.content,
      };
    },
    async desktopCapabilities(): Promise<{ reveal_in_finder: boolean }> {
      if (!baseUrl) return { reveal_in_finder: false };
      return getJson(fetchImpl, baseUrl, "/desktop/capabilities", requestHeaders);
    },
    async revealFileInFinder(target: WorkspaceFileLocation): Promise<void> {
      if (!baseUrl) throw new Error("Holon API base URL is not configured.");
      await postJson(fetchImpl, baseUrl, "/desktop/reveal", {
        workspace_id: target.workspaceId, execution_root_id: target.executionRootId, path: target.path,
      }, requestHeaders);
    },
    async resolveFileReferences(references: FileReference[]): Promise<ResolveFileReferencesResponse> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const response = await postJson<ResolveFileReferencesResponseDto>(
        fetchImpl,
        baseUrl,
        "/file-references/resolve",
        {
          references: references.map((reference) => {
            if (reference.type === "absolute_path") {
              return { type: reference.type, absolute_path: reference.absolutePath };
            }
            if (reference.type === "workspace_uri") {
              return { type: reference.type, workspace_uri: reference.workspaceUri };
            }
            return {
              type: reference.type,
              relative_path: reference.relativePath,
              base_file: {
                workspace_id: reference.baseFile.workspaceId,
                execution_root_id: reference.baseFile.executionRootId,
                path: reference.baseFile.path,
                absolute_path: reference.baseFile.absolutePath,
                kind: reference.baseFile.kind,
                root_kind: reference.baseFile.rootKind,
              },
            };
          }),
        },
        requestHeaders,
      );
      return {
        results: response.results.map((result) =>
          result.status === "unresolved"
            ? result
            : {
                status: "resolved",
                location: {
                  workspaceId: result.location.workspace_id,
                  executionRootId: result.location.execution_root_id,
                  path: result.location.path,
                  absolutePath: result.location.absolute_path,
                  kind: result.location.kind,
                  rootKind: result.location.root_kind,
                },
              },
        ),
      };
    },
    /**
     * Stat an arbitrary workspace path without reading file content.
     * Files answer with metadata (`?meta=true`); directories answer with
     * their listing regardless of the meta flag.
     */
    async fetchWorkspacePath(location: WorkspaceFileLocation): Promise<WorkspacePathInfo> {
      const { workspaceId, path, executionRootId } = location;
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const encodedPath = path.split("/").map(encodeURIComponent).join("/");
      const params = new URLSearchParams({ meta: "true" });
      if (executionRootId) params.set("execution_root_id", executionRootId);
      const response = await getJson<WorkspaceDirectoryListingDto | WorkspaceFileMetaDto>(
        fetchImpl,
        baseUrl,
        `/workspaces/${encodeURIComponent(workspaceId)}/files/${encodedPath}?${params.toString()}`,
        { headers: requestHeaders, timeoutMs: USER_ACTION_TIMEOUT_MS },
      );
      return response.type === "directory"
        ? projectDirectoryListing(response as WorkspaceDirectoryListingDto)
        : projectFileMeta(response as WorkspaceFileMetaDto);
    },
    async readToolExecutionArtifact(
      agentId: string,
      toolExecutionId: string,
      artifactIndex: number,
    ): Promise<ToolExecutionArtifactContent> {
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const response = await getJson<ToolExecutionArtifactContentDto>(
        fetchImpl,
        baseUrl,
        `/agents/${encodeURIComponent(agentId)}/tool-executions/${encodeURIComponent(toolExecutionId)}/artifacts/${artifactIndex}`,
        { headers: requestHeaders, timeoutMs: USER_ACTION_TIMEOUT_MS },
      );
      return {
        artifactIndex: response.artifact_index,
        size: response.size,
        content: response.content,
      };
    },
    async fetchWorkspaceFileBlob(
      location: WorkspaceFileLocation,
      options?: { download?: boolean; timeoutMs?: number },
    ): Promise<Blob> {
      const { workspaceId, path, executionRootId } = location;
      if (!baseUrl) {
        throw new Error("Holon API base URL is not configured.");
      }
      const encodedPath = path.split("/").map(encodeURIComponent).join("/");
      const params = new URLSearchParams();
      if (options?.download) params.set("download", "true");
      if (executionRootId) params.set("execution_root_id", executionRootId);
      const query = params.toString();
      return getBlob(
        fetchImpl,
        baseUrl,
        `/workspaces/${encodeURIComponent(workspaceId)}/files/${encodedPath}${query ? `?${query}` : ""}`,
        { headers: requestHeaders, timeoutMs: options?.timeoutMs },
      );
    },
    workspaceFileUrl(location: WorkspaceFileLocation, urlOptions?: WorkspaceFileUrlOptions): string {
      return buildWorkspaceFileUrl(baseUrl, location, urlOptions);
    },
  };
}

async function getJsonWithResponseBytes<T>(
  fetchImpl: typeof fetch,
  baseUrl: string,
  path: string,
  options: { timeoutMs?: number; headers?: Record<string, string>; cache?: RequestCache } = {},
): Promise<{ value: T; responseBytes: number; responseHeaders: Headers }> {
  const controller = new AbortController();
  const timeout = globalThis.setTimeout(
    () => controller.abort(),
    options.timeoutMs ?? DEFAULT_REQUEST_TIMEOUT_MS,
  );
  const response = await fetchImpl(`${baseUrl}${path}`, {
    headers: { Accept: "application/json", ...options.headers },
    cache: options.cache,
    signal: controller.signal,
  }).finally(() => globalThis.clearTimeout(timeout));
  if (!response.ok) {
    throw await httpRequestError("GET", path, response);
  }
  const body = await response.arrayBuffer();
  return {
    value: JSON.parse(new TextDecoder().decode(body)) as T,
    responseBytes: body.byteLength,
    responseHeaders: response.headers,
  };
}

async function fetchAgentWorkItems(
  baseUrl: string,
  fetchImpl: typeof fetch,
  headers: Record<string, string>,
  agentId: string,
  options: { limit?: number; status?: "all" | "active" | "terminal"; signal?: AbortSignal; incarnation?: number } = {},
): Promise<WorkItemDto[]> {
  const query = new URLSearchParams();
  if (options.limit != null) query.set("limit", String(options.limit));
  if (options.status != null) query.set("status", options.status);
  const queryString = query.toString();
  return getJson<WorkItemDto[]>(
    fetchImpl,
    baseUrl,
    `/agents/${encodeURIComponent(agentId)}/work-items${queryString ? `?${queryString}` : ""}`,
    {
      timeoutMs: HYDRATION_READ_TIMEOUT_MS,
      headers: options.incarnation === undefined ? headers
        : { ...headers, "x-holon-expected-incarnation": String(options.incarnation) },
      signal: options.signal, cache: "no-store",
    },
  );
}

/**
 * Shared identity-fence request options for per-agent detail reads. Without
 * an expected incarnation the request stays byte-identical to legacy calls;
 * with one, the request carries the fence header and refuses cached
 * responses. Identity admission is server-side: the daemon compares the
 * expected incarnation inside the data's read transaction and returns a real
 * 409 on mismatch, so ordinary reads do not re-verify identity here.
 */
function identityFencedGetOptions(
  headers: Record<string, string>,
  agentId: string,
  options: { incarnation?: number; signal?: AbortSignal },
): {
  headers: Record<string, string>;
  signal?: AbortSignal;
  cache?: RequestCache;
} {
  if (options.incarnation === undefined) {
    return { headers, signal: options.signal };
  }
  return {
    headers: { ...headers, "x-holon-expected-incarnation": String(options.incarnation) },
    signal: options.signal,
    cache: "no-store",
  };
}

async function fetchAgentWorkItem(
  baseUrl: string,
  fetchImpl: typeof fetch,
  headers: Record<string, string>,
  agentId: string,
  workItemId: string,
  options: { incarnation?: number; signal?: AbortSignal } = {},
): Promise<WorkItemDto> {
  return getJson<WorkItemDto>(
    fetchImpl,
    baseUrl,
    `/agents/${encodeURIComponent(agentId)}/work-items/${encodeURIComponent(workItemId)}`,
    { timeoutMs: HYDRATION_READ_TIMEOUT_MS, ...identityFencedGetOptions(headers, agentId, options) },
  );
}

interface BriefFetchResult {
  recordsById: Record<string, RuntimeBriefRecord>;
  notFoundIds: string[];
}

async function fetchBriefRecordsById(
  baseUrl: string,
  fetchImpl: typeof fetch,
  headers: Record<string, string>,
  agentId: string,
  briefIds: string[],
): Promise<BriefFetchResult> {
  const response = await postJson<AgentBriefsBatchGetResponseDto>(
    fetchImpl,
    baseUrl,
    `/agents/${encodeURIComponent(agentId)}/briefs:batchGet`,
    { brief_ids: Array.from(new Set(briefIds)) },
    headers,
    { timeoutMs: HYDRATION_READ_TIMEOUT_MS },
  );
  return {
    recordsById: Object.fromEntries((response.briefs ?? []).flatMap((brief) => brief.id ? [[brief.id, brief]] : [])),
    notFoundIds: response.missing_brief_ids ?? [],
  };
}

async function fetchRuntimeBootstrap(
  baseUrl: string,
  fetchImpl: typeof fetch,
  headers: Record<string, string>,
  connectionMode: "local" | "remote",
  hasToken: boolean,
): Promise<RuntimeBootstrap> {
  const handshake = await getJson<{
    auth?: { mode?: string; required?: boolean };
    capabilities?: string[];
  }>(fetchImpl, baseUrl, "/handshake", { headers, timeoutMs: PROJECTION_READ_TIMEOUT_MS });
  assertObserverSyncCapabilities(handshake.capabilities ?? []);
  const agentEntries = await getJson<AgentListEntryDto[]>(fetchImpl, baseUrl, "/agents/list", { headers, timeoutMs: PROJECTION_READ_TIMEOUT_MS });

  const agents = agentEntries.map((entry) => projectAgent(entry));
  const attentionCount = agents.filter((agent) => agent.pending > 0 || agent.waitingCount > 0).length;
  const activeTaskCount = agents.reduce((sum, agent) => sum + agent.activeTaskCount, 0);
  const currentWorkCount = agents.filter((agent) => agent.currentWork).length;
  const connection: RuntimeConnection = {
    mode: connectionMode,
    source: "http",
    baseUrl,
    hasToken,
    controlTokenRequired: handshake.auth?.required,
    summary: `${connectionBaseLabel(baseUrl)} · ${connectionMode}${hasToken ? " · Token" : ""}`,
  };

  return {
    attentionCount,
    capabilities: handshake.capabilities ?? [],
    connection,
    metrics: buildMetrics(agents.length, attentionCount, activeTaskCount, currentWorkCount),
    agents,
  };
}

function connectionBaseLabel(baseUrl: string): string {
  try {
    return new URL(baseUrl).host;
  } catch {
    return baseUrl;
  }
}

function projectSkillCatalog(response: SkillCatalogResponseDto, agentId?: string): SkillCatalogState {
  return {
    source: "http",
    agentId,
    catalog: (response.catalog ?? [])
      .filter((entry) => Boolean(entry.name || entry.skill_id))
      .map(projectSkillCatalogEntry),
  };
}

function projectSkillCatalogEntry(entry: SkillCatalogEntryDto) {
  return {
    skillId: entry.skill_id ?? entry.name ?? "unknown",
    rootId: entry.root_id ?? "",
    skillDir: entry.skill_dir ?? entry.name ?? "",
    name: entry.name ?? entry.skill_id ?? "unknown",
    description: entry.description ?? "",
    path: entry.path ?? "",
    scope: entry.scope ?? "user",
  };
}

function projectTemplateCatalog(response: AgentTemplateCatalogResponseDto): AgentTemplateCatalogState {
  return {
    source: "http",
    catalog: (response.catalog ?? [])
      .filter((entry) => Boolean(entry.catalog_id || entry.template))
      .map(projectTemplateCatalogEntry),
    sources: (response.sources ?? []).map(projectTemplateRemoteSource),
    diagnostics: (response.diagnostics ?? []).map(projectTemplateDiagnostic),
  };
}

function projectTemplateCatalogEntry(entry: AgentTemplateCatalogEntryDto): AgentTemplateCatalogEntry {
  const catalogId = entry.catalog_id ?? entry.template ?? entry.template_id ?? "unknown";
  return {
    catalogId,
    template: entry.template ?? catalogId,
    templateId: entry.template_id ?? entry.template ?? catalogId,
    source: entry.source ?? "user_global",
    path: entry.path,
    name: entry.name ?? entry.template_id ?? catalogId,
    schemaVersion: entry.schema_version,
    description: entry.description ?? "",
    includedSkills: entry.included_skills ?? [],
    sourceId: entry.source_id,
    resolvedRef: entry.resolved_ref,
    resolvedRevision: entry.resolved_revision,
    sourceUrl: entry.source_url,
  };
}

function projectTemplateRemoteSource(source: AgentTemplateRemoteSourceDto): AgentTemplateRemoteSource {
  return {
    sourceId: source.source_id ?? "unknown",
    kind: source.kind ?? "unknown",
    enabled: source.enabled ?? false,
    status: source.status,
    url: source.url,
    resolvedRef: source.resolved_ref,
    resolvedRevision: source.resolved_revision ?? undefined,
    lastSyncedAt: source.last_synced_at,
  };
}

function projectTemplateDiagnostic(diagnostic: AgentTemplateCatalogDiagnosticDto): AgentTemplateCatalogDiagnostic {
  return {
    level: diagnostic.level,
    message: diagnostic.message ?? "Template catalog diagnostic",
    sourceId: diagnostic.source_id,
  };
}

function projectTemplateDetail(detail: AgentTemplateDetailDto): AgentTemplateDetail {
  const catalogId = detail.catalog_id ?? detail.template ?? detail.template_id ?? "unknown";
  return {
    catalogId,
    template: detail.template ?? catalogId,
    templateId: detail.template_id ?? detail.template ?? catalogId,
    source: detail.source ?? "user_global",
    sourceLocation: detail.source_location,
    name: detail.name ?? detail.template_id ?? catalogId,
    summary: detail.summary ?? "",
    schemaVersion: detail.schema_version,
    agentsMd: detail.agents_md ?? "",
    skills: (detail.skills ?? []).map((skill) => ({
      kind: skill.kind ?? "unknown",
      reference: skill.reference ?? "",
    })),
  };
}

async function getJson<T>(
  fetchImpl: typeof fetch,
  baseUrl: string,
  path: string,
  options: {
    timeoutMs?: number; headers?: Record<string, string>; signal?: AbortSignal; cache?: RequestCache;
  } = {},
): Promise<T> {
  const controller = new AbortController();
  const timeout = globalThis.setTimeout(() => controller.abort(), options.timeoutMs ?? DEFAULT_REQUEST_TIMEOUT_MS);
  const response = await fetchImpl(`${baseUrl}${path}`, {
    headers: { Accept: "application/json", ...options.headers },
    // Access validation must not reuse a cached 404/410 from an older identity.
    ...(options.cache === undefined ? {} : { cache: options.cache }),
    signal: options.signal ? AbortSignal.any([controller.signal, options.signal]) : controller.signal,
  }).finally(() => globalThis.clearTimeout(timeout));
  if (!response.ok) {
    throw await httpRequestError("GET", path, response);
  }
  return (await response.json()) as T;
}

async function getBlob(
  fetchImpl: typeof fetch,
  baseUrl: string,
  path: string,
  options: { timeoutMs?: number; headers?: Record<string, string> } = {},
): Promise<Blob> {
  const controller = new AbortController();
  const timeout = globalThis.setTimeout(() => controller.abort(), options.timeoutMs ?? USER_ACTION_TIMEOUT_MS);
  const response = await fetchImpl(`${baseUrl}${path}`, {
    headers: { Accept: "*/*", ...options.headers },
    signal: controller.signal,
  }).finally(() => globalThis.clearTimeout(timeout));
  if (!response.ok) {
    throw await httpRequestError("GET", path, response);
  }
  return response.blob();
}

async function postJson<T>(
  fetchImpl: typeof fetch,
  baseUrl: string,
  path: string,
  body: unknown,
  headers: Record<string, string> = {},
  options: { timeoutMs?: number } = {},
): Promise<T> {
  const controller = new AbortController();
  const timeout = globalThis.setTimeout(() => controller.abort(), options.timeoutMs ?? DEFAULT_REQUEST_TIMEOUT_MS);
  const response = await fetchImpl(`${baseUrl}${path}`, {
    method: "POST",
    headers: {
      Accept: "application/json",
      "Content-Type": "application/json",
      ...headers,
    },
    body: JSON.stringify(body),
    signal: controller.signal,
  }).finally(() => globalThis.clearTimeout(timeout));
  if (!response.ok) {
    throw await httpRequestError("POST", path, response);
  }

  const text = await response.text();
  return (text ? JSON.parse(text) : undefined) as T;
}

async function patchJson<T>(
  fetchImpl: typeof fetch,
  baseUrl: string,
  path: string,
  body: unknown,
  headers: Record<string, string> = {},
  options: { timeoutMs?: number } = {},
): Promise<T> {
  const controller = new AbortController();
  const timeout = globalThis.setTimeout(() => controller.abort(), options.timeoutMs ?? DEFAULT_REQUEST_TIMEOUT_MS);
  const response = await fetchImpl(`${baseUrl}${path}`, {
    method: "PATCH",
    headers: {
      Accept: "application/json",
      "Content-Type": "application/json",
      ...headers,
    },
    body: JSON.stringify(body),
    signal: controller.signal,
  }).finally(() => globalThis.clearTimeout(timeout));
  if (!response.ok) {
    throw await httpRequestError("PATCH", path, response);
  }

  const text = await response.text();
  return (text ? JSON.parse(text) : undefined) as T;
}


async function putJson<T>(
  fetchImpl: typeof fetch,
  baseUrl: string,
  path: string,
  body: unknown,
  headers: Record<string, string> = {},
  options: { timeoutMs?: number } = {},
): Promise<T> {
  const controller = new AbortController();
  const timeout = globalThis.setTimeout(
    () => controller.abort(),
    options.timeoutMs ?? DEFAULT_REQUEST_TIMEOUT_MS,
  );
  const response = await fetchImpl(`${baseUrl}${path}`, {
    method: "PUT",
    headers: {
      Accept: "application/json",
      "Content-Type": "application/json",
      ...headers,
    },
    body: JSON.stringify(body),
    signal: controller.signal,
  }).finally(() => globalThis.clearTimeout(timeout));
  if (!response.ok) {
    throw await httpRequestError("PUT", path, response);
  }

  const text = await response.text();
  return (text ? JSON.parse(text) : undefined) as T;
}

async function deleteJson<T>(
  fetchImpl: typeof fetch,
  baseUrl: string,
  path: string,
  body?: Record<string, unknown> | null,
  headers: Record<string, string> = {},
  options: { timeoutMs?: number } = {},
): Promise<T> {
  const controller = new AbortController();
  const timeout = globalThis.setTimeout(
    () => controller.abort(),
    options.timeoutMs ?? DEFAULT_REQUEST_TIMEOUT_MS,
  );
  const response = await fetchImpl(`${baseUrl}${path}`, {
    method: "DELETE",
    headers: {
      Accept: "application/json",
      ...(body ? { "Content-Type": "application/json" } : {}),
      ...headers,
    },
    ...(body ? { body: JSON.stringify(body) } : {}),
    signal: controller.signal,
  }).finally(() => globalThis.clearTimeout(timeout));
  if (!response.ok) {
    throw await httpRequestError("DELETE", path, response);
  }

  const text = await response.text();
  return (text ? JSON.parse(text) : undefined) as T;
}

function projectDeletionResult(response: AgentDeletionResultDto): AgentDeletionResult {
  return {
    created: response.created,
    ok: response.ok,
    identityStatus: response.identity.status,
    job: projectDeletionJob(response.job),
  };
}

function projectDeletionStatus(response: AgentDeletionStatusDto): AgentDeletionStatus {
  return {
    identityStatus: response.identity.status,
    job: response.job ? projectDeletionJob(response.job) : null,
  };
}

function projectDeletionJob(job: AgentDeletionJobDto): AgentDeletionResult["job"] {
  return {
    deletionId: job.deletion_id,
    status: job.status as AgentDeletionResult["job"]["status"],
    phase: job.phase as AgentDeletionResult["job"]["phase"],
    attempts: job.attempts,
    lastError: job.last_error,
    createdAt: job.created_at,
    updatedAt: job.updated_at,
    completedAt: job.completed_at,
  };
}

function projectRuntimeConfigState(response: RuntimeConfigResponseDto): RuntimeConfigState {
  return {
    source: "http",
    configFilePath: response.config_file_path,
    changed: response.changed,
    surface: response.runtime_surface ? projectRuntimeConfigSurface(response.runtime_surface) : undefined,
    setup: response.setup ? {
      status: response.setup.status,
      defaultModel: response.setup.default_model,
      provider: response.setup.provider,
      actions: response.setup.actions,
    } : undefined,
    results: response.results?.map((result) => ({
      key: result.key ?? "unknown",
      effect: result.effect ?? "rejected",
      reason: result.reason ?? "",
    })),
    reload: response.reload ? {
      requestedGeneration: response.reload.requested_generation ?? 0,
      completedGeneration: response.reload.completed_generation ?? 0,
      state: response.reload.state ?? "idle",
      lastError: response.reload.last_error,
    } : undefined,
  };
}

function projectRuntimeConfigSurface(surface: RuntimeConfigSurfaceDto): RuntimeConfigSurface {
  const decision = surface.decision;

  return {
    availableAcpHarnessProfiles: surface.available_acp_harness_profiles ?? [],
    defaultAcpHarnessProfile: surface.default_acp_harness_profile ?? undefined,
    modelDefault: surface.model_default ?? "",
    modelFallbacks: surface.model_fallbacks ?? [],
    visionDefault: surface.vision_default ?? undefined,
    imageGenerationDefault: surface.image_generation_default ?? undefined,
    decision: {
      enabled: decision?.enabled ?? false,
      model: decision?.model ?? undefined,
      localOnnx: {
        enabled: decision?.local_onnx?.enabled ?? false,
        preset: decision?.local_onnx?.preset ?? undefined,
        modelDir: decision?.local_onnx?.model_dir ?? undefined,
        variant: decision?.local_onnx?.variant ?? undefined,
        numThreads: decision?.local_onnx?.num_threads ?? undefined,
        checksum: decision?.local_onnx?.checksum ?? undefined,
      },
      tools: {
        enabled: decision?.tools?.enabled ?? false,
        maxCallsPerTurn: decision?.tools?.max_calls_per_turn ?? 4,
        timeoutMs: decision?.tools?.timeout_ms ?? 1500,
        minConfidencePercent: decision?.tools?.min_confidence_percent ?? 0,
      },
      ...(decision
        ? {
            protocol: decision.protocol ?? undefined,
            provider: decision.provider ?? undefined,
            endpoint: decision.endpoint ?? undefined,
            routeProvider: decision.route_provider ?? undefined,
            transport: decision.transport ?? undefined,
            decisionCapable: decision.decision_capable ?? false,
            credentialConfigured: decision.credential_configured ?? false,
            available: decision.available ?? false,
            unavailableReason: decision.unavailable_reason ?? undefined,
          }
        : {}),
    },
    modelCatalog: surface.model_catalog ?? [],
    unknownModelFallbackConfigured: surface.unknown_model_fallback_configured ?? false,
    defaultToolOutputTokens: surface.default_tool_output_tokens ?? 0,
    maxToolOutputTokens: surface.max_tool_output_tokens ?? 0,
    disableProviderFallback: surface.disable_provider_fallback ?? false,
    providers: (surface.providers ?? []).map((provider) => ({
      id: provider.id ?? "unknown",
      transport: provider.transport ?? "unknown",
      baseUrl: provider.base_url ?? "",
      oauthSupported: provider.oauth_supported ?? false,
      apiKeySupported: provider.api_key_supported ?? true,
      credentialSource: provider.credential_source ?? "unknown",
      credentialKind: provider.credential_kind ?? "unknown",
      credentialEnv: provider.credential_env,
      credentialProfile: provider.credential_profile,
      credentialExternal: provider.credential_external,
      credentialConfigured: provider.credential_configured ?? false,
      configuredInConfig: provider.configured_in_config ?? false,
      discovery: provider.discovery
        ? {
            kind: provider.discovery.kind ?? "",
            path: provider.discovery.path ?? undefined,
            decoder: provider.discovery.decoder ?? undefined,
          }
        : null,
    })),
    webSearch: surface.web_search
      ? {
          enabled: surface.web_search.enabled ?? true,
          builtinProviderEnabled: surface.web_search.builtin_provider_enabled ?? true,
          provider: surface.web_search.provider ?? "auto",
          mode: surface.web_search.mode ?? "fallback",
          providers: surface.web_search.providers ?? [],
          maxResults: surface.web_search.max_results ?? 5,
          maxProviderAttempts: surface.web_search.max_provider_attempts ?? 3,
        }
      : undefined,
    availableSearchProviderKinds: (surface.available_search_provider_kinds ?? []).map((provider) => ({
      kind: provider.kind ?? "unknown",
      capabilities: {
        auth: provider.capabilities?.auth ?? "none",
        costClass: provider.capabilities?.cost_class ?? "free",
        qualityHint: provider.capabilities?.quality_hint ?? "keyword",
        supportsDomainFilter: provider.capabilities?.supports_domain_filter ?? false,
        supportsFreshness: provider.capabilities?.supports_freshness ?? false,
        supportsRegionOrLanguage: provider.capabilities?.supports_region_or_language ?? false,
        supportsFullContent: provider.capabilities?.supports_full_content ?? false,
        supportsNativeCitations: provider.capabilities?.supports_native_citations ?? false,
        defaultPriority: provider.capabilities?.default_priority ?? 0,
        status: provider.capabilities?.status ?? "unsupported",
      },
    })),
    webSearchProviders: (surface.web_search_providers ?? []).map((provider) => ({
      id: provider.id ?? "unknown",
      kind: provider.kind ?? "unknown",
      baseUrl: provider.base_url,
      engineId: provider.engine_id,
      credentialProfile: provider.credential_profile,
      credentialConfigured: provider.credential_configured ?? false,
    })),
  };
}

function projectSearchResponse(response: SearchResponseDto): SearchResponse {
  const indexStatus = response.index_status;
  return {
    query: response.query ?? "",
    limit: response.limit ?? 0,
    indexStatus: {
      freshness: indexStatus?.freshness ?? "fresh",
      cursor: indexStatus?.cursor ?? 0,
      highWatermark: indexStatus?.high_watermark ?? 0,
      lag: indexStatus?.lag ?? 0,
      lastIndexedAt: indexStatus?.last_indexed_at ?? undefined,
      indexingNeeded: indexStatus?.indexing_needed ?? false,
      resultsMayBeIncomplete: indexStatus?.results_may_be_incomplete ?? false,
      consumptionWasLimited: indexStatus?.consumption_was_limited ?? false,
      skippedErrorCount: indexStatus?.skipped_error_count ?? 0,
    },
    results: (response.results ?? []).map((result) => ({
      resultType: result.result_type ?? result.type ?? "message",
      agentId: result.agent_id ?? "unknown-agent",
      locator: {
        evidenceId: result.locator?.evidence_id ?? result.source_ref,
        sourceRef: result.source_ref ?? result.locator?.source_ref,
        messageId: result.locator?.message_id ?? result.metadata?.message_id,
        turnId: result.locator?.turn_id ?? result.metadata?.turn_id,
        taskId: result.locator?.task_id ?? result.metadata?.task_id,
        workItemId: result.locator?.work_item_id ?? result.metadata?.work_item_id,
        eventSeq: result.locator?.event_seq,
      },
      createdAt: result.created_at ?? result.updated_at,
      kind: result.kind ?? "message",
      preview: result.preview ?? result.snippet ?? result.title ?? result.source_ref ?? "",
    })),
  };
}

function projectMemorySourceContent(response: MemorySourceContentDto): MemorySourceContent {
  return {
    kind: response.kind ?? "unknown",
    sourceRef: response.source_ref ?? "",
    title: response.title ?? response.source_ref ?? "Memory source",
    content: response.content ?? "",
    truncated: response.truncated ?? false,
    updatedAt: response.updated_at,
  };
}

function normalizeDriver(
  rawDriver: { kind: string; harness_profile?: string | null; role?: string | null } | null | undefined,
  runtimeModel: AgentRuntimeModelDto | null | undefined,
): AgentSummary["executionDriver"] {
  if (rawDriver != null) {
    const kind = typeof rawDriver.kind === "string" ? rawDriver.kind.trim() : "";
    if (kind === "acp" || kind === "native") {
      return {
        kind,
        harnessProfile: rawDriver.harness_profile ?? undefined,
        role: rawDriver.role ?? undefined,
      };
    }
    return { kind };
  }
  const runtimeKind = typeof runtimeModel?.kind === "string" ? runtimeModel.kind.trim() : "";
  if (runtimeKind === "acp" || runtimeKind === "native") {
    return { kind: runtimeKind };
  }
  if (runtimeKind) {
    return { kind: runtimeKind };
  }
  return undefined;
}

function normalizedDriverProfile(driver: AgentSummary["executionDriver"]): string | undefined {
  const profile = driver?.harnessProfile?.trim();
  return profile ? profile : undefined;
}

function isSourceDriverCompatible(
  sourceDriver: AgentSummary["executionDriver"],
  effectiveDriver: AgentSummary["executionDriver"],
): boolean {
  if (!effectiveDriver) return !sourceDriver;
  if (!sourceDriver) return true;
  if (sourceDriver.kind !== effectiveDriver.kind) return false;
  if (effectiveDriver.kind === "acp") {
    const sourceProfile = normalizedDriverProfile(sourceDriver);
    const effectiveProfile = normalizedDriverProfile(effectiveDriver);
    if (sourceProfile && effectiveProfile && sourceProfile !== effectiveProfile) {
      return false;
    }
  }
  return true;
}

function selectSourceModelGroup(
  source: { runtime_model?: AgentRuntimeModelDto | null; model?: AgentListModelDto | null } | undefined,
  driverKind: string | undefined,
): AgentListModelDto | undefined {
  if (!source) return undefined;
  if (driverKind === "native") {
    if (source.runtime_model?.kind === "native" && source.runtime_model.native != null) {
      return source.runtime_model.native;
    }
    return source.model ?? undefined;
  }
  return source.model ?? undefined;
}

export function projectAgent(entry: AgentListEntryDto, state?: AgentStateDto, brief?: BriefRecordDto, workItemRecords?: WorkItemDto[]): AgentSummary {
  const id = entry.identity?.agent_id ?? state?.agent?.agent?.id ?? "unknown-agent";
  const status = state?.agent?.agent?.status ?? entry.status ?? "unknown";
  // Legacy display field: identity visibility/ownership enums left the public
  // API surface, so the profile summary stays "public".
  const profile = "public";
  const name = entry.identity?.name ?? undefined;
  const canRename = entry.identity?.can_rename ?? undefined;
  const incarnation = entry.identity?.incarnation ?? state?.agent?.identity?.incarnation ?? undefined;
  const wsList = state?.workspace?.workspaces ?? [];
  const activeWs = wsList.find((w) => w.is_active);
  // Fallback to list entry's active_workspace_entry when state hasn't loaded yet.
  const listEntry = activeWs ? undefined : entry.active_workspace_entry;
  const workspaceSummary = activeWs
    ? projectWorkspaceFromInfo(activeWs)
    : listEntry
      ? projectWorkspaceFromListEntry(listEntry)
      : undefined;
  const workspace = workspaceSummary?.name
    ?? (activeWs ? activeWs.worktree?.branch ?? "not bound" : "not bound");
  const attachedWorkspaces = wsList.length > 0
    ? wsList.map((w) => ({
        workspaceId: w.workspace_id,
        name: w.workspace_alias ?? basename(w.workspace_anchor ?? w.workspace_id) ?? w.workspace_id,
        anchor: w.workspace_anchor ?? w.workspace_id,
        executionRootId: w.execution_root_id ?? undefined,
        repoName: w.repo_name ?? undefined,
      }))
    : [
        ...(workspaceSummary && listEntry?.workspace_id
          ? [{
              workspaceId: workspaceSummary.id,
              name: workspaceSummary.name,
              anchor: workspaceSummary.anchor,
              executionRootId: workspaceSummary.executionRootId,
            }]
          : []),
        ...(entry.attached_workspaces ?? []).map((w) => ({
          workspaceId: w.workspace_id,
          name: w.workspace_alias ?? basename(w.workspace_anchor || w.workspace_id) ?? w.workspace_id,
          anchor: w.workspace_anchor || w.workspace_id,
          repoName: w.repo_name ?? undefined,
        })),
      ];
  const currentWork = selectCurrentWork(workItemRecords ?? state?.work_items ?? [], state?.agent?.agent?.current_work_item_id);
  const workItems = selectWorkItems(workItemRecords ?? state?.work_items ?? [], state?.agent?.agent?.current_work_item_id);
  const tasks = projectTasks(state?.tasks ?? []);
  const pending = state?.session?.pending_count ?? entry.pending ?? 0;
  const activeTaskCount = state?.agent?.active_task_count ?? state?.tasks?.length ?? 0;
  const waitingCount = state?.agent.closure.waiting_reason || entry.waiting_reason ? 1 : 0;
  const posture = state?.agent?.scheduling_posture?.posture ?? entry.scheduling_posture?.posture ?? "unknown";
  const postureReason = state?.agent?.scheduling_posture?.reason ?? entry.scheduling_posture?.reason ?? "posture unavailable";
  const focusSummary = currentWork?.objective ?? postureReason;
  const stateAgentId = state?.agent?.identity?.agent_id ?? state?.agent?.agent?.id;
  const stateIncarnation = state?.agent?.identity?.incarnation;
  const entryAgentId = entry.identity?.agent_id;
  const entryIncarnation = entry.identity?.incarnation;
  const stateIdentityCompatible =
    state != null
    && (entryAgentId == null || stateAgentId == null || entryAgentId === stateAgentId)
    && (entryIncarnation == null || stateIncarnation == null || entryIncarnation === stateIncarnation);
  const stateSource = stateIdentityCompatible ? state?.agent : undefined;
  const stateDriver = stateSource
    ? normalizeDriver(stateSource.execution_driver, stateSource.runtime_model)
    : undefined;
  const entryDriver = normalizeDriver(entry.execution_driver, entry.runtime_model);
  const executionDriver = stateDriver ?? entryDriver;
  const stateModelCompatible = stateSource != null && isSourceDriverCompatible(stateDriver, executionDriver);
  const entryModelCompatible = isSourceDriverCompatible(entryDriver, executionDriver);
  const selectedModelGroup =
    (stateModelCompatible ? selectSourceModelGroup(stateSource, executionDriver?.kind) : undefined)
    ?? (entryModelCompatible ? selectSourceModelGroup(entry, executionDriver?.kind) : undefined);
  const rawModel =
    selectedModelGroup?.active_model?.trim()
    || selectedModelGroup?.effective_model?.trim()
    || undefined;
  const model = rawModel ?? (executionDriver?.kind === "native" ? "runtime default" : "");
  const modelSource = selectedModelGroup?.source;
  const modelSelection = selectedModelGroup?.effective_model;
  const runtimeDefaultModel = selectedModelGroup?.runtime_default_model;
  const modelReasoningEffort = selectedModelGroup?.override_reasoning_effort ?? undefined;
  const stateAcpModel = stateModelCompatible
    ? (stateSource.runtime_model?.kind === "acp" ? stateSource.runtime_model.acp : undefined)
      ?? stateSource.agent?.acp_model
      ?? undefined
    : undefined;
  const entryAcpModel =
    entryModelCompatible && entry.runtime_model?.kind === "acp"
      ? entry.runtime_model.acp ?? undefined
      : undefined;
  const acpModel =
    executionDriver?.kind === "acp"
      ? stateAcpModel ?? entryAcpModel
      : undefined;
  const lifecycle = stringifyLifecycle(state?.agent?.lifecycle ?? entry.lifecycle ?? status);
  const lifecycleHint = state?.agent?.lifecycle ?? (typeof entry.lifecycle === "object" ? entry.lifecycle : undefined);
  const currentRunId = state?.session?.current_run_id ?? entry.current_run_id ?? null;

  const lifecycleAttachment = entry.lifecycle_attachment;
  const directSupervisorAgentId = entry.direct_supervisor_agent_id;
  const rootSupervisorAgentId = entry.root_supervisor_agent_id;
  const operatorAttention = entry.operator_attention;
  const foldedSubagentCount = entry.folded_subagent_count;

  return {
    id,
    name,
    canRename,
    incarnation,
    ...(lifecycleAttachment !== undefined ? { lifecycleAttachment } : {}),
    ...(directSupervisorAgentId !== undefined ? { directSupervisorAgentId } : {}),
    ...(rootSupervisorAgentId !== undefined ? { rootSupervisorAgentId } : {}),
    ...(operatorAttention !== undefined ? { operatorAttention } : {}),
    ...(foldedSubagentCount !== undefined ? { foldedSubagentCount } : {}),
    badge: badgeFor(id),
    badgeHue: hueFor(id),
    profile,
    lifecycle: normalizeKebab(status),
    focusSummary,
    workspace,
    attention: attentionLabel(pending, waitingCount),
    model,
    modelSource,
    modelSelection,
    runtimeDefaultModel,
    modelReasoningEffort,
    modelServiceTier: selectedModelGroup?.effective_service_tier ?? undefined,
    modelServiceTierOverride: selectedModelGroup?.override_service_tier ?? undefined,
    executionDriver,
    acpModel,
    footer: `${lifecycle} · ${posture}`,
    acceptsInput: lifecycleHint?.accepts_external_messages !== false,
    inputDisabledReason: typeof lifecycleHint?.operator_hint === "string" ? lifecycleHint.operator_hint : undefined,
    subtitle: `${status} · ${workspace}`,
    lastBrief: brief?.text ?? "",
    lastTurnTime: formatTime(brief?.created_at ?? state?.agent?.agent?.last_brief_at),
    pending,
    activeTaskCount,
    activeWorkItemCount: state?.active_work_item_count,
    activeTimerCount: state?.active_timer_count,
    waitingCount,
    posture,
    postureReason,
    currentRunId,
    currentWorkItemId: state ? state.agent?.agent?.current_work_item_id ?? null : undefined,
    currentWork,
    providerCooldownWait: state?.agent.agent.provider_cooldown_wait ?? undefined,
    providerNeedsReview: state?.agent.agent.last_runtime_failure?.failure_artifact?.metadata?.provider_recovery === "needs_attention",
    workspaceSummary,
    attachedWorkspaces,
    tasks,
    timers: state?.timers,
    waits: state?.waits ?? [],
    waitingReason: state?.agent.closure.waiting_reason ?? (typeof entry.waiting_reason === "string" ? entry.waiting_reason : undefined),
    workItems,
  };
}

/** Handshake capability name for the authoritative roster snapshot. */
export const ROSTER_SNAPSHOT_CAPABILITY = "agents.roster-snapshot.v1";
export const PROJECTION_SNAPSHOT_CAPABILITY = "agents.projection-snapshot.v1";
export const PROJECTION_EFFECT_CAPABILITY = "events.projection-effect.v1";
export const ATOMIC_BRIEF_CREATED_EVENT_CAPABILITY = "briefs.atomic-created-event.v1";

export const REQUIRED_OBSERVER_SYNC_CAPABILITIES = [
  ROSTER_SNAPSHOT_CAPABILITY,
  PROJECTION_SNAPSHOT_CAPABILITY,
  PROJECTION_EFFECT_CAPABILITY,
  ATOMIC_BRIEF_CREATED_EVENT_CAPABILITY,
] as const;

export function assertObserverSyncCapabilities(capabilities: readonly string[]): void {
  const advertised = new Set(capabilities);
  const missing = REQUIRED_OBSERVER_SYNC_CAPABILITIES.filter(
    (capability) => !advertised.has(capability),
  );
  if (missing.length) {
    throw new Error(
      `This Web GUI requires the embedded daemon observer-sync contract; missing capabilities: ${missing.join(", ")}`,
    );
  }
}

/** One authoritative roster entry narrowed to the local list-entry shape. */
export interface RosterAgentEntry {
  agentId: string;
  entry: AgentListEntryDto;
  latestBriefPreview?: string;
  latestBriefAt?: string;
  eventWindow: {
    eventHeadSeq: number;
    oldestRetainedSeq: number;
  };
}

/** Narrow generated roster DTOs once, at the client boundary. */
export function rosterAgentEntries(snapshot: AgentRosterSnapshotDto): RosterAgentEntry[] {
  return snapshot.agents.flatMap((generated) => {
    const entry = generated.agent as AgentListEntryDto | undefined;
    const agentId = entry?.identity?.agent_id;
    if (!agentId) return [];
    return [{
      agentId,
      entry,
      latestBriefPreview: generated.latest_brief?.preview || undefined,
      latestBriefAt: generated.latest_brief?.created_at || undefined,
      eventWindow: {
        eventHeadSeq: generated.event_window.event_head_seq,
        oldestRetainedSeq: generated.event_window.oldest_retained_seq,
      },
    }];
  });
}

/**
 * Project authoritative roster entries to dashboard agent summaries. The
 * roster entry carries the same list-entry shape as /agents/list plus a
 * latest-Brief preview used for the roster line.
 */
export function projectRosterAgents(snapshot: AgentRosterSnapshotDto): AgentSummary[] {
  return rosterAgentEntries(snapshot).flatMap(({ entry, latestBriefPreview, latestBriefAt }) => {
    const projected = projectAgent(entry);
    return [{
      ...projected,
      lastBrief: latestBriefPreview || projected.lastBrief,
      ...(latestBriefAt ? { latestBriefAt } : {}),
    }];
  });
}

function formatWorkspaceModeDisplay(
  intent?: string | null,
  exclusive?: boolean | null,
  accessMode?: string | null,
): string | undefined {
  if (intent && exclusive === false) {
    return `${intent} (non-exclusive)`;
  }
  if (accessMode) {
    return `legacy:${accessMode}`;
  }
  return intent ?? undefined;
}

function projectWorkspaceFromInfo(ws: AgentStateDto["workspace"]["workspaces"][number]): WorkspaceSummary {
  const anchor = ws.workspace_anchor ?? ws.execution_root ?? ws.cwd ?? "—";
  const name = ws.workspace_alias ?? basename(anchor) ?? ws.workspace_id ?? "not bound";
  const wt = ws.worktree;
  return {
    id: ws.workspace_id,
    name,
    anchor,
    executionRootId: ws.execution_root_id ?? undefined,
    projectionKind: ws.projection_kind ?? undefined,
    intent: ws.intent ?? undefined,
    exclusive: ws.exclusive ?? undefined,
    effectiveAccess: ws.effective_access ?? undefined,
    accessMode: formatWorkspaceModeDisplay(ws.intent, ws.exclusive, ws.access_mode),
    executionRoot: ws.execution_root ?? undefined,
    cwd: ws.cwd ?? undefined,
    worktree: wt
      ? {
          branch: wt.branch ?? undefined,
          path: wt.path ?? undefined,
          originalBranch: wt.original_branch ?? undefined,
          originalCwd: wt.original_cwd ?? undefined,
        }
      : undefined,
  };
}

function projectWorkspaceFromListEntry(entry: NonNullable<AgentListEntryDto["active_workspace_entry"]>): WorkspaceSummary {
  const metadata = entry.projection_metadata;
  const anchor = entry.workspace_anchor ?? entry.execution_root ?? entry.cwd ?? "—";
  const name = entry.workspace_alias ?? basename(anchor) ?? entry.workspace_id ?? "not bound";
  return {
    id: entry.workspace_id ?? "not bound",
    name,
    anchor,
    executionRootId: entry.execution_root_id,
    projectionKind: entry.projection_kind,
    intent: entry.intent ?? undefined,
    exclusive: entry.exclusive ?? undefined,
    effectiveAccess: entry.effective_access ?? undefined,
    accessMode: formatWorkspaceModeDisplay(entry.intent, entry.exclusive, entry.access_mode),
    executionRoot: entry.execution_root,
    cwd: entry.cwd,
    worktree: metadata?.worktree_branch || metadata?.worktree_path
      ? {
          branch: metadata?.worktree_branch,
          path: metadata?.worktree_path,
          originalBranch: undefined,
          originalCwd: undefined,
        }
      : undefined,
  };
}

function basename(path: string): string | undefined {
  const normalized = path.replace(/\/+$/, "");
  if (!normalized || normalized === "—") return undefined;
  return normalized.split("/").pop();
}

function projectTasks(tasks: (NonNullable<AgentStateDto["tasks"]>[number] & { target?: TaskTargetRef | null })[]): TaskSummary[] {
  return tasks
    .filter((task) => task.id)
    .map((task) => ({
      id: task.id,
      kind: task.kind,
      status: task.status,
      summary: task.summary ?? task.id,
      workItemId: task.work_item_id ?? undefined,
      createdAt: task.created_at,
      updatedAt: task.updated_at,
      target: task.target,
    }));
}

function sortableTime(value: string | undefined): number {
  if (!value) return 0;
  const time = new Date(value).getTime();
  return Number.isNaN(time) ? 0 : time;
}

export function projectModelOptions(response: RuntimeModelsDto): RuntimeModelOption[] {
  const optionsByRoute = new Map<string, RuntimeModelOption>();
  for (const option of projectAvailableModels(response.available_models ?? [])) {
    optionsByRoute.set(option.routeRef, option);
  }

  for (const entry of response.model_availability ?? []) {
    if (!entry.model) continue;
    const provider = entry.provider ?? entry.model.split("/")[0] ?? "unknown";
    const providerFamily = entry.provider_family ?? provider;
    const endpoint = entry.endpoint ?? "default";
    const routeRef = modelRouteRef(entry.model, providerFamily, endpoint);
    const existing = optionsByRoute.get(routeRef);
    const retryableFailure = entry.available === false && entry.failure_disposition === "retryable";
    optionsByRoute.set(routeRef, {
      model: entry.model,
      routeRef,
      provider,
      providerFamily,
      endpoint,
      routeProvider: entry.route_provider ?? provider,
      displayName: entry.display_name ?? existing?.displayName ?? entry.model,
      available: retryableFailure ? true : (entry.available ?? existing?.available ?? false),
      unavailableReason: retryableFailure ? undefined : entry.unavailable_reason,
      availabilityWarning: retryableFailure ? (entry.unavailable_reason ?? entry.failure_kind) : undefined,
      decisionCapable: entry.resolved_capabilities?.decision_capable
        ?? entry.policy?.decision_capable
        ?? existing?.decisionCapable
        ?? false,
      decisionProtocol: entry.policy?.decision_protocol ?? existing?.decisionProtocol,
      supportsImageInput: entry.policy?.capabilities?.image_input ?? existing?.supportsImageInput ?? false,
      supportsImageGeneration: entry.policy?.capabilities?.image_generation ?? existing?.supportsImageGeneration ?? false,
      viewImageSelectable: entry.media?.view_image?.call_selectable ?? existing?.viewImageSelectable,
      generateImageSelectable: entry.media?.generate_image?.call_selectable ?? existing?.generateImageSelectable,
      serviceTierOptions: serviceTierOptions(entry),
      supportsReasoningEffort: supportsReasoningEffort(entry) || (existing?.supportsReasoningEffort ?? false),
      reasoningEffortOptions: reasoningEffortOptions(entry).length
        ? reasoningEffortOptions(entry)
        : (existing?.reasoningEffortOptions ?? []),
    });
  }

  return [...optionsByRoute.values()].sort(compareModelOptions);
}

function projectAvailableModels(
  entries: Array<string | RuntimeAvailableModelDto>,
): RuntimeModelOption[] {
  return entries
    .map((entry): RuntimeModelOption | undefined => {
      const model = typeof entry === "string" ? entry : entry.model;
      if (!model) return undefined;
      const provider = typeof entry === "string" ? (model.split("/")[0] ?? "unknown") : (entry.provider ?? model.split("/")[0] ?? "unknown");
      const providerFamily = typeof entry === "string" ? provider : (entry.provider_family ?? provider);
      const endpoint = typeof entry === "string" ? "default" : (entry.endpoint ?? "default");
      return {
        model,
        routeRef: modelRouteRef(model, providerFamily, endpoint),
        provider,
        providerFamily,
        endpoint,
        routeProvider: typeof entry === "string" ? provider : (entry.route_provider ?? provider),
        displayName: typeof entry === "string" ? model : (entry.display_name ?? model),
        available: true,
        decisionCapable: typeof entry === "string" ? false : (entry.policy?.decision_capable ?? false),
        decisionProtocol: typeof entry === "string" ? undefined : entry.policy?.decision_protocol,
        supportsImageInput: typeof entry === "string" ? false : (entry.capabilities?.image_input ?? false),
        supportsImageGeneration: typeof entry === "string" ? false : (entry.capabilities?.image_generation ?? false),
        serviceTierOptions: typeof entry === "string" ? [] : serviceTierOptions(entry),
        supportsReasoningEffort: typeof entry === "string" ? false : supportsReasoningEffort(entry),
        reasoningEffortOptions: typeof entry === "string" ? [] : reasoningEffortOptions(entry),
      };
    })
    .filter((entry): entry is RuntimeModelOption => Boolean(entry));
}

function modelRouteRef(model: string, providerFamily: string, endpoint: string): string {
  const separator = model.indexOf("/");
  if (separator > 0 && model.slice(0, separator).includes("@")) return model;
  const modelName = separator >= 0 ? model.slice(separator + 1) : model;
  return `${providerFamily}@${endpoint}/${modelName}`;
}

function serviceTierOptions(entry: ModelAvailabilityDto | RuntimeAvailableModelDto): string[] {
  const contracts = entry.resolved_capabilities?.endpoint?.accepted_parameters ?? entry.parameter_contracts ?? [];
  return contracts.find((parameter) => parameter.name === "service_tier")?.allowed_values ?? [];
}

function supportsReasoningEffort(entry: ModelAvailabilityDto | RuntimeAvailableModelDto): boolean {
  if (entry.policy?.reasoning_effort_options) {
    return entry.policy.reasoning_effort_options.length > 0;
  }
  return (
    entry.policy?.supported_parameters?.includes("reasoning_effort") ||
    ("supported_parameters" in entry && entry.supported_parameters?.includes("reasoning_effort")) ||
    entry.policy?.capabilities?.supports_reasoning ||
    entry.policy?.capabilities?.reasoning_summaries ||
    ("capabilities" in entry && entry.capabilities?.supports_reasoning) ||
    ("capabilities" in entry && entry.capabilities?.reasoning_summaries) ||
    false
  );
}

function reasoningEffortOptions(entry: ModelAvailabilityDto | RuntimeAvailableModelDto): string[] {
  if (entry.policy?.reasoning_effort_options) {
    return entry.policy.reasoning_effort_options;
  }
  return supportsReasoningEffort(entry) ? ["low", "medium", "high"] : [];
}

function compareModelOptions(left: RuntimeModelOption, right: RuntimeModelOption): number {
  if (left.available !== right.available) return left.available ? -1 : 1;
  const provider = left.provider.localeCompare(right.provider);
  if (provider !== 0) return provider;
  return left.displayName.localeCompare(right.displayName);
}

function selectCurrentWork(
  workItems: readonly WorkItemTransportDto[],
  currentWorkItemId?: string | null,
): WorkItemSummary | undefined {
  if (!currentWorkItemId) return undefined;
  const selected = workItems.find((item) => item.id === currentWorkItemId);
  if (!selected) return undefined;
  return projectWorkItem(selected, currentWorkItemId);
}

function projectWorkItems(
  workItems: readonly WorkItemTransportDto[],
): WorkItemSummary[] {
  return selectWorkItems(workItems);
}

function projectWorkItem(workItem: WorkItemTransportDto | undefined, currentWorkItemId?: string | null): WorkItemSummary | undefined {
  if (!workItem?.id) return undefined;
  const detail = "plan_artifact" in workItem ? workItem : undefined;
  const planArtifact = detail?.plan_artifact;
  const todoList = detail?.todo_list ??
    ("current_todo" in workItem && workItem.current_todo ? [workItem.current_todo] : []);
  const workRefs = detail?.work_refs ?? [];
  return {
    id: workItem.id,
    objective: workItem.objective ?? workItem.id,
    state: workItem.state ?? "unknown",
    readiness: "readiness" in workItem ? workItem.readiness : undefined,
    schedulingState: "scheduling_state" in workItem ? workItem.scheduling_state : undefined,
    focus: "focus" in workItem ? workItem.focus : undefined,
    planStatus: workItem.plan_status,
    current: workItem.id === currentWorkItemId,
    revision: workItem.revision,
    createdAt: workItem.created_at,
    updatedAt: workItem.updated_at,
    blockedBy: workItem.blocked_by ?? undefined,
    recheckAt: workItem.recheck_at ?? undefined,
    resultBriefId: workItem.result_brief_id ?? undefined,
    resultSummary: workItem.result_summary ?? undefined,
    planArtifact: planArtifact
      ? {
          path: planArtifact.path,
          relativePath: planArtifact.relative_path,
          workspaceAlias: planArtifact.workspace_alias ?? undefined,
          workspaceId: planArtifact.workspace_id,
          hash: planArtifact.hash,
          preview: planArtifact.preview,
          previewComplete: planArtifact.preview_complete,
          updatedAt: planArtifact.updated_at,
        }
      : undefined,
    todoList: todoList
      .filter((item) => item.text)
      .map((item) => ({
        text: item.text ?? "",
        state: item.state ?? "unknown",
      })),
    workRefs: workRefs
      .filter((item) => item.ref)
      .map((item) => ({
        kind: item.kind ?? "other",
        ref: item.ref ?? "",
        title: item.title ?? undefined,
        reason: item.reason,
        status: item.status,
        lastSeenAt: item.last_seen_at,
      })),
  };
}

function selectWorkItems(
  workItems: readonly WorkItemTransportDto[],
  currentWorkItemId?: string | null,
): WorkItemSummary[] {
  return workItems
    .map((item) => projectWorkItem(item, currentWorkItemId))
    .filter((item): item is WorkItemSummary => Boolean(item))
    .sort((left, right) => {
      if (left.current !== right.current) return left.current ? -1 : 1;
      const leftTime = left.updatedAt ? Date.parse(left.updatedAt) : 0;
      const rightTime = right.updatedAt ? Date.parse(right.updatedAt) : 0;
      if (leftTime !== rightTime) return rightTime - leftTime;
      return left.objective.localeCompare(right.objective);
    });
}

function asRecord(value: unknown): Record<string, unknown> | undefined {
  return typeof value === "object" && value !== null ? (value as Record<string, unknown>) : undefined;
}

function stringValue(value: unknown): string | undefined {
  return typeof value === "string" && value.trim() ? value : undefined;
}

export class RuntimeHttpError extends Error {
  readonly status: number;
  readonly code?: string;
  readonly hint?: string;
  readonly context?: Record<string, string>;
  readonly retryAfterSeconds?: number;
  /**
   * Known rich cursor extensions from `cursor_not_found` bodies (S2): the
   * recovery layer uses them to distinguish a retained-prefix gap from an
   * epoch change.
   */
  readonly cursorExtensions?: {
    afterSeq?: number;
    eventLogEpoch?: string;
    oldestRetainedSeq?: number | null;
    eventHeadSeq?: number;
  };

  constructor(
    method: string,
    path: string,
    status: number,
    reason?: string,
    code?: string,
    hint?: string,
    context?: Record<string, string>,
    retryAfterSeconds?: number,
    cursorExtensions?: RuntimeHttpError["cursorExtensions"],
  ) {
    super(reason ? `${method} ${path} failed with ${status}: ${reason}` : `${method} ${path} failed with ${status}`);
    this.name = "RuntimeHttpError";
    this.status = status;
    this.code = code;
    this.hint = hint;
    this.context = context;
    this.retryAfterSeconds = retryAfterSeconds;
    this.cursorExtensions = cursorExtensions;
  }
}

async function httpRequestError(
  method: string, path: string, response: Pick<Response, "status" | "headers" | "json">,
): Promise<RuntimeHttpError> {
  const envelope = await readErrorEnvelope(response);
  return new RuntimeHttpError(
    method,
    path,
    response.status,
    envelope?.error,
    envelope?.code,
    envelope?.hint,
    envelope?.context,
    parseRetryAfterSeconds(response),
    envelope?.extensions,
  );
}

/** Parse the delta-seconds form of the Retry-After response header. */
function parseRetryAfterSeconds(response: Pick<Response, "headers">): number | undefined {
  const raw = response.headers.get("retry-after");
  if (!raw) return undefined;
  const seconds = Number(raw.trim());
  return Number.isFinite(seconds) && seconds >= 0 ? seconds : undefined;
}

/** Server retry hint carried by the response (Retry-After), in milliseconds. */
export function httpRetryAfterMs(error: unknown): number | undefined {
  if (error instanceof RuntimeHttpError && error.retryAfterSeconds != null) {
    return Math.ceil(error.retryAfterSeconds * 1000);
  }
  return undefined;
}

async function readErrorEnvelope(
  response: Pick<Response, "headers" | "json">,
): Promise<
  | {
      error?: string;
      code?: string;
      hint?: string;
      context?: Record<string, string>;
      extensions?: RuntimeHttpError["cursorExtensions"];
    }
  | undefined
> {
  const contentType = response.headers.get("content-type") ?? "";
  if (!contentType.includes("application/json")) return undefined;
  try {
    const value = await response.json();
    const record = asRecord(value);
    if (!record) return undefined;
    const numberValue = (input: unknown): number | undefined =>
      typeof input === "number" && Number.isFinite(input) ? input : undefined;
    const extensions: RuntimeHttpError["cursorExtensions"] = {
      afterSeq: numberValue(record.after_seq),
      eventLogEpoch: stringValue(record.event_log_epoch),
      oldestRetainedSeq:
        record.oldest_retained_seq == null ? null : numberValue(record.oldest_retained_seq),
      eventHeadSeq: numberValue(record.event_head_seq),
    };
    const hasExtensions = Object.values(extensions).some((entry) => entry !== undefined);
    return {
      error: stringValue(record.error),
      code: stringValue(record.code),
      hint: stringValue(record.hint),
      context:
        typeof record.context === "object" && record.context !== null
          ? Object.fromEntries(
              Object.entries(record.context).flatMap(([key, value]) =>
                typeof value === "string" ? [[key, value]] : [],
              ),
            )
          : undefined,
      extensions: hasExtensions ? extensions : undefined,
    };
  } catch {
    return undefined;
  }
}

/** True when the remote rejected the request's authorization. */
export function isAuthRequiredError(error: unknown): boolean {
  return error instanceof RuntimeHttpError && error.code === "auth_required";
}

/**
 * True when the remote rejected the request's authorization outright
 * (401/403, with or without a machine-readable code). Unlike
 * {@link isAuthRequiredError} this also covers proxies and gateways that
 * answer without a JSON error envelope.
 */
export function isAuthRejectionError(error: unknown): boolean {
  return error instanceof RuntimeHttpError
    && (error.status === 401 || error.status === 403 || error.code === "auth_required");
}

export function isProjectionBusyError(error: unknown): boolean {
  return error instanceof RuntimeHttpError && error.status === 429 && error.code === "projection_busy";
}

/**
 * True when an event page or per-Agent stream stopped because an event the
 * daemon cannot safely classify belongs to this agent (#5808). This is a
 * distinct non-success contract: it is not cursor expiry, and it must not be
 * treated as a global connection failure. Consumers keep the last safe
 * cursor, surface a per-agent diagnostic, and retry from the same position.
 */
export function isUnsafeEventGapError(error: unknown): boolean {
  return error instanceof RuntimeHttpError && error.code === "unsafe_event_gap";
}

/** True when the request failed with HTTP 404 (resource missing or removed). */
export function isHttpNotFoundError(error: unknown): boolean {
  return error instanceof RuntimeHttpError && error.status === 404;
}

/** True when the snapshot target agent is unknown or not a member. */
export function isSnapshotAgentMissingError(error: unknown): boolean {
  return error instanceof RuntimeHttpError && error.status === 404;
}

/** Extract a rich cursor_not_found payload, when the error carries one. */
export function cursorNotFoundPayload(
  error: unknown,
):
  | {
      afterSeq: number;
      eventLogEpoch: string;
      oldestRetainedSeq: number;
      eventHeadSeq: number;
    }
  | undefined {
  if (!(error instanceof RuntimeHttpError) || error.code !== "cursor_not_found") return undefined;
  const extensions = error.cursorExtensions;
  if (
    !extensions ||
    extensions.afterSeq == null ||
    !extensions.eventLogEpoch ||
    extensions.eventHeadSeq == null
  ) {
    return undefined;
  }
  return {
    afterSeq: extensions.afterSeq,
    eventLogEpoch: extensions.eventLogEpoch,
    oldestRetainedSeq: extensions.oldestRetainedSeq ?? 0,
    eventHeadSeq: extensions.eventHeadSeq,
  };
}

function buildDisconnectedBootstrap(
  baseUrl: string | undefined,
  error: string,
  mode: "local" | "remote" = "local",
  hasToken = false,
  authRequired = false,
): RuntimeBootstrap {
  return {
    attentionCount: 0,
    connection: {
      source: "fixture",
      mode,
      baseUrl,
      hasToken,
      authRequired,
      error,
      summary: baseUrl ? `${baseUrl} unavailable` : "Holon API unavailable",
    },
    metrics: buildMetrics(0, 0, 0, 0),
    agents: [],
  };
}

function buildMetrics(agentCount: number, attentionCount: number, activeTaskCount: number, currentWorkCount: number): DashboardMetric[] {
  return [
    { label: "dashboard.agents", value: String(agentCount) },
    { label: "dashboard.needsAttention", value: String(attentionCount), tone: attentionCount > 0 ? "attention" : "muted" },
    { label: "dashboard.activeTasks", value: String(activeTaskCount), tone: activeTaskCount > 0 ? "attention" : "muted" },
    { label: "dashboard.currentWork", value: String(currentWorkCount) },
  ];
}

function normalizeBaseUrl(value: string | undefined): string | undefined {
  const trimmed = value?.trim();
  if (!trimmed) return undefined;
  const base = trimmed.replace(/\/+$/, "");
  return base.endsWith("/api") ? base : `${base}/api`;
}

export function authorizationHeaders(token: string | undefined): Record<string, string> {
  const trimmed = token?.trim();
  return trimmed ? { Authorization: `Bearer ${trimmed}` } : {};
}

function compactJoin(parts: Array<string | undefined | null>): string {
  return parts.filter(Boolean).join(" · ") || "public";
}

function badgeFor(id: string): string {
  const words = id.split(/[-_]/).filter(Boolean);
  return (words.length > 1 ? words.map((word) => word[0]).join("") : id.slice(0, 3)).slice(0, 4).toUpperCase();
}

/**
 * Deterministic hue (0-360) from agent id for avatar color.
 * Uses a curated palette of 20 evenly-spaced hues with controlled
 * saturation/lightness so white text stays readable (WCAG AA).
 */
function hueFor(id: string): number {
  let hash = 0;
  for (let i = 0; i < id.length; i++) {
    hash = ((hash << 5) - hash + id.charCodeAt(i)) | 0;
  }
  const palette = [0, 18, 35, 52, 90, 130, 160, 175, 190, 205, 220, 240, 260, 275, 290, 310, 325, 340, 355, 8];
  return palette[Math.abs(hash) % palette.length];
}

function attentionLabel(pending: number, waiting: number): string {
  if (pending > 0 && waiting > 0) return `${pending} pending · ${waiting} waiting`;
  if (pending > 0) return `${pending} pending`;
  if (waiting > 0) return `${waiting} waiting`;
  return "none";
}

function stringifyLifecycle(value: string | Record<string, unknown>): string {
  if (typeof value === "string") return value;
  return Object.keys(value)[0] ?? "unknown";
}

function normalizeKebab(value: string): string {
  return value.replace(/_/g, "-");
}

function formatTime(value: string | null | undefined): string {
  if (!value) return "—";
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return "—";
  return new Intl.DateTimeFormat(undefined, { hour: "2-digit", minute: "2-digit" }).format(date);
}
