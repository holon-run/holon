use aide::{
    axum::{routing::ApiMethodDocs, ApiRouter},
    openapi::{OpenApi, Operation},
};
use schemars::{generate::SchemaSettings, JsonSchema};
use serde_json::{json, Map, Value};

use crate::error::HttpErrorEnvelope;

#[derive(Clone, Copy)]
struct RouteSpec {
    method: &'static str,
    path: &'static str,
    operation_id: &'static str,
    tag: &'static str,
    summary: &'static str,
    description: &'static str,
    request_schema: Option<&'static str>,
    response_schema: Option<&'static str>,
    response_kind: ResponseKind,
    auth: AuthKind,
    metadata_source: MetadataSource,
}

#[derive(Clone, Copy)]
enum ResponseKind {
    Json,
    NoContent,
    EventStream,
    OpenMetrics,
    Avatar,
    ConnectorIcon,
}

#[derive(Clone, Copy)]
enum AuthKind {
    RemoteAccess,
    Control,
    Capability,
    None,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MetadataSource {
    Manual,
    Aide,
}

// Migration boundary for #1438: public agent read routes and their default
// compatibility aliases are registered through aide route metadata first. The
// remaining control, mutation, callback, event stream, and placeholder request
// schema routes stay on the conservative manual baseline until their DTO
// contracts are tightened in follow-up work.
const ROUTES: &[RouteSpec] = &[
    RouteSpec {
        response_kind: ResponseKind::ConnectorIcon,
        ..route("get", "/control/connector-packages/catalog/{connector_id}/icon", "getConnectorCatalogIcon", "control", "Get connector catalog icon", "Fetch the optional catalog-level service logo for one connector. Authenticated control-plane read; returns 128x128 PNG bytes or 404 connector_icon_not_found when the catalog declares no icon.", None, AuthKind::Control)
    },
    RouteSpec {
        response_kind: ResponseKind::Avatar,
        ..route("get", "/agents/{agent_id}/avatar", "agentAvatar", "agents", "Versioned agent avatar", "Read deterministic built-in artwork without loading the Agent. Session and current target access are checked before cached or conditional responses. See RFC agent-avatar-resources.", None, AuthKind::RemoteAccess)
    },
    route("get", "/", "root", "discovery", "Root discovery", "Return the default agent id.", None, AuthKind::RemoteAccess),
    route_with_response("get", "/handshake", "handshake", "discovery", "Protocol handshake", "Return auth mode, protocol version, capabilities, and runtime hints.", None, "HandshakeResponse", AuthKind::RemoteAccess),
    route("get", "/models", "models", "discovery", "List available models", "Return model catalog entries and runtime availability.", None, AuthKind::RemoteAccess),
    route("get", "/models/providers", "modelProviders", "discovery", "List model providers", "Return the resolved Provider projection filtered by availability and media capability." , None, AuthKind::RemoteAccess),
    route("get", "/models/providers/{provider}/models", "providerModels", "discovery", "List models for one provider", "Return the resolved model projection for one provider id from `/models/providers`, filtered by availability and media operation and paged by `model_ref` cursor. Unknown providers return `unknown_provider`; stale cursors return `invalid_cursor`." , None, AuthKind::RemoteAccess),
    route("post", "/models/refresh", "refreshModels", "discovery", "Refresh available models", "Discover models for providers with missing or expired caches, then return the model catalog and runtime availability.", None, AuthKind::RemoteAccess),
    route_with_response("post", "/content-reports", "createContentReport", "content-reports", "Report AI content", "Save an authenticated user's report about user-visible AI content.", Some("CreateContentReportRequest"), "CreateContentReportResponse", AuthKind::RemoteAccess),
    aide_route_with_response("get", "/agents/list", "listAgents", "agents", "List agents", "Return lightweight visible agent entries. Supports explicit lineage_parent (canonical lineage only), supervisor_id (direct supervision children, non-recursive, including alive non-hot children), and all (include alive non-hot visible entries, excluding deleted/retired).", None, "AgentListResponse", AuthKind::RemoteAccess),
    route_with_response("get", "/agents/brief-read-states", "briefReadStates", "agents", "Brief read states", "Return the authoritative per-Agent Brief read cursor and exact unread count for the current principal and visibility scope.", None, "BriefReadStates", AuthKind::RemoteAccess),
    route_with_response("get", "/agents/{agent_id}/brief-read-state", "briefReadState", "agents", "Brief read state", "Return the authoritative Brief read cursor and exact unread count for one visible public Agent.", None, "BriefReadState", AuthKind::RemoteAccess),
    route_with_response("post", "/agents/{agent_id}/brief-read-cursor", "markBriefRead", "agents", "Mark Briefs read", "Advance one Agent's Brief read cursor monotonically. Requested cursors beyond the committed event head are clamped to that head.", Some("MarkBriefReadRequest"), "MarkBriefReadResult", AuthKind::RemoteAccess),
    route_with_response("get", "/agents/snapshot", "agentsSnapshot", "agents", "Agent roster snapshot", "Authoritative roster snapshot (RFC: observer sync): active Independent Agents and currently active or attention-worthy SupervisionAttached Agents, with per-Agent event windows and latest Brief anchors from one committed read view. Served only while the agents.roster-snapshot.v1 capability is advertised.", None, "AgentRosterSnapshot", AuthKind::RemoteAccess),
    route_with_response("get", "/agents/{agent_id}/subagents", "listSubagents", "agents", "List subagents", "Read a page of active identities attached to the requested supervisor without waking them. An Independent root returns flattened descendants; an attached supervisor returns direct children. Order: updated_at descending, then agent_id ascending.", None, "SubagentListPage", AuthKind::RemoteAccess),
    route_with_response("get", "/agents/{agent_id}/projection-snapshot", "agentProjectionSnapshot", "agents", "Agent projection snapshot", "Per-Agent canonical projection snapshot for an active Agent, including subagents (RFC: observer sync): compact current state plus revision anchors at one committed consistency boundary. snapshot_through_seq equals the committed per-Agent event head of the same view; clients replay only event_seq greater than it. Served only while the agents.projection-snapshot.v1 capability is advertised; route registration alone is never sufficient.", None, "AgentProjectionSnapshot", AuthKind::RemoteAccess),
    route_with_response("get", "/agents/{agent_id}/conversation", "agentConversation", "agents", "Conversation summary snapshot", "Bounded conversation turn summaries, active turns, pending inputs, coverage boundary, and event head from one committed read transaction. Query parameters: limit and opaque before cursor. Served only while agents.conversation-read.v1 is advertised.", None, "ConversationSummaryResponse", AuthKind::RemoteAccess),
    route_with_response("post", "/agents/{agent_id}/conversation/locate", "agentConversationLocate", "agents", "Locate a canonical conversation source", "Resolve exact message or Brief ownership and a bounded bidirectional history window without mutating read markers. Non-conversation and pending sources are explicit.", Some("ConversationLocateRequest"), "ConversationLocateResponse", AuthKind::RemoteAccess),
    event_stream_route("get", "/agents/{agent_id}/conversation/stream", "agentConversationStream", "agents", "Conversation change stream", "Return bounded, coalesced conversation projection batches over Server-Sent Events. Resume with the opaque after query parameter or Last-Event-ID. Only checkpoint events carry an SSE id; clients persist it only after consuming the complete batch. Retention, epoch, schema, and query-version mismatches require a fresh snapshot. Served only while agents.conversation-read.v1 is advertised.", None, AuthKind::RemoteAccess),
    route_with_response("get", "/agents/{agent_id}/turns/{turn_id}/activities", "agentConversationActivities", "agents", "Conversation turn activity snapshot", "Bounded activity records for one turn, including typed detail coverage, coverage boundary, and event head from one committed read transaction. Query parameters: limit and opaque before cursor. Served only while agents.conversation-read.v1 is advertised.", None, "ConversationActivityResponse", AuthKind::RemoteAccess),
    route_with_response("get", "/agents/{agent_id}/turns/{turn_id}/deletion-preview", "agentTurnDeletionPreview", "agents", "Turn deletion impact preview", "Body-free confirmation impact scope for deleting one turn's conversation content: input, Brief, tool-call, and transcript counts, whether the turn is already deleted, and derived-content handling notes. Served only while agents.conversation-turn-deletion.v1 is advertised.", None, "TurnContentDeletionPreview", AuthKind::Control),
    route_with_response("delete", "/agents/{agent_id}/turns/{turn_id}/content", "agentTurnContentDelete", "agents", "Delete turn conversation content", "Delete one turn's conversation content in one transaction: set the first content_deleted_at, remove turn-exclusive evidence, erase embedded body copies in retained tables, and invalidate derived context. Turn identity, timing, ownership, and settlement references survive. Idempotent retries keep the first timestamp. Active, unsettled, shared, or sealed turns are rejected with typed body-free conflicts. See RFC conversation-turn-deletion.", None, "TurnContentDeletion", AuthKind::Control),
    route_with_response("post", "/agents/{agent_id}/messages/{message_id}/withdraw", "agentMessageWithdraw", "agents", "Withdraw unexecuted operator input", "Atomically withdraw one operator-submitted input that execution has not claimed yet; the input never enters model context or triggers execution. Competes with claim and interject admission via compare-and-set; idempotent retries keep the first withdrawal timestamp.", None, "InputWithdrawal", AuthKind::Control),
    route_with_response("get", "/agents/{agent_id}/queue/messages", "agentQueueMessages", "agents", "List pending queue messages", "Metadata-only dispatch-ordered view of pending queue entries (queued or interrupted) for one agent. Filters: priority, origin_kind, created_before, cursor, limit. Never returns message bodies. Offset cursor pagination is a diagnostic snapshot, not a stable log.", None, "QueueMessagesPage", AuthKind::Control),
    route_with_response("get", "/agents/{agent_id}/queue/messages/{message_id}", "agentQueueMessageInspect", "agents", "Inspect one pending queue message", "Extended metadata-only diagnostics for one pending queue entry: ordering hint, available actions (promote/inject/discard), injection request state, and blocking notes (task-rejoin, recovery, operator barriers).", None, "QueueMessageInspection", AuthKind::Control),
    route_with_response("post", "/agents/{agent_id}/queue/messages/{message_id}/promote", "agentQueueMessagePromote", "agents", "Promote a pending queue message", "Promote one pending entry to the head of the next priority class. Durable: the ordering hint survives restart via the dispatch-order table. Idempotent: an entry already at the head reports promoted=false and still triggers scheduler re-evaluation. The message remains queued; admission still depends on scheduler state and dependency readiness. Legacy audit event: queue_message_promoted.", None, "PromoteQueueMessageResponse", AuthKind::Control),
    route_with_response("post", "/agents/{agent_id}/queue/messages/{message_id}/inject", "agentQueueMessageInject", "agents", "Request safe-point injection", "Request delivery of one queued message into the currently open turn at the next attachment safe point. The request is an ordering hint only: all ordinary live-input attachment rules still apply and the message is delivered exactly once. Rejections are explicit (no open turn, turn changed, or the message does not meet interjection conditions) and never retarget another turn. Legacy audit event: queue_message_inject_requested.", Some("InjectQueueMessageRequest"), "InjectQueueMessageResponse", AuthKind::Control),
    route_with_response("post", "/agents/{agent_id}/queue/messages/{message_id}/discard", "agentQueueMessageDiscard", "agents", "Discard a pending queue message", "Discard one pending queue entry with an explicit reason. Operator input requires confirm=true and keeps the withdrawal guarantee (terminal withdrawn, body deleted, idempotent). Other origins end in terminal dropped with the body retained for audit; timer wakes, task-result rejoins, and recovery-owned entries are explicitly rejected. Legacy audit event: queue_message_discarded.", Some("DiscardQueueMessageRequest"), "DiscardQueueMessageResponse", AuthKind::Control),
    route_with_response("get", "/control/agents/{agent_id}/conversation/shadow-diagnostics", "agentConversationShadowDiagnostics", "runtime", "Conversation shadow diagnostics", "Control-authenticated, metadata-only bounded comparison of canonical turn/source metadata and the conversation projection from one deferred read transaction. It never returns Brief bodies, transcript/tool payloads, or a second event ledger. Query parameter: turn_limit.", None, "ConversationShadowDiagnostics", AuthKind::Control),
    aide_route("get", "/agents/{agent_id}", "getAgent", "agents", "Get agent", "Return the compact public agent status projection by default. detail=full is deprecated (#5336): it still returns the complete AgentSummary read model during the deprecation window, but will be removed in a future breaking release; prefer compact plus dedicated detail queries.", None, AuthKind::RemoteAccess),
    aide_route("get", "/agents/{agent_id}/status", "agentStatus", "agents", "Agent status", "Return the compact public agent status projection by default. detail=full is deprecated (#5336): it still returns the complete AgentSummary read model during the deprecation window, but will be removed in a future breaking release; prefer compact plus dedicated detail queries.", None, AuthKind::RemoteAccess),
    aide_route("get", "/agents/{agent_id}/model", "agentModel", "agents", "Agent model", "Return the agent model read state (source, runtime default, effective/requested/active routes, fallback chain, overrides, service tier, and resolved policy) exactly as the full summary .model object, without building a full or compact agent summary. Loaded agents are served from in-memory state; unloaded agents read only persisted model material without activating a runtime.", None, AuthKind::RemoteAccess),
    aide_route("get", "/agents/{agent_id}/briefs", "agentBriefs", "agents", "Recent briefs", "Return recent user-facing delivery briefs. Query parameter: limit.", None, AuthKind::RemoteAccess),
    route_with_response("post", "/agents/{agent_id}/briefs:batchGet", "agentBriefsBatchGet", "agents", "Batch get briefs", "Return persisted briefs for the selected agent. Missing or cross-agent ids are reported in missing_brief_ids.", Some("BatchGetBriefsRequest"), "BatchGetBriefsResponse", AuthKind::RemoteAccess),
    route_with_response("get", "/agents/{agent_id}/briefs/{brief_id}", "agentBrief", "agents", "Brief detail", "Return a persisted user-facing delivery brief by id.", None, "BriefRecord", AuthKind::RemoteAccess),
    route_with_response("get", "/agents/{agent_id}/state", "agentState", "agents", "Agent state snapshot", "Return the lightweight bootstrap snapshot for an agent. Heavy task, work-item, operator notification, and execution details are available through dedicated routes and events.", None, "AgentStateSnapshotDto", AuthKind::RemoteAccess),
    event_stream_route("get", "/events/stream", "eventsStream", "events", "Global refresh hints", "Return SSE agent_roster_hint discovery records and notifications.changed ({\"v\":1}) only when the authenticated control recipient's inbox changes. This live stream carries no cursor, brief text, or replay. Re-read the authoritative snapshots on connect or reconnect.", None, AuthKind::RemoteAccess),
    route_with_response("get", "/notifications/pending", "pendingNotifications", "events", "Pending operator input", "Return the complete actionable wait snapshot for the authenticated control recipient. Opening or reading a target does not resolve the wait. Cache-Control: no-store.", None, "InboxNotificationList", AuthKind::Control),
    route_with_response("get", "/notifications/recent", "recentNotifications", "events", "Recent operator notifications", "Return at most 100 notifications from the last 30 days for the authenticated control recipient, newest first. One entry per brief and recipient. Cache-Control: no-store.", None, "InboxNotificationList", AuthKind::Control),
    route_with_response("get", "/agents/{agent_id}/events", "agentEvents", "events", "Agent event page", "Return a bounded page of versioned runtime event envelopes. Query parameters: before_seq, after_seq, limit, order, event_kind. Display-level filtering is client-side only. Identity is (event_log_epoch, agent_id, event_seq); unknown kinds retain their opaque payload. Every delivered envelope carries the additive projection_effect classification (envelope contract version 3): registry kinds by exact kind/schema/version, recognizable legacy events as display_invalidation; an event_kind-filtered page changes event inclusion only and is never proof of raw continuity. A page containing an event the daemon cannot safely classify (unknown typed kind, schema mismatch, future version, or corrupt row) fails with HTTP 422 code unsafe_event_gap carrying agent_id, event_seq, kind, reason, and event_log_epoch and no event bodies: this blocks only the owning Agent, is distinct from cursor_not_found, and resolves only via an authoritative snapshot or a compatible runtime version. The page declares the envelope contract version once as a top-level contract_version field; envelopes carry payload_schema only for typed events and no longer repeat contract_version, payload_schema_version, or provenance.", None, "EventsPageResponse", AuthKind::RemoteAccess),
    event_stream_route("get", "/agents/{agent_id}/events/stream", "agentEventsStream", "events", "Agent event stream", "Return Server-Sent Events carrying raw StreamEventEnvelope JSON data. Query parameters: after_seq, limit. SSE id is event_seq; SSE event is the audit event kind; missing replay cursors return cursor_not_found before the stream opens, carrying event_log_epoch, oldest_retained_seq, and event_head_seq from one committed read view so clients can distinguish a retained-prefix gap from an epoch change. Every delivered envelope carries the projection_effect classification per the event page contract; an event the daemon cannot safely classify is never sent or crossed: the stream stops before it, and reconnects from the last safe position stay blocked with 422 unsafe_event_gap until an authoritative snapshot or a compatible runtime version resolves the gap (only the owning Agent is blocked). If the receiver lags, the server closes the stream so clients can backfill after the last contiguous SSE id before reconnecting. Breaking change: the projection query parameter, StreamEventEnvelope.projection, StreamEventEnvelope.contract_version, and StreamEventEnvelope.provenance have been removed; the envelope contract version is declared once by the x-holon-event-contract-version response header, and payload_schema is present only on typed events.", None, AuthKind::RemoteAccess),
    route("get", "/agents/{agent_id}/messages/{message_id}", "agentMessage", "messages", "Message detail", "Return a persisted message envelope by id for the selected agent.", None, AuthKind::RemoteAccess),
    route_with_response("post", "/agents/{agent_id}/messages:batchGet", "agentMessagesBatchGet", "messages", "Batch get messages", "Return persisted message envelopes for the selected agent. Missing or cross-agent ids are reported in missing_message_ids.", Some("BatchGetMessagesRequest"), "BatchGetMessagesResponse", AuthKind::RemoteAccess),
    aide_route("get", "/agents/{agent_id}/transcript", "agentTranscript", "agents", "Recent transcript", "Return recent transcript entries. Query parameter: limit.", None, AuthKind::RemoteAccess),
    route("get", "/agents/{agent_id}/transcript/{entry_id}", "agentTranscriptEntry", "agents", "Transcript entry detail", "Return a persisted transcript entry by id for the selected agent.", None, AuthKind::RemoteAccess),
    route_with_response("post", "/agents/{agent_id}/transcript:batchGet", "agentTranscriptBatchGet", "agents", "Batch get transcript entries", "Return persisted transcript entries for the selected agent. Missing or cross-agent ids are reported in missing_entry_ids.", Some("BatchGetTranscriptEntriesRequest"), "BatchGetTranscriptEntriesResponse", AuthKind::RemoteAccess),
    route_with_response("get", "/agents/{agent_id}/tasks", "agentTasks", "tasks", "List tasks", "Return active task records by default, or bounded terminal task records. Query parameters: status (active or terminal), limit (terminal defaults to and is capped at 20).", None, "TaskListResponse", AuthKind::RemoteAccess),
    route_with_response("get", "/agents/{agent_id}/tasks/{task_id}", "agentTaskStatus", "tasks", "Task status", "Return a task lifecycle snapshot by id.", None, "TaskStatusSnapshot", AuthKind::RemoteAccess),
    route_with_response("get", "/agents/{agent_id}/tasks/{task_id}/output", "agentTaskOutput", "tasks", "Task output", "Return a task output snapshot. Query parameters: block, timeout_ms.", None, "TaskOutputResult", AuthKind::RemoteAccess),
    route_with_response("get", "/agents/{agent_id}/tool-executions/{tool_execution_id}", "agentToolExecution", "tools", "Tool execution detail", "Return a persisted tool execution record by id.", None, "ToolExecutionRecord", AuthKind::RemoteAccess),
    route_with_response("get", "/agents/{agent_id}/tool-executions/{tool_execution_id}/artifacts/{artifact_index}", "agentToolExecutionArtifact", "tools", "Tool execution artifact", "Return UTF-8 content for an artifact referenced by the selected tool execution. Artifact paths are resolved server-side and confined to the agent runtime data directory.", None, "ToolExecutionArtifactContent", AuthKind::RemoteAccess),
    route_with_response("post", "/control/agents/{agent_id}/tasks/{task_id}/input", "taskInput", "control", "Task input", "Deliver text input to a managed task.", Some("TaskInputRequest"), "TaskInputResult", AuthKind::Control),
    route_with_response("post", "/control/agents/{agent_id}/tasks/{task_id}/stop", "taskStop", "control", "Task stop", "Request cancellation for a managed task.", Some("TaskStopRequest"), "TaskStopResult", AuthKind::Control),
    route("get", "/agents/{agent_id}/work-items", "agentWorkItems", "work-items", "List work items", "Return work item records for the agent. Select all, active (including completing), or terminal history before applying limit.", None, AuthKind::RemoteAccess),
    route("get", "/agents/{agent_id}/work-items/{work_item_id}", "agentWorkItem", "work-items", "Work item detail", "Return a work item record by id.", None, AuthKind::RemoteAccess),
    aide_route("get", "/agents/{agent_id}/worktree-summary", "agentWorktreeSummary", "agents", "Worktree summary", "Return managed worktree summary for an agent.", None, AuthKind::RemoteAccess),
    route("get", "/agents/{agent_id}/timers", "agentTimers", "timers", "List timers", "Return timer records. Select all, active, or terminal (completed/cancelled) history before applying limit.", None, AuthKind::RemoteAccess),
    route("get", "/agents/{agent_id}/timers/{timer_id}", "agentTimer", "timers", "Timer detail", "Return a timer record by id.", None, AuthKind::RemoteAccess),
    route("get", "/agents/{agent_id}/skills", "agentSkills", "skills", "List agent skills", "Return skills enabled/effective for an agent.", None, AuthKind::RemoteAccess),
    route("get", "/agents/{agent_id}/skills/{skill_id}", "agentSkillDetail", "skills", "Agent skill detail", "Return metadata and SKILL.md content for a skill in the target agent's effective catalog. The agent selects the active execution-root version.", None, AuthKind::RemoteAccess),
    route("get", "/skills/catalog", "skillsCatalog", "skills", "Skills catalog", "Return the global user Skill Library catalog. Query parameter: scope.", None, AuthKind::RemoteAccess),
    route("get", "/skills/catalog/{skill_id}", "skillDetail", "skills", "Skill detail", "Return catalog metadata and SKILL.md content for a Global Skill Library skill.", None, AuthKind::RemoteAccess),
    route("get", "/workspaces/{workspace_id}/files", "workspaceFilesRoot", "workspaces", "Browse workspace root", "List directory entries at the workspace root. Query parameters: execution_root_id.", None, AuthKind::RemoteAccess),
    route("get", "/workspaces/{workspace_id}/files/{path}", "workspaceFiles", "workspaces", "Browse workspace files", "List a directory or read a file by path. Supports content negotiation: Accept: application/json returns structured metadata + content, other Accept values return raw body. Query parameters: execution_root_id, download, meta.", None, AuthKind::RemoteAccess),
    route_with_response("get", "/desktop/capabilities", "desktopCapabilities", "workspaces", "Desktop capabilities", "Explicit desktop integration available on the daemon host for authorized callers. Independent of the caller's network location; does not prove the browser and runtime share a filesystem.", None, "DesktopCapabilities", AuthKind::Control),
    route("post", "/desktop/reveal", "desktopReveal", "workspaces", "Reveal a file in Finder", "Requires explicit desktop integration, control authorization, and matching Origin. Local mode without required credentials also requires a loopback Host. Resolves the registered file locator before invoking Finder on the daemon host; authenticated remote callers are allowed.", Some("RevealFileRequest"), AuthKind::Control),
    route_with_response("post", "/file-references/resolve", "resolveFileReferences", "workspaces", "Resolve file references", "Resolve absolute paths, historical workspace URIs, or relative paths with an explicit base file into registered workspace and execution-root locations.", Some("ResolveFileReferencesRequest"), "ResolveFileReferencesResponse", AuthKind::RemoteAccess),
    route_with_response("post", "/jobs", "createJob", "jobs", "Create job", "Create an asynchronous job. Currently supports kind=skill.install for Global Skill Library installation.", Some("CreateJobRequest"), "JobResponse", AuthKind::Control),
    route_with_response("get", "/jobs/{job_id}", "jobStatus", "jobs", "Job status", "Return a generic asynchronous job snapshot by id.", None, "JobResponse", AuthKind::RemoteAccess),
    route("post", "/skills/catalog/add", "addSkillToCatalog", "skills", "Add skill to library", "Add or import a skill into the local Skill Library.", Some("AddSkillRequest"), AuthKind::Control),
    route("post", "/skills/catalog/remove", "removeSkillFromCatalog", "skills", "Remove skill from library", "Remove a skill from the local Skill Library.", Some("RemoveSkillRequest"), AuthKind::Control),
    route("post", "/skills/catalog/reconcile", "reconcileSkillCatalog", "skills", "Reconcile skill library lock", "Reconcile local Skill Library contents with .skill-lock.json, then check consistency. This does not fetch remote updates.", Some("ReconcileSkillRequest"), AuthKind::Control),
    route("post", "/skills/catalog/refresh", "refreshSkillCatalog", "skills", "Refresh runtime catalog", "Refresh runtime Skill Library catalog by rescanning local skill roots. Does not reconcile with lock file or fetch remote updates.", Some("RefreshCatalogRequest"), AuthKind::Control),
    route_with_response("post", "/skills/catalog/update", "updateSkillCatalog", "skills", "Update skill library", "Queue an asynchronous update of supported remote Skill Library entries described by .skill-lock.json. Progress and per-skill results are available through the returned job.", Some("UpdateSkillRequest"), "JobResponse", AuthKind::Control),
    route("post", "/skills/catalog/check", "checkSkillCatalog", "skills", "Check skill library", "Check Skill Library and lock-file consistency.", Some("CheckSkillRequest"), AuthKind::Control),
    route("get", "/templates/catalog", "templatesCatalog", "templates", "Template catalog", "Return the global AgentTemplate catalog (user global library + synced remote sources).", None, AuthKind::RemoteAccess),
    route("get", "/templates/catalog/{catalog_id}", "templateDetail", "templates", "Template detail", "Return template detail with full AGENTS.md content, manifest, and skill dependencies.", None, AuthKind::RemoteAccess),
    route("post", "/templates/catalog/check", "checkTemplate", "templates", "Check template", "Validate a local template directory without applying it.", Some("CheckTemplateRequest"), AuthKind::RemoteAccess),
    route("post", "/templates/remote-sources/sync", "syncTemplateRemoteSources", "templates", "Sync remote template sources", "Queue a daemon job that synchronizes configured AgentTemplate remote sources.", Some("SyncTemplateRemoteSourcesRequest"), AuthKind::Control),
    route("post", "/control/templates/install", "installTemplate", "templates", "Install template", "Install a template package from a GitHub tree URL into the user global library.", Some("InstallTemplateRequest"), AuthKind::Control),
    route("post", "/control/templates/remove", "removeTemplate", "templates", "Remove template", "Remove a template from the user global library.", Some("RemoveTemplateRequest"), AuthKind::Control),
    route_with_response("post", "/search", "runtimeSearch", "search", "Search runtime memory", "Search the same memory v2 index used by the agent MemorySearch tool.", Some("SearchRequest"), "SearchResponse", AuthKind::RemoteAccess),
    route_with_response("post", "/memory/get", "runtimeMemoryGet", "search", "Fetch runtime memory source", "Fetch exact bounded memory content by source_ref, matching the agent MemoryGet tool contract.", Some("MemoryGetRequest"), "MemoryGetResult", AuthKind::RemoteAccess),
    route("post", "/enqueue", "enqueueDefault", "ingress", "Enqueue default agent message", "Enqueue a public channel/webhook message for the default agent.", Some("EnqueueRequest"), AuthKind::RemoteAccess),
    route("post", "/agents/{agent_id}/enqueue", "enqueueAgent", "ingress", "Enqueue agent message", "Enqueue a public channel/webhook message for the named agent.", Some("EnqueueRequest"), AuthKind::RemoteAccess),
    route("post", "/control/agents/{agent_id}/tasks", "createCommandTask", "control", "Create command task", "Schedule a command task for an agent.", Some("CreateCommandTaskRequest"), AuthKind::Control),
    route_with_response("post", "/control/agents/{agent_id}/work-items", "createWorkItem", "control", "Create work item", "Create or enqueue a public work item objective.", Some("CreateWorkItemRequest"), "WorkItemRecord", AuthKind::Control),
    route_with_response("post", "/control/agents/{agent_id}/work-items/{work_item_id}/pick", "pickWorkItem", "control", "Pick work item", "Make an existing open work item the current focus for the agent.", Some("PickWorkItemRequest"), "PickWorkItemResponse", AuthKind::Control),
    route_with_response("patch", "/control/agents/{agent_id}/work-items/{work_item_id}", "updateWorkItem", "control", "Update work item", "Mutate work item objective, plan status, todo list, or blocker fields.", Some("UpdateWorkItemRequest"), "WorkItemRecord", AuthKind::Control),
    route_with_response("post", "/control/agents/{agent_id}/work-items/{work_item_id}/complete", "completeWorkItem", "control", "Complete work item", "Mark an open work item completed.", Some("CompleteWorkItemRequest"), "WorkItemRecord", AuthKind::Control),
    route_with_response("post", "/control/agents/{agent_id}/timers", "createTimer", "control", "Create timer", "Schedule a timer for an agent.", Some("CreateTimerRequest"), "TimerRecord", AuthKind::Control),
    route_with_response("patch", "/control/agents/{agent_id}/timers/{timer_id}", "editTimerContent", "control", "Edit timer content", "Update only the display title or trigger instruction. Omitted fields stay unchanged; null clears the value. The schedule and already queued wakes are not changed.", Some("TimerContentPatch"), "TimerRecord", AuthKind::Control),
    route_with_response("post", "/control/agents/{agent_id}/timers/{timer_id}/cancel", "cancelTimer", "control", "Cancel timer", "Cancel an active or paused timer. Cancellation is idempotent for already-cancelled timers; completed or missing timers return a shared error envelope.", Some("CancelTimerRequest"), "TimerRecord", AuthKind::Control),
    route_with_response("post", "/control/agents/{agent_id}/timers/{timer_id}/pause", "pauseTimer", "control", "Pause timer", "Pause future triggers without retracting an already committed timer wake. Repeated pauses preserve the frozen delay; terminal timers return a conflict.", Some("CancelTimerRequest"), "TimerRecord", AuthKind::Control),
    route_with_response("post", "/control/agents/{agent_id}/timers/{timer_id}/resume", "resumeTimer", "control", "Resume timer", "Resume from the frozen delay or the next calendar match, without making up missed triggers. Repeated resumes do not reschedule; terminal timers return a conflict.", Some("CancelTimerRequest"), "TimerRecord", AuthKind::Control),
    route("post", "/control/agents/{agent_id}/create", "createAgent", "control", "Create named agent", "Create a public named agent, optionally from a template.", Some("CreateAgentRequest"), AuthKind::Control),
    route_with_response("get", "/control/agents/tree", "agentTree", "control", "Agent tree", "Return the authenticated operator Agent tree built from canonical lineage.", None, "AgentTreeProjection", AuthKind::Control),
    route_with_response("get", "/control/agents/{agent_id}/detail", "agentDetail", "control", "Agent detail", "Return the canonical Agent identity, lifecycle, profile, and deletion detail. Active subagents are addressable by ID even when omitted from the roster.", None, "AgentDetail", AuthKind::Control),
    route_with_response("post", "/control/agents/{agent_id}/repair", "repairAgent", "control", "Repair agent bootstrap", "Retry incomplete post-create bootstrap steps without recreating the agent.", None, "AgentDetail", AuthKind::Control),
    route("post", "/control/agents/{agent_id}/quarantine/retry", "retryConstructorQuarantine", "control", "Retry one agent constructor", "Retry the normal constructor and bootstrap gate for an agent isolated by provider recovery evidence. Requires trusted local or authenticated operator control. Does not repair or bypass evidence.", None, AuthKind::Control),
    route_with_response("patch", "/control/agents/{agent_id}/name", "renameAgent", "control", "Rename agent", "Update the display name of an active Agent, including a subagent, without changing its ID or incarnation. Display names need not be unique. A declared caller is an audit trace, not an authorization grant.", Some("RenameAgentRequest"), "AgentDetail", AuthKind::Control),
    route_with_response("post", "/control/agents/{agent_id}/promote", "promoteAgent", "control", "Promote subagent", "Atomically promote a supervised subagent in place to a self-owned, persistent, independent agent while preserving its ID, incarnation, lineage, home, history, memory, work items, and workspace bindings. Rejects when the target is executing, has an in-flight invocation, or has an unsettled task result. A declared caller is an audit trace, not an authorization grant.", Some("PromoteAgentRequest"), "PromoteAgentResponse", AuthKind::Control),
    route_with_response("delete", "/control/agents/{agent_id}", "deleteAgent", "control", "Delete agent", "Fence an agent and create or return its durable deletion job. Supplying expected_incarnation without force selects the shared safe cleanup admission for ephemeral supervision-attached children. Supplying force=true previews (dry_run=true) or executes (confirm=true, expected_incarnation, reason) explicit control-plane force delete for a currently supervised private ephemeral child, archiving user deliverables by default and recording a durable agent_force_delete_requested audit.", Some("DeleteAgentRequest"), "AgentDeletionResponse", AuthKind::Control),
    route_with_response("get", "/control/agents/{agent_id}/cleanup-preflight", "preflightAgentCleanup", "control", "Preflight safe agent cleanup", "Run a read-only safe cleanup preflight for an explicit agent_id and expected_incarnation without writing, fencing, or waking the target runtime.", None, "AgentCleanupPreflightResponse", AuthKind::Control),
    route_with_response("get", "/control/agent-deletions", "listAgentDeletions", "control", "List agent deletions needing attention", "List deletion jobs parked in needs_attention with full diagnostics (deletion_id, agent_id, phase, attempts, failure_kind, last_error, workspace_conflict) for operator triage. The status filter currently accepts only needs_attention; resolving a job stays on the per-agent resolve endpoint.", None, "AgentDeletionListResponse", AuthKind::Control),
    route_with_response("get", "/control/agent-deletions/resources", "listDeletionResources", "control", "List deletion resources", "Authenticated operator only. Lists unresolved resources after identity completion by default. Supply both original deletion_id and incarnation for history, including settled roots. Pass include_incomplete=true to include handed-off records before identity completion read-only (disposal remains forbidden until identity completion), and optional execution_root_id to filter one resource.", None, "DeletionResources", AuthKind::Control),
    route("post", "/control/agent-deletions/resources", "retryDeletionResource", "control", "Retry one retained root", "Authenticated operator only. Accept one versioned retry for an eligible retryable retained root after identity completion. Never forces removal or reopens identity deletion.", Some("RetryDeletionResource"), AuthKind::Control),
    route_with_response("get", "/control/agent-deletions/{deletion_id}", "getAgentDeletionRecord", "control", "Get durable agent deletion record", "Read a durable deletion record by deletion_id, including its agent_force_delete_requested audit, handoff policy/migration metadata, linked terminal status, recovery decisions, and resource counts. Survives AgentHome removal, runtime-history GC, and same-ID reincarnation.", None, "AgentDeletionRecordResponse", AuthKind::Control),
    route_with_response("get", "/control/agents/{agent_id}/delete-status", "agentDeleteStatus", "control", "Agent deletion status", "Return the identity tombstone and current or completed deletion job. Resource counts settle separately from identity completion.", None, "AgentDeletionStatusResponse", AuthKind::Control),
    route_with_response("get", "/control/agents/{agent_id}/deletion/migrate-policy-preflight", "preflightDeletionPolicyMigration", "control", "Preflight deletion handoff policy migration", "Read-only preflight for explicitly migrating a paused pre-handoff Workspace deletion job from an identifiable policy_version (1) to 2 without skipping Workspace or bypassing #5597 reverify-workspace.", None, "DeletionPolicyMigrationPreflightResponse", AuthKind::Control),
    route_with_response("post", "/control/agents/{agent_id}/deletion/resolve", "resolveAgentDeletion", "control", "Resolve stopped agent deletion", "Abandon returns a stopped identity to active. Quarantine-worktree preserves the checkout, resolves an exact registration and resumes a workspace ownership stop or releases residue after deletion. Resume-workspace retains an unowned registration and resumes only the specified deletion job after verifying checkout absence. Retain-conflicting-root isolates a conflicting root registration untouched without mutating Git or disk and releases only proven stopped-target references so the original job can continue. Reverify-workspace re-verifies a stopped Workspace occupancy conflict or legacy released_at format false-positive on the original job against current evidence without skipping phases or resetting the retry budget. Migrate-handoff-policy explicitly migrates a paused pre-handoff Workspace job from policy_version 1 to 2 after read-only preflight confirmation. Retry-archive retries a failed archive phase without changing the archive destination.", Some("ResolveAgentDeletionRequest"), "AgentDeletionResolveResponse", AuthKind::Control),
    route("post", "/control/agents/{agent_id}/reset-callback", "resetCallback", "control", "Reset external trigger callback", "Revoke the current external trigger and provision a fresh one with a new token.", None, AuthKind::Control),
    route_with_response("get", "/control/agents/{agent_id}/inbox/status", "getInboxStatus", "control", "Get inbox status", "Returns the watermarks, unread counters, wake hold and binding health for the target agent. Does not start the agent or modify its inbox.", None, "InboxAgentStatus", AuthKind::Control),
    route_with_response("get", "/control/agents/{agent_id}/inbox/entries", "listInboxEntries", "control", "Read inbox entries", "Reads a bounded page with optional payload previews without acknowledging entries. Grouping applies within the page only.", None, "InboxReadPage", AuthKind::Control),
    route_with_response("post", "/control/agents/{agent_id}/inbox/entries/read", "readInboxEntries", "control", "Read and optionally acknowledge inbox entries", "When ack is true, acknowledges only unread entries on the returned page, including all rows folded into groups. Payload previews are limited to 16 KiB each.", Some("InboxReadRequest"), "InboxReadPage", AuthKind::Control),
    route_with_response("post", "/control/agents/{agent_id}/inbox/entries/{entry_id}/read", "readInboxEntry", "control", "Read and optionally acknowledge an inbox entry", "Reads the full detail and acknowledges the target entry only when ack is true.", Some("InboxDetailRequest"), "InboxEntryDetail", AuthKind::Control),
    route_with_response("get", "/control/agents/{agent_id}/inbox/context", "getInboxContext", "control", "Read an anchored inbox context window", "Reads the anchor and nearest preceding and following entries in the same recorded conversation, in ascending position order. This does not acknowledge entries. A missing or expired anchor returns 404.", None, "InboxContextWindow", AuthKind::Control),
    route_with_response("get", "/control/agents/{agent_id}/inbox/entries/{entry_id}", "getInboxEntry", "control", "Get inbox entry", "Reads an entry owned by the target agent. If present, the payload has exactly one of payload_json, payload_text or payload_base64. Returns 404 for an unknown or foreign entry ID.", None, "InboxEntryDetail", AuthKind::Control),
    route_with_response("get", "/control/agents/{agent_id}/inbox/lookup", "lookupInboxBusinessKey", "control", "Look up inbox deliveries by business key", "Requires exactly one of entity_key and operation_key. Returns read-only metadata in ascending position order, including acknowledged deliveries. A miss does not establish that an operation was never processed.", None, "InboxBusinessKeyPage", AuthKind::Control),
    route_with_response("post", "/control/agents/{agent_id}/inbox/ack", "ackInboxEntries", "control", "Acknowledge inbox entries", "Idempotently acknowledges explicit entry IDs or the unfiltered prefix through a position. In prefix mode, read_next optionally reads a page in the same transaction. The page cursor defaults to through_position; its filters never restrict the acknowledgement.", Some("InboxAckRequest"), "InboxAckResponse", AuthKind::Control),
    route_with_response("get", "/control/agents/{agent_id}/inbox/webhooks", "listInboxWebhooks", "control", "List inbox webhooks", "Sanitized listing of the target agent's dedicated inbox webhook bindings: binding IDs, names, status, generation, window policy, token fingerprints, optional UTC RFC 3339 binding created_at/updated_at timestamps, and health. Never returns tokens or webhook URLs.", None, "InboxWebhookListResponse", AuthKind::Control),
    route_with_response("post", "/control/agents/{agent_id}/inbox/webhooks/ensure", "ensureInboxWebhook", "control", "Ensure inbox webhook", "Idempotently create or update a named inbox webhook binding and return its capability webhook_url. Submitting an existing active binding updates its settings and reuses the current token (rotated=false); creating a new binding or reactivating a revoked binding issues a new token (rotated=true). The response contains the sensitive webhook_url and uses Cache-Control: no-store.", Some("InboxWebhookEnsureRequest"), "InboxWebhookEnsureResponse", AuthKind::Control),
    route_with_response("post", "/control/agents/{agent_id}/inbox/webhooks/rotate", "rotateInboxWebhook", "control", "Rotate inbox webhook token", "Rotate the token of a named inbox webhook binding, bumping its generation so the previous token stops resolving immediately. The response contains the new sensitive webhook_url and uses Cache-Control: no-store.", Some("InboxWebhookRotateRequest"), "InboxWebhookEnsureResponse", AuthKind::Control),
    route_with_response("post", "/control/agents/{agent_id}/inbox/webhooks/revoke", "revokeInboxWebhook", "control", "Revoke inbox webhook", "Revoke a named inbox webhook binding. The generation bump fences the token and inbound tokens stop resolving. A later ensure reactivates the binding with a fresh token.", Some("InboxWebhookRevokeRequest"), "InboxWebhookRevokeResponse", AuthKind::Control),
    route_with_response("get", "/control/agents/{agent_id}/inbox/subscriptions", "listInboxSubscriptions", "control", "List MCP inbox subscriptions", "List MCP event subscription bindings owned by the target agent.", None, "InboxMcpSubscriptionListResponse", AuthKind::Control),
    route_with_response("post", "/control/agents/{agent_id}/inbox/subscriptions", "addInboxSubscription", "control", "Add MCP inbox subscription", "Validate operator grants and server event descriptor, then idempotently open or resume an MCP event subscription for the target agent.", Some("McpSubscriptionAddRequest"), "InboxMcpSubscriptionAddResponse", AuthKind::Control),
    route_with_response("get", "/control/agents/{agent_id}/inbox/subscriptions/{binding_id}", "getInboxSubscriptionStatus", "control", "Get MCP inbox subscription status", "Return current status, checkpoint, health, and lifecycle metadata for one MCP event subscription owned by the target agent.", None, "InboxMcpSubscriptionStatusResponse", AuthKind::Control),
    route_with_response("delete", "/control/agents/{agent_id}/inbox/subscriptions/{binding_id}", "removeInboxSubscription", "control", "Remove MCP inbox subscription", "Fence the subscription generation and cancel armed wait claims before stopping the background MCP poll/stream worker.", None, "InboxMcpSubscriptionRemoveResponse", AuthKind::Control),
    // Connector management (#5140): the three per-agent MCP routes moved to
    // connector-spelled paths in one step with no compatibility aliases.
    // Shared writes require trusted management admission. Per-agent bindings
    // and sync keep generic control admission; caller identity is audit only.
    route_with_response("get", "/control/agents/{agent_id}/connectors", "listAgentConnectors", "control", "List agent connectors", "List enabled connector instances bound to the target agent with at least one event or tool exposure, without exposing raw credentials or URLs.", None, "McpInstallationListResponse", AuthKind::Control),
    route_with_response("put", "/control/agents/{agent_id}/connectors/{connector_id}/binding", "ensureAgentConnectorBinding", "control", "Ensure agent connector binding", "Add tool and event grants to the target agent's binding to one registered connector instance. Empty tool and event arrays grant all tools; an event-only binding adds no tool grant. The write commits synchronously; there is no offline deferred-write mode.", Some("ConnectorBindingUpsertRequest"), "ConnectorBindingWriteResponse", AuthKind::Control),
    route_with_response("delete", "/control/agents/{agent_id}/connectors/{connector_id}/binding", "removeAgentConnectorBinding", "control", "Remove agent connector binding grants", "Remove the selected tool and event grants from the exact agent binding. Empty tool and event arrays remove the whole binding.", Some("ConnectorBindingRemoveRequest"), "ConnectorBindingRemoveResponse", AuthKind::Control),
    route_with_response("post", "/control/agents/{agent_id}/connectors/{connector_id}/sync", "syncAgentConnector", "control", "Sync one agent connector", "Refresh the catalog of one enabled connector already bound to the target agent and return one result row (with a secret-free error object when synced is false). Unbound connectors fail closed with 403 grant_denied; the route never registers instances or creates bindings and keeps generic control admission.", None, "ConnectorSyncResponse", AuthKind::Control),
    route_with_response("get", "/control/agents/{agent_id}/connectors/{connector_id}/tools", "listAgentConnectorTools", "control", "List agent connector tools", "Discover tools exposed by a connector instance bound to the target agent and filter them to the agent's granted tool set.", None, "McpToolListResponse", AuthKind::Control),
    route_with_response("post", "/control/agents/{agent_id}/connectors/{connector_id}/tools/call", "callAgentConnectorTool", "control", "Invoke agent connector tool", "Execute one granted tool call inside the runtime host using Holon-managed credentials.", Some("McpToolCallRequest"), "McpToolCallResponse", AuthKind::Control),
    route_with_response("get", "/control/connector-packages/catalog", "listConnectorCatalog", "control", "List the connector catalog", "Discover connector packages from the built-in catalog origin. Read-only discovery of ids, versions, targets, auth, capabilities, and operations; nothing is installed and no credentials are involved.", None, "ConnectorCatalogListResponse", AuthKind::Control),
    route_with_response("post", "/control/connector-packages/install", "installConnectorPackage", "control", "Install a connector package", "Download one catalog version into $HOLON_HOME/connector-packages after verifying every file against the index digests and checking client compatibility. Installing a package grants no tool permissions; instances, credential profiles, and agent bindings are separate explicit steps.", Some("ConnectorPackageInstallRequest"), "ConnectorPackageInstallResponse", AuthKind::Control),
    route_with_response("post", "/control/connector-packages/import", "importConnectorPackage", "control", "Import a custom connector package", "Import a custom OpenAPI 3 document from a file, paste, or anonymous HTTPS URL into the custom package store. The document is validated (single document, in-document references only, one of none or bearer auth), the manifest is completed, and the full local copy is digest-locked; the URL fetch follows host outbound rules, never follows redirects, never sends credentials, and never persists URL parameters. Importing grants no permissions; a same version with different content is rejected.", Some("ConnectorPackageImportRequest"), "ConnectorPackageImportResponse", AuthKind::Control),
    route_with_response("get", "/control/connector-packages/{source}/{id}/{version}/export", "exportConnectorPackage", "control", "Export connector package files", "Return the secret-free declarative files of an installed package for contribution: exactly the files recorded in the package lock, for example the manifest, document, and any extra files such as a README, each re-verified against the lock first. Credential profiles, grants, bindings, and the local lock file are never exported.", None, "ConnectorPackageExportResponse", AuthKind::Control),
    route_with_response("get", "/control/connector-packages/{source}/{id}/{version}/oauth/authorization-code", "getConnectorPackageOAuthAuthorizationCodeCapabilities", "control", "Check connector package OAuth Authorization Code support", "Discover whether an installed OAuth connector package supports Authorization Code + PKCE S256 with public dynamic client registration and whether the host has a valid deployer-configured non-loopback HTTPS callback_base_url. Read-only; never registers clients, writes sessions, creates credentials, or modifies configuration.", None, "ConnectorPackageOAuthAuthCodeCapabilitiesResponse", AuthKind::Control),
    route_with_response("post", "/control/connector-packages/{source}/{id}/{version}/oauth/authorization-code/start", "startConnectorPackageOAuthAuthorizationCodeLogin", "control", "Start connector package OAuth Authorization Code login", "Start a headless Authorization Code + PKCE S256 login session for an installed OAuth connector package using the host's fixed deployer-configured non-loopback HTTPS callback_base_url plus /oauth/callback. Persists a single-use 15-minute session in oauth_sessions and returns the authorization URL, session handle, expiry, and fixed redirect URI.", Some("ConnectorPackageOAuthAuthCodeStartRequest"), "ConnectorPackageOAuthAuthCodeStartResponse", AuthKind::Control),
    route_with_response("post", "/control/connector-packages/{source}/{id}/{version}/oauth/authorization-code/complete", "completeConnectorPackageOAuthAuthorizationCodeLogin", "control", "Complete connector package OAuth Authorization Code login", "Validate a pasted full OAuth callback URL or raw authorization code against the persisted single-use PKCE session, consume the session atomically under the shared credential store lock before token exchange, exchange the code with the PKCE verifier, and persist the new OAuth credential profile.", Some("ConnectorPackageOAuthAuthCodeCompleteRequest"), "ConnectorPackageOAuthAuthCodeCompleteResponse", AuthKind::Control),
    route_with_response("get", "/control/connector-packages/{source}/{id}/{version}/oauth/device", "getConnectorPackageOAuthDeviceCapabilities", "control", "Check connector package OAuth Device Code support", "Discover whether an installed OAuth connector package supports OAuth Device Code login via discovered device_authorization_endpoint or a verified official Remote MCP package auth.deviceCode fallback. Read-only; never registers clients, creates credentials, or modifies configuration.", None, "ConnectorPackageOAuthDeviceCapabilitiesResponse", AuthKind::Control),
    route_with_response("post", "/control/connector-packages/{source}/{id}/{version}/oauth/device/start", "startConnectorPackageOAuthDeviceLogin", "control", "Start connector package OAuth Device Code login", "Start an OAuth Device Code login flow for an installed OAuth connector package, returning the verification URI, user code, expiry, and background polling job. Persists the new OAuth credential profile only after authorization succeeds.", Some("ConnectorPackageOAuthDeviceStartRequest"), "ConnectorPackageOAuthDeviceStartResponse", AuthKind::Control),
    route_with_response("post", "/control/connector-packages/oauth/device/{job_id}/cancel", "cancelConnectorPackageOAuthDeviceLogin", "control", "Cancel connector package OAuth Device Code login", "Cancel an active connector package OAuth Device Code login job so no credential profile is persisted and the profile ID can be retried immediately.", None, "ConnectorPackageOAuthDeviceCancelResponse", AuthKind::Control),
    route_with_response("get", "/control/connector-packages", "listConnectorPackages", "control", "List installed connector packages", "List packages in the local connector package store with their locked source, version, target, and auth type. Served from the local store only; no catalog access.", None, "ConnectorPackageListResponse", AuthKind::Control),
    route_with_response("delete", "/control/connector-packages/{source}/{id}/{version}", "uninstallConnectorPackage", "control", "Uninstall a connector package", "Remove one installed package. Blocked with 409 package_in_use while any connector instance still references the exact version; credential profiles and other packages are never touched.", None, "ConnectorPackageUninstallResponse", AuthKind::Control),
    route_with_response("post", "/control/connectors/{connector_id}/upgrade", "upgradeConnectorPackage", "control", "Upgrade a package-backed connector instance", "Switch a package-backed instance to a newer catalog version. Without confirm this stages and verifies the target and returns the diff plus required confirmations; with confirm it installs the target package and commits the switch in one audited configuration transaction, keeping the old package for rollback. Target or auth changes and new operations covered by existing bindings require explicit item-by-item confirmation.", Some("ConnectorPackageSwitchRequest"), "ConnectorPackageSwitchResponse", AuthKind::Control),
    route_with_response("post", "/control/connectors/{connector_id}/rollback", "rollbackConnectorPackage", "control", "Roll back a package-backed connector instance", "Switch a package-backed instance back to an already installed older version. The target is read from the local package store with no catalog access; the same diff and confirmation rules as upgrade apply before the atomic configuration switch.", Some("ConnectorPackageSwitchRequest"), "ConnectorPackageSwitchResponse", AuthKind::Control),
    route_with_response("get", "/control/connectors", "listConnectors", "control", "List connector instances", "List registered connector instances with sanitized registration metadata only; raw URLs and credential values are never returned and credential profiles are reported by reference.", None, "ConnectorDefinitionListResponse", AuthKind::Control),
    route_with_response("get", "/control/connectors/{connector_id}", "getConnector", "control", "Get connector instance", "Return one registered connector instance with its editable definition (including stdio env for authenticated control-plane operators), bindings, and locally cached catalog summary, or 404 connector_not_found.", None, "ConnectorDefinitionShowResponse", AuthKind::Control),
    route_with_response("put", "/control/connectors/{connector_id}", "ensureConnector", "control", "Ensure connector instance", "Create or update one connector instance registration and return its sanitized view. Enabled manual MCP stdio connectors validate that the configured command exists and is executable before committing, failing with 400 connector_command_unavailable otherwise. The write commits synchronously with no offline deferred-write mode, and requires shared management admission: trusted Unix socket, valid control token, or authenticated session.", Some("ConnectorInstanceConfigFile"), "ConnectorDefinitionWriteResponse", AuthKind::Control),
    route_with_response("delete", "/control/connectors/{connector_id}", "deleteConnector", "control", "Delete connector instance", "Remove one connector instance registration and its agent bindings in one configuration transaction. Referenced credential profiles are not deleted. Requires shared management admission.", None, "ConnectorDefinitionRemoveResponse", AuthKind::Control),
    route_with_response("put", "/control/connectors/{connector_id}/enabled", "setConnectorEnabled", "control", "Set connector instance enabled", "Enable or disable one connector instance without deleting the registration or credential profile. Enabling a manual MCP stdio connector validates that the configured command exists and is executable before committing, failing with 400 connector_command_unavailable otherwise. Both changes require shared management admission.", Some("ConnectorEnabledRequest"), "ConnectorDefinitionWriteResponse", AuthKind::Control),
    route_with_response("put", "/control/connectors/{connector_id}/launch-approval", "setConnectorLaunchApproval", "control", "Approve or revoke MCP package command launch", "Explicitly approve or revoke launching the declared stdio command for an MCP package connector instance. Approving verifies the local package lock, manifest command/args, required typed config, and non-HTTP-bound credential profile without spawning a subprocess; revoking evicts active pooled sessions.", Some("ConnectorLaunchApprovalRequest"), "ConnectorDefinitionWriteResponse", AuthKind::Control),
    route_with_response("get", "/control/connectors/{connector_id}/sessions", "listConnectorSessions", "control", "List active connector MCP sessions", "List active pooled MCP tool sessions for an explicit connector instance across all agents, or filter by an explicit agent_id query parameter. Declared caller context is for audit tracing only and never restricts visibility to self.", None, "McpConnectorSessionListResponse", AuthKind::Control),
    route_with_response("post", "/control/connectors/{connector_id}/sessions/kill", "killConnectorSession", "control", "Kill one connector MCP session", "Evict and close one active pooled MCP tool session matching the exact session_key under the target connector instance. The next tool call rebuilds the session using existing pool logic.", Some("McpConnectorSessionKillRequest"), "McpConnectorSessionKillResponse", AuthKind::Control),
    route_with_response("post", "/control/connectors/{connector_id}/sessions/restart", "restartConnectorSessions", "control", "Restart all connector MCP sessions", "Evict all pooled MCP tool sessions and cancel/rebuild all active MCP subscription poll/stream workers for the target connector instance without modifying binding generation, remote checkpoints, or connector configuration.", None, "McpConnectorSessionRestartResponse", AuthKind::Control),
    route_with_response("post", "/control/connectors", "syncConnectors", "control", "Sync connector catalogs", "Refresh the catalogs of enabled connector instances in the daemon and return HTTP 200 with per-instance results (each row with synced: false includes a secret-free error object; bulk sync executes targets independently without rolling back successful catalogs). Omit connector_id in the JSON body to sync all enabled instances. Requires shared management admission.", Some("ConnectorSyncRequest"), "ConnectorSyncResponse", AuthKind::Control),
    route_with_response("post", "/control/connectors/normalize", "normalizeConnectors", "control", "Normalize connector access configuration", "Idempotently materialize legacy connector bindings into canonical connectors.access on disk through an audited configuration transaction without deleting legacy bindings.", None, "ConnectorNormalizeResponse", AuthKind::Control),
    route_with_response("get", "/control/agents/{agent_id}/external-triggers", "listExternalTriggers", "control", "List external triggers", "Read-only diagnostic list of retained active and revoked external triggers for the target agent. Cursor pagination over (created_at desc, external_trigger_id desc) with an optional exact 16-hex token fingerprint filter. Returns metadata and fingerprints only; tokens, full hashes, and callback URLs are never included. The top-level callback_base_url_is_loopback flag reports whether the configured callback host is localhost, 127.0.0.1, or ::1; it does not establish that any other host is publicly reachable.", None, "ExternalTriggerListResponse", AuthKind::Control),
    route_with_response("post", "/control/agents/{agent_id}/external-triggers/ensure", "ensureExternalTrigger", "control", "Ensure external trigger", "Idempotently return the target agent's single active default wake_hint external trigger, provisioning a new one when no active default remains. The response contains the sensitive trigger_url and uses Cache-Control: no-store. Reusing an existing verified capability records a sanitized audit event without the URL or token; concurrent requests never provision a second active default.", None, "ExternalTriggerEnsureResponse", AuthKind::Control),
    route_with_response("post", "/control/agents/{agent_id}/external-triggers/revoke", "revokeExternalTrigger", "control", "Revoke external trigger", "Revoke the target agent's current active default external trigger, or one explicit external trigger owned by the agent. An omitted body or empty JSON object revokes the current default and returns revoked: null when no active default remains. An explicit unknown or foreign external_trigger_id returns 404. A later ensure provisions a fresh token.", Some("ExternalTriggerRevokeRequest"), "ExternalTriggerRevokeResponse", AuthKind::Control),
    route("post", "/control/agents/{agent_id}/external-triggers/{external_trigger_id}/reveal", "revealExternalTrigger", "control", "Reveal external trigger token", "Read the stored plain-text callback token for one active external trigger. Uses ordinary control admission like ensure, including trusted-local access and supported sessions. No additional static control token is required. Responses use Cache-Control: no-store. Answers 404 when the target or trigger is absent, 409 trigger_not_active when revoked, and 409 token_unavailable when no stored token can be safely verified against its hash.", None, AuthKind::Control),
    route("post", "/control/agents/{agent_id}/workspace/attach", "attachWorkspace", "control", "Attach workspace", "Attach a workspace path to an agent.", Some("AttachWorkspaceRequest"), AuthKind::Control),
    route_with_response("get", "/control/workspaces", "listWorkspaces", "control", "List registered workspaces", "Read the caller's own workspace bindings, an explicitly selected agent's bindings, or the complete registry. A declared agent caller may only read its own bindings. Without a declared caller, select exactly one of agent or all=true.", None, "WorkspaceListResponse", AuthKind::Control),
    route_with_response("post", "/control/workspaces/repair", "repairWorkspace", "control", "Repair workspace registration", "Repair one unreferenced legacy workspace registration, without attaching or switching any agent.", Some("RepairWorkspaceRequest"), "WorkspaceRepairResponse", AuthKind::Control),
    route("post", "/control/agents/{agent_id}/workspace/exit", "exitWorkspace", "control", "Exit workspace", "Return an agent to its default AgentHome workspace.", Some("ExitWorkspaceRequest"), AuthKind::Control),
    route("post", "/control/agents/{agent_id}/workspace/detach", "detachWorkspace", "control", "Detach workspace", "Detach a workspace binding by workspace id.", Some("DetachWorkspaceRequest"), AuthKind::Control),
    route_with_response("get", "/control/agents/{agent_id}/workspace/state", "workspaceState", "control", "Workspace state", "Read the target agent's active workspace, execution root, cwd, attached workspaces, registered worktrees, and non-exclusive usage (`intent: read|write`, `exclusive: false`, independent `effective_access`). Defaults to `include_removed=false`, `include_git_status=false`, and `refresh=false`, omitting inactive soft-deleted tombstones and skipping per-worktree `git status` subprocesses unless explicitly requested. Concurrent writers on the same root can interfere; create a separate worktree when isolation matters. Contract parity with the GetWorkspaceState built-in tool; the tool is not removed. Declared caller headers are traces, not authorization.", None, "WorkspaceStateResult", AuthKind::Control),
    route_with_response("post", "/control/agents/{agent_id}/workspace/switch", "switchWorkspace", "control", "Switch workspace", "Switch the target agent's active workspace projection. Body aligned with SwitchWorkspaceArgs: exactly one of workspace_id, execution_root_id, or path, with optional cwd and non-exclusive intent (`read` or `write`). Explicit `exclusive: true` or legacy `access_mode: exclusive_write` is rejected before mutation; concurrent writers on the same root can interfere, so create a separate worktree when isolation matters. Reuses the SwitchWorkspace runtime validation and switch logic; the built-in tool is not removed.", Some("SwitchWorkspaceRequest"), "SwitchWorkspaceResult", AuthKind::Control),
    route_with_response("post", "/control/agents/{agent_id}/worktrees", "createWorktree", "control", "Create worktree", "Create or safely reuse a managed worktree from an attached workspace when filesystem isolation from concurrent writers matters. Body aligned with CreateWorktreeArgs; registered-worktree and unmerged-branch protections of the shared runtime path apply unchanged.", Some("CreateWorktreeRequest"), "CreateWorktreeResult", AuthKind::Control),
    route_with_response("post", "/control/agents/{agent_id}/worktrees/remove", "removeWorktree", "control", "Remove worktree", "Remove a registered worktree. Body aligned with RemoveWorktreeArgs: exactly one of execution_root_id or path. Removal refuses dirty, locked, unregistered, canonical, or live-referenced roots and keeps unmerged branches; the built-in tool is not removed.", Some("RemoveWorktreeRequest"), "RemoveWorktreeResult", AuthKind::Control),
    route_with_response("post", "/control/workspaces/{workspace_id}/reconcile", "reconcileWorkspaceRoots", "control", "Reconcile worktree registrations", "Preview stale registrations for one workspace. With apply=true, independently recheck and archive eligible registrations without changing Git or files.", Some("WorkspaceReconcileRequest"), "WorkspaceReconcileReport", AuthKind::Control),
    route("get", "/control/agents/{agent_id}/timezone", "getAgentTimezone", "control", "Get agent timezone", "Return the effective agent timezone.", None, AuthKind::Control),
    route("post", "/control/agents/{agent_id}/timezone", "setAgentTimezone", "control", "Set agent timezone", "Set an IANA timezone override.", Some("SetAgentTimezoneRequest"), AuthKind::Control),
    route("post", "/control/agents/{agent_id}/timezone/clear", "clearAgentTimezone", "control", "Clear agent timezone", "Restore runtime timezone fallback.", Some("ClearAgentTimezoneRequest"), AuthKind::Control),
    route("post", "/control/agents/{agent_id}/model", "setAgentModel", "control", "Set agent model override", "Set an agent model override and optional reasoning effort.", Some("SetAgentModelRequest"), AuthKind::Control),
    route("post", "/control/agents/{agent_id}/model/clear", "clearAgentModel", "control", "Clear agent model override", "Clear an agent model override.", Some("ClearAgentModelRequest"), AuthKind::Control),
    route("post", "/control/agents/{agent_id}/acp-model", "setAgentAcpModel", "control", "Save an ACP model or thinking-level request", "Set or clear the ACP model and/or thinking_level request for the current agent incarnation, without starting an agent or contacting the harness. A successful response acknowledges storage only.", Some("SetAgentAcpModelRequest"), AuthKind::Control),
    route("post", "/control/agents/{agent_id}/acp-model/refresh", "refreshAgentAcpModels", "control", "Refresh ACP model and thinking-level choices", "Probe the agent's configured ACP harness profile in an isolated, read-only process to refresh cached selectable model and thinking-level choices without activating the agent or mutating its session state.", None, AuthKind::Control),
    route("post", "/control/agents/{agent_id}/control", "controlAgent", "control", "Control agent lifecycle", "Submit a lifecycle control action.", Some("ControlRequest"), AuthKind::Control),
    route("post", "/control/agents/{agent_id}/current-run/abort", "abortCurrentRun", "control", "Abort current run", "Request abort for the current agent run.", Some("AbortCurrentRunRequest"), AuthKind::Control),
    route("get", "/control/agents/{agent_id}/acp-interactions", "listAcpInteractions", "control", "List pending ACP interactions", "List pending ACP permission and elicitation requests for a loaded agent.", None, AuthKind::Control),
    route("post", "/control/agents/{agent_id}/acp-interactions/{interaction_id}", "resolveAcpInteraction", "control", "Resolve ACP interaction", "Answer one pending ACP permission or elicitation request with an operator decision or form content.", None, AuthKind::Control),
    route_with_response("post", "/control/agents/{agent_id}/prompt", "controlPrompt", "control", "Submit operator prompt", "Submit a trusted operator prompt through the control plane.", Some("ControlPromptRequest"), "EnqueueResponse", AuthKind::Control),
    route_with_response("post", "/control/remote-messages", "controlRemoteMessage", "control", "Accept a remote message", "Deliver an ordinary message to an existing target. Invoke returns a recoverable invocation ID, not a task.", Some("RemoteMessageRequest"), "RemoteMessageReceipt", AuthKind::Control),
    route_with_response("get", "/control/remote-invocations/{id}", "controlRemoteInvocation", "control", "Read a remote invocation", "Read the first explicit reply under the authenticated principal and current target policy.", None, "RemoteInvocation", AuthKind::Control),
    route_with_response("post", "/control/agents/{agent_id}/send-message", "controlSendAgentMessage", "control", "Send agent message", "Send a direct agent-to-agent message as the path agent using the shared agent messaging service and caller authority.", Some("ControlAgentSendMessageRequest"), "AgentMessageDeliveryReceipt", AuthKind::Control),
    route_with_response("post", "/control/agents/{agent_id}/invoke", "controlInvokeAgent", "control", "Invoke agent", "Invoke an existing agent or create and invoke a supervised subagent as the path agent, returning a tracked invocation task handle.", Some("ControlAgentInvokeRequest"), "AgentInvocationReceipt", AuthKind::Control),
    route_with_response("post", "/control/agents/{agent_id}/enqueue", "controlEnqueueAgent", "control", "Enqueue internal follow-up", "Enqueue an internal follow-up message for the target agent using the Enqueue tool contract and self-enqueue authority cap.", Some("ControlAgentEnqueueRequest"), "EnqueueResult", AuthKind::Control),
    route_with_response("get", "/control/agents/{agent_id}/queue/dispositions", "queueDispositions", "control", "List queue dispositions", "Return metadata-only dispositions and counts for the current agent incarnation. Requires trusted local control or authenticated operator control.", None, "QueueDispositionsPage", AuthKind::Control),
    RouteSpec {
        response_kind: ResponseKind::NoContent,
        ..route("post", "/control/agents/{agent_id}/queue/dead-letters/{message_id}/ack", "acknowledgeQueueDeadLetter", "control", "Acknowledge dead letter", "Idempotently hide a current-incarnation dead letter from the default view without changing delivery state or audit history. Requires trusted local control or authenticated operator control.", Some("AckDeadLetterRequest"), AuthKind::Control)
    },
    route("post", "/control/agents/{agent_id}/operator-bindings", "createOperatorTransportBinding", "control", "Create operator binding", "Create or update a remote operator transport binding.", Some("OperatorTransportBindingRequest"), AuthKind::Control),
    route("post", "/control/agents/{agent_id}/operator-ingress", "operatorIngress", "control", "Operator ingress", "Deliver an authenticated remote operator prompt.", Some("OperatorIngressRequest"), AuthKind::Control),
    route("get", "/control/runtime/readiness", "runtimeReadiness", "runtime", "Runtime readiness", "Return daemon readiness metadata.", None, AuthKind::Control),
    route("get", "/control/runtime/status", "runtimeStatus", "runtime", "Runtime status", "Return daemon status and runtime activity metadata.", None, AuthKind::Control),
    route_with_response("get", "/control/runtime/performance", "runtimePerformance", "runtime", "Runtime performance diagnostics", "Return bounded in-process performance diagnostics for HTTP, projections, DB, reader pools, and scheduler activity.", None, "PerformanceDiagnosticsSnapshot", AuthKind::Control),
    openmetrics_route("get", "/control/runtime/metrics", "runtimeMetrics", "runtime", "Runtime OpenMetrics", "Return a bounded, low-cardinality OpenMetrics snapshot for runtime performance and diagnostics; reader pools use only fixed labels.", AuthKind::Control),
    route_with_response("get", "/control/runtime/traces", "runtimeTraces", "runtime", "Recent runtime traces", "Return summaries for the bounded in-memory recent trace ring.", None, "RecentTraceSummaryList", AuthKind::Control),
    route_with_response("get", "/control/runtime/traces/search", "runtimeTraceSearch", "runtime", "Search runtime traces", "Search the bounded in-memory recent trace ring and retained persistent diagnostics by trace or span attributes.", None, "RecentTraceSummaryList", AuthKind::Control),
    route_with_response("get", "/control/runtime/traces/{trace_id}", "runtimeTrace", "runtime", "Runtime trace waterfall", "Return the recorded span waterfall for a recent or retained persistent trace.", None, "RecentTrace", AuthKind::Control),
    route_with_response("get", "/control/runtime/config", "runtimeConfig", "runtime", "Runtime config", "Return the daemon effective runtime configuration surface.", None, "RuntimeConfigReadResponse", AuthKind::Control),
    route_with_response("patch", "/control/runtime/config", "runtimeConfigUpdate", "runtime", "Update runtime config", "Persist runtime-mutable config updates and classify their effect as restart/reload-required or rejected.", Some("RuntimeConfigUpdateRequest"), "RuntimeConfigUpdateResponse", AuthKind::Control),
    route_with_response("get", "/control/network/tailscale/serve", "tailscaleServeStatus", "network", "Tailscale Serve status", "Return the desired and actual Tailscale Serve state, including conflicts.", None, "TailscaleServeStatus", AuthKind::Control),
    route_with_response("post", "/control/network/tailscale/serve/enable", "enableTailscaleServe", "network", "Enable Tailscale Serve", "Enable the Holon root Serve rule without replacing a conflicting rule, then persist the desired state.", None, "TailscaleServeStatus", AuthKind::Control),
    route_with_response("post", "/control/network/tailscale/serve/disable", "disableTailscaleServe", "network", "Disable Tailscale Serve", "Disable the Holon root Serve rule without removing another rule, then persist the desired state.", None, "TailscaleServeStatus", AuthKind::Control),
    route_with_response("post", "/control/runtime/decision/test", "testDecision", "runtime", "Test Decision provider", "Run a fixed, side-effect-free Decision provider smoke test without returning credentials or mutating configuration.", Some("RuntimeDecisionTestRequest"), "RuntimeDecisionTestResponse", AuthKind::Control),
    route_with_response("post", "/control/runtime/config/migrate-model-routes", "migrateModelConfigRoutes", "runtime", "Migrate model config routes", "Inspect legacy model route references or persist a complete canonical migration across config.json and agent state.", Some("ModelConfigMigrationRequest"), "ModelConfigMigrationReport", AuthKind::Control),
    route("get", "/control/runtime/decision/local-onnx/preset/{preset}", "runtimeDecisionLocalOnnxPreset", "runtime", "Local ONNX preset status", "Return the managed-cache status for a local ONNX decision preset.", None, AuthKind::Control),
    route("post", "/control/runtime/decision/local-onnx/preset/{preset}", "runtimeDecisionLocalOnnxPresetDownload", "runtime", "Download local ONNX preset", "Explicitly download and verify a local ONNX decision preset into the managed cache.", None, AuthKind::Control),
    route("delete", "/control/runtime/decision/local-onnx/preset/{preset}", "runtimeDecisionLocalOnnxPresetCancel", "runtime", "Cancel local ONNX preset download", "Remove an incomplete managed-cache download without changing Decision configuration.", None, AuthKind::Control),
    route("get", "/control/runtime/credentials", "runtimeCredentials", "runtime", "Runtime credential profiles", "List credential profiles stored in the runtime credential store.", None, AuthKind::Control),
    route("put", "/control/runtime/credentials/{profile}", "setRuntimeCredential", "runtime", "Set runtime credential", "Set an API key credential profile in the runtime credential store.", Some("SetCredentialRequest"), AuthKind::Control),
    route("delete", "/control/runtime/credentials/{profile}", "deleteRuntimeCredential", "runtime", "Delete runtime credential", "Remove a credential profile from the runtime credential store.", None, AuthKind::Control),
    route("post", "/auth/codex/device/start", "startCodexDeviceLogin", "auth", "Start Codex device login", "Request an OpenAI Codex device code and start a background job that persists the OAuth credential profile after user authorization.", None, AuthKind::Control),
    route("post", "/auth/{provider}/device/start", "startOAuthDeviceLogin", "auth", "Start OAuth device login", "Request a provider OAuth device code and start a background job that persists the OAuth credential profile after user authorization. Supported providers include openai-codex, xai, and github-copilot (which uses a bundled public OAuth app by default, with optional client id overrides).", None, AuthKind::Control),
    route_with_response("get", "/auth/method", "authMethod", "auth", "Authentication method", "Return the configured authentication mode and independent CLI OIDC login capabilities (`native_oidc_loopback`, `device_login`).", None, "AuthMethodResponse", AuthKind::None),
    route_with_response("post", "/auth/device/start", "deviceLoginStart", "auth", "Start Holon cross-device CLI login", "Create a short-lived in-memory cross-device CLI authorization transaction in OIDC mode. Returns same-origin `/device` verification_uri, user_code, private device_code, expires_in, and interval.", Some("DeviceLoginStartRequest"), "DeviceLoginStartResponse", AuthKind::None),
    route("post", "/auth/device/poll", "deviceLoginPoll", "auth", "Poll Holon cross-device CLI login", "Poll a pending cross-device CLI authorization with the private device_code. Returns pending/slow_down status or atomically claims one independent Holon Session (`NativeSessionResponse`) once approved.", Some("DeviceLoginPollRequest"), AuthKind::None),
    route_with_response("post", "/auth/device/cancel", "deviceLoginCancel", "auth", "Cancel Holon cross-device CLI login", "Cancel a pending or unclaimed cross-device CLI authorization transaction using its private device_code.", Some("DeviceLoginCancelRequest"), "DeviceLoginCancelResponse", AuthKind::None),
    route_with_response("post", "/auth/device/lookup", "deviceLoginLookup", "auth", "Inspect cross-device CLI login request", "Look up a pending cross-device CLI authorization by user_code using an authenticated Web OIDC browser session and same-origin anti-CSRF headers.", Some("DeviceLoginLookupRequest"), "DeviceLoginLookupResponse", AuthKind::RemoteAccess),
    route_with_response("post", "/auth/device/decision", "deviceLoginDecision", "auth", "Approve or deny cross-device CLI login", "Explicitly approve or deny a previously inspected cross-device CLI authorization using an authenticated Web OIDC browser session, same-origin anti-CSRF headers, and the session-bound confirmation_token.", Some("DeviceLoginDecisionRequest"), "DeviceLoginDecisionResponse", AuthKind::RemoteAccess),
    route_with_response("post", "/auth/session/exchange", "sessionExchange", "auth", "Exchange session credential", "Exchange a static or bootstrap credential for a revocable session credential and browser session cookie.", Some("SessionExchangeRequest"), "SessionResponse", AuthKind::None),
    route_with_response("post", "/auth/session/exchange/native", "sessionExchangeNative", "auth", "Exchange native session credential", "Exchange a static or bootstrap credential for a revocable session credential and native session response.", Some("SessionExchangeRequest"), "NativeSessionResponse", AuthKind::None),
    route_with_response("post", "/auth/pairing/issue", "pairingIssue", "auth", "Issue pairing ticket", "Issue a short-lived, single-use local pairing ticket. Requires an explicit control token or session.", None, "PairingIssueResponse", AuthKind::Control),
    route_with_response("post", "/auth/pairing/redeem", "pairingRedeem", "auth", "Redeem pairing ticket", "Exchange a one-time pairing ticket for a browser session cookie.", Some("PairingRedeemRequest"), "SessionResponse", AuthKind::None),
    route_with_response("post", "/auth/pairing/redeem/native", "pairingRedeemNative", "auth", "Redeem native pairing ticket", "Exchange a one-time pairing ticket for a native session credential.", Some("PairingRedeemRequest"), "NativeSessionResponse", AuthKind::None),
    route_with_response("get", "/auth/session/me", "sessionMe", "auth", "Current session user", "Return the identity behind the current session: the authenticated OIDC user, or the stable local control identity for static-token deployments.", None, "CurrentUserResponse", AuthKind::None),
    route("post", "/control/runtime/shutdown", "runtimeShutdown", "runtime", "Runtime shutdown", "Request graceful runtime shutdown.", None, AuthKind::Control),
    route("post", "/control/agents/{agent_id}/debug-prompt", "debugPrompt", "control", "Debug prompt", "Render a diagnostic prompt preview.", Some("DebugPromptRequest"), AuthKind::Control),
    route("post", "/control/agents/{agent_id}/wake", "controlWake", "control", "Wake agent", "Submit a trusted wake hint.", Some("ControlWakeRequest"), AuthKind::Control),
    route_with_response("get", "/control/agents/{agent_id}/scheduler-repair", "inspectSchedulerRepair", "control", "Inspect scheduler repair state", "Return active waits, queued wake-only messages, current source-revision drift, and retained-source repair-block diagnostics. Inspection does not authorize replay.", None, "SchedulerRepairInspection", AuthKind::Control),
    route_with_response("post", "/control/agents/{agent_id}/scheduler-repair", "applySchedulerRepair", "control", "Apply scheduler repair", "Dry-run or apply one OCC-guarded scheduler repair operation. Non-dry-run requests create and verify a SQLite backup before committing and emit an audit event.", Some("SchedulerRepairRequest"), "SchedulerRepairResult", AuthKind::Control),
    route_with_response("get", "/control/agents/{agent_id}/deletion/repair", "inspectAgentDeletionRepair", "control", "Inspect agent deletion repair", "Return a read-only audit diagnosis for historical deletion limbo without mutating identity, deletion, queue, task, or workspace state.", None, "AgentDeletionRepairResponse", AuthKind::Control),
    route_with_response("post", "/control/agents/{agent_id}/deletion/repair", "applyAgentDeletionRepair", "control", "Apply agent deletion repair", "Dry-run or apply an evidence-guarded repair for historical deletion limbo. Applying requires the exact evidence snapshot and dry-run confirmation token.", Some("AgentDeletionRepairRequest"), "AgentDeletionRepairResponse", AuthKind::Control),
    route("post", "/callbacks/wake/{callback_token}", "callbackWake", "callbacks", "Callback wake ingress (deprecated)", "Deprecated compatibility alias for /api/inbox/webhooks/{webhook_token}. Resolves inbox webhook tokens first and falls back to active legacy external triggers, committing events into the Event Inbox ledger and returning Deprecation: true.", Some("CallbackBody"), AuthKind::Capability),
    route("post", "/inbox/webhooks/{webhook_token}", "inboxWebhookIngress", "ingress", "Inbox webhook ingress", "Dedicated capability-token ingress for the event inbox ledger. Standard headers select idempotency key, event name, group key, subject, and wake class. Commits the entry to the inbox database without taking the runtime write lock and returns 202 with the disposition; an asynchronous bridge delivers one merged wake.", Some("CallbackBody"), AuthKind::Capability),
    route("post", "/control/agents/{agent_id}/skills/enable", "enableSkill", "skills", "Enable agent skill", "Enable a locally known skill for an agent.", Some("EnableSkillRequest"), AuthKind::Control),
    route("post", "/control/agents/{agent_id}/skills/disable", "disableSkill", "skills", "Disable agent skill", "Uninstall an agent-local skill installation for an agent. Does not manage workspace or shared user-library skills (returns 409 skill_not_agent_installed when only provided by those sources) and reports any remaining effective source after removal.", Some("DisableSkillRequest"), AuthKind::Control),
    route("post", "/control/agents/{agent_id}/skills/install", "installSkill", "skills", "Install skill compatibility alias", "Compatibility alias for older agent skill install behavior.", Some("InstallSkillRequest"), AuthKind::Control),
    route("post", "/control/agents/{agent_id}/skills/uninstall", "uninstallSkill", "skills", "Uninstall skill compatibility alias", "Compatibility alias for /skills/disable (uninstalls an agent-local skill installation with the same error and remaining-source contract).", Some("UninstallSkillRequest"), AuthKind::Control),
    aide_route("get", "/status", "defaultStatus", "compat", "Default agent status alias", "Compatibility alias for the default agent status route. detail=full is deprecated (#5336): it still returns the complete AgentSummary read model during the deprecation window, but will be removed in a future breaking release; prefer compact plus dedicated detail queries.", None, AuthKind::RemoteAccess),
    aide_route("get", "/briefs", "defaultBriefs", "compat", "Default agent briefs alias", "Compatibility alias for the default agent briefs route. Query parameter: limit.", None, AuthKind::RemoteAccess),
    route_with_response("get", "/state", "defaultState", "compat", "Default agent state alias", "Compatibility alias for the default agent state route.", None, "AgentStateSnapshotDto", AuthKind::RemoteAccess),
    aide_route("get", "/transcript", "defaultTranscript", "compat", "Default agent transcript alias", "Compatibility alias for the default agent transcript route. Query parameter: limit.", None, AuthKind::RemoteAccess),
    aide_route("get", "/worktree-summary", "defaultWorktreeSummary", "compat", "Default agent worktree summary alias", "Compatibility alias for the default agent worktree summary route.", None, AuthKind::RemoteAccess),
];

const fn route(
    method: &'static str,
    path: &'static str,
    operation_id: &'static str,
    tag: &'static str,
    summary: &'static str,
    description: &'static str,
    request_schema: Option<&'static str>,
    auth: AuthKind,
) -> RouteSpec {
    RouteSpec {
        method,
        path,
        operation_id,
        tag,
        summary,
        description,
        request_schema,
        response_schema: None,
        response_kind: ResponseKind::Json,
        auth,
        metadata_source: MetadataSource::Manual,
    }
}

const fn route_with_response(
    method: &'static str,
    path: &'static str,
    operation_id: &'static str,
    tag: &'static str,
    summary: &'static str,
    description: &'static str,
    request_schema: Option<&'static str>,
    response_schema: &'static str,
    auth: AuthKind,
) -> RouteSpec {
    RouteSpec {
        method,
        path,
        operation_id,
        tag,
        summary,
        description,
        request_schema,
        response_schema: Some(response_schema),
        response_kind: ResponseKind::Json,
        auth,
        metadata_source: MetadataSource::Manual,
    }
}

const fn aide_route(
    method: &'static str,
    path: &'static str,
    operation_id: &'static str,
    tag: &'static str,
    summary: &'static str,
    description: &'static str,
    request_schema: Option<&'static str>,
    auth: AuthKind,
) -> RouteSpec {
    RouteSpec {
        method,
        path,
        operation_id,
        tag,
        summary,
        description,
        request_schema,
        response_schema: None,
        response_kind: ResponseKind::Json,
        auth,
        metadata_source: MetadataSource::Aide,
    }
}

const fn aide_route_with_response(
    method: &'static str,
    path: &'static str,
    operation_id: &'static str,
    tag: &'static str,
    summary: &'static str,
    description: &'static str,
    request_schema: Option<&'static str>,
    response_schema: &'static str,
    auth: AuthKind,
) -> RouteSpec {
    RouteSpec {
        method,
        path,
        operation_id,
        tag,
        summary,
        description,
        request_schema,
        response_schema: Some(response_schema),
        response_kind: ResponseKind::Json,
        auth,
        metadata_source: MetadataSource::Aide,
    }
}

const fn event_stream_route(
    method: &'static str,
    path: &'static str,
    operation_id: &'static str,
    tag: &'static str,
    summary: &'static str,
    description: &'static str,
    request_schema: Option<&'static str>,
    auth: AuthKind,
) -> RouteSpec {
    RouteSpec {
        method,
        path,
        operation_id,
        tag,
        summary,
        description,
        request_schema,
        response_schema: None,
        response_kind: ResponseKind::EventStream,
        auth,
        metadata_source: MetadataSource::Manual,
    }
}

const fn openmetrics_route(
    method: &'static str,
    path: &'static str,
    operation_id: &'static str,
    tag: &'static str,
    summary: &'static str,
    description: &'static str,
    auth: AuthKind,
) -> RouteSpec {
    RouteSpec {
        method,
        path,
        operation_id,
        tag,
        summary,
        description,
        request_schema: None,
        response_schema: None,
        response_kind: ResponseKind::OpenMetrics,
        auth,
        metadata_source: MetadataSource::Manual,
    }
}

#[derive(Clone, Copy)]
pub struct ConversationShadowLimits {
    pub default: usize,
    pub maximum: usize,
}

pub fn generate(
    api_version: &str,
    mut schemas: Map<String, Value>,
    shadow_limits: ConversationShadowLimits,
) -> Value {
    lift_recursive_definitions(&mut schemas);
    let mut paths = serde_json::Map::new();
    for spec in ROUTES
        .iter()
        .filter(|spec| spec.metadata_source == MetadataSource::Manual)
    {
        let entry = paths
            .entry(format!("/api{}", spec.path))
            .or_insert_with(|| json!({}));
        entry[spec.method] = operation(spec, shadow_limits);
    }
    merge_path_items(&mut paths, aide_route_paths(shadow_limits));

    json!({
        "openapi": "3.1.0",
        "info": {
            "title": "Holon HTTP control-plane API",
            "version": api_version,
            "description": "Generated baseline for Holon's current HTTP control-plane surface. It is intentionally conservative: many response bodies remain JSON placeholders until the success/error envelope contracts stabilize."
        },
        "servers": [{ "url": "http://127.0.0.1:7878", "description": "Local runtime; port is configurable." }],
        "tags": [
            { "name": "discovery" },
            { "name": "agents" },
            { "name": "events" },
            { "name": "messages" },
            { "name": "ingress" },
            { "name": "control" },
            { "name": "runtime" },
            { "name": "tasks" },
            { "name": "work-items" },
            { "name": "timers" },
            { "name": "skills" },
            { "name": "templates" },
            { "name": "jobs" },
            { "name": "search" },
            { "name": "content-reports" },
            { "name": "callbacks", "description": "Capability-token callback ingress. Never publish real callback_token values." },
            { "name": "compat" }
        ],
        "components": {
            "securitySchemes": {
                "BearerAuth": { "type": "http", "scheme": "bearer" },
                "CallbackToken": {
                    "type": "apiKey",
                    "in": "path",
                    "name": "callback_token",
                    "description": "Opaque capability secret path segment. Use placeholders in documentation and tests."
                }
            },
            "schemas": schemas
        },
        "paths": paths
    })
}

fn merge_path_items(
    paths: &mut serde_json::Map<String, Value>,
    incoming: serde_json::Map<String, Value>,
) {
    for (path, path_item) in incoming {
        match (
            paths.get_mut(&path).and_then(Value::as_object_mut),
            path_item,
        ) {
            (Some(existing), Value::Object(incoming_methods)) => {
                existing.extend(incoming_methods);
            }
            (_, value) => {
                paths.insert(path, value);
            }
        }
    }
}

fn aide_route_paths(shadow_limits: ConversationShadowLimits) -> serde_json::Map<String, Value> {
    let mut router: ApiRouter<()> = ApiRouter::new();
    for spec in ROUTES
        .iter()
        .filter(|spec| spec.metadata_source == MetadataSource::Aide)
    {
        router = router.api_route_docs(
            &format!("/api{}", spec.path),
            ApiMethodDocs::new(spec.method, aide_operation(spec, shadow_limits)),
        );
    }

    let mut api = OpenApi::default();
    let _ = router.finish_api(&mut api);
    serde_json::to_value(api)
        .expect("serialize aide OpenAPI route metadata")
        .get("paths")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

fn aide_operation(spec: &RouteSpec, shadow_limits: ConversationShadowLimits) -> Operation {
    let mut operation: Operation = serde_json::from_value(operation(spec, shadow_limits))
        .expect("convert baseline operation to aide");
    operation.extensions.insert(
        "x-holon-openapi-source".into(),
        json!("aide::axum::ApiRouter::api_route_docs"),
    );
    operation
}

fn operation(spec: &RouteSpec, shadow_limits: ConversationShadowLimits) -> Value {
    let mut parameters = path_parameters(spec.path);
    if matches!(spec.operation_id, "agentWorkItems" | "agentTimers") {
        parameters.extend([
            json!({
                "name": "status",
                "in": "query",
                "required": false,
                "description": "Select all records, nonterminal active records, or terminal history before limiting.",
                "schema": { "type": "string", "enum": ["all", "active", "terminal"], "default": "all" }
            }),
            json!({
                "name": "limit",
                "in": "query",
                "required": false,
                "description": "Maximum number of selected records; defaults to 50.",
                "schema": { "type": "integer", "minimum": 0, "default": 50 }
            }),
        ]);
    }
    if spec.operation_id == "agentTasks" {
        parameters.extend([
            json!({
                "name": "status",
                "in": "query",
                "required": false,
                "description": "Select active tasks or terminal history.",
                "schema": { "type": "string", "enum": ["active", "terminal"], "default": "active" }
            }),
            json!({
                "name": "limit",
                "in": "query",
                "required": false,
                "description": "Active tasks default to 50; terminal tasks default to and are capped at 20.",
                "schema": { "type": "integer", "minimum": 0 }
            }),
        ]);
    }
    if spec.operation_id == "listWorkspaces" {
        parameters.extend([
            json!({
                "name": "agent",
                "in": "query",
                "required": false,
                "description": "Exact agent ID whose bindings to list. Cannot be combined with all=true.",
                "schema": { "type": "string", "minLength": 1 }
            }),
            json!({
                "name": "all",
                "in": "query",
                "required": false,
                "description": "Set to true to list the entire registry, including unbound workspaces, without an active workspace. Requires operator access and cannot be combined with agent.",
                "schema": { "type": "boolean", "default": false }
            }),
        ]);
    }
    if spec.operation_id == "workspaceState" {
        parameters.extend([
            json!({
                "name": "include_removed",
                "in": "query",
                "required": false,
                "description": "Include historical soft-deleted (`removed`) execution-root tombstones in `execution_roots` (an active projection tombstone that is visible to the agent is always retained).",
                "schema": { "type": "boolean", "default": false }
            }),
            json!({
                "name": "include_git_status",
                "in": "query",
                "required": false,
                "description": "Run live per-worktree `git status` working-tree checks on available linked worktrees instead of returning durable historical `last_cleanup` evidence only.",
                "schema": { "type": "boolean", "default": false }
            }),
            json!({
                "name": "refresh",
                "in": "query",
                "required": false,
                "description": "Bypass the host's short-lived read-only Git display cache. Alone (`include_git_status=false`), refreshes only worktree inventory and marker scans without running `git status`.",
                "schema": { "type": "boolean", "default": false }
            }),
        ]);
    }
    if spec.operation_id == "listAgents" {
        parameters.extend([
            json!({
                "name": "lineage_parent",
                "in": "query",
                "required": false,
                "description": "Exact canonical lineage parent agent id; matches canonical lineage only and never returns supervision-only children.",
                "schema": { "type": "string" }
            }),
            json!({
                "name": "supervisor_id",
                "in": "query",
                "required": false,
                "description": "Exact direct supervisor agent id; returns direct supervision children (non-recursive) including alive non-hot children.",
                "schema": { "type": "string" }
            }),
            json!({
                "name": "all",
                "in": "query",
                "required": false,
                "description": "Include alive non-hot visible entries excluded from the default hot roster (excludes deleted/retired identities and never expands authorization).",
                "schema": { "type": "boolean", "default": false }
            }),
            json!({
                "name": "parent",
                "in": "query",
                "required": false,
                "deprecated": true,
                "description": "Legacy alias for lineage_parent; prefer lineage_parent.",
                "schema": { "type": "string" }
            }),
        ]);
    }
    if matches!(
        spec.operation_id,
        "getAgent" | "agentStatus" | "defaultStatus"
    ) {
        parameters.push(json!({
            "name": "detail",
            "in": "query",
            "required": false,
            "description": "Response detail level. compact is the default and returns the lightweight projection. full is deprecated (#5336): it returns the complete AgentSummary read model during the deprecation window and will be removed in a future breaking release; prefer compact plus dedicated detail queries (model, state, tasks, work-items, timers, briefs, transcript, queue dispositions).",
            "schema": {
                "type": "string",
                "enum": ["compact", "full"],
                "default": "compact"
            }
        }));
    }
    if spec.operation_id == "queueDispositions" {
        parameters.extend([
            json!({"name":"disposition", "in":"query", "schema":{"type":"string","enum":["degraded","dead_lettered"]}}),
            json!({"name":"include_acknowledged", "in":"query", "schema":{"type":"boolean","default":false}}),
            json!({"name":"cursor", "in":"query", "description":"Use next_cursor from the previous page.", "schema":{"type":"string"}}),
            json!({"name":"limit", "in":"query", "description":"Page size is clamped to 1–200.", "schema":{"type":"integer","minimum":0,"maximum":65535,"default":50}}),
        ]);
    }
    if spec.operation_id == "runtimeTraceSearch" {
        parameters.push(json!({
            "name": "query",
            "in": "query",
            "required": true,
            "description": "Case-insensitive trace or span attribute search text.",
            "schema": { "type": "string", "minLength": 1 }
        }));
    }
    if matches!(
        spec.operation_id,
        "agentConversation" | "agentConversationActivities"
    ) {
        let (default, maximum) = if spec.operation_id == "agentConversation" {
            (30, 100)
        } else {
            (50, 200)
        };
        parameters.push(json!({
            "name": "limit",
            "in": "query",
            "required": false,
            "description": "Bounded page size.",
            "schema": {
                "type": "integer",
                "minimum": 1,
                "maximum": maximum,
                "default": default
            }
        }));
        parameters.push(json!({
            "name": "before",
            "in": "query",
            "required": false,
            "description": "Opaque pagination cursor returned by the preceding page.",
            "schema": { "type": "string", "minLength": 1 }
        }));
    }
    if spec.operation_id == "agentConversation" {
        parameters.push(json!({
            "name": "after",
            "in": "query",
            "required": false,
            "description": "Opaque forward history cursor. Mutually exclusive with before; not a stream checkpoint.",
            "schema": { "type": "string", "minLength": 1 }
        }));
    }
    if spec.operation_id == "agentConversationStream" {
        parameters.extend([
            json!({
                "name": "after",
                "in": "query",
                "required": false,
                "description": "Opaque conversation checkpoint. Last-Event-ID takes precedence when both are supplied.",
                "schema": { "type": "string", "minLength": 1 }
            }),
            json!({
                "name": "limit",
                "in": "query",
                "required": false,
                "description": "Maximum canonical ledger events recovered in one batch.",
                "schema": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 256,
                    "default": 256
                }
            }),
            json!({
                "name": "activity_limit",
                "in": "query",
                "required": false,
                "description": "Maximum active-turn activity items recovered across one batch.",
                "schema": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 64,
                    "default": 64
                }
            }),
            json!({
                "name": "Last-Event-ID",
                "in": "header",
                "required": false,
                "description": "Opaque conversation checkpoint from the last fully consumed checkpoint event.",
                "schema": { "type": "string", "minLength": 1 }
            }),
        ]);
    }
    if spec.operation_id == "agentConversationShadowDiagnostics" {
        parameters.push(json!({
            "name": "turn_limit",
            "in": "query",
            "required": false,
            "description": "Maximum recent canonical turns compared. The server applies the bounded maximum.",
            "schema": {
                "type": "integer",
                "minimum": 1,
                "maximum": shadow_limits.maximum,
                "default": shadow_limits.default
            }
        }));
    }
    if spec.operation_id == "agentTurnContentDelete" {
        parameters.push(json!({
            "name": "expected_revision",
            "in": "query",
            "required": false,
            "description": "Optional turn summary revision captured at confirmation time. Deletion re-validates it and fails closed on drift, so content added after confirmation is never deleted silently.",
            "schema": { "type": "integer", "minimum": 0 }
        }));
    }
    if spec.operation_id == "agentAvatar" {
        parameters.extend([
            json!({"name":"version","in":"query","schema":{"type":"string","enum":["light-mech-1-vivid-2"],"default":"light-mech-1-vivid-2"},"description":"Omission permanently selects this exact version, not latest. Unknown or repeated parameters return 400."}),
            json!({"name":"expression","in":"query","schema":{"type":"string","enum":["neutral","focused","questioning","waiting","sleeping"],"default":"neutral"},"description":"Explicit artwork only; the server does not read runtime status."}),
            json!({"name":"format","in":"query","schema":{"type":"string","enum":["png","svg"],"default":"png"}}),
            json!({"name":"size","in":"query","schema":{"type":"integer","enum":[32,64,128,256,512],"default":128},"description":"PNG pixel dimensions. SVG uses viewBox 0 0 100 100 and rejects size."}),
            json!({"name":"If-None-Match","in":"header","schema":{"type":"string"},"description":"Compare the actual image byte ETag, after authenticating and checking the target."}),
        ]);
    }
    if spec.operation_id == "modelProviders" {
        parameters.extend(model_operation_filter_parameters());
    }
    if spec.operation_id == "providerModels" {
        parameters.extend(model_operation_filter_parameters());
        parameters.extend([
            json!({
                "name": "limit",
                "in": "query",
                "required": false,
                "description": "Maximum models returned in one page. Values outside the range are clamped.",
                "schema": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 500,
                    "default": 100
                }
            }),
            json!({
                "name": "cursor",
                "in": "query",
                "required": false,
                "description": "Opaque `model_ref` cursor returned by the preceding page. Pages concatenate back into the full filtered sequence; an unknown cursor returns `invalid_cursor` instead of restarting.",
                "schema": { "type": "string", "minLength": 1 }
            }),
        ]);
    }
    if spec.operation_id == "listSubagents" {
        parameters.extend([
            json!({"name": "filter", "in": "query", "schema": {"type": "string", "enum": ["folded", "active", "all"], "default": "folded"}}),
            json!({"name": "limit", "in": "query", "schema": {"type": "integer", "minimum": 1, "maximum": 100, "default": 20}}),
            json!({"name": "cursor", "in": "query", "description": "Opaque next_cursor from a page for the same supervisor and filter.", "schema": {"type": "string", "maxLength": 2048}}),
        ]);
    }
    if spec.operation_id == "listInboxEntries" {
        parameters.extend([
            json!({"name": "after_position", "in": "query", "description": "Exclusive cursor. Defaults to the current retained floor; an explicit value below the floor returns 409 gap_detected.", "schema": {"type": "integer", "minimum": 0}}),
            json!({"name": "binding_id", "in": "query", "schema": {"type": "string"}}),
            json!({"name": "group_key", "in": "query", "schema": {"type": "string"}}),
            json!({"name": "group_by_key", "in": "query", "schema": {"type": "boolean", "default": false}}),
            json!({"name": "include_acked", "in": "query", "schema": {"type": "boolean", "default": false}}),
            json!({"name": "include_payload", "in": "query", "description": "Include latest_payload previews of up to 16 KiB each.", "schema": {"type": "boolean", "default": false}}),
            json!({"name": "limit", "in": "query", "schema": {"type": "integer", "minimum": 1, "maximum": 200, "default": 50}}),
        ]);
    }
    if spec.operation_id == "lookupInboxBusinessKey" {
        parameters.extend([
            json!({"name": "entity_key", "in": "query", "schema": {"type": "string", "maxLength": 512}}),
            json!({"name": "operation_key", "in": "query", "schema": {"type": "string", "maxLength": 512}}),
            json!({"name": "after_position", "in": "query", "description": "Exclusive position. Defaults to the current retained floor.", "schema": {"type": "integer", "minimum": 0}}),
            json!({"name": "limit", "in": "query", "schema": {"type": "integer", "minimum": 1, "maximum": 200, "default": 50}}),
        ]);
    }
    if matches!(
        spec.operation_id,
        "getInboxStatus"
            | "listInboxEntries"
            | "readInboxEntries"
            | "readInboxEntry"
            | "getInboxEntry"
            | "getInboxContext"
            | "ackInboxEntries"
            | "lookupInboxBusinessKey"
    ) {
        parameters.push(json!({
            "name": "x-holon-caller-agent-id",
            "in": "header",
            "description": "Optional ambient caller declaration. A declared caller may only access its own inbox; control authentication is still required.",
            "schema": {"type": "string", "minLength": 1}
        }));
    }
    if matches!(
        spec.operation_id,
        "controlSendAgentMessage"
            | "controlInvokeAgent"
            | "controlEnqueueAgent"
            | "controlRemoteMessage"
            | "controlRemoteInvocation"
    ) {
        parameters.push(json!({
            "name": "x-holon-caller-agent-id",
            "in": "header",
            "description": "Optional ambient caller declaration for audit provenance. Declared caller context never grants or restricts peer access; malformed declarations fail closed.",
            "schema": {"type": "string", "minLength": 1}
        }));
    }
    if spec.operation_id == "getInboxContext" {
        parameters.extend([
            json!({"name":"position","in":"query","required":true,"description":"Exact delivery position of the anchor in the target inbox.","schema":{"type":"integer","minimum":0}}),
            json!({"name":"before","in":"query","description":"Maximum number of matching entries preceding the anchor.","schema":{"type":"integer","minimum":0,"maximum":50,"default":10}}),
            json!({"name":"after","in":"query","description":"Maximum number of matching entries following the anchor.","schema":{"type":"integer","minimum":0,"maximum":50,"default":10}}),
        ]);
    }
    if spec.operation_id == "listConnectorSessions" {
        parameters.push(json!({
            "name": "agent_id",
            "in": "query",
            "description": "Optional explicit agent ID filter for per-agent pooled sessions. Omitting agent_id returns all active sessions for the target connector.",
            "schema": {"type": "string", "minLength": 1}
        }));
    }
    if spec.operation_id == "listExternalTriggers" {
        parameters.extend([
            json!({"name": "limit", "in": "query", "schema": {"type": "integer", "minimum": 1, "maximum": 100, "default": 20}}),
            json!({"name": "cursor", "in": "query", "schema": {"type": "string"}}),
            json!({"name": "fingerprint", "in": "query", "schema": {"type": "string", "pattern": "^[0-9a-f]{16}$"}}),
        ]);
    }
    let diagnostic_response = match spec.operation_id {
        "listInboxSubscriptions" => Some("InboxMcpSubscriptionDiagnosticListResponse"),
        "getInboxSubscriptionStatus" => Some("InboxMcpSubscriptionDiagnosticStatusResponse"),
        _ => None,
    };
    if diagnostic_response.is_some() {
        parameters.push(json!({
            "name": "view",
            "in": "query",
            "description": "Use diagnosis for read-only health evidence and recovery guidance without subscription arguments, checkpoint tokens, or worker error messages. Omit for the original subscription representation.",
            "schema": {"type": "string", "enum": ["diagnosis"]}
        }));
    }
    if spec.operation_id == "preflightAgentCleanup" {
        parameters.push(json!({
            "name": "expected_incarnation",
            "in": "query",
            "required": true,
            "description": "Exact target identity incarnation to check against durable runtime state.",
            "schema": {"type": "integer", "format": "uint64", "minimum": 0}
        }));
    }
    if spec.operation_id == "listDeletionResources" {
        parameters.extend([
            json!({"name":"deletion_id","in":"query","schema":{"type":"string"}}),
            json!({"name":"incarnation","in":"query","schema":{"type":"integer","minimum":0}}),
            json!({"name":"include_incomplete","in":"query","schema":{"type":"boolean"}}),
            json!({"name":"execution_root_id","in":"query","schema":{"type":"string"}}),
        ]);
    }
    if spec.operation_id == "preflightDeletionPolicyMigration" {
        parameters.extend([
            json!({
                "name": "expected_incarnation",
                "in": "query",
                "required": true,
                "description": "Exact target identity incarnation to check against durable runtime state.",
                "schema": {"type": "integer", "format": "uint64", "minimum": 0}
            }),
            json!({
                "name": "deletion_id",
                "in": "query",
                "required": true,
                "description": "Original paused pre-handoff deletion job ID.",
                "schema": {"type": "string"}
            }),
            json!({
                "name": "target_policy_version",
                "in": "query",
                "required": false,
                "description": "Target handoff policy version (defaults to 2).",
                "schema": {"type": "integer", "format": "uint32", "minimum": 1}
            }),
        ]);
    }
    let mut op = json!({
        "operationId": spec.operation_id,
        "tags": [spec.tag],
        "summary": spec.summary,
        "description": spec.description,
        "parameters": parameters,
        "responses": responses(spec.response_kind, spec.response_schema),
    });
    if spec.operation_id == "retryDeletionResource" {
        let responses = &mut op["responses"];
        responses.as_object_mut().unwrap().remove("200");
        responses["202"] = json!({"description": "Retry accepted; inspect the original deletion for the outcome.",
            "content":{"application/json":{"schema":{"type":"object","required":["accepted"],
                "properties":{"accepted":{"type":"boolean"}}}}}});
        responses["409"] = json!({
            "description": "Stale version or ineligible resource.",
            "content": {"application/json": {"schema": {"$ref": "#/components/schemas/ErrorResponse"}}}
        });
    }
    if let Some(schema) = diagnostic_response {
        let response = &mut op["responses"]["200"]["content"]["application/json"]["schema"];
        *response = json!({
            "anyOf": [response.take(), {"$ref": format!("#/components/schemas/{schema}")}]
        });
    }
    if let Some(schema) = spec.request_schema {
        op["requestBody"] = json!({
            "required": spec.operation_id != "revokeExternalTrigger",
            "content": {
                "application/json": {
                    "schema": { "$ref": format!("#/components/schemas/{schema}") }
                }
            }
        });
    }
    if matches!(
        spec.operation_id,
        "ensureExternalTrigger"
            | "getInboxEntry"
            | "getInboxContext"
            | "listInboxEntries"
            | "readInboxEntries"
            | "readInboxEntry"
    ) {
        op["responses"]["200"]["headers"]["Cache-Control"] =
            json!({"required": true, "schema": {"type": "string", "const": "no-store"}});
    }
    if spec.operation_id == "getInboxContext" {
        op["responses"]["404"] = json!({
            "description": "No retained entry at this position in the authorized inbox.",
            "content": {"application/json": {"schema": {"$ref": "#/components/schemas/ErrorResponse"}}}
        });
    }
    let inbox_conflict = match spec.operation_id {
        "listInboxEntries" | "readInboxEntries" | "lookupInboxBusinessKey" => Some("gap_detected (includes retained_floor_position): the cursor is below the retained floor."),
        "ackInboxEntries" => Some("position_beyond_head (includes head_position), or gap_detected (includes retained_floor_position) if read_next starts below the retained floor. No entries are acknowledged on conflict."),
        _ => None,
    };
    if let Some(description) = inbox_conflict {
        op["responses"]["409"] = json!({
            "description": description,
            "content": {"application/json": {"schema": {"$ref": "#/components/schemas/ErrorResponse"}}}
        });
    }
    match spec.auth {
        AuthKind::RemoteAccess | AuthKind::Control => {
            op["security"] = json!([{ "BearerAuth": [] }])
        }
        AuthKind::Capability => op["security"] = json!([{ "CallbackToken": [] }]),
        AuthKind::None => {}
    }
    op
}

/// Query parameters shared by the provider and provider-model listing routes.
///
/// `include_unavailable` is a diagnostic view: when set it skips both the
/// availability and `operation` filters, matching the Agent tool contract.
fn model_operation_filter_parameters() -> Vec<Value> {
    vec![
        json!({
            "name": "operation",
            "in": "query",
            "required": false,
            "description": "Restrict to entries with a model that is call-selectable for this media operation. Ignored when `include_unavailable=true`.",
            "schema": { "type": "string", "enum": ["view_image", "generate_image"] }
        }),
        json!({
            "name": "include_unavailable",
            "in": "query",
            "required": false,
            "description": "Diagnostic view. When true, both the availability and `operation` filters are skipped so every resolved entry is returned.",
            "schema": { "type": "boolean", "default": false }
        }),
    ]
}

fn path_parameters(path: &str) -> Vec<Value> {
    let mut params = Vec::new();
    if path.contains("{agent_id}") {
        params.push(path_param("agent_id", "Agent id."));
    }
    if path.contains("{binding_id}") {
        params.push(path_param("binding_id", "Inbox subscription binding id."));
    }
    if path.contains("{connector_id}") {
        params.push(path_param("connector_id", "Connector ID."));
    }
    if path.contains("{provider}") {
        params.push(path_param(
            "provider",
            "Provider id taken verbatim from `GET /api/models/providers`.",
        ));
    }
    if path.contains("{task_id}") {
        params.push(path_param("task_id", "Task id."));
    }
    if path.contains("{work_item_id}") {
        params.push(path_param("work_item_id", "Work item id."));
    }
    if path.contains("{workspace_id}") {
        params.push(path_param("workspace_id", "Workspace id."));
    }
    if path.contains("{brief_id}") {
        params.push(path_param("brief_id", "Brief id."));
    }
    if path.contains("{timer_id}") {
        params.push(path_param("timer_id", "Timer id."));
    }
    if path.contains("{tool_execution_id}") {
        params.push(path_param("tool_execution_id", "Tool execution id."));
    }
    if path.contains("{artifact_index}") {
        params.push(path_integer_param(
            "artifact_index",
            "Zero-based artifact index within the tool execution result.",
        ));
    }
    if path.contains("{message_id}") {
        params.push(path_param("message_id", "Message id."));
    }
    if path.contains("{turn_id}") {
        params.push(path_param("turn_id", "Native turn id."));
    }
    if path.contains("{trace_id}") {
        params.push(path_param("trace_id", "Trace id."));
    }
    if path.contains("{skill_id}") {
        params.push(path_param("skill_id", "Root-qualified skill id."));
    }
    if path.contains("{callback_token}") {
        params.push(path_param(
            "callback_token",
            "Opaque callback capability token. This is a secret and must not be exposed in examples.",
        ));
    }
    params
}

fn path_param(name: &str, description: &str) -> Value {
    json!({
        "name": name,
        "in": "path",
        "required": true,
        "description": description,
        "schema": { "type": "string" }
    })
}

fn path_integer_param(name: &str, description: &str) -> Value {
    json!({
        "name": name,
        "in": "path",
        "required": true,
        "description": description,
        "schema": { "type": "integer", "minimum": 0 }
    })
}

fn responses(kind: ResponseKind, response_schema: Option<&str>) -> Value {
    match kind {
        ResponseKind::Avatar => json!({
            "200": {
                "description": "Built-in SVG or PNG, at most 2 MiB. No user strings or external resources.",
                "headers": {
                    "ETag": {"schema":{"type":"string"},"description":"Strong SHA-256 ETag of actual bytes."},
                    "Cache-Control": {"schema":{"type":"string","const":"private, no-cache"}},
                    "X-Content-Type-Options": {"schema":{"type":"string","const":"nosniff"}}
                },
                "content": {
                    "image/png": {"schema":{"type":"string","format":"binary"}},
                    "image/svg+xml": {"schema":{"type":"string","format":"binary"}}
                }
            },
            "304": {
                "description":"Not modified. No response body; authorization and target access were rechecked.",
                "headers": {
                    "ETag":{"schema":{"type":"string"}},
                    "Cache-Control":{"schema":{"type":"string","const":"private, no-cache"}}
                }
            },
            "400": {
                "description":"Unknown, repeated, or invalid semantic parameter, or invalid Agent ID.",
                "content":{"application/json":{"schema":{"$ref":"#/components/schemas/ErrorResponse"}}}
            },
            "4XX": {
                "description":"Existing session and Agent access errors; never image content.",
                "content":{"application/json":{"schema":{"$ref":"#/components/schemas/ErrorResponse"}}}
            },
            "503": {
                "description":"Bounded image generation capacity exhausted. Retry later.",
                "headers":{"Retry-After":{"schema":{"type":"string","const":"1"}}},
                "content":{"application/json":{"schema":{"$ref":"#/components/schemas/ErrorResponse"}}}
            },
            "5XX": {
                "description":"Server error JSON response.",
                "content":{"application/json":{"schema":{"$ref":"#/components/schemas/ErrorResponse"}}}
            }
        }),
        ResponseKind::ConnectorIcon => json!({
            "200": {
                "description": "Catalog-level 128x128 PNG service logo, at most 64 KiB.",
                "headers": {
                    "Cache-Control": {"schema":{"type":"string"}},
                    "X-Content-Type-Options": {"schema":{"type":"string","const":"nosniff"}}
                },
                "content": {
                    "image/png": {"schema":{"type":"string","format":"binary"}}
                }
            },
            "4XX": {
                "description": "Client error JSON response. Missing catalog icon uses 404 connector_icon_not_found.",
                "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } }
            }
        }),
        ResponseKind::NoContent => json!({
            "204": {"description": "Acknowledged; an identical retry is also successful."},
            "4XX": {
                "description": "Client error; a missing dead letter or stale incarnation returns 404.",
                "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } }
            },
            "5XX": {
                "description": "Server error JSON response.",
                "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } }
            }
        }),
        ResponseKind::Json => {
            let success_description = if response_schema.is_some() {
                "Successful JSON response using a stable DTO schema."
            } else {
                "Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized."
            };
            let success_schema = response_schema
                .map(|schema| json!({ "$ref": format!("#/components/schemas/{schema}") }))
                .unwrap_or_else(|| json!({ "$ref": "#/components/schemas/JsonValue" }));

            json!({
                "200": {
                    "description": success_description,
                    "content": { "application/json": { "schema": success_schema } }
                },
                "4XX": {
                    "description": "Client error JSON response.",
                    "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } }
                },
                "5XX": {
                    "description": "Server error JSON response.",
                    "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } }
                }
            })
        }
        ResponseKind::EventStream => json!({
            "200": {
                "description": "Server-Sent Events stream. Each data frame contains a StreamEventEnvelope JSON object.",
                "content": { "text/event-stream": { "schema": { "type": "string" } } }
            },
            "4XX": {
                "description": "Client error before stream establishment.",
                "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } }
            }
        }),
        ResponseKind::OpenMetrics => json!({
            "200": {
                "description": "OpenMetrics 1.0 text exposition.",
                "content": {
                    "application/openmetrics-text; version=1.0.0; charset=utf-8": {
                        "schema": { "type": "string" }
                    }
                }
            },
            "4XX": {
                "description": "Client error JSON response.",
                "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } }
            },
            "5XX": {
                "description": "Server error JSON response.",
                "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } }
            }
        }),
    }
}

/// schemars emits subschemas it cannot inline (recursive types such as
/// `AgentTreeProjection`) under a root-level `definitions` object with
/// draft-style `#/definitions/...` refs. OpenAPI resolves refs from the
/// document root, where those paths do not exist, so lift each definition into
/// a top-level component schema and rewrite refs to component paths.
fn lift_recursive_definitions(schemas: &mut serde_json::Map<String, Value>) {
    let mut lifted: Vec<(String, Value)> = Vec::new();
    for schema in schemas.values_mut() {
        let Some(object) = schema.as_object_mut() else {
            continue;
        };
        let Some(Value::Object(definitions)) = object.remove("definitions") else {
            continue;
        };
        lifted.extend(definitions);
    }
    for (name, definition) in lifted {
        assert!(
            !schemas.contains_key(&name),
            "OpenAPI component name collision while lifting definition: {name}"
        );
        schemas.insert(name, definition);
    }
    for schema in schemas.values_mut() {
        rewrite_definition_refs(schema);
    }
}

fn rewrite_definition_refs(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            for (key, field) in fields.iter_mut() {
                if key == "$ref" {
                    if let Value::String(reference) = field {
                        if let Some(name) = reference.strip_prefix("#/definitions/") {
                            *reference = format!("#/components/schemas/{name}");
                        }
                    }
                } else {
                    rewrite_definition_refs(field);
                }
            }
        }
        Value::Array(items) => {
            for item in items.iter_mut() {
                rewrite_definition_refs(item);
            }
        }
        _ => {}
    }
}

pub fn component_schema<T: JsonSchema>() -> Value {
    let schema = SchemaSettings::draft07()
        .with(|settings| {
            settings.inline_subschemas = true;
        })
        .into_generator()
        .into_root_schema_for::<T>();
    let mut value = serde_json::to_value(schema).expect("serialize OpenAPI component schema");
    if let Some(object) = value.as_object_mut() {
        object.remove("$schema");
    }
    value
}

pub fn error_response_schema() -> Value {
    let mut schema = component_schema_with_refs::<HttpErrorEnvelope>();
    let object = schema
        .as_object_mut()
        .expect("HttpErrorEnvelope schema should be an object");
    if object.get("additionalProperties") == Some(&Value::Bool(true)) {
        object.remove("additionalProperties");
    }
    schema
}

pub fn component_schema_with_refs<T: JsonSchema>() -> Value {
    let schema = SchemaSettings::draft07()
        .into_generator()
        .into_root_schema_for::<T>();
    let mut value = serde_json::to_value(schema).expect("serialize OpenAPI component schema");
    if let Some(object) = value.as_object_mut() {
        object.remove("$schema");
    }
    value
}

#[cfg(test)]
mod tests;
