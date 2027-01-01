use crate::http::connector_packages::{
    CatalogListResponse, PackageExportResponse, PackageImportRequest, PackageImportResponse,
    PackageInstallRequest, PackageInstallResponse, PackageListResponse,
    PackageOAuthAuthCodeCapabilitiesResponse, PackageOAuthAuthCodeCompleteRequest,
    PackageOAuthAuthCodeCompleteResponse, PackageOAuthAuthCodeStartRequest,
    PackageOAuthAuthCodeStartResponse, PackageOAuthDeviceCancelResponse,
    PackageOAuthDeviceCapabilitiesResponse, PackageOAuthDeviceStartRequest,
    PackageOAuthDeviceStartResponse, PackageSwitchRequest, PackageSwitchResponse,
    PackageUninstallResponse,
};
use crate::http::connectors::{
    ConnectorBindingRemoveRequest, ConnectorBindingRemoveResponse, ConnectorBindingUpsertRequest,
    ConnectorBindingWriteResponse, ConnectorDefinitionListResponse,
    ConnectorDefinitionRemoveResponse, ConnectorDefinitionShowResponse,
    ConnectorDefinitionWriteResponse, ConnectorEnabledRequest, ConnectorLaunchApprovalRequest,
    ConnectorNormalizeResponse, ConnectorSyncRequest, ConnectorSyncResponse,
};
use crate::http::inbox::{
    InboxAckRequest, InboxAckResponse, InboxAgentStatus, InboxBusinessKeyPage, InboxContextWindow,
    InboxDetailRequest, InboxEntryDetail, InboxReadPage, InboxReadRequest,
};
use crate::http::{
    AgentCleanupPreflightResponse, AgentDeletionListResponse, AgentDeletionRecordResponse,
    AgentDeletionResolveResponse, AgentDeletionResponse, AgentDeletionStatusResponse,
    AuthMethodResponse, BatchGetBriefsRequest, BatchGetMessagesRequest,
    BatchGetTranscriptEntriesRequest, CancelTimerRequest, CompleteWorkItemRequest,
    ControlPromptRequest, ConversationActivityResponse, ConversationLocateRequest,
    ConversationLocateResponse, ConversationReadQuery, ConversationShadowQuery,
    ConversationStreamMessage, ConversationSummaryResponse, CreateContentReportRequest,
    CreateContentReportResponse, CreateTimerRequest, CurrentUserResponse, DeleteAgentRequest,
    DeletionPolicyMigrationPreflightResponse, DesktopCapabilities, DeviceLoginCancelRequest,
    DeviceLoginCancelResponse, DeviceLoginDecisionRequest, DeviceLoginDecisionResponse,
    DeviceLoginLookupRequest, DeviceLoginLookupResponse, DeviceLoginPollRequest,
    DeviceLoginStartRequest, DeviceLoginStartResponse, EnqueueResponse,
    ExternalTriggerEnsureResponse, ExternalTriggerListResponse, ExternalTriggerRevokeRequest,
    ExternalTriggerRevokeResponse, ForceDeletePreviewResponse, HandshakeResponse,
    MarkBriefReadRequest, MemoryGetRequest, ModelConfigMigrationRequest, NativeSessionResponse,
    PairingIssueResponse, PairingRedeemRequest, PickWorkItemRequest, PickWorkItemResponse,
    ResolveAgentDeletionRequest, ResolveFileReferencesRequest, ResolveFileReferencesResponse,
    RevealFileRequest, RuntimeConfigReadResponse, RuntimeConfigUpdateRequest,
    RuntimeConfigUpdateResponse, RuntimeDecisionTestRequest, RuntimeDecisionTestResponse,
    SearchRequest, SearchResponse, SessionExchangeRequest, SessionResponse, TailscaleServeStatus,
    UpdateWorkItemRequest, CONVERSATION_SHADOW_DEFAULT_LIMIT,
};
use holon_client::wire::{
    AckDeadLetterRequest, DiscardQueueMessageRequest, DiscardQueueMessageResponse,
    InjectQueueMessageRequest, InjectQueueMessageResponse, PromoteQueueMessageResponse,
    QueueDispositionsPage, QueueMessageInspection, QueueMessageSummary, QueueMessagesPage,
    SetRuntimeCredentialRequest,
};
use holon_server::openapi::{
    component_schema, component_schema_with_refs, error_response_schema, ConversationShadowLimits,
};
use serde_json::{json, Map, Value};

use holon_runtime::{
    diagnostics::PerformanceDiagnosticsSnapshot,
    domain::conversation::ConversationShadowDiagnostics,
    http_dto::{AgentStateSnapshotDto, SlimTaskDto, SlimWorkItemDto, TaskRecordDto},
    memory::MemoryGetResult,
    model_config_migration::ModelConfigMigrationReport,
    observability::{RecentTrace, RecentTraceSummary},
    runtime::{SchedulerRepairInspection, SchedulerRepairRequest, SchedulerRepairResult},
    runtime_db::input_withdrawal::InputWithdrawal,
    runtime_db::turn_content_deletion::{TurnContentDeletion, TurnContentDeletionPreview},
    types::{
        AddSkillRequest, AgentListEntry, BriefRecord, CheckSkillRequest, ReconcileSkillRequest,
        RefreshCatalogRequest, SyncTemplateRemoteSourcesRequest, TaskInputResult, TaskOutputResult,
        TaskStatusSnapshot, TaskStopResult, TimerContentPatch, TimerRecord, ToolExecutionRecord,
        WorkItemRecord,
    },
};

pub fn generate_openapi_json() -> Value {
    holon_server::openapi::generate(
        holon_runtime::PRODUCT_VERSION,
        component_schemas(),
        ConversationShadowLimits {
            default: CONVERSATION_SHADOW_DEFAULT_LIMIT,
            maximum: holon_runtime::runtime_db::conversation::MAX_CONVERSATION_SHADOW_TURNS,
        },
    )
}

fn component_schemas() -> Map<String, Value> {
    let request_schema = json!({
        "type": "object",
        "description": "Baseline request DTO schema. Per-field schemas will be tightened as HTTP envelope and DTO contracts stabilize.",
        "additionalProperties": true
    });
    let mut schemas = serde_json::Map::new();
    schemas.insert("JsonValue".into(), json!({
        "description": "Arbitrary JSON value. Used as a conservative baseline for routes whose DTO is not yet stabilized."
    }));
    schemas.insert("ErrorResponse".into(), error_response_schema());
    schemas.insert(
        "WorkspaceListResponse".into(),
        component_schema::<holon_client::wire::WorkspaceListResponse>(),
    );
    schemas.insert(
        "RepairWorkspaceRequest".into(),
        component_schema::<holon_client::wire::RepairWorkspaceRequest>(),
    );
    schemas.insert(
        "WorkspaceRepairResponse".into(),
        component_schema::<holon_client::wire::WorkspaceRepairResponse>(),
    );
    schemas.insert(
        "SwitchWorkspaceRequest".into(),
        component_schema::<holon_client::wire::SwitchWorkspaceRequest>(),
    );
    schemas.insert(
        "CreateWorktreeRequest".into(),
        component_schema::<holon_client::wire::CreateWorktreeRequest>(),
    );
    schemas.insert(
        "RemoveWorktreeRequest".into(),
        component_schema::<holon_client::wire::RemoveWorktreeRequest>(),
    );
    schemas.insert(
        "WorkspaceStateResult".into(),
        component_schema::<holon_domain::WorkspaceStateResult>(),
    );
    schemas.insert(
        "SwitchWorkspaceResult".into(),
        component_schema::<holon_domain::SwitchWorkspaceResult>(),
    );
    schemas.insert(
        "CreateWorktreeResult".into(),
        component_schema::<holon_domain::CreateWorktreeResult>(),
    );
    schemas.insert(
        "RemoveWorktreeResult".into(),
        component_schema::<holon_domain::RemoveWorktreeResult>(),
    );
    schemas.insert(
        "WorkspaceReconcileRequest".into(),
        component_schema::<holon_domain::WorkspaceReconcileRequest>(),
    );
    schemas.insert(
        "WorkspaceReconcileReport".into(),
        component_schema::<holon_domain::WorkspaceReconcileReport>(),
    );
    schemas.insert(
        "InboxNotificationList".into(),
        component_schema::<crate::http::InboxNotificationList>(),
    );
    schemas.insert(
        "ConnectorInstanceConfigFile".into(),
        component_schema::<crate::config::ConnectorInstanceConfigFile>(),
    );
    schemas.insert(
        "ConnectorCatalogListResponse".into(),
        component_schema::<CatalogListResponse>(),
    );
    schemas.insert(
        "ConnectorPackageInstallRequest".into(),
        component_schema::<PackageInstallRequest>(),
    );
    schemas.insert(
        "ConnectorPackageImportRequest".into(),
        component_schema::<PackageImportRequest>(),
    );
    schemas.insert(
        "ConnectorPackageImportResponse".into(),
        component_schema::<PackageImportResponse>(),
    );
    schemas.insert(
        "ConnectorPackageExportResponse".into(),
        component_schema::<PackageExportResponse>(),
    );
    schemas.insert(
        "ConnectorPackageOAuthAuthCodeCapabilitiesResponse".into(),
        component_schema::<PackageOAuthAuthCodeCapabilitiesResponse>(),
    );
    schemas.insert(
        "ConnectorPackageOAuthAuthCodeStartRequest".into(),
        component_schema::<PackageOAuthAuthCodeStartRequest>(),
    );
    schemas.insert(
        "ConnectorPackageOAuthAuthCodeStartResponse".into(),
        component_schema::<PackageOAuthAuthCodeStartResponse>(),
    );
    schemas.insert(
        "ConnectorPackageOAuthAuthCodeCompleteRequest".into(),
        component_schema::<PackageOAuthAuthCodeCompleteRequest>(),
    );
    schemas.insert(
        "ConnectorPackageOAuthAuthCodeCompleteResponse".into(),
        component_schema::<PackageOAuthAuthCodeCompleteResponse>(),
    );
    schemas.insert(
        "ConnectorPackageOAuthDeviceCapabilitiesResponse".into(),
        component_schema::<PackageOAuthDeviceCapabilitiesResponse>(),
    );
    schemas.insert(
        "ConnectorPackageOAuthDeviceStartRequest".into(),
        component_schema::<PackageOAuthDeviceStartRequest>(),
    );
    schemas.insert(
        "ConnectorPackageOAuthDeviceStartResponse".into(),
        component_schema::<PackageOAuthDeviceStartResponse>(),
    );
    schemas.insert(
        "ConnectorPackageOAuthDeviceCancelResponse".into(),
        component_schema::<PackageOAuthDeviceCancelResponse>(),
    );
    schemas.insert(
        "ConnectorPackageInstallResponse".into(),
        component_schema::<PackageInstallResponse>(),
    );
    schemas.insert(
        "ConnectorPackageListResponse".into(),
        component_schema::<PackageListResponse>(),
    );
    schemas.insert(
        "ConnectorPackageUninstallResponse".into(),
        component_schema::<PackageUninstallResponse>(),
    );
    schemas.insert(
        "ConnectorPackageSwitchRequest".into(),
        component_schema::<PackageSwitchRequest>(),
    );
    schemas.insert(
        "ConnectorPackageSwitchResponse".into(),
        component_schema::<PackageSwitchResponse>(),
    );
    schemas.insert(
        "ConnectorDefinitionListResponse".into(),
        component_schema::<ConnectorDefinitionListResponse>(),
    );
    schemas.insert(
        "ConnectorDefinitionShowResponse".into(),
        component_schema::<ConnectorDefinitionShowResponse>(),
    );
    schemas.insert(
        "ConnectorDefinitionWriteResponse".into(),
        component_schema::<ConnectorDefinitionWriteResponse>(),
    );
    schemas.insert(
        "ConnectorDefinitionRemoveResponse".into(),
        component_schema::<ConnectorDefinitionRemoveResponse>(),
    );
    schemas.insert(
        "ConnectorEnabledRequest".into(),
        component_schema::<ConnectorEnabledRequest>(),
    );
    schemas.insert(
        "ConnectorLaunchApprovalRequest".into(),
        component_schema::<ConnectorLaunchApprovalRequest>(),
    );
    schemas.insert(
        "ConnectorBindingUpsertRequest".into(),
        component_schema::<ConnectorBindingUpsertRequest>(),
    );
    schemas.insert(
        "ConnectorBindingRemoveRequest".into(),
        component_schema::<ConnectorBindingRemoveRequest>(),
    );
    schemas.insert(
        "ConnectorBindingWriteResponse".into(),
        component_schema::<ConnectorBindingWriteResponse>(),
    );
    schemas.insert(
        "ConnectorBindingRemoveResponse".into(),
        component_schema::<ConnectorBindingRemoveResponse>(),
    );
    schemas.insert(
        "ConnectorSyncRequest".into(),
        component_schema::<ConnectorSyncRequest>(),
    );
    schemas.insert(
        "ConnectorSyncResponse".into(),
        component_schema::<ConnectorSyncResponse>(),
    );
    schemas.insert(
        "ConnectorNormalizeResponse".into(),
        component_schema::<ConnectorNormalizeResponse>(),
    );
    schemas.insert(
        "HandshakeResponse".into(),
        component_schema_with_refs::<HandshakeResponse>(),
    );
    schemas.insert(
        "CreateContentReportRequest".into(),
        component_schema::<CreateContentReportRequest>(),
    );
    schemas.insert(
        "CreateContentReportResponse".into(),
        component_schema::<CreateContentReportResponse>(),
    );
    schemas.insert(
        "AgentListResponse".into(),
        component_schema_with_refs::<Vec<AgentListEntry>>(),
    );
    schemas.insert(
        "AuthMethodResponse".into(),
        component_schema_with_refs::<AuthMethodResponse>(),
    );
    schemas.insert(
        "CurrentUserResponse".into(),
        component_schema_with_refs::<CurrentUserResponse>(),
    );
    schemas.insert(
        "DeviceLoginStartRequest".into(),
        component_schema_with_refs::<DeviceLoginStartRequest>(),
    );
    schemas.insert(
        "DeviceLoginStartResponse".into(),
        component_schema_with_refs::<DeviceLoginStartResponse>(),
    );
    schemas.insert(
        "DeviceLoginPollRequest".into(),
        component_schema_with_refs::<DeviceLoginPollRequest>(),
    );
    schemas.insert(
        "DeviceLoginCancelRequest".into(),
        component_schema_with_refs::<DeviceLoginCancelRequest>(),
    );
    schemas.insert(
        "DeviceLoginCancelResponse".into(),
        component_schema_with_refs::<DeviceLoginCancelResponse>(),
    );
    schemas.insert(
        "DeviceLoginLookupRequest".into(),
        component_schema_with_refs::<DeviceLoginLookupRequest>(),
    );
    schemas.insert(
        "DeviceLoginLookupResponse".into(),
        component_schema_with_refs::<DeviceLoginLookupResponse>(),
    );
    schemas.insert(
        "DeviceLoginDecisionRequest".into(),
        component_schema_with_refs::<DeviceLoginDecisionRequest>(),
    );
    schemas.insert(
        "DeviceLoginDecisionResponse".into(),
        component_schema_with_refs::<DeviceLoginDecisionResponse>(),
    );
    schemas.insert(
        "SessionExchangeRequest".into(),
        component_schema_with_refs::<SessionExchangeRequest>(),
    );
    schemas.insert(
        "SessionResponse".into(),
        component_schema_with_refs::<SessionResponse>(),
    );
    schemas.insert(
        "NativeSessionResponse".into(),
        component_schema_with_refs::<NativeSessionResponse>(),
    );
    schemas.insert(
        "PairingIssueResponse".into(),
        component_schema_with_refs::<PairingIssueResponse>(),
    );
    schemas.insert(
        "PairingRedeemRequest".into(),
        component_schema_with_refs::<PairingRedeemRequest>(),
    );
    schemas.insert(
        "ControlPromptRequest".into(),
        component_schema_with_refs::<ControlPromptRequest>(),
    );
    schemas.insert(
        "RemoteMessageRequest".into(),
        component_schema::<holon_client::wire::RemoteMessageRequest>(),
    );
    schemas.insert(
        "RemoteMessageReceipt".into(),
        component_schema_with_refs::<holon_client::wire::RemoteMessageReceipt>(),
    );
    schemas.insert(
        "RemoteInvocation".into(),
        component_schema::<holon_client::wire::RemoteInvocation>(),
    );
    schemas.insert(
        "ControlAgentSendMessageRequest".into(),
        component_schema::<holon_client::wire::ControlAgentSendMessageRequest>(),
    );
    schemas.insert(
        "ControlAgentInvokeRequest".into(),
        component_schema::<holon_client::wire::ControlAgentInvokeRequest>(),
    );
    schemas.insert(
        "ControlAgentEnqueueRequest".into(),
        component_schema::<holon_client::wire::ControlAgentEnqueueRequest>(),
    );
    schemas.insert(
        "AgentMessageDeliveryReceipt".into(),
        component_schema::<holon_runtime::types::AgentMessageDeliveryReceipt>(),
    );
    schemas.insert(
        "AgentInvocationReceipt".into(),
        component_schema::<holon_runtime::types::AgentInvocationReceipt>(),
    );
    schemas.insert(
        "EnqueueResult".into(),
        component_schema::<holon_runtime::types::EnqueueResult>(),
    );
    schemas.insert(
        "QueueDispositionsPage".into(),
        component_schema::<QueueDispositionsPage>(),
    );
    schemas.insert(
        "AckDeadLetterRequest".into(),
        component_schema::<AckDeadLetterRequest>(),
    );
    schemas.insert(
        "QueueMessagesPage".into(),
        component_schema::<QueueMessagesPage>(),
    );
    schemas.insert(
        "QueueMessageInspection".into(),
        component_schema_with_refs::<QueueMessageInspection>(),
    );
    schemas.insert(
        "QueueMessageSummary".into(),
        component_schema::<QueueMessageSummary>(),
    );
    schemas.insert(
        "PromoteQueueMessageResponse".into(),
        component_schema::<PromoteQueueMessageResponse>(),
    );
    schemas.insert(
        "InjectQueueMessageRequest".into(),
        component_schema::<InjectQueueMessageRequest>(),
    );
    schemas.insert(
        "InjectQueueMessageResponse".into(),
        component_schema::<InjectQueueMessageResponse>(),
    );
    schemas.insert(
        "DiscardQueueMessageRequest".into(),
        component_schema::<DiscardQueueMessageRequest>(),
    );
    schemas.insert(
        "DiscardQueueMessageResponse".into(),
        component_schema::<DiscardQueueMessageResponse>(),
    );
    schemas.insert(
        "EnqueueResponse".into(),
        component_schema_with_refs::<EnqueueResponse>(),
    );
    schemas.insert(
        "GenericJsonPayload".into(),
        json!({ "$ref": "#/components/schemas/JsonValue" }),
    );
    schemas.insert("CallbackBody".into(), json!({
        "description": "Raw callback request body. JSON and text bodies are parsed; other content types are represented internally as base64 JSON."
    }));
    schemas.insert(
        "CreateJobRequest".into(),
        json!({
            "type": "object",
            "properties": {
                "kind": { "type": "string", "enum": ["skill.install", "skill.update"] },
                "params": { "$ref": "#/components/schemas/AddSkillRequest" }
            },
            "required": ["kind", "params"],
            "additionalProperties": false
        }),
    );
    schemas.insert(
        "JobResponse".into(),
        json!({
            "type": "object",
            "properties": {
                "ok": { "type": "boolean" },
                "job": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" },
                        "kind": { "type": "string" },
                        "status": { "type": "string", "enum": ["queued", "running", "completed", "failed"] },
                        "phase": { "type": "string" },
                        "progress": { "type": "object", "additionalProperties": true },
                        "summary": { "type": "string" },
                        "items": { "type": "array", "items": { "type": "object", "additionalProperties": true } },
                        "result": { "type": "object", "additionalProperties": true },
                        "error": { "type": "string" },
                        "created_at": { "type": "string", "format": "date-time" },
                        "updated_at": { "type": "string", "format": "date-time" }
                    },
                    "required": ["id", "kind", "status", "phase", "progress", "summary", "items", "created_at", "updated_at"],
                    "additionalProperties": true
                }
            },
            "required": ["ok", "job"],
            "additionalProperties": false
        }),
    );
    schemas.insert(
        "TaskStatusSnapshot".into(),
        component_schema::<TaskStatusSnapshot>(),
    );
    schemas.insert(
        "TaskListResponse".into(),
        component_schema_with_refs::<Vec<TaskRecordDto>>(),
    );
    schemas.insert(
        "AgentStateSnapshotDto".into(),
        component_schema::<AgentStateSnapshotDto>(),
    );
    schemas.insert(
        "StreamEventEnvelope".into(),
        component_schema::<holon_server::events::StreamEventEnvelope>(),
    );
    schemas.insert(
        "EventsPageResponse".into(),
        component_schema::<holon_server::events::EventsPageResponse>(),
    );
    schemas.insert(
        "ConversationReadQuery".into(),
        component_schema::<ConversationReadQuery>(),
    );
    schemas.insert(
        "ConversationShadowQuery".into(),
        component_schema::<ConversationShadowQuery>(),
    );
    schemas.insert(
        "ConversationSummaryResponse".into(),
        component_schema::<ConversationSummaryResponse>(),
    );
    schemas.insert(
        "ConversationLocateRequest".into(),
        component_schema::<ConversationLocateRequest>(),
    );
    schemas.insert(
        "ConversationLocateResponse".into(),
        component_schema::<ConversationLocateResponse>(),
    );
    schemas.insert(
        "ConversationActivityResponse".into(),
        component_schema::<ConversationActivityResponse>(),
    );
    schemas.insert(
        "TurnContentDeletionPreview".into(),
        component_schema::<TurnContentDeletionPreview>(),
    );
    schemas.insert(
        "TurnContentDeletion".into(),
        component_schema::<TurnContentDeletion>(),
    );
    schemas.insert(
        "InputWithdrawal".into(),
        component_schema::<InputWithdrawal>(),
    );
    schemas.insert(
        "ConversationStreamMessage".into(),
        component_schema::<ConversationStreamMessage>(),
    );
    schemas.insert(
        "ConversationShadowDiagnostics".into(),
        component_schema::<ConversationShadowDiagnostics>(),
    );
    schemas.insert("SlimTaskDto".into(), component_schema::<SlimTaskDto>());
    schemas.insert(
        "SlimWorkItemDto".into(),
        component_schema::<SlimWorkItemDto>(),
    );
    schemas.insert(
        "TaskOutputResult".into(),
        component_schema::<TaskOutputResult>(),
    );
    schemas.insert(
        "ToolExecutionRecord".into(),
        component_schema::<ToolExecutionRecord>(),
    );
    schemas.insert(
        "ToolExecutionArtifactContent".into(),
        component_schema::<crate::http::ToolExecutionArtifactContent>(),
    );
    schemas.insert(
        "TaskInputResult".into(),
        component_schema::<TaskInputResult>(),
    );
    schemas.insert(
        "TaskStopResult".into(),
        component_schema::<TaskStopResult>(),
    );
    schemas.insert(
        "WorkItemRecord".into(),
        component_schema::<WorkItemRecord>(),
    );
    schemas.insert("BriefRecord".into(), component_schema::<BriefRecord>());
    schemas.insert(
        "MarkBriefReadRequest".into(),
        component_schema::<MarkBriefReadRequest>(),
    );
    schemas.insert(
        "BriefReadState".into(),
        json!({
            "type": "object",
            "properties": {
                "agent_id": { "type": "string" },
                "event_log_epoch": { "type": "string" },
                "visibility_scope_id": { "type": "string" },
                "event_head_seq": { "type": "integer", "format": "int64", "minimum": 0 },
                "oldest_retained_seq": { "type": "integer", "format": "int64", "minimum": 0 },
                "read_through_event_seq": { "type": "integer", "format": "int64", "minimum": 0 },
                "unread_count": { "type": "integer", "format": "int64", "minimum": 0 },
                "revision": { "type": "integer", "format": "int64", "minimum": 0 },
                "reset_required": { "type": "boolean" },
                "retention_gap": { "type": "boolean" }
            },
            "required": [
                "agent_id", "event_log_epoch", "visibility_scope_id",
                "event_head_seq", "oldest_retained_seq",
                "read_through_event_seq", "unread_count", "revision",
                "reset_required", "retention_gap"
            ],
            "additionalProperties": false
        }),
    );
    schemas.insert(
        "BriefReadStates".into(),
        json!({
            "type": "array",
            "items": { "$ref": "#/components/schemas/BriefReadState" }
        }),
    );
    schemas.insert(
        "MarkBriefReadResult".into(),
        json!({
            "type": "object",
            "properties": {
                "state": { "$ref": "#/components/schemas/BriefReadState" },
                "applied_read_through_event_seq": {
                    "type": "integer", "format": "int64", "minimum": 0
                }
            },
            "required": ["state", "applied_read_through_event_seq"],
            "additionalProperties": false
        }),
    );
    schemas.insert("TimerRecord".into(), component_schema::<TimerRecord>());
    schemas.insert(
        "PickWorkItemResponse".into(),
        component_schema::<PickWorkItemResponse>(),
    );
    schemas.insert(
        "RuntimeConfigReadResponse".into(),
        component_schema::<RuntimeConfigReadResponse>(),
    );
    schemas.insert(
        "TailscaleServeStatus".into(),
        component_schema::<TailscaleServeStatus>(),
    );
    schemas.insert(
        "PerformanceDiagnosticsSnapshot".into(),
        component_schema::<PerformanceDiagnosticsSnapshot>(),
    );
    schemas.insert(
        "RecentTraceSummaryList".into(),
        component_schema::<Vec<RecentTraceSummary>>(),
    );
    schemas.insert("RecentTrace".into(), component_schema::<RecentTrace>());
    schemas.insert(
        "RuntimeConfigUpdateRequest".into(),
        component_schema::<RuntimeConfigUpdateRequest>(),
    );
    schemas.insert(
        "RuntimeConfigUpdateResponse".into(),
        component_schema::<RuntimeConfigUpdateResponse>(),
    );
    schemas.insert(
        "RuntimeDecisionTestRequest".into(),
        component_schema::<RuntimeDecisionTestRequest>(),
    );
    schemas.insert(
        "RuntimeDecisionTestResponse".into(),
        component_schema::<RuntimeDecisionTestResponse>(),
    );
    schemas.insert(
        "ModelConfigMigrationRequest".into(),
        component_schema::<ModelConfigMigrationRequest>(),
    );
    schemas.insert(
        "ModelConfigMigrationReport".into(),
        component_schema::<ModelConfigMigrationReport>(),
    );
    schemas.insert(
        "SchedulerRepairInspection".into(),
        component_schema::<SchedulerRepairInspection>(),
    );
    schemas.insert(
        "SchedulerRepairRequest".into(),
        component_schema::<SchedulerRepairRequest>(),
    );
    schemas.insert(
        "SchedulerRepairResult".into(),
        component_schema::<SchedulerRepairResult>(),
    );
    schemas.insert(
        "DeleteAgentRequest".into(),
        component_schema::<DeleteAgentRequest>(),
    );
    schemas.insert(
        "AgentCleanupPreflightResponse".into(),
        component_schema::<AgentCleanupPreflightResponse>(),
    );
    schemas.insert(
        "AgentDeletionResponse".into(),
        component_schema::<AgentDeletionResponse>(),
    );
    schemas.insert(
        "AgentDeletionStatusResponse".into(),
        component_schema::<AgentDeletionStatusResponse>(),
    );
    schemas.insert(
        "AgentDeletionRepairRequest".into(),
        component_schema::<holon_domain::AgentDeletionRepairRequest>(),
    );
    schemas.insert(
        "AgentDeletionRepairResponse".into(),
        component_schema::<holon_domain::AgentDeletionRepairResponse>(),
    );
    schemas.insert(
        "ForceDeletePreviewResponse".into(),
        component_schema::<ForceDeletePreviewResponse>(),
    );
    schemas.insert(
        "AgentDeletionRecordResponse".into(),
        component_schema::<AgentDeletionRecordResponse>(),
    );
    schemas.insert(
        "DeletionPolicyMigrationPreflightResponse".into(),
        component_schema::<DeletionPolicyMigrationPreflightResponse>(),
    );
    schemas.insert(
        "DeletionResources".into(),
        component_schema::<Vec<holon_client::wire::DeletionResource>>(),
    );
    schemas.insert(
        "RetryDeletionResource".into(),
        component_schema::<holon_client::wire::RetryDeletionResource>(),
    );
    schemas.insert(
        "AgentDeletionListResponse".into(),
        component_schema::<AgentDeletionListResponse>(),
    );
    schemas.insert(
        "ResolveAgentDeletionRequest".into(),
        component_schema::<ResolveAgentDeletionRequest>(),
    );
    schemas.insert(
        "ExternalTriggerListResponse".into(),
        component_schema::<ExternalTriggerListResponse>(),
    );
    schemas.extend([
        (
            "InboxAgentStatus".into(),
            component_schema::<InboxAgentStatus>(),
        ),
        ("InboxReadPage".into(), component_schema::<InboxReadPage>()),
        (
            "InboxReadRequest".into(),
            component_schema::<InboxReadRequest>(),
        ),
        (
            "InboxDetailRequest".into(),
            component_schema::<InboxDetailRequest>(),
        ),
        (
            "InboxBusinessKeyPage".into(),
            component_schema::<InboxBusinessKeyPage>(),
        ),
        (
            "InboxContextWindow".into(),
            component_schema::<InboxContextWindow>(),
        ),
        (
            "InboxEntryDetail".into(),
            component_schema::<InboxEntryDetail>(),
        ),
        (
            "InboxAckRequest".into(),
            component_schema::<InboxAckRequest>(),
        ),
        (
            "InboxAckResponse".into(),
            component_schema::<InboxAckResponse>(),
        ),
        (
            "InboxWebhookListResponse".into(),
            component_schema::<crate::http::inbox::InboxWebhookListResponse>(),
        ),
        (
            "InboxWebhookEnsureRequest".into(),
            component_schema::<crate::http::inbox::InboxWebhookEnsureRequest>(),
        ),
        (
            "InboxWebhookEnsureResponse".into(),
            component_schema::<crate::http::inbox::InboxWebhookEnsureResponse>(),
        ),
        (
            "InboxWebhookRotateRequest".into(),
            component_schema::<crate::http::inbox::InboxWebhookRotateRequest>(),
        ),
        (
            "InboxWebhookRevokeRequest".into(),
            component_schema::<crate::http::inbox::InboxWebhookRevokeRequest>(),
        ),
        (
            "InboxWebhookRevokeResponse".into(),
            component_schema::<crate::http::inbox::InboxWebhookRevokeResponse>(),
        ),
        (
            "McpSubscriptionAddRequest".into(),
            component_schema::<holon_runtime::mcp::McpSubscriptionAddRequest>(),
        ),
        (
            "InboxMcpSubscriptionListResponse".into(),
            component_schema::<crate::http::mcp::InboxMcpSubscriptionListResponse>(),
        ),
        (
            "InboxMcpSubscriptionAddResponse".into(),
            component_schema::<crate::http::mcp::InboxMcpSubscriptionAddResponse>(),
        ),
        (
            "InboxMcpSubscriptionStatusResponse".into(),
            component_schema::<crate::http::mcp::InboxMcpSubscriptionStatusResponse>(),
        ),
        (
            "InboxMcpSubscriptionDiagnosticListResponse".into(),
            component_schema::<crate::http::mcp::InboxMcpSubscriptionDiagnosticListResponse>(),
        ),
        (
            "InboxMcpSubscriptionDiagnosticStatusResponse".into(),
            component_schema::<crate::http::mcp::InboxMcpSubscriptionDiagnosticStatusResponse>(),
        ),
        (
            "InboxMcpSubscriptionRemoveResponse".into(),
            component_schema::<crate::http::mcp::InboxMcpSubscriptionRemoveResponse>(),
        ),
        (
            "McpInstallationListResponse".into(),
            component_schema::<crate::http::mcp::McpInstallationListResponse>(),
        ),
        (
            "McpToolListResponse".into(),
            component_schema::<crate::http::mcp::McpToolListResponse>(),
        ),
        (
            "McpToolCallRequest".into(),
            component_schema::<crate::http::mcp::McpToolCallRequest>(),
        ),
        (
            "McpToolCallResponse".into(),
            component_schema::<crate::http::mcp::McpToolCallResponse>(),
        ),
        (
            "McpConnectorSessionListResponse".into(),
            component_schema::<crate::http::mcp::McpConnectorSessionListResponse>(),
        ),
        (
            "McpConnectorSessionKillRequest".into(),
            component_schema::<crate::http::mcp::McpConnectorSessionKillRequest>(),
        ),
        (
            "McpConnectorSessionKillResponse".into(),
            component_schema::<crate::http::mcp::McpConnectorSessionKillResponse>(),
        ),
        (
            "McpConnectorSessionRestartResponse".into(),
            component_schema::<crate::http::mcp::McpConnectorSessionRestartResponse>(),
        ),
    ]);
    schemas.insert(
        "ExternalTriggerEnsureResponse".into(),
        component_schema::<ExternalTriggerEnsureResponse>(),
    );
    schemas.insert(
        "ExternalTriggerRevokeRequest".into(),
        component_schema::<ExternalTriggerRevokeRequest>(),
    );
    schemas.insert(
        "ExternalTriggerRevokeResponse".into(),
        component_schema::<ExternalTriggerRevokeResponse>(),
    );
    schemas.insert(
        "AgentDeletionResolveResponse".into(),
        component_schema::<AgentDeletionResolveResponse>(),
    );
    schemas.insert(
        "AgentDetail".into(),
        component_schema::<holon_runtime::types::AgentDetail>(),
    );
    schemas.insert(
        "AgentTreeProjection".into(),
        component_schema::<holon_runtime::types::AgentTreeProjection>(),
    );
    schemas.insert(
        "PickWorkItemRequest".into(),
        component_schema::<PickWorkItemRequest>(),
    );
    schemas.insert(
        "UpdateWorkItemRequest".into(),
        component_schema::<UpdateWorkItemRequest>(),
    );
    schemas.insert(
        "CompleteWorkItemRequest".into(),
        component_schema::<CompleteWorkItemRequest>(),
    );
    schemas.insert(
        "CreateTimerRequest".into(),
        component_schema::<CreateTimerRequest>(),
    );
    schemas.insert(
        "TimerContentPatch".into(),
        component_schema::<TimerContentPatch>(),
    );
    schemas.insert(
        "CancelTimerRequest".into(),
        component_schema::<CancelTimerRequest>(),
    );
    schemas.insert("SearchRequest".into(), component_schema::<SearchRequest>());
    schemas.insert(
        "SearchResponse".into(),
        component_schema::<SearchResponse>(),
    );
    schemas.insert(
        "MemoryGetRequest".into(),
        component_schema::<MemoryGetRequest>(),
    );
    schemas.insert(
        "MemoryGetResult".into(),
        component_schema::<MemoryGetResult>(),
    );
    schemas.insert(
        "DesktopCapabilities".into(),
        component_schema::<DesktopCapabilities>(),
    );
    schemas.insert(
        "RevealFileRequest".into(),
        component_schema::<RevealFileRequest>(),
    );
    schemas.insert(
        "ResolveFileReferencesRequest".into(),
        component_schema::<ResolveFileReferencesRequest>(),
    );
    schemas.insert(
        "ResolveFileReferencesResponse".into(),
        component_schema::<ResolveFileReferencesResponse>(),
    );
    schemas.insert(
        "AddSkillRequest".into(),
        component_schema::<AddSkillRequest>(),
    );
    schemas.insert(
        "BatchGetBriefsRequest".into(),
        component_schema::<BatchGetBriefsRequest>(),
    );
    schemas.insert(
        "BatchGetMessagesRequest".into(),
        component_schema::<BatchGetMessagesRequest>(),
    );
    schemas.insert(
        "BatchGetTranscriptEntriesRequest".into(),
        component_schema::<BatchGetTranscriptEntriesRequest>(),
    );
    schemas.insert(
        "BatchGetBriefsResponse".into(),
        json!({
            "type": "object",
            "properties": {
                "briefs": {
                    "type": "array",
                    "items": { "$ref": "#/components/schemas/BriefRecord" }
                },
                "missing_brief_ids": {
                    "type": "array",
                    "items": { "type": "string" }
                }
            },
            "required": ["briefs"],
            "additionalProperties": false
        }),
    );
    schemas.insert(
        "BatchGetMessagesResponse".into(),
        json!({
            "type": "object",
            "properties": {
                "messages": {
                    "type": "array",
                    "items": { "$ref": "#/components/schemas/JsonValue" }
                },
                "missing_message_ids": {
                    "type": "array",
                    "items": { "type": "string" }
                }
            },
            "required": ["messages"],
            "additionalProperties": false
        }),
    );
    schemas.insert(
        "BatchGetTranscriptEntriesResponse".into(),
        json!({
            "type": "object",
            "properties": {
                "entries": {
                    "type": "array",
                    "items": { "$ref": "#/components/schemas/JsonValue" }
                },
                "missing_entry_ids": {
                    "type": "array",
                    "items": { "type": "string" }
                }
            },
            "required": ["entries"],
            "additionalProperties": false
        }),
    );
    schemas.insert(
        "CheckSkillRequest".into(),
        component_schema::<CheckSkillRequest>(),
    );
    schemas.insert(
        "ReconcileSkillRequest".into(),
        component_schema::<ReconcileSkillRequest>(),
    );
    schemas.insert(
        "RefreshCatalogRequest".into(),
        component_schema::<RefreshCatalogRequest>(),
    );
    schemas.insert(
        "UpdateSkillRequest".into(),
        component_schema::<ReconcileSkillRequest>(),
    );
    schemas.insert(
        "SyncTemplateRemoteSourcesRequest".into(),
        component_schema::<SyncTemplateRemoteSourcesRequest>(),
    );
    schemas.insert(
        "AgentRosterSnapshot".into(),
        json!({
            "type": "object",
            "description": "Authoritative roster snapshot (RFC: observer sync). All-or-nothing membership with per-Agent event windows and latest Brief anchors. Served by GET /api/agents/snapshot only while the agents.roster-snapshot.v1 capability is advertised; route registration alone is never sufficient.",
            "properties": {
                "contract_version": { "type": "integer", "const": 1 },
                "runtime_id": { "type": "string", "description": "Stable public identity of the runtime installation. Distinguishes a replaced server at the same URL from an ordinary restart. Not a secret." },
                "event_log_epoch": { "type": "string", "description": "Current event log epoch; a changed value means historical event continuity is intentionally reset." },
                "visibility_scope_id": { "type": "string", "description": "Server-generated scope id derived from stable runtime identity, resolved authority, normalized visibility entitlement, and policy generation. Never contains credentials or tokens." },
                "agents": {
                    "type": "array",
                    "description": "Independent Agents, active or attention-bearing supervision-attached subagents, and parked NeedsAttention deletions visible in one committed read view. A failure to assemble one Agent fails the whole response.",
                    "items": { "$ref": "#/components/schemas/AgentRosterEntry" }
                }
            },
            "required": ["contract_version", "runtime_id", "event_log_epoch", "visibility_scope_id", "agents"],
            "additionalProperties": false
        }),
    );
    schemas.insert(
        "AgentRosterEntry".into(),
        json!({
            "type": "object",
            "properties": {
                "agent": { "$ref": "#/components/schemas/AgentListEntry" },
                "event_window": { "$ref": "#/components/schemas/AgentEventWindow" },
                "latest_brief": {
                    "oneOf": [
                        { "$ref": "#/components/schemas/AgentLatestBrief" },
                        { "type": "null" }
                    ],
                    "description": "Latest canonical Brief; null when the Agent has no Brief yet."
                }
            },
            "required": ["agent", "event_window", "latest_brief"],
            "additionalProperties": false
        }),
    );
    schemas.insert(
        "AgentEventWindow".into(),
        json!({
            "type": "object",
            "description": "Committed event window for one Agent inside one snapshot read view. Values come from a committed database view, never from an in-memory watcher or a sequence allocator.",
            "properties": {
                "event_head_seq": { "type": "integer", "format": "uint64", "minimum": 0, "description": "Greatest committed event_seq visible in the response read view." },
                "oldest_retained_seq": {
                    "type": "integer",
                    "format": "uint64",
                    "minimum": 0,
                    "description": "Durable retention floor. Zero means no retained prefix has ever been deleted; a positive value is the earliest sequence that may still be replayable."
                }
            },
            "required": ["event_head_seq", "oldest_retained_seq"],
            "additionalProperties": false
        }),
    );
    schemas.insert(
        "AgentLatestBrief".into(),
        json!({
            "type": "object",
            "description": "Latest Brief anchor derived from canonical Brief storage, not a second UI-summary table.",
            "properties": {
                "brief_id": { "type": "string" },
                "created_event_seq": {
                    "oneOf": [
                        { "type": "integer", "format": "uint64", "minimum": 0 },
                        { "type": "null" }
                    ],
                    "description": "Immutable brief_created event linkage; null when the Brief cannot be linked to a unique retained event. Null-linked Briefs do not participate in exact unread calculation."
                },
                "created_at": { "type": "string", "format": "date-time" },
                "preview": { "type": "string", "maxLength": 512, "description": "Bounded to 512 UTF-8 bytes. Full Brief content remains available from the canonical Brief APIs." }
            },
            "required": ["brief_id", "created_event_seq", "created_at", "preview"],
            "additionalProperties": false
        }),
    );
    schemas.insert(
        "SubagentListPage".into(),
        json!({
            "type": "object",
            "properties": {
                "subagents": { "type": "array", "items": { "$ref": "#/components/schemas/SubagentListItem" } },
                "limit": { "type": "integer", "minimum": 1, "maximum": 100 },
                "next_cursor": { "oneOf": [{ "type": "string" }, { "type": "null" }] }
            },
            "required": ["subagents", "limit", "next_cursor"],
            "additionalProperties": false
        }),
    );
    schemas.insert(
        "SubagentListItem".into(),
        json!({
            "type": "object",
            "properties": {
                "identity": { "$ref": "#/components/schemas/AgentIdentityView" },
                "status": { "$ref": "#/components/schemas/AgentStatus" },
                "scheduling_posture": { "$ref": "#/components/schemas/AgentPostureProjection" },
                "latest_brief": { "oneOf": [{ "$ref": "#/components/schemas/AgentLatestBrief" }, { "type": "null" }] },
                "updated_at": { "type": "string", "format": "date-time" },
                "direct_supervisor_agent_id": { "oneOf": [{ "type": "string" }, { "type": "null" }] }
            },
            "required": ["identity", "status", "scheduling_posture", "latest_brief", "updated_at", "direct_supervisor_agent_id"],
            "additionalProperties": false
        }),
    );
    schemas.insert(
        "AgentProjectionSnapshot".into(),
        json!({
            "type": "object",
            "description": "Per-Agent canonical projection snapshot at one consistency boundary (RFC: observer sync). Served by GET /api/agents/{agent_id}/projection-snapshot only while the agents.projection-snapshot.v1 capability is advertised.",
            "properties": {
                "contract_version": { "type": "integer", "const": 1 },
                "runtime_id": { "type": "string" },
                "event_log_epoch": { "type": "string" },
                "visibility_scope_id": { "type": "string" },
                "agent_id": { "type": "string" },
                "snapshot_through_seq": { "type": "integer", "minimum": 0, "description": "Every event with event_seq <= snapshot_through_seq that affects current canonical state is already reflected in the projection or its revision anchors." },
                "event_head_seq": { "type": "integer", "minimum": 0, "description": "May exceed snapshot_through_seq; names a committed event available through the event page. Clients replay (snapshot_through_seq, event_head_seq] and later events." },
                "oldest_retained_seq": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "Durable retention floor; zero means no retained prefix has ever been deleted."
                },
                "projection": { "$ref": "#/components/schemas/AgentCanonicalProjection" }
            },
            "required": ["contract_version", "runtime_id", "event_log_epoch", "visibility_scope_id", "agent_id", "snapshot_through_seq", "event_head_seq", "oldest_retained_seq", "projection"],
            "additionalProperties": false
        }),
    );
    schemas.insert(
        "AgentCanonicalProjection".into(),
        json!({
            "type": "object",
            "description": "First concrete AgentCanonicalProjection: compact current state plus stable revision anchors only. Deliberately excludes verbose timelines and full transcript/message history (see docs/implementation-decisions/104-agent-canonical-projection-v1-boundary.md).",
            "properties": {
                "agent": { "$ref": "#/components/schemas/AgentListEntry" },
                "current_work_item": {
                    "oneOf": [
                        { "$ref": "#/components/schemas/AgentWorkItemAnchor" },
                        { "type": "null" }
                    ],
                    "description": "Current WorkItem anchor; null when the Agent has no current WorkItem."
                },
                "conversation": { "$ref": "#/components/schemas/ConversationRevisionAnchors" },
                "latest_brief": {
                    "oneOf": [
                        { "$ref": "#/components/schemas/AgentLatestBrief" },
                        { "type": "null" }
                    ]
                },
                "hydration_tombstones": {
                    "type": "array",
                    "description": "Records deleted at or before the snapshot boundary; they terminate pending hydration without fetching a record that no longer exists.",
                    "items": { "$ref": "#/components/schemas/AgentHydrationKey" }
                },
                "hydration_references": {
                    "type": "array",
                    "description": "Records referenced by the projection but still resolvable through the batch record APIs.",
                    "items": { "$ref": "#/components/schemas/AgentHydrationKey" }
                }
            },
            "required": ["agent", "current_work_item", "conversation", "latest_brief", "hydration_tombstones", "hydration_references"],
            "additionalProperties": false
        }),
    );
    schemas.insert(
        "AgentWorkItemAnchor".into(),
        json!({
            "type": "object",
            "properties": {
                "work_item_id": { "type": "string" },
                "state": { "type": "string" },
                "plan_status": { "type": "string" },
                "revision": { "type": "integer", "minimum": 0, "description": "Canonical WorkItem revision at the snapshot boundary." },
                "updated_at": { "type": "string", "format": "date-time" }
            },
            "required": ["work_item_id", "state", "plan_status", "revision", "updated_at"],
            "additionalProperties": false
        }),
    );
    schemas.insert(
        "ConversationRevisionAnchors".into(),
        json!({
            "type": "object",
            "description": "Latest-record anchors for conversation families whose canonical records carry no per-record revision counter. Always present; null fields mean the family has no record at the boundary.",
            "properties": {
                "latest_message_id": {
                    "oneOf": [{ "type": "string" }, { "type": "null" }]
                },
                "latest_transcript_entry_id": {
                    "oneOf": [{ "type": "string" }, { "type": "null" }]
                }
            },
            "required": ["latest_message_id", "latest_transcript_entry_id"],
            "additionalProperties": false
        }),
    );
    schemas.insert(
        "AgentHydrationKey".into(),
        json!({
            "type": "object",
            "description": "Identifies one canonical record for hydration termination (tombstone) or batch resolution (reference).",
            "properties": {
                "record_kind": { "type": "string", "enum": ["message", "brief", "transcript_entry"] },
                "record_id": { "type": "string" }
            },
            "required": ["record_kind", "record_id"],
            "additionalProperties": false
        }),
    );
    schemas.insert(
        "ProjectionEffect".into(),
        json!({
            "type": "string",
            "enum": ["none", "display_invalidation"],
            "description": "Additive top-level StreamEventEnvelope classification shared by event pages and SSE. The runtime event registry is the source of truth; recognizable legacy events classify conservatively as display_invalidation. Every delivered envelope carries the field while events.projection-effect.v1 is advertised; events the daemon cannot safely classify are never delivered (422 unsafe_event_gap blocks only the owning Agent; see #5808)."
        }),
    );
    schemas.insert(
        "CursorNotFoundError".into(),
        json!({
            "type": "object",
            "description": "Rich cursor_not_found body for event pages and SSE. event_log_epoch, oldest_retained_seq, and event_head_seq must come from one committed read view so clients can distinguish a retained-prefix gap from an epoch change and select the correct reset path.",
            "properties": {
                "ok": { "type": "boolean", "const": false },
                "error": { "type": "string" },
                "code": { "type": "string", "const": "cursor_not_found" },
                "after_seq": { "type": "integer", "minimum": 0 },
                "event_log_epoch": { "type": "string" },
                "oldest_retained_seq": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "Durable retention floor; zero means no retained prefix has ever been deleted."
                },
                "event_head_seq": { "type": "integer", "minimum": 0 }
            },
            "required": ["ok", "error", "code", "after_seq", "event_log_epoch", "oldest_retained_seq", "event_head_seq"],
            "additionalProperties": true
        }),
    );
    schemas.insert(
        "UnsafeEventGapError".into(),
        json!({
            "type": "object",
            "description": "Per-Agent unsafe_event_gap body for event pages and per-Agent SSE. Emitted when a page or replay position reaches an event the daemon cannot safely classify (unknown typed kind, schema mismatch, future version, or corrupt row). Carries no event bodies. Distinct from cursor_not_found: the owning Agent stays blocked at this gap until an authoritative snapshot or a compatible runtime version resolves it; other Agents are unaffected.",
            "properties": {
                "ok": { "type": "boolean", "const": false },
                "error": { "type": "string" },
                "code": { "type": "string", "const": "unsafe_event_gap" },
                "agent_id": { "type": "string" },
                "event_seq": { "type": "integer", "minimum": 0 },
                "kind": { "type": "string" },
                "reason": { "type": "string" },
                "event_log_epoch": { "type": "string" }
            },
            "required": ["ok", "error", "code", "agent_id", "event_seq", "kind", "reason", "event_log_epoch"],
            "additionalProperties": true
        }),
    );
    for name in [
        "EnqueueRequest",
        "IncomingOrigin",
        "CreateCommandTaskRequest",
        "TaskInputRequest",
        "TaskStopRequest",
        "CreateWorkItemRequest",
        "AttachWorkspaceRequest",
        "DetachWorkspaceRequest",
        "SetAgentModelRequest",
        "SetAgentTimezoneRequest",
        "ClearAgentTimezoneRequest",
        "ClearAgentModelRequest",
        "ControlRequest",
        "AbortCurrentRunRequest",
        "OperatorTransportBindingRequest",
        "OperatorIngressRequest",
        "DebugPromptRequest",
        "ControlWakeRequest",
        "RemoveSkillRequest",
        "EnableSkillRequest",
        "DisableSkillRequest",
        "InstallSkillRequest",
        "UninstallSkillRequest",
        "CheckTemplateRequest",
        "InstallTemplateRequest",
        "RemoveTemplateRequest",
    ] {
        schemas.insert(name.into(), request_schema.clone());
    }
    schemas.insert(
        "CreateAgentRequest".into(),
        component_schema::<holon_client::wire::CreateAgentRequest>(),
    );
    schemas.insert(
        "RenameAgentRequest".into(),
        component_schema::<holon_client::wire::RenameAgentRequest>(),
    );
    schemas.insert(
        "PromoteAgentRequest".into(),
        component_schema::<holon_client::wire::PromoteAgentRequest>(),
    );
    schemas.insert(
        "PromoteAgentResponse".into(),
        component_schema::<holon_client::wire::PromoteAgentResponse>(),
    );
    schemas.insert("ExitWorkspaceRequest".into(), json!({
        "type": "object",
        "properties": {
            "authority_class": { "type": ["string", "null"] },
            "confirm_agent_home_recovery": {
                "type": "boolean",
                "default": false,
                "description": "Operator-only. Resume control turns in verified AgentHome without resuming pending work for a lost project execution root."
            }
        },
        "additionalProperties": false
    }));
    schemas.insert(
        "SetCredentialRequest".into(),
        component_schema::<SetRuntimeCredentialRequest>(),
    );
    schemas.insert(
        "SetAgentAcpModelRequest".into(),
        json!({
            "oneOf": [
                {
                    "type": "object",
                    "properties": {
                        "action": {"type": "string", "enum": ["set"]},
                        "model_id": {"type": "string", "minLength": 1},
                        "thinking_level": {"type": "string", "minLength": 1}
                    },
                    "required": ["action"],
                    "anyOf": [
                        {"required": ["model_id"]},
                        {"required": ["thinking_level"]}
                    ],
                    "additionalProperties": false
                },
                {
                    "type": "object",
                    "properties": {
                        "action": {"type": "string", "enum": ["clear"]},
                        "target": {"type": "string", "enum": ["all", "model", "thinking_level"]}
                    },
                    "required": ["action"],
                    "additionalProperties": false
                }
            ]
        }),
    );
    schemas
}

#[cfg(test)]
mod tests;
