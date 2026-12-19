// Generated from docs/website/reference/openapi.json by web-gui/openapi-tools.
// Do not edit by hand. Run `make transport-types` from the repository root.
export interface paths {
    "/api/": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Root discovery
         * @description Return the default agent id.
         */
        get: operations["root"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/agents/brief-read-states": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Brief read states
         * @description Return the authoritative per-Agent Brief read cursor and exact unread count for the current principal and visibility scope.
         */
        get: operations["briefReadStates"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/agents/list": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * List agents
         * @description Return lightweight public agent entries. Optional parent query parameter filters the public roster to direct children of that parent.
         */
        get: operations["listAgents"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/agents/snapshot": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Agent roster snapshot
         * @description Authoritative roster snapshot (RFC: observer sync): active Independent Agents and currently active or attention-worthy SupervisionAttached Agents, with per-Agent event windows and latest Brief anchors from one committed read view. Served only while the agents.roster-snapshot.v1 capability is advertised.
         */
        get: operations["agentsSnapshot"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/agents/{agent_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Get agent
         * @description Return the compact public agent status projection by default. detail=full is deprecated (#5336): it still returns the complete AgentSummary read model during the deprecation window, but will be removed in a future breaking release; prefer compact plus dedicated detail queries.
         */
        get: operations["getAgent"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/agents/{agent_id}/avatar": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Versioned agent avatar
         * @description Read deterministic built-in artwork without loading the Agent. Session and current target access are checked before cached or conditional responses. See RFC agent-avatar-resources.
         */
        get: operations["agentAvatar"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/agents/{agent_id}/brief-read-cursor": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Mark Briefs read
         * @description Advance one Agent's Brief read cursor monotonically. Requested cursors beyond the committed event head are clamped to that head.
         */
        post: operations["markBriefRead"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/agents/{agent_id}/brief-read-state": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Brief read state
         * @description Return the authoritative Brief read cursor and exact unread count for one visible public Agent.
         */
        get: operations["briefReadState"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/agents/{agent_id}/briefs": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Recent briefs
         * @description Return recent user-facing delivery briefs. Query parameter: limit.
         */
        get: operations["agentBriefs"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/agents/{agent_id}/briefs/{brief_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Brief detail
         * @description Return a persisted user-facing delivery brief by id.
         */
        get: operations["agentBrief"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/agents/{agent_id}/briefs:batchGet": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Batch get briefs
         * @description Return persisted briefs for the selected agent. Missing or cross-agent ids are reported in missing_brief_ids.
         */
        post: operations["agentBriefsBatchGet"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/agents/{agent_id}/conversation": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Conversation summary snapshot
         * @description Bounded conversation turn summaries, active turns, pending inputs, coverage boundary, and event head from one committed read transaction. Query parameters: limit and opaque before cursor. Served only while agents.conversation-read.v1 is advertised.
         */
        get: operations["agentConversation"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/agents/{agent_id}/conversation/locate": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Locate a canonical conversation source
         * @description Resolve exact message or Brief ownership and a bounded bidirectional history window without mutating read markers. Non-conversation and pending sources are explicit.
         */
        post: operations["agentConversationLocate"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/agents/{agent_id}/conversation/stream": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Conversation change stream
         * @description Return bounded, coalesced conversation projection batches over Server-Sent Events. Resume with the opaque after query parameter or Last-Event-ID. Only checkpoint events carry an SSE id; clients persist it only after consuming the complete batch. Retention, epoch, schema, and query-version mismatches require a fresh snapshot. Served only while agents.conversation-read.v1 is advertised.
         */
        get: operations["agentConversationStream"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/agents/{agent_id}/enqueue": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Enqueue agent message
         * @description Enqueue a public channel/webhook message for the named agent.
         */
        post: operations["enqueueAgent"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/agents/{agent_id}/events": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Agent event page
         * @description Return a bounded page of versioned runtime event envelopes. Query parameters: before_seq, after_seq, limit, order, event_kind. Display-level filtering is client-side only. Identity is (event_log_epoch, agent_id, event_seq); unknown kinds retain their opaque payload. While events.projection-effect.v1 is advertised every envelope carries the additive projection_effect classification derived from the runtime event registry (envelope contract version 3); an event_kind-filtered page changes event inclusion only and is never proof of raw continuity. The page declares the envelope contract version once as a top-level contract_version field; envelopes carry payload_schema only for typed events and no longer repeat contract_version, payload_schema_version, or provenance.
         */
        get: operations["agentEvents"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/agents/{agent_id}/events/stream": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Agent event stream
         * @description Return Server-Sent Events carrying raw StreamEventEnvelope JSON data. Query parameters: after_seq, limit. SSE id is event_seq; SSE event is the audit event kind; missing replay cursors return cursor_not_found before the stream opens, carrying event_log_epoch, oldest_retained_seq, and event_head_seq from one committed read view so clients can distinguish a retained-prefix gap from an epoch change. Envelopes carry the additive projection_effect field while events.projection-effect.v1 is advertised. If the receiver lags, the server closes the stream so clients can backfill after the last contiguous SSE id before reconnecting. Breaking change: the projection query parameter, StreamEventEnvelope.projection, StreamEventEnvelope.contract_version, and StreamEventEnvelope.provenance have been removed; the envelope contract version is declared once by the x-holon-event-contract-version response header, and payload_schema is present only on typed events.
         */
        get: operations["agentEventsStream"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/agents/{agent_id}/messages/{message_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Message detail
         * @description Return a persisted message envelope by id for the selected agent.
         */
        get: operations["agentMessage"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/agents/{agent_id}/messages/{message_id}/withdraw": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Withdraw unexecuted operator input
         * @description Atomically withdraw one operator-submitted input that execution has not claimed yet; the input never enters model context or triggers execution. Competes with claim and interject admission via compare-and-set; idempotent retries keep the first withdrawal timestamp.
         */
        post: operations["agentMessageWithdraw"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/agents/{agent_id}/messages:batchGet": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Batch get messages
         * @description Return persisted message envelopes for the selected agent. Missing or cross-agent ids are reported in missing_message_ids.
         */
        post: operations["agentMessagesBatchGet"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/agents/{agent_id}/model": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Agent model
         * @description Return the agent model read state (source, runtime default, effective/requested/active routes, fallback chain, overrides, service tier, and resolved policy) exactly as the full summary .model object, without building a full or compact agent summary. Loaded agents are served from in-memory state; unloaded agents read only persisted model material without activating a runtime.
         */
        get: operations["agentModel"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/agents/{agent_id}/projection-snapshot": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Agent projection snapshot
         * @description Per-Agent canonical projection snapshot for an active Agent, including subagents (RFC: observer sync): compact current state plus revision anchors at one committed consistency boundary. snapshot_through_seq equals the committed per-Agent event head of the same view; clients replay only event_seq greater than it. Served only while the agents.projection-snapshot.v1 capability is advertised; route registration alone is never sufficient.
         */
        get: operations["agentProjectionSnapshot"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/agents/{agent_id}/skills": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * List agent skills
         * @description Return skills enabled/effective for an agent.
         */
        get: operations["agentSkills"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/agents/{agent_id}/skills/{skill_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Agent skill detail
         * @description Return metadata and SKILL.md content for a skill in the target agent's effective catalog. The agent selects the active execution-root version.
         */
        get: operations["agentSkillDetail"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/agents/{agent_id}/state": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Agent state snapshot
         * @description Return the lightweight bootstrap snapshot for an agent. Heavy task, work-item, operator notification, and execution details are available through dedicated routes and events.
         */
        get: operations["agentState"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/agents/{agent_id}/status": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Agent status
         * @description Return the compact public agent status projection by default. detail=full is deprecated (#5336): it still returns the complete AgentSummary read model during the deprecation window, but will be removed in a future breaking release; prefer compact plus dedicated detail queries.
         */
        get: operations["agentStatus"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/agents/{agent_id}/subagents": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * List subagents
         * @description Read a page of active identities attached to the requested supervisor without waking them. An Independent root returns flattened descendants; an attached supervisor returns direct children. Order: updated_at descending, then agent_id ascending.
         */
        get: operations["listSubagents"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/agents/{agent_id}/tasks": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * List tasks
         * @description Return active task records by default, or bounded terminal task records. Query parameters: status (active or terminal), limit (terminal defaults to and is capped at 20).
         */
        get: operations["agentTasks"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/agents/{agent_id}/tasks/{task_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Task status
         * @description Return a task lifecycle snapshot by id.
         */
        get: operations["agentTaskStatus"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/agents/{agent_id}/tasks/{task_id}/output": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Task output
         * @description Return a task output snapshot. Query parameters: block, timeout_ms.
         */
        get: operations["agentTaskOutput"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/agents/{agent_id}/timers": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * List timers
         * @description Return timer records. Select all, active, or terminal (completed/cancelled) history before applying limit.
         */
        get: operations["agentTimers"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/agents/{agent_id}/timers/{timer_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Timer detail
         * @description Return a timer record by id.
         */
        get: operations["agentTimer"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/agents/{agent_id}/tool-executions/{tool_execution_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Tool execution detail
         * @description Return a persisted tool execution record by id.
         */
        get: operations["agentToolExecution"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/agents/{agent_id}/tool-executions/{tool_execution_id}/artifacts/{artifact_index}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Tool execution artifact
         * @description Return UTF-8 content for an artifact referenced by the selected tool execution. Artifact paths are resolved server-side and confined to the agent runtime data directory.
         */
        get: operations["agentToolExecutionArtifact"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/agents/{agent_id}/transcript": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Recent transcript
         * @description Return recent transcript entries. Query parameter: limit.
         */
        get: operations["agentTranscript"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/agents/{agent_id}/transcript/{entry_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Transcript entry detail
         * @description Return a persisted transcript entry by id for the selected agent.
         */
        get: operations["agentTranscriptEntry"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/agents/{agent_id}/transcript:batchGet": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Batch get transcript entries
         * @description Return persisted transcript entries for the selected agent. Missing or cross-agent ids are reported in missing_entry_ids.
         */
        post: operations["agentTranscriptBatchGet"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/agents/{agent_id}/turns/{turn_id}/activities": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Conversation turn activity snapshot
         * @description Bounded activity records for one turn, including typed detail coverage, coverage boundary, and event head from one committed read transaction. Query parameters: limit and opaque before cursor. Served only while agents.conversation-read.v1 is advertised.
         */
        get: operations["agentConversationActivities"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/agents/{agent_id}/turns/{turn_id}/content": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post?: never;
        /**
         * Delete turn conversation content
         * @description Delete one turn's conversation content in one transaction: set the first content_deleted_at, remove turn-exclusive evidence, erase embedded body copies in retained tables, and invalidate derived context. Turn identity, timing, ownership, and settlement references survive. Idempotent retries keep the first timestamp. Active, unsettled, shared, or sealed turns are rejected with typed body-free conflicts. See RFC conversation-turn-deletion.
         */
        delete: operations["agentTurnContentDelete"];
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/agents/{agent_id}/turns/{turn_id}/deletion-preview": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Turn deletion impact preview
         * @description Body-free confirmation impact scope for deleting one turn's conversation content: input, Brief, tool-call, and transcript counts, whether the turn is already deleted, and derived-content handling notes. Served only while agents.conversation-turn-deletion.v1 is advertised.
         */
        get: operations["agentTurnDeletionPreview"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/agents/{agent_id}/work-items": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * List work items
         * @description Return work item records for the agent. Select all, active (including completing), or terminal history before applying limit.
         */
        get: operations["agentWorkItems"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/agents/{agent_id}/work-items/{work_item_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Work item detail
         * @description Return a work item record by id.
         */
        get: operations["agentWorkItem"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/agents/{agent_id}/worktree-summary": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Worktree summary
         * @description Return managed worktree summary for an agent.
         */
        get: operations["agentWorktreeSummary"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/auth/codex/device/start": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Start Codex device login
         * @description Request an OpenAI Codex device code and start a background job that persists the OAuth credential profile after user authorization.
         */
        post: operations["startCodexDeviceLogin"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/auth/method": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Authentication method
         * @description Return the configured authentication mode used by the Web login page.
         */
        get: operations["authMethod"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/auth/pairing/issue": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Issue pairing ticket
         * @description Issue a short-lived, single-use local pairing ticket. Requires an explicit control token or session.
         */
        post: operations["pairingIssue"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/auth/pairing/redeem": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Redeem pairing ticket
         * @description Exchange a one-time pairing ticket for a browser session cookie.
         */
        post: operations["pairingRedeem"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/auth/pairing/redeem/native": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Redeem native pairing ticket
         * @description Exchange a one-time pairing ticket for a native session credential.
         */
        post: operations["pairingRedeemNative"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/auth/session/exchange": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Exchange session credential
         * @description Exchange a static or bootstrap credential for a revocable session credential and browser session cookie.
         */
        post: operations["sessionExchange"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/auth/session/exchange/native": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Exchange native session credential
         * @description Exchange a static or bootstrap credential for a revocable session credential and native session response.
         */
        post: operations["sessionExchangeNative"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/auth/session/me": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Current session user
         * @description Return the identity behind the current session: the authenticated OIDC user, or the stable local control identity for static-token deployments.
         */
        get: operations["sessionMe"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/auth/{provider}/device/start": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Start OAuth device login
         * @description Request a provider OAuth device code and start a background job that persists the OAuth credential profile after user authorization. Supported providers include openai-codex, xai, and github-copilot (which uses a bundled public OAuth app by default, with optional client id overrides).
         */
        post: operations["startOAuthDeviceLogin"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/briefs": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Default agent briefs alias
         * @description Compatibility alias for the default agent briefs route. Query parameter: limit.
         */
        get: operations["defaultBriefs"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/callbacks/wake/{callback_token}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Callback wake ingress (deprecated)
         * @description Deprecated compatibility alias for /api/inbox/webhooks/{webhook_token}. Resolves inbox webhook tokens first and falls back to active legacy external triggers, committing events into the Event Inbox ledger and returning Deprecation: true.
         */
        post: operations["callbackWake"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/content-reports": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Report AI content
         * @description Save an authenticated user's report about user-visible AI content.
         */
        post: operations["createContentReport"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agent-deletions": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * List agent deletions needing attention
         * @description List deletion jobs parked in needs_attention with full diagnostics (deletion_id, agent_id, phase, attempts, failure_kind, last_error, workspace_conflict) for operator triage. The status filter currently accepts only needs_attention; resolving a job stays on the per-agent resolve endpoint.
         */
        get: operations["listAgentDeletions"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agent-deletions/resources": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * List deletion resources
         * @description Authenticated operator only. Lists unresolved resources after identity completion. Supply both original deletion_id and incarnation for history, including settled roots.
         */
        get: operations["listDeletionResources"];
        put?: never;
        /**
         * Retry one retained root
         * @description Authenticated operator only. Accept one versioned retry for a retryable retained root. Never forces removal or reopens identity deletion.
         */
        post: operations["retryDeletionResource"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agent-deletions/{deletion_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Get durable agent deletion record
         * @description Read a durable deletion record by deletion_id, including its agent_force_delete_requested audit, linked terminal status, recovery decisions, and resource counts. Survives AgentHome removal, runtime-history GC, and same-ID reincarnation.
         */
        get: operations["getAgentDeletionRecord"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/tree": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Agent tree
         * @description Return the authenticated operator Agent tree built from canonical lineage.
         */
        get: operations["agentTree"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post?: never;
        /**
         * Delete agent
         * @description Fence an agent and create or return its durable deletion job. Supplying expected_incarnation without force selects the shared safe cleanup admission for ephemeral supervision-attached children. Supplying force=true previews (dry_run=true) or executes (confirm=true, expected_incarnation, reason) explicit control-plane force delete for a currently supervised private ephemeral child, archiving user deliverables by default and recording a durable agent_force_delete_requested audit.
         */
        delete: operations["deleteAgent"];
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/acp-interactions": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * List pending ACP interactions
         * @description List pending ACP permission and elicitation requests for a loaded agent.
         */
        get: operations["listAcpInteractions"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/acp-interactions/{interaction_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Resolve ACP interaction
         * @description Answer one pending ACP permission or elicitation request with an operator decision or form content.
         */
        post: operations["resolveAcpInteraction"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/acp-model": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Save an ACP model or thinking-level request
         * @description Set or clear the ACP model and/or thinking_level request for the current agent incarnation, without starting an agent or contacting the harness. A successful response acknowledges storage only.
         */
        post: operations["setAgentAcpModel"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/acp-model/refresh": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Refresh ACP model and thinking-level choices
         * @description Probe the agent's configured ACP harness profile in an isolated, read-only process to refresh cached selectable model and thinking-level choices without activating the agent or mutating its session state.
         */
        post: operations["refreshAgentAcpModels"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/cleanup-preflight": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Preflight safe agent cleanup
         * @description Run a read-only safe cleanup preflight for an explicit agent_id and expected_incarnation without writing, fencing, or waking the target runtime.
         */
        get: operations["preflightAgentCleanup"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/connectors": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * List agent connectors
         * @description List enabled connector instances bound to the target agent with at least one event or tool exposure, without exposing raw credentials or URLs.
         */
        get: operations["listAgentConnectors"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/connectors/{connector_id}/binding": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        /**
         * Ensure agent connector binding
         * @description Add tool and event grants to the target agent's binding to one registered connector instance. Empty tool and event arrays grant all tools; an event-only binding adds no tool grant. The write commits synchronously; there is no offline deferred-write mode.
         */
        put: operations["ensureAgentConnectorBinding"];
        post?: never;
        /**
         * Remove agent connector binding grants
         * @description Remove the selected tool and event grants from the exact agent binding. Empty tool and event arrays remove the whole binding.
         */
        delete: operations["removeAgentConnectorBinding"];
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/connectors/{connector_id}/sync": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Sync one agent connector
         * @description Refresh the catalog of one enabled connector already bound to the target agent and return one result row. Unbound connectors fail closed with 403 grant_denied; the route never registers instances or creates bindings and keeps generic control admission.
         */
        post: operations["syncAgentConnector"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/connectors/{connector_id}/tools": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * List agent connector tools
         * @description Discover tools exposed by a connector instance bound to the target agent and filter them to the agent's granted tool set.
         */
        get: operations["listAgentConnectorTools"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/connectors/{connector_id}/tools/call": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Invoke agent connector tool
         * @description Execute one granted tool call inside the runtime host using Holon-managed credentials.
         */
        post: operations["callAgentConnectorTool"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/control": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Control agent lifecycle
         * @description Submit a lifecycle control action.
         */
        post: operations["controlAgent"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/conversation/shadow-diagnostics": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Conversation shadow diagnostics
         * @description Control-authenticated, metadata-only bounded comparison of canonical turn/source metadata and the conversation projection from one deferred read transaction. It never returns Brief bodies, transcript/tool payloads, or a second event ledger. Query parameter: turn_limit.
         */
        get: operations["agentConversationShadowDiagnostics"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/create": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Create named agent
         * @description Create a public named agent, optionally from a template.
         */
        post: operations["createAgent"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/current-run/abort": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Abort current run
         * @description Request abort for the current agent run.
         */
        post: operations["abortCurrentRun"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/debug-prompt": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Debug prompt
         * @description Render a diagnostic prompt preview.
         */
        post: operations["debugPrompt"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/delete-status": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Agent deletion status
         * @description Return the identity tombstone and current or completed deletion job. Resource counts settle separately from identity completion.
         */
        get: operations["agentDeleteStatus"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/deletion/resolve": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Resolve stopped agent deletion
         * @description Abandon returns a stopped identity to active. Quarantine-worktree preserves the checkout, resolves an exact registration and resumes a workspace ownership stop or releases residue after deletion. Resume-workspace retains an unowned registration and resumes only the specified deletion job after verifying checkout absence. Retain-conflicting-root isolates a conflicting root registration untouched without mutating Git or disk and releases only proven stopped-target references so the original job can continue. Reverify-workspace re-verifies a stopped Workspace occupancy conflict or legacy released_at format false-positive on the original job against current evidence without skipping phases or resetting the retry budget. Retry-archive retries a failed archive phase without changing the archive destination.
         */
        post: operations["resolveAgentDeletion"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/detail": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Agent detail
         * @description Return the canonical Agent identity, lifecycle, profile, and deletion detail. Active subagents are addressable by ID even when omitted from the roster.
         */
        get: operations["agentDetail"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/enqueue": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Enqueue internal follow-up
         * @description Enqueue an internal follow-up message for the target agent using the Enqueue tool contract and self-enqueue authority cap.
         */
        post: operations["controlEnqueueAgent"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/external-triggers": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * List external triggers
         * @description Read-only diagnostic list of retained active and revoked external triggers for the target agent. Cursor pagination over (created_at desc, external_trigger_id desc) with an optional exact 16-hex token fingerprint filter. Returns metadata and fingerprints only; tokens, full hashes, and callback URLs are never included. The top-level callback_base_url_is_loopback flag reports whether the configured callback host is localhost, 127.0.0.1, or ::1; it does not establish that any other host is publicly reachable.
         */
        get: operations["listExternalTriggers"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/external-triggers/ensure": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Ensure external trigger
         * @description Idempotently return the target agent's single active default wake_hint external trigger, provisioning a new one when no active default remains. The response contains the sensitive trigger_url and uses Cache-Control: no-store. Reusing an existing verified capability records a sanitized audit event without the URL or token; concurrent requests never provision a second active default.
         */
        post: operations["ensureExternalTrigger"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/external-triggers/revoke": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Revoke external trigger
         * @description Revoke the target agent's current active default external trigger, or one explicit external trigger owned by the agent. An omitted body or empty JSON object revokes the current default and returns revoked: null when no active default remains. An explicit unknown or foreign external_trigger_id returns 404. A later ensure provisions a fresh token.
         */
        post: operations["revokeExternalTrigger"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/external-triggers/{external_trigger_id}/reveal": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Reveal external trigger token
         * @description Read the stored plain-text callback token for one active external trigger. Uses ordinary control admission like ensure, including trusted-local access and supported sessions. No additional static control token is required. Responses use Cache-Control: no-store. Answers 404 when the target or trigger is absent, 409 trigger_not_active when revoked, and 409 token_unavailable when no stored token can be safely verified against its hash.
         */
        post: operations["revealExternalTrigger"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/inbox/ack": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Acknowledge inbox entries
         * @description Idempotently acknowledges explicit entry IDs or the unfiltered prefix through a position. In prefix mode, read_next optionally reads a page in the same transaction. The page cursor defaults to through_position; its filters never restrict the acknowledgement.
         */
        post: operations["ackInboxEntries"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/inbox/context": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Read an anchored inbox context window
         * @description Reads the anchor and nearest preceding and following entries in the same recorded conversation, in ascending position order. This does not acknowledge entries. A missing or expired anchor returns 404.
         */
        get: operations["getInboxContext"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/inbox/entries": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Read inbox entries
         * @description Reads a bounded page of entry metadata without acknowledging entries. Grouping applies within the page only.
         */
        get: operations["listInboxEntries"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/inbox/entries/{entry_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Get inbox entry
         * @description Reads an entry owned by the target agent. If present, the payload has exactly one of payload_json, payload_text or payload_base64. Returns 404 for an unknown or foreign entry ID.
         */
        get: operations["getInboxEntry"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/inbox/lookup": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Look up inbox deliveries by business key
         * @description Requires exactly one of entity_key and operation_key. Returns read-only metadata in ascending position order, including acknowledged deliveries. A miss does not establish that an operation was never processed.
         */
        get: operations["lookupInboxBusinessKey"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/inbox/status": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Get inbox status
         * @description Returns the watermarks, unread counters, wake hold and binding health for the target agent. Does not start the agent or modify its inbox.
         */
        get: operations["getInboxStatus"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/inbox/subscriptions": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * List MCP inbox subscriptions
         * @description List MCP event subscription bindings owned by the target agent.
         */
        get: operations["listInboxSubscriptions"];
        put?: never;
        /**
         * Add MCP inbox subscription
         * @description Validate operator grants and server event descriptor, then idempotently open or resume an MCP event subscription for the target agent.
         */
        post: operations["addInboxSubscription"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/inbox/subscriptions/{binding_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Get MCP inbox subscription status
         * @description Return current status, checkpoint, health, and lifecycle metadata for one MCP event subscription owned by the target agent.
         */
        get: operations["getInboxSubscriptionStatus"];
        put?: never;
        post?: never;
        /**
         * Remove MCP inbox subscription
         * @description Fence the subscription generation and cancel armed wait claims before stopping the background MCP poll/stream worker.
         */
        delete: operations["removeInboxSubscription"];
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/inbox/webhooks": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * List inbox webhooks
         * @description Sanitized listing of the target agent's dedicated inbox webhook bindings: binding IDs, names, status, generation, window policy, token fingerprints, optional UTC RFC 3339 binding created_at/updated_at timestamps, and health. Never returns tokens or webhook URLs.
         */
        get: operations["listInboxWebhooks"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/inbox/webhooks/ensure": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Ensure inbox webhook
         * @description Idempotently create or update a named inbox webhook binding and return its capability webhook_url. Submitting an existing active binding updates its settings and reuses the current token (rotated=false); creating a new binding or reactivating a revoked binding issues a new token (rotated=true). The response contains the sensitive webhook_url and uses Cache-Control: no-store.
         */
        post: operations["ensureInboxWebhook"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/inbox/webhooks/revoke": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Revoke inbox webhook
         * @description Revoke a named inbox webhook binding. The generation bump fences the token and inbound tokens stop resolving. A later ensure reactivates the binding with a fresh token.
         */
        post: operations["revokeInboxWebhook"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/inbox/webhooks/rotate": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Rotate inbox webhook token
         * @description Rotate the token of a named inbox webhook binding, bumping its generation so the previous token stops resolving immediately. The response contains the new sensitive webhook_url and uses Cache-Control: no-store.
         */
        post: operations["rotateInboxWebhook"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/invoke": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Invoke agent
         * @description Invoke an existing agent or create and invoke a supervised subagent as the path agent, returning a tracked invocation task handle.
         */
        post: operations["controlInvokeAgent"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/model": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Set agent model override
         * @description Set an agent model override and optional reasoning effort.
         */
        post: operations["setAgentModel"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/model/clear": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Clear agent model override
         * @description Clear an agent model override.
         */
        post: operations["clearAgentModel"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/name": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        /**
         * Rename agent
         * @description Update the display name of an active Agent, including a subagent, without changing its ID or incarnation. Display names need not be unique. A declared caller is an audit trace, not an authorization grant.
         */
        patch: operations["renameAgent"];
        trace?: never;
    };
    "/api/control/agents/{agent_id}/operator-bindings": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Create operator binding
         * @description Create or update a remote operator transport binding.
         */
        post: operations["createOperatorTransportBinding"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/operator-ingress": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Operator ingress
         * @description Deliver an authenticated remote operator prompt.
         */
        post: operations["operatorIngress"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/promote": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Promote subagent
         * @description Atomically promote a supervised subagent in place to a self-owned, persistent, independent agent while preserving its ID, incarnation, lineage, home, history, memory, work items, and workspace bindings. Rejects when the target is executing, has an in-flight invocation, or has an unsettled task result. A declared caller is an audit trace, not an authorization grant.
         */
        post: operations["promoteAgent"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/prompt": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Submit operator prompt
         * @description Submit a trusted operator prompt through the control plane.
         */
        post: operations["controlPrompt"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/quarantine/retry": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Retry one agent constructor
         * @description Retry the normal constructor and bootstrap gate for an agent isolated by provider recovery evidence. Requires trusted local or authenticated operator control. Does not repair or bypass evidence.
         */
        post: operations["retryConstructorQuarantine"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/queue/dead-letters/{message_id}/ack": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Acknowledge dead letter
         * @description Idempotently hide a current-incarnation dead letter from the default view without changing delivery state or audit history. Requires trusted local control or authenticated operator control.
         */
        post: operations["acknowledgeQueueDeadLetter"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/queue/dispositions": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * List queue dispositions
         * @description Return metadata-only dispositions and counts for the current agent incarnation. Requires trusted local control or authenticated operator control.
         */
        get: operations["queueDispositions"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/repair": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Repair agent bootstrap
         * @description Retry incomplete post-create bootstrap steps without recreating the agent.
         */
        post: operations["repairAgent"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/reset-callback": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Reset external trigger callback
         * @description Revoke the current external trigger and provision a fresh one with a new token.
         */
        post: operations["resetCallback"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/scheduler-repair": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Inspect scheduler repair state
         * @description Return active waits, queued wake-only messages, current source-revision drift, and retained-source repair-block diagnostics. Inspection does not authorize replay.
         */
        get: operations["inspectSchedulerRepair"];
        put?: never;
        /**
         * Apply scheduler repair
         * @description Dry-run or apply one OCC-guarded scheduler repair operation. Non-dry-run requests create and verify a SQLite backup before committing and emit an audit event.
         */
        post: operations["applySchedulerRepair"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/send-message": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Send agent message
         * @description Send a direct agent-to-agent message as the path agent using the shared agent messaging service and caller authority.
         */
        post: operations["controlSendAgentMessage"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/skills/disable": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Disable agent skill
         * @description Uninstall an agent-local skill installation for an agent. Does not manage workspace or shared user-library skills (returns 409 skill_not_agent_installed when only provided by those sources) and reports any remaining effective source after removal.
         */
        post: operations["disableSkill"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/skills/enable": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Enable agent skill
         * @description Enable a locally known skill for an agent.
         */
        post: operations["enableSkill"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/skills/install": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Install skill compatibility alias
         * @description Compatibility alias for older agent skill install behavior.
         */
        post: operations["installSkill"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/skills/uninstall": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Uninstall skill compatibility alias
         * @description Compatibility alias for /skills/disable (uninstalls an agent-local skill installation with the same error and remaining-source contract).
         */
        post: operations["uninstallSkill"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/tasks": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Create command task
         * @description Schedule a command task for an agent.
         */
        post: operations["createCommandTask"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/tasks/{task_id}/input": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Task input
         * @description Deliver text input to a managed task.
         */
        post: operations["taskInput"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/tasks/{task_id}/stop": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Task stop
         * @description Request cancellation for a managed task.
         */
        post: operations["taskStop"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/timers": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Create timer
         * @description Schedule a timer for an agent.
         */
        post: operations["createTimer"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/timers/{timer_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        /**
         * Edit timer content
         * @description Update only the display title or trigger instruction. Omitted fields stay unchanged; null clears the value. The schedule and already queued wakes are not changed.
         */
        patch: operations["editTimerContent"];
        trace?: never;
    };
    "/api/control/agents/{agent_id}/timers/{timer_id}/cancel": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Cancel timer
         * @description Cancel an active or paused timer. Cancellation is idempotent for already-cancelled timers; completed or missing timers return a shared error envelope.
         */
        post: operations["cancelTimer"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/timers/{timer_id}/pause": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Pause timer
         * @description Pause future triggers without retracting an already committed timer wake. Repeated pauses preserve the frozen delay; terminal timers return a conflict.
         */
        post: operations["pauseTimer"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/timers/{timer_id}/resume": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Resume timer
         * @description Resume from the frozen delay or the next calendar match, without making up missed triggers. Repeated resumes do not reschedule; terminal timers return a conflict.
         */
        post: operations["resumeTimer"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/timezone": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Get agent timezone
         * @description Return the effective agent timezone.
         */
        get: operations["getAgentTimezone"];
        put?: never;
        /**
         * Set agent timezone
         * @description Set an IANA timezone override.
         */
        post: operations["setAgentTimezone"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/timezone/clear": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Clear agent timezone
         * @description Restore runtime timezone fallback.
         */
        post: operations["clearAgentTimezone"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/wake": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Wake agent
         * @description Submit a trusted wake hint.
         */
        post: operations["controlWake"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/work-items": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Create work item
         * @description Create or enqueue a public work item objective.
         */
        post: operations["createWorkItem"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/work-items/{work_item_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        /**
         * Update work item
         * @description Mutate work item objective, plan status, todo list, or blocker fields.
         */
        patch: operations["updateWorkItem"];
        trace?: never;
    };
    "/api/control/agents/{agent_id}/work-items/{work_item_id}/complete": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Complete work item
         * @description Mark an open work item completed.
         */
        post: operations["completeWorkItem"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/work-items/{work_item_id}/pick": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Pick work item
         * @description Make an existing open work item the current focus for the agent.
         */
        post: operations["pickWorkItem"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/workspace/attach": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Attach workspace
         * @description Attach a workspace path to an agent.
         */
        post: operations["attachWorkspace"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/workspace/detach": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Detach workspace
         * @description Detach a workspace binding by workspace id.
         */
        post: operations["detachWorkspace"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/workspace/exit": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Exit workspace
         * @description Return an agent to its default AgentHome workspace.
         */
        post: operations["exitWorkspace"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/workspace/state": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Workspace state
         * @description Read the target agent's active workspace, execution root, cwd, attached workspaces, registered worktrees, and occupancy. Contract parity with the GetWorkspaceState built-in tool; the tool is not removed. Declared caller headers are traces, not authorization.
         */
        get: operations["workspaceState"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/workspace/switch": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Switch workspace
         * @description Switch the target agent's active workspace projection. Body aligned with SwitchWorkspaceArgs: exactly one of workspace_id, execution_root_id, or path, with optional cwd. Reuses the SwitchWorkspace runtime validation and switch logic; the built-in tool is not removed.
         */
        post: operations["switchWorkspace"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/worktrees": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Create worktree
         * @description Create or safely reuse a managed worktree from an attached workspace. Body aligned with CreateWorktreeArgs; registered-worktree and unmerged-branch protections of the shared runtime path apply unchanged.
         */
        post: operations["createWorktree"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/agents/{agent_id}/worktrees/remove": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Remove worktree
         * @description Remove a registered worktree. Body aligned with RemoveWorktreeArgs: exactly one of execution_root_id or path. Removal refuses dirty, locked, unregistered, canonical, or occupied roots and keeps unmerged branches; the built-in tool is not removed.
         */
        post: operations["removeWorktree"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/connector-packages": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * List installed connector packages
         * @description List packages in the local connector package store with their locked source, version, target, and auth type. Served from the local store only; no catalog access.
         */
        get: operations["listConnectorPackages"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/connector-packages/catalog": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * List the connector catalog
         * @description Discover connector packages from the built-in catalog origin. Read-only discovery of ids, versions, targets, auth, capabilities, and operations; nothing is installed and no credentials are involved.
         */
        get: operations["listConnectorCatalog"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/connector-packages/import": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Import a custom connector package
         * @description Import a custom OpenAPI 3 document from a file, paste, or anonymous HTTPS URL into the custom package store. The document is validated (single document, in-document references only, one of none or bearer auth), the manifest is completed, and the full local copy is digest-locked; the URL fetch follows host outbound rules, never follows redirects, never sends credentials, and never persists URL parameters. Importing grants no permissions; a same version with different content is rejected.
         */
        post: operations["importConnectorPackage"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/connector-packages/install": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Install a connector package
         * @description Download one catalog version into $HOLON_HOME/connector-packages after verifying every file against the index digests and checking client compatibility. Installing a package grants no tool permissions; instances, credential profiles, and agent bindings are separate explicit steps.
         */
        post: operations["installConnectorPackage"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/connector-packages/{source}/{id}/{version}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post?: never;
        /**
         * Uninstall a connector package
         * @description Remove one installed package. Blocked with 409 package_in_use while any connector instance still references the exact version; credential profiles and other packages are never touched.
         */
        delete: operations["uninstallConnectorPackage"];
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/connector-packages/{source}/{id}/{version}/export": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Export connector package files
         * @description Return the secret-free declarative files of an installed package for contribution: exactly the files recorded in the package lock, for example the manifest, document, and any extra files such as a README, each re-verified against the lock first. Credential profiles, grants, bindings, and the local lock file are never exported.
         */
        get: operations["exportConnectorPackage"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/connectors": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * List connector instances
         * @description List registered connector instances with sanitized registration metadata only; raw URLs and credential values are never returned and credential profiles are reported by reference.
         */
        get: operations["listConnectors"];
        put?: never;
        /**
         * Sync connector catalogs
         * @description Refresh the catalogs of enabled connector instances in the daemon and return per-instance results. Omit connector_id in the JSON body to sync all enabled instances. Requires shared management admission.
         */
        post: operations["syncConnectors"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/connectors/{connector_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Get connector instance
         * @description Return one registered connector instance with its editable definition (including stdio env for authenticated control-plane operators), bindings, and locally cached catalog summary, or 404 connector_not_found.
         */
        get: operations["getConnector"];
        /**
         * Ensure connector instance
         * @description Create or update one connector instance registration and return its sanitized view. The write commits synchronously with no offline deferred-write mode, and requires shared management admission: trusted Unix socket, valid control token, or authenticated session.
         */
        put: operations["ensureConnector"];
        post?: never;
        /**
         * Delete connector instance
         * @description Remove one connector instance registration and its agent bindings in one configuration transaction. Referenced credential profiles are not deleted. Requires shared management admission.
         */
        delete: operations["deleteConnector"];
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/connectors/{connector_id}/enabled": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        /**
         * Set connector instance enabled
         * @description Enable or disable one connector instance without deleting the registration or credential profile. Both changes require shared management admission.
         */
        put: operations["setConnectorEnabled"];
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/connectors/{connector_id}/launch-approval": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        /**
         * Approve or revoke MCP package command launch
         * @description Explicitly approve or revoke launching the declared stdio command for an MCP package connector instance. Approving verifies the local package lock, manifest command/args, required typed config, and non-HTTP-bound credential profile without spawning a subprocess; revoking evicts active pooled sessions.
         */
        put: operations["setConnectorLaunchApproval"];
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/connectors/{connector_id}/rollback": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Roll back a package-backed connector instance
         * @description Switch a package-backed instance back to an already installed older version. The target is read from the local package store with no catalog access; the same diff and confirmation rules as upgrade apply before the atomic configuration switch.
         */
        post: operations["rollbackConnectorPackage"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/connectors/{connector_id}/sessions": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * List active connector MCP sessions
         * @description List active pooled MCP tool sessions for an explicit connector instance across all agents, or filter by an explicit agent_id query parameter. Declared caller context is for audit tracing only and never restricts visibility to self.
         */
        get: operations["listConnectorSessions"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/connectors/{connector_id}/sessions/kill": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Kill one connector MCP session
         * @description Evict and close one active pooled MCP tool session matching the exact session_key under the target connector instance. The next tool call rebuilds the session using existing pool logic.
         */
        post: operations["killConnectorSession"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/connectors/{connector_id}/sessions/restart": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Restart all connector MCP sessions
         * @description Evict all pooled MCP tool sessions and cancel/rebuild all active MCP subscription poll/stream workers for the target connector instance without modifying binding generation, remote checkpoints, or connector configuration.
         */
        post: operations["restartConnectorSessions"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/connectors/{connector_id}/upgrade": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Upgrade a package-backed connector instance
         * @description Switch a package-backed instance to a newer catalog version. Without confirm this stages and verifies the target and returns the diff plus required confirmations; with confirm it installs the target package and commits the switch in one audited configuration transaction, keeping the old package for rollback. Target or auth changes and new operations covered by existing bindings require explicit item-by-item confirmation.
         */
        post: operations["upgradeConnectorPackage"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/network/tailscale/serve": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Tailscale Serve status
         * @description Return the desired and actual Tailscale Serve state, including conflicts.
         */
        get: operations["tailscaleServeStatus"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/network/tailscale/serve/disable": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Disable Tailscale Serve
         * @description Disable the Holon root Serve rule without removing another rule, then persist the desired state.
         */
        post: operations["disableTailscaleServe"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/network/tailscale/serve/enable": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Enable Tailscale Serve
         * @description Enable the Holon root Serve rule without replacing a conflicting rule, then persist the desired state.
         */
        post: operations["enableTailscaleServe"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/runtime/config": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Runtime config
         * @description Return the daemon effective runtime configuration surface.
         */
        get: operations["runtimeConfig"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        /**
         * Update runtime config
         * @description Persist runtime-mutable config updates and classify their effect as restart/reload-required or rejected.
         */
        patch: operations["runtimeConfigUpdate"];
        trace?: never;
    };
    "/api/control/runtime/config/migrate-model-routes": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Migrate model config routes
         * @description Inspect legacy model route references or persist a complete canonical migration across config.json and agent state.
         */
        post: operations["migrateModelConfigRoutes"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/runtime/credentials": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Runtime credential profiles
         * @description List credential profiles stored in the runtime credential store.
         */
        get: operations["runtimeCredentials"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/runtime/credentials/{profile}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        /**
         * Set runtime credential
         * @description Set an API key credential profile in the runtime credential store.
         */
        put: operations["setRuntimeCredential"];
        post?: never;
        /**
         * Delete runtime credential
         * @description Remove a credential profile from the runtime credential store.
         */
        delete: operations["deleteRuntimeCredential"];
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/runtime/decision/local-onnx/preset/{preset}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Local ONNX preset status
         * @description Return the managed-cache status for a local ONNX decision preset.
         */
        get: operations["runtimeDecisionLocalOnnxPreset"];
        put?: never;
        /**
         * Download local ONNX preset
         * @description Explicitly download and verify a local ONNX decision preset into the managed cache.
         */
        post: operations["runtimeDecisionLocalOnnxPresetDownload"];
        /**
         * Cancel local ONNX preset download
         * @description Remove an incomplete managed-cache download without changing Decision configuration.
         */
        delete: operations["runtimeDecisionLocalOnnxPresetCancel"];
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/runtime/decision/test": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Test Decision provider
         * @description Run a fixed, side-effect-free Decision provider smoke test without returning credentials or mutating configuration.
         */
        post: operations["testDecision"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/runtime/metrics": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Runtime OpenMetrics
         * @description Return a bounded, low-cardinality OpenMetrics snapshot for runtime performance and diagnostics; reader pools use only fixed labels.
         */
        get: operations["runtimeMetrics"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/runtime/performance": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Runtime performance diagnostics
         * @description Return bounded in-process performance diagnostics for HTTP, projections, DB, reader pools, and scheduler activity.
         */
        get: operations["runtimePerformance"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/runtime/readiness": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Runtime readiness
         * @description Return daemon readiness metadata.
         */
        get: operations["runtimeReadiness"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/runtime/shutdown": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Runtime shutdown
         * @description Request graceful runtime shutdown.
         */
        post: operations["runtimeShutdown"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/runtime/status": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Runtime status
         * @description Return daemon status and runtime activity metadata.
         */
        get: operations["runtimeStatus"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/runtime/traces": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Recent runtime traces
         * @description Return summaries for the bounded in-memory recent trace ring.
         */
        get: operations["runtimeTraces"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/runtime/traces/search": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Search runtime traces
         * @description Search the bounded in-memory recent trace ring and retained persistent diagnostics by trace or span attributes.
         */
        get: operations["runtimeTraceSearch"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/runtime/traces/{trace_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Runtime trace waterfall
         * @description Return the recorded span waterfall for a recent or retained persistent trace.
         */
        get: operations["runtimeTrace"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/templates/install": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Install template
         * @description Install a template package from a GitHub tree URL into the user global library.
         */
        post: operations["installTemplate"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/templates/remove": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Remove template
         * @description Remove a template from the user global library.
         */
        post: operations["removeTemplate"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/workspaces": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * List registered workspaces
         * @description Read the caller's own workspace bindings, an explicitly selected agent's bindings, or the complete registry. A declared agent caller may only read its own bindings. Without a declared caller, select exactly one of agent or all=true.
         */
        get: operations["listWorkspaces"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/workspaces/repair": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Repair workspace registration
         * @description Repair one unreferenced legacy workspace registration, without attaching or switching any agent.
         */
        post: operations["repairWorkspace"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/control/workspaces/{workspace_id}/reconcile": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Reconcile worktree registrations
         * @description Preview stale registrations for one workspace. With apply=true, independently recheck and archive eligible registrations without changing Git or files.
         */
        post: operations["reconcileWorkspaceRoots"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/desktop/capabilities": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Desktop capabilities
         * @description Explicit desktop integration available on the daemon host for authorized callers. Independent of the caller's network location; does not prove the browser and runtime share a filesystem.
         */
        get: operations["desktopCapabilities"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/desktop/reveal": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Reveal a file in Finder
         * @description Requires explicit desktop integration, control authorization, and matching Origin. Local mode without required credentials also requires a loopback Host. Resolves the registered file locator before invoking Finder on the daemon host; authenticated remote callers are allowed.
         */
        post: operations["desktopReveal"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/enqueue": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Enqueue default agent message
         * @description Enqueue a public channel/webhook message for the default agent.
         */
        post: operations["enqueueDefault"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/events/stream": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Global refresh hints
         * @description Return SSE agent_roster_hint discovery records and notifications.changed ({"v":1}) only when the authenticated control recipient's inbox changes. This live stream carries no cursor, brief text, or replay. Re-read the authoritative snapshots on connect or reconnect.
         */
        get: operations["eventsStream"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/file-references/resolve": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Resolve file references
         * @description Resolve absolute paths, historical workspace URIs, or relative paths with an explicit base file into registered workspace and execution-root locations.
         */
        post: operations["resolveFileReferences"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/handshake": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Protocol handshake
         * @description Return auth mode, protocol version, capabilities, and runtime hints.
         */
        get: operations["handshake"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/inbox/webhooks/{webhook_token}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Inbox webhook ingress
         * @description Dedicated capability-token ingress for the event inbox ledger. Standard headers select idempotency key, event name, group key, subject, and wake class. Commits the entry to the inbox database without taking the runtime write lock and returns 202 with the disposition; an asynchronous bridge delivers one merged wake.
         */
        post: operations["inboxWebhookIngress"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/jobs": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Create job
         * @description Create an asynchronous job. Currently supports kind=skill.install for Global Skill Library installation.
         */
        post: operations["createJob"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/jobs/{job_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Job status
         * @description Return a generic asynchronous job snapshot by id.
         */
        get: operations["jobStatus"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/memory/get": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Fetch runtime memory source
         * @description Fetch exact bounded memory content by source_ref, matching the agent MemoryGet tool contract.
         */
        post: operations["runtimeMemoryGet"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/models": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * List available models
         * @description Return model catalog entries and runtime availability.
         */
        get: operations["models"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/models/providers": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * List model providers
         * @description Return the resolved Provider projection filtered by availability and media capability.
         */
        get: operations["modelProviders"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/models/providers/{provider}/models": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * List models for one provider
         * @description Return the resolved model projection for one provider id from `/models/providers`, filtered by availability and media operation and paged by `model_ref` cursor. Unknown providers return `unknown_provider`; stale cursors return `invalid_cursor`.
         */
        get: operations["providerModels"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/models/refresh": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Refresh available models
         * @description Discover models for providers with missing or expired caches, then return the model catalog and runtime availability.
         */
        post: operations["refreshModels"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/notifications/pending": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Pending operator input
         * @description Return the complete actionable wait snapshot for the authenticated control recipient. Opening or reading a target does not resolve the wait. Cache-Control: no-store.
         */
        get: operations["pendingNotifications"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/notifications/recent": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Recent operator notifications
         * @description Return at most 100 notifications from the last 30 days for the authenticated control recipient, newest first. One entry per brief and recipient. Cache-Control: no-store.
         */
        get: operations["recentNotifications"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/search": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Search runtime memory
         * @description Search the same memory v2 index used by the agent MemorySearch tool.
         */
        post: operations["runtimeSearch"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/skills/catalog": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Skills catalog
         * @description Return the global user Skill Library catalog. Query parameter: scope.
         */
        get: operations["skillsCatalog"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/skills/catalog/add": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Add skill to library
         * @description Add or import a skill into the local Skill Library.
         */
        post: operations["addSkillToCatalog"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/skills/catalog/check": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Check skill library
         * @description Check Skill Library and lock-file consistency.
         */
        post: operations["checkSkillCatalog"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/skills/catalog/reconcile": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Reconcile skill library lock
         * @description Reconcile local Skill Library contents with .skill-lock.json, then check consistency. This does not fetch remote updates.
         */
        post: operations["reconcileSkillCatalog"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/skills/catalog/refresh": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Refresh runtime catalog
         * @description Refresh runtime Skill Library catalog by rescanning local skill roots. Does not reconcile with lock file or fetch remote updates.
         */
        post: operations["refreshSkillCatalog"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/skills/catalog/remove": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Remove skill from library
         * @description Remove a skill from the local Skill Library.
         */
        post: operations["removeSkillFromCatalog"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/skills/catalog/update": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Update skill library
         * @description Queue an asynchronous update of supported remote Skill Library entries described by .skill-lock.json. Progress and per-skill results are available through the returned job.
         */
        post: operations["updateSkillCatalog"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/skills/catalog/{skill_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Skill detail
         * @description Return catalog metadata and SKILL.md content for a Global Skill Library skill.
         */
        get: operations["skillDetail"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/state": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Default agent state alias
         * @description Compatibility alias for the default agent state route.
         */
        get: operations["defaultState"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/status": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Default agent status alias
         * @description Compatibility alias for the default agent status route. detail=full is deprecated (#5336): it still returns the complete AgentSummary read model during the deprecation window, but will be removed in a future breaking release; prefer compact plus dedicated detail queries.
         */
        get: operations["defaultStatus"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/templates/catalog": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Template catalog
         * @description Return the global AgentTemplate catalog (user global library + synced remote sources).
         */
        get: operations["templatesCatalog"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/templates/catalog/check": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Check template
         * @description Validate a local template directory without applying it.
         */
        post: operations["checkTemplate"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/templates/catalog/{catalog_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Template detail
         * @description Return template detail with full AGENTS.md content, manifest, and skill dependencies.
         */
        get: operations["templateDetail"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/templates/remote-sources/sync": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Sync remote template sources
         * @description Queue a daemon job that synchronizes configured AgentTemplate remote sources.
         */
        post: operations["syncTemplateRemoteSources"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/transcript": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Default agent transcript alias
         * @description Compatibility alias for the default agent transcript route. Query parameter: limit.
         */
        get: operations["defaultTranscript"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/workspaces/{workspace_id}/files": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Browse workspace root
         * @description List directory entries at the workspace root. Query parameters: execution_root_id.
         */
        get: operations["workspaceFilesRoot"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/workspaces/{workspace_id}/files/{path}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Browse workspace files
         * @description List a directory or read a file by path. Supports content negotiation: Accept: application/json returns structured metadata + content, other Accept values return raw body. Query parameters: execution_root_id, download, meta.
         */
        get: operations["workspaceFiles"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/worktree-summary": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Default agent worktree summary alias
         * @description Compatibility alias for the default agent worktree summary route.
         */
        get: operations["defaultWorktreeSummary"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
}
export type webhooks = Record<string, never>;
export interface components {
    schemas: {
        /** @description Baseline request DTO schema. Per-field schemas will be tightened as HTTP envelope and DTO contracts stabilize. */
        AbortCurrentRunRequest: {
            [key: string]: unknown;
        };
        /** AckDeadLetterRequest */
        AckDeadLetterRequest: {
            /** Format: uint64 */
            identity_incarnation: number;
        };
        /** @enum {string} */
        AcpModelAttempt: "pending" | "accepted" | "confirmed" | "failed";
        AcpModelChoice: {
            id: string;
            name: string;
        };
        /** @enum {string} */
        AcpModelChoicesSource: "live" | "cached";
        /** @enum {string} */
        AcpModelSource: "agent" | "profile" | "harness";
        AcpModelView: {
            attempt?: components["schemas"]["AcpModelAttempt"] | null;
            can_refresh_choices?: boolean;
            choices: components["schemas"]["AcpModelChoice"][];
            choices_source?: components["schemas"]["AcpModelChoicesSource"] | null;
            current_model?: string | null;
            current_thinking_level?: string | null;
            failure?: string | null;
            last_confirmed_model?: string | null;
            last_confirmed_thinking_level?: string | null;
            requested_model?: string | null;
            requested_thinking_level?: string | null;
            source: components["schemas"]["AcpModelSource"];
            thinking_attempt?: components["schemas"]["AcpModelAttempt"] | null;
            thinking_choices?: components["schemas"]["AcpThinkingChoice"][];
            thinking_failure?: string | null;
            thinking_source?: components["schemas"]["AcpModelSource"] | null;
        };
        AcpThinkingChoice: {
            name: string;
            value: string;
        };
        ActiveWorkspaceEntry: {
            access_mode: components["schemas"]["WorkspaceAccessMode"];
            cwd: string;
            execution_root: string;
            execution_root_id: string;
            occupancy_id?: string | null;
            projection_kind: components["schemas"]["WorkspaceProjectionKind"];
            projection_metadata?: components["schemas"]["WorkspaceProjectionMetadata"] | null;
            workspace_anchor: string;
            workspace_id: string;
        };
        /** AddSkillRequest */
        AddSkillRequest: {
            kind: {
                /** @constant */
                kind: "named";
                /**
                 * @default linked
                 * @enum {string}
                 */
                mode: "linked" | "copied";
                name: string;
            } | {
                /** @constant */
                kind: "local";
                /**
                 * @default linked
                 * @enum {string}
                 */
                mode: "linked" | "copied";
                path: string;
            } | {
                /** @constant */
                kind: "remote";
                /**
                 * @default linked
                 * @enum {string}
                 */
                mode: "linked" | "copied";
                package: string;
                skill?: string | null;
            };
        };
        /** @description First concrete AgentCanonicalProjection: compact current state plus stable revision anchors only. Deliberately excludes verbose timelines and full transcript/message history (see docs/implementation-decisions/104-agent-canonical-projection-v1-boundary.md). */
        AgentCanonicalProjection: {
            agent: components["schemas"]["AgentListEntry"];
            conversation: components["schemas"]["ConversationRevisionAnchors"];
            /** @description Current WorkItem anchor; null when the Agent has no current WorkItem. */
            current_work_item: components["schemas"]["AgentWorkItemAnchor"] | null;
            /** @description Records referenced by the projection but still resolvable through the batch record APIs. */
            hydration_references: components["schemas"]["AgentHydrationKey"][];
            /** @description Records deleted at or before the snapshot boundary; they terminate pending hydration without fetching a record that no longer exists. */
            hydration_tombstones: components["schemas"]["AgentHydrationKey"][];
            latest_brief: components["schemas"]["AgentLatestBrief"] | null;
        };
        /** AgentCleanupPreflightResponse */
        AgentCleanupPreflightResponse: {
            ok: boolean;
            /**
             * @description Structured read-only preflight outcome shared by `DeleteAgent(dry_run=true)`
             *      and the control-plane safe cleanup preflight endpoint (#5526).
             */
            preflight: {
                agent_id: string;
                blocker?: string | null;
                existing_job?: {
                    /** @description Cleanup scope recorded when an operator abandoned the job. */
                    abandon_cleanup?: {
                        /** @description Phases that had already completed when the job stopped. */
                        completed_phases: ("fence" | "quiesce" | "ingress" | "scheduler" | "workspace" | "archive" | "index" | "home" | "finalize")[];
                        /**
                         * @description True when the private-history purge proof is current and no residue
                         *      was found at abandonment time.
                         */
                        private_history_cleared: boolean;
                        /** @description True when deletion phases or private-history/lineage artifacts remain. */
                        residual_artifacts: boolean;
                        /**
                         * Format: uint64
                         * @description Number of canonical lineage child records still attached at
                         *      abandonment time.
                         */
                        retained_lineage_children: number;
                    } | null;
                    agent_id: string;
                    /** @description Explicit user-retained export, outside the deleted AgentHome. */
                    archive_path?: string | null;
                    /** Format: uint32 */
                    attempts: number;
                    /** @default false */
                    cascade_supervised_children: boolean;
                    /** Format: date-time */
                    completed_at?: string | null;
                    /** Format: date-time */
                    created_at: string;
                    deletion_id: string;
                    /** Format: uint64 */
                    expected_identity_revision: number;
                    failure_kind?: ("terminal_invariant" | "retry_budget_exhausted") | null;
                    /**
                     * @description Durable content-free audit record for an explicit control-plane force delete
                     *      (`agent_force_delete_requested`) (#5575). Retained independently of AgentHome
                     *      removal and runtime-history GC, and queryable by `deletion_id`.
                     */
                    force_delete_audit?: {
                        /** @default [] */
                        cascade_descendants: {
                            agent_id: string;
                            /** Format: uint64 */
                            incarnation: number;
                        }[];
                        cascade_supervised_children: boolean;
                        /** @description Trusted control-plane principal derived strictly from control admission. */
                        control_principal: string;
                        /**
                         * @description Separately labeled declared caller provenance (`HOLON_CALLER_AGENT_ID` /
                         *      `X-Holon-Caller-Agent-Id`), never used as an authorization credential.
                         */
                        declared_caller_agent_id?: string | null;
                        deletion_id: string;
                        /**
                         * @description Content-free summary of work and resources covered by a force-delete request
                         *      (#5575). Never copies full messages, prompts, or sensitive payloads.
                         */
                        disposition_summary: {
                            /** Format: uint */
                            active_waits: number;
                            archive_enabled: boolean;
                            archive_path?: string | null;
                            /** @default [] */
                            external_root_ids: string[];
                            had_pending_wake_hint: boolean;
                            /** Format: uint */
                            open_work_items: number;
                            /** Format: uint */
                            pending_deliveries: number;
                            /** Format: uint */
                            pending_timer_wakes: number;
                            /** Format: uint */
                            pending_timers: number;
                            /** Format: uint */
                            queued_inputs: number;
                            /** Format: uint */
                            unfinished_inbound_tasks: number;
                        };
                        event_kind: string;
                        /** Format: date-time */
                        original_sleeping_until?: string | null;
                        reason: string;
                        /** Format: date-time */
                        requested_at: string;
                        target_agent_id: string;
                        /** Format: uint64 */
                        target_incarnation: number;
                    } | null;
                    last_error?: string | null;
                    /** @default delete */
                    mode: ("delete" | "cleanup_repair") | "parent_cleanup";
                    /** Format: date-time */
                    next_attempt_at?: string | null;
                    /** @enum {string} */
                    phase: "fence" | "quiesce" | "ingress" | "scheduler" | "workspace" | "archive" | "index" | "home" | "finalize";
                    requested_by: string;
                    /** @description Explicit operator input required to continue a stopped job. */
                    required_input?: ("ownership_resolution" | "abandon_decision" | "unclassified") | null;
                    /**
                     * Format: date-time
                     * @description When the residue scanner last verified the private-history purge for
                     *      a Completed job (or the pipeline itself completed it under the current
                     *      deletion flow). Completed jobs carrying this marker are skipped by the
                     *      legacy residue scan; marker-less historical Completed jobs converge by
                     *      getting the marker after one verification pass.
                     */
                    residue_verified_at?: string | null;
                    status: ("pending" | "running" | "retryable_failed" | "completed") | "needs_attention" | "abandoned";
                    /** Format: date-time */
                    updated_at: string;
                    /**
                     * @description Content-free structured diagnostic attached when Workspace handoff stops on
                     *      a deterministic registration or occupancy conflict (#5574). Never embeds raw
                     *      `payload_json`.
                     */
                    workspace_conflict?: {
                        conflict_type: string;
                        execution_root_id?: string | null;
                        next_step: string;
                        payload_execution_root_id?: string | null;
                    } | null;
                    /**
                     * @description Durable receipt for isolating one conflicting registration row as a retained
                     *      resource without rewriting the ambiguous registration or touching Git/disk
                     *      (#5574). Scoped strictly to this job, incarnation, root, and snapshot digest.
                     */
                    workspace_conflict_resolution?: {
                        conflict_type: string;
                        /** Format: date-time */
                        consumed_at?: string | null;
                        /** Format: date-time */
                        decided_at: string;
                        evidence_sha256: string;
                        execution_root_id: string;
                        /** Format: uint64 */
                        incarnation: number;
                        /** Format: date-time */
                        invalidated_at?: string | null;
                        /** Format: date-time */
                        stopped_at: string;
                    } | null;
                    /** @description Durable receipt, not authority to skip a root on any other job or stop. */
                    workspace_resume?: {
                        /** Format: date-time */
                        consumed_at?: string | null;
                        /** Format: date-time */
                        decided_at: string;
                        evidence_sha256: string;
                        execution_root_id: string;
                        /** Format: uint64 */
                        incarnation: number;
                        /** Format: date-time */
                        invalidated_at?: string | null;
                        /** Format: date-time */
                        stopped_at: string;
                    } | null;
                    /**
                     * @description Durable receipt for explicitly re-verifying a stopped Workspace occupancy
                     *      conflict / legacy `released_at` false-positive on the original deletion job
                     *      (#5597). Scoped strictly to this job, incarnation, stopped checkpoint, and
                     *      live evidence digest; never skips phases or resets the general retry budget.
                     */
                    workspace_reverify?: {
                        /** Format: date-time */
                        consumed_at?: string | null;
                        /** Format: date-time */
                        decided_at: string;
                        evidence_sha256: string;
                        /** Format: uint64 */
                        incarnation: number;
                        /** Format: date-time */
                        invalidated_at?: string | null;
                        legacy_occupancy_ids: string[];
                        /** Format: date-time */
                        stopped_at: string;
                    } | null;
                } | null;
                /** Format: uint64 */
                expected_incarnation: number;
                message: string;
                missing_evidence?: string[];
                reason_code: string;
                recovery_hint?: string | null;
                /** @description Content-free summary for an already authorized deletion receipt. */
                resources?: {
                    /** Format: uint64 */
                    checking: number;
                    operator_required: boolean;
                    /** Format: uint64 */
                    pending: number;
                    /** Format: uint64 */
                    removed: number;
                    /** Format: uint64 */
                    resolved_elsewhere: number;
                    /** Format: uint64 */
                    retained: number;
                } | null;
                safe_to_submit: boolean;
                unmet_conditions?: string[];
                /**
                 * @description Read-only preflight classification for explicit safe cleanup of an ephemeral
                 *      supervision-attached child identity (#5526).
                 */
                verdict: "eligible" | "existing_job" | "not_applicable" | "insufficient_evidence" | "blocked" | "stale_incarnation";
            };
        };
        /** AgentDeletionListResponse */
        AgentDeletionListResponse: {
            /**
             * @description Deletion jobs parked in `needs_attention`, newest update first.
             *      Each job carries the diagnostic six: deletion_id, agent_id, phase,
             *      attempts, failure_kind, and last_error.
             */
            deletions: {
                /** @description Cleanup scope recorded when an operator abandoned the job. */
                abandon_cleanup?: {
                    /** @description Phases that had already completed when the job stopped. */
                    completed_phases: ("fence" | "quiesce" | "ingress" | "scheduler" | "workspace" | "archive" | "index" | "home" | "finalize")[];
                    /**
                     * @description True when the private-history purge proof is current and no residue
                     *      was found at abandonment time.
                     */
                    private_history_cleared: boolean;
                    /** @description True when deletion phases or private-history/lineage artifacts remain. */
                    residual_artifacts: boolean;
                    /**
                     * Format: uint64
                     * @description Number of canonical lineage child records still attached at
                     *      abandonment time.
                     */
                    retained_lineage_children: number;
                } | null;
                agent_id: string;
                /** @description Explicit user-retained export, outside the deleted AgentHome. */
                archive_path?: string | null;
                /** Format: uint32 */
                attempts: number;
                /** @default false */
                cascade_supervised_children: boolean;
                /** Format: date-time */
                completed_at?: string | null;
                /** Format: date-time */
                created_at: string;
                deletion_id: string;
                /** Format: uint64 */
                expected_identity_revision: number;
                failure_kind?: ("terminal_invariant" | "retry_budget_exhausted") | null;
                /**
                 * @description Durable content-free audit record for an explicit control-plane force delete
                 *      (`agent_force_delete_requested`) (#5575). Retained independently of AgentHome
                 *      removal and runtime-history GC, and queryable by `deletion_id`.
                 */
                force_delete_audit?: {
                    /** @default [] */
                    cascade_descendants: {
                        agent_id: string;
                        /** Format: uint64 */
                        incarnation: number;
                    }[];
                    cascade_supervised_children: boolean;
                    /** @description Trusted control-plane principal derived strictly from control admission. */
                    control_principal: string;
                    /**
                     * @description Separately labeled declared caller provenance (`HOLON_CALLER_AGENT_ID` /
                     *      `X-Holon-Caller-Agent-Id`), never used as an authorization credential.
                     */
                    declared_caller_agent_id?: string | null;
                    deletion_id: string;
                    /**
                     * @description Content-free summary of work and resources covered by a force-delete request
                     *      (#5575). Never copies full messages, prompts, or sensitive payloads.
                     */
                    disposition_summary: {
                        /** Format: uint */
                        active_waits: number;
                        archive_enabled: boolean;
                        archive_path?: string | null;
                        /** @default [] */
                        external_root_ids: string[];
                        had_pending_wake_hint: boolean;
                        /** Format: uint */
                        open_work_items: number;
                        /** Format: uint */
                        pending_deliveries: number;
                        /** Format: uint */
                        pending_timer_wakes: number;
                        /** Format: uint */
                        pending_timers: number;
                        /** Format: uint */
                        queued_inputs: number;
                        /** Format: uint */
                        unfinished_inbound_tasks: number;
                    };
                    event_kind: string;
                    /** Format: date-time */
                    original_sleeping_until?: string | null;
                    reason: string;
                    /** Format: date-time */
                    requested_at: string;
                    target_agent_id: string;
                    /** Format: uint64 */
                    target_incarnation: number;
                } | null;
                last_error?: string | null;
                /** @default delete */
                mode: ("delete" | "cleanup_repair") | "parent_cleanup";
                /** Format: date-time */
                next_attempt_at?: string | null;
                /** @enum {string} */
                phase: "fence" | "quiesce" | "ingress" | "scheduler" | "workspace" | "archive" | "index" | "home" | "finalize";
                requested_by: string;
                /** @description Explicit operator input required to continue a stopped job. */
                required_input?: ("ownership_resolution" | "abandon_decision" | "unclassified") | null;
                /**
                 * Format: date-time
                 * @description When the residue scanner last verified the private-history purge for
                 *      a Completed job (or the pipeline itself completed it under the current
                 *      deletion flow). Completed jobs carrying this marker are skipped by the
                 *      legacy residue scan; marker-less historical Completed jobs converge by
                 *      getting the marker after one verification pass.
                 */
                residue_verified_at?: string | null;
                status: ("pending" | "running" | "retryable_failed" | "completed") | "needs_attention" | "abandoned";
                /** Format: date-time */
                updated_at: string;
                /**
                 * @description Content-free structured diagnostic attached when Workspace handoff stops on
                 *      a deterministic registration or occupancy conflict (#5574). Never embeds raw
                 *      `payload_json`.
                 */
                workspace_conflict?: {
                    conflict_type: string;
                    execution_root_id?: string | null;
                    next_step: string;
                    payload_execution_root_id?: string | null;
                } | null;
                /**
                 * @description Durable receipt for isolating one conflicting registration row as a retained
                 *      resource without rewriting the ambiguous registration or touching Git/disk
                 *      (#5574). Scoped strictly to this job, incarnation, root, and snapshot digest.
                 */
                workspace_conflict_resolution?: {
                    conflict_type: string;
                    /** Format: date-time */
                    consumed_at?: string | null;
                    /** Format: date-time */
                    decided_at: string;
                    evidence_sha256: string;
                    execution_root_id: string;
                    /** Format: uint64 */
                    incarnation: number;
                    /** Format: date-time */
                    invalidated_at?: string | null;
                    /** Format: date-time */
                    stopped_at: string;
                } | null;
                /** @description Durable receipt, not authority to skip a root on any other job or stop. */
                workspace_resume?: {
                    /** Format: date-time */
                    consumed_at?: string | null;
                    /** Format: date-time */
                    decided_at: string;
                    evidence_sha256: string;
                    execution_root_id: string;
                    /** Format: uint64 */
                    incarnation: number;
                    /** Format: date-time */
                    invalidated_at?: string | null;
                    /** Format: date-time */
                    stopped_at: string;
                } | null;
                /**
                 * @description Durable receipt for explicitly re-verifying a stopped Workspace occupancy
                 *      conflict / legacy `released_at` false-positive on the original deletion job
                 *      (#5597). Scoped strictly to this job, incarnation, stopped checkpoint, and
                 *      live evidence digest; never skips phases or resets the general retry budget.
                 */
                workspace_reverify?: {
                    /** Format: date-time */
                    consumed_at?: string | null;
                    /** Format: date-time */
                    decided_at: string;
                    evidence_sha256: string;
                    /** Format: uint64 */
                    incarnation: number;
                    /** Format: date-time */
                    invalidated_at?: string | null;
                    legacy_occupancy_ids: string[];
                    /** Format: date-time */
                    stopped_at: string;
                } | null;
            }[];
            ok: boolean;
        };
        /** AgentDeletionRecordResponse */
        AgentDeletionRecordResponse: {
            ok: boolean;
            /**
             * @description Durable deletion record view queryable by `deletion_id`, surviving AgentHome
             *      removal, runtime-history GC, and same-ID reincarnation (#5575).
             */
            record: {
                agent_id: string;
                /** Format: date-time */
                completed_at?: string | null;
                deletion_id: string;
                /**
                 * @description Durable content-free audit record for an explicit control-plane force delete
                 *      (`agent_force_delete_requested`) (#5575). Retained independently of AgentHome
                 *      removal and runtime-history GC, and queryable by `deletion_id`.
                 */
                force_delete_audit?: {
                    /** @default [] */
                    cascade_descendants: {
                        agent_id: string;
                        /** Format: uint64 */
                        incarnation: number;
                    }[];
                    cascade_supervised_children: boolean;
                    /** @description Trusted control-plane principal derived strictly from control admission. */
                    control_principal: string;
                    /**
                     * @description Separately labeled declared caller provenance (`HOLON_CALLER_AGENT_ID` /
                     *      `X-Holon-Caller-Agent-Id`), never used as an authorization credential.
                     */
                    declared_caller_agent_id?: string | null;
                    deletion_id: string;
                    /**
                     * @description Content-free summary of work and resources covered by a force-delete request
                     *      (#5575). Never copies full messages, prompts, or sensitive payloads.
                     */
                    disposition_summary: {
                        /** Format: uint */
                        active_waits: number;
                        archive_enabled: boolean;
                        archive_path?: string | null;
                        /** @default [] */
                        external_root_ids: string[];
                        had_pending_wake_hint: boolean;
                        /** Format: uint */
                        open_work_items: number;
                        /** Format: uint */
                        pending_deliveries: number;
                        /** Format: uint */
                        pending_timer_wakes: number;
                        /** Format: uint */
                        pending_timers: number;
                        /** Format: uint */
                        queued_inputs: number;
                        /** Format: uint */
                        unfinished_inbound_tasks: number;
                    };
                    event_kind: string;
                    /** Format: date-time */
                    original_sleeping_until?: string | null;
                    reason: string;
                    /** Format: date-time */
                    requested_at: string;
                    target_agent_id: string;
                    /** Format: uint64 */
                    target_incarnation: number;
                } | null;
                /** Format: uint64 */
                incarnation: number;
                job?: {
                    /** @description Cleanup scope recorded when an operator abandoned the job. */
                    abandon_cleanup?: {
                        /** @description Phases that had already completed when the job stopped. */
                        completed_phases: ("fence" | "quiesce" | "ingress" | "scheduler" | "workspace" | "archive" | "index" | "home" | "finalize")[];
                        /**
                         * @description True when the private-history purge proof is current and no residue
                         *      was found at abandonment time.
                         */
                        private_history_cleared: boolean;
                        /** @description True when deletion phases or private-history/lineage artifacts remain. */
                        residual_artifacts: boolean;
                        /**
                         * Format: uint64
                         * @description Number of canonical lineage child records still attached at
                         *      abandonment time.
                         */
                        retained_lineage_children: number;
                    } | null;
                    agent_id: string;
                    /** @description Explicit user-retained export, outside the deleted AgentHome. */
                    archive_path?: string | null;
                    /** Format: uint32 */
                    attempts: number;
                    /** @default false */
                    cascade_supervised_children: boolean;
                    /** Format: date-time */
                    completed_at?: string | null;
                    /** Format: date-time */
                    created_at: string;
                    deletion_id: string;
                    /** Format: uint64 */
                    expected_identity_revision: number;
                    failure_kind?: ("terminal_invariant" | "retry_budget_exhausted") | null;
                    /**
                     * @description Durable content-free audit record for an explicit control-plane force delete
                     *      (`agent_force_delete_requested`) (#5575). Retained independently of AgentHome
                     *      removal and runtime-history GC, and queryable by `deletion_id`.
                     */
                    force_delete_audit?: {
                        /** @default [] */
                        cascade_descendants: {
                            agent_id: string;
                            /** Format: uint64 */
                            incarnation: number;
                        }[];
                        cascade_supervised_children: boolean;
                        /** @description Trusted control-plane principal derived strictly from control admission. */
                        control_principal: string;
                        /**
                         * @description Separately labeled declared caller provenance (`HOLON_CALLER_AGENT_ID` /
                         *      `X-Holon-Caller-Agent-Id`), never used as an authorization credential.
                         */
                        declared_caller_agent_id?: string | null;
                        deletion_id: string;
                        /**
                         * @description Content-free summary of work and resources covered by a force-delete request
                         *      (#5575). Never copies full messages, prompts, or sensitive payloads.
                         */
                        disposition_summary: {
                            /** Format: uint */
                            active_waits: number;
                            archive_enabled: boolean;
                            archive_path?: string | null;
                            /** @default [] */
                            external_root_ids: string[];
                            had_pending_wake_hint: boolean;
                            /** Format: uint */
                            open_work_items: number;
                            /** Format: uint */
                            pending_deliveries: number;
                            /** Format: uint */
                            pending_timer_wakes: number;
                            /** Format: uint */
                            pending_timers: number;
                            /** Format: uint */
                            queued_inputs: number;
                            /** Format: uint */
                            unfinished_inbound_tasks: number;
                        };
                        event_kind: string;
                        /** Format: date-time */
                        original_sleeping_until?: string | null;
                        reason: string;
                        /** Format: date-time */
                        requested_at: string;
                        target_agent_id: string;
                        /** Format: uint64 */
                        target_incarnation: number;
                    } | null;
                    last_error?: string | null;
                    /** @default delete */
                    mode: ("delete" | "cleanup_repair") | "parent_cleanup";
                    /** Format: date-time */
                    next_attempt_at?: string | null;
                    /** @enum {string} */
                    phase: "fence" | "quiesce" | "ingress" | "scheduler" | "workspace" | "archive" | "index" | "home" | "finalize";
                    requested_by: string;
                    /** @description Explicit operator input required to continue a stopped job. */
                    required_input?: ("ownership_resolution" | "abandon_decision" | "unclassified") | null;
                    /**
                     * Format: date-time
                     * @description When the residue scanner last verified the private-history purge for
                     *      a Completed job (or the pipeline itself completed it under the current
                     *      deletion flow). Completed jobs carrying this marker are skipped by the
                     *      legacy residue scan; marker-less historical Completed jobs converge by
                     *      getting the marker after one verification pass.
                     */
                    residue_verified_at?: string | null;
                    status: ("pending" | "running" | "retryable_failed" | "completed") | "needs_attention" | "abandoned";
                    /** Format: date-time */
                    updated_at: string;
                    /**
                     * @description Content-free structured diagnostic attached when Workspace handoff stops on
                     *      a deterministic registration or occupancy conflict (#5574). Never embeds raw
                     *      `payload_json`.
                     */
                    workspace_conflict?: {
                        conflict_type: string;
                        execution_root_id?: string | null;
                        next_step: string;
                        payload_execution_root_id?: string | null;
                    } | null;
                    /**
                     * @description Durable receipt for isolating one conflicting registration row as a retained
                     *      resource without rewriting the ambiguous registration or touching Git/disk
                     *      (#5574). Scoped strictly to this job, incarnation, root, and snapshot digest.
                     */
                    workspace_conflict_resolution?: {
                        conflict_type: string;
                        /** Format: date-time */
                        consumed_at?: string | null;
                        /** Format: date-time */
                        decided_at: string;
                        evidence_sha256: string;
                        execution_root_id: string;
                        /** Format: uint64 */
                        incarnation: number;
                        /** Format: date-time */
                        invalidated_at?: string | null;
                        /** Format: date-time */
                        stopped_at: string;
                    } | null;
                    /** @description Durable receipt, not authority to skip a root on any other job or stop. */
                    workspace_resume?: {
                        /** Format: date-time */
                        consumed_at?: string | null;
                        /** Format: date-time */
                        decided_at: string;
                        evidence_sha256: string;
                        execution_root_id: string;
                        /** Format: uint64 */
                        incarnation: number;
                        /** Format: date-time */
                        invalidated_at?: string | null;
                        /** Format: date-time */
                        stopped_at: string;
                    } | null;
                    /**
                     * @description Durable receipt for explicitly re-verifying a stopped Workspace occupancy
                     *      conflict / legacy `released_at` false-positive on the original deletion job
                     *      (#5597). Scoped strictly to this job, incarnation, stopped checkpoint, and
                     *      live evidence digest; never skips phases or resets the general retry budget.
                     */
                    workspace_reverify?: {
                        /** Format: date-time */
                        consumed_at?: string | null;
                        /** Format: date-time */
                        decided_at: string;
                        evidence_sha256: string;
                        /** Format: uint64 */
                        incarnation: number;
                        /** Format: date-time */
                        invalidated_at?: string | null;
                        legacy_occupancy_ids: string[];
                        /** Format: date-time */
                        stopped_at: string;
                    } | null;
                } | null;
                /** @enum {string} */
                phase: "fence" | "quiesce" | "ingress" | "scheduler" | "workspace" | "archive" | "index" | "home" | "finalize";
                /** @default [] */
                recovery_decisions: {
                    /** Format: date-time */
                    decided_at: string;
                    decision: string;
                    execution_root_id?: string | null;
                    operator: string;
                }[];
                /** @description Content-free summary for an already authorized deletion receipt. */
                resources?: {
                    /** Format: uint64 */
                    checking: number;
                    operator_required: boolean;
                    /** Format: uint64 */
                    pending: number;
                    /** Format: uint64 */
                    removed: number;
                    /** Format: uint64 */
                    resolved_elsewhere: number;
                    /** Format: uint64 */
                    retained: number;
                } | null;
                status: ("pending" | "running" | "retryable_failed" | "completed") | "needs_attention" | "abandoned";
            };
        };
        /** AgentDeletionResolveResponse */
        AgentDeletionResolveResponse: {
            /** @description Cleanup scope reported when an operator abandons a stopped deletion. */
            cleanup: {
                /** @description Phases that had already completed when the job stopped. */
                completed_phases: ("fence" | "quiesce" | "ingress" | "scheduler" | "workspace" | "archive" | "index" | "home" | "finalize")[];
                /**
                 * @description True when the private-history purge proof is current and no residue
                 *      was found at abandonment time.
                 */
                private_history_cleared: boolean;
                /** @description True when deletion phases or private-history/lineage artifacts remain. */
                residual_artifacts: boolean;
                /**
                 * Format: uint64
                 * @description Number of canonical lineage child records still attached at
                 *      abandonment time.
                 */
                retained_lineage_children: number;
            };
            identity: {
                agent_id: string;
                /**
                 * @description True for an active Agent. The rename endpoint still checks control authorization.
                 * @default false
                 */
                can_rename: boolean;
                delegated_from_task_id?: string | null;
                /**
                 * Format: uint64
                 * @description Monotonic incarnation counter; 1 for the original identity and +1
                 *      for every explicit recreation of the same agent id after a fully
                 *      completed deletion.
                 * @default 1
                 */
                incarnation: number;
                is_default_agent: boolean;
                lineage_parent_agent_id?: string | null;
                name?: string | null;
                parent_agent_id?: string | null;
                /** @enum {string} */
                status: "active" | "deleting" | "deleted";
            };
            job: {
                /** @description Cleanup scope recorded when an operator abandoned the job. */
                abandon_cleanup?: {
                    /** @description Phases that had already completed when the job stopped. */
                    completed_phases: ("fence" | "quiesce" | "ingress" | "scheduler" | "workspace" | "archive" | "index" | "home" | "finalize")[];
                    /**
                     * @description True when the private-history purge proof is current and no residue
                     *      was found at abandonment time.
                     */
                    private_history_cleared: boolean;
                    /** @description True when deletion phases or private-history/lineage artifacts remain. */
                    residual_artifacts: boolean;
                    /**
                     * Format: uint64
                     * @description Number of canonical lineage child records still attached at
                     *      abandonment time.
                     */
                    retained_lineage_children: number;
                } | null;
                agent_id: string;
                /** @description Explicit user-retained export, outside the deleted AgentHome. */
                archive_path?: string | null;
                /** Format: uint32 */
                attempts: number;
                /** @default false */
                cascade_supervised_children: boolean;
                /** Format: date-time */
                completed_at?: string | null;
                /** Format: date-time */
                created_at: string;
                deletion_id: string;
                /** Format: uint64 */
                expected_identity_revision: number;
                failure_kind?: ("terminal_invariant" | "retry_budget_exhausted") | null;
                /**
                 * @description Durable content-free audit record for an explicit control-plane force delete
                 *      (`agent_force_delete_requested`) (#5575). Retained independently of AgentHome
                 *      removal and runtime-history GC, and queryable by `deletion_id`.
                 */
                force_delete_audit?: {
                    /** @default [] */
                    cascade_descendants: {
                        agent_id: string;
                        /** Format: uint64 */
                        incarnation: number;
                    }[];
                    cascade_supervised_children: boolean;
                    /** @description Trusted control-plane principal derived strictly from control admission. */
                    control_principal: string;
                    /**
                     * @description Separately labeled declared caller provenance (`HOLON_CALLER_AGENT_ID` /
                     *      `X-Holon-Caller-Agent-Id`), never used as an authorization credential.
                     */
                    declared_caller_agent_id?: string | null;
                    deletion_id: string;
                    /**
                     * @description Content-free summary of work and resources covered by a force-delete request
                     *      (#5575). Never copies full messages, prompts, or sensitive payloads.
                     */
                    disposition_summary: {
                        /** Format: uint */
                        active_waits: number;
                        archive_enabled: boolean;
                        archive_path?: string | null;
                        /** @default [] */
                        external_root_ids: string[];
                        had_pending_wake_hint: boolean;
                        /** Format: uint */
                        open_work_items: number;
                        /** Format: uint */
                        pending_deliveries: number;
                        /** Format: uint */
                        pending_timer_wakes: number;
                        /** Format: uint */
                        pending_timers: number;
                        /** Format: uint */
                        queued_inputs: number;
                        /** Format: uint */
                        unfinished_inbound_tasks: number;
                    };
                    event_kind: string;
                    /** Format: date-time */
                    original_sleeping_until?: string | null;
                    reason: string;
                    /** Format: date-time */
                    requested_at: string;
                    target_agent_id: string;
                    /** Format: uint64 */
                    target_incarnation: number;
                } | null;
                last_error?: string | null;
                /** @default delete */
                mode: ("delete" | "cleanup_repair") | "parent_cleanup";
                /** Format: date-time */
                next_attempt_at?: string | null;
                /** @enum {string} */
                phase: "fence" | "quiesce" | "ingress" | "scheduler" | "workspace" | "archive" | "index" | "home" | "finalize";
                requested_by: string;
                /** @description Explicit operator input required to continue a stopped job. */
                required_input?: ("ownership_resolution" | "abandon_decision" | "unclassified") | null;
                /**
                 * Format: date-time
                 * @description When the residue scanner last verified the private-history purge for
                 *      a Completed job (or the pipeline itself completed it under the current
                 *      deletion flow). Completed jobs carrying this marker are skipped by the
                 *      legacy residue scan; marker-less historical Completed jobs converge by
                 *      getting the marker after one verification pass.
                 */
                residue_verified_at?: string | null;
                status: ("pending" | "running" | "retryable_failed" | "completed") | "needs_attention" | "abandoned";
                /** Format: date-time */
                updated_at: string;
                /**
                 * @description Content-free structured diagnostic attached when Workspace handoff stops on
                 *      a deterministic registration or occupancy conflict (#5574). Never embeds raw
                 *      `payload_json`.
                 */
                workspace_conflict?: {
                    conflict_type: string;
                    execution_root_id?: string | null;
                    next_step: string;
                    payload_execution_root_id?: string | null;
                } | null;
                /**
                 * @description Durable receipt for isolating one conflicting registration row as a retained
                 *      resource without rewriting the ambiguous registration or touching Git/disk
                 *      (#5574). Scoped strictly to this job, incarnation, root, and snapshot digest.
                 */
                workspace_conflict_resolution?: {
                    conflict_type: string;
                    /** Format: date-time */
                    consumed_at?: string | null;
                    /** Format: date-time */
                    decided_at: string;
                    evidence_sha256: string;
                    execution_root_id: string;
                    /** Format: uint64 */
                    incarnation: number;
                    /** Format: date-time */
                    invalidated_at?: string | null;
                    /** Format: date-time */
                    stopped_at: string;
                } | null;
                /** @description Durable receipt, not authority to skip a root on any other job or stop. */
                workspace_resume?: {
                    /** Format: date-time */
                    consumed_at?: string | null;
                    /** Format: date-time */
                    decided_at: string;
                    evidence_sha256: string;
                    execution_root_id: string;
                    /** Format: uint64 */
                    incarnation: number;
                    /** Format: date-time */
                    invalidated_at?: string | null;
                    /** Format: date-time */
                    stopped_at: string;
                } | null;
                /**
                 * @description Durable receipt for explicitly re-verifying a stopped Workspace occupancy
                 *      conflict / legacy `released_at` false-positive on the original deletion job
                 *      (#5597). Scoped strictly to this job, incarnation, stopped checkpoint, and
                 *      live evidence digest; never skips phases or resets the general retry budget.
                 */
                workspace_reverify?: {
                    /** Format: date-time */
                    consumed_at?: string | null;
                    /** Format: date-time */
                    decided_at: string;
                    evidence_sha256: string;
                    /** Format: uint64 */
                    incarnation: number;
                    /** Format: date-time */
                    invalidated_at?: string | null;
                    legacy_occupancy_ids: string[];
                    /** Format: date-time */
                    stopped_at: string;
                } | null;
            };
            ok: boolean;
        };
        /** AgentDeletionResponse */
        AgentDeletionResponse: {
            /**
             * @description Advisory declared-caller mismatch warning from the safe cleanup
             *      admission (#4770 rule 1). Never affects the authorization outcome.
             */
            caller_supervision_warning?: string | null;
            created: boolean;
            identity: {
                agent_id: string;
                /**
                 * @description True for an active Agent. The rename endpoint still checks control authorization.
                 * @default false
                 */
                can_rename: boolean;
                delegated_from_task_id?: string | null;
                /**
                 * Format: uint64
                 * @description Monotonic incarnation counter; 1 for the original identity and +1
                 *      for every explicit recreation of the same agent id after a fully
                 *      completed deletion.
                 * @default 1
                 */
                incarnation: number;
                is_default_agent: boolean;
                lineage_parent_agent_id?: string | null;
                name?: string | null;
                parent_agent_id?: string | null;
                /** @enum {string} */
                status: "active" | "deleting" | "deleted";
            };
            job: {
                /** @description Cleanup scope recorded when an operator abandoned the job. */
                abandon_cleanup?: {
                    /** @description Phases that had already completed when the job stopped. */
                    completed_phases: ("fence" | "quiesce" | "ingress" | "scheduler" | "workspace" | "archive" | "index" | "home" | "finalize")[];
                    /**
                     * @description True when the private-history purge proof is current and no residue
                     *      was found at abandonment time.
                     */
                    private_history_cleared: boolean;
                    /** @description True when deletion phases or private-history/lineage artifacts remain. */
                    residual_artifacts: boolean;
                    /**
                     * Format: uint64
                     * @description Number of canonical lineage child records still attached at
                     *      abandonment time.
                     */
                    retained_lineage_children: number;
                } | null;
                agent_id: string;
                /** @description Explicit user-retained export, outside the deleted AgentHome. */
                archive_path?: string | null;
                /** Format: uint32 */
                attempts: number;
                /** @default false */
                cascade_supervised_children: boolean;
                /** Format: date-time */
                completed_at?: string | null;
                /** Format: date-time */
                created_at: string;
                deletion_id: string;
                /** Format: uint64 */
                expected_identity_revision: number;
                failure_kind?: ("terminal_invariant" | "retry_budget_exhausted") | null;
                /**
                 * @description Durable content-free audit record for an explicit control-plane force delete
                 *      (`agent_force_delete_requested`) (#5575). Retained independently of AgentHome
                 *      removal and runtime-history GC, and queryable by `deletion_id`.
                 */
                force_delete_audit?: {
                    /** @default [] */
                    cascade_descendants: {
                        agent_id: string;
                        /** Format: uint64 */
                        incarnation: number;
                    }[];
                    cascade_supervised_children: boolean;
                    /** @description Trusted control-plane principal derived strictly from control admission. */
                    control_principal: string;
                    /**
                     * @description Separately labeled declared caller provenance (`HOLON_CALLER_AGENT_ID` /
                     *      `X-Holon-Caller-Agent-Id`), never used as an authorization credential.
                     */
                    declared_caller_agent_id?: string | null;
                    deletion_id: string;
                    /**
                     * @description Content-free summary of work and resources covered by a force-delete request
                     *      (#5575). Never copies full messages, prompts, or sensitive payloads.
                     */
                    disposition_summary: {
                        /** Format: uint */
                        active_waits: number;
                        archive_enabled: boolean;
                        archive_path?: string | null;
                        /** @default [] */
                        external_root_ids: string[];
                        had_pending_wake_hint: boolean;
                        /** Format: uint */
                        open_work_items: number;
                        /** Format: uint */
                        pending_deliveries: number;
                        /** Format: uint */
                        pending_timer_wakes: number;
                        /** Format: uint */
                        pending_timers: number;
                        /** Format: uint */
                        queued_inputs: number;
                        /** Format: uint */
                        unfinished_inbound_tasks: number;
                    };
                    event_kind: string;
                    /** Format: date-time */
                    original_sleeping_until?: string | null;
                    reason: string;
                    /** Format: date-time */
                    requested_at: string;
                    target_agent_id: string;
                    /** Format: uint64 */
                    target_incarnation: number;
                } | null;
                last_error?: string | null;
                /** @default delete */
                mode: ("delete" | "cleanup_repair") | "parent_cleanup";
                /** Format: date-time */
                next_attempt_at?: string | null;
                /** @enum {string} */
                phase: "fence" | "quiesce" | "ingress" | "scheduler" | "workspace" | "archive" | "index" | "home" | "finalize";
                requested_by: string;
                /** @description Explicit operator input required to continue a stopped job. */
                required_input?: ("ownership_resolution" | "abandon_decision" | "unclassified") | null;
                /**
                 * Format: date-time
                 * @description When the residue scanner last verified the private-history purge for
                 *      a Completed job (or the pipeline itself completed it under the current
                 *      deletion flow). Completed jobs carrying this marker are skipped by the
                 *      legacy residue scan; marker-less historical Completed jobs converge by
                 *      getting the marker after one verification pass.
                 */
                residue_verified_at?: string | null;
                status: ("pending" | "running" | "retryable_failed" | "completed") | "needs_attention" | "abandoned";
                /** Format: date-time */
                updated_at: string;
                /**
                 * @description Content-free structured diagnostic attached when Workspace handoff stops on
                 *      a deterministic registration or occupancy conflict (#5574). Never embeds raw
                 *      `payload_json`.
                 */
                workspace_conflict?: {
                    conflict_type: string;
                    execution_root_id?: string | null;
                    next_step: string;
                    payload_execution_root_id?: string | null;
                } | null;
                /**
                 * @description Durable receipt for isolating one conflicting registration row as a retained
                 *      resource without rewriting the ambiguous registration or touching Git/disk
                 *      (#5574). Scoped strictly to this job, incarnation, root, and snapshot digest.
                 */
                workspace_conflict_resolution?: {
                    conflict_type: string;
                    /** Format: date-time */
                    consumed_at?: string | null;
                    /** Format: date-time */
                    decided_at: string;
                    evidence_sha256: string;
                    execution_root_id: string;
                    /** Format: uint64 */
                    incarnation: number;
                    /** Format: date-time */
                    invalidated_at?: string | null;
                    /** Format: date-time */
                    stopped_at: string;
                } | null;
                /** @description Durable receipt, not authority to skip a root on any other job or stop. */
                workspace_resume?: {
                    /** Format: date-time */
                    consumed_at?: string | null;
                    /** Format: date-time */
                    decided_at: string;
                    evidence_sha256: string;
                    execution_root_id: string;
                    /** Format: uint64 */
                    incarnation: number;
                    /** Format: date-time */
                    invalidated_at?: string | null;
                    /** Format: date-time */
                    stopped_at: string;
                } | null;
                /**
                 * @description Durable receipt for explicitly re-verifying a stopped Workspace occupancy
                 *      conflict / legacy `released_at` false-positive on the original deletion job
                 *      (#5597). Scoped strictly to this job, incarnation, stopped checkpoint, and
                 *      live evidence digest; never skips phases or resets the general retry budget.
                 */
                workspace_reverify?: {
                    /** Format: date-time */
                    consumed_at?: string | null;
                    /** Format: date-time */
                    decided_at: string;
                    evidence_sha256: string;
                    /** Format: uint64 */
                    incarnation: number;
                    /** Format: date-time */
                    invalidated_at?: string | null;
                    legacy_occupancy_ids: string[];
                    /** Format: date-time */
                    stopped_at: string;
                } | null;
            };
            ok: boolean;
            /** @description Content-free summary for an already authorized deletion receipt. */
            resources?: {
                /** Format: uint64 */
                checking: number;
                operator_required: boolean;
                /** Format: uint64 */
                pending: number;
                /** Format: uint64 */
                removed: number;
                /** Format: uint64 */
                resolved_elsewhere: number;
                /** Format: uint64 */
                retained: number;
            } | null;
        };
        /** AgentDeletionStatusResponse */
        AgentDeletionStatusResponse: {
            identity: {
                agent_id: string;
                /**
                 * @description True for an active Agent. The rename endpoint still checks control authorization.
                 * @default false
                 */
                can_rename: boolean;
                delegated_from_task_id?: string | null;
                /**
                 * Format: uint64
                 * @description Monotonic incarnation counter; 1 for the original identity and +1
                 *      for every explicit recreation of the same agent id after a fully
                 *      completed deletion.
                 * @default 1
                 */
                incarnation: number;
                is_default_agent: boolean;
                lineage_parent_agent_id?: string | null;
                name?: string | null;
                parent_agent_id?: string | null;
                /** @enum {string} */
                status: "active" | "deleting" | "deleted";
            };
            job?: {
                /** @description Cleanup scope recorded when an operator abandoned the job. */
                abandon_cleanup?: {
                    /** @description Phases that had already completed when the job stopped. */
                    completed_phases: ("fence" | "quiesce" | "ingress" | "scheduler" | "workspace" | "archive" | "index" | "home" | "finalize")[];
                    /**
                     * @description True when the private-history purge proof is current and no residue
                     *      was found at abandonment time.
                     */
                    private_history_cleared: boolean;
                    /** @description True when deletion phases or private-history/lineage artifacts remain. */
                    residual_artifacts: boolean;
                    /**
                     * Format: uint64
                     * @description Number of canonical lineage child records still attached at
                     *      abandonment time.
                     */
                    retained_lineage_children: number;
                } | null;
                agent_id: string;
                /** @description Explicit user-retained export, outside the deleted AgentHome. */
                archive_path?: string | null;
                /** Format: uint32 */
                attempts: number;
                /** @default false */
                cascade_supervised_children: boolean;
                /** Format: date-time */
                completed_at?: string | null;
                /** Format: date-time */
                created_at: string;
                deletion_id: string;
                /** Format: uint64 */
                expected_identity_revision: number;
                failure_kind?: ("terminal_invariant" | "retry_budget_exhausted") | null;
                /**
                 * @description Durable content-free audit record for an explicit control-plane force delete
                 *      (`agent_force_delete_requested`) (#5575). Retained independently of AgentHome
                 *      removal and runtime-history GC, and queryable by `deletion_id`.
                 */
                force_delete_audit?: {
                    /** @default [] */
                    cascade_descendants: {
                        agent_id: string;
                        /** Format: uint64 */
                        incarnation: number;
                    }[];
                    cascade_supervised_children: boolean;
                    /** @description Trusted control-plane principal derived strictly from control admission. */
                    control_principal: string;
                    /**
                     * @description Separately labeled declared caller provenance (`HOLON_CALLER_AGENT_ID` /
                     *      `X-Holon-Caller-Agent-Id`), never used as an authorization credential.
                     */
                    declared_caller_agent_id?: string | null;
                    deletion_id: string;
                    /**
                     * @description Content-free summary of work and resources covered by a force-delete request
                     *      (#5575). Never copies full messages, prompts, or sensitive payloads.
                     */
                    disposition_summary: {
                        /** Format: uint */
                        active_waits: number;
                        archive_enabled: boolean;
                        archive_path?: string | null;
                        /** @default [] */
                        external_root_ids: string[];
                        had_pending_wake_hint: boolean;
                        /** Format: uint */
                        open_work_items: number;
                        /** Format: uint */
                        pending_deliveries: number;
                        /** Format: uint */
                        pending_timer_wakes: number;
                        /** Format: uint */
                        pending_timers: number;
                        /** Format: uint */
                        queued_inputs: number;
                        /** Format: uint */
                        unfinished_inbound_tasks: number;
                    };
                    event_kind: string;
                    /** Format: date-time */
                    original_sleeping_until?: string | null;
                    reason: string;
                    /** Format: date-time */
                    requested_at: string;
                    target_agent_id: string;
                    /** Format: uint64 */
                    target_incarnation: number;
                } | null;
                last_error?: string | null;
                /** @default delete */
                mode: ("delete" | "cleanup_repair") | "parent_cleanup";
                /** Format: date-time */
                next_attempt_at?: string | null;
                /** @enum {string} */
                phase: "fence" | "quiesce" | "ingress" | "scheduler" | "workspace" | "archive" | "index" | "home" | "finalize";
                requested_by: string;
                /** @description Explicit operator input required to continue a stopped job. */
                required_input?: ("ownership_resolution" | "abandon_decision" | "unclassified") | null;
                /**
                 * Format: date-time
                 * @description When the residue scanner last verified the private-history purge for
                 *      a Completed job (or the pipeline itself completed it under the current
                 *      deletion flow). Completed jobs carrying this marker are skipped by the
                 *      legacy residue scan; marker-less historical Completed jobs converge by
                 *      getting the marker after one verification pass.
                 */
                residue_verified_at?: string | null;
                status: ("pending" | "running" | "retryable_failed" | "completed") | "needs_attention" | "abandoned";
                /** Format: date-time */
                updated_at: string;
                /**
                 * @description Content-free structured diagnostic attached when Workspace handoff stops on
                 *      a deterministic registration or occupancy conflict (#5574). Never embeds raw
                 *      `payload_json`.
                 */
                workspace_conflict?: {
                    conflict_type: string;
                    execution_root_id?: string | null;
                    next_step: string;
                    payload_execution_root_id?: string | null;
                } | null;
                /**
                 * @description Durable receipt for isolating one conflicting registration row as a retained
                 *      resource without rewriting the ambiguous registration or touching Git/disk
                 *      (#5574). Scoped strictly to this job, incarnation, root, and snapshot digest.
                 */
                workspace_conflict_resolution?: {
                    conflict_type: string;
                    /** Format: date-time */
                    consumed_at?: string | null;
                    /** Format: date-time */
                    decided_at: string;
                    evidence_sha256: string;
                    execution_root_id: string;
                    /** Format: uint64 */
                    incarnation: number;
                    /** Format: date-time */
                    invalidated_at?: string | null;
                    /** Format: date-time */
                    stopped_at: string;
                } | null;
                /** @description Durable receipt, not authority to skip a root on any other job or stop. */
                workspace_resume?: {
                    /** Format: date-time */
                    consumed_at?: string | null;
                    /** Format: date-time */
                    decided_at: string;
                    evidence_sha256: string;
                    execution_root_id: string;
                    /** Format: uint64 */
                    incarnation: number;
                    /** Format: date-time */
                    invalidated_at?: string | null;
                    /** Format: date-time */
                    stopped_at: string;
                } | null;
                /**
                 * @description Durable receipt for explicitly re-verifying a stopped Workspace occupancy
                 *      conflict / legacy `released_at` false-positive on the original deletion job
                 *      (#5597). Scoped strictly to this job, incarnation, stopped checkpoint, and
                 *      live evidence digest; never skips phases or resets the general retry budget.
                 */
                workspace_reverify?: {
                    /** Format: date-time */
                    consumed_at?: string | null;
                    /** Format: date-time */
                    decided_at: string;
                    evidence_sha256: string;
                    /** Format: uint64 */
                    incarnation: number;
                    /** Format: date-time */
                    invalidated_at?: string | null;
                    legacy_occupancy_ids: string[];
                    /** Format: date-time */
                    stopped_at: string;
                } | null;
            } | null;
            /** @description Content-free summary for an already authorized deletion receipt. */
            resources?: {
                /** Format: uint64 */
                checking: number;
                operator_required: boolean;
                /** Format: uint64 */
                pending: number;
                /** Format: uint64 */
                removed: number;
                /** Format: uint64 */
                resolved_elsewhere: number;
                /** Format: uint64 */
                retained: number;
            } | null;
        };
        /** AgentDetail */
        AgentDetail: {
            bootstrap?: {
                initial_message: {
                    /**
                     * Format: uint32
                     * @default 0
                     */
                    attempts: number;
                    last_error?: string | null;
                    /** @enum {string} */
                    status: "pending" | "succeeded" | "failed";
                    /** Format: date-time */
                    updated_at: string;
                };
                model: {
                    /**
                     * Format: uint32
                     * @default 0
                     */
                    attempts: number;
                    last_error?: string | null;
                    /** @enum {string} */
                    status: "pending" | "succeeded" | "failed";
                    /** Format: date-time */
                    updated_at: string;
                };
                runtime: {
                    /**
                     * Format: uint32
                     * @default 0
                     */
                    attempts: number;
                    last_error?: string | null;
                    /** @enum {string} */
                    status: "pending" | "succeeded" | "failed";
                    /** Format: date-time */
                    updated_at: string;
                };
                /** @enum {string} */
                status: "ready" | "degraded";
                template: {
                    /**
                     * Format: uint32
                     * @default 0
                     */
                    attempts: number;
                    last_error?: string | null;
                    /** @enum {string} */
                    status: "pending" | "succeeded" | "failed";
                    /** Format: date-time */
                    updated_at: string;
                };
                workspace: {
                    /**
                     * Format: uint32
                     * @default 0
                     */
                    attempts: number;
                    last_error?: string | null;
                    /** @enum {string} */
                    status: "pending" | "succeeded" | "failed";
                    /** Format: date-time */
                    updated_at: string;
                };
            } | null;
            canonical_relations: {
                agent_id: string;
                capability_policy?: {
                    agent_id: string;
                    /** Format: date-time */
                    created_at: string;
                    /** Format: uint64 */
                    revision: number;
                    rules: {
                        /** @enum {string} */
                        effect: "allow" | "deny";
                        /** @enum {string} */
                        family: "core_agent" | "local_environment" | "web" | "agent_creation" | "authority_expanding" | "external_trigger";
                    }[];
                } | null;
                durability?: {
                    agent_id: string;
                    /** Format: date-time */
                    created_at: string;
                    /** @enum {string} */
                    durability: "persistent" | "ephemeral";
                    /** Format: uint64 */
                    revision: number;
                } | null;
                /** @enum {string} */
                identity_lifecycle: "active" | "deleting" | "deleted";
                issues?: {
                    /** @enum {string} */
                    axis: "lineage" | "supervision" | "durability" | "lifecycle_attachment" | "capability_policy" | "message_policy";
                    detail: string;
                    /** @enum {string} */
                    resolution: "resolved" | "ambiguous" | "contradictory" | "missing_evidence";
                }[];
                lifecycle_attachment?: {
                    agent_id: string;
                    /** @enum {string} */
                    attachment: "independent" | "supervision_attached";
                    /** Format: date-time */
                    created_at: string;
                    /** Format: uint64 */
                    revision: number;
                } | null;
                /** @enum {string} */
                lifecycle_fence: "open" | "deletion_fenced" | "tombstoned";
                lineage?: {
                    child_agent_id: string;
                    /** Format: date-time */
                    created_at: string;
                    /** @enum {string} */
                    creation_cause: "legacy_spawn" | "create_agent" | "migration";
                    parent_agent_id: string;
                    /** Format: uint64 */
                    revision: number;
                } | null;
                message_policy?: {
                    agent_id: string;
                    /** Format: date-time */
                    created_at: string;
                    /** @enum {string} */
                    default_effect: "allow" | "deny";
                    /** Format: uint64 */
                    revision: number;
                    rules: {
                        /** @enum {string} */
                        effect: "allow" | "deny";
                        principal_id?: string | null;
                        /** @enum {string} */
                        principal_kind: "operator" | "supervising_parent" | "peer_agent" | "external_ingress" | "runtime_capability";
                        route?: string | null;
                    }[];
                } | null;
                /** @enum {string} */
                resolution: "resolved" | "ambiguous" | "contradictory" | "missing_evidence";
                sources: {
                    /** @enum {string|null} */
                    capability_policy?: "canonical" | "legacy" | null;
                    /** @enum {string|null} */
                    durability?: "canonical" | "legacy" | null;
                    /** @enum {string|null} */
                    lifecycle_attachment?: "canonical" | "legacy" | null;
                    /** @enum {string|null} */
                    lineage?: "canonical" | "legacy" | null;
                    /** @enum {string|null} */
                    message_policy?: "canonical" | "legacy" | null;
                    /** @enum {string|null} */
                    supervision?: "canonical" | "legacy" | null;
                };
                supervision?: {
                    child_agent_id: string;
                    /** Format: uint64 */
                    child_incarnation?: number | null;
                    /** @enum {string|null} */
                    close_reason?: "deleted" | "promoted" | null;
                    /** Format: date-time */
                    closed_at?: string | null;
                    /** Format: date-time */
                    created_at: string;
                    delegated_from_task_id?: string | null;
                    delegated_from_work_item_id?: string | null;
                    /** Format: uint64 */
                    revision: number;
                    /** @enum {string} */
                    state: "active" | "cleanup_required" | "closed";
                    supervision_id: string;
                    supervisor_agent_id: string;
                    /** Format: uint64 */
                    supervisor_incarnation?: number | null;
                    /** Format: date-time */
                    updated_at: string;
                } | null;
            };
            /** Format: date-time */
            created_at: string;
            deletion?: {
                /** @description Cleanup scope recorded when an operator abandoned the job. */
                abandon_cleanup?: {
                    /** @description Phases that had already completed when the job stopped. */
                    completed_phases: ("fence" | "quiesce" | "ingress" | "scheduler" | "workspace" | "archive" | "index" | "home" | "finalize")[];
                    /**
                     * @description True when the private-history purge proof is current and no residue
                     *      was found at abandonment time.
                     */
                    private_history_cleared: boolean;
                    /** @description True when deletion phases or private-history/lineage artifacts remain. */
                    residual_artifacts: boolean;
                    /**
                     * Format: uint64
                     * @description Number of canonical lineage child records still attached at
                     *      abandonment time.
                     */
                    retained_lineage_children: number;
                } | null;
                agent_id: string;
                /** @description Explicit user-retained export, outside the deleted AgentHome. */
                archive_path?: string | null;
                /** Format: uint32 */
                attempts: number;
                /** @default false */
                cascade_supervised_children: boolean;
                /** Format: date-time */
                completed_at?: string | null;
                /** Format: date-time */
                created_at: string;
                deletion_id: string;
                /** Format: uint64 */
                expected_identity_revision: number;
                failure_kind?: ("terminal_invariant" | "retry_budget_exhausted") | null;
                /**
                 * @description Durable content-free audit record for an explicit control-plane force delete
                 *      (`agent_force_delete_requested`) (#5575). Retained independently of AgentHome
                 *      removal and runtime-history GC, and queryable by `deletion_id`.
                 */
                force_delete_audit?: {
                    /** @default [] */
                    cascade_descendants: {
                        agent_id: string;
                        /** Format: uint64 */
                        incarnation: number;
                    }[];
                    cascade_supervised_children: boolean;
                    /** @description Trusted control-plane principal derived strictly from control admission. */
                    control_principal: string;
                    /**
                     * @description Separately labeled declared caller provenance (`HOLON_CALLER_AGENT_ID` /
                     *      `X-Holon-Caller-Agent-Id`), never used as an authorization credential.
                     */
                    declared_caller_agent_id?: string | null;
                    deletion_id: string;
                    /**
                     * @description Content-free summary of work and resources covered by a force-delete request
                     *      (#5575). Never copies full messages, prompts, or sensitive payloads.
                     */
                    disposition_summary: {
                        /** Format: uint */
                        active_waits: number;
                        archive_enabled: boolean;
                        archive_path?: string | null;
                        /** @default [] */
                        external_root_ids: string[];
                        had_pending_wake_hint: boolean;
                        /** Format: uint */
                        open_work_items: number;
                        /** Format: uint */
                        pending_deliveries: number;
                        /** Format: uint */
                        pending_timer_wakes: number;
                        /** Format: uint */
                        pending_timers: number;
                        /** Format: uint */
                        queued_inputs: number;
                        /** Format: uint */
                        unfinished_inbound_tasks: number;
                    };
                    event_kind: string;
                    /** Format: date-time */
                    original_sleeping_until?: string | null;
                    reason: string;
                    /** Format: date-time */
                    requested_at: string;
                    target_agent_id: string;
                    /** Format: uint64 */
                    target_incarnation: number;
                } | null;
                last_error?: string | null;
                /** @default delete */
                mode: ("delete" | "cleanup_repair") | "parent_cleanup";
                /** Format: date-time */
                next_attempt_at?: string | null;
                /** @enum {string} */
                phase: "fence" | "quiesce" | "ingress" | "scheduler" | "workspace" | "archive" | "index" | "home" | "finalize";
                requested_by: string;
                /** @description Explicit operator input required to continue a stopped job. */
                required_input?: ("ownership_resolution" | "abandon_decision" | "unclassified") | null;
                /**
                 * Format: date-time
                 * @description When the residue scanner last verified the private-history purge for
                 *      a Completed job (or the pipeline itself completed it under the current
                 *      deletion flow). Completed jobs carrying this marker are skipped by the
                 *      legacy residue scan; marker-less historical Completed jobs converge by
                 *      getting the marker after one verification pass.
                 */
                residue_verified_at?: string | null;
                status: ("pending" | "running" | "retryable_failed" | "completed") | "needs_attention" | "abandoned";
                /** Format: date-time */
                updated_at: string;
                /**
                 * @description Content-free structured diagnostic attached when Workspace handoff stops on
                 *      a deterministic registration or occupancy conflict (#5574). Never embeds raw
                 *      `payload_json`.
                 */
                workspace_conflict?: {
                    conflict_type: string;
                    execution_root_id?: string | null;
                    next_step: string;
                    payload_execution_root_id?: string | null;
                } | null;
                /**
                 * @description Durable receipt for isolating one conflicting registration row as a retained
                 *      resource without rewriting the ambiguous registration or touching Git/disk
                 *      (#5574). Scoped strictly to this job, incarnation, root, and snapshot digest.
                 */
                workspace_conflict_resolution?: {
                    conflict_type: string;
                    /** Format: date-time */
                    consumed_at?: string | null;
                    /** Format: date-time */
                    decided_at: string;
                    evidence_sha256: string;
                    execution_root_id: string;
                    /** Format: uint64 */
                    incarnation: number;
                    /** Format: date-time */
                    invalidated_at?: string | null;
                    /** Format: date-time */
                    stopped_at: string;
                } | null;
                /** @description Durable receipt, not authority to skip a root on any other job or stop. */
                workspace_resume?: {
                    /** Format: date-time */
                    consumed_at?: string | null;
                    /** Format: date-time */
                    decided_at: string;
                    evidence_sha256: string;
                    execution_root_id: string;
                    /** Format: uint64 */
                    incarnation: number;
                    /** Format: date-time */
                    invalidated_at?: string | null;
                    /** Format: date-time */
                    stopped_at: string;
                } | null;
                /**
                 * @description Durable receipt for explicitly re-verifying a stopped Workspace occupancy
                 *      conflict / legacy `released_at` false-positive on the original deletion job
                 *      (#5597). Scoped strictly to this job, incarnation, stopped checkpoint, and
                 *      live evidence digest; never skips phases or resets the general retry budget.
                 */
                workspace_reverify?: {
                    /** Format: date-time */
                    consumed_at?: string | null;
                    /** Format: date-time */
                    decided_at: string;
                    evidence_sha256: string;
                    /** Format: uint64 */
                    incarnation: number;
                    /** Format: date-time */
                    invalidated_at?: string | null;
                    legacy_occupancy_ids: string[];
                    /** Format: date-time */
                    stopped_at: string;
                } | null;
            } | null;
            display_name: string;
            /**
             * @description Configuration-level execution driver. `None` (or omitted) keeps the
             *      native-driver interpretation for older payloads.
             */
            execution_driver?: {
                /** @description ACP harness profile name; falls back to the runtime default profile. */
                harness_profile?: string | null;
                /**
                 * @description Which execution engine owns an agent's inner turn loop.
                 *
                 *      `native` keeps Holon's own provider turn. `acp` hands the inner loop to an
                 *      external ACP harness process that the runtime supervises.
                 * @default native
                 * @enum {string}
                 */
                kind: "native" | "acp";
                /** @description Role text delivered through the negotiated persona channel. */
                role?: string | null;
            } | null;
            identity: {
                agent_id: string;
                /**
                 * @description True for an active Agent. The rename endpoint still checks control authorization.
                 * @default false
                 */
                can_rename: boolean;
                delegated_from_task_id?: string | null;
                /**
                 * Format: uint64
                 * @description Monotonic incarnation counter; 1 for the original identity and +1
                 *      for every explicit recreation of the same agent id after a fully
                 *      completed deletion.
                 * @default 1
                 */
                incarnation: number;
                is_default_agent: boolean;
                lineage_parent_agent_id?: string | null;
                name?: string | null;
                parent_agent_id?: string | null;
                /** @enum {string} */
                status: "active" | "deleting" | "deleted";
            };
            lineage_children?: {
                child_agent_id: string;
                /** Format: date-time */
                created_at: string;
                /** @enum {string} */
                creation_cause: "legacy_spawn" | "create_agent" | "migration";
                parent_agent_id: string;
                /** Format: uint64 */
                revision: number;
            }[];
            name?: string | null;
            /** @description Unified driver-aware runtime model view; omitted for older payloads. */
            runtime_model?: {
                acp?: {
                    /** @enum {string|null} */
                    attempt?: "pending" | "accepted" | "confirmed" | "failed" | null;
                    can_refresh_choices?: boolean;
                    choices: {
                        id: string;
                        name: string;
                    }[];
                    /** @enum {string|null} */
                    choices_source?: "live" | "cached" | null;
                    current_model?: string | null;
                    current_thinking_level?: string | null;
                    failure?: string | null;
                    last_confirmed_model?: string | null;
                    last_confirmed_thinking_level?: string | null;
                    requested_model?: string | null;
                    requested_thinking_level?: string | null;
                    /** @enum {string} */
                    source: "agent" | "profile" | "harness";
                    /** @enum {string|null} */
                    thinking_attempt?: "pending" | "accepted" | "confirmed" | "failed" | null;
                    thinking_choices?: {
                        name: string;
                        value: string;
                    }[];
                    thinking_failure?: string | null;
                    /** @enum {string|null} */
                    thinking_source?: "agent" | "profile" | "harness" | null;
                } | null;
                kind: string;
                native?: {
                    active_model?: string | null;
                    effective_fallback_models?: string[];
                    effective_model: string;
                    /**
                     * @description User preference; adapters own wire values such as Codex's `priority`.
                     * @enum {string|null}
                     */
                    effective_service_tier?: "default" | "fast" | "ultrafast" | null;
                    /** @default false */
                    fallback_active: boolean;
                    override_model?: string | null;
                    override_reasoning_effort?: string | null;
                    /**
                     * @description User preference; adapters own wire values such as Codex's `priority`.
                     * @enum {string|null}
                     */
                    override_service_tier?: "default" | "fast" | "ultrafast" | null;
                    requested_model?: string | null;
                    runtime_default_model: string;
                    /** @enum {string} */
                    source: "runtime_default" | "agent_override";
                } | null;
            } | null;
            /** Format: date-time */
            updated_at: string;
        };
        /** @description Committed event window for one Agent inside one snapshot read view. Values come from a committed database view, never from an in-memory watcher or a sequence allocator. */
        AgentEventWindow: {
            /**
             * Format: uint64
             * @description Greatest committed event_seq visible in the response read view.
             */
            event_head_seq: number;
            /**
             * Format: uint64
             * @description Durable retention floor. Zero means no retained prefix has ever been deleted; a positive value is the earliest sequence that may still be replayable.
             */
            oldest_retained_seq: number;
        };
        /**
         * @description Driver selection and its ACP harness binding.
         *
         *      Driver selection is configuration, not protocol: callers never address a
         *      harness session or process directly.
         */
        AgentExecutionDriver: {
            /** @description ACP harness profile name; falls back to the runtime default profile. */
            harness_profile?: string | null;
            /** @default native */
            kind: components["schemas"]["AgentExecutionDriverKind"];
            /** @description Role text delivered through the negotiated persona channel. */
            role?: string | null;
        };
        /**
         * @description Which execution engine owns an agent's inner turn loop.
         *
         *      `native` keeps Holon's own provider turn. `acp` hands the inner loop to an
         *      external ACP harness process that the runtime supervises.
         * @enum {string}
         */
        AgentExecutionDriverKind: "native" | "acp";
        /** @description Identifies one canonical record for hydration termination (tombstone) or batch resolution (reference). */
        AgentHydrationKey: {
            record_id: string;
            /** @enum {string} */
            record_kind: "message" | "brief" | "transcript_entry";
        };
        AgentIdentityView: {
            agent_id: string;
            /**
             * @description True for an active Agent. The rename endpoint still checks control authorization.
             * @default false
             */
            can_rename: boolean;
            delegated_from_task_id?: string | null;
            /**
             * Format: uint64
             * @description Monotonic incarnation counter; 1 for the original identity and +1
             *      for every explicit recreation of the same agent id after a fully
             *      completed deletion.
             * @default 1
             */
            incarnation: number;
            is_default_agent: boolean;
            lineage_parent_agent_id?: string | null;
            name?: string | null;
            parent_agent_id?: string | null;
            status: components["schemas"]["AgentRegistryStatus"];
        };
        /** AgentInvocationReceipt */
        AgentInvocationReceipt: {
            agent_id: string;
            created: boolean;
            task_handle: {
                initial_output?: string | null;
                /** @enum {string} */
                status: "queued" | "running" | "cancelling" | "completed" | "failed" | "cancelled" | "interrupted";
                task_id: string;
                task_kind: string;
            };
        };
        /** @description Latest Brief anchor derived from canonical Brief storage, not a second UI-summary table. */
        AgentLatestBrief: {
            brief_id: string;
            /** Format: date-time */
            created_at: string;
            /** @description Immutable brief_created event linkage; null when the Brief cannot be linked to a unique retained event. Null-linked Briefs do not participate in exact unread calculation. */
            created_event_seq: number | null;
            /** @description Bounded to 512 UTF-8 bytes. Full Brief content remains available from the canonical Brief APIs. */
            preview: string;
        };
        /** @enum {string} */
        AgentLifecycleAttachment: "independent" | "supervision_attached";
        /** @enum {string} */
        AgentLifecycleDisposition: "retain" | "delete_on_terminal";
        AgentLifecycleHint: {
            accepts_external_messages: boolean;
            operator_hint?: string | null;
        };
        AgentListEntry: {
            active_workspace_entry?: components["schemas"]["ActiveWorkspaceEntry"] | null;
            attached_workspaces?: components["schemas"]["AgentListWorkspaceEntry"][];
            current_run_id?: string | null;
            direct_supervisor_agent_id?: string | null;
            /** @description Configuration-level execution driver; omitted for older payloads. */
            execution_driver?: components["schemas"]["AgentExecutionDriver"] | null;
            /**
             * Format: uint
             * @default 0
             */
            folded_subagent_count: number;
            identity: components["schemas"]["AgentIdentityView"];
            /**
             * @default {
             *       "accepts_external_messages": true
             *     }
             */
            lifecycle: components["schemas"]["AgentLifecycleHint"];
            /** @default independent */
            lifecycle_attachment: components["schemas"]["AgentLifecycleAttachment"];
            model: components["schemas"]["AgentListModelSummary"];
            observation?: components["schemas"]["AgentListObservation"] | null;
            operator_attention?: components["schemas"]["OperatorAttentionProjection"] | null;
            /**
             * Format: uint
             * @default 0
             */
            pending: number;
            root_supervisor_agent_id?: string | null;
            /** @description Unified driver-aware runtime model view; omitted for older payloads. */
            runtime_model?: components["schemas"]["RuntimeModelView"] | null;
            /**
             * @default {
             *       "posture": "unknown",
             *       "reason": "posture projection unavailable"
             *     }
             */
            scheduling_posture: components["schemas"]["AgentPostureProjection"];
            status: components["schemas"]["AgentStatus"];
            waiting_reason?: components["schemas"]["WaitingReason"] | null;
        };
        AgentListModelSummary: {
            active_model?: string | null;
            effective_fallback_models?: string[];
            effective_model: string;
            effective_service_tier?: components["schemas"]["ServiceTier"] | null;
            /** @default false */
            fallback_active: boolean;
            override_model?: string | null;
            override_reasoning_effort?: string | null;
            override_service_tier?: components["schemas"]["ServiceTier"] | null;
            requested_model?: string | null;
            runtime_default_model: string;
            source: components["schemas"]["AgentModelSource"];
        };
        /**
         * @description The version and availability of a last complete Agent publication observation.
         *      These values describe an observation; they never authorize execution.
         */
        AgentListObservation: {
            /** Format: uint64 */
            identity_revision: number;
            /** Format: uint64 */
            owner_epoch: number;
            /** Format: uint64 */
            publication_generation: number;
            status: components["schemas"]["AgentListObservationStatus"];
        };
        /** @enum {string} */
        AgentListObservationStatus: "current" | "committing" | "reconciliation_pending" | "repair_pending" | "owner_pending";
        /** Array_of_AgentListEntry */
        AgentListResponse: components["schemas"]["AgentListEntry"][];
        AgentListWorkspaceEntry: {
            repo_name?: string | null;
            workspace_alias?: string | null;
            workspace_anchor: string;
            workspace_id: string;
            workspace_kind?: string | null;
        };
        /** AgentMessageDeliveryReceipt */
        AgentMessageDeliveryReceipt: {
            /** Format: date-time */
            accepted_at?: string | null;
            correlation_id?: string | null;
            delivery_id: string;
            idempotent_replay: boolean;
            lifecycle_snapshot: {
                /** @enum {string|null} */
                derived_grant?: "persistent_independent_peer_invocation" | "persistent_independent_peer_message" | null;
                /** Format: uint64 */
                identity_revision?: number | null;
                /** @enum {string|null} */
                identity_status?: "active" | "deleting" | "deleted" | null;
                /** Format: uint */
                matched_rule_index?: number | null;
                /** Format: uint64 */
                message_policy_revision?: number | null;
                principal_id?: string | null;
                /** @enum {string} */
                principal_kind: "operator" | "supervising_parent" | "peer_agent" | "external_ingress" | "runtime_capability";
                route: string;
                runtime_status?: string | null;
            };
            message_id?: string | null;
            /** @enum {string} */
            outcome: "accepted" | "rejected";
            /** @enum {string|null} */
            rejection_code?: "target_not_found" | "message_not_authorized" | "invalid_message" | "invalid_correlation" | "invalid_priority" | "idempotency_conflict" | "agent_stopped" | "agent_deleting" | "agent_deleted" | "queue_unavailable" | "message_chain_budget_exhausted" | null;
            retryable: boolean;
            /**
             * @description Trusted runtime routing metadata for an agent-to-agent message.
             *
             *      The body is untrusted content; these values are populated by the runtime
             *      from the delivery caller and the currently handled message.
             */
            routing_context?: {
                correlation_id?: string | null;
                in_reply_to_message_id?: string | null;
                message_id: string;
                original_reply_to_agent_id?: string | null;
                original_sender_agent_id?: string | null;
                recipient_agent_id: string;
                reply_to_agent_id?: string | null;
                sender_agent_id?: string | null;
            } | null;
            /** @enum {string} */
            state: "queued" | "dispatched" | "consumed" | "failed" | "cancelled_by_deletion" | "rejected";
            target_agent_id: string;
            /** Format: date-time */
            terminal_at?: string | null;
        };
        /** @enum {string} */
        AgentModelSource: "runtime_default" | "agent_override";
        AgentPostureProjection: {
            posture: components["schemas"]["AgentSchedulingPosture"];
            reason: string;
            run_id?: string | null;
            task_id?: string | null;
            work_item_id?: string | null;
        };
        /** @description Per-Agent canonical projection snapshot at one consistency boundary (RFC: observer sync). Served by GET /api/agents/{agent_id}/projection-snapshot only while the agents.projection-snapshot.v1 capability is advertised. */
        AgentProjectionSnapshot: {
            agent_id: string;
            /** @constant */
            contract_version: 1;
            /** @description May exceed snapshot_through_seq; names a committed event available through the event page. Clients replay (snapshot_through_seq, event_head_seq] and later events. */
            event_head_seq: number;
            event_log_epoch: string;
            /** @description Durable retention floor; zero means no retained prefix has ever been deleted. */
            oldest_retained_seq: number;
            projection: components["schemas"]["AgentCanonicalProjection"];
            runtime_id: string;
            /** @description Every event with event_seq <= snapshot_through_seq that affects current canonical state is already reflected in the projection or its revision anchors. */
            snapshot_through_seq: number;
            visibility_scope_id: string;
        };
        /** @enum {string} */
        AgentRegistryStatus: "active" | "deleting" | "deleted";
        AgentRosterEntry: {
            agent: components["schemas"]["AgentListEntry"];
            event_window: components["schemas"]["AgentEventWindow"];
            /** @description Latest canonical Brief; null when the Agent has no Brief yet. */
            latest_brief: components["schemas"]["AgentLatestBrief"] | null;
        };
        /** @description Authoritative roster snapshot (RFC: observer sync). All-or-nothing membership with per-Agent event windows and latest Brief anchors. Served by GET /api/agents/snapshot only while the agents.roster-snapshot.v1 capability is advertised; route registration alone is never sufficient. */
        AgentRosterSnapshot: {
            /** @description Independent Agents, active or attention-bearing supervision-attached subagents, and parked NeedsAttention deletions visible in one committed read view. A failure to assemble one Agent fails the whole response. */
            agents: components["schemas"]["AgentRosterEntry"][];
            /** @constant */
            contract_version: 1;
            /** @description Current event log epoch; a changed value means historical event continuity is intentionally reset. */
            event_log_epoch: string;
            /** @description Stable public identity of the runtime installation. Distinguishes a replaced server at the same URL from an ordinary restart. Not a secret. */
            runtime_id: string;
            /** @description Server-generated scope id derived from stable runtime identity, resolved authority, normalized visibility entitlement, and policy generation. Never contains credentials or tokens. */
            visibility_scope_id: string;
        };
        /** @enum {string} */
        AgentSchedulingPosture: "unknown" | "stopped" | "active_turn" | "has_queued_input" | "has_runnable_work" | "waiting_for_task" | "waiting_for_external" | "waiting_for_operator" | "blocked" | "idle";
        /** AgentStateSnapshotDto */
        AgentStateSnapshotDto: {
            /**
             * Format: uint
             * @description Total active Timers; `timers` is a bounded window.
             * @default 0
             */
            active_timer_count: number;
            /**
             * Format: uint
             * @description Total nonterminal WorkItems; `work_items` is a bounded current-first window.
             * @default 0
             */
            active_work_item_count: number;
            agent: {
                active_children?: {
                    /** Format: uint */
                    active_task_count: number;
                    current_run_id?: string | null;
                    identity: {
                        agent_id: string;
                        /**
                         * @description True for an active Agent. The rename endpoint still checks control authorization.
                         * @default false
                         */
                        can_rename: boolean;
                        delegated_from_task_id?: string | null;
                        /**
                         * Format: uint64
                         * @description Monotonic incarnation counter; 1 for the original identity and +1
                         *      for every explicit recreation of the same agent id after a fully
                         *      completed deletion.
                         * @default 1
                         */
                        incarnation: number;
                        is_default_agent: boolean;
                        lineage_parent_agent_id?: string | null;
                        name?: string | null;
                        parent_agent_id?: string | null;
                        /** @enum {string} */
                        status: "active" | "deleting" | "deleted";
                    };
                    observability: {
                        /** @enum {string|null} */
                        blocked_reason?: "managed_task_queued" | "managed_task_running" | "managed_task_cancelling" | "awaiting_managed_task" | null;
                        current_work_item_id?: string | null;
                        last_progress_brief?: string | null;
                        last_result_brief?: string | null;
                        /** @enum {string} */
                        phase: "running" | "blocked" | "waiting" | "terminal";
                        /** @enum {string|null} */
                        waiting_reason?: "awaiting_operator_input" | "awaiting_external_change" | "awaiting_task_result" | "awaiting_timer" | null;
                        work_summary?: string | null;
                    };
                    /** Format: uint */
                    pending: number;
                    /** @enum {string} */
                    status: "booting" | "awake_idle" | "awake_running" | "awaiting_task" | "asleep" | "stopped";
                }[];
                /**
                 * Format: uint
                 * @default 0
                 */
                active_task_count: number;
                agent: {
                    /** @description Last confirmed ACP harness model, separate from Holon's provider routing. */
                    acp_current_model?: string | null;
                    acp_model?: {
                        /** @enum {string|null} */
                        attempt?: "pending" | "accepted" | "confirmed" | "failed" | null;
                        can_refresh_choices?: boolean;
                        choices: {
                            id: string;
                            name: string;
                        }[];
                        /** @enum {string|null} */
                        choices_source?: "live" | "cached" | null;
                        current_model?: string | null;
                        current_thinking_level?: string | null;
                        failure?: string | null;
                        last_confirmed_model?: string | null;
                        last_confirmed_thinking_level?: string | null;
                        requested_model?: string | null;
                        requested_thinking_level?: string | null;
                        /** @enum {string} */
                        source: "agent" | "profile" | "harness";
                        /** @enum {string|null} */
                        thinking_attempt?: "pending" | "accepted" | "confirmed" | "failed" | null;
                        thinking_choices?: {
                            name: string;
                            value: string;
                        }[];
                        thinking_failure?: string | null;
                        /** @enum {string|null} */
                        thinking_source?: "agent" | "profile" | "harness" | null;
                    } | null;
                    active_workspace_entry?: {
                        /** @enum {string} */
                        access_mode: "shared_read" | "exclusive_write";
                        cwd: string;
                        execution_root: string;
                        execution_root_id: string;
                        /** @enum {string} */
                        projection_kind: "canonical_root" | "git_worktree_root";
                        workspace_anchor: string;
                        workspace_id: string;
                    } | null;
                    /** @default [] */
                    attached_workspaces: string[];
                    current_run_id?: string | null;
                    current_turn_id?: string | null;
                    current_turn_work_item_id?: string | null;
                    current_work_item_id?: string | null;
                    id: string;
                    /** Format: date-time */
                    last_brief_at?: string | null;
                    last_runtime_failure?: {
                        /**
                         * Format: uint32
                         * @description OS process id that produced this summary.
                         *
                         *      Older persisted summaries predate this field and deserialize as
                         *      `None`; status surfaces then fall back to comparing `occurred_at`
                         *      with the current daemon generation's start time.
                         */
                        daemon_pid?: number | null;
                        detail_hint?: string | null;
                        failure_artifact?: {
                            /** @enum {string} */
                            category: "transport" | "protocol" | "runtime" | "task" | "unknown";
                            context?: {
                                causation_id?: string | null;
                                correlation_id?: string | null;
                                message_id?: string | null;
                                model_ref?: string | null;
                                provider?: string | null;
                                run_id?: string | null;
                                task_id?: string | null;
                                tool_execution_id?: string | null;
                                turn_id?: string | null;
                                work_item_id?: string | null;
                            };
                            /** @enum {string|null} */
                            domain?: "runtime" | "storage" | "policy" | "io" | "conflict" | "not_found" | "validation" | "provider" | "tool" | "task" | "http" | "unknown" | null;
                            /** Format: int32 */
                            exit_status?: number | null;
                            kind: string;
                            metadata?: {
                                [key: string]: string;
                            };
                            model_ref?: string | null;
                            provider?: string | null;
                            recovery_hint?: string | null;
                            retryable?: boolean | null;
                            source_chain?: string[];
                            /** Format: uint16 */
                            status?: number | null;
                            summary: string;
                            task_id?: string | null;
                        } | null;
                        /** Format: date-time */
                        occurred_at: string;
                        /** @enum {string} */
                        phase: "startup" | "shutdown" | "runtime_turn";
                        summary: string;
                    } | null;
                    last_turn_terminal?: {
                        checkpoint?: {
                            /** Format: uint64 */
                            checkpoint_anchor_generation: number;
                            /** Format: uint64 */
                            current_anchor_generation: number;
                            request_id: string;
                            /** Format: uint */
                            requested_at_round: number;
                            /** Format: uint */
                            response_round?: number | null;
                            /** Format: uint64 */
                            source_turn_index?: number | null;
                            text: string;
                        } | null;
                        /** Format: date-time */
                        completed_at: string;
                        /** Format: uint64 */
                        duration_ms: number;
                        /** @enum {string} */
                        kind: "completed" | "aborted" | "interrupted" | "baseline_over_budget" | "deferred_to_fallback" | "provider_failed_needs_recovery";
                        last_assistant_message?: string | null;
                        no_brief_reason?: ({
                            /** @constant */
                            kind: "reducer_only";
                            reason: string;
                        } | {
                            /** @constant */
                            kind: "aborted";
                        } | {
                            /** @constant */
                            kind: "interrupted";
                        } | {
                            /** @constant */
                            kind: "tool_only_wait";
                        }) | null;
                        reason?: string | null;
                        turn_id?: string;
                        /** Format: uint64 */
                        turn_index: number;
                    } | null;
                    last_wake_reason?: string | null;
                    /** Format: uint */
                    pending: number;
                    /** @description Active turn-local provider cooldown wait, when one is in flight. */
                    provider_cooldown_wait?: {
                        attempt_id?: string | null;
                        /**
                         * @description Sanitized origin of a shared cooldown. Carries only classification
                         *      metadata: no raw upstream error text, no URLs, and no other agent's
                         *      request content. Missing fields degrade honestly instead of being
                         *      reconstructed.
                         * @default {}
                         */
                        cause: {
                            /** @description Honest degradation marker, e.g. "cause record unavailable". */
                            detail_unavailable_reason?: string | null;
                            /**
                             * @description Failure classification allowlist: connection | timeout | rate_limited |
                             *      server_error | transport. None when no cause record is available.
                             */
                            failure_kind?: string | null;
                            /** Format: uint16 */
                            http_status?: number | null;
                            /** @description Local, opaque incident identity for authorized diagnostics lookup. */
                            incident_id?: string | null;
                            /** Format: date-time */
                            occurred_at?: string | null;
                            retry_after?: {
                                policy?: string | null;
                                /** Format: uint64 */
                                seconds?: number | null;
                                /** @enum {string} */
                                source: "server_header" | "local_backoff";
                            } | null;
                        };
                        model?: string | null;
                        /**
                         * Format: date-time
                         * @description Authoritative absolute deadline; the earliest retry attempt.
                         */
                        not_before: string;
                        /** Format: date-time */
                        started_at: string;
                        turn_id?: string | null;
                        /**
                         * Format: uint64
                         * @default 0
                         */
                        turn_index: number;
                    } | null;
                    /** Format: date-time */
                    sleeping_until?: string | null;
                    /** @enum {string} */
                    status: "booting" | "awake_idle" | "awake_running" | "awaiting_task" | "asleep" | "stopped";
                    /**
                     * Format: uint64
                     * @default 0
                     */
                    turn_index: number;
                };
                closure: {
                    /** @enum {string} */
                    outcome: "completed" | "continuable" | "failed" | "waiting";
                    /** @enum {string} */
                    runtime_posture: "awake" | "sleeping";
                    /** @enum {string|null} */
                    waiting_reason?: "awaiting_operator_input" | "awaiting_external_change" | "awaiting_task_result" | "awaiting_timer" | null;
                };
                /** @description Configuration-level execution driver; omitted for older payloads. */
                execution_driver?: {
                    /** @description ACP harness profile name; falls back to the runtime default profile. */
                    harness_profile?: string | null;
                    /**
                     * @description Which execution engine owns an agent's inner turn loop.
                     *
                     *      `native` keeps Holon's own provider turn. `acp` hands the inner loop to an
                     *      external ACP harness process that the runtime supervises.
                     * @default native
                     * @enum {string}
                     */
                    kind: "native" | "acp";
                    /** @description Role text delivered through the negotiated persona channel. */
                    role?: string | null;
                } | null;
                identity: {
                    agent_id: string;
                    /**
                     * @description True for an active Agent. The rename endpoint still checks control authorization.
                     * @default false
                     */
                    can_rename: boolean;
                    delegated_from_task_id?: string | null;
                    /**
                     * Format: uint64
                     * @description Monotonic incarnation counter; 1 for the original identity and +1
                     *      for every explicit recreation of the same agent id after a fully
                     *      completed deletion.
                     * @default 1
                     */
                    incarnation: number;
                    is_default_agent: boolean;
                    lineage_parent_agent_id?: string | null;
                    name?: string | null;
                    parent_agent_id?: string | null;
                    /** @enum {string} */
                    status: "active" | "deleting" | "deleted";
                };
                /**
                 * @default {
                 *       "accepts_external_messages": true
                 *     }
                 */
                lifecycle: {
                    accepts_external_messages: boolean;
                    operator_hint?: string | null;
                };
                model: {
                    active_model?: string | null;
                    effective_fallback_models?: string[];
                    effective_model: string;
                    /**
                     * @description User preference; adapters own wire values such as Codex's `priority`.
                     * @enum {string|null}
                     */
                    effective_service_tier?: "default" | "fast" | "ultrafast" | null;
                    /** @default false */
                    fallback_active: boolean;
                    override_model?: string | null;
                    override_reasoning_effort?: string | null;
                    /**
                     * @description User preference; adapters own wire values such as Codex's `priority`.
                     * @enum {string|null}
                     */
                    override_service_tier?: "default" | "fast" | "ultrafast" | null;
                    requested_model?: string | null;
                    runtime_default_model: string;
                    /** @enum {string} */
                    source: "runtime_default" | "agent_override";
                };
                /** @description Unified driver-aware runtime model view; omitted for older payloads. */
                runtime_model?: {
                    acp?: {
                        /** @enum {string|null} */
                        attempt?: "pending" | "accepted" | "confirmed" | "failed" | null;
                        can_refresh_choices?: boolean;
                        choices: {
                            id: string;
                            name: string;
                        }[];
                        /** @enum {string|null} */
                        choices_source?: "live" | "cached" | null;
                        current_model?: string | null;
                        current_thinking_level?: string | null;
                        failure?: string | null;
                        last_confirmed_model?: string | null;
                        last_confirmed_thinking_level?: string | null;
                        requested_model?: string | null;
                        requested_thinking_level?: string | null;
                        /** @enum {string} */
                        source: "agent" | "profile" | "harness";
                        /** @enum {string|null} */
                        thinking_attempt?: "pending" | "accepted" | "confirmed" | "failed" | null;
                        thinking_choices?: {
                            name: string;
                            value: string;
                        }[];
                        thinking_failure?: string | null;
                        /** @enum {string|null} */
                        thinking_source?: "agent" | "profile" | "harness" | null;
                    } | null;
                    kind: string;
                    native?: {
                        active_model?: string | null;
                        effective_fallback_models?: string[];
                        effective_model: string;
                        /**
                         * @description User preference; adapters own wire values such as Codex's `priority`.
                         * @enum {string|null}
                         */
                        effective_service_tier?: "default" | "fast" | "ultrafast" | null;
                        /** @default false */
                        fallback_active: boolean;
                        override_model?: string | null;
                        override_reasoning_effort?: string | null;
                        /**
                         * @description User preference; adapters own wire values such as Codex's `priority`.
                         * @enum {string|null}
                         */
                        override_service_tier?: "default" | "fast" | "ultrafast" | null;
                        requested_model?: string | null;
                        runtime_default_model: string;
                        /** @enum {string} */
                        source: "runtime_default" | "agent_override";
                    } | null;
                } | null;
                /**
                 * @default {
                 *       "posture": "unknown",
                 *       "reason": "posture projection unavailable"
                 *     }
                 */
                scheduling_posture: {
                    /** @enum {string} */
                    posture: "unknown" | "stopped" | "active_turn" | "has_queued_input" | "has_runnable_work" | "waiting_for_task" | "waiting_for_external" | "waiting_for_operator" | "blocked" | "idle";
                    reason: string;
                    run_id?: string | null;
                    task_id?: string | null;
                    work_item_id?: string | null;
                };
            };
            /** @default [] */
            external_triggers: {
                /** Format: date-time */
                created_at: string;
                /** Format: uint64 */
                delivery_count: number;
                /** @enum {string} */
                delivery_mode: "enqueue_message" | "wake_hint";
                external_trigger_id: string;
                /** Format: date-time */
                last_delivered_at?: string | null;
                /** Format: date-time */
                revoked_at?: string | null;
                /** @enum {string} */
                scope: "agent";
                /** @enum {string} */
                status: "active" | "revoked";
                target_agent_id: string;
            }[];
            /**
             * @description Loaded publication availability, not health or execution authority.
             *      Committing and reconciliation_pending describe the last complete snapshot,
             *      not the outcome of the pending write; cold storage reads omit this field.
             */
            observation?: {
                /** Format: uint64 */
                identity_revision: number;
                /** Format: uint64 */
                owner_epoch: number;
                /** Format: uint64 */
                publication_generation: number;
                /** @enum {string} */
                status: "current" | "committing" | "reconciliation_pending" | "repair_pending" | "owner_pending";
            } | null;
            session: {
                current_run_id?: string | null;
                last_turn?: {
                    checkpoint?: {
                        /** Format: uint64 */
                        checkpoint_anchor_generation: number;
                        /** Format: uint64 */
                        current_anchor_generation: number;
                        request_id: string;
                        /** Format: uint */
                        requested_at_round: number;
                        /** Format: uint */
                        response_round?: number | null;
                        /** Format: uint64 */
                        source_turn_index?: number | null;
                        text: string;
                    } | null;
                    /** Format: date-time */
                    completed_at: string;
                    /** Format: uint64 */
                    duration_ms: number;
                    /** @enum {string} */
                    kind: "completed" | "aborted" | "interrupted" | "baseline_over_budget" | "deferred_to_fallback" | "provider_failed_needs_recovery";
                    last_assistant_message?: string | null;
                    no_brief_reason?: ({
                        /** @constant */
                        kind: "reducer_only";
                        reason: string;
                    } | {
                        /** @constant */
                        kind: "aborted";
                    } | {
                        /** @constant */
                        kind: "interrupted";
                    } | {
                        /** @constant */
                        kind: "tool_only_wait";
                    }) | null;
                    reason?: string | null;
                    turn_id?: string;
                    /** Format: uint64 */
                    turn_index: number;
                } | null;
                /** Format: uint */
                pending_count: number;
            };
            tasks: {
                agent_id: string;
                /** Format: date-time */
                created_at: string;
                id: string;
                /** @enum {string} */
                kind: "agent_message_wait" | "actor_invocation" | "command_task" | "child_agent_task" | "sleep_job" | "subagent_task" | "worktree_subagent_task";
                parent_message_id?: string | null;
                /** @enum {string} */
                status: "queued" | "running" | "cancelling" | "completed" | "failed" | "cancelled" | "interrupted";
                summary?: string | null;
                target?: {
                    agent_id: string;
                    /**
                     * Format: uint64
                     * @description Absent for legacy evidence; must not be filled from a current identity.
                     */
                    incarnation?: number | null;
                    /** @enum {string} */
                    kind: "child_agent" | "agent_message_wait";
                } | null;
                /** Format: date-time */
                updated_at: string;
                work_item_id?: string | null;
            }[];
            /** @default [] */
            timers: {
                agent_id: string;
                calendar?: {
                    /** @description A standard five-field cron expression. */
                    expression: string;
                    /** @description An IANA timezone name, for example `America/Los_Angeles`. */
                    timezone: string;
                } | null;
                /** Format: date-time */
                created_at: string;
                /** Format: uint64 */
                duration_ms: number;
                /**
                 * Format: uint64
                 * @default 0
                 */
                fire_count: number;
                id: string;
                instruction?: string | null;
                /** Format: uint64 */
                interval_ms?: number | null;
                /**
                 * Format: date-time
                 * @default null
                 */
                last_fired_at: string | null;
                /**
                 * Format: date-time
                 * @default null
                 */
                next_fire_at: string | null;
                /**
                 * Format: uint64
                 * @description Frozen time until the next non-calendar trigger, in milliseconds.
                 */
                paused_remaining_ms?: number | null;
                repeat: boolean;
                /**
                 * Format: uint64
                 * @description Fences scheduler producers across a pause, even if resumed at the same instant.
                 */
                schedule_generation?: number;
                /**
                 * @default active
                 * @enum {string}
                 */
                status: "active" | "paused" | "completed" | "cancelled";
                /** @description Legacy alias for `instruction`. */
                summary?: string | null;
                title?: string | null;
            }[];
            /** @default [] */
            waits: {
                /** Format: date-time */
                created_at: string;
                id: string;
                /** @enum {string} */
                kind: "task" | "external" | "operator" | "timer" | "system";
                /** @enum {string} */
                status: "active" | "triggered" | "resolved" | "cancelled" | "expired";
                task_ids: string[];
                work_item_id?: string | null;
            }[];
            /** @default [] */
            work_items: {
                agent_id: string;
                blocked_by?: string | null;
                /** @enum {string} */
                candidate_class: "current_runnable" | "triggered_blocked" | "queued_runnable" | "waiting_for_operator" | "yielded" | "blocked" | "completing" | "completed_recent";
                /** Format: date-time */
                created_at: string;
                current_todo?: {
                    /** @enum {string} */
                    state: "pending" | "in_progress" | "completed";
                    text: string;
                } | null;
                /** @enum {string} */
                focus: "current" | "queued" | "yielded" | "blocked" | "completing" | "completed";
                id: string;
                is_current: boolean;
                is_runnable: boolean;
                objective: string;
                /** @enum {string} */
                plan_status: "draft" | "ready" | "needs_input";
                /** @enum {string} */
                readiness: "runnable" | "yielded" | "waiting_for_operator" | "blocked" | "completing" | "completed";
                /** @enum {string} */
                reason_code: "completing" | "completed" | "continuation_yielded" | "active_task_wait" | "active_operator_wait" | "active_timer_wait" | "active_external_wait" | "active_system_wait" | "manual_blocker" | "plan_needs_input" | "runnable";
                /** Format: date-time */
                recheck_at?: string | null;
                result_brief_id?: string | null;
                result_summary?: string | null;
                /** Format: uint64 */
                revision: number;
                /** @enum {string} */
                scheduling_state: "runnable" | "yielded_to_work_item" | "waiting_operator" | "waiting_task" | "waiting_external" | "waiting_timer" | "waiting_system" | "blocked" | "completing" | "completed";
                /** @enum {string} */
                state: "open" | "completing" | "completed";
                turn_id?: string | null;
                /** Format: date-time */
                updated_at: string;
                workspace_id: string;
            }[];
            /**
             * @default {
             *       "workspaces": []
             *     }
             */
            workspace: {
                /** @default [] */
                workspaces: {
                    /** @enum {string|null} */
                    access_mode?: "shared_read" | "exclusive_write" | null;
                    cwd?: string | null;
                    execution_root?: string | null;
                    execution_root_id?: string | null;
                    is_active: boolean;
                    /** @enum {string|null} */
                    projection_kind?: "canonical_root" | "git_worktree_root" | null;
                    repo_name?: string | null;
                    workspace_alias?: string | null;
                    workspace_anchor?: string | null;
                    workspace_id: string;
                    worktree?: {
                        branch?: string | null;
                        original_branch?: string | null;
                        original_cwd?: string | null;
                        path?: string | null;
                    } | null;
                }[];
            };
        };
        /** @enum {string} */
        AgentStatus: "booting" | "awake_idle" | "awake_running" | "awaiting_task" | "asleep" | "stopped";
        AgentTreeNode: {
            agent: {
                active_workspace_entry?: {
                    /** @enum {string} */
                    access_mode: "shared_read" | "exclusive_write";
                    cwd: string;
                    execution_root: string;
                    execution_root_id: string;
                    occupancy_id?: string | null;
                    /** @enum {string} */
                    projection_kind: "canonical_root" | "git_worktree_root";
                    projection_metadata?: ({
                        original_branch: string;
                        original_cwd: string;
                        worktree_branch: string;
                        worktree_path: string;
                    } | {
                        worktree_root: string;
                    }) | null;
                    workspace_anchor: string;
                    workspace_id: string;
                } | null;
                attached_workspaces?: {
                    repo_name?: string | null;
                    workspace_alias?: string | null;
                    workspace_anchor: string;
                    workspace_id: string;
                    workspace_kind?: string | null;
                }[];
                current_run_id?: string | null;
                direct_supervisor_agent_id?: string | null;
                /** @description Configuration-level execution driver; omitted for older payloads. */
                execution_driver?: {
                    /** @description ACP harness profile name; falls back to the runtime default profile. */
                    harness_profile?: string | null;
                    /**
                     * @description Which execution engine owns an agent's inner turn loop.
                     *
                     *      `native` keeps Holon's own provider turn. `acp` hands the inner loop to an
                     *      external ACP harness process that the runtime supervises.
                     * @default native
                     * @enum {string}
                     */
                    kind: "native" | "acp";
                    /** @description Role text delivered through the negotiated persona channel. */
                    role?: string | null;
                } | null;
                /**
                 * Format: uint
                 * @default 0
                 */
                folded_subagent_count: number;
                identity: {
                    agent_id: string;
                    /**
                     * @description True for an active Agent. The rename endpoint still checks control authorization.
                     * @default false
                     */
                    can_rename: boolean;
                    delegated_from_task_id?: string | null;
                    /**
                     * Format: uint64
                     * @description Monotonic incarnation counter; 1 for the original identity and +1
                     *      for every explicit recreation of the same agent id after a fully
                     *      completed deletion.
                     * @default 1
                     */
                    incarnation: number;
                    is_default_agent: boolean;
                    lineage_parent_agent_id?: string | null;
                    name?: string | null;
                    parent_agent_id?: string | null;
                    /** @enum {string} */
                    status: "active" | "deleting" | "deleted";
                };
                /**
                 * @default {
                 *       "accepts_external_messages": true
                 *     }
                 */
                lifecycle: {
                    accepts_external_messages: boolean;
                    operator_hint?: string | null;
                };
                /**
                 * @default independent
                 * @enum {string}
                 */
                lifecycle_attachment: "independent" | "supervision_attached";
                model: {
                    active_model?: string | null;
                    effective_fallback_models?: string[];
                    effective_model: string;
                    /**
                     * @description User preference; adapters own wire values such as Codex's `priority`.
                     * @enum {string|null}
                     */
                    effective_service_tier?: "default" | "fast" | "ultrafast" | null;
                    /** @default false */
                    fallback_active: boolean;
                    override_model?: string | null;
                    override_reasoning_effort?: string | null;
                    /**
                     * @description User preference; adapters own wire values such as Codex's `priority`.
                     * @enum {string|null}
                     */
                    override_service_tier?: "default" | "fast" | "ultrafast" | null;
                    requested_model?: string | null;
                    runtime_default_model: string;
                    /** @enum {string} */
                    source: "runtime_default" | "agent_override";
                };
                /**
                 * @description The version and availability of a last complete Agent publication observation.
                 *      These values describe an observation; they never authorize execution.
                 */
                observation?: {
                    /** Format: uint64 */
                    identity_revision: number;
                    /** Format: uint64 */
                    owner_epoch: number;
                    /** Format: uint64 */
                    publication_generation: number;
                    /** @enum {string} */
                    status: "current" | "committing" | "reconciliation_pending" | "repair_pending" | "owner_pending";
                } | null;
                operator_attention?: {
                    /** @enum {string} */
                    kind: "waiting_for_operator" | "blocked" | "cleanup_required" | "deletion_needs_attention";
                    reason: string;
                    /** Format: date-time */
                    since: string;
                } | null;
                /**
                 * Format: uint
                 * @default 0
                 */
                pending: number;
                root_supervisor_agent_id?: string | null;
                /** @description Unified driver-aware runtime model view; omitted for older payloads. */
                runtime_model?: {
                    acp?: {
                        /** @enum {string|null} */
                        attempt?: "pending" | "accepted" | "confirmed" | "failed" | null;
                        can_refresh_choices?: boolean;
                        choices: {
                            id: string;
                            name: string;
                        }[];
                        /** @enum {string|null} */
                        choices_source?: "live" | "cached" | null;
                        current_model?: string | null;
                        current_thinking_level?: string | null;
                        failure?: string | null;
                        last_confirmed_model?: string | null;
                        last_confirmed_thinking_level?: string | null;
                        requested_model?: string | null;
                        requested_thinking_level?: string | null;
                        /** @enum {string} */
                        source: "agent" | "profile" | "harness";
                        /** @enum {string|null} */
                        thinking_attempt?: "pending" | "accepted" | "confirmed" | "failed" | null;
                        thinking_choices?: {
                            name: string;
                            value: string;
                        }[];
                        thinking_failure?: string | null;
                        /** @enum {string|null} */
                        thinking_source?: "agent" | "profile" | "harness" | null;
                    } | null;
                    kind: string;
                    native?: {
                        active_model?: string | null;
                        effective_fallback_models?: string[];
                        effective_model: string;
                        /**
                         * @description User preference; adapters own wire values such as Codex's `priority`.
                         * @enum {string|null}
                         */
                        effective_service_tier?: "default" | "fast" | "ultrafast" | null;
                        /** @default false */
                        fallback_active: boolean;
                        override_model?: string | null;
                        override_reasoning_effort?: string | null;
                        /**
                         * @description User preference; adapters own wire values such as Codex's `priority`.
                         * @enum {string|null}
                         */
                        override_service_tier?: "default" | "fast" | "ultrafast" | null;
                        requested_model?: string | null;
                        runtime_default_model: string;
                        /** @enum {string} */
                        source: "runtime_default" | "agent_override";
                    } | null;
                } | null;
                /**
                 * @default {
                 *       "posture": "unknown",
                 *       "reason": "posture projection unavailable"
                 *     }
                 */
                scheduling_posture: {
                    /** @enum {string} */
                    posture: "unknown" | "stopped" | "active_turn" | "has_queued_input" | "has_runnable_work" | "waiting_for_task" | "waiting_for_external" | "waiting_for_operator" | "blocked" | "idle";
                    reason: string;
                    run_id?: string | null;
                    task_id?: string | null;
                    work_item_id?: string | null;
                };
                /** @enum {string} */
                status: "booting" | "awake_idle" | "awake_running" | "awaiting_task" | "asleep" | "stopped";
                /** @enum {string|null} */
                waiting_reason?: "awaiting_operator_input" | "awaiting_external_change" | "awaiting_task_result" | "awaiting_timer" | null;
            };
            canonical_relations: {
                agent_id: string;
                capability_policy?: {
                    agent_id: string;
                    /** Format: date-time */
                    created_at: string;
                    /** Format: uint64 */
                    revision: number;
                    rules: {
                        /** @enum {string} */
                        effect: "allow" | "deny";
                        /** @enum {string} */
                        family: "core_agent" | "local_environment" | "web" | "agent_creation" | "authority_expanding" | "external_trigger";
                    }[];
                } | null;
                durability?: {
                    agent_id: string;
                    /** Format: date-time */
                    created_at: string;
                    /** @enum {string} */
                    durability: "persistent" | "ephemeral";
                    /** Format: uint64 */
                    revision: number;
                } | null;
                /** @enum {string} */
                identity_lifecycle: "active" | "deleting" | "deleted";
                issues?: {
                    /** @enum {string} */
                    axis: "lineage" | "supervision" | "durability" | "lifecycle_attachment" | "capability_policy" | "message_policy";
                    detail: string;
                    /** @enum {string} */
                    resolution: "resolved" | "ambiguous" | "contradictory" | "missing_evidence";
                }[];
                lifecycle_attachment?: {
                    agent_id: string;
                    /** @enum {string} */
                    attachment: "independent" | "supervision_attached";
                    /** Format: date-time */
                    created_at: string;
                    /** Format: uint64 */
                    revision: number;
                } | null;
                /** @enum {string} */
                lifecycle_fence: "open" | "deletion_fenced" | "tombstoned";
                lineage?: {
                    child_agent_id: string;
                    /** Format: date-time */
                    created_at: string;
                    /** @enum {string} */
                    creation_cause: "legacy_spawn" | "create_agent" | "migration";
                    parent_agent_id: string;
                    /** Format: uint64 */
                    revision: number;
                } | null;
                message_policy?: {
                    agent_id: string;
                    /** Format: date-time */
                    created_at: string;
                    /** @enum {string} */
                    default_effect: "allow" | "deny";
                    /** Format: uint64 */
                    revision: number;
                    rules: {
                        /** @enum {string} */
                        effect: "allow" | "deny";
                        principal_id?: string | null;
                        /** @enum {string} */
                        principal_kind: "operator" | "supervising_parent" | "peer_agent" | "external_ingress" | "runtime_capability";
                        route?: string | null;
                    }[];
                } | null;
                /** @enum {string} */
                resolution: "resolved" | "ambiguous" | "contradictory" | "missing_evidence";
                sources: {
                    /** @enum {string|null} */
                    capability_policy?: "canonical" | "legacy" | null;
                    /** @enum {string|null} */
                    durability?: "canonical" | "legacy" | null;
                    /** @enum {string|null} */
                    lifecycle_attachment?: "canonical" | "legacy" | null;
                    /** @enum {string|null} */
                    lineage?: "canonical" | "legacy" | null;
                    /** @enum {string|null} */
                    message_policy?: "canonical" | "legacy" | null;
                    /** @enum {string|null} */
                    supervision?: "canonical" | "legacy" | null;
                };
                supervision?: {
                    child_agent_id: string;
                    /** Format: uint64 */
                    child_incarnation?: number | null;
                    /** @enum {string|null} */
                    close_reason?: "deleted" | "promoted" | null;
                    /** Format: date-time */
                    closed_at?: string | null;
                    /** Format: date-time */
                    created_at: string;
                    delegated_from_task_id?: string | null;
                    delegated_from_work_item_id?: string | null;
                    /** Format: uint64 */
                    revision: number;
                    /** @enum {string} */
                    state: "active" | "cleanup_required" | "closed";
                    supervision_id: string;
                    supervisor_agent_id: string;
                    /** Format: uint64 */
                    supervisor_incarnation?: number | null;
                    /** Format: date-time */
                    updated_at: string;
                } | null;
            };
            children?: components["schemas"]["AgentTreeNode"][];
        };
        /** AgentTreeProjection */
        AgentTreeProjection: {
            /** @default [] */
            roots: {
                agent: {
                    active_workspace_entry?: {
                        /** @enum {string} */
                        access_mode: "shared_read" | "exclusive_write";
                        cwd: string;
                        execution_root: string;
                        execution_root_id: string;
                        occupancy_id?: string | null;
                        /** @enum {string} */
                        projection_kind: "canonical_root" | "git_worktree_root";
                        projection_metadata?: ({
                            original_branch: string;
                            original_cwd: string;
                            worktree_branch: string;
                            worktree_path: string;
                        } | {
                            worktree_root: string;
                        }) | null;
                        workspace_anchor: string;
                        workspace_id: string;
                    } | null;
                    attached_workspaces?: {
                        repo_name?: string | null;
                        workspace_alias?: string | null;
                        workspace_anchor: string;
                        workspace_id: string;
                        workspace_kind?: string | null;
                    }[];
                    current_run_id?: string | null;
                    direct_supervisor_agent_id?: string | null;
                    /** @description Configuration-level execution driver; omitted for older payloads. */
                    execution_driver?: {
                        /** @description ACP harness profile name; falls back to the runtime default profile. */
                        harness_profile?: string | null;
                        /**
                         * @description Which execution engine owns an agent's inner turn loop.
                         *
                         *      `native` keeps Holon's own provider turn. `acp` hands the inner loop to an
                         *      external ACP harness process that the runtime supervises.
                         * @default native
                         * @enum {string}
                         */
                        kind: "native" | "acp";
                        /** @description Role text delivered through the negotiated persona channel. */
                        role?: string | null;
                    } | null;
                    /**
                     * Format: uint
                     * @default 0
                     */
                    folded_subagent_count: number;
                    identity: {
                        agent_id: string;
                        /**
                         * @description True for an active Agent. The rename endpoint still checks control authorization.
                         * @default false
                         */
                        can_rename: boolean;
                        delegated_from_task_id?: string | null;
                        /**
                         * Format: uint64
                         * @description Monotonic incarnation counter; 1 for the original identity and +1
                         *      for every explicit recreation of the same agent id after a fully
                         *      completed deletion.
                         * @default 1
                         */
                        incarnation: number;
                        is_default_agent: boolean;
                        lineage_parent_agent_id?: string | null;
                        name?: string | null;
                        parent_agent_id?: string | null;
                        /** @enum {string} */
                        status: "active" | "deleting" | "deleted";
                    };
                    /**
                     * @default {
                     *       "accepts_external_messages": true
                     *     }
                     */
                    lifecycle: {
                        accepts_external_messages: boolean;
                        operator_hint?: string | null;
                    };
                    /**
                     * @default independent
                     * @enum {string}
                     */
                    lifecycle_attachment: "independent" | "supervision_attached";
                    model: {
                        active_model?: string | null;
                        effective_fallback_models?: string[];
                        effective_model: string;
                        /**
                         * @description User preference; adapters own wire values such as Codex's `priority`.
                         * @enum {string|null}
                         */
                        effective_service_tier?: "default" | "fast" | "ultrafast" | null;
                        /** @default false */
                        fallback_active: boolean;
                        override_model?: string | null;
                        override_reasoning_effort?: string | null;
                        /**
                         * @description User preference; adapters own wire values such as Codex's `priority`.
                         * @enum {string|null}
                         */
                        override_service_tier?: "default" | "fast" | "ultrafast" | null;
                        requested_model?: string | null;
                        runtime_default_model: string;
                        /** @enum {string} */
                        source: "runtime_default" | "agent_override";
                    };
                    /**
                     * @description The version and availability of a last complete Agent publication observation.
                     *      These values describe an observation; they never authorize execution.
                     */
                    observation?: {
                        /** Format: uint64 */
                        identity_revision: number;
                        /** Format: uint64 */
                        owner_epoch: number;
                        /** Format: uint64 */
                        publication_generation: number;
                        /** @enum {string} */
                        status: "current" | "committing" | "reconciliation_pending" | "repair_pending" | "owner_pending";
                    } | null;
                    operator_attention?: {
                        /** @enum {string} */
                        kind: "waiting_for_operator" | "blocked" | "cleanup_required" | "deletion_needs_attention";
                        reason: string;
                        /** Format: date-time */
                        since: string;
                    } | null;
                    /**
                     * Format: uint
                     * @default 0
                     */
                    pending: number;
                    root_supervisor_agent_id?: string | null;
                    /** @description Unified driver-aware runtime model view; omitted for older payloads. */
                    runtime_model?: {
                        acp?: {
                            /** @enum {string|null} */
                            attempt?: "pending" | "accepted" | "confirmed" | "failed" | null;
                            can_refresh_choices?: boolean;
                            choices: {
                                id: string;
                                name: string;
                            }[];
                            /** @enum {string|null} */
                            choices_source?: "live" | "cached" | null;
                            current_model?: string | null;
                            current_thinking_level?: string | null;
                            failure?: string | null;
                            last_confirmed_model?: string | null;
                            last_confirmed_thinking_level?: string | null;
                            requested_model?: string | null;
                            requested_thinking_level?: string | null;
                            /** @enum {string} */
                            source: "agent" | "profile" | "harness";
                            /** @enum {string|null} */
                            thinking_attempt?: "pending" | "accepted" | "confirmed" | "failed" | null;
                            thinking_choices?: {
                                name: string;
                                value: string;
                            }[];
                            thinking_failure?: string | null;
                            /** @enum {string|null} */
                            thinking_source?: "agent" | "profile" | "harness" | null;
                        } | null;
                        kind: string;
                        native?: {
                            active_model?: string | null;
                            effective_fallback_models?: string[];
                            effective_model: string;
                            /**
                             * @description User preference; adapters own wire values such as Codex's `priority`.
                             * @enum {string|null}
                             */
                            effective_service_tier?: "default" | "fast" | "ultrafast" | null;
                            /** @default false */
                            fallback_active: boolean;
                            override_model?: string | null;
                            override_reasoning_effort?: string | null;
                            /**
                             * @description User preference; adapters own wire values such as Codex's `priority`.
                             * @enum {string|null}
                             */
                            override_service_tier?: "default" | "fast" | "ultrafast" | null;
                            requested_model?: string | null;
                            runtime_default_model: string;
                            /** @enum {string} */
                            source: "runtime_default" | "agent_override";
                        } | null;
                    } | null;
                    /**
                     * @default {
                     *       "posture": "unknown",
                     *       "reason": "posture projection unavailable"
                     *     }
                     */
                    scheduling_posture: {
                        /** @enum {string} */
                        posture: "unknown" | "stopped" | "active_turn" | "has_queued_input" | "has_runnable_work" | "waiting_for_task" | "waiting_for_external" | "waiting_for_operator" | "blocked" | "idle";
                        reason: string;
                        run_id?: string | null;
                        task_id?: string | null;
                        work_item_id?: string | null;
                    };
                    /** @enum {string} */
                    status: "booting" | "awake_idle" | "awake_running" | "awaiting_task" | "asleep" | "stopped";
                    /** @enum {string|null} */
                    waiting_reason?: "awaiting_operator_input" | "awaiting_external_change" | "awaiting_task_result" | "awaiting_timer" | null;
                };
                canonical_relations: {
                    agent_id: string;
                    capability_policy?: {
                        agent_id: string;
                        /** Format: date-time */
                        created_at: string;
                        /** Format: uint64 */
                        revision: number;
                        rules: {
                            /** @enum {string} */
                            effect: "allow" | "deny";
                            /** @enum {string} */
                            family: "core_agent" | "local_environment" | "web" | "agent_creation" | "authority_expanding" | "external_trigger";
                        }[];
                    } | null;
                    durability?: {
                        agent_id: string;
                        /** Format: date-time */
                        created_at: string;
                        /** @enum {string} */
                        durability: "persistent" | "ephemeral";
                        /** Format: uint64 */
                        revision: number;
                    } | null;
                    /** @enum {string} */
                    identity_lifecycle: "active" | "deleting" | "deleted";
                    issues?: {
                        /** @enum {string} */
                        axis: "lineage" | "supervision" | "durability" | "lifecycle_attachment" | "capability_policy" | "message_policy";
                        detail: string;
                        /** @enum {string} */
                        resolution: "resolved" | "ambiguous" | "contradictory" | "missing_evidence";
                    }[];
                    lifecycle_attachment?: {
                        agent_id: string;
                        /** @enum {string} */
                        attachment: "independent" | "supervision_attached";
                        /** Format: date-time */
                        created_at: string;
                        /** Format: uint64 */
                        revision: number;
                    } | null;
                    /** @enum {string} */
                    lifecycle_fence: "open" | "deletion_fenced" | "tombstoned";
                    lineage?: {
                        child_agent_id: string;
                        /** Format: date-time */
                        created_at: string;
                        /** @enum {string} */
                        creation_cause: "legacy_spawn" | "create_agent" | "migration";
                        parent_agent_id: string;
                        /** Format: uint64 */
                        revision: number;
                    } | null;
                    message_policy?: {
                        agent_id: string;
                        /** Format: date-time */
                        created_at: string;
                        /** @enum {string} */
                        default_effect: "allow" | "deny";
                        /** Format: uint64 */
                        revision: number;
                        rules: {
                            /** @enum {string} */
                            effect: "allow" | "deny";
                            principal_id?: string | null;
                            /** @enum {string} */
                            principal_kind: "operator" | "supervising_parent" | "peer_agent" | "external_ingress" | "runtime_capability";
                            route?: string | null;
                        }[];
                    } | null;
                    /** @enum {string} */
                    resolution: "resolved" | "ambiguous" | "contradictory" | "missing_evidence";
                    sources: {
                        /** @enum {string|null} */
                        capability_policy?: "canonical" | "legacy" | null;
                        /** @enum {string|null} */
                        durability?: "canonical" | "legacy" | null;
                        /** @enum {string|null} */
                        lifecycle_attachment?: "canonical" | "legacy" | null;
                        /** @enum {string|null} */
                        lineage?: "canonical" | "legacy" | null;
                        /** @enum {string|null} */
                        message_policy?: "canonical" | "legacy" | null;
                        /** @enum {string|null} */
                        supervision?: "canonical" | "legacy" | null;
                    };
                    supervision?: {
                        child_agent_id: string;
                        /** Format: uint64 */
                        child_incarnation?: number | null;
                        /** @enum {string|null} */
                        close_reason?: "deleted" | "promoted" | null;
                        /** Format: date-time */
                        closed_at?: string | null;
                        /** Format: date-time */
                        created_at: string;
                        delegated_from_task_id?: string | null;
                        delegated_from_work_item_id?: string | null;
                        /** Format: uint64 */
                        revision: number;
                        /** @enum {string} */
                        state: "active" | "cleanup_required" | "closed";
                        supervision_id: string;
                        supervisor_agent_id: string;
                        /** Format: uint64 */
                        supervisor_incarnation?: number | null;
                        /** Format: date-time */
                        updated_at: string;
                    } | null;
                };
                children?: components["schemas"]["AgentTreeNode"][];
            }[];
        };
        AgentWorkItemAnchor: {
            plan_status: string;
            /** @description Canonical WorkItem revision at the snapshot boundary. */
            revision: number;
            state: string;
            /** Format: date-time */
            updated_at: string;
            work_item_id: string;
        };
        /** @description Baseline request DTO schema. Per-field schemas will be tightened as HTTP envelope and DTO contracts stabilize. */
        AttachWorkspaceRequest: {
            [key: string]: unknown;
        };
        /** @enum {string} */
        AuthorityClass: "operator_instruction" | "runtime_instruction" | "integration_signal" | "external_evidence";
        /** BatchGetBriefsRequest */
        BatchGetBriefsRequest: {
            /** @default [] */
            brief_ids: string[];
        };
        BatchGetBriefsResponse: {
            briefs: components["schemas"]["BriefRecord"][];
            missing_brief_ids?: string[];
        };
        /** BatchGetMessagesRequest */
        BatchGetMessagesRequest: {
            /** @default [] */
            message_ids: string[];
        };
        BatchGetMessagesResponse: {
            messages: components["schemas"]["JsonValue"][];
            missing_message_ids?: string[];
        };
        /** BatchGetTranscriptEntriesRequest */
        BatchGetTranscriptEntriesRequest: {
            /** @default [] */
            entry_ids: string[];
        };
        BatchGetTranscriptEntriesResponse: {
            entries: components["schemas"]["JsonValue"][];
            missing_entry_ids?: string[];
        };
        BriefReadState: {
            agent_id: string;
            /** Format: int64 */
            event_head_seq: number;
            event_log_epoch: string;
            /** Format: int64 */
            oldest_retained_seq: number;
            /** Format: int64 */
            read_through_event_seq: number;
            reset_required: boolean;
            retention_gap: boolean;
            /** Format: int64 */
            revision: number;
            /** Format: int64 */
            unread_count: number;
            visibility_scope_id: string;
        };
        BriefReadStates: components["schemas"]["BriefReadState"][];
        /** BriefRecord */
        BriefRecord: {
            agent_id: string;
            attachments?: {
                kind: string;
                name: string;
                uri?: string | null;
                value?: unknown;
            }[] | null;
            citations?: {
                title?: string | null;
                url: string;
            }[] | null;
            /**
             * @default {
             *       "kind": "inline"
             *     }
             */
            content_source: {
                entry_id: string;
                /** @constant */
                kind: "transcript_entry";
                /**
                 * @default derived_from
                 * @enum {string}
                 */
                relation: "derived_from" | "finalizes" | "excerpt";
            } | {
                /** @constant */
                kind: "inline";
            };
            /** Format: date-time */
            created_at: string;
            /**
             * Format: uint64
             * @description Immutable linkage to the unique `brief_created` audit event committed
             *      in the same runtime DB transition as this record. `None` for records
             *      whose creating event cannot be identified (pre-linkage history or
             *      ambiguous backfill candidates).
             */
            created_event_seq?: number | null;
            finalizes_assistant_round_id?: string | null;
            id: string;
            /** @enum {string} */
            kind: "ack" | "result" | "failure";
            related_message_id?: string | null;
            related_task_id?: string | null;
            text: string;
            turn_id?: string | null;
            /** Format: uint64 */
            turn_index?: number | null;
            work_item_id?: string | null;
            /** @default agent_home */
            workspace_id: string;
        };
        /** @description Raw callback request body. JSON and text bodies are parsed; other content types are represented internally as base64 JSON. */
        CallbackBody: unknown;
        /** CancelTimerRequest */
        CancelTimerRequest: {
            /** @enum {string|null} */
            authority_class?: "operator_instruction" | "runtime_instruction" | "integration_signal" | "external_evidence" | null;
        };
        /** CheckSkillRequest */
        CheckSkillRequest: {
            name?: string | null;
        };
        /** @description Baseline request DTO schema. Per-field schemas will be tightened as HTTP envelope and DTO contracts stabilize. */
        CheckTemplateRequest: {
            [key: string]: unknown;
        };
        /** @enum {string} */
        ChildAgentWorkspaceMode: "inherit" | "worktree";
        /** @description Baseline request DTO schema. Per-field schemas will be tightened as HTTP envelope and DTO contracts stabilize. */
        ClearAgentModelRequest: {
            [key: string]: unknown;
        };
        /** @description Baseline request DTO schema. Per-field schemas will be tightened as HTTP envelope and DTO contracts stabilize. */
        ClearAgentTimezoneRequest: {
            [key: string]: unknown;
        };
        CommandTaskSpec: {
            /** @default false */
            accepts_input: boolean;
            cmd: string;
            login: boolean;
            /**
             * Format: uint64
             * @default null
             */
            max_output_tokens: number | null;
            /** @default null */
            shell: string | null;
            /** @default false */
            terminal_reentry: boolean;
            /** @default false */
            tty: boolean;
            /** @default null */
            workdir: string | null;
            /** Format: uint64 */
            yield_time_ms: number;
        };
        /** CompleteWorkItemRequest */
        CompleteWorkItemRequest: {
            /** @enum {string|null} */
            authority_class?: "operator_instruction" | "runtime_instruction" | "integration_signal" | "external_evidence" | null;
            /**
             * @description Declaration-based provenance supplied to a CLI launched by an agent.
             *
             *      These values describe the caller and its source activation, but are not
             *      authentication material. A local process can forge them.
             */
            invocation_context?: {
                caller_agent_id: string;
                /** @enum {string|null} */
                inherited_authority_class?: "operator_instruction" | "runtime_instruction" | "integration_signal" | "external_evidence" | null;
                source_activation_id?: string | null;
                source_task_id?: string | null;
                source_turn_id?: string | null;
                source_work_item_id?: string | null;
            } | null;
            report_text: string;
        };
        /** ConnectorBindingRemoveRequest */
        ConnectorBindingRemoveRequest: {
            /** @description Event names to remove. Empty removes the whole binding. */
            events: string[];
            /**
             * @description Tool names to remove; `*` clears the tool grant. Empty removes the
             *      whole binding.
             */
            tools: string[];
        };
        /** ConnectorBindingRemoveResponse */
        ConnectorBindingRemoveResponse: {
            agent_id: string;
            connector_id: string;
            unbound: boolean;
        };
        /** ConnectorBindingUpsertRequest */
        ConnectorBindingUpsertRequest: {
            /** @description Granted MCP event bindings with argument and delivery constraints. */
            events: {
                /**
                 * @description Advisory argument hints retained for compatibility and operator
                 *      inspection. They do not gate subscription admission or runtime
                 *      re-authorization; the event source's input schema decides which
                 *      arguments are required or valid.
                 */
                allowed_arguments?: {
                    [key: string]: unknown;
                };
                /** @description Allowed delivery modes for this grant. When empty, allows `poll` and `stream`. */
                allowed_delivery?: string[];
                event_name: string;
            }[];
            /**
             * @description Granted tool names; `*` grants every tool. Defaults to `["*"]` when
             *      both tools and events are empty.
             */
            tools: string[];
        };
        /** ConnectorBindingWriteResponse */
        ConnectorBindingWriteResponse: {
            agent_id: string;
            bound: boolean;
            connector_id: string;
        };
        /** CatalogListResponse */
        ConnectorCatalogListResponse: {
            connectors: {
                id: string;
                latest_version: string;
                name: string;
                protocol: string;
                summary: string;
                versions: {
                    args?: string[] | null;
                    auth_type: string;
                    base_url: string;
                    capabilities: string[];
                    command?: string | null;
                    config?: {
                        default?: string | null;
                        /** @description Declared child-process environment variable that receives this field's value. */
                        env: string;
                        name: string;
                        /**
                         * @description Whether this configuration field must have a value (explicit or default)
                         *      before launch approval and execution.
                         * @default false
                         */
                        required: boolean;
                        /**
                         * @description Allowed typed configuration field kinds for MCP stdio packages.
                         * @enum {string}
                         */
                        type: "string" | "integer" | "boolean" | "enum";
                        values?: string[];
                    }[] | null;
                    credentials?: {
                        /** @description Declared child-process environment variable that receives this secret value. */
                        env: string;
                        name: string;
                        /**
                         * @description Whether this credential slot must be populated before launch approval and
                         *      execution (defaults to `true`).
                         * @default true
                         */
                        required: boolean;
                        sensitive: boolean;
                    }[] | null;
                    /** @description Public projection of the closed declaration, never the credential store. */
                    http_auth?: {
                        auth_type: string;
                        headers: {
                            name: string;
                            template: string;
                        }[];
                        target: string;
                    } | null;
                    operations: {
                        method: string;
                        operation_id: string;
                        path: string;
                    }[];
                    permissions?: ("tools" | "resources" | "prompts")[] | null;
                    protocol: string;
                    transport?: string | null;
                    version: string;
                }[];
            }[];
            origin: string;
        };
        /** ConnectorDefinitionListResponse */
        ConnectorDefinitionListResponse: {
            instances: {
                /**
                 * @description Explicit launch approval state for MCP stdio package instances.
                 *      Omitted for non-MCP-package connectors.
                 */
                allow_launch?: boolean | null;
                /**
                 * Format: uint
                 * @default 0
                 */
                binding_count: number;
                /**
                 * Format: uint
                 * @default 0
                 */
                cached_event_count: number;
                /**
                 * Format: uint
                 * @default 0
                 */
                cached_tool_count: number;
                /** Format: uint64 */
                close_timeout_ms?: number | null;
                /** Format: uint64 */
                connect_timeout_ms?: number | null;
                connector_id: string;
                credential_profile?: string | null;
                description?: string | null;
                enabled: boolean;
                env_keys: string[];
                /** @default false */
                has_cached_catalog: boolean;
                /** Format: uint64 */
                idle_ttl_secs?: number | null;
                /** Format: uint64 */
                min_poll_interval_ms?: number | null;
                /** Format: uint64 */
                request_timeout_ms?: number | null;
                transport: string;
            }[];
        };
        /** ConnectorDefinitionRemoveResponse */
        ConnectorDefinitionRemoveResponse: {
            connector_id: string;
            removed: boolean;
            /** Format: uint */
            removed_bindings: number;
        };
        /** ConnectorDefinitionShowResponse */
        ConnectorDefinitionShowResponse: {
            bindings: {
                agent_id: string;
                events: {
                    allowed_argument_keys: string[];
                    /** @default {} */
                    allowed_arguments: {
                        [key: string]: unknown;
                    };
                    allowed_delivery: string[];
                    event_name: string;
                }[];
                tools: string[];
            }[];
            /** @description Locally cached tool/event catalog summary from `$HOLON_HOME/connectors/<id>/manifest.json`. */
            catalog?: {
                events: {
                    description?: string | null;
                    name: string;
                }[];
                events_enumerated: boolean;
                server_name?: string | null;
                server_version?: string | null;
                synced: boolean;
                synced_at?: string | null;
                tools: {
                    description?: string | null;
                    name: string;
                }[];
            } | null;
            /**
             * @description Full editable connector definition (including `env` verbatim for
             *      authenticated control-plane operators).
             */
            definition: {
                /** Format: uint64 */
                close_timeout_ms?: number | null;
                /** Format: uint64 */
                connect_timeout_ms?: number | null;
                /** @description Optional Holon credential profile ID in `$HOLON_HOME/credentials.json`. */
                credential_profile?: string | null;
                description?: string | null;
                /** @default true */
                enabled: boolean;
                /**
                 * @description Child environment overrides for `stdio` plugins. Values may reference
                 *      `{{secret}}`, `{{username}}`, `{{password}}`, or `{{field}}` from the
                 *      bound Holon credential profile. Never exposed to agent shells.
                 */
                env?: {
                    [key: string]: string;
                };
                /**
                 * @description Optional exclusive resource conflict keys forwarded to `uxc_mcp::McpSessionPolicy`.
                 *      When another pooled session holds an overlapping key, it is evicted before connecting.
                 */
                exclusive_keys?: string[];
                /**
                 * Format: uint64
                 * @description Optional idle TTL in seconds for pooled MCP tool sessions.
                 *      `None` or `Some(0)` disables pooling and preserves short-lived
                 *      `connect -> call -> close` behavior (default).
                 */
                idle_ttl_secs?: number | null;
                /** Format: uint64 */
                min_poll_interval_ms?: number | null;
                /** Format: uint64 */
                request_timeout_ms?: number | null;
                /**
                 * @description Isolation scope for pooled MCP tool sessions (`per_agent` by default, or `shared`).
                 * @enum {string|null}
                 */
                session_scope?: "per_agent" | "shared" | null;
            } & ({
                args?: string[];
                program: string;
                /** @constant */
                transport: "stdio";
            } | {
                /** @constant */
                transport: "streamable_http";
                url: string;
            } | {
                headers?: {
                    [key: string]: string;
                };
                schema_url?: string | null;
                /** @constant */
                transport: "openapi";
                url: string;
            } | {
                /** @constant */
                transport: "graphql";
                url: string;
            } | {
                schema_url?: string | null;
                /** @constant */
                transport: "jsonrpc";
                url: string;
            } | {
                /**
                 * @description Explicit operator approval to launch the declared local stdio
                 *      command of an MCP package instance. Defaults to false: browsing,
                 *      installing, and configuring never launch the command. Must stay
                 *      false for OpenAPI packages.
                 */
                allow_launch?: boolean;
                /**
                 * @description Typed configuration values for MCP stdio packages, validated
                 *      against the package manifest. Must stay empty for OpenAPI packages.
                 */
                config?: {
                    [key: string]: string;
                };
                /** @description Connector package id from the catalog. */
                id: string;
                /**
                 * @description Protocol of the pinned package (`openapi3` or `mcp`). Omitted on
                 *      legacy stage-2 OpenAPI instances (treated as `openapi3`).
                 * @enum {string|null}
                 */
                protocol?: "openapi3" | "mcp" | null;
                /**
                 * @description Origin of an installed connector package under
                 *      `$HOLON_HOME/connector-packages/`. The install path decides the source;
                 *      a manifest never declares its own origin (stage 2 of #5351).
                 * @enum {string}
                 */
                source: "official" | "custom";
                /** @constant */
                transport: "package";
                /**
                 * @description Exact locked package version; upgrades and rollbacks switch this
                 *      only through an explicit, confirmed configuration transaction.
                 */
                version: string;
            });
            instance: {
                /**
                 * @description Explicit launch approval state for MCP stdio package instances.
                 *      Omitted for non-MCP-package connectors.
                 */
                allow_launch?: boolean | null;
                /**
                 * Format: uint
                 * @default 0
                 */
                binding_count: number;
                /**
                 * Format: uint
                 * @default 0
                 */
                cached_event_count: number;
                /**
                 * Format: uint
                 * @default 0
                 */
                cached_tool_count: number;
                /** Format: uint64 */
                close_timeout_ms?: number | null;
                /** Format: uint64 */
                connect_timeout_ms?: number | null;
                connector_id: string;
                credential_profile?: string | null;
                description?: string | null;
                enabled: boolean;
                env_keys: string[];
                /** @default false */
                has_cached_catalog: boolean;
                /** Format: uint64 */
                idle_ttl_secs?: number | null;
                /** Format: uint64 */
                min_poll_interval_ms?: number | null;
                /** Format: uint64 */
                request_timeout_ms?: number | null;
                transport: string;
            };
            /** @description Secret-free launch preview for MCP stdio package instances. */
            launch_preview?: {
                allow_launch: boolean;
                args: string[];
                command: string;
                config_mappings: {
                    configured: boolean;
                    effective_value?: string | null;
                    env: string;
                    name: string;
                    required: boolean;
                    /**
                     * @description Allowed typed configuration field kinds for MCP stdio packages.
                     * @enum {string}
                     */
                    type: "string" | "integer" | "boolean" | "enum";
                }[];
                credential_mappings: {
                    credential_profile?: string | null;
                    env: string;
                    name: string;
                    required: boolean;
                }[];
                execution_warning: string;
                origin: string;
                package_id: string;
                permissions: ("tools" | "resources" | "prompts")[];
                source: string;
                version: string;
            } | null;
            /**
             * @description Diagnostic error when an MCP stdio package instance cannot produce a
             *      launch preview (for example a corrupted or legacy `plugin` package that
             *      must be reinstalled).
             */
            launch_preview_error?: string | null;
        };
        /** ConnectorDefinitionWriteResponse */
        ConnectorDefinitionWriteResponse: {
            /**
             * @description Explicit launch approval state for MCP stdio package instances.
             *      Omitted for non-MCP-package connectors.
             */
            allow_launch?: boolean | null;
            /**
             * Format: uint
             * @default 0
             */
            binding_count: number;
            /**
             * Format: uint
             * @default 0
             */
            cached_event_count: number;
            /**
             * Format: uint
             * @default 0
             */
            cached_tool_count: number;
            /** Format: uint64 */
            close_timeout_ms?: number | null;
            /** Format: uint64 */
            connect_timeout_ms?: number | null;
            connector_id: string;
            credential_profile?: string | null;
            description?: string | null;
            enabled: boolean;
            env_keys: string[];
            /** @default false */
            has_cached_catalog: boolean;
            /** Format: uint64 */
            idle_ttl_secs?: number | null;
            /** Format: uint64 */
            min_poll_interval_ms?: number | null;
            /** Format: uint64 */
            request_timeout_ms?: number | null;
            transport: string;
        };
        /** ConnectorEnabledRequest */
        ConnectorEnabledRequest: {
            enabled: boolean;
        };
        /** ConnectorInstanceConfigFile */
        ConnectorInstanceConfigFile: {
            /** Format: uint64 */
            close_timeout_ms?: number | null;
            /** Format: uint64 */
            connect_timeout_ms?: number | null;
            /** @description Optional Holon credential profile ID in `$HOLON_HOME/credentials.json`. */
            credential_profile?: string | null;
            description?: string | null;
            /** @default true */
            enabled: boolean;
            /**
             * @description Child environment overrides for `stdio` plugins. Values may reference
             *      `{{secret}}`, `{{username}}`, `{{password}}`, or `{{field}}` from the
             *      bound Holon credential profile. Never exposed to agent shells.
             */
            env?: {
                [key: string]: string;
            };
            /**
             * @description Optional exclusive resource conflict keys forwarded to `uxc_mcp::McpSessionPolicy`.
             *      When another pooled session holds an overlapping key, it is evicted before connecting.
             */
            exclusive_keys?: string[];
            /**
             * Format: uint64
             * @description Optional idle TTL in seconds for pooled MCP tool sessions.
             *      `None` or `Some(0)` disables pooling and preserves short-lived
             *      `connect -> call -> close` behavior (default).
             */
            idle_ttl_secs?: number | null;
            /** Format: uint64 */
            min_poll_interval_ms?: number | null;
            /** Format: uint64 */
            request_timeout_ms?: number | null;
            /**
             * @description Isolation scope for pooled MCP tool sessions (`per_agent` by default, or `shared`).
             * @enum {string|null}
             */
            session_scope?: "per_agent" | "shared" | null;
        } & ({
            args?: string[];
            program: string;
            /** @constant */
            transport: "stdio";
        } | {
            /** @constant */
            transport: "streamable_http";
            url: string;
        } | {
            headers?: {
                [key: string]: string;
            };
            schema_url?: string | null;
            /** @constant */
            transport: "openapi";
            url: string;
        } | {
            /** @constant */
            transport: "graphql";
            url: string;
        } | {
            schema_url?: string | null;
            /** @constant */
            transport: "jsonrpc";
            url: string;
        } | {
            /**
             * @description Explicit operator approval to launch the declared local stdio
             *      command of an MCP package instance. Defaults to false: browsing,
             *      installing, and configuring never launch the command. Must stay
             *      false for OpenAPI packages.
             */
            allow_launch?: boolean;
            /**
             * @description Typed configuration values for MCP stdio packages, validated
             *      against the package manifest. Must stay empty for OpenAPI packages.
             */
            config?: {
                [key: string]: string;
            };
            /** @description Connector package id from the catalog. */
            id: string;
            /**
             * @description Protocol of the pinned package (`openapi3` or `mcp`). Omitted on
             *      legacy stage-2 OpenAPI instances (treated as `openapi3`).
             * @enum {string|null}
             */
            protocol?: "openapi3" | "mcp" | null;
            /**
             * @description Origin of an installed connector package under
             *      `$HOLON_HOME/connector-packages/`. The install path decides the source;
             *      a manifest never declares its own origin (stage 2 of #5351).
             * @enum {string}
             */
            source: "official" | "custom";
            /** @constant */
            transport: "package";
            /**
             * @description Exact locked package version; upgrades and rollbacks switch this
             *      only through an explicit, confirmed configuration transaction.
             */
            version: string;
        });
        /** ConnectorLaunchApprovalRequest */
        ConnectorLaunchApprovalRequest: {
            allow_launch: boolean;
        };
        /** PackageExportResponse */
        ConnectorPackageExportResponse: {
            files: {
                /**
                 * @description File bytes, base64-encoded. Declarative content only: no credential
                 *      material, profiles, grants, or bindings are ever exported.
                 */
                bytes: string;
                /** @description Version-local file path inside the package. */
                path: string;
            }[];
            id: string;
            source: string;
            version: string;
        };
        /** PackageImportRequest */
        ConnectorPackageImportRequest: {
            /**
             * @description Auth the package requires: `none` or `bearer` (custom packages only).
             * @default none
             */
            authType: string;
            /** @description Base URL the imported connector targets. */
            baseUrl: string;
            /** @description Import a pasted document (full text). */
            document?: string | null;
            /** @description Import the document from a host-local file path. */
            file?: string | null;
            id: string;
            /**
             * @description Display name recorded in the package; defaults to the document's
             *      `info.title`.
             */
            name?: string | null;
            /** @description Short summary; defaults to the document's `info.description`. */
            summary?: string | null;
            /**
             * @description Import from an anonymous HTTPS (or loopback HTTP) URL. Redirects are
             *      never followed; sensitive URL parameters are never persisted.
             */
            url?: string | null;
            version: string;
        };
        /**
         * PackageImportResponse
         * @description Summary row for `list installed` responses.
         */
        ConnectorPackageImportResponse: {
            auth_type: string;
            base_url: string;
            capabilities: string[];
            /** Format: uint */
            files: number;
            /** @description Public projection of the closed declaration, never the credential store. */
            http_auth?: {
                auth_type: string;
                headers: {
                    name: string;
                    template: string;
                }[];
                target: string;
            } | null;
            id: string;
            /** Format: date-time */
            installed_at?: string | null;
            /** @description Present when the directory exists but its lock is unreadable. */
            lock_error?: string | null;
            /** @description Protocol-specific declarative metadata for an `mcp` + `stdio` package. */
            mcp?: {
                /** @description Literal argv elements passed verbatim without shell parsing or interpolation. */
                args: string[];
                /** @description Literal executable name or path launched directly without a shell. */
                command: string;
                config?: {
                    default?: string | null;
                    /** @description Declared child-process environment variable that receives this field's value. */
                    env: string;
                    name: string;
                    /**
                     * @description Whether this configuration field must have a value (explicit or default)
                     *      before launch approval and execution.
                     * @default false
                     */
                    required: boolean;
                    /**
                     * @description Allowed typed configuration field kinds for MCP stdio packages.
                     * @enum {string}
                     */
                    type: "string" | "integer" | "boolean" | "enum";
                    values?: string[];
                }[];
                credentials?: {
                    /** @description Declared child-process environment variable that receives this secret value. */
                    env: string;
                    name: string;
                    /**
                     * @description Whether this credential slot must be populated before launch approval and
                     *      execution (defaults to `true`).
                     * @default true
                     */
                    required: boolean;
                    sensitive: boolean;
                }[];
                permissions?: ("tools" | "resources" | "prompts")[];
                transport: string;
            } | null;
            name: string;
            /** @description `installed` or `already_present` (same content; idempotent). */
            outcome: string;
            protocol: string;
            source: string;
            summary: string;
            version: string;
        };
        /** PackageInstallRequest */
        ConnectorPackageInstallRequest: {
            id: string;
            /** @description Exact version; defaults to the latest catalog version. */
            version?: string | null;
        };
        /**
         * PackageInstallResponse
         * @description Summary row for `list installed` responses.
         */
        ConnectorPackageInstallResponse: {
            auth_type: string;
            base_url: string;
            capabilities: string[];
            /** Format: uint */
            files: number;
            /** @description Public projection of the closed declaration, never the credential store. */
            http_auth?: {
                auth_type: string;
                headers: {
                    name: string;
                    template: string;
                }[];
                target: string;
            } | null;
            id: string;
            /** Format: date-time */
            installed_at?: string | null;
            /** @description Present when the directory exists but its lock is unreadable. */
            lock_error?: string | null;
            /** @description Protocol-specific declarative metadata for an `mcp` + `stdio` package. */
            mcp?: {
                /** @description Literal argv elements passed verbatim without shell parsing or interpolation. */
                args: string[];
                /** @description Literal executable name or path launched directly without a shell. */
                command: string;
                config?: {
                    default?: string | null;
                    /** @description Declared child-process environment variable that receives this field's value. */
                    env: string;
                    name: string;
                    /**
                     * @description Whether this configuration field must have a value (explicit or default)
                     *      before launch approval and execution.
                     * @default false
                     */
                    required: boolean;
                    /**
                     * @description Allowed typed configuration field kinds for MCP stdio packages.
                     * @enum {string}
                     */
                    type: "string" | "integer" | "boolean" | "enum";
                    values?: string[];
                }[];
                credentials?: {
                    /** @description Declared child-process environment variable that receives this secret value. */
                    env: string;
                    name: string;
                    /**
                     * @description Whether this credential slot must be populated before launch approval and
                     *      execution (defaults to `true`).
                     * @default true
                     */
                    required: boolean;
                    sensitive: boolean;
                }[];
                permissions?: ("tools" | "resources" | "prompts")[];
                transport: string;
            } | null;
            name: string;
            /** @description `installed` or `already_present` (same digests; idempotent). */
            outcome: string;
            protocol: string;
            source: string;
            summary: string;
            version: string;
        };
        /** PackageListResponse */
        ConnectorPackageListResponse: {
            packages: {
                auth_type: string;
                base_url: string;
                capabilities: string[];
                /** Format: uint */
                files: number;
                /** @description Public projection of the closed declaration, never the credential store. */
                http_auth?: {
                    auth_type: string;
                    headers: {
                        name: string;
                        template: string;
                    }[];
                    target: string;
                } | null;
                id: string;
                /** Format: date-time */
                installed_at?: string | null;
                /** @description Present when the directory exists but its lock is unreadable. */
                lock_error?: string | null;
                /** @description Protocol-specific declarative metadata for an `mcp` + `stdio` package. */
                mcp?: {
                    /** @description Literal argv elements passed verbatim without shell parsing or interpolation. */
                    args: string[];
                    /** @description Literal executable name or path launched directly without a shell. */
                    command: string;
                    config?: {
                        default?: string | null;
                        /** @description Declared child-process environment variable that receives this field's value. */
                        env: string;
                        name: string;
                        /**
                         * @description Whether this configuration field must have a value (explicit or default)
                         *      before launch approval and execution.
                         * @default false
                         */
                        required: boolean;
                        /**
                         * @description Allowed typed configuration field kinds for MCP stdio packages.
                         * @enum {string}
                         */
                        type: "string" | "integer" | "boolean" | "enum";
                        values?: string[];
                    }[];
                    credentials?: {
                        /** @description Declared child-process environment variable that receives this secret value. */
                        env: string;
                        name: string;
                        /**
                         * @description Whether this credential slot must be populated before launch approval and
                         *      execution (defaults to `true`).
                         * @default true
                         */
                        required: boolean;
                        sensitive: boolean;
                    }[];
                    permissions?: ("tools" | "resources" | "prompts")[];
                    transport: string;
                } | null;
                name: string;
                protocol: string;
                source: string;
                summary: string;
                version: string;
            }[];
        };
        /** PackageSwitchRequest */
        ConnectorPackageSwitchRequest: {
            /**
             * @description Item-by-item confirmation of new operations an existing binding
             *      would cover after the switch (wildcard or pre-issued exact grants).
             * @default []
             */
            allow_operations: string[];
            /**
             * @description Optional updated typed config map for MCP stdio packages.
             * @default null
             */
            config: {
                [key: string]: string;
            } | null;
            /**
             * @description Without `confirm` the request is a plan: it stages and verifies the
             *      target and returns the diff plus required confirmations, changing
             *      nothing. With `confirm` it commits the switch atomically.
             * @default false
             */
            confirm: boolean;
            /**
             * @description Required for MCP packages when the declared command or args change;
             *      must equal the target version's exact `args` array.
             * @default null
             */
            confirm_args: string[] | null;
            /** @description Optional assertion of the new auth type for older clients. */
            confirm_auth?: string | null;
            /**
             * @description Required for MCP packages when command/args, credential mapping, or
             *      permissions change while agent bindings exist; must enumerate every
             *      affected agent_id.
             * @default []
             */
            confirm_bindings: string[];
            /**
             * @description Required for MCP packages when the declared command or args change;
             *      must equal the target version's exact `command`.
             * @default null
             */
            confirm_command: string | null;
            /**
             * @description Required for MCP packages when declared credential slots or env
             *      mappings change.
             * @default false
             */
            confirm_credentials: boolean;
            /**
             * @description Required for MCP packages when requested permissions change; must
             *      enumerate the target version's permission set.
             * @default []
             */
            confirm_permissions: string[];
            /** @description Optional assertion of the new base URL for older clients. */
            confirm_target?: string | null;
            /**
             * @description Credential profile to use when the new package requires auth
             *      and the instance has no profile yet (or to replace the profile).
             */
            credential?: string | null;
            /**
             * @description Upgrade only: switch to the latest catalog version.
             * @default false
             */
            latest: boolean;
            /**
             * @description Target version. Upgrade: optional when `latest` is true. Rollback:
             *      required; the target must already be installed locally.
             */
            to?: string | null;
        };
        /**
         * PackageSwitchResponse
         * @description Difference between the current and target package of one connector
         *      instance, including the effect on effective bindings.
         */
        ConnectorPackageSwitchResponse: {
            /** @description Full declaration change, including same-type changes (OpenAPI). */
            auth_change?: {
                from: string;
                to: string;
            } | null;
            /** @description Bindings that reference this instance (agent id and grant summary). */
            bindings: {
                agent_id: string;
                tools: string[];
                wildcard: boolean;
            }[];
            /** @description Declared stdio command or args change, if any (MCP stdio packages). */
            command_change?: {
                from_args: string[];
                from_command: string;
                to_args: string[];
                to_command: string;
            } | null;
            /** @description False for a plan (nothing changed); true for a committed switch. */
            committed: boolean;
            /** @description Declared typed MCP config schema change, if any. */
            config_change?: {
                added: string[];
                changed: string[];
                removed: string[];
            } | null;
            /** @description Present on plans: what a follow-up confirmed request must carry. */
            confirmations_required?: {
                /** @description Enumerate exactly these operation ids in `allow_operations`. */
                allow_operations: string[];
                /** @description Pass `confirm_auth` equal to the new auth type. */
                auth: boolean;
                /** @description Enumerate these affected agent_ids in `confirm_bindings`. */
                bindings?: string[];
                /**
                 * @description Pass `confirm_command` and `confirm_args` matching the target's exact
                 *      command and args array.
                 */
                command?: boolean;
                /** @description Pass `credential` with a compatible profile id. */
                credential: boolean;
                /** @description Pass `confirm_credentials: true` to confirm credential mapping changes. */
                credentials?: boolean;
                /** @description Enumerate these permissions in `confirm_permissions`. */
                permissions?: string[];
                /** @description Pass `confirm_target` equal to the new base URL. */
                target: boolean;
            } | null;
            connector_id: string;
            /** @description Declared MCP credential slot or env mapping change, if any. */
            credential_slots_change?: {
                added: string[];
                from: string[];
                mapping_changed: boolean;
                removed: string[];
                to: string[];
            } | null;
            /** @description Public projection of the closed declaration, never the credential store. */
            from_http?: {
                auth_type: string;
                headers: {
                    name: string;
                    template: string;
                }[];
                target: string;
            } | null;
            from_version: string;
            /** @description Currently granted operation ids that no longer exist in the target. */
            grants_becoming_inert: string[];
            /**
             * @description New operations that an existing binding would already cover after
             *      the switch: wildcard grants, or exact grants issued earlier for the
             *      same operation id. Each must be confirmed item by item.
             */
            newly_covered_operations: string[];
            operations_added: {
                method: string;
                /** @description `parameters` array (or null) for change detection. */
                parameters: unknown;
                path: string;
                /** @description `requestBody` object (or null) for change detection. */
                request_body: unknown;
            }[];
            operations_changed: {
                /**
                 * @description Fields whose JSON value differs: `method`, `path`, `parameters`,
                 *      `request_body`.
                 */
                fields: string[];
                /** @description Operation facts in the current package version. */
                from: {
                    method: string;
                    /** @description `parameters` array (or null) for change detection. */
                    parameters: unknown;
                    path: string;
                    /** @description `requestBody` object (or null) for change detection. */
                    request_body: unknown;
                };
                operation_id: string;
                /** @description Operation facts in the target package version. */
                to: {
                    method: string;
                    /** @description `parameters` array (or null) for change detection. */
                    parameters: unknown;
                    path: string;
                    /** @description `requestBody` object (or null) for change detection. */
                    request_body: unknown;
                };
            }[];
            operations_removed: {
                method: string;
                /** @description `parameters` array (or null) for change detection. */
                parameters: unknown;
                path: string;
                /** @description `requestBody` object (or null) for change detection. */
                request_body: unknown;
            }[];
            /** @description Requested MCP permissions change, if any (MCP stdio packages). */
            permissions_change?: {
                added: string[];
                from: string[];
                removed: string[];
                to: string[];
            } | null;
            /** @description Target address change, if any (OpenAPI packages). */
            target_change?: {
                from: string;
                to: string;
            } | null;
            /** @description Public projection of the closed declaration, never the credential store. */
            to_http?: {
                auth_type: string;
                headers: {
                    name: string;
                    template: string;
                }[];
                target: string;
            } | null;
            to_version: string;
        };
        /** PackageUninstallResponse */
        ConnectorPackageUninstallResponse: {
            id: string;
            removed: boolean;
            source: string;
            version: string;
        };
        /** ConnectorSyncRequest */
        ConnectorSyncRequest: {
            /**
             * @description Restrict the sync to one connector; omit to sync every enabled
             *      connector.
             */
            connector_id?: string | null;
        };
        /** ConnectorSyncResponse */
        ConnectorSyncResponse: {
            instances: {
                connector_id: string;
                /** @description Operations the schema sync skipped, keyed by operation. */
                skipped_operations?: {
                    [key: string]: string;
                } | null;
                synced: boolean;
            }[];
        };
        /** ControlAgentEnqueueRequest */
        ControlAgentEnqueueRequest: {
            /** @enum {string|null} */
            authority_class?: "operator_instruction" | "runtime_instruction" | "integration_signal" | "external_evidence" | null;
            /**
             * @description Declaration-based provenance supplied to a CLI launched by an agent.
             *
             *      These values describe the caller and its source activation, but are not
             *      authentication material. A local process can forge them.
             */
            invocation_context?: {
                caller_agent_id: string;
                /** @enum {string|null} */
                inherited_authority_class?: "operator_instruction" | "runtime_instruction" | "integration_signal" | "external_evidence" | null;
                source_activation_id?: string | null;
                source_task_id?: string | null;
                source_turn_id?: string | null;
                source_work_item_id?: string | null;
            } | null;
            /** @enum {string|null} */
            priority?: "interject" | "next" | "normal" | "background" | null;
            text: string;
        };
        /** ControlAgentInvokeRequest */
        ControlAgentInvokeRequest: {
            /** @enum {string|null} */
            authority_class?: "operator_instruction" | "runtime_instruction" | "integration_signal" | "external_evidence" | null;
            initial_message: string;
            /**
             * @description Declaration-based provenance supplied to a CLI launched by an agent.
             *
             *      These values describe the caller and its source activation, but are not
             *      authentication material. A local process can forge them.
             */
            invocation_context?: {
                caller_agent_id: string;
                /** @enum {string|null} */
                inherited_authority_class?: "operator_instruction" | "runtime_instruction" | "integration_signal" | "external_evidence" | null;
                source_activation_id?: string | null;
                source_task_id?: string | null;
                source_turn_id?: string | null;
                source_work_item_id?: string | null;
            } | null;
            target: {
                agent_id: string;
                /** @constant */
                kind: "existing_agent";
                /** Format: uint64 */
                reply_timeout_ms?: number | null;
            } | {
                execution_driver?: {
                    harness_profile?: string | null;
                    kind: string;
                    model?: string | null;
                    role?: string | null;
                } | null;
                /** @constant */
                kind: "new_subagent";
                model?: {
                    allow_fallback?: boolean | null;
                    /** Format: uint32 */
                    max_output_tokens?: number | null;
                    model: string;
                    provider: string;
                    reasoning_effort?: string | null;
                    /** Format: double */
                    temperature?: number | null;
                } | null;
                name?: string | null;
                template?: string | null;
                /**
                 * @default inherit
                 * @enum {string}
                 */
                workspace_mode: "inherit" | "worktree";
            };
        };
        /** ControlAgentSendMessageRequest */
        ControlAgentSendMessageRequest: {
            /** @enum {string|null} */
            authority_class?: "operator_instruction" | "runtime_instruction" | "integration_signal" | "external_evidence" | null;
            correlation_id?: string | null;
            /** @default false */
            forward: boolean;
            idempotency_key?: string | null;
            /**
             * @description Declaration-based provenance supplied to a CLI launched by an agent.
             *
             *      These values describe the caller and its source activation, but are not
             *      authentication material. A local process can forge them.
             */
            invocation_context?: {
                caller_agent_id: string;
                /** @enum {string|null} */
                inherited_authority_class?: "operator_instruction" | "runtime_instruction" | "integration_signal" | "external_evidence" | null;
                source_activation_id?: string | null;
                source_task_id?: string | null;
                source_turn_id?: string | null;
                source_work_item_id?: string | null;
            } | null;
            message: string;
            reply_context_id?: string | null;
            target_agent_id: string;
        };
        ControlPromptAttachment: components["schemas"]["ControlPromptImageAttachment"] | components["schemas"]["ControlPromptFileAttachment"];
        ControlPromptFileAttachment: {
            data_base64: string;
            /**
             * @description discriminator enum property added by openapi-typescript
             * @enum {string}
             */
            kind: "file";
            media_type: string;
            name?: string | null;
        };
        ControlPromptImageAttachment: {
            data_base64: string;
            /**
             * @description discriminator enum property added by openapi-typescript
             * @enum {string}
             */
            kind: "image";
            media_type: string;
            name?: string | null;
        };
        /** ControlPromptRequest */
        ControlPromptRequest: {
            /** @default [] */
            attachments: components["schemas"]["ControlPromptAttachment"][];
            /**
             * @description Stable caller-generated identity used to safely retry a prompt after
             *      the client loses the HTTP response. Older clients may omit it.
             * @default null
             */
            client_request_id: string | null;
            /**
             * Format: uint64
             * @description Reject stale conversation pages after an agent ID is recreated.
             */
            expected_incarnation?: number | null;
            text: string;
            /** @default null */
            work_item_id: string | null;
        };
        /** @description Baseline request DTO schema. Per-field schemas will be tightened as HTTP envelope and DTO contracts stabilize. */
        ControlRequest: {
            [key: string]: unknown;
        };
        /** @description Baseline request DTO schema. Per-field schemas will be tightened as HTTP envelope and DTO contracts stabilize. */
        ControlWakeRequest: {
            [key: string]: unknown;
        };
        /** ConversationActivityResponse */
        ConversationActivityResponse: {
            activities: ({
                id: string;
                key: {
                    activity_id: string;
                    /** Format: uint64 */
                    event_seq: number;
                };
                /** @constant */
                kind: "operator";
                /** Format: uint64 */
                revision: number;
                summary: string;
            } | {
                id: string;
                key: {
                    activity_id: string;
                    /** Format: uint64 */
                    event_seq: number;
                };
                /** @constant */
                kind: "assistant";
                /** Format: uint64 */
                revision: number;
                summary: string;
            } | {
                id: string;
                key: {
                    activity_id: string;
                    /** Format: uint64 */
                    event_seq: number;
                };
                /** @constant */
                kind: "tool";
                /** Format: uint64 */
                revision: number;
                summary: string;
            } | {
                id: string;
                key: {
                    activity_id: string;
                    /** Format: uint64 */
                    event_seq: number;
                };
                /** @constant */
                kind: "wait";
                /** Format: uint64 */
                revision: number;
                summary: string;
            } | {
                id: string;
                key: {
                    activity_id: string;
                    /** Format: uint64 */
                    event_seq: number;
                };
                /** @constant */
                kind: "error";
                /** Format: uint64 */
                revision: number;
                summary: string;
            } | {
                dispatch_reason: string;
                /** Format: uint64 */
                duration_ms?: number | null;
                failure_kind?: string | null;
                id: string;
                key: {
                    activity_id: string;
                    /** Format: uint64 */
                    event_seq: number;
                };
                /** @constant */
                kind: "model_request";
                model_ref: string;
                provider: string;
                /** Format: uint64 */
                revision: number;
                /** @description Bounded, credential-free status of one model request. */
                status: ("in_flight" | "succeeded" | "failed" | "aborted") | "unfinished";
                summary: string;
            } | {
                from_model_ref: string;
                from_provider: string;
                id: string;
                key: {
                    activity_id: string;
                    /** Format: uint64 */
                    event_seq: number;
                };
                /** @constant */
                kind: "model_switch";
                reason_category: string;
                /** Format: uint64 */
                revision: number;
                summary: string;
                to_model_ref: string;
                to_provider: string;
            })[];
            coverage: {
                /** @constant */
                kind: "complete";
            } | {
                /** @constant */
                kind: "partial";
                /** @enum {string} */
                reason: "retention_gap" | "legacy_ownership" | "unknown_activity_type" | "missing_canonical_linkage" | "content_deleted";
            } | {
                /** @constant */
                kind: "unavailable";
                /** @enum {string} */
                reason: "retention_gap" | "legacy_ownership" | "unknown_activity_type" | "missing_canonical_linkage" | "content_deleted";
            } | {
                /** @constant */
                kind: "unknown";
            };
            /** Format: uint64 */
            detail_revision: number;
            /** Format: uint64 */
            event_head_seq: number;
            event_log_epoch: string;
            has_more: boolean;
            next_before_cursor?: string | null;
            /** Format: uint64 */
            oldest_retained_seq: number;
            /** Format: uint32 */
            query_version: number;
            runtime_id: string;
            /** Format: uint32 */
            schema_version: number;
            snapshot_cursor: string;
            /** Format: uint64 */
            snapshot_through_seq: number;
            turn: {
                attention?: ({
                    /** @constant */
                    kind: "failed";
                    /** @enum {string} */
                    outcome: "completed" | "aborted" | "interrupted" | "baseline_over_budget" | "deferred_to_fallback" | "provider_failed_needs_recovery";
                } | {
                    /** @constant */
                    kind: "interrupted";
                } | {
                    /** @constant */
                    kind: "waiting";
                }) | null;
                brief_ids: string[];
                /** Format: date-time */
                completed_at?: string | null;
                /**
                 * @description True when the turn's conversation content was deleted. The summary then
                 *      carries identity, timing, and execution outcome only; inputs and brief
                 *      ids are empty and must not be rehydrated from any source.
                 * @default false
                 */
                content_deleted: boolean;
                detail_coverage: {
                    /** @constant */
                    kind: "complete";
                } | {
                    /** @constant */
                    kind: "partial";
                    /** @enum {string} */
                    reason: "retention_gap" | "legacy_ownership" | "unknown_activity_type" | "missing_canonical_linkage" | "content_deleted";
                } | {
                    /** @constant */
                    kind: "unavailable";
                    /** @enum {string} */
                    reason: "retention_gap" | "legacy_ownership" | "unknown_activity_type" | "missing_canonical_linkage" | "content_deleted";
                } | {
                    /** @constant */
                    kind: "unknown";
                };
                /** Format: uint64 */
                duration_ms?: number | null;
                execution: {
                    /** @constant */
                    kind: "active";
                } | {
                    /** @constant */
                    kind: "terminal";
                    /** @enum {string} */
                    outcome: "completed" | "aborted" | "interrupted" | "baseline_over_budget" | "deferred_to_fallback" | "provider_failed_needs_recovery";
                };
                inputs: {
                    activity_key?: {
                        activity_id: string;
                        /** Format: uint64 */
                        event_seq: number;
                    } | null;
                    /** @description Operator display name snapshotted in the canonical message origin. */
                    actor_display_name?: string | null;
                    /** @default false */
                    interjected: boolean;
                    message_id: string;
                    /** @enum {string|null} */
                    presentation_class?: "operator" | "task" | "external" | "timer" | "internal" | "system" | "operational" | null;
                    preview: string;
                    /** @description Runtime task evidence, independently projected from any assistant response. */
                    task_result?: {
                        preview: string;
                        response_message_id?: string | null;
                        /** @description True only when durable turn provenance identifies a runtime-only result. */
                        runtime_only?: boolean | null;
                        /** @enum {string} */
                        status: "queued" | "running" | "cancelling" | "completed" | "failed" | "cancelled" | "interrupted";
                        summary?: string | null;
                        task_id: string;
                    } | null;
                }[];
                /** @default false */
                inputs_truncated: boolean;
                key: {
                    turn_id: string;
                    /** Format: uint64 */
                    turn_index: number;
                };
                /** @enum {string} */
                presentation_class: "operator" | "task" | "external" | "timer" | "internal" | "system" | "operational";
                result: {
                    /** @constant */
                    kind: "pending";
                } | {
                    /** @constant */
                    kind: "available";
                } | {
                    /** @constant */
                    kind: "none";
                    reason: {
                        /** @constant */
                        kind: "reducer_only";
                        reason: string;
                    } | {
                        /** @constant */
                        kind: "aborted";
                    } | {
                        /** @constant */
                        kind: "interrupted";
                    } | {
                        /** @constant */
                        kind: "tool_only_wait";
                    };
                } | {
                    /** @constant */
                    kind: "unavailable";
                    /** @enum {string} */
                    reason: "missing_canonical_linkage" | "retention_gap" | "legacy_coverage";
                    retryable: boolean;
                } | {
                    /** @constant */
                    kind: "deleted";
                };
                /** Format: uint64 */
                revision: number;
                settled: boolean;
                /** Format: date-time */
                started_at: string;
                turn_id: string;
            };
            visibility_scope_id: string;
        };
        /** ConversationLocateRequest */
        ConversationLocateRequest: {
            /** Format: uint */
            limit?: number | null;
            source_ref: string;
        };
        /** ConversationLocateResponse */
        ConversationLocateResponse: {
            agent_id: string;
            event_log_epoch: string;
            /** Format: uint32 */
            query_version: number;
            reason?: string | null;
            runtime_id: string;
            /** Format: uint32 */
            schema_version: number;
            source_ref: string;
            status: string;
            target?: ({
                activity_id?: string | null;
                /** @constant */
                kind: "input_message";
                message_id: string;
                turn_id?: string | null;
            } | {
                brief_id: string;
                /** @constant */
                kind: "brief";
                turn_id?: string | null;
            }) | null;
            visibility_scope_id: string;
            window?: {
                active_turns: {
                    attention?: ({
                        /** @constant */
                        kind: "failed";
                        /** @enum {string} */
                        outcome: "completed" | "aborted" | "interrupted" | "baseline_over_budget" | "deferred_to_fallback" | "provider_failed_needs_recovery";
                    } | {
                        /** @constant */
                        kind: "interrupted";
                    } | {
                        /** @constant */
                        kind: "waiting";
                    }) | null;
                    brief_ids: string[];
                    /** Format: date-time */
                    completed_at?: string | null;
                    /**
                     * @description True when the turn's conversation content was deleted. The summary then
                     *      carries identity, timing, and execution outcome only; inputs and brief
                     *      ids are empty and must not be rehydrated from any source.
                     * @default false
                     */
                    content_deleted: boolean;
                    detail_coverage: {
                        /** @constant */
                        kind: "complete";
                    } | {
                        /** @constant */
                        kind: "partial";
                        /** @enum {string} */
                        reason: "retention_gap" | "legacy_ownership" | "unknown_activity_type" | "missing_canonical_linkage" | "content_deleted";
                    } | {
                        /** @constant */
                        kind: "unavailable";
                        /** @enum {string} */
                        reason: "retention_gap" | "legacy_ownership" | "unknown_activity_type" | "missing_canonical_linkage" | "content_deleted";
                    } | {
                        /** @constant */
                        kind: "unknown";
                    };
                    /** Format: uint64 */
                    duration_ms?: number | null;
                    execution: {
                        /** @constant */
                        kind: "active";
                    } | {
                        /** @constant */
                        kind: "terminal";
                        /** @enum {string} */
                        outcome: "completed" | "aborted" | "interrupted" | "baseline_over_budget" | "deferred_to_fallback" | "provider_failed_needs_recovery";
                    };
                    inputs: {
                        activity_key?: {
                            activity_id: string;
                            /** Format: uint64 */
                            event_seq: number;
                        } | null;
                        /** @description Operator display name snapshotted in the canonical message origin. */
                        actor_display_name?: string | null;
                        /** @default false */
                        interjected: boolean;
                        message_id: string;
                        /** @enum {string|null} */
                        presentation_class?: "operator" | "task" | "external" | "timer" | "internal" | "system" | "operational" | null;
                        preview: string;
                        /** @description Runtime task evidence, independently projected from any assistant response. */
                        task_result?: {
                            preview: string;
                            response_message_id?: string | null;
                            /** @description True only when durable turn provenance identifies a runtime-only result. */
                            runtime_only?: boolean | null;
                            /** @enum {string} */
                            status: "queued" | "running" | "cancelling" | "completed" | "failed" | "cancelled" | "interrupted";
                            summary?: string | null;
                            task_id: string;
                        } | null;
                    }[];
                    /** @default false */
                    inputs_truncated: boolean;
                    key: {
                        turn_id: string;
                        /** Format: uint64 */
                        turn_index: number;
                    };
                    /** @enum {string} */
                    presentation_class: "operator" | "task" | "external" | "timer" | "internal" | "system" | "operational";
                    result: {
                        /** @constant */
                        kind: "pending";
                    } | {
                        /** @constant */
                        kind: "available";
                    } | {
                        /** @constant */
                        kind: "none";
                        reason: {
                            /** @constant */
                            kind: "reducer_only";
                            reason: string;
                        } | {
                            /** @constant */
                            kind: "aborted";
                        } | {
                            /** @constant */
                            kind: "interrupted";
                        } | {
                            /** @constant */
                            kind: "tool_only_wait";
                        };
                    } | {
                        /** @constant */
                        kind: "unavailable";
                        /** @enum {string} */
                        reason: "missing_canonical_linkage" | "retention_gap" | "legacy_coverage";
                        retryable: boolean;
                    } | {
                        /** @constant */
                        kind: "deleted";
                    };
                    /** Format: uint64 */
                    revision: number;
                    settled: boolean;
                    /** Format: date-time */
                    started_at: string;
                    turn_id: string;
                }[];
                coverage: {
                    first_turn_key?: {
                        turn_id: string;
                        /** Format: uint64 */
                        turn_index: number;
                    } | null;
                    has_newer: boolean;
                    has_older: boolean;
                    last_turn_key?: {
                        turn_id: string;
                        /** Format: uint64 */
                        turn_index: number;
                    } | null;
                    membership_upper_bound?: {
                        turn_id: string;
                        /** Format: uint64 */
                        turn_index: number;
                    } | null;
                    reaches_latest: boolean;
                    reaches_oldest: boolean;
                };
                /** Format: uint64 */
                event_head_seq: number;
                event_log_epoch: string;
                has_more: boolean;
                next_after_cursor?: string | null;
                next_before_cursor?: string | null;
                /** Format: uint64 */
                oldest_retained_seq: number;
                pending_inputs: {
                    /** @description Operator display name snapshotted in the canonical message origin. */
                    actor_display_name?: string | null;
                    created_at: string;
                    message_id: string;
                    /** @enum {string} */
                    presentation_class: "operator" | "task" | "external" | "timer" | "internal" | "system" | "operational";
                    preview: string;
                    /** Format: uint64 */
                    revision: number;
                    /** @enum {string} */
                    state: "queued" | "assigning";
                    /** @description Runtime task evidence, independently projected from any assistant response. */
                    task_result?: {
                        preview: string;
                        response_message_id?: string | null;
                        /** @description True only when durable turn provenance identifies a runtime-only result. */
                        runtime_only?: boolean | null;
                        /** @enum {string} */
                        status: "queued" | "running" | "cancelling" | "completed" | "failed" | "cancelled" | "interrupted";
                        summary?: string | null;
                        task_id: string;
                    } | null;
                }[];
                /** Format: uint32 */
                query_version: number;
                runtime_id: string;
                /** Format: uint32 */
                schema_version: number;
                snapshot_cursor: string;
                /** Format: uint64 */
                snapshot_through_seq: number;
                turns: {
                    attention?: ({
                        /** @constant */
                        kind: "failed";
                        /** @enum {string} */
                        outcome: "completed" | "aborted" | "interrupted" | "baseline_over_budget" | "deferred_to_fallback" | "provider_failed_needs_recovery";
                    } | {
                        /** @constant */
                        kind: "interrupted";
                    } | {
                        /** @constant */
                        kind: "waiting";
                    }) | null;
                    brief_ids: string[];
                    /** Format: date-time */
                    completed_at?: string | null;
                    /**
                     * @description True when the turn's conversation content was deleted. The summary then
                     *      carries identity, timing, and execution outcome only; inputs and brief
                     *      ids are empty and must not be rehydrated from any source.
                     * @default false
                     */
                    content_deleted: boolean;
                    detail_coverage: {
                        /** @constant */
                        kind: "complete";
                    } | {
                        /** @constant */
                        kind: "partial";
                        /** @enum {string} */
                        reason: "retention_gap" | "legacy_ownership" | "unknown_activity_type" | "missing_canonical_linkage" | "content_deleted";
                    } | {
                        /** @constant */
                        kind: "unavailable";
                        /** @enum {string} */
                        reason: "retention_gap" | "legacy_ownership" | "unknown_activity_type" | "missing_canonical_linkage" | "content_deleted";
                    } | {
                        /** @constant */
                        kind: "unknown";
                    };
                    /** Format: uint64 */
                    duration_ms?: number | null;
                    execution: {
                        /** @constant */
                        kind: "active";
                    } | {
                        /** @constant */
                        kind: "terminal";
                        /** @enum {string} */
                        outcome: "completed" | "aborted" | "interrupted" | "baseline_over_budget" | "deferred_to_fallback" | "provider_failed_needs_recovery";
                    };
                    inputs: {
                        activity_key?: {
                            activity_id: string;
                            /** Format: uint64 */
                            event_seq: number;
                        } | null;
                        /** @description Operator display name snapshotted in the canonical message origin. */
                        actor_display_name?: string | null;
                        /** @default false */
                        interjected: boolean;
                        message_id: string;
                        /** @enum {string|null} */
                        presentation_class?: "operator" | "task" | "external" | "timer" | "internal" | "system" | "operational" | null;
                        preview: string;
                        /** @description Runtime task evidence, independently projected from any assistant response. */
                        task_result?: {
                            preview: string;
                            response_message_id?: string | null;
                            /** @description True only when durable turn provenance identifies a runtime-only result. */
                            runtime_only?: boolean | null;
                            /** @enum {string} */
                            status: "queued" | "running" | "cancelling" | "completed" | "failed" | "cancelled" | "interrupted";
                            summary?: string | null;
                            task_id: string;
                        } | null;
                    }[];
                    /** @default false */
                    inputs_truncated: boolean;
                    key: {
                        turn_id: string;
                        /** Format: uint64 */
                        turn_index: number;
                    };
                    /** @enum {string} */
                    presentation_class: "operator" | "task" | "external" | "timer" | "internal" | "system" | "operational";
                    result: {
                        /** @constant */
                        kind: "pending";
                    } | {
                        /** @constant */
                        kind: "available";
                    } | {
                        /** @constant */
                        kind: "none";
                        reason: {
                            /** @constant */
                            kind: "reducer_only";
                            reason: string;
                        } | {
                            /** @constant */
                            kind: "aborted";
                        } | {
                            /** @constant */
                            kind: "interrupted";
                        } | {
                            /** @constant */
                            kind: "tool_only_wait";
                        };
                    } | {
                        /** @constant */
                        kind: "unavailable";
                        /** @enum {string} */
                        reason: "missing_canonical_linkage" | "retention_gap" | "legacy_coverage";
                        retryable: boolean;
                    } | {
                        /** @constant */
                        kind: "deleted";
                    };
                    /** Format: uint64 */
                    revision: number;
                    settled: boolean;
                    /** Format: date-time */
                    started_at: string;
                    turn_id: string;
                }[];
                visibility_scope_id: string;
            } | null;
        };
        /** ConversationReadQuery */
        ConversationReadQuery: {
            after?: string | null;
            before?: string | null;
            /** Format: uint */
            limit?: number | null;
        };
        /** @description Latest-record anchors for conversation families whose canonical records carry no per-record revision counter. Always present; null fields mean the family has no record at the boundary. */
        ConversationRevisionAnchors: {
            latest_message_id: string | null;
            latest_transcript_entry_id: string | null;
        };
        /** ConversationShadowDiagnostics */
        ConversationShadowDiagnostics: {
            canonical: {
                /** Format: uint */
                active_turns: number;
                /** Format: uint */
                briefs: number;
                /** Format: uint */
                pending_inputs: number;
                /** Format: uint */
                turns: number;
            };
            /** Format: uint */
            checked_turn_limit: number;
            /** Format: uint64 */
            event_head_seq: number;
            event_log_epoch: string;
            /** Format: uint */
            legacy_unattributed_briefs: number;
            /** Format: uint */
            mismatch_count: number;
            mismatch_samples_truncated: boolean;
            mismatches: {
                /** Format: uint */
                canonical_count?: number | null;
                /** Format: uint64 */
                canonical_revision?: number | null;
                /** @enum {string|null} */
                canonical_state?: "queued" | "assigning" | null;
                entity_id: string;
                /** @enum {string} */
                kind: "missing_projection_turn" | "unexpected_projection_turn" | "turn_revision" | "brief_membership" | "active_membership" | "missing_projection_input" | "unexpected_projection_input" | "input_revision" | "input_state";
                /** Format: uint */
                projection_count?: number | null;
                /** Format: uint64 */
                projection_revision?: number | null;
                /** @enum {string|null} */
                projection_state?: "queued" | "assigning" | null;
            }[];
            /** Format: uint64 */
            oldest_retained_seq: number;
            projection: {
                /** Format: uint */
                active_turns: number;
                /** Format: uint */
                briefs: number;
                /** Format: uint */
                pending_inputs: number;
                /** Format: uint */
                turns: number;
            };
            /** Format: uint32 */
            query_version: number;
            runtime_id: string;
            /** Format: uint32 */
            schema_version: number;
            visibility_scope_id: string;
        };
        /** ConversationShadowQuery */
        ConversationShadowQuery: {
            /** Format: uint */
            turn_limit?: number | null;
        };
        /** ConversationStreamMessage */
        ConversationStreamMessage: {
            batch_id: string;
            event_log_epoch: string;
            /** Format: uint64 */
            from_seq: number;
            /** Format: uint32 */
            query_version: number;
            runtime_id: string;
            /** Format: uint32 */
            schema_version: number;
            /** Format: uint64 */
            through_seq: number;
            /** @constant */
            type: "batch_begin";
            visibility_scope_id: string;
        } | {
            input: {
                /** @description Operator display name snapshotted in the canonical message origin. */
                actor_display_name?: string | null;
                created_at: string;
                message_id: string;
                /** @enum {string} */
                presentation_class: "operator" | "task" | "external" | "timer" | "internal" | "system" | "operational";
                preview: string;
                /** Format: uint64 */
                revision: number;
                /** @enum {string} */
                state: "queued" | "assigning";
                /** @description Runtime task evidence, independently projected from any assistant response. */
                task_result?: {
                    preview: string;
                    response_message_id?: string | null;
                    /** @description True only when durable turn provenance identifies a runtime-only result. */
                    runtime_only?: boolean | null;
                    /** @enum {string} */
                    status: "queued" | "running" | "cancelling" | "completed" | "failed" | "cancelled" | "interrupted";
                    summary?: string | null;
                    task_id: string;
                } | null;
            };
            /** @constant */
            type: "operator_upsert";
        } | {
            message_id: string;
            /** Format: uint64 */
            revision: number;
            /** @constant */
            type: "operator_remove";
        } | {
            turn: {
                attention?: ({
                    /** @constant */
                    kind: "failed";
                    /** @enum {string} */
                    outcome: "completed" | "aborted" | "interrupted" | "baseline_over_budget" | "deferred_to_fallback" | "provider_failed_needs_recovery";
                } | {
                    /** @constant */
                    kind: "interrupted";
                } | {
                    /** @constant */
                    kind: "waiting";
                }) | null;
                brief_ids: string[];
                /** Format: date-time */
                completed_at?: string | null;
                /**
                 * @description True when the turn's conversation content was deleted. The summary then
                 *      carries identity, timing, and execution outcome only; inputs and brief
                 *      ids are empty and must not be rehydrated from any source.
                 * @default false
                 */
                content_deleted: boolean;
                detail_coverage: {
                    /** @constant */
                    kind: "complete";
                } | {
                    /** @constant */
                    kind: "partial";
                    /** @enum {string} */
                    reason: "retention_gap" | "legacy_ownership" | "unknown_activity_type" | "missing_canonical_linkage" | "content_deleted";
                } | {
                    /** @constant */
                    kind: "unavailable";
                    /** @enum {string} */
                    reason: "retention_gap" | "legacy_ownership" | "unknown_activity_type" | "missing_canonical_linkage" | "content_deleted";
                } | {
                    /** @constant */
                    kind: "unknown";
                };
                /** Format: uint64 */
                duration_ms?: number | null;
                execution: {
                    /** @constant */
                    kind: "active";
                } | {
                    /** @constant */
                    kind: "terminal";
                    /** @enum {string} */
                    outcome: "completed" | "aborted" | "interrupted" | "baseline_over_budget" | "deferred_to_fallback" | "provider_failed_needs_recovery";
                };
                inputs: {
                    activity_key?: {
                        activity_id: string;
                        /** Format: uint64 */
                        event_seq: number;
                    } | null;
                    /** @description Operator display name snapshotted in the canonical message origin. */
                    actor_display_name?: string | null;
                    /** @default false */
                    interjected: boolean;
                    message_id: string;
                    /** @enum {string|null} */
                    presentation_class?: "operator" | "task" | "external" | "timer" | "internal" | "system" | "operational" | null;
                    preview: string;
                    /** @description Runtime task evidence, independently projected from any assistant response. */
                    task_result?: {
                        preview: string;
                        response_message_id?: string | null;
                        /** @description True only when durable turn provenance identifies a runtime-only result. */
                        runtime_only?: boolean | null;
                        /** @enum {string} */
                        status: "queued" | "running" | "cancelling" | "completed" | "failed" | "cancelled" | "interrupted";
                        summary?: string | null;
                        task_id: string;
                    } | null;
                }[];
                /** @default false */
                inputs_truncated: boolean;
                key: {
                    turn_id: string;
                    /** Format: uint64 */
                    turn_index: number;
                };
                /** @enum {string} */
                presentation_class: "operator" | "task" | "external" | "timer" | "internal" | "system" | "operational";
                result: {
                    /** @constant */
                    kind: "pending";
                } | {
                    /** @constant */
                    kind: "available";
                } | {
                    /** @constant */
                    kind: "none";
                    reason: {
                        /** @constant */
                        kind: "reducer_only";
                        reason: string;
                    } | {
                        /** @constant */
                        kind: "aborted";
                    } | {
                        /** @constant */
                        kind: "interrupted";
                    } | {
                        /** @constant */
                        kind: "tool_only_wait";
                    };
                } | {
                    /** @constant */
                    kind: "unavailable";
                    /** @enum {string} */
                    reason: "missing_canonical_linkage" | "retention_gap" | "legacy_coverage";
                    retryable: boolean;
                } | {
                    /** @constant */
                    kind: "deleted";
                };
                /** Format: uint64 */
                revision: number;
                settled: boolean;
                /** Format: date-time */
                started_at: string;
                turn_id: string;
            };
            /** @constant */
            type: "turn_summary_upsert";
        } | {
            activity: {
                id: string;
                key: {
                    activity_id: string;
                    /** Format: uint64 */
                    event_seq: number;
                };
                /** @constant */
                kind: "operator";
                /** Format: uint64 */
                revision: number;
                summary: string;
            } | {
                id: string;
                key: {
                    activity_id: string;
                    /** Format: uint64 */
                    event_seq: number;
                };
                /** @constant */
                kind: "assistant";
                /** Format: uint64 */
                revision: number;
                summary: string;
            } | {
                id: string;
                key: {
                    activity_id: string;
                    /** Format: uint64 */
                    event_seq: number;
                };
                /** @constant */
                kind: "tool";
                /** Format: uint64 */
                revision: number;
                summary: string;
            } | {
                id: string;
                key: {
                    activity_id: string;
                    /** Format: uint64 */
                    event_seq: number;
                };
                /** @constant */
                kind: "wait";
                /** Format: uint64 */
                revision: number;
                summary: string;
            } | {
                id: string;
                key: {
                    activity_id: string;
                    /** Format: uint64 */
                    event_seq: number;
                };
                /** @constant */
                kind: "error";
                /** Format: uint64 */
                revision: number;
                summary: string;
            } | {
                dispatch_reason: string;
                /** Format: uint64 */
                duration_ms?: number | null;
                failure_kind?: string | null;
                id: string;
                key: {
                    activity_id: string;
                    /** Format: uint64 */
                    event_seq: number;
                };
                /** @constant */
                kind: "model_request";
                model_ref: string;
                provider: string;
                /** Format: uint64 */
                revision: number;
                /** @description Bounded, credential-free status of one model request. */
                status: ("in_flight" | "succeeded" | "failed" | "aborted") | "unfinished";
                summary: string;
            } | {
                from_model_ref: string;
                from_provider: string;
                id: string;
                key: {
                    activity_id: string;
                    /** Format: uint64 */
                    event_seq: number;
                };
                /** @constant */
                kind: "model_switch";
                reason_category: string;
                /** Format: uint64 */
                revision: number;
                summary: string;
                to_model_ref: string;
                to_provider: string;
            };
            turn_id: string;
            /** @constant */
            type: "activity_upsert";
        } | {
            /** Format: uint64 */
            detail_revision: number;
            turn_id: string;
            /** @constant */
            type: "detail_invalidated";
        } | {
            batch_id: string;
            checkpoint: string;
            event_log_epoch: string;
            /** Format: uint64 */
            through_seq: number;
            /** @constant */
            type: "checkpoint";
            visibility_scope_id: string;
        } | {
            /** Format: uint64 */
            event_head_seq?: number | null;
            hint: string;
            /** Format: uint64 */
            oldest_retained_seq?: number | null;
            /** @enum {string} */
            reason: "retention_expired" | "cursor_ahead" | "replay_limit_exceeded" | "schema_version_mismatch" | "query_version_mismatch" | "event_log_epoch_mismatch" | "cursor_rejected" | "agent_not_found" | "agent_identity_changed" | "stream_recovery_failed" | "slow_consumer";
            /** @constant */
            type: "reset_required";
        };
        /** ConversationSummaryResponse */
        ConversationSummaryResponse: {
            active_turns: {
                attention?: ({
                    /** @constant */
                    kind: "failed";
                    /** @enum {string} */
                    outcome: "completed" | "aborted" | "interrupted" | "baseline_over_budget" | "deferred_to_fallback" | "provider_failed_needs_recovery";
                } | {
                    /** @constant */
                    kind: "interrupted";
                } | {
                    /** @constant */
                    kind: "waiting";
                }) | null;
                brief_ids: string[];
                /** Format: date-time */
                completed_at?: string | null;
                /**
                 * @description True when the turn's conversation content was deleted. The summary then
                 *      carries identity, timing, and execution outcome only; inputs and brief
                 *      ids are empty and must not be rehydrated from any source.
                 * @default false
                 */
                content_deleted: boolean;
                detail_coverage: {
                    /** @constant */
                    kind: "complete";
                } | {
                    /** @constant */
                    kind: "partial";
                    /** @enum {string} */
                    reason: "retention_gap" | "legacy_ownership" | "unknown_activity_type" | "missing_canonical_linkage" | "content_deleted";
                } | {
                    /** @constant */
                    kind: "unavailable";
                    /** @enum {string} */
                    reason: "retention_gap" | "legacy_ownership" | "unknown_activity_type" | "missing_canonical_linkage" | "content_deleted";
                } | {
                    /** @constant */
                    kind: "unknown";
                };
                /** Format: uint64 */
                duration_ms?: number | null;
                execution: {
                    /** @constant */
                    kind: "active";
                } | {
                    /** @constant */
                    kind: "terminal";
                    /** @enum {string} */
                    outcome: "completed" | "aborted" | "interrupted" | "baseline_over_budget" | "deferred_to_fallback" | "provider_failed_needs_recovery";
                };
                inputs: {
                    activity_key?: {
                        activity_id: string;
                        /** Format: uint64 */
                        event_seq: number;
                    } | null;
                    /** @description Operator display name snapshotted in the canonical message origin. */
                    actor_display_name?: string | null;
                    /** @default false */
                    interjected: boolean;
                    message_id: string;
                    /** @enum {string|null} */
                    presentation_class?: "operator" | "task" | "external" | "timer" | "internal" | "system" | "operational" | null;
                    preview: string;
                    /** @description Runtime task evidence, independently projected from any assistant response. */
                    task_result?: {
                        preview: string;
                        response_message_id?: string | null;
                        /** @description True only when durable turn provenance identifies a runtime-only result. */
                        runtime_only?: boolean | null;
                        /** @enum {string} */
                        status: "queued" | "running" | "cancelling" | "completed" | "failed" | "cancelled" | "interrupted";
                        summary?: string | null;
                        task_id: string;
                    } | null;
                }[];
                /** @default false */
                inputs_truncated: boolean;
                key: {
                    turn_id: string;
                    /** Format: uint64 */
                    turn_index: number;
                };
                /** @enum {string} */
                presentation_class: "operator" | "task" | "external" | "timer" | "internal" | "system" | "operational";
                result: {
                    /** @constant */
                    kind: "pending";
                } | {
                    /** @constant */
                    kind: "available";
                } | {
                    /** @constant */
                    kind: "none";
                    reason: {
                        /** @constant */
                        kind: "reducer_only";
                        reason: string;
                    } | {
                        /** @constant */
                        kind: "aborted";
                    } | {
                        /** @constant */
                        kind: "interrupted";
                    } | {
                        /** @constant */
                        kind: "tool_only_wait";
                    };
                } | {
                    /** @constant */
                    kind: "unavailable";
                    /** @enum {string} */
                    reason: "missing_canonical_linkage" | "retention_gap" | "legacy_coverage";
                    retryable: boolean;
                } | {
                    /** @constant */
                    kind: "deleted";
                };
                /** Format: uint64 */
                revision: number;
                settled: boolean;
                /** Format: date-time */
                started_at: string;
                turn_id: string;
            }[];
            coverage: {
                first_turn_key?: {
                    turn_id: string;
                    /** Format: uint64 */
                    turn_index: number;
                } | null;
                has_newer: boolean;
                has_older: boolean;
                last_turn_key?: {
                    turn_id: string;
                    /** Format: uint64 */
                    turn_index: number;
                } | null;
                membership_upper_bound?: {
                    turn_id: string;
                    /** Format: uint64 */
                    turn_index: number;
                } | null;
                reaches_latest: boolean;
                reaches_oldest: boolean;
            };
            /** Format: uint64 */
            event_head_seq: number;
            event_log_epoch: string;
            has_more: boolean;
            next_after_cursor?: string | null;
            next_before_cursor?: string | null;
            /** Format: uint64 */
            oldest_retained_seq: number;
            pending_inputs: {
                /** @description Operator display name snapshotted in the canonical message origin. */
                actor_display_name?: string | null;
                created_at: string;
                message_id: string;
                /** @enum {string} */
                presentation_class: "operator" | "task" | "external" | "timer" | "internal" | "system" | "operational";
                preview: string;
                /** Format: uint64 */
                revision: number;
                /** @enum {string} */
                state: "queued" | "assigning";
                /** @description Runtime task evidence, independently projected from any assistant response. */
                task_result?: {
                    preview: string;
                    response_message_id?: string | null;
                    /** @description True only when durable turn provenance identifies a runtime-only result. */
                    runtime_only?: boolean | null;
                    /** @enum {string} */
                    status: "queued" | "running" | "cancelling" | "completed" | "failed" | "cancelled" | "interrupted";
                    summary?: string | null;
                    task_id: string;
                } | null;
            }[];
            /** Format: uint32 */
            query_version: number;
            runtime_id: string;
            /** Format: uint32 */
            schema_version: number;
            snapshot_cursor: string;
            /** Format: uint64 */
            snapshot_through_seq: number;
            turns: {
                attention?: ({
                    /** @constant */
                    kind: "failed";
                    /** @enum {string} */
                    outcome: "completed" | "aborted" | "interrupted" | "baseline_over_budget" | "deferred_to_fallback" | "provider_failed_needs_recovery";
                } | {
                    /** @constant */
                    kind: "interrupted";
                } | {
                    /** @constant */
                    kind: "waiting";
                }) | null;
                brief_ids: string[];
                /** Format: date-time */
                completed_at?: string | null;
                /**
                 * @description True when the turn's conversation content was deleted. The summary then
                 *      carries identity, timing, and execution outcome only; inputs and brief
                 *      ids are empty and must not be rehydrated from any source.
                 * @default false
                 */
                content_deleted: boolean;
                detail_coverage: {
                    /** @constant */
                    kind: "complete";
                } | {
                    /** @constant */
                    kind: "partial";
                    /** @enum {string} */
                    reason: "retention_gap" | "legacy_ownership" | "unknown_activity_type" | "missing_canonical_linkage" | "content_deleted";
                } | {
                    /** @constant */
                    kind: "unavailable";
                    /** @enum {string} */
                    reason: "retention_gap" | "legacy_ownership" | "unknown_activity_type" | "missing_canonical_linkage" | "content_deleted";
                } | {
                    /** @constant */
                    kind: "unknown";
                };
                /** Format: uint64 */
                duration_ms?: number | null;
                execution: {
                    /** @constant */
                    kind: "active";
                } | {
                    /** @constant */
                    kind: "terminal";
                    /** @enum {string} */
                    outcome: "completed" | "aborted" | "interrupted" | "baseline_over_budget" | "deferred_to_fallback" | "provider_failed_needs_recovery";
                };
                inputs: {
                    activity_key?: {
                        activity_id: string;
                        /** Format: uint64 */
                        event_seq: number;
                    } | null;
                    /** @description Operator display name snapshotted in the canonical message origin. */
                    actor_display_name?: string | null;
                    /** @default false */
                    interjected: boolean;
                    message_id: string;
                    /** @enum {string|null} */
                    presentation_class?: "operator" | "task" | "external" | "timer" | "internal" | "system" | "operational" | null;
                    preview: string;
                    /** @description Runtime task evidence, independently projected from any assistant response. */
                    task_result?: {
                        preview: string;
                        response_message_id?: string | null;
                        /** @description True only when durable turn provenance identifies a runtime-only result. */
                        runtime_only?: boolean | null;
                        /** @enum {string} */
                        status: "queued" | "running" | "cancelling" | "completed" | "failed" | "cancelled" | "interrupted";
                        summary?: string | null;
                        task_id: string;
                    } | null;
                }[];
                /** @default false */
                inputs_truncated: boolean;
                key: {
                    turn_id: string;
                    /** Format: uint64 */
                    turn_index: number;
                };
                /** @enum {string} */
                presentation_class: "operator" | "task" | "external" | "timer" | "internal" | "system" | "operational";
                result: {
                    /** @constant */
                    kind: "pending";
                } | {
                    /** @constant */
                    kind: "available";
                } | {
                    /** @constant */
                    kind: "none";
                    reason: {
                        /** @constant */
                        kind: "reducer_only";
                        reason: string;
                    } | {
                        /** @constant */
                        kind: "aborted";
                    } | {
                        /** @constant */
                        kind: "interrupted";
                    } | {
                        /** @constant */
                        kind: "tool_only_wait";
                    };
                } | {
                    /** @constant */
                    kind: "unavailable";
                    /** @enum {string} */
                    reason: "missing_canonical_linkage" | "retention_gap" | "legacy_coverage";
                    retryable: boolean;
                } | {
                    /** @constant */
                    kind: "deleted";
                };
                /** Format: uint64 */
                revision: number;
                settled: boolean;
                /** Format: date-time */
                started_at: string;
                turn_id: string;
            }[];
            visibility_scope_id: string;
        };
        /** CreateAgentRequest */
        CreateAgentRequest: {
            /** @description Initial harness model ID, valid only when the resolved driver is ACP. */
            acp_model?: string | null;
            /** @enum {string|null} */
            authority_class?: "operator_instruction" | "runtime_instruction" | "integration_signal" | "external_evidence" | null;
            /** @description Overrides the template's driver. Without either selection, the agent is native. */
            execution_driver?: {
                /** @description ACP harness profile name; falls back to the runtime default profile. */
                harness_profile?: string | null;
                /**
                 * @description Which execution engine owns an agent's inner turn loop.
                 *
                 *      `native` keeps Holon's own provider turn. `acp` hands the inner loop to an
                 *      external ACP harness process that the runtime supervises.
                 * @default native
                 * @enum {string}
                 */
                kind: "native" | "acp";
                /** @description Role text delivered through the negotiated persona channel. */
                role?: string | null;
            } | null;
            /**
             * @description One-time hint for the language of the new agent's first default
             *      bootstrap reply. It only shapes that single runtime-owned bootstrap
             *      instruction: it never becomes an agent preference, and it does not
             *      affect later turns, existing agents, or explicit initial messages.
             * @default null
             */
            initial_response_language: string | null;
            /** @default null */
            name: string | null;
            template?: string | null;
        };
        /** @description Baseline request DTO schema. Per-field schemas will be tightened as HTTP envelope and DTO contracts stabilize. */
        CreateCommandTaskRequest: {
            [key: string]: unknown;
        };
        /** CreateContentReportRequest */
        CreateContentReportRequest: {
            agent_id: string;
            category: string;
            /** @default null */
            client_request_id: string | null;
            /** @default null */
            description: string | null;
            message_id: string;
            turn_id: string;
        };
        /** CreateContentReportResponse */
        CreateContentReportResponse: {
            created_at: string;
            report_id: string;
            status: string;
        };
        CreateJobRequest: {
            /** @enum {string} */
            kind: "skill.install" | "skill.update";
            params: components["schemas"]["AddSkillRequest"];
        };
        /** CreateTimerRequest */
        CreateTimerRequest: {
            /** @enum {string|null} */
            authority_class?: "operator_instruction" | "runtime_instruction" | "integration_signal" | "external_evidence" | null;
            calendar_expression?: string | null;
            /** Format: uint64 */
            duration_ms?: number | null;
            /** @description Trigger message. Do not combine with the legacy `summary` field. */
            instruction?: string | null;
            /** Format: uint64 */
            interval_ms?: number | null;
            /** @description Legacy alias for `instruction`. */
            summary?: string | null;
            timezone?: string | null;
            /** @description Display-only title. */
            title?: string | null;
        };
        /** @description Baseline request DTO schema. Per-field schemas will be tightened as HTTP envelope and DTO contracts stabilize. */
        CreateWorkItemRequest: {
            [key: string]: unknown;
        };
        /**
         * CreateWorktreeRequest
         * @description Worktree creation request aligned with the `CreateWorktreeArgs` contract.
         */
        CreateWorktreeRequest: {
            /** @default true */
            activate: boolean;
            base_ref: string;
            branch: string;
            label?: string | null;
            /**
             * @description Existing-worktree policy aligned with `CreateWorktreeArgs.on_existing`.
             * @enum {string|null}
             */
            on_existing?: "reuse" | "error" | null;
            path?: string | null;
            workspace_id: string;
        };
        /** CreateWorktreeResult */
        CreateWorktreeResult: {
            activated: boolean;
            activation_error?: string | null;
            base_ref_applied: boolean;
            branch: string;
            branch_ref: string;
            branch_tip?: string | null;
            candidates?: {
                /** Format: date-time */
                created_at: string;
                execution_root_id: string;
                filesystem_path: string;
                /** Format: date-time */
                removed_at?: string | null;
                /** @enum {string} */
                root_kind: "canonical_root" | "git_worktree_root";
                workspace_id: string;
                worktree?: {
                    authorized_agent_ids?: string[];
                    branch?: string | null;
                    branch_ref?: string | null;
                    /** @default false */
                    detached: boolean;
                    /**
                     * @description Identity collected when registering both the checkout and its Git
                     *      administrative state. A Git path or branch can be reused by a new checkout.
                     */
                    generation?: {
                        /** Format: date-time */
                        checkout_birth: string;
                        /** Format: date-time */
                        repository_birth: string;
                        token: string;
                    } | null;
                    git_common_dir?: string | null;
                    git_dir?: string | null;
                    head_commit?: string | null;
                    last_cleanup?: {
                        changed_files?: string[];
                        error?: string | null;
                        /** Format: date-time */
                        inspected_at: string;
                        status: string;
                    } | null;
                    /** @enum {string} */
                    provenance: "runtime_created" | "discovered";
                    registered_by_agent_id?: string | null;
                    /**
                     * Format: uint64
                     * @description Creating agent's identity generation captured at registration. Reclaim
                     *      retains it with the registration provenance while validating the current
                     *      Git identity and authorized owner before removal.
                     */
                    registered_by_incarnation?: number | null;
                    /**
                     * @description A generation token for historical cleanup, or a non-replayable
                     *      `explicit:` operation ID (never proof of the original checkout).
                     */
                    removal_intent?: string | null;
                    requested_base_ref?: string | null;
                    resolved_base_commit?: string | null;
                } | null;
            }[];
            conflict?: string | null;
            created: boolean;
            disposition: string;
            execution_root_id?: string | null;
            requested_base_ref: string;
            resolved_base_commit: string;
            reused: boolean;
            summary_text?: string | null;
            worktree_path?: string | null;
        };
        /** CurrentUserResponse */
        CurrentUserResponse: {
            auth_method: string;
            display_name?: string | null;
            ok: boolean;
            user_id: string;
        };
        /** @description Rich cursor_not_found body for event pages and SSE. event_log_epoch, oldest_retained_seq, and event_head_seq must come from one committed read view so clients can distinguish a retained-prefix gap from an epoch change and select the correct reset path. */
        CursorNotFoundError: {
            after_seq: number;
            /** @constant */
            code: "cursor_not_found";
            error: string;
            event_head_seq: number;
            event_log_epoch: string;
            /** @constant */
            ok: false;
            /** @description Durable retention floor; zero means no retained prefix has ever been deleted. */
            oldest_retained_seq: number;
        } & {
            [key: string]: unknown;
        };
        /** @description Baseline request DTO schema. Per-field schemas will be tightened as HTTP envelope and DTO contracts stabilize. */
        DebugPromptRequest: {
            [key: string]: unknown;
        };
        /** DeleteAgentRequest */
        DeleteAgentRequest: {
            /** @default false */
            archive: boolean;
            /**
             * @description Also delete actively supervised, supervision-attached direct children.
             *      Accepts legacy `cascade_private_children` as a serde alias.
             * @default false
             */
            cascade_supervised_children: boolean;
            /**
             * @description Explicit confirmation required when executing `force` delete.
             * @default false
             */
            confirm: boolean;
            /**
             * @description Optional preview-scope binding token returned by force `dry_run` preview;
             *      rejects submission if descendants or pending impact widened since preview.
             */
            confirmation_token?: string | null;
            /**
             * @description When `force` is true, run a read-only preview with zero side effects
             *      returning `ForceDeletePreviewResponse`.
             * @default false
             */
            dry_run: boolean;
            /**
             * Format: uint64
             * @description Present selects the shared safe cleanup admission (#4770, #5526) when
             *      `force` is false, or pins the exact target incarnation for explicit
             *      force delete (#5575) when `force` is true.
             */
            expected_incarnation?: number | null;
            /**
             * @description Explicitly request control-plane force delete for a currently
             *      supervised private ephemeral child (#5575).
             * @default false
             */
            force: boolean;
            /**
             * @description Force delete archives user deliverables by default; set true to opt out.
             * @default false
             */
            no_archive: boolean;
            /** @description Required explicit reason when executing `force` delete. */
            reason?: string | null;
        };
        /** Array_of_DeletionResource */
        DeletionResources: {
            attempt_id?: string | null;
            deletion_id: string;
            execution_root_id: string;
            /** Format: uint64 */
            incarnation: number;
            next_step: string;
            reason?: string | null;
            retryable: boolean;
            status: string;
            updated_at: string;
            /** Format: uint64 */
            version: number;
        }[];
        /** DesktopCapabilities */
        DesktopCapabilities: {
            reveal_in_finder: boolean;
        };
        /** @description Baseline request DTO schema. Per-field schemas will be tightened as HTTP envelope and DTO contracts stabilize. */
        DetachWorkspaceRequest: {
            [key: string]: unknown;
        };
        /** @description Baseline request DTO schema. Per-field schemas will be tightened as HTTP envelope and DTO contracts stabilize. */
        DisableSkillRequest: {
            [key: string]: unknown;
        };
        /** @description Baseline request DTO schema. Per-field schemas will be tightened as HTTP envelope and DTO contracts stabilize. */
        EnableSkillRequest: {
            [key: string]: unknown;
        };
        /** @description Baseline request DTO schema. Per-field schemas will be tightened as HTTP envelope and DTO contracts stabilize. */
        EnqueueRequest: {
            [key: string]: unknown;
        };
        /** EnqueueResponse */
        EnqueueResponse: {
            agent_id: string;
            disposition?: string | null;
            message_id: string;
            ok: boolean;
        };
        /** EnqueueResult */
        EnqueueResult: {
            enqueued: boolean;
            follow_up_text: string;
            /** @enum {string} */
            priority: "interject" | "next" | "normal" | "background";
            summary_text?: string | null;
        };
        /** HttpErrorEnvelope */
        ErrorResponse: {
            code: string;
            context?: {
                [key: string]: string;
            };
            correlation?: components["schemas"]["RuntimeErrorContext"];
            domain?: components["schemas"]["RuntimeErrorDomain"] | null;
            error: string;
            hint?: string | null;
            ok: boolean;
            retryable?: boolean | null;
        };
        /** EventsPageResponse */
        EventsPageResponse: {
            /**
             * Format: uint32
             * @description Stream-level envelope contract version for every event in this page.
             *      Per-event `contract_version` was removed; this is its single source.
             */
            contract_version: number;
            /** Format: uint64 */
            cursor_seq?: number | null;
            event_log_epoch: string;
            events: {
                agent_id: string;
                event_log_epoch: string;
                /** Format: uint64 */
                event_seq: number;
                id: string;
                payload: unknown;
                /**
                 * @description Registry payload schema. Present only on typed events; legacy audit
                 *      events are schema-less and carry their data as-is. The envelope
                 *      contract version is declared per stream, not per event.
                 */
                payload_schema?: string | null;
                /** Format: uint32 */
                payload_schema_version?: number | null;
                /**
                 * @description Additive classification derived from the runtime event registry.
                 *      Present only while `events.projection-effect.v1` is advertised.
                 */
                projection_effect?: ("none" | "display_invalidation") | null;
                /** Format: date-time */
                ts: string;
                type: string;
            }[];
            has_newer: boolean;
            has_older: boolean;
            /** Format: uint */
            limit: number;
            /** Format: uint64 */
            newest_seq?: number | null;
            /**
             * Format: uint64
             * @description Exclusive ascending continuation after the last scanned candidate, if more remain.
             */
            next_after_seq?: number | null;
            /**
             * Format: uint64
             * @description Exclusive descending continuation after the last scanned candidate, if more remain.
             */
            next_before_seq?: number | null;
            /** Format: uint64 */
            oldest_seq?: number | null;
            /** @enum {string} */
            order: "asc" | "desc";
        };
        ExistingGitWorktreeProjectionMetadata: {
            worktree_root: string;
        };
        ExitWorkspaceRequest: {
            authority_class?: string | null;
            /**
             * @description Operator-only. Resume control turns in verified AgentHome without resuming pending work for a lost project execution root.
             * @default false
             */
            confirm_agent_home_recovery: boolean;
        };
        /** ExternalTriggerEnsureResponse */
        ExternalTriggerEnsureResponse: {
            agent_id: string;
            created: boolean;
            /** @enum {string} */
            delivery_mode: "enqueue_message" | "wake_hint";
            external_trigger_id: string;
            ok: boolean;
            /** @enum {string} */
            status: "active" | "revoked";
            trigger_url: string;
        };
        /** ExternalTriggerListResponse */
        ExternalTriggerListResponse: {
            callback_base_url_is_loopback: boolean;
            items: {
                /** Format: date-time */
                created_at: string;
                /** @enum {string} */
                delivery_mode: "enqueue_message" | "wake_hint";
                external_trigger_id: string;
                /** Format: date-time */
                revoked_at?: string | null;
                /** @enum {string} */
                status: "active" | "revoked";
                token_fingerprint: string;
            }[];
            next_cursor?: string | null;
        };
        /** ExternalTriggerRevokeRequest */
        ExternalTriggerRevokeRequest: {
            external_trigger_id?: string | null;
        };
        /** ExternalTriggerRevokeResponse */
        ExternalTriggerRevokeResponse: {
            agent_id: string;
            ok: boolean;
            revoked?: {
                /** Format: date-time */
                created_at: string;
                /** @enum {string} */
                delivery_mode: "enqueue_message" | "wake_hint";
                external_trigger_id: string;
                /** Format: date-time */
                revoked_at?: string | null;
                /** @enum {string} */
                status: "active" | "revoked";
                token_fingerprint: string;
            } | null;
        };
        /** ForceDeletePreviewResponse */
        ForceDeletePreviewResponse: {
            ok: boolean;
            /**
             * @description Read-only preview returned by `holon agent delete <id> --force --dry-run`
             *      and `DELETE /api/control/agents/{agent_id}` with `force=true, dry_run=true` (#5575).
             */
            preview: {
                agent_id: string;
                archive: {
                    archive_root: string;
                    enabled: boolean;
                    has_agent_home: boolean;
                    has_user_deliverables: boolean;
                    retry_hint: string;
                };
                confirmation_token?: string | null;
                descendants: {
                    /** @default [] */
                    affected_descendants: {
                        agent_id: string;
                        /** Format: uint64 */
                        incarnation: number;
                    }[];
                    /** @default [] */
                    blocking_descendants: {
                        agent_id: string;
                        /** Format: uint64 */
                        incarnation: number;
                    }[];
                    cascade_supervised_children: boolean;
                    /** @default [] */
                    direct_supervised_children: {
                        agent_id: string;
                        /** Format: uint64 */
                        incarnation: number;
                    }[];
                    next_step?: string | null;
                };
                eligible: boolean;
                /** @default [] */
                execution_blockers: {
                    agent_id: string;
                    attempt_id?: string | null;
                    /** Format: uint64 */
                    incarnation: number;
                    /** @description `live_run`, `live_command_task`, `stale_or_unproven_execution`, or `runtime_exiting`. */
                    kind: string;
                    message: string;
                    /** @default [] */
                    recovery_steps: string[];
                    run_id?: string | null;
                    task_id?: string | null;
                    task_status?: string | null;
                    turn_id?: string | null;
                }[];
                existing_job?: {
                    /** @description Cleanup scope recorded when an operator abandoned the job. */
                    abandon_cleanup?: {
                        /** @description Phases that had already completed when the job stopped. */
                        completed_phases: ("fence" | "quiesce" | "ingress" | "scheduler" | "workspace" | "archive" | "index" | "home" | "finalize")[];
                        /**
                         * @description True when the private-history purge proof is current and no residue
                         *      was found at abandonment time.
                         */
                        private_history_cleared: boolean;
                        /** @description True when deletion phases or private-history/lineage artifacts remain. */
                        residual_artifacts: boolean;
                        /**
                         * Format: uint64
                         * @description Number of canonical lineage child records still attached at
                         *      abandonment time.
                         */
                        retained_lineage_children: number;
                    } | null;
                    agent_id: string;
                    /** @description Explicit user-retained export, outside the deleted AgentHome. */
                    archive_path?: string | null;
                    /** Format: uint32 */
                    attempts: number;
                    /** @default false */
                    cascade_supervised_children: boolean;
                    /** Format: date-time */
                    completed_at?: string | null;
                    /** Format: date-time */
                    created_at: string;
                    deletion_id: string;
                    /** Format: uint64 */
                    expected_identity_revision: number;
                    failure_kind?: ("terminal_invariant" | "retry_budget_exhausted") | null;
                    /**
                     * @description Durable content-free audit record for an explicit control-plane force delete
                     *      (`agent_force_delete_requested`) (#5575). Retained independently of AgentHome
                     *      removal and runtime-history GC, and queryable by `deletion_id`.
                     */
                    force_delete_audit?: {
                        /** @default [] */
                        cascade_descendants: {
                            agent_id: string;
                            /** Format: uint64 */
                            incarnation: number;
                        }[];
                        cascade_supervised_children: boolean;
                        /** @description Trusted control-plane principal derived strictly from control admission. */
                        control_principal: string;
                        /**
                         * @description Separately labeled declared caller provenance (`HOLON_CALLER_AGENT_ID` /
                         *      `X-Holon-Caller-Agent-Id`), never used as an authorization credential.
                         */
                        declared_caller_agent_id?: string | null;
                        deletion_id: string;
                        /**
                         * @description Content-free summary of work and resources covered by a force-delete request
                         *      (#5575). Never copies full messages, prompts, or sensitive payloads.
                         */
                        disposition_summary: {
                            /** Format: uint */
                            active_waits: number;
                            archive_enabled: boolean;
                            archive_path?: string | null;
                            /** @default [] */
                            external_root_ids: string[];
                            had_pending_wake_hint: boolean;
                            /** Format: uint */
                            open_work_items: number;
                            /** Format: uint */
                            pending_deliveries: number;
                            /** Format: uint */
                            pending_timer_wakes: number;
                            /** Format: uint */
                            pending_timers: number;
                            /** Format: uint */
                            queued_inputs: number;
                            /** Format: uint */
                            unfinished_inbound_tasks: number;
                        };
                        event_kind: string;
                        /** Format: date-time */
                        original_sleeping_until?: string | null;
                        reason: string;
                        /** Format: date-time */
                        requested_at: string;
                        target_agent_id: string;
                        /** Format: uint64 */
                        target_incarnation: number;
                    } | null;
                    last_error?: string | null;
                    /** @default delete */
                    mode: ("delete" | "cleanup_repair") | "parent_cleanup";
                    /** Format: date-time */
                    next_attempt_at?: string | null;
                    /** @enum {string} */
                    phase: "fence" | "quiesce" | "ingress" | "scheduler" | "workspace" | "archive" | "index" | "home" | "finalize";
                    requested_by: string;
                    /** @description Explicit operator input required to continue a stopped job. */
                    required_input?: ("ownership_resolution" | "abandon_decision" | "unclassified") | null;
                    /**
                     * Format: date-time
                     * @description When the residue scanner last verified the private-history purge for
                     *      a Completed job (or the pipeline itself completed it under the current
                     *      deletion flow). Completed jobs carrying this marker are skipped by the
                     *      legacy residue scan; marker-less historical Completed jobs converge by
                     *      getting the marker after one verification pass.
                     */
                    residue_verified_at?: string | null;
                    status: ("pending" | "running" | "retryable_failed" | "completed") | "needs_attention" | "abandoned";
                    /** Format: date-time */
                    updated_at: string;
                    /**
                     * @description Content-free structured diagnostic attached when Workspace handoff stops on
                     *      a deterministic registration or occupancy conflict (#5574). Never embeds raw
                     *      `payload_json`.
                     */
                    workspace_conflict?: {
                        conflict_type: string;
                        execution_root_id?: string | null;
                        next_step: string;
                        payload_execution_root_id?: string | null;
                    } | null;
                    /**
                     * @description Durable receipt for isolating one conflicting registration row as a retained
                     *      resource without rewriting the ambiguous registration or touching Git/disk
                     *      (#5574). Scoped strictly to this job, incarnation, root, and snapshot digest.
                     */
                    workspace_conflict_resolution?: {
                        conflict_type: string;
                        /** Format: date-time */
                        consumed_at?: string | null;
                        /** Format: date-time */
                        decided_at: string;
                        evidence_sha256: string;
                        execution_root_id: string;
                        /** Format: uint64 */
                        incarnation: number;
                        /** Format: date-time */
                        invalidated_at?: string | null;
                        /** Format: date-time */
                        stopped_at: string;
                    } | null;
                    /** @description Durable receipt, not authority to skip a root on any other job or stop. */
                    workspace_resume?: {
                        /** Format: date-time */
                        consumed_at?: string | null;
                        /** Format: date-time */
                        decided_at: string;
                        evidence_sha256: string;
                        execution_root_id: string;
                        /** Format: uint64 */
                        incarnation: number;
                        /** Format: date-time */
                        invalidated_at?: string | null;
                        /** Format: date-time */
                        stopped_at: string;
                    } | null;
                    /**
                     * @description Durable receipt for explicitly re-verifying a stopped Workspace occupancy
                     *      conflict / legacy `released_at` false-positive on the original deletion job
                     *      (#5597). Scoped strictly to this job, incarnation, stopped checkpoint, and
                     *      live evidence digest; never skips phases or resets the general retry budget.
                     */
                    workspace_reverify?: {
                        /** Format: date-time */
                        consumed_at?: string | null;
                        /** Format: date-time */
                        decided_at: string;
                        evidence_sha256: string;
                        /** Format: uint64 */
                        incarnation: number;
                        /** Format: date-time */
                        invalidated_at?: string | null;
                        legacy_occupancy_ids: string[];
                        /** Format: date-time */
                        stopped_at: string;
                    } | null;
                } | null;
                external_resources: {
                    dirty_worktree_policy: string;
                    /** @default [] */
                    execution_root_ids: string[];
                    query_path: string;
                };
                /** @enum {string} */
                identity_status: "active" | "deleting" | "deleted";
                /** Format: uint64 */
                incarnation: number;
                message: string;
                /** @default [] */
                next_steps: string[];
                pending_work: {
                    /** Format: uint */
                    active_timers: number;
                    /** Format: uint */
                    active_waits: number;
                    had_inbox_wake: boolean;
                    had_pending_wake_hint: boolean;
                    /** Format: uint */
                    open_work_items: number;
                    /** Format: uint */
                    pending_deliveries: number;
                    /** Format: uint */
                    pending_timer_wakes: number;
                    /** Format: uint */
                    queued_inputs: number;
                    sleep_expired: boolean;
                    /** Format: date-time */
                    sleeping_until?: string | null;
                    /** Format: uint */
                    unfinished_inbound_tasks: number;
                };
                reason_code: string;
                verdict: string;
            };
        };
        GenericJsonPayload: components["schemas"]["JsonValue"];
        HandshakeAuth: {
            mode: string;
            required: boolean;
        };
        HandshakeLimits: {
            /** Format: uint64 */
            prompt_body_max_bytes: number;
            /** Format: uint64 */
            prompt_file_attachment_max_bytes: number;
            /** Format: uint64 */
            prompt_image_attachment_max_bytes: number;
        };
        HandshakeProtocol: {
            name: string;
            /** Format: uint32 */
            version: number;
        };
        /** HandshakeResponse */
        HandshakeResponse: {
            auth: components["schemas"]["HandshakeAuth"];
            capabilities: string[];
            limits?: components["schemas"]["HandshakeLimits"] | null;
            ok: boolean;
            protocol: components["schemas"]["HandshakeProtocol"];
            runtime: components["schemas"]["HandshakeRuntime"];
        };
        HandshakeRuntime: {
            advertise_url?: string | null;
            default_agent: string;
            home_dir: string;
            listen: string;
            workspace_dir: string;
        };
        /** InboxAckRequest */
        InboxAckRequest: {
            entry_ids: string[];
        } | {
            read_next?: {
                /**
                 * Format: uint64
                 * @description Exclusive cursor. Defaults to zero on GET, or the acknowledged position with read_next.
                 * @default null
                 */
                after_position: number | null;
                /** @default null */
                binding_id: string | null;
                /** @default false */
                group_by_key: boolean;
                /** @default null */
                group_key: string | null;
                /** @default false */
                include_acked: boolean;
                /**
                 * Format: uint64
                 * @default null
                 */
                limit: number | null;
            } | null;
            /** Format: uint64 */
            through_position: number;
        };
        /** InboxAckResponse */
        InboxAckResponse: {
            /** Format: uint */
            acked_count: number;
            agent_id: string;
            ok: boolean;
            page?: {
                entries: {
                    /** Format: uint64 */
                    count: number;
                    /** Format: uint64 */
                    first_position: number;
                    /** Format: uint64 */
                    last_position: number;
                    latest: {
                        /** Format: date-time */
                        acked_at?: string | null;
                        /** Format: uint64 */
                        binding_generation: number;
                        binding_id: string;
                        entity_key?: string | null;
                        entry: {
                            entry_id: string;
                            /** Format: uint64 */
                            position: number;
                        };
                        event_name: string;
                        external_event_id?: string | null;
                        group_key?: string | null;
                        /** Format: date-time */
                        occurred_at: string;
                        operation_key?: string | null;
                        owner_agent_id: string;
                        /** Format: uint64 */
                        payload_size: number;
                        provenance: unknown;
                        /** Format: date-time */
                        received_at: string;
                        source: string;
                        subject?: string | null;
                        summary: string;
                        /** @enum {string} */
                        wake_class: "immediate" | "windowed" | "record_only";
                    };
                }[];
                has_more: boolean;
                /** Format: uint64 */
                last_position?: number | null;
                /** Format: uint64 */
                next_after_position: number;
            } | null;
        };
        /** AgentStatus */
        InboxAgentStatus: {
            bindings: {
                binding_id: string;
                gap_detected: boolean;
                /** Format: uint64 */
                generation: number;
                /** @enum {string} */
                kind: "external_trigger" | "mcp_subscription" | "webhook";
                last_error?: string | null;
                /** @enum {string} */
                status: "opening" | "active" | "paused" | "revoked" | "degraded";
                /**
                 * @default null
                 * @enum {string|null}
                 */
                stop_reason: "retired_on_terminal" | "expired" | "authorization_revoked" | "revoked" | null;
            }[];
            /** Format: uint64 */
            discharged_position: number;
            /** Format: uint64 */
            eligible_wake_position: number;
            /** Format: uint64 */
            head_position: number;
            last_wake_error?: string | null;
            /** Format: date-time */
            next_wake_retry_at?: string | null;
            /** Format: date-time */
            oldest_unread_at?: string | null;
            /**
             * Format: uint64
             * @description Highest position in the contiguous pruned prefix; zero if none.
             */
            retained_floor_position: number;
            /** Format: uint64 */
            unread_bytes: number;
            /** Format: uint64 */
            unread_count: number;
            /** Format: uint64 */
            wake_attempts: number;
            /** Format: date-time */
            wake_hold_until?: string | null;
            /** Format: date-time */
            wake_window_started_at?: string | null;
        };
        /** BusinessKeyPage */
        InboxBusinessKeyPage: {
            entries: {
                /** Format: date-time */
                acked_at?: string | null;
                /** Format: uint64 */
                binding_generation: number;
                binding_id: string;
                entity_key?: string | null;
                entry: {
                    entry_id: string;
                    /** Format: uint64 */
                    position: number;
                };
                event_name: string;
                external_event_id?: string | null;
                group_key?: string | null;
                /** Format: date-time */
                occurred_at: string;
                operation_key?: string | null;
                owner_agent_id: string;
                /** Format: uint64 */
                payload_size: number;
                provenance: unknown;
                /** Format: date-time */
                received_at: string;
                source: string;
                subject?: string | null;
                summary: string;
                /** @enum {string} */
                wake_class: "immediate" | "windowed" | "record_only";
            }[];
            has_more: boolean;
            /** Format: uint64 */
            next_after_position: number;
            /**
             * Format: uint64
             * @description Earlier deliveries can have been pruned; a miss is not durable proof
             *      that an event was never delivered or processed.
             */
            retained_floor_position: number;
        };
        /** ContextWindow */
        InboxContextWindow: {
            after: "more" | "natural_end" | "retention_truncated" | "uncertain";
            /** Format: uint64 */
            anchor_position: number;
            before: "more" | "natural_end" | "retention_truncated" | "uncertain";
            /** @description Entry metadata in ascending position order, including the anchor once. */
            entries: {
                /** Format: date-time */
                acked_at?: string | null;
                /** Format: uint64 */
                binding_generation: number;
                binding_id: string;
                entity_key?: string | null;
                entry: {
                    entry_id: string;
                    /** Format: uint64 */
                    position: number;
                };
                event_name: string;
                external_event_id?: string | null;
                group_key?: string | null;
                /** Format: date-time */
                occurred_at: string;
                operation_key?: string | null;
                owner_agent_id: string;
                /** Format: uint64 */
                payload_size: number;
                provenance: unknown;
                /** Format: date-time */
                received_at: string;
                source: string;
                subject?: string | null;
                summary: string;
                /** @enum {string} */
                wake_class: "immediate" | "windowed" | "record_only";
            }[];
            /**
             * Format: uint64
             * @description Highest position pruned for this owner, or zero. Applies even when `before` is `more`.
             */
            retained_floor_position: number;
            /** @enum {string} */
            scope: "same_conversation" | "anchor_only_no_reliable_key";
        };
        /** InboxEntryDetail */
        InboxEntryDetail: {
            metadata: {
                /** Format: date-time */
                acked_at?: string | null;
                /** Format: uint64 */
                binding_generation: number;
                binding_id: string;
                entity_key?: string | null;
                entry: {
                    entry_id: string;
                    /** Format: uint64 */
                    position: number;
                };
                event_name: string;
                external_event_id?: string | null;
                group_key?: string | null;
                /** Format: date-time */
                occurred_at: string;
                operation_key?: string | null;
                owner_agent_id: string;
                /** Format: uint64 */
                payload_size: number;
                provenance: unknown;
                /** Format: date-time */
                received_at: string;
                source: string;
                subject?: string | null;
                summary: string;
                /** @enum {string} */
                wake_class: "immediate" | "windowed" | "record_only";
            };
            payload?: ({
                content_type: string;
                payload_sha256: string;
                /** Format: uint64 */
                payload_size: number;
            } & ({
                payload_json: unknown;
            } | {
                payload_text: string;
            } | {
                payload_base64: string;
            })) | null;
        };
        /** InboxMcpSubscriptionAddResponse */
        InboxMcpSubscriptionAddResponse: {
            agent_id: string;
            binding_id: string;
            connector_id: string;
            created: boolean;
            delivery_mode: string;
            event_name: string;
            /** Format: uint64 */
            generation: number;
            ok: boolean;
            /** Format: uint64 */
            start_position: number;
            /** @enum {string} */
            status: "opening" | "active" | "paused" | "revoked" | "degraded";
        };
        /** InboxMcpSubscriptionDiagnosticListResponse */
        InboxMcpSubscriptionDiagnosticListResponse: {
            agent_id: string;
            items: {
                binding_id: string;
                diagnosis: {
                    /** @enum {string} */
                    automatic_recovery: "not_needed" | "possible" | "not_possible" | "unknown";
                    next_step: string;
                    /** @enum {string} */
                    reason_code: "healthy" | "opening" | "retired_on_terminal" | "expired" | "authorization_revoked" | "revoked" | "invalid_configuration" | "missing_reference" | "credentials_unavailable" | "temporary_network_failure" | "upstream_conflict" | "unknown";
                    rebuild_guidance?: string | null;
                };
                gap_detected: boolean;
                /** Format: uint64 */
                generation: number;
                has_checkpoint: boolean;
                /** @enum {string} */
                status: "opening" | "active" | "paused" | "revoked" | "degraded";
                /** @enum {string|null} */
                stop_reason?: "retired_on_terminal" | "expired" | "authorization_revoked" | "revoked" | null;
            }[];
            ok: boolean;
        };
        /** InboxMcpSubscriptionDiagnosticStatusResponse */
        InboxMcpSubscriptionDiagnosticStatusResponse: {
            ok: boolean;
            subscription: {
                binding_id: string;
                diagnosis: {
                    /** @enum {string} */
                    automatic_recovery: "not_needed" | "possible" | "not_possible" | "unknown";
                    next_step: string;
                    /** @enum {string} */
                    reason_code: "healthy" | "opening" | "retired_on_terminal" | "expired" | "authorization_revoked" | "revoked" | "invalid_configuration" | "missing_reference" | "credentials_unavailable" | "temporary_network_failure" | "upstream_conflict" | "unknown";
                    rebuild_guidance?: string | null;
                };
                gap_detected: boolean;
                /** Format: uint64 */
                generation: number;
                has_checkpoint: boolean;
                /** @enum {string} */
                status: "opening" | "active" | "paused" | "revoked" | "degraded";
                /** @enum {string|null} */
                stop_reason?: "retired_on_terminal" | "expired" | "authorization_revoked" | "revoked" | null;
            };
        };
        /** InboxMcpSubscriptionListResponse */
        InboxMcpSubscriptionListResponse: {
            agent_id: string;
            items: {
                arguments: {
                    [key: string]: unknown;
                };
                binding_id: string;
                connector_id: string;
                /** Format: date-time */
                created_at: string;
                delivery_mode: string;
                event_name: string;
                /** Format: date-time */
                expires_at?: string | null;
                /** @description Independent exact filters on the normalized metadata of one binding. */
                filters?: {
                    receive?: {
                        exclude?: {
                            event_name?: string[] | null;
                            group_key?: string[] | null;
                        } | null;
                        include?: {
                            event_name?: string[] | null;
                            group_key?: string[] | null;
                        } | null;
                    } | null;
                    wake?: {
                        exclude?: {
                            event_name?: string[] | null;
                            group_key?: string[] | null;
                        } | null;
                        include?: {
                            event_name?: string[] | null;
                            group_key?: string[] | null;
                        } | null;
                    } | null;
                } | null;
                gap_detected: boolean;
                /** Format: uint64 */
                generation: number;
                last_error?: string | null;
                /** Format: uint64 */
                max_hold_ms: number;
                /** @enum {string} */
                notify_policy: "coalesced" | "quiet";
                owner_agent_id: string;
                /** Format: uint64 */
                quiet_window_ms: number;
                remote_checkpoint?: string | null;
                retire_on_terminal: boolean;
                /** @enum {string} */
                status: "opening" | "active" | "paused" | "revoked" | "degraded";
                /** @enum {string|null} */
                stop_reason?: "retired_on_terminal" | "expired" | "authorization_revoked" | "revoked" | null;
                /** Format: date-time */
                updated_at: string;
            }[];
            ok: boolean;
        };
        /** InboxMcpSubscriptionRemoveResponse */
        InboxMcpSubscriptionRemoveResponse: {
            binding_id: string;
            /** Format: uint64 */
            generation: number;
            ok: boolean;
            owner_agent_id: string;
            /** @enum {string} */
            status: "opening" | "active" | "paused" | "revoked" | "degraded";
            /** @enum {string|null} */
            stop_reason?: "retired_on_terminal" | "expired" | "authorization_revoked" | "revoked" | null;
        };
        /** InboxMcpSubscriptionStatusResponse */
        InboxMcpSubscriptionStatusResponse: {
            ok: boolean;
            subscription: {
                arguments: {
                    [key: string]: unknown;
                };
                binding_id: string;
                connector_id: string;
                /** Format: date-time */
                created_at: string;
                delivery_mode: string;
                event_name: string;
                /** Format: date-time */
                expires_at?: string | null;
                /** @description Independent exact filters on the normalized metadata of one binding. */
                filters?: {
                    receive?: {
                        exclude?: {
                            event_name?: string[] | null;
                            group_key?: string[] | null;
                        } | null;
                        include?: {
                            event_name?: string[] | null;
                            group_key?: string[] | null;
                        } | null;
                    } | null;
                    wake?: {
                        exclude?: {
                            event_name?: string[] | null;
                            group_key?: string[] | null;
                        } | null;
                        include?: {
                            event_name?: string[] | null;
                            group_key?: string[] | null;
                        } | null;
                    } | null;
                } | null;
                gap_detected: boolean;
                /** Format: uint64 */
                generation: number;
                last_error?: string | null;
                /** Format: uint64 */
                max_hold_ms: number;
                /** @enum {string} */
                notify_policy: "coalesced" | "quiet";
                owner_agent_id: string;
                /** Format: uint64 */
                quiet_window_ms: number;
                remote_checkpoint?: string | null;
                retire_on_terminal: boolean;
                /** @enum {string} */
                status: "opening" | "active" | "paused" | "revoked" | "degraded";
                /** @enum {string|null} */
                stop_reason?: "retired_on_terminal" | "expired" | "authorization_revoked" | "revoked" | null;
                /** Format: date-time */
                updated_at: string;
            };
        };
        /** InboxNotificationList */
        InboxNotificationList: {
            items: {
                /** Format: date-time */
                created_at: string;
                id: string;
                /** @enum {string} */
                kind: "operator_first_brief" | "work_item_completed" | "operator_input_required";
                summary?: string | null;
                target: {
                    agent_id: string;
                    work_item_id?: string | null;
                };
                title?: string | null;
            }[];
        };
        /** ReadPage */
        InboxReadPage: {
            entries: {
                /** Format: uint64 */
                count: number;
                /** Format: uint64 */
                first_position: number;
                /** Format: uint64 */
                last_position: number;
                latest: {
                    /** Format: date-time */
                    acked_at?: string | null;
                    /** Format: uint64 */
                    binding_generation: number;
                    binding_id: string;
                    entity_key?: string | null;
                    entry: {
                        entry_id: string;
                        /** Format: uint64 */
                        position: number;
                    };
                    event_name: string;
                    external_event_id?: string | null;
                    group_key?: string | null;
                    /** Format: date-time */
                    occurred_at: string;
                    operation_key?: string | null;
                    owner_agent_id: string;
                    /** Format: uint64 */
                    payload_size: number;
                    provenance: unknown;
                    /** Format: date-time */
                    received_at: string;
                    source: string;
                    subject?: string | null;
                    summary: string;
                    /** @enum {string} */
                    wake_class: "immediate" | "windowed" | "record_only";
                };
            }[];
            has_more: boolean;
            /** Format: uint64 */
            last_position?: number | null;
            /** Format: uint64 */
            next_after_position: number;
        };
        /** InboxWebhookEnsureRequest */
        InboxWebhookEnsureRequest: {
            /**
             * @description Independent exact filters on the normalized metadata of one binding.
             * @default null
             */
            filters: {
                receive?: {
                    exclude?: {
                        event_name?: string[] | null;
                        group_key?: string[] | null;
                    } | null;
                    include?: {
                        event_name?: string[] | null;
                        group_key?: string[] | null;
                    } | null;
                } | null;
                wake?: {
                    exclude?: {
                        event_name?: string[] | null;
                        group_key?: string[] | null;
                    } | null;
                    include?: {
                        event_name?: string[] | null;
                        group_key?: string[] | null;
                    } | null;
                } | null;
            } | null;
            /**
             * Format: uint64
             * @default null
             */
            max_hold_ms: number | null;
            /** @default null */
            name: string | null;
            /**
             * @default null
             * @enum {string|null}
             */
            policy: "coalesced" | "quiet" | null;
            /**
             * Format: uint64
             * @default null
             */
            quiet_window_ms: number | null;
        };
        /** InboxWebhookEnsureResponse */
        InboxWebhookEnsureResponse: {
            agent_id: string;
            binding_id: string;
            /** Format: uint64 */
            generation: number;
            ok: boolean;
            rotated: boolean;
            /** @enum {string} */
            status: "opening" | "active" | "paused" | "revoked" | "degraded";
            token_fingerprint: string;
            webhook_name: string;
            webhook_url: string;
        };
        /** InboxWebhookListResponse */
        InboxWebhookListResponse: {
            agent_id: string;
            callback_base_url_is_loopback: boolean;
            items: {
                binding_id: string;
                callback_base_url_is_loopback: boolean;
                /** Format: date-time */
                created_at?: string | null;
                /** @description Independent exact filters on the normalized metadata of one binding. */
                filters?: {
                    receive?: {
                        exclude?: {
                            event_name?: string[] | null;
                            group_key?: string[] | null;
                        } | null;
                        include?: {
                            event_name?: string[] | null;
                            group_key?: string[] | null;
                        } | null;
                    } | null;
                    wake?: {
                        exclude?: {
                            event_name?: string[] | null;
                            group_key?: string[] | null;
                        } | null;
                        include?: {
                            event_name?: string[] | null;
                            group_key?: string[] | null;
                        } | null;
                    } | null;
                } | null;
                gap_detected: boolean;
                /** Format: uint64 */
                generation: number;
                last_error?: string | null;
                /** Format: uint64 */
                max_hold_ms: number;
                /** @enum {string} */
                notify_policy: "coalesced" | "quiet";
                /** Format: uint64 */
                quiet_window_ms: number;
                /** @enum {string} */
                status: "opening" | "active" | "paused" | "revoked" | "degraded";
                token_fingerprint: string;
                /** Format: date-time */
                updated_at?: string | null;
                webhook_name: string;
            }[];
            ok: boolean;
        };
        /** InboxWebhookRevokeRequest */
        InboxWebhookRevokeRequest: {
            /** @default null */
            name: string | null;
        };
        /** InboxWebhookRevokeResponse */
        InboxWebhookRevokeResponse: {
            agent_id: string;
            binding_id: string;
            /** Format: uint64 */
            generation: number;
            ok: boolean;
            /** @enum {string} */
            status: "opening" | "active" | "paused" | "revoked" | "degraded";
            webhook_name: string;
        };
        /** InboxWebhookRotateRequest */
        InboxWebhookRotateRequest: {
            /** @default null */
            name: string | null;
        };
        /** @description Baseline request DTO schema. Per-field schemas will be tightened as HTTP envelope and DTO contracts stabilize. */
        IncomingOrigin: {
            [key: string]: unknown;
        };
        /**
         * InputWithdrawal
         * @description Successful withdrawal outcome. `first_withdrawal` is false for idempotent
         *      retries that found the terminal marker.
         */
        InputWithdrawal: {
            agent_id: string;
            first_withdrawal: boolean;
            message_id: string;
            withdrawn_at: string;
        };
        /** @description Baseline request DTO schema. Per-field schemas will be tightened as HTTP envelope and DTO contracts stabilize. */
        InstallSkillRequest: {
            [key: string]: unknown;
        };
        /** @description Baseline request DTO schema. Per-field schemas will be tightened as HTTP envelope and DTO contracts stabilize. */
        InstallTemplateRequest: {
            [key: string]: unknown;
        };
        JobResponse: {
            job: {
                /** Format: date-time */
                created_at: string;
                error?: string;
                id: string;
                items: {
                    [key: string]: unknown;
                }[];
                kind: string;
                phase: string;
                progress: {
                    [key: string]: unknown;
                };
                result?: {
                    [key: string]: unknown;
                };
                /** @enum {string} */
                status: "queued" | "running" | "completed" | "failed";
                summary: string;
                /** Format: date-time */
                updated_at: string;
            } & {
                [key: string]: unknown;
            };
            ok: boolean;
        };
        /** @description Arbitrary JSON value. Used as a conservative baseline for routes whose DTO is not yet stabilized. */
        JsonValue: unknown;
        ManagedWorktreeProjectionMetadata: {
            original_branch: string;
            original_cwd: string;
            worktree_branch: string;
            worktree_path: string;
        };
        /** MarkBriefReadRequest */
        MarkBriefReadRequest: {
            /** Format: uint64 */
            read_through_event_seq: number;
        };
        MarkBriefReadResult: {
            /** Format: int64 */
            applied_read_through_event_seq: number;
            state: components["schemas"]["BriefReadState"];
        };
        /** McpConnectorSessionKillRequest */
        McpConnectorSessionKillRequest: {
            session_key: string;
        };
        /** McpConnectorSessionKillResponse */
        McpConnectorSessionKillResponse: {
            /** Format: uint32 */
            child_pid?: number | null;
            connector_id: string;
            killed: boolean;
            ok: boolean;
            session_key: string;
        };
        /** McpConnectorSessionListResponse */
        McpConnectorSessionListResponse: {
            agent_id?: string | null;
            connector_id: string;
            items: {
                agent_id?: string | null;
                /** Format: uint32 */
                child_pid?: number | null;
                connector_id: string;
                exclusive_keys?: string[];
                idle: boolean;
                /** Format: uint64 */
                idle_for_secs: number;
                /** Format: uint64 */
                idle_ttl_secs: number;
                in_flight: boolean;
                /** Format: date-time */
                last_activity_at: string;
                /** Format: uint64 */
                reuse_count: number;
                scope: string;
                session_key: string;
                transport: string;
            }[];
            ok: boolean;
        };
        /** McpConnectorSessionRestartResponse */
        McpConnectorSessionRestartResponse: {
            connector_id: string;
            /** Format: uint */
            evicted_pooled_sessions: number;
            ok: boolean;
            /** Format: uint */
            restarted_subscription_workers: number;
            /** Format: uint */
            stopped_subscription_workers: number;
        };
        /** McpInstallationListResponse */
        McpInstallationListResponse: {
            agent_id: string;
            items: {
                connector_id: string;
                granted_events: string[];
                granted_tools: string[];
                has_credential_profile: boolean;
                transport: string;
            }[];
            ok: boolean;
        };
        /** McpSubscriptionAddRequest */
        McpSubscriptionAddRequest: {
            /** @default {} */
            arguments: {
                [key: string]: unknown;
            };
            connector_id?: string | null;
            /** @enum {string|null} */
            delivery?: "auto" | "poll" | "stream" | null;
            /** @default  */
            event_name: string;
            /** @description Independent exact filters on the normalized metadata of one binding. */
            filters?: {
                receive?: {
                    exclude?: {
                        event_name?: string[] | null;
                        group_key?: string[] | null;
                    } | null;
                    include?: {
                        event_name?: string[] | null;
                        group_key?: string[] | null;
                    } | null;
                } | null;
                wake?: {
                    exclude?: {
                        event_name?: string[] | null;
                        group_key?: string[] | null;
                    } | null;
                    include?: {
                        event_name?: string[] | null;
                        group_key?: string[] | null;
                    } | null;
                } | null;
            } | null;
            /** Format: uint64 */
            max_hold_ms?: number | null;
            /** @enum {string|null} */
            policy?: "coalesced" | "quiet" | null;
            /** Format: uint64 */
            quiet_window_ms?: number | null;
            retire_on_terminal?: boolean | null;
            /** Format: uint64 */
            ttl_ms?: number | null;
        };
        /** McpToolCallRequest */
        McpToolCallRequest: {
            /** @default null */
            arguments: unknown;
            tool_name: string;
        };
        /** McpToolCallResponse */
        McpToolCallResponse: {
            agent_id: string;
            connector_id: string;
            content: unknown[];
            is_error: boolean;
            meta?: unknown;
            ok: boolean;
            structured_content?: unknown;
            tool_name: string;
        };
        /** McpToolListResponse */
        McpToolListResponse: {
            agent_id: string;
            connector_id: string;
            ok: boolean;
            tools: {
                description?: string | null;
                input_schema?: unknown;
                name: string;
                output_schema?: unknown;
                title?: string | null;
            }[];
        };
        /** MemoryGetRequest */
        MemoryGetRequest: {
            agent_id?: string | null;
            /** Format: uint */
            max_chars?: number | null;
            source_ref: string;
        };
        /** MemoryGetResult */
        MemoryGetResult: {
            agent_id: string;
            content: string;
            kind: string;
            metadata: unknown;
            scope_kind: string;
            source_path?: string | null;
            source_ref: string;
            title: string;
            truncated: boolean;
            /** Format: date-time */
            updated_at: string;
            workspace_id?: string | null;
        };
        /** ModelConfigMigrationReport */
        ModelConfigMigrationReport: {
            agent_state: {
                backup_path?: string | null;
                changed: boolean;
                fields: {
                    current: string;
                    error?: string | null;
                    location: string;
                    proposed?: string | null;
                    /** @enum {string} */
                    status: "canonical" | "legacy" | "invalid" | "ambiguous";
                }[];
            };
            changed: boolean;
            config: {
                backup_path?: string | null;
                changed: boolean;
                fields: {
                    current: string;
                    error?: string | null;
                    location: string;
                    proposed?: string | null;
                    /** @enum {string} */
                    status: "canonical" | "legacy" | "invalid" | "ambiguous";
                }[];
            };
            config_file_path: string;
            ok: boolean;
            runtime_db_path: string;
            write: boolean;
        };
        /** ModelConfigMigrationRequest */
        ModelConfigMigrationRequest: {
            /** @default false */
            write: boolean;
        };
        /** NativeSessionResponse */
        NativeSessionResponse: {
            credential: string;
            /** Format: date-time */
            expires_at?: string | null;
            ok: boolean;
            user_id: string;
        };
        /** @enum {string} */
        OperatorAttentionKind: "waiting_for_operator" | "blocked" | "cleanup_required" | "deletion_needs_attention";
        OperatorAttentionProjection: {
            kind: components["schemas"]["OperatorAttentionKind"];
            reason: string;
            /** Format: date-time */
            since: string;
        };
        /** @description Baseline request DTO schema. Per-field schemas will be tightened as HTTP envelope and DTO contracts stabilize. */
        OperatorIngressRequest: {
            [key: string]: unknown;
        };
        /** @description Baseline request DTO schema. Per-field schemas will be tightened as HTTP envelope and DTO contracts stabilize. */
        OperatorTransportBindingRequest: {
            [key: string]: unknown;
        };
        /** PairingIssueResponse */
        PairingIssueResponse: {
            /** Format: date-time */
            expires_at: string;
            ticket: string;
        };
        /** PairingRedeemRequest */
        PairingRedeemRequest: {
            ticket: string;
        };
        /** PerformanceDiagnosticsSnapshot */
        PerformanceDiagnosticsSnapshot: {
            /** @default [] */
            attribution: {
                /** Format: uint64 */
                count: number;
                /** Format: uint64 */
                max_ns: number;
                name: string;
                /** Format: uint64 */
                rows: number;
                /** Format: uint64 */
                total_ns: number;
            }[];
            captured_at: string;
            /**
             * @default {
             *       "capability_unavailable": 0,
             *       "cursor_failures": 0,
             *       "legacy_unattributed_briefs": 0,
             *       "limit_failures": 0,
             *       "payload_failures": 0,
             *       "queries": [],
             *       "resets": {
             *         "agent_not_found": 0,
             *         "cursor_ahead": 0,
             *         "event_log_epoch_mismatch": 0,
             *         "query_version_mismatch": 0,
             *         "replay_limit_exceeded": 0,
             *         "retention_expired": 0,
             *         "schema_version_mismatch": 0,
             *         "slow_consumer": 0,
             *         "stream_recovery_failed": 0,
             *         "visibility_scope_mismatch": 0
             *       },
             *       "shadow_matches": 0,
             *       "shadow_mismatches": 0,
             *       "slow_consumers": 0,
             *       "timeouts": 0
             *     }
             */
            conversation: {
                /** Format: uint64 */
                capability_unavailable: number;
                /** Format: uint64 */
                cursor_failures: number;
                /** Format: uint64 */
                legacy_unattributed_briefs: number;
                /** Format: uint64 */
                limit_failures: number;
                /** Format: uint64 */
                payload_failures: number;
                queries: {
                    /** Format: double */
                    avg_bytes?: number | null;
                    /** Format: double */
                    avg_ms: number;
                    /** Format: uint64 */
                    count: number;
                    /** Format: uint64 */
                    max_ms: number;
                    name: string;
                    /**
                     * Format: uint64
                     * @default 0
                     */
                    p50_ms: number;
                    /**
                     * Format: uint64
                     * @default 0
                     */
                    p95_ms: number;
                    /**
                     * Format: uint64
                     * @default 0
                     */
                    p99_ms: number;
                    /** Format: uint64 */
                    total_bytes?: number | null;
                    /** Format: uint64 */
                    total_ms: number;
                }[];
                resets: {
                    /** Format: uint64 */
                    agent_not_found: number;
                    /** Format: uint64 */
                    cursor_ahead: number;
                    /** Format: uint64 */
                    event_log_epoch_mismatch: number;
                    /** Format: uint64 */
                    query_version_mismatch: number;
                    /** Format: uint64 */
                    replay_limit_exceeded: number;
                    /** Format: uint64 */
                    retention_expired: number;
                    /** Format: uint64 */
                    schema_version_mismatch: number;
                    /** Format: uint64 */
                    slow_consumer: number;
                    /** Format: uint64 */
                    stream_recovery_failed: number;
                    /** Format: uint64 */
                    visibility_scope_mismatch: number;
                };
                /** Format: uint64 */
                shadow_matches: number;
                /** Format: uint64 */
                shadow_mismatches: number;
                /** Format: uint64 */
                slow_consumers: number;
                /** Format: uint64 */
                timeouts: number;
            };
            db: {
                /** Format: double */
                avg_bytes?: number | null;
                /** Format: double */
                avg_ms: number;
                /** Format: uint64 */
                count: number;
                /** Format: uint64 */
                max_ms: number;
                name: string;
                /**
                 * Format: uint64
                 * @default 0
                 */
                p50_ms: number;
                /**
                 * Format: uint64
                 * @default 0
                 */
                p95_ms: number;
                /**
                 * Format: uint64
                 * @default 0
                 */
                p99_ms: number;
                /** Format: uint64 */
                total_bytes?: number | null;
                /** Format: uint64 */
                total_ms: number;
            }[];
            /**
             * @default {
             *       "dropped_traces": 0,
             *       "filtered_traces": 0,
             *       "persisted_traces": 0,
             *       "queue_depth": 0,
             *       "queued_traces": 0,
             *       "retention_deleted_traces": 0,
             *       "writer_failures": 0
             *     }
             */
            diagnostics_writer: {
                /** Format: uint64 */
                dropped_traces: number;
                /** Format: uint64 */
                filtered_traces: number;
                /** Format: uint64 */
                persisted_traces: number;
                /** Format: uint64 */
                queue_depth: number;
                /** Format: uint64 */
                queued_traces: number;
                /** Format: uint64 */
                retention_deleted_traces: number;
                /** Format: uint64 */
                writer_failures: number;
            };
            http: {
                /** Format: double */
                avg_bytes?: number | null;
                /** Format: double */
                avg_ms: number;
                /** Format: uint64 */
                count: number;
                /** Format: uint64 */
                max_ms: number;
                name: string;
                /**
                 * Format: uint64
                 * @default 0
                 */
                p50_ms: number;
                /**
                 * Format: uint64
                 * @default 0
                 */
                p95_ms: number;
                /**
                 * Format: uint64
                 * @default 0
                 */
                p99_ms: number;
                /** Format: uint64 */
                total_bytes?: number | null;
                /** Format: uint64 */
                total_ms: number;
            }[];
            /**
             * @default {
             *       "foreground_queue_depth": 0,
             *       "foreground_timeouts": 0,
             *       "maintenance_queue_depth": 0,
             *       "maintenance_timeouts": 0,
             *       "max_foreground_queue_depth": 0,
             *       "max_maintenance_queue_depth": 0,
             *       "max_queue_depth": 0,
             *       "operations": [],
             *       "queue_depth": 0
             *     }
             */
            memory_index_writer: {
                /** Format: uint64 */
                foreground_queue_depth: number;
                /** Format: uint64 */
                foreground_timeouts: number;
                /** Format: uint64 */
                maintenance_queue_depth: number;
                /** Format: uint64 */
                maintenance_timeouts: number;
                /** Format: uint64 */
                max_foreground_queue_depth: number;
                /** Format: uint64 */
                max_maintenance_queue_depth: number;
                /** Format: uint64 */
                max_queue_depth: number;
                operations: {
                    operation: string;
                    queue_wait: {
                        /** Format: double */
                        avg_bytes?: number | null;
                        /** Format: double */
                        avg_ms: number;
                        /** Format: uint64 */
                        count: number;
                        /** Format: uint64 */
                        max_ms: number;
                        name: string;
                        /**
                         * Format: uint64
                         * @default 0
                         */
                        p50_ms: number;
                        /**
                         * Format: uint64
                         * @default 0
                         */
                        p95_ms: number;
                        /**
                         * Format: uint64
                         * @default 0
                         */
                        p99_ms: number;
                        /** Format: uint64 */
                        total_bytes?: number | null;
                        /** Format: uint64 */
                        total_ms: number;
                    };
                    /** Format: uint64 */
                    timeouts: number;
                }[];
                /** Format: uint64 */
                queue_depth: number;
            };
            /** Format: uint64 */
            process_uptime_ms: number;
            projection_gate: {
                /** Format: uint64 */
                active_permits: number;
                /** Format: uint64 */
                cache_hits: number;
                /** Format: uint64 */
                cache_misses: number;
                /** Format: uint64 */
                cancelled: number;
                /** Format: uint64 */
                failed: number;
                /** Format: uint64 */
                joined_waiters: number;
                /** Format: uint64 */
                leaders: number;
                /** Format: uint64 */
                max_active_permits: number;
                /** Format: uint64 */
                rejected: number;
                /** Format: uint64 */
                stale_expired: number;
                /** Format: uint64 */
                stale_served: number;
            };
            /**
             * @default {
             *       "assembly": {
             *         "avg_ms": 0,
             *         "count": 0,
             *         "max_ms": 0,
             *         "name": "",
             *         "p50_ms": 0,
             *         "p95_ms": 0,
             *         "p99_ms": 0,
             *         "total_ms": 0
             *       },
             *       "failures": 0,
             *       "member_rows": 0
             *     }
             */
            projection_snapshot: {
                assembly: {
                    /** Format: double */
                    avg_bytes?: number | null;
                    /** Format: double */
                    avg_ms: number;
                    /** Format: uint64 */
                    count: number;
                    /** Format: uint64 */
                    max_ms: number;
                    name: string;
                    /**
                     * Format: uint64
                     * @default 0
                     */
                    p50_ms: number;
                    /**
                     * Format: uint64
                     * @default 0
                     */
                    p95_ms: number;
                    /**
                     * Format: uint64
                     * @default 0
                     */
                    p99_ms: number;
                    /** Format: uint64 */
                    total_bytes?: number | null;
                    /** Format: uint64 */
                    total_ms: number;
                };
                /** Format: uint64 */
                failures: number;
                /**
                 * Format: uint64
                 * @description Total members in successfully assembled snapshots.
                 */
                member_rows: number;
            };
            projections: {
                /** Format: double */
                avg_bytes?: number | null;
                /** Format: double */
                avg_ms: number;
                /** Format: uint64 */
                count: number;
                /** Format: uint64 */
                max_ms: number;
                name: string;
                /**
                 * Format: uint64
                 * @default 0
                 */
                p50_ms: number;
                /**
                 * Format: uint64
                 * @default 0
                 */
                p95_ms: number;
                /**
                 * Format: uint64
                 * @default 0
                 */
                p99_ms: number;
                /** Format: uint64 */
                total_bytes?: number | null;
                /** Format: uint64 */
                total_ms: number;
            }[];
            provider: {
                /** Format: double */
                avg_bytes?: number | null;
                /** Format: double */
                avg_ms: number;
                /** Format: uint64 */
                count: number;
                /** Format: uint64 */
                max_ms: number;
                name: string;
                /**
                 * Format: uint64
                 * @default 0
                 */
                p50_ms: number;
                /**
                 * Format: uint64
                 * @default 0
                 */
                p95_ms: number;
                /**
                 * Format: uint64
                 * @default 0
                 */
                p99_ms: number;
                /** Format: uint64 */
                total_bytes?: number | null;
                /** Format: uint64 */
                total_ms: number;
            }[];
            /**
             * @description Process-lifetime reader-pool diagnostics for the `runtime_db` resource
             *      scope, aggregated across every connected owner. Older snapshots omit
             *      this field and deserialize as empty.
             * @default []
             */
            reader_pools: {
                /**
                 * @description Fixed-bucket latency distribution.
                 *
                 *      `buckets` is cumulative: each entry counts observations at or below its
                 *      upper bound, and the last entry is `+Inf`. Bounds are the shared fixed
                 *      millisecond bounds, so they never depend on the workload.
                 */
                checkout_duration: {
                    buckets: {
                        /**
                         * Format: uint64
                         * @description Cumulative observation count at or below `upper_bound_ms`.
                         */
                        count: number;
                        /**
                         * Format: uint64
                         * @description Inclusive upper bound in milliseconds; `None` denotes `+Inf`.
                         */
                        upper_bound_ms?: number | null;
                    }[];
                    /** Format: uint64 */
                    count: number;
                    /** Format: uint64 */
                    max_ns: number;
                    /** Format: uint64 */
                    total_ns: number;
                };
                /** Format: uint64 */
                checkouts_cancelled: number;
                /** Format: uint64 */
                checkouts_failed: number;
                /** Format: uint64 */
                checkouts_started: number;
                /** Format: uint64 */
                checkouts_succeeded: number;
                /** Format: uint64 */
                checkouts_timed_out: number;
                /**
                 * Format: uint64
                 * @description Sum of live pools' configured capacities.
                 */
                configured_capacity: number;
                /**
                 * @description Fixed-bucket latency distribution.
                 *
                 *      `buckets` is cumulative: each entry counts observations at or below its
                 *      upper bound, and the last entry is `+Inf`. Bounds are the shared fixed
                 *      millisecond bounds, so they never depend on the workload.
                 */
                connect_duration: {
                    buckets: {
                        /**
                         * Format: uint64
                         * @description Cumulative observation count at or below `upper_bound_ms`.
                         */
                        count: number;
                        /**
                         * Format: uint64
                         * @description Inclusive upper bound in milliseconds; `None` denotes `+Inf`.
                         */
                        upper_bound_ms?: number | null;
                    }[];
                    /** Format: uint64 */
                    count: number;
                    /** Format: uint64 */
                    max_ns: number;
                    /** Format: uint64 */
                    total_ns: number;
                };
                /**
                 * Format: uint64
                 * @description Live configured connections (`ConnectionOpened` minus `ConnectionClosed`).
                 */
                connections: number;
                /** Format: uint64 */
                connections_closed: number;
                /** Format: uint64 */
                connections_opened: number;
                /** Format: uint64 */
                connects_failed: number;
                /** Format: uint64 */
                connects_started: number;
                /** Format: uint64 */
                connects_succeeded: number;
                /**
                 * Format: uint64
                 * @description `connections` minus `in_use`, floored at zero.
                 */
                idle: number;
                /**
                 * Format: uint64
                 * @description Live application lease holders (`LeaseStarted` minus `LeaseFinished`).
                 */
                in_use: number;
                /**
                 * Format: uint64
                 * @description Live pool facades (`Created` minus `Dropped`).
                 */
                instances: number;
                /** Format: uint64 */
                instances_created: number;
                /** Format: uint64 */
                instances_dropped: number;
                /**
                 * @description Fixed-bucket latency distribution.
                 *
                 *      `buckets` is cumulative: each entry counts observations at or below its
                 *      upper bound, and the last entry is `+Inf`. Bounds are the shared fixed
                 *      millisecond bounds, so they never depend on the workload.
                 */
                lease_duration: {
                    buckets: {
                        /**
                         * Format: uint64
                         * @description Cumulative observation count at or below `upper_bound_ms`.
                         */
                        count: number;
                        /**
                         * Format: uint64
                         * @description Inclusive upper bound in milliseconds; `None` denotes `+Inf`.
                         */
                        upper_bound_ms?: number | null;
                    }[];
                    /** Format: uint64 */
                    count: number;
                    /** Format: uint64 */
                    max_ns: number;
                    /** Format: uint64 */
                    total_ns: number;
                };
                /** Format: uint64 */
                leases_finished: number;
                /** Format: uint64 */
                leases_started: number;
                /**
                 * @description Fixed reader-pool role dimension.
                 *
                 *      Roles are the only permitted role label values in exported metrics;
                 *      runtime code must not invent additional roles or free-form owner labels.
                 * @enum {string}
                 */
                role: "ordinary" | "preparation";
                /**
                 * Format: uint64
                 * @description Checkouts that started and have not finished yet. Execution time is not
                 *      part of checkout waiting.
                 */
                waiting: number;
            }[];
            /**
             * @default {
             *       "assembly": {
             *         "avg_ms": 0,
             *         "count": 0,
             *         "max_ms": 0,
             *         "name": "",
             *         "p50_ms": 0,
             *         "p95_ms": 0,
             *         "p99_ms": 0,
             *         "total_ms": 0
             *       },
             *       "failures": 0,
             *       "member_rows": 0
             *     }
             */
            roster_snapshot: {
                assembly: {
                    /** Format: double */
                    avg_bytes?: number | null;
                    /** Format: double */
                    avg_ms: number;
                    /** Format: uint64 */
                    count: number;
                    /** Format: uint64 */
                    max_ms: number;
                    name: string;
                    /**
                     * Format: uint64
                     * @default 0
                     */
                    p50_ms: number;
                    /**
                     * Format: uint64
                     * @default 0
                     */
                    p95_ms: number;
                    /**
                     * Format: uint64
                     * @default 0
                     */
                    p99_ms: number;
                    /** Format: uint64 */
                    total_bytes?: number | null;
                    /** Format: uint64 */
                    total_ms: number;
                };
                /** Format: uint64 */
                failures: number;
                /**
                 * Format: uint64
                 * @description Total members in successfully assembled snapshots.
                 */
                member_rows: number;
            };
            /**
             * @default {
             *       "busy": false,
             *       "checkpointed_frames": 0,
             *       "elapsed_ms": 0,
             *       "last_pass_at": null,
             *       "log_frames": 0,
             *       "wal_bytes_after": 0,
             *       "wal_bytes_before": 0
             *     }
             */
            runtime_db_wal: {
                busy: boolean;
                /** Format: uint64 */
                checkpointed_frames: number;
                /** Format: uint64 */
                elapsed_ms: number;
                /**
                 * @description RFC 3339 timestamp of the last maintenance checkpoint pass; `None`
                 *      until the daemon completes its first round.
                 * @default null
                 */
                last_pass_at: string | null;
                /** Format: uint64 */
                log_frames: number;
                /** Format: uint64 */
                wal_bytes_after: number;
                /** Format: uint64 */
                wal_bytes_before: number;
            };
            scheduler: {
                /** Format: double */
                avg_bytes?: number | null;
                /** Format: double */
                avg_ms: number;
                /** Format: uint64 */
                count: number;
                /** Format: uint64 */
                max_ms: number;
                name: string;
                /**
                 * Format: uint64
                 * @default 0
                 */
                p50_ms: number;
                /**
                 * Format: uint64
                 * @default 0
                 */
                p95_ms: number;
                /**
                 * Format: uint64
                 * @default 0
                 */
                p99_ms: number;
                /** Format: uint64 */
                total_bytes?: number | null;
                /** Format: uint64 */
                total_ms: number;
            }[];
            /** @default [] */
            tools: {
                /** Format: double */
                avg_bytes?: number | null;
                /** Format: double */
                avg_ms: number;
                /** Format: uint64 */
                count: number;
                /** Format: uint64 */
                max_ms: number;
                name: string;
                /**
                 * Format: uint64
                 * @default 0
                 */
                p50_ms: number;
                /**
                 * Format: uint64
                 * @default 0
                 */
                p95_ms: number;
                /**
                 * Format: uint64
                 * @default 0
                 */
                p99_ms: number;
                /** Format: uint64 */
                total_bytes?: number | null;
                /** Format: uint64 */
                total_ms: number;
            }[];
            turn: {
                /** Format: double */
                avg_bytes?: number | null;
                /** Format: double */
                avg_ms: number;
                /** Format: uint64 */
                count: number;
                /** Format: uint64 */
                max_ms: number;
                name: string;
                /**
                 * Format: uint64
                 * @default 0
                 */
                p50_ms: number;
                /**
                 * Format: uint64
                 * @default 0
                 */
                p95_ms: number;
                /**
                 * Format: uint64
                 * @default 0
                 */
                p99_ms: number;
                /** Format: uint64 */
                total_bytes?: number | null;
                /** Format: uint64 */
                total_ms: number;
            }[];
        };
        /** PickWorkItemRequest */
        PickWorkItemRequest: {
            /** @enum {string|null} */
            authority_class?: "operator_instruction" | "runtime_instruction" | "integration_signal" | "external_evidence" | null;
            /** @default false */
            clear_blocker: boolean;
            /**
             * @description Declaration-based provenance supplied to a CLI launched by an agent.
             *
             *      These values describe the caller and its source activation, but are not
             *      authentication material. A local process can forge them.
             */
            invocation_context?: {
                caller_agent_id: string;
                /** @enum {string|null} */
                inherited_authority_class?: "operator_instruction" | "runtime_instruction" | "integration_signal" | "external_evidence" | null;
                source_activation_id?: string | null;
                source_task_id?: string | null;
                source_turn_id?: string | null;
                source_work_item_id?: string | null;
            } | null;
            reason?: string | null;
        };
        /** PickWorkItemResponse */
        PickWorkItemResponse: {
            current_work_item: {
                agent_id: string;
                /** @description Descriptive note; never used as a scheduling gate. */
                blocked_by?: string | null;
                /** @description Historical wait-derived blocker metadata. New waits do not write it. */
                blocked_by_wait_id?: string | null;
                completion_intent?: {
                    /** Format: date-time */
                    created_at: string;
                    /** Format: uint64 */
                    expected_work_revision: number;
                    /** @enum {string} */
                    report_requirement: "required";
                    /** @enum {string} */
                    report_state: "pending" | "bound" | "missing";
                    result_brief_id?: string | null;
                    source_activation_id?: string | null;
                    source_message_id?: string | null;
                    source_turn_id?: string | null;
                    /** Format: date-time */
                    updated_at: string;
                    work_item_id: string;
                } | null;
                /** Format: date-time */
                created_at: string;
                id: string;
                objective: string;
                /**
                 * Format: date-time
                 * @description Stable entry timestamp of the current manual park (`blocked_by` set or
                 *      `plan_status == NeedsInput`). Stamped on entering the park and cleared
                 *      when leaving it, so attention `since` stays stable across unrelated
                 *      objective/todo edits.
                 */
                parked_at?: string | null;
                plan_artifact?: {
                    /** Format: uint64 */
                    bytes: number;
                    hash: string;
                    /** @default  */
                    owner_agent_id: string;
                    path: string;
                    preview: string;
                    preview_complete: boolean;
                    /** @default  */
                    relative_path: string;
                    /** Format: date-time */
                    updated_at: string;
                    workspace_alias?: string | null;
                    /** @default agent_home */
                    workspace_id: string;
                } | null;
                /** @enum {string} */
                plan_status: "draft" | "ready" | "needs_input";
                /**
                 * Format: date-time
                 * @description Historical blocker recheck deadline; no longer scheduled.
                 */
                recheck_at?: string | null;
                /** Format: date-time */
                recheck_consumed_at?: string | null;
                result_brief_id?: string | null;
                result_summary?: string | null;
                /**
                 * Format: uint64
                 * @default 1
                 */
                revision: number;
                /** @enum {string} */
                state: "open" | "completing" | "completed";
                todo_list?: {
                    /** @enum {string} */
                    state: "pending" | "in_progress" | "completed";
                    text: string;
                }[];
                turn_id?: string | null;
                /** Format: date-time */
                updated_at: string;
                work_refs?: {
                    /** @enum {string} */
                    kind: "file" | "tool_execution" | "issue" | "pr" | "url" | "memory" | "task" | "wait" | "workspace" | "other";
                    /** Format: date-time */
                    last_seen_at: string;
                    metadata?: {
                        [key: string]: unknown;
                    };
                    reason: string;
                    ref: string;
                    source_ref?: string | null;
                    /** @enum {string} */
                    status: "active" | "resolved" | "stale" | "archived";
                    title?: string | null;
                }[];
                /** @default agent_home */
                workspace_id: string;
            };
            current_work_item_id: string;
            previous_work_item?: {
                agent_id: string;
                /** @description Descriptive note; never used as a scheduling gate. */
                blocked_by?: string | null;
                /** @description Historical wait-derived blocker metadata. New waits do not write it. */
                blocked_by_wait_id?: string | null;
                completion_intent?: {
                    /** Format: date-time */
                    created_at: string;
                    /** Format: uint64 */
                    expected_work_revision: number;
                    /** @enum {string} */
                    report_requirement: "required";
                    /** @enum {string} */
                    report_state: "pending" | "bound" | "missing";
                    result_brief_id?: string | null;
                    source_activation_id?: string | null;
                    source_message_id?: string | null;
                    source_turn_id?: string | null;
                    /** Format: date-time */
                    updated_at: string;
                    work_item_id: string;
                } | null;
                /** Format: date-time */
                created_at: string;
                id: string;
                objective: string;
                /**
                 * Format: date-time
                 * @description Stable entry timestamp of the current manual park (`blocked_by` set or
                 *      `plan_status == NeedsInput`). Stamped on entering the park and cleared
                 *      when leaving it, so attention `since` stays stable across unrelated
                 *      objective/todo edits.
                 */
                parked_at?: string | null;
                plan_artifact?: {
                    /** Format: uint64 */
                    bytes: number;
                    hash: string;
                    /** @default  */
                    owner_agent_id: string;
                    path: string;
                    preview: string;
                    preview_complete: boolean;
                    /** @default  */
                    relative_path: string;
                    /** Format: date-time */
                    updated_at: string;
                    workspace_alias?: string | null;
                    /** @default agent_home */
                    workspace_id: string;
                } | null;
                /** @enum {string} */
                plan_status: "draft" | "ready" | "needs_input";
                /**
                 * Format: date-time
                 * @description Historical blocker recheck deadline; no longer scheduled.
                 */
                recheck_at?: string | null;
                /** Format: date-time */
                recheck_consumed_at?: string | null;
                result_brief_id?: string | null;
                result_summary?: string | null;
                /**
                 * Format: uint64
                 * @default 1
                 */
                revision: number;
                /** @enum {string} */
                state: "open" | "completing" | "completed";
                todo_list?: {
                    /** @enum {string} */
                    state: "pending" | "in_progress" | "completed";
                    text: string;
                }[];
                turn_id?: string | null;
                /** Format: date-time */
                updated_at: string;
                work_refs?: {
                    /** @enum {string} */
                    kind: "file" | "tool_execution" | "issue" | "pr" | "url" | "memory" | "task" | "wait" | "workspace" | "other";
                    /** Format: date-time */
                    last_seen_at: string;
                    metadata?: {
                        [key: string]: unknown;
                    };
                    reason: string;
                    ref: string;
                    source_ref?: string | null;
                    /** @enum {string} */
                    status: "active" | "resolved" | "stale" | "archived";
                    title?: string | null;
                }[];
                /** @default agent_home */
                workspace_id: string;
            } | null;
            transition: {
                blocker_cleared: boolean;
                cancelled_wait_condition_ids?: string[];
                current_focus_mode: string;
                /** @enum {string} */
                current_readiness: "runnable" | "yielded" | "waiting_for_operator" | "blocked" | "completing" | "completed";
                current_work_item_id: string;
                /** @enum {string|null} */
                previous_readiness?: "runnable" | "yielded" | "waiting_for_operator" | "blocked" | "completing" | "completed" | null;
                previous_work_item_id?: string | null;
                reason?: string | null;
                switch_kind: string;
                terminal_transition: boolean;
                warnings?: {
                    code: string;
                    message: string;
                }[];
            };
        };
        /**
         * @description Additive top-level StreamEventEnvelope classification shared by event pages and SSE. The runtime event registry is the source of truth; legacy or otherwise unclassified events default conservatively to display_invalidation. Emitted only while events.projection-effect.v1 is advertised; introducing the field increments the envelope contract version.
         * @enum {string}
         */
        ProjectionEffect: "none" | "display_invalidation";
        /** PromoteAgentRequest */
        PromoteAgentRequest: {
            /**
             * Format: uint64
             * @description Optional target incarnation bound at resolution; mismatches are rejected.
             */
            expected_incarnation?: number | null;
            /** @description Optional supervision edge ID bound at resolution; mismatches are rejected. */
            expected_supervision_id?: string | null;
            /**
             * @description Optional new display name: after trimming, 1–64 Unicode scalar values and no control characters.
             *      Omit to retain the current display name.
             */
            name?: string | null;
        };
        /** PromoteAgentResponse */
        PromoteAgentResponse: {
            already_promoted: boolean;
            /** Format: date-time */
            closed_at: string;
            detail: {
                bootstrap?: {
                    initial_message: {
                        /**
                         * Format: uint32
                         * @default 0
                         */
                        attempts: number;
                        last_error?: string | null;
                        /** @enum {string} */
                        status: "pending" | "succeeded" | "failed";
                        /** Format: date-time */
                        updated_at: string;
                    };
                    model: {
                        /**
                         * Format: uint32
                         * @default 0
                         */
                        attempts: number;
                        last_error?: string | null;
                        /** @enum {string} */
                        status: "pending" | "succeeded" | "failed";
                        /** Format: date-time */
                        updated_at: string;
                    };
                    runtime: {
                        /**
                         * Format: uint32
                         * @default 0
                         */
                        attempts: number;
                        last_error?: string | null;
                        /** @enum {string} */
                        status: "pending" | "succeeded" | "failed";
                        /** Format: date-time */
                        updated_at: string;
                    };
                    /** @enum {string} */
                    status: "ready" | "degraded";
                    template: {
                        /**
                         * Format: uint32
                         * @default 0
                         */
                        attempts: number;
                        last_error?: string | null;
                        /** @enum {string} */
                        status: "pending" | "succeeded" | "failed";
                        /** Format: date-time */
                        updated_at: string;
                    };
                    workspace: {
                        /**
                         * Format: uint32
                         * @default 0
                         */
                        attempts: number;
                        last_error?: string | null;
                        /** @enum {string} */
                        status: "pending" | "succeeded" | "failed";
                        /** Format: date-time */
                        updated_at: string;
                    };
                } | null;
                canonical_relations: {
                    agent_id: string;
                    capability_policy?: {
                        agent_id: string;
                        /** Format: date-time */
                        created_at: string;
                        /** Format: uint64 */
                        revision: number;
                        rules: {
                            /** @enum {string} */
                            effect: "allow" | "deny";
                            /** @enum {string} */
                            family: "core_agent" | "local_environment" | "web" | "agent_creation" | "authority_expanding" | "external_trigger";
                        }[];
                    } | null;
                    durability?: {
                        agent_id: string;
                        /** Format: date-time */
                        created_at: string;
                        /** @enum {string} */
                        durability: "persistent" | "ephemeral";
                        /** Format: uint64 */
                        revision: number;
                    } | null;
                    /** @enum {string} */
                    identity_lifecycle: "active" | "deleting" | "deleted";
                    issues?: {
                        /** @enum {string} */
                        axis: "lineage" | "supervision" | "durability" | "lifecycle_attachment" | "capability_policy" | "message_policy";
                        detail: string;
                        /** @enum {string} */
                        resolution: "resolved" | "ambiguous" | "contradictory" | "missing_evidence";
                    }[];
                    lifecycle_attachment?: {
                        agent_id: string;
                        /** @enum {string} */
                        attachment: "independent" | "supervision_attached";
                        /** Format: date-time */
                        created_at: string;
                        /** Format: uint64 */
                        revision: number;
                    } | null;
                    /** @enum {string} */
                    lifecycle_fence: "open" | "deletion_fenced" | "tombstoned";
                    lineage?: {
                        child_agent_id: string;
                        /** Format: date-time */
                        created_at: string;
                        /** @enum {string} */
                        creation_cause: "legacy_spawn" | "create_agent" | "migration";
                        parent_agent_id: string;
                        /** Format: uint64 */
                        revision: number;
                    } | null;
                    message_policy?: {
                        agent_id: string;
                        /** Format: date-time */
                        created_at: string;
                        /** @enum {string} */
                        default_effect: "allow" | "deny";
                        /** Format: uint64 */
                        revision: number;
                        rules: {
                            /** @enum {string} */
                            effect: "allow" | "deny";
                            principal_id?: string | null;
                            /** @enum {string} */
                            principal_kind: "operator" | "supervising_parent" | "peer_agent" | "external_ingress" | "runtime_capability";
                            route?: string | null;
                        }[];
                    } | null;
                    /** @enum {string} */
                    resolution: "resolved" | "ambiguous" | "contradictory" | "missing_evidence";
                    sources: {
                        /** @enum {string|null} */
                        capability_policy?: "canonical" | "legacy" | null;
                        /** @enum {string|null} */
                        durability?: "canonical" | "legacy" | null;
                        /** @enum {string|null} */
                        lifecycle_attachment?: "canonical" | "legacy" | null;
                        /** @enum {string|null} */
                        lineage?: "canonical" | "legacy" | null;
                        /** @enum {string|null} */
                        message_policy?: "canonical" | "legacy" | null;
                        /** @enum {string|null} */
                        supervision?: "canonical" | "legacy" | null;
                    };
                    supervision?: {
                        child_agent_id: string;
                        /** Format: uint64 */
                        child_incarnation?: number | null;
                        /** @enum {string|null} */
                        close_reason?: "deleted" | "promoted" | null;
                        /** Format: date-time */
                        closed_at?: string | null;
                        /** Format: date-time */
                        created_at: string;
                        delegated_from_task_id?: string | null;
                        delegated_from_work_item_id?: string | null;
                        /** Format: uint64 */
                        revision: number;
                        /** @enum {string} */
                        state: "active" | "cleanup_required" | "closed";
                        supervision_id: string;
                        supervisor_agent_id: string;
                        /** Format: uint64 */
                        supervisor_incarnation?: number | null;
                        /** Format: date-time */
                        updated_at: string;
                    } | null;
                };
                /** Format: date-time */
                created_at: string;
                deletion?: {
                    /** @description Cleanup scope recorded when an operator abandoned the job. */
                    abandon_cleanup?: {
                        /** @description Phases that had already completed when the job stopped. */
                        completed_phases: ("fence" | "quiesce" | "ingress" | "scheduler" | "workspace" | "archive" | "index" | "home" | "finalize")[];
                        /**
                         * @description True when the private-history purge proof is current and no residue
                         *      was found at abandonment time.
                         */
                        private_history_cleared: boolean;
                        /** @description True when deletion phases or private-history/lineage artifacts remain. */
                        residual_artifacts: boolean;
                        /**
                         * Format: uint64
                         * @description Number of canonical lineage child records still attached at
                         *      abandonment time.
                         */
                        retained_lineage_children: number;
                    } | null;
                    agent_id: string;
                    /** @description Explicit user-retained export, outside the deleted AgentHome. */
                    archive_path?: string | null;
                    /** Format: uint32 */
                    attempts: number;
                    /** @default false */
                    cascade_supervised_children: boolean;
                    /** Format: date-time */
                    completed_at?: string | null;
                    /** Format: date-time */
                    created_at: string;
                    deletion_id: string;
                    /** Format: uint64 */
                    expected_identity_revision: number;
                    failure_kind?: ("terminal_invariant" | "retry_budget_exhausted") | null;
                    /**
                     * @description Durable content-free audit record for an explicit control-plane force delete
                     *      (`agent_force_delete_requested`) (#5575). Retained independently of AgentHome
                     *      removal and runtime-history GC, and queryable by `deletion_id`.
                     */
                    force_delete_audit?: {
                        /** @default [] */
                        cascade_descendants: {
                            agent_id: string;
                            /** Format: uint64 */
                            incarnation: number;
                        }[];
                        cascade_supervised_children: boolean;
                        /** @description Trusted control-plane principal derived strictly from control admission. */
                        control_principal: string;
                        /**
                         * @description Separately labeled declared caller provenance (`HOLON_CALLER_AGENT_ID` /
                         *      `X-Holon-Caller-Agent-Id`), never used as an authorization credential.
                         */
                        declared_caller_agent_id?: string | null;
                        deletion_id: string;
                        /**
                         * @description Content-free summary of work and resources covered by a force-delete request
                         *      (#5575). Never copies full messages, prompts, or sensitive payloads.
                         */
                        disposition_summary: {
                            /** Format: uint */
                            active_waits: number;
                            archive_enabled: boolean;
                            archive_path?: string | null;
                            /** @default [] */
                            external_root_ids: string[];
                            had_pending_wake_hint: boolean;
                            /** Format: uint */
                            open_work_items: number;
                            /** Format: uint */
                            pending_deliveries: number;
                            /** Format: uint */
                            pending_timer_wakes: number;
                            /** Format: uint */
                            pending_timers: number;
                            /** Format: uint */
                            queued_inputs: number;
                            /** Format: uint */
                            unfinished_inbound_tasks: number;
                        };
                        event_kind: string;
                        /** Format: date-time */
                        original_sleeping_until?: string | null;
                        reason: string;
                        /** Format: date-time */
                        requested_at: string;
                        target_agent_id: string;
                        /** Format: uint64 */
                        target_incarnation: number;
                    } | null;
                    last_error?: string | null;
                    /** @default delete */
                    mode: ("delete" | "cleanup_repair") | "parent_cleanup";
                    /** Format: date-time */
                    next_attempt_at?: string | null;
                    /** @enum {string} */
                    phase: "fence" | "quiesce" | "ingress" | "scheduler" | "workspace" | "archive" | "index" | "home" | "finalize";
                    requested_by: string;
                    /** @description Explicit operator input required to continue a stopped job. */
                    required_input?: ("ownership_resolution" | "abandon_decision" | "unclassified") | null;
                    /**
                     * Format: date-time
                     * @description When the residue scanner last verified the private-history purge for
                     *      a Completed job (or the pipeline itself completed it under the current
                     *      deletion flow). Completed jobs carrying this marker are skipped by the
                     *      legacy residue scan; marker-less historical Completed jobs converge by
                     *      getting the marker after one verification pass.
                     */
                    residue_verified_at?: string | null;
                    status: ("pending" | "running" | "retryable_failed" | "completed") | "needs_attention" | "abandoned";
                    /** Format: date-time */
                    updated_at: string;
                    /**
                     * @description Content-free structured diagnostic attached when Workspace handoff stops on
                     *      a deterministic registration or occupancy conflict (#5574). Never embeds raw
                     *      `payload_json`.
                     */
                    workspace_conflict?: {
                        conflict_type: string;
                        execution_root_id?: string | null;
                        next_step: string;
                        payload_execution_root_id?: string | null;
                    } | null;
                    /**
                     * @description Durable receipt for isolating one conflicting registration row as a retained
                     *      resource without rewriting the ambiguous registration or touching Git/disk
                     *      (#5574). Scoped strictly to this job, incarnation, root, and snapshot digest.
                     */
                    workspace_conflict_resolution?: {
                        conflict_type: string;
                        /** Format: date-time */
                        consumed_at?: string | null;
                        /** Format: date-time */
                        decided_at: string;
                        evidence_sha256: string;
                        execution_root_id: string;
                        /** Format: uint64 */
                        incarnation: number;
                        /** Format: date-time */
                        invalidated_at?: string | null;
                        /** Format: date-time */
                        stopped_at: string;
                    } | null;
                    /** @description Durable receipt, not authority to skip a root on any other job or stop. */
                    workspace_resume?: {
                        /** Format: date-time */
                        consumed_at?: string | null;
                        /** Format: date-time */
                        decided_at: string;
                        evidence_sha256: string;
                        execution_root_id: string;
                        /** Format: uint64 */
                        incarnation: number;
                        /** Format: date-time */
                        invalidated_at?: string | null;
                        /** Format: date-time */
                        stopped_at: string;
                    } | null;
                    /**
                     * @description Durable receipt for explicitly re-verifying a stopped Workspace occupancy
                     *      conflict / legacy `released_at` false-positive on the original deletion job
                     *      (#5597). Scoped strictly to this job, incarnation, stopped checkpoint, and
                     *      live evidence digest; never skips phases or resets the general retry budget.
                     */
                    workspace_reverify?: {
                        /** Format: date-time */
                        consumed_at?: string | null;
                        /** Format: date-time */
                        decided_at: string;
                        evidence_sha256: string;
                        /** Format: uint64 */
                        incarnation: number;
                        /** Format: date-time */
                        invalidated_at?: string | null;
                        legacy_occupancy_ids: string[];
                        /** Format: date-time */
                        stopped_at: string;
                    } | null;
                } | null;
                display_name: string;
                /**
                 * @description Configuration-level execution driver. `None` (or omitted) keeps the
                 *      native-driver interpretation for older payloads.
                 */
                execution_driver?: {
                    /** @description ACP harness profile name; falls back to the runtime default profile. */
                    harness_profile?: string | null;
                    /**
                     * @description Which execution engine owns an agent's inner turn loop.
                     *
                     *      `native` keeps Holon's own provider turn. `acp` hands the inner loop to an
                     *      external ACP harness process that the runtime supervises.
                     * @default native
                     * @enum {string}
                     */
                    kind: "native" | "acp";
                    /** @description Role text delivered through the negotiated persona channel. */
                    role?: string | null;
                } | null;
                identity: {
                    agent_id: string;
                    /**
                     * @description True for an active Agent. The rename endpoint still checks control authorization.
                     * @default false
                     */
                    can_rename: boolean;
                    delegated_from_task_id?: string | null;
                    /**
                     * Format: uint64
                     * @description Monotonic incarnation counter; 1 for the original identity and +1
                     *      for every explicit recreation of the same agent id after a fully
                     *      completed deletion.
                     * @default 1
                     */
                    incarnation: number;
                    is_default_agent: boolean;
                    lineage_parent_agent_id?: string | null;
                    name?: string | null;
                    parent_agent_id?: string | null;
                    /** @enum {string} */
                    status: "active" | "deleting" | "deleted";
                };
                lineage_children?: {
                    child_agent_id: string;
                    /** Format: date-time */
                    created_at: string;
                    /** @enum {string} */
                    creation_cause: "legacy_spawn" | "create_agent" | "migration";
                    parent_agent_id: string;
                    /** Format: uint64 */
                    revision: number;
                }[];
                name?: string | null;
                /** @description Unified driver-aware runtime model view; omitted for older payloads. */
                runtime_model?: {
                    acp?: {
                        /** @enum {string|null} */
                        attempt?: "pending" | "accepted" | "confirmed" | "failed" | null;
                        can_refresh_choices?: boolean;
                        choices: {
                            id: string;
                            name: string;
                        }[];
                        /** @enum {string|null} */
                        choices_source?: "live" | "cached" | null;
                        current_model?: string | null;
                        current_thinking_level?: string | null;
                        failure?: string | null;
                        last_confirmed_model?: string | null;
                        last_confirmed_thinking_level?: string | null;
                        requested_model?: string | null;
                        requested_thinking_level?: string | null;
                        /** @enum {string} */
                        source: "agent" | "profile" | "harness";
                        /** @enum {string|null} */
                        thinking_attempt?: "pending" | "accepted" | "confirmed" | "failed" | null;
                        thinking_choices?: {
                            name: string;
                            value: string;
                        }[];
                        thinking_failure?: string | null;
                        /** @enum {string|null} */
                        thinking_source?: "agent" | "profile" | "harness" | null;
                    } | null;
                    kind: string;
                    native?: {
                        active_model?: string | null;
                        effective_fallback_models?: string[];
                        effective_model: string;
                        /**
                         * @description User preference; adapters own wire values such as Codex's `priority`.
                         * @enum {string|null}
                         */
                        effective_service_tier?: "default" | "fast" | "ultrafast" | null;
                        /** @default false */
                        fallback_active: boolean;
                        override_model?: string | null;
                        override_reasoning_effort?: string | null;
                        /**
                         * @description User preference; adapters own wire values such as Codex's `priority`.
                         * @enum {string|null}
                         */
                        override_service_tier?: "default" | "fast" | "ultrafast" | null;
                        requested_model?: string | null;
                        runtime_default_model: string;
                        /** @enum {string} */
                        source: "runtime_default" | "agent_override";
                    } | null;
                } | null;
                /** Format: date-time */
                updated_at: string;
            };
            ok: boolean;
            /**
             * @description True when this request performed the promotion; false when replaying the
             *      same completed promotion without side effects.
             */
            promoted: boolean;
            supervision_id: string;
            supervisor_agent_id: string;
            /** Format: uint64 */
            supervisor_incarnation?: number | null;
        };
        /** QueueDispositionsPage */
        QueueDispositionsPage: {
            agent_id: string;
            counts: {
                /** Format: uint64 */
                dead_lettered: number;
                /** Format: uint64 */
                degraded: number;
                /** Format: uint64 */
                unacknowledged_dead_letters: number;
            };
            entries: {
                /** Format: date-time */
                acknowledged_at?: string | null;
                agent_id: string;
                /** Format: date-time */
                disposed_at: string;
                /** @enum {string} */
                disposition: "degraded" | "dead_lettered";
                /** Format: uint64 */
                identity_incarnation: number;
                message_id: string;
                /** @enum {string|null} */
                original_kind?: "operator_prompt" | "channel_event" | "webhook_event" | "callback_event" | "timer_tick" | "system_tick" | "task_result" | "task_status" | "control" | "brief_ack" | "brief_result" | "internal_followup" | null;
                /** @enum {string} */
                reason_code: "source_missing" | "source_invalid_payload" | "source_pruned" | "source_ownership_unproven" | "required_protocol_unproven" | "source_agent_mismatch" | "source_incarnation_mismatch" | "linked_target_missing" | "linked_history_pruned";
                /** @enum {string} */
                severity: "warning" | "security";
            }[];
            /** Format: uint64 */
            identity_incarnation: number;
            next_cursor?: string | null;
        };
        /** RecentTrace */
        RecentTrace: {
            /** Format: date-time */
            completed_at: string;
            /** Format: uint64 */
            dropped_spans: number;
            /**
             * @description Span-name breakdown of `dropped_spans`.
             *
             *      Empty when no span was dropped, or when the trace came from a build
             *      that predates classified dropping. Whenever the persisted column is
             *      non-NULL the map sums exactly to `dropped_spans`.
             */
            dropped_spans_by_name?: {
                [key: string]: number;
            };
            /** Format: uint64 */
            duration_us: number;
            /** Format: uint */
            error_count: number;
            /** Format: uint */
            span_count: number;
            spans: {
                attributes: {
                    agent_id?: string | null;
                    /** Format: uint64 */
                    attempt?: number | null;
                    backoff_source?: string | null;
                    /** Format: uint64 */
                    cache_creation_input_tokens?: number | null;
                    /** Format: uint64 */
                    cache_read_input_tokens?: number | null;
                    disposition?: string | null;
                    failure_kind?: string | null;
                    /** Format: uint64 */
                    input_tokens?: number | null;
                    /** Format: uint64 */
                    max_attempts?: number | null;
                    message_id?: string | null;
                    /** @description Full resolved route ref (`provider@endpoint/model`) for this attempt. */
                    model_ref?: string | null;
                    outcome?: string | null;
                    /** Format: uint64 */
                    output_tokens?: number | null;
                    provider?: string | null;
                    /**
                     * @description Endpoint segment of `model_ref` (`default`, `token-plan`, `messages`,
                     *      ...). Paired with `provider` it is the surviving route identity when one
                     *      provider id folds several billing endpoints.
                     */
                    provider_endpoint?: string | null;
                    provider_http_trace_id?: string | null;
                    provider_message_id?: string | null;
                    provider_request_id?: string | null;
                    /** Format: uint64 */
                    round?: number | null;
                    run_id?: string | null;
                    /**
                     * @description Service tier the provider actually served, when the transport reports
                     *      it. `None` means "not reported", not "default".
                     */
                    served_service_tier?: string | null;
                    task_id?: string | null;
                    tool_name?: string | null;
                    /**
                     * @description Wire transport of this attempt (`anthropic_messages`, `openai_chat`,
                     *      `openai_responses`, `gemini_generate_content`).
                     */
                    transport?: string | null;
                    turn_id?: string | null;
                    /**
                     * @description Transport-normalized token usage for one provider attempt
                     *      (`attempt_token_usage.v1`).
                     *
                     *      The four flat token fields on [`TraceAttributes`]
                     *      (`input_tokens`/`output_tokens`/`cache_read_input_tokens`/
                     *      `cache_creation_input_tokens`) stay as raw per-transport wire evidence and
                     *      keep their historical (transport-dependent) meaning. This object is the
                     *      normalized view that downstream cost code can use without branching on
                     *      transport.
                     */
                    usage?: {
                        /**
                         * Format: uint64
                         * @description Cache read hits.
                         */
                        cache_read_tokens: number;
                        /**
                         * Format: uint64
                         * @description Cache writes.
                         */
                        cache_write_tokens: number;
                        /**
                         * Format: uint64
                         * @description Total billed output, including reasoning / thinking tokens.
                         */
                        output_tokens: number;
                        /**
                         * Format: uint64
                         * @description Subset of `output_tokens`; `None` when the transport does not report it.
                         */
                        reasoning_tokens?: number | null;
                        /**
                         * @description Schema version of the normalization contract, currently
                         *      `"attempt_token_usage.v1"`.
                         */
                        semantics: string;
                        /**
                         * Format: uint64
                         * @description Input billed at full price (cache reads/writes excluded).
                         */
                        uncached_input_tokens: number;
                    } | null;
                    work_item_id?: string | null;
                };
                /** Format: date-time */
                completed_at: string;
                /** Format: uint64 */
                duration_us: number;
                name: string;
                parent_span_id?: string | null;
                span_id: string;
                /** Format: date-time */
                started_at: string;
                /** @enum {string} */
                status: "ok" | "error";
            }[];
            /** Format: date-time */
            started_at: string;
            trace_id: string;
        };
        /** Array_of_RecentTraceSummary */
        RecentTraceSummaryList: {
            /** Format: date-time */
            completed_at: string;
            /** Format: uint64 */
            dropped_spans: number;
            /** @description Span-name breakdown of `dropped_spans`; see [`RecentTrace`]. */
            dropped_spans_by_name?: {
                [key: string]: number;
            };
            /** Format: uint64 */
            duration_us: number;
            /** Format: uint */
            error_count: number;
            /** Format: uint */
            span_count: number;
            /** Format: date-time */
            started_at: string;
            trace_id: string;
        }[];
        /** ReconcileSkillRequest */
        ReconcileSkillRequest: {
            name?: string | null;
        };
        /** RefreshCatalogRequest */
        RefreshCatalogRequest: Record<string, never>;
        /** @description Baseline request DTO schema. Per-field schemas will be tightened as HTTP envelope and DTO contracts stabilize. */
        RemoveSkillRequest: {
            [key: string]: unknown;
        };
        /** @description Baseline request DTO schema. Per-field schemas will be tightened as HTTP envelope and DTO contracts stabilize. */
        RemoveTemplateRequest: {
            [key: string]: unknown;
        };
        /**
         * RemoveWorktreeRequest
         * @description Registered-worktree removal request aligned with the `RemoveWorktreeArgs`
         *      contract: exactly one of `execution_root_id` or `path`.
         */
        RemoveWorktreeRequest: {
            /**
             * @description Branch policy aligned with `RemoveWorktreeArgs.branch_policy`.
             * @enum {string|null}
             */
            branch_policy?: "keep" | "delete_if_merged" | null;
            execution_root_id?: string | null;
            merged_into?: string | null;
            path?: string | null;
            return_to?: string | null;
        };
        /** RemoveWorktreeResult */
        RemoveWorktreeResult: {
            branch?: string | null;
            branch_deleted: boolean;
            branch_retained_reason?: string | null;
            branch_tip?: string | null;
            changed_files?: string[];
            disposition: string;
            error?: string | null;
            execution_root_id: string;
            removed: boolean;
            summary_text?: string | null;
            switched: boolean;
        };
        /** RenameAgentRequest */
        RenameAgentRequest: {
            /** @description Display name: after trimming, 1–64 Unicode scalar values and no control characters. */
            name: string;
        };
        /** RepairWorkspaceRequest */
        RepairWorkspaceRequest: {
            /** @description Absolute workspace path on the daemon host. */
            path: string;
        };
        /** ResolveAgentDeletionRequest */
        ResolveAgentDeletionRequest: {
            /** @description Operator-scoped resolution decision for a stopped deletion job. */
            decision: "abandon" | {
                quarantine_worktree: {
                    execution_root_id: string;
                };
            } | {
                resume_workspace: {
                    deletion_id: string;
                    execution_root_id: string;
                    /** Format: uint64 */
                    incarnation: number;
                };
            } | {
                retain_conflicting_root: {
                    deletion_id: string;
                    execution_root_id: string;
                    /** Format: uint64 */
                    incarnation: number;
                };
            } | {
                reverify_workspace: {
                    deletion_id: string;
                    /** Format: uint64 */
                    incarnation: number;
                };
            } | {
                retry_archive: {
                    deletion_id: string;
                    /** Format: uint64 */
                    incarnation: number;
                };
            };
        };
        /** ResolveFileReferencesRequest */
        ResolveFileReferencesRequest: {
            references: ({
                absolute_path: string;
                /** @constant */
                type: "absolute_path";
            } | {
                /** @constant */
                type: "workspace_uri";
                workspace_uri: string;
            } | {
                base_file: {
                    absolute_path: string;
                    execution_root_id: string;
                    /** @enum {string} */
                    kind: "file" | "directory";
                    path: string;
                    /** @enum {string} */
                    root_kind: "canonical_root" | "git_worktree_root";
                    workspace_id: string;
                };
                relative_path: string;
                /** @constant */
                type: "relative_path";
            })[];
        };
        /** ResolveFileReferencesResponse */
        ResolveFileReferencesResponse: {
            results: ({
                location: {
                    absolute_path: string;
                    execution_root_id: string;
                    /** @enum {string} */
                    kind: "file" | "directory";
                    path: string;
                    /** @enum {string} */
                    root_kind: "canonical_root" | "git_worktree_root";
                    workspace_id: string;
                };
                /** @constant */
                status: "resolved";
            } | {
                message: string;
                reason: string;
                /** @constant */
                status: "unresolved";
            })[];
        };
        /** RetryDeletionResource */
        RetryDeletionResource: {
            deletion_id: string;
            execution_root_id: string;
            /** Format: uint64 */
            expected_version: number;
            /** Format: uint64 */
            incarnation: number;
        };
        /** RevealFileRequest */
        RevealFileRequest: {
            execution_root_id: string;
            path: string;
            workspace_id: string;
        };
        /** RuntimeConfigReadResponse */
        RuntimeConfigReadResponse: {
            config_file_path: string;
            ok: boolean;
            reload: {
                /** Format: uint64 */
                completed_generation: number;
                last_error?: string | null;
                /** Format: uint64 */
                requested_generation: number;
                /** @enum {string} */
                state: "idle" | "applying" | "completed" | "failed";
            };
            runtime_surface: {
                /** @default [] */
                available_search_provider_kinds: {
                    capabilities: {
                        auth: ("none" | "api_key" | "native_provider" | "self_hosted") | "api_key_optional";
                        /** @enum {string} */
                        cost_class: "free" | "self_hosted" | "paid" | "provider_metered";
                        /** Format: uint16 */
                        default_priority: number;
                        /** @enum {string} */
                        quality_hint: "html_fallback" | "keyword" | "semantic" | "research" | "native";
                        /** @enum {string} */
                        status: "supported" | "unsupported" | "native_only";
                        supports_domain_filter: boolean;
                        supports_freshness: boolean;
                        supports_full_content: boolean;
                        supports_native_citations: boolean;
                        supports_region_or_language: boolean;
                    };
                    kind: string;
                }[];
                /** Format: uint64 */
                command_task_min_free_disk_bytes: number;
                /** Format: uint8 */
                command_task_min_free_disk_percent: number;
                /** Format: uint64 */
                command_task_output_quota_bytes: number;
                /** Format: uint64 */
                command_task_output_retention_bytes: number;
                /**
                 * @default {
                 *       "available": false,
                 *       "credential_configured": false,
                 *       "decision_capable": false,
                 *       "enabled": false,
                 *       "local_onnx": {
                 *         "checksum": null,
                 *         "enabled": false,
                 *         "model_dir": null,
                 *         "num_threads": null,
                 *         "preset": null,
                 *         "variant": null
                 *       },
                 *       "model": null,
                 *       "protocol": null,
                 *       "tools": {
                 *         "enabled": false,
                 *         "max_calls_per_turn": null,
                 *         "min_confidence_percent": 0,
                 *         "timeout_ms": 1500
                 *       }
                 *     }
                 */
                decision: {
                    /** @default false */
                    available: boolean;
                    /** @default false */
                    credential_configured: boolean;
                    /** @default false */
                    decision_capable: boolean;
                    enabled: boolean;
                    endpoint?: string | null;
                    local_onnx: {
                        checksum?: string | null;
                        enabled: boolean;
                        model_dir?: string | null;
                        /** Format: uint */
                        num_threads?: number | null;
                        preset?: string | null;
                        variant?: string | null;
                    };
                    model?: string | null;
                    protocol?: string | null;
                    provider?: string | null;
                    route_provider?: string | null;
                    /**
                     * @default {
                     *       "enabled": false,
                     *       "max_calls_per_turn": null,
                     *       "min_confidence_percent": 0,
                     *       "timeout_ms": 1500
                     *     }
                     */
                    tools: {
                        enabled: boolean;
                        /** Format: uint */
                        max_calls_per_turn?: number | null;
                        /** Format: uint8 */
                        min_confidence_percent: number;
                        /** Format: uint64 */
                        timeout_ms: number;
                    };
                    transport?: string | null;
                    unavailable_reason?: string | null;
                };
                /** Format: uint32 */
                default_tool_output_tokens: number;
                disable_provider_fallback: boolean;
                image_generation_default?: string | null;
                /** Format: uint32 */
                max_tool_output_tokens: number;
                model_catalog: string[];
                model_default: string;
                model_fallbacks: string[];
                providers: {
                    api_key_supported: boolean;
                    base_url: string;
                    configured_in_config: boolean;
                    credential_configured: boolean;
                    credential_env?: string | null;
                    credential_external?: string | null;
                    credential_kind: string;
                    credential_profile?: string | null;
                    credential_source: string;
                    /**
                     * @description Effective model-discovery settings for a provider as resolved at runtime.
                     *      `None` on [`RuntimeProviderSummary`] means nothing is configured and the
                     *      built-in/transport default still applies.
                     */
                    discovery?: {
                        /**
                         * @description Resolved decoder name (`openai_compatible`, `magpie`, ...). Kept as a
                         *      string so the wire surface stays stable if more decoders are added.
                         */
                        decoder?: string | null;
                        kind: string;
                        path?: string | null;
                    } | null;
                    /**
                     * @description Endpoint this entry routes to; `default` is the provider entry point.
                     * @default
                     */
                    endpoint: string;
                    /**
                     * @description `primary` for first-class providers, `advanced` for explicitly
                     *      configured internal protocol sub-endpoints.
                     * @default
                     */
                    exposure: string;
                    id: string;
                    oauth_supported: boolean;
                    /**
                     * @description Route provider this entry belongs to.
                     * @default
                     */
                    route_provider: string;
                    transport: string;
                }[];
                runtime_db_retention: {
                    /** Format: uint64 */
                    audit_events_days: number;
                    /** Format: uint */
                    audit_events_min_rows_per_scope: number;
                    enabled: boolean;
                    /** Format: uint32 */
                    incremental_vacuum_pages: number;
                    /** Format: uint64 */
                    interval_hours: number;
                    /** Format: uint64 */
                    tool_executions_days: number;
                    /** Format: uint */
                    tool_executions_min_rows: number;
                    /** Format: uint64 */
                    transcript_entries_days: number;
                    /** Format: uint */
                    transcript_entries_min_rows: number;
                    /** Format: uint64 */
                    usage_attempts_days: number;
                    /** Format: uint */
                    usage_attempts_min_rows: number;
                };
                /** Format: uint32 */
                runtime_max_output_tokens: number;
                unknown_model_fallback_configured: boolean;
                vision_default?: string | null;
                web_search: {
                    builtin_provider_enabled: boolean;
                    enabled: boolean;
                    /** Format: uint */
                    max_provider_attempts: number;
                    /** Format: uint */
                    max_results: number;
                    mode: string;
                    provider: string;
                    providers: string[];
                };
                web_search_providers: {
                    base_url?: string | null;
                    credential_configured: boolean;
                    credential_profile?: string | null;
                    engine_id?: string | null;
                    id: string;
                    kind: string;
                }[];
            };
            /** @description Safe first-run projection; readiness is local construction, not a live request. */
            setup: {
                actions: string[];
                default_model?: string | null;
                provider?: string | null;
                /** @enum {string} */
                status: "ready" | "blocked";
            };
        };
        /** RuntimeConfigUpdateRequest */
        RuntimeConfigUpdateRequest: {
            updates: {
                key: string;
                /** @default false */
                unset: boolean;
                value?: unknown;
            }[];
        };
        /** RuntimeConfigUpdateResponse */
        RuntimeConfigUpdateResponse: {
            changed: boolean;
            config_file_path: string;
            ok: boolean;
            reload: {
                /** Format: uint64 */
                completed_generation: number;
                last_error?: string | null;
                /** Format: uint64 */
                requested_generation: number;
                /** @enum {string} */
                state: "idle" | "applying" | "completed" | "failed";
            };
            results: {
                /** @enum {string} */
                effect: "accepted_requires_restart" | "accepted_reload_scheduled" | "accepted_no_change" | "rejected";
                key: string;
                reason: string;
            }[];
            runtime_surface: {
                /** @default [] */
                available_search_provider_kinds: {
                    capabilities: {
                        auth: ("none" | "api_key" | "native_provider" | "self_hosted") | "api_key_optional";
                        /** @enum {string} */
                        cost_class: "free" | "self_hosted" | "paid" | "provider_metered";
                        /** Format: uint16 */
                        default_priority: number;
                        /** @enum {string} */
                        quality_hint: "html_fallback" | "keyword" | "semantic" | "research" | "native";
                        /** @enum {string} */
                        status: "supported" | "unsupported" | "native_only";
                        supports_domain_filter: boolean;
                        supports_freshness: boolean;
                        supports_full_content: boolean;
                        supports_native_citations: boolean;
                        supports_region_or_language: boolean;
                    };
                    kind: string;
                }[];
                /** Format: uint64 */
                command_task_min_free_disk_bytes: number;
                /** Format: uint8 */
                command_task_min_free_disk_percent: number;
                /** Format: uint64 */
                command_task_output_quota_bytes: number;
                /** Format: uint64 */
                command_task_output_retention_bytes: number;
                /**
                 * @default {
                 *       "available": false,
                 *       "credential_configured": false,
                 *       "decision_capable": false,
                 *       "enabled": false,
                 *       "local_onnx": {
                 *         "checksum": null,
                 *         "enabled": false,
                 *         "model_dir": null,
                 *         "num_threads": null,
                 *         "preset": null,
                 *         "variant": null
                 *       },
                 *       "model": null,
                 *       "protocol": null,
                 *       "tools": {
                 *         "enabled": false,
                 *         "max_calls_per_turn": null,
                 *         "min_confidence_percent": 0,
                 *         "timeout_ms": 1500
                 *       }
                 *     }
                 */
                decision: {
                    /** @default false */
                    available: boolean;
                    /** @default false */
                    credential_configured: boolean;
                    /** @default false */
                    decision_capable: boolean;
                    enabled: boolean;
                    endpoint?: string | null;
                    local_onnx: {
                        checksum?: string | null;
                        enabled: boolean;
                        model_dir?: string | null;
                        /** Format: uint */
                        num_threads?: number | null;
                        preset?: string | null;
                        variant?: string | null;
                    };
                    model?: string | null;
                    protocol?: string | null;
                    provider?: string | null;
                    route_provider?: string | null;
                    /**
                     * @default {
                     *       "enabled": false,
                     *       "max_calls_per_turn": null,
                     *       "min_confidence_percent": 0,
                     *       "timeout_ms": 1500
                     *     }
                     */
                    tools: {
                        enabled: boolean;
                        /** Format: uint */
                        max_calls_per_turn?: number | null;
                        /** Format: uint8 */
                        min_confidence_percent: number;
                        /** Format: uint64 */
                        timeout_ms: number;
                    };
                    transport?: string | null;
                    unavailable_reason?: string | null;
                };
                /** Format: uint32 */
                default_tool_output_tokens: number;
                disable_provider_fallback: boolean;
                image_generation_default?: string | null;
                /** Format: uint32 */
                max_tool_output_tokens: number;
                model_catalog: string[];
                model_default: string;
                model_fallbacks: string[];
                providers: {
                    api_key_supported: boolean;
                    base_url: string;
                    configured_in_config: boolean;
                    credential_configured: boolean;
                    credential_env?: string | null;
                    credential_external?: string | null;
                    credential_kind: string;
                    credential_profile?: string | null;
                    credential_source: string;
                    /**
                     * @description Effective model-discovery settings for a provider as resolved at runtime.
                     *      `None` on [`RuntimeProviderSummary`] means nothing is configured and the
                     *      built-in/transport default still applies.
                     */
                    discovery?: {
                        /**
                         * @description Resolved decoder name (`openai_compatible`, `magpie`, ...). Kept as a
                         *      string so the wire surface stays stable if more decoders are added.
                         */
                        decoder?: string | null;
                        kind: string;
                        path?: string | null;
                    } | null;
                    /**
                     * @description Endpoint this entry routes to; `default` is the provider entry point.
                     * @default
                     */
                    endpoint: string;
                    /**
                     * @description `primary` for first-class providers, `advanced` for explicitly
                     *      configured internal protocol sub-endpoints.
                     * @default
                     */
                    exposure: string;
                    id: string;
                    oauth_supported: boolean;
                    /**
                     * @description Route provider this entry belongs to.
                     * @default
                     */
                    route_provider: string;
                    transport: string;
                }[];
                runtime_db_retention: {
                    /** Format: uint64 */
                    audit_events_days: number;
                    /** Format: uint */
                    audit_events_min_rows_per_scope: number;
                    enabled: boolean;
                    /** Format: uint32 */
                    incremental_vacuum_pages: number;
                    /** Format: uint64 */
                    interval_hours: number;
                    /** Format: uint64 */
                    tool_executions_days: number;
                    /** Format: uint */
                    tool_executions_min_rows: number;
                    /** Format: uint64 */
                    transcript_entries_days: number;
                    /** Format: uint */
                    transcript_entries_min_rows: number;
                    /** Format: uint64 */
                    usage_attempts_days: number;
                    /** Format: uint */
                    usage_attempts_min_rows: number;
                };
                /** Format: uint32 */
                runtime_max_output_tokens: number;
                unknown_model_fallback_configured: boolean;
                vision_default?: string | null;
                web_search: {
                    builtin_provider_enabled: boolean;
                    enabled: boolean;
                    /** Format: uint */
                    max_provider_attempts: number;
                    /** Format: uint */
                    max_results: number;
                    mode: string;
                    provider: string;
                    providers: string[];
                };
                web_search_providers: {
                    base_url?: string | null;
                    credential_configured: boolean;
                    credential_profile?: string | null;
                    engine_id?: string | null;
                    id: string;
                    kind: string;
                }[];
            };
            /** @description Safe first-run projection; readiness is local construction, not a live request. */
            setup: {
                actions: string[];
                default_model?: string | null;
                provider?: string | null;
                /** @enum {string} */
                status: "ready" | "blocked";
            };
        };
        /** RuntimeDecisionTestRequest */
        RuntimeDecisionTestRequest: {
            /** @default null */
            question: string | null;
        };
        /** RuntimeDecisionTestResponse */
        RuntimeDecisionTestResponse: {
            /** Format: float */
            confidence?: number | null;
            /** Format: uint64 */
            elapsed_ms?: number | null;
            error_code?: string | null;
            ok: boolean;
            outcome?: string | null;
            status: string;
        };
        RuntimeErrorContext: {
            causation_id?: string | null;
            correlation_id?: string | null;
            message_id?: string | null;
            model_ref?: string | null;
            provider?: string | null;
            run_id?: string | null;
            task_id?: string | null;
            tool_execution_id?: string | null;
            turn_id?: string | null;
            work_item_id?: string | null;
        };
        /** @enum {string} */
        RuntimeErrorDomain: "runtime" | "storage" | "policy" | "io" | "conflict" | "not_found" | "validation" | "provider" | "tool" | "task" | "http" | "unknown";
        /**
         * @description Unified driver-aware runtime model view exposed on agent list, detail, and state DTOs.
         *
         *      Uses an explicit `kind` string discriminator with optional typed payloads so
         *      older OpenAPI/Kotlin/Swift/TypeScript clients ignore unknown future driver kinds
         *      without failing deserialization.
         */
        RuntimeModelView: {
            acp?: components["schemas"]["AcpModelView"] | null;
            kind: string;
            native?: components["schemas"]["SlimAgentModelDto"] | null;
        };
        /** SchedulerRepairInspection */
        SchedulerRepairInspection: {
            active_waits: {
                agent_id: string;
                /** Format: date-time */
                cancelled_at?: string | null;
                continuation?: unknown;
                /** Format: date-time */
                created_at: string;
                /** Format: date-time */
                expires_at?: string | null;
                id: string;
                /** @enum {string} */
                kind: "task" | "external" | "operator" | "timer" | "system";
                /** Format: date-time */
                resolved_at?: string | null;
                source?: string | null;
                /** @enum {string} */
                status: "active" | "triggered" | "resolved" | "cancelled" | "expired";
                subject_ref?: string | null;
                trigger_message_id?: string | null;
                /** Format: date-time */
                triggered_at?: string | null;
                turn_id?: string | null;
                /** Format: date-time */
                updated_at: string;
                waiting_for: string;
                wake_sources?: ({
                    /** @constant */
                    kind: "task_result";
                    task_id: string;
                } | {
                    external_trigger_id?: string | null;
                    /** @constant */
                    kind: "external_ingress";
                } | {
                    /** @constant */
                    kind: "timer";
                    /** Format: date-time */
                    wake_at: string;
                } | {
                    /** @constant */
                    kind: "operator_input";
                } | {
                    /** @constant */
                    kind: "system_tick";
                })[];
                work_item_id?: string | null;
            }[];
            agent_id: string;
            source_revision_drifts: {
                /** Format: uint64 */
                durable_revision: number;
                /** Format: uint64 */
                generation: number;
                /** Format: uint64 */
                source_revision: number;
                work_item_id: string;
            }[];
            source_revision_repair_blocks: {
                alert_brief_id: string;
                /** Format: uint64 */
                alert_created_event_seq?: number | null;
                drift: {
                    /** Format: uint64 */
                    durable_revision: number;
                    /** Format: uint64 */
                    generation: number;
                    /** Format: uint64 */
                    source_revision: number;
                    work_item_id: string;
                };
                /** @description Computed from current canonical records, not the cached episode flag. */
                drift_present: boolean;
                episode_id: string;
                first_attempt_id?: string | null;
                first_message_id: string;
                /** Format: uint64 */
                incarnation: number;
                rejection: string;
                /** Format: uint64 */
                retained_source_count: number;
                /** @description Disappearance of drift does not authorize replay of a retained source. */
                retained_source_disposition: string;
            }[];
            wake_only_queue_entries: {
                agent_id: string;
                /** Format: date-time */
                created_at: string;
                message_id: string;
                /** @enum {string} */
                priority: "interject" | "next" | "normal" | "background";
                status: ("queued" | "dequeued" | "processed" | "interjected" | "aborted" | "dropped" | "quarantined") | "interrupted" | "withdrawn";
                /** Format: date-time */
                updated_at: string;
            }[];
        };
        /** SchedulerRepairRequest */
        SchedulerRepairRequest: {
            /** @default false */
            dry_run: boolean;
            operation: {
                /** @enum {string} */
                expected_status: "active" | "triggered" | "resolved" | "cancelled" | "expired";
                /** Format: date-time */
                expected_updated_at: string;
                /** @constant */
                kind: "cancel_wait";
                wait_id: string;
            } | {
                expected_status: ("queued" | "dequeued" | "processed" | "interjected" | "aborted" | "dropped" | "quarantined") | "interrupted" | "withdrawn";
                /** Format: date-time */
                expected_updated_at: string;
                /** @constant */
                kind: "drop_wake_only_queue_entry";
                message_id: string;
            };
            reason: string;
        };
        /** SchedulerRepairResult */
        SchedulerRepairResult: {
            after: unknown;
            agent_id: string;
            backup_path?: string | null;
            before: unknown;
            changed: boolean;
            dry_run: boolean;
            operation: string;
        };
        /** SearchRequest */
        SearchRequest: {
            agent_ids?: string[] | null;
            /** @default false */
            include_all_workspaces: boolean;
            /** Format: uint */
            limit?: number | null;
            query: string;
            /** @default [] */
            types: string[];
        };
        /** SearchResponse */
        SearchResponse: {
            /**
             * @description Aggregate across the queried agents; per-agent detail is available in
             *      `index_status_by_agent` when the request spanned multiple agents.
             */
            index_status: {
                consumption_was_limited?: boolean;
                /**
                 * Format: int64
                 * @description Highest applied contiguous runtime outbox `change_seq`.
                 */
                cursor: number;
                freshness: string;
                /**
                 * Format: int64
                 * @description Monotonic produced watermark: highest `change_seq` ever appended for
                 *      the agent. Unlike the drained-outbox maximum, it never returns to 0.
                 */
                high_watermark: number;
                indexing_needed?: boolean;
                /**
                 * Format: int64
                 * @description Sequence distance `produced - applied`. Cross-agent global
                 *      autoincrement makes this an upper-bound hint only; `pending_count` is
                 *      the exact backlog metric.
                 */
                lag: number;
                /** Format: date-time */
                last_indexed_at?: string | null;
                /**
                 * Format: int64
                 * @description Age of the oldest pending outbox row, the real propagation delay.
                 */
                oldest_pending_age_ms?: number | null;
                /**
                 * Format: int64
                 * @description Exact pending outbox row count for this agent.
                 */
                pending_count?: number;
                /** Format: uint64 */
                rebuild_documents_processed?: number | null;
                /** Format: date-time */
                rebuild_last_progress_at?: string | null;
                rebuild_phase?: string | null;
                /** Format: date-time */
                rebuild_started_at?: string | null;
                results_may_be_incomplete?: boolean;
                /**
                 * Format: uint
                 * @description Failures hit by this index handle's current consume pass. Transient
                 *      by design; not a durable health history.
                 */
                skipped_error_count?: number;
                /**
                 * @description Machine-readable reasons the index is not currently fresh:
                 *      `index_missing`, `dirty_marker`, `backfill_incomplete`, `outbox_lag`,
                 *      `pending_sources`, `stale_projection`, `consume_error`. Empty when
                 *      fresh. The background daemon self-heals every reason; they are
                 *      diagnostic, not a manual-work order.
                 */
                stale_reasons?: string[];
            };
            index_status_by_agent?: {
                [key: string]: {
                    consumption_was_limited?: boolean;
                    /**
                     * Format: int64
                     * @description Highest applied contiguous runtime outbox `change_seq`.
                     */
                    cursor: number;
                    freshness: string;
                    /**
                     * Format: int64
                     * @description Monotonic produced watermark: highest `change_seq` ever appended for
                     *      the agent. Unlike the drained-outbox maximum, it never returns to 0.
                     */
                    high_watermark: number;
                    indexing_needed?: boolean;
                    /**
                     * Format: int64
                     * @description Sequence distance `produced - applied`. Cross-agent global
                     *      autoincrement makes this an upper-bound hint only; `pending_count` is
                     *      the exact backlog metric.
                     */
                    lag: number;
                    /** Format: date-time */
                    last_indexed_at?: string | null;
                    /**
                     * Format: int64
                     * @description Age of the oldest pending outbox row, the real propagation delay.
                     */
                    oldest_pending_age_ms?: number | null;
                    /**
                     * Format: int64
                     * @description Exact pending outbox row count for this agent.
                     */
                    pending_count?: number;
                    /** Format: uint64 */
                    rebuild_documents_processed?: number | null;
                    /** Format: date-time */
                    rebuild_last_progress_at?: string | null;
                    rebuild_phase?: string | null;
                    /** Format: date-time */
                    rebuild_started_at?: string | null;
                    results_may_be_incomplete?: boolean;
                    /**
                     * Format: uint
                     * @description Failures hit by this index handle's current consume pass. Transient
                     *      by design; not a durable health history.
                     */
                    skipped_error_count?: number;
                    /**
                     * @description Machine-readable reasons the index is not currently fresh:
                     *      `index_missing`, `dirty_marker`, `backfill_incomplete`, `outbox_lag`,
                     *      `pending_sources`, `stale_projection`, `consume_error`. Empty when
                     *      fresh. The background daemon self-heals every reason; they are
                     *      diagnostic, not a manual-work order.
                     */
                    stale_reasons?: string[];
                };
            } | null;
            /** Format: uint */
            limit: number;
            query: string;
            results: {
                agent_id: string;
                kind: string;
                metadata: unknown;
                scope_kind: string;
                /** Format: double */
                score: number;
                snippet: string;
                source_path?: string | null;
                source_ref: string;
                title: string;
                /** Format: date-time */
                updated_at: string;
                workspace_id?: string | null;
            }[];
        };
        /**
         * @description User preference; adapters own wire values such as Codex's `priority`.
         * @enum {string}
         */
        ServiceTier: "default" | "fast" | "ultrafast";
        /** SessionExchangeRequest */
        SessionExchangeRequest: {
            credential: string;
            /** @default null */
            native_verifier: string | null;
        };
        /** SessionResponse */
        SessionResponse: {
            /** Format: date-time */
            expires_at?: string | null;
            ok: boolean;
            user_id: string;
        };
        SetAgentAcpModelRequest: ({
            /** @enum {string} */
            action: "set";
            model_id?: string;
            thinking_level?: string;
        } | unknown | unknown) | {
            /** @enum {string} */
            action: "clear";
            /** @enum {string} */
            target?: "all" | "model" | "thinking_level";
        };
        /** @description Baseline request DTO schema. Per-field schemas will be tightened as HTTP envelope and DTO contracts stabilize. */
        SetAgentModelRequest: {
            [key: string]: unknown;
        };
        /** @description Baseline request DTO schema. Per-field schemas will be tightened as HTTP envelope and DTO contracts stabilize. */
        SetAgentTimezoneRequest: {
            [key: string]: unknown;
        };
        /** SetRuntimeCredentialRequest */
        SetCredentialRequest: {
            fields?: {
                [key: string]: string;
            };
            headers?: {
                [key: string]: string;
            };
            kind: string;
            /** @default  */
            material: string;
            password?: string | null;
            username?: string | null;
        };
        SlimAgentModelDto: {
            active_model?: string | null;
            effective_fallback_models?: string[];
            effective_model: string;
            effective_service_tier?: components["schemas"]["ServiceTier"] | null;
            /** @default false */
            fallback_active: boolean;
            override_model?: string | null;
            override_reasoning_effort?: string | null;
            override_service_tier?: components["schemas"]["ServiceTier"] | null;
            requested_model?: string | null;
            runtime_default_model: string;
            source: components["schemas"]["AgentModelSource"];
        };
        /** SlimTaskDto */
        SlimTaskDto: {
            agent_id: string;
            /** Format: date-time */
            created_at: string;
            id: string;
            /** @enum {string} */
            kind: "agent_message_wait" | "actor_invocation" | "command_task" | "child_agent_task" | "sleep_job" | "subagent_task" | "worktree_subagent_task";
            parent_message_id?: string | null;
            /** @enum {string} */
            status: "queued" | "running" | "cancelling" | "completed" | "failed" | "cancelled" | "interrupted";
            summary?: string | null;
            target?: {
                agent_id: string;
                /**
                 * Format: uint64
                 * @description Absent for legacy evidence; must not be filled from a current identity.
                 */
                incarnation?: number | null;
                /** @enum {string} */
                kind: "child_agent" | "agent_message_wait";
            } | null;
            /** Format: date-time */
            updated_at: string;
            work_item_id?: string | null;
        };
        /** SlimWorkItemDto */
        SlimWorkItemDto: {
            agent_id: string;
            blocked_by?: string | null;
            /** @enum {string} */
            candidate_class: "current_runnable" | "triggered_blocked" | "queued_runnable" | "waiting_for_operator" | "yielded" | "blocked" | "completing" | "completed_recent";
            /** Format: date-time */
            created_at: string;
            current_todo?: {
                /** @enum {string} */
                state: "pending" | "in_progress" | "completed";
                text: string;
            } | null;
            /** @enum {string} */
            focus: "current" | "queued" | "yielded" | "blocked" | "completing" | "completed";
            id: string;
            is_current: boolean;
            is_runnable: boolean;
            objective: string;
            /** @enum {string} */
            plan_status: "draft" | "ready" | "needs_input";
            /** @enum {string} */
            readiness: "runnable" | "yielded" | "waiting_for_operator" | "blocked" | "completing" | "completed";
            /** @enum {string} */
            reason_code: "completing" | "completed" | "continuation_yielded" | "active_task_wait" | "active_operator_wait" | "active_timer_wait" | "active_external_wait" | "active_system_wait" | "manual_blocker" | "plan_needs_input" | "runnable";
            /** Format: date-time */
            recheck_at?: string | null;
            result_brief_id?: string | null;
            result_summary?: string | null;
            /** Format: uint64 */
            revision: number;
            /** @enum {string} */
            scheduling_state: "runnable" | "yielded_to_work_item" | "waiting_operator" | "waiting_task" | "waiting_external" | "waiting_timer" | "waiting_system" | "blocked" | "completing" | "completed";
            /** @enum {string} */
            state: "open" | "completing" | "completed";
            turn_id?: string | null;
            /** Format: date-time */
            updated_at: string;
            workspace_id: string;
        };
        /**
         * StreamEventEnvelope
         * @description One event on the public event surface. The `payload` object is the only
         *      data source: correlation ids such as `message_id`, `task_id`,
         *      `work_item_id`, `correlation_id`, and `causation_id` live in the payload
         *      itself and are no longer duplicated into an envelope `provenance` object.
         */
        StreamEventEnvelope: {
            agent_id: string;
            event_log_epoch: string;
            /** Format: uint64 */
            event_seq: number;
            id: string;
            payload: unknown;
            /**
             * @description Registry payload schema. Present only on typed events; legacy audit
             *      events are schema-less and carry their data as-is. The envelope
             *      contract version is declared per stream, not per event.
             */
            payload_schema?: string | null;
            /** Format: uint32 */
            payload_schema_version?: number | null;
            /**
             * @description Additive classification derived from the runtime event registry.
             *      Present only while `events.projection-effect.v1` is advertised.
             */
            projection_effect?: ("none" | "display_invalidation") | null;
            /** Format: date-time */
            ts: string;
            type: string;
        };
        SubagentListItem: {
            direct_supervisor_agent_id: string | null;
            identity: components["schemas"]["AgentIdentityView"];
            latest_brief: components["schemas"]["AgentLatestBrief"] | null;
            scheduling_posture: components["schemas"]["AgentPostureProjection"];
            status: components["schemas"]["AgentStatus"];
            /** Format: date-time */
            updated_at: string;
        };
        SubagentListPage: {
            limit: number;
            next_cursor: string | null;
            subagents: components["schemas"]["SubagentListItem"][];
        };
        /**
         * SwitchWorkspaceRequest
         * @description Workspace switch request aligned with the `SwitchWorkspaceArgs` contract:
         *      exactly one of `workspace_id`, `execution_root_id`, or `path`.
         */
        SwitchWorkspaceRequest: {
            cwd?: string | null;
            execution_root_id?: string | null;
            path?: string | null;
            workspace_id?: string | null;
        };
        /** SwitchWorkspaceResult */
        SwitchWorkspaceResult: {
            /** @enum {string} */
            access_mode: "shared_read" | "exclusive_write";
            cwd: string;
            disposition: string;
            execution_root: string;
            execution_root_id: string;
            /** @enum {string} */
            projection_kind: "canonical_root" | "git_worktree_root";
            summary_text?: string | null;
            workspace_anchor: string;
            workspace_id: string;
        };
        /** SyncTemplateRemoteSourcesRequest */
        SyncTemplateRemoteSourcesRequest: {
            /**
             * @description Force a refresh even if a later TTL policy would consider the cache
             *      fresh. Currently accepted for forward compatibility.
             */
            force?: boolean;
            /**
             * @description Optional configured source id. When omitted, all enabled remote sources
             *      are synchronized.
             */
            source_id?: string | null;
        };
        /** TailscaleServeStatus */
        TailscaleServeStatus: {
            available: boolean;
            conflict: boolean;
            connected: boolean;
            control_authentication_available: boolean;
            desired_enabled: boolean;
            details?: string | null;
            hostname?: string | null;
            message: string;
            serve_url?: string | null;
            serving: boolean;
            /** @enum {string} */
            state: "unavailable" | "stopped" | "logged_out" | "connected" | "serving" | "unknown";
            status_known: boolean;
        };
        /** @description Baseline request DTO schema. Per-field schemas will be tightened as HTTP envelope and DTO contracts stabilize. */
        TaskInputRequest: {
            [key: string]: unknown;
        };
        /** TaskInputResult */
        TaskInputResult: {
            accepted_input: boolean;
            /** Format: uint64 */
            bytes_written?: number | null;
            input_target?: string | null;
            summary_text?: string | null;
            task: {
                child_agent_id?: string | null;
                child_observability?: {
                    /** @enum {string|null} */
                    blocked_reason?: "managed_task_queued" | "managed_task_running" | "managed_task_cancelling" | "awaiting_managed_task" | null;
                    current_work_item_id?: string | null;
                    last_progress_brief?: string | null;
                    last_result_brief?: string | null;
                    /** @enum {string} */
                    phase: "running" | "blocked" | "waiting" | "terminal";
                    /** @enum {string|null} */
                    waiting_reason?: "awaiting_operator_input" | "awaiting_external_change" | "awaiting_task_result" | "awaiting_timer" | null;
                    work_summary?: string | null;
                } | null;
                child_supervision?: {
                    child_agent_id: string;
                    child_work_item_id?: string | null;
                    cleanup_owner: string;
                    cleanup_status?: string | null;
                    delegation_id?: string | null;
                    followup_target: string;
                    parent_agent_id: string;
                    parent_work_item_id?: string | null;
                    supervision_task_id: string;
                    /** @enum {string|null} */
                    workspace_mode?: "inherit" | "worktree" | null;
                    worktree?: {
                        actual_branch?: string | null;
                        auto_cleaned_up?: boolean | null;
                        branch_cleanup_error?: string | null;
                        branch_cleanup_status?: string | null;
                        changed_files?: string[];
                        cleanup_error?: string | null;
                        cleanup_reason?: string | null;
                        cleanup_status?: string | null;
                        original_branch?: string | null;
                        original_cwd?: string | null;
                        projection_kind?: string | null;
                        retained_for_review?: boolean | null;
                        worktree_branch?: string | null;
                        worktree_path?: string | null;
                    } | null;
                } | null;
                command?: {
                    accepts_input?: boolean | null;
                    cmd?: string | null;
                    cmd_digest?: string | null;
                    /** Format: int32 */
                    exit_status?: number | null;
                    input_target?: string | null;
                    login?: boolean | null;
                    output_capture?: {
                        /** Format: uint64 */
                        available_disk_bytes?: number | null;
                        /** Format: uint64 */
                        decoded_bytes: number;
                        /** Format: uint64 */
                        dropped_bytes: number;
                        /** Format: uint64 */
                        emitted_bytes: number;
                        /** Format: uint64 */
                        execution_quota_bytes: number;
                        /** @enum {string|null} */
                        failure_code?: "output_limit_exceeded" | "low_disk_space" | "output_persistence_failed" | null;
                        /** Format: uint64 */
                        required_free_disk_bytes?: number | null;
                        /** Format: uint64 */
                        retained_bytes: number;
                        /** Format: uint64 */
                        retention_limit_bytes: number;
                        truncated: boolean;
                    } | null;
                    output_path?: string | null;
                    promoted_from_exec_command?: boolean | null;
                    result_summary?: string | null;
                    shell?: string | null;
                    terminal_reentry?: boolean | null;
                    tty?: boolean | null;
                    workdir?: string | null;
                } | null;
                /** Format: date-time */
                created_at: string;
                initial_input_delivery?: {
                    child_agent_id?: string | null;
                    /** Format: uint64 */
                    child_incarnation?: number | null;
                    identity_state: "not_created" | "created" | "unconfirmed";
                    next_step: string;
                    reason: string;
                    recovery_action: "safe_to_redispatch" | "inspect_original_execution" | "hold_and_recheck";
                    source_message_id?: string | null;
                    source_turn_id?: string | null;
                    state: "not_committed" | "committed" | "unknown";
                } | null;
                kind: string;
                model_resolution?: {
                    policy_notes?: string[];
                    requested?: {
                        allow_fallback?: boolean | null;
                        /** Format: uint32 */
                        max_output_tokens?: number | null;
                        model: string;
                        provider: string;
                        reasoning_effort?: string | null;
                        /** Format: double */
                        temperature?: number | null;
                    } | null;
                    /** @enum {string} */
                    resolution_status: "inherited" | "accepted" | "normalized" | "fallback_used" | "rejected";
                    resolved_model: string;
                    resolved_parameters?: {
                        [key: string]: unknown;
                    } | null;
                    resolved_provider: string;
                } | null;
                parent_message_id?: string | null;
                /** @enum {string} */
                status: "queued" | "running" | "cancelling" | "completed" | "failed" | "cancelled" | "interrupted";
                summary?: string | null;
                target?: {
                    agent_id: string;
                    /**
                     * Format: uint64
                     * @description Absent for legacy evidence; must not be filled from a current identity.
                     */
                    incarnation?: number | null;
                    /** @enum {string} */
                    kind: "child_agent" | "agent_message_wait";
                } | null;
                task_id: string;
                token_usage?: {
                    last_turn?: {
                        /** Format: uint64 */
                        input_tokens: number;
                        /** Format: uint64 */
                        output_tokens: number;
                        /** Format: uint64 */
                        total_tokens: number;
                    } | null;
                    total: {
                        /** Format: uint64 */
                        input_tokens: number;
                        /** Format: uint64 */
                        output_tokens: number;
                        /** Format: uint64 */
                        total_tokens: number;
                    };
                    /** Format: uint64 */
                    total_model_rounds: number;
                } | null;
                /** Format: date-time */
                updated_at: string;
                /** @enum {string} */
                wait_policy: "background";
            };
        };
        /** @enum {string} */
        TaskKind: "agent_message_wait" | "actor_invocation" | "command_task" | "child_agent_task" | "sleep_job" | "subagent_task" | "worktree_subagent_task";
        /** Array_of_TaskRecordDto */
        TaskListResponse: components["schemas"]["TaskRecordDto"][];
        /** TaskOutputResult */
        TaskOutputResult: {
            /** @enum {string} */
            retrieval_status: "success" | "timeout" | "not_ready";
            task: {
                artifacts?: {
                    path: string;
                }[];
                child_supervision?: {
                    child_agent_id: string;
                    child_work_item_id?: string | null;
                    cleanup_owner: string;
                    cleanup_status?: string | null;
                    delegation_id?: string | null;
                    followup_target: string;
                    parent_agent_id: string;
                    parent_work_item_id?: string | null;
                    supervision_task_id: string;
                    /** @enum {string|null} */
                    workspace_mode?: "inherit" | "worktree" | null;
                    worktree?: {
                        actual_branch?: string | null;
                        auto_cleaned_up?: boolean | null;
                        branch_cleanup_error?: string | null;
                        branch_cleanup_status?: string | null;
                        changed_files?: string[];
                        cleanup_error?: string | null;
                        cleanup_reason?: string | null;
                        cleanup_status?: string | null;
                        original_branch?: string | null;
                        original_cwd?: string | null;
                        projection_kind?: string | null;
                        retained_for_review?: boolean | null;
                        worktree_branch?: string | null;
                        worktree_path?: string | null;
                    } | null;
                } | null;
                /** Format: int32 */
                exit_status?: number | null;
                failure_artifact?: {
                    /** @enum {string} */
                    category: "transport" | "protocol" | "runtime" | "task" | "unknown";
                    context?: {
                        causation_id?: string | null;
                        correlation_id?: string | null;
                        message_id?: string | null;
                        model_ref?: string | null;
                        provider?: string | null;
                        run_id?: string | null;
                        task_id?: string | null;
                        tool_execution_id?: string | null;
                        turn_id?: string | null;
                        work_item_id?: string | null;
                    };
                    /** @enum {string|null} */
                    domain?: "runtime" | "storage" | "policy" | "io" | "conflict" | "not_found" | "validation" | "provider" | "tool" | "task" | "http" | "unknown" | null;
                    /** Format: int32 */
                    exit_status?: number | null;
                    kind: string;
                    metadata?: {
                        [key: string]: string;
                    };
                    model_ref?: string | null;
                    provider?: string | null;
                    recovery_hint?: string | null;
                    retryable?: boolean | null;
                    source_chain?: string[];
                    /** Format: uint16 */
                    status?: number | null;
                    summary: string;
                    task_id?: string | null;
                } | null;
                kind: string;
                /** Format: uint */
                output_artifact?: number | null;
                output_capture?: {
                    /** Format: uint64 */
                    available_disk_bytes?: number | null;
                    /** Format: uint64 */
                    decoded_bytes: number;
                    /** Format: uint64 */
                    dropped_bytes: number;
                    /** Format: uint64 */
                    emitted_bytes: number;
                    /** Format: uint64 */
                    execution_quota_bytes: number;
                    /** @enum {string|null} */
                    failure_code?: "output_limit_exceeded" | "low_disk_space" | "output_persistence_failed" | null;
                    /** Format: uint64 */
                    required_free_disk_bytes?: number | null;
                    /** Format: uint64 */
                    retained_bytes: number;
                    /** Format: uint64 */
                    retention_limit_bytes: number;
                    truncated: boolean;
                } | null;
                output_preview: string;
                output_truncated: boolean;
                result_summary?: string | null;
                /** @enum {string} */
                status: "queued" | "running" | "cancelling" | "completed" | "failed" | "cancelled" | "interrupted";
                summary?: string | null;
                task_id: string;
                token_usage?: {
                    last_turn?: {
                        /** Format: uint64 */
                        input_tokens: number;
                        /** Format: uint64 */
                        output_tokens: number;
                        /** Format: uint64 */
                        total_tokens: number;
                    } | null;
                    total: {
                        /** Format: uint64 */
                        input_tokens: number;
                        /** Format: uint64 */
                        output_tokens: number;
                        /** Format: uint64 */
                        total_tokens: number;
                    };
                    /** Format: uint64 */
                    total_model_rounds: number;
                } | null;
            };
        };
        /** @description Keep the original task-list fields while sharing the state/detail target contract. */
        TaskRecordDto: {
            agent_id: string;
            /** Format: date-time */
            created_at: string;
            /** @default null */
            detail: unknown;
            id: string;
            kind: components["schemas"]["TaskKind"];
            parent_message_id?: string | null;
            /** @default null */
            recovery: components["schemas"]["TaskRecoverySpec"] | null;
            status: components["schemas"]["TaskStatus"];
            summary?: string | null;
            target?: components["schemas"]["TaskTargetRef"] | null;
            /** Format: date-time */
            updated_at: string;
            work_item_id?: string | null;
        };
        TaskRecoverySpec: {
            /** Format: int64 */
            after_delivery_rowid?: number | null;
            authority_class: components["schemas"]["AuthorityClass"];
            delivery_id?: string | null;
            /** @constant */
            kind: "agent_message_wait";
            message: string;
            /**
             * Format: date-time
             * @description Missing on historical tasks: retain unlimited waiting.
             */
            reply_deadline_at?: string | null;
            /**
             * Format: uint64
             * @description Required for runtime-derived replies, never inferred on recovery.
             */
            requester_incarnation?: number | null;
            summary: string;
            target_agent_id: string;
        } | {
            authority_class: components["schemas"]["AuthorityClass"];
            created_new_subagent: boolean;
            /** @constant */
            kind: "agent_invocation";
            /** @default retain */
            lifecycle_disposition: components["schemas"]["AgentLifecycleDisposition"];
            prompt: string;
            summary: string;
            target_agent_id?: string | null;
            workspace_mode: components["schemas"]["ChildAgentWorkspaceMode"];
        } | {
            authority_class: components["schemas"]["AuthorityClass"];
            /** @constant */
            kind: "child_agent_task";
            /** @default delete_on_terminal */
            lifecycle_disposition: components["schemas"]["AgentLifecycleDisposition"];
            prompt: string;
            summary: string;
            workspace_mode: components["schemas"]["ChildAgentWorkspaceMode"];
        } | {
            authority_class: components["schemas"]["AuthorityClass"];
            /** @constant */
            kind: "subagent_task";
            prompt: string;
            summary: string;
        } | {
            authority_class: components["schemas"]["AuthorityClass"];
            /** @constant */
            kind: "worktree_subagent_task";
            prompt: string;
            summary: string;
        } | {
            authority_class: components["schemas"]["AuthorityClass"];
            /** @constant */
            kind: "command_task";
            promoted_from_exec_command: boolean;
            spec: components["schemas"]["CommandTaskSpec"];
            summary: string;
        };
        /** @enum {string} */
        TaskStatus: "queued" | "running" | "cancelling" | "completed" | "failed" | "cancelled" | "interrupted";
        /** TaskStatusSnapshot */
        TaskStatusSnapshot: {
            child_agent_id?: string | null;
            child_observability?: {
                /** @enum {string|null} */
                blocked_reason?: "managed_task_queued" | "managed_task_running" | "managed_task_cancelling" | "awaiting_managed_task" | null;
                current_work_item_id?: string | null;
                last_progress_brief?: string | null;
                last_result_brief?: string | null;
                /** @enum {string} */
                phase: "running" | "blocked" | "waiting" | "terminal";
                /** @enum {string|null} */
                waiting_reason?: "awaiting_operator_input" | "awaiting_external_change" | "awaiting_task_result" | "awaiting_timer" | null;
                work_summary?: string | null;
            } | null;
            child_supervision?: {
                child_agent_id: string;
                child_work_item_id?: string | null;
                cleanup_owner: string;
                cleanup_status?: string | null;
                delegation_id?: string | null;
                followup_target: string;
                parent_agent_id: string;
                parent_work_item_id?: string | null;
                supervision_task_id: string;
                /** @enum {string|null} */
                workspace_mode?: "inherit" | "worktree" | null;
                worktree?: {
                    actual_branch?: string | null;
                    auto_cleaned_up?: boolean | null;
                    branch_cleanup_error?: string | null;
                    branch_cleanup_status?: string | null;
                    changed_files?: string[];
                    cleanup_error?: string | null;
                    cleanup_reason?: string | null;
                    cleanup_status?: string | null;
                    original_branch?: string | null;
                    original_cwd?: string | null;
                    projection_kind?: string | null;
                    retained_for_review?: boolean | null;
                    worktree_branch?: string | null;
                    worktree_path?: string | null;
                } | null;
            } | null;
            command?: {
                accepts_input?: boolean | null;
                cmd?: string | null;
                cmd_digest?: string | null;
                /** Format: int32 */
                exit_status?: number | null;
                input_target?: string | null;
                login?: boolean | null;
                output_capture?: {
                    /** Format: uint64 */
                    available_disk_bytes?: number | null;
                    /** Format: uint64 */
                    decoded_bytes: number;
                    /** Format: uint64 */
                    dropped_bytes: number;
                    /** Format: uint64 */
                    emitted_bytes: number;
                    /** Format: uint64 */
                    execution_quota_bytes: number;
                    /** @enum {string|null} */
                    failure_code?: "output_limit_exceeded" | "low_disk_space" | "output_persistence_failed" | null;
                    /** Format: uint64 */
                    required_free_disk_bytes?: number | null;
                    /** Format: uint64 */
                    retained_bytes: number;
                    /** Format: uint64 */
                    retention_limit_bytes: number;
                    truncated: boolean;
                } | null;
                output_path?: string | null;
                promoted_from_exec_command?: boolean | null;
                result_summary?: string | null;
                shell?: string | null;
                terminal_reentry?: boolean | null;
                tty?: boolean | null;
                workdir?: string | null;
            } | null;
            /** Format: date-time */
            created_at: string;
            initial_input_delivery?: {
                child_agent_id?: string | null;
                /** Format: uint64 */
                child_incarnation?: number | null;
                identity_state: "not_created" | "created" | "unconfirmed";
                next_step: string;
                reason: string;
                recovery_action: "safe_to_redispatch" | "inspect_original_execution" | "hold_and_recheck";
                source_message_id?: string | null;
                source_turn_id?: string | null;
                state: "not_committed" | "committed" | "unknown";
            } | null;
            kind: string;
            model_resolution?: {
                policy_notes?: string[];
                requested?: {
                    allow_fallback?: boolean | null;
                    /** Format: uint32 */
                    max_output_tokens?: number | null;
                    model: string;
                    provider: string;
                    reasoning_effort?: string | null;
                    /** Format: double */
                    temperature?: number | null;
                } | null;
                /** @enum {string} */
                resolution_status: "inherited" | "accepted" | "normalized" | "fallback_used" | "rejected";
                resolved_model: string;
                resolved_parameters?: {
                    [key: string]: unknown;
                } | null;
                resolved_provider: string;
            } | null;
            parent_message_id?: string | null;
            /** @enum {string} */
            status: "queued" | "running" | "cancelling" | "completed" | "failed" | "cancelled" | "interrupted";
            summary?: string | null;
            target?: {
                agent_id: string;
                /**
                 * Format: uint64
                 * @description Absent for legacy evidence; must not be filled from a current identity.
                 */
                incarnation?: number | null;
                /** @enum {string} */
                kind: "child_agent" | "agent_message_wait";
            } | null;
            task_id: string;
            token_usage?: {
                last_turn?: {
                    /** Format: uint64 */
                    input_tokens: number;
                    /** Format: uint64 */
                    output_tokens: number;
                    /** Format: uint64 */
                    total_tokens: number;
                } | null;
                total: {
                    /** Format: uint64 */
                    input_tokens: number;
                    /** Format: uint64 */
                    output_tokens: number;
                    /** Format: uint64 */
                    total_tokens: number;
                };
                /** Format: uint64 */
                total_model_rounds: number;
            } | null;
            /** Format: date-time */
            updated_at: string;
            /** @enum {string} */
            wait_policy: "background";
        };
        /** @description Baseline request DTO schema. Per-field schemas will be tightened as HTTP envelope and DTO contracts stabilize. */
        TaskStopRequest: {
            [key: string]: unknown;
        };
        /** TaskStopResult */
        TaskStopResult: {
            force_stop_requested: boolean;
            stop_requested: boolean;
            summary_text?: string | null;
            task: {
                child_agent_id?: string | null;
                child_observability?: {
                    /** @enum {string|null} */
                    blocked_reason?: "managed_task_queued" | "managed_task_running" | "managed_task_cancelling" | "awaiting_managed_task" | null;
                    current_work_item_id?: string | null;
                    last_progress_brief?: string | null;
                    last_result_brief?: string | null;
                    /** @enum {string} */
                    phase: "running" | "blocked" | "waiting" | "terminal";
                    /** @enum {string|null} */
                    waiting_reason?: "awaiting_operator_input" | "awaiting_external_change" | "awaiting_task_result" | "awaiting_timer" | null;
                    work_summary?: string | null;
                } | null;
                child_supervision?: {
                    child_agent_id: string;
                    child_work_item_id?: string | null;
                    cleanup_owner: string;
                    cleanup_status?: string | null;
                    delegation_id?: string | null;
                    followup_target: string;
                    parent_agent_id: string;
                    parent_work_item_id?: string | null;
                    supervision_task_id: string;
                    /** @enum {string|null} */
                    workspace_mode?: "inherit" | "worktree" | null;
                    worktree?: {
                        actual_branch?: string | null;
                        auto_cleaned_up?: boolean | null;
                        branch_cleanup_error?: string | null;
                        branch_cleanup_status?: string | null;
                        changed_files?: string[];
                        cleanup_error?: string | null;
                        cleanup_reason?: string | null;
                        cleanup_status?: string | null;
                        original_branch?: string | null;
                        original_cwd?: string | null;
                        projection_kind?: string | null;
                        retained_for_review?: boolean | null;
                        worktree_branch?: string | null;
                        worktree_path?: string | null;
                    } | null;
                } | null;
                command?: {
                    accepts_input?: boolean | null;
                    cmd?: string | null;
                    cmd_digest?: string | null;
                    /** Format: int32 */
                    exit_status?: number | null;
                    input_target?: string | null;
                    login?: boolean | null;
                    output_capture?: {
                        /** Format: uint64 */
                        available_disk_bytes?: number | null;
                        /** Format: uint64 */
                        decoded_bytes: number;
                        /** Format: uint64 */
                        dropped_bytes: number;
                        /** Format: uint64 */
                        emitted_bytes: number;
                        /** Format: uint64 */
                        execution_quota_bytes: number;
                        /** @enum {string|null} */
                        failure_code?: "output_limit_exceeded" | "low_disk_space" | "output_persistence_failed" | null;
                        /** Format: uint64 */
                        required_free_disk_bytes?: number | null;
                        /** Format: uint64 */
                        retained_bytes: number;
                        /** Format: uint64 */
                        retention_limit_bytes: number;
                        truncated: boolean;
                    } | null;
                    output_path?: string | null;
                    promoted_from_exec_command?: boolean | null;
                    result_summary?: string | null;
                    shell?: string | null;
                    terminal_reentry?: boolean | null;
                    tty?: boolean | null;
                    workdir?: string | null;
                } | null;
                /** Format: date-time */
                created_at: string;
                initial_input_delivery?: {
                    child_agent_id?: string | null;
                    /** Format: uint64 */
                    child_incarnation?: number | null;
                    identity_state: "not_created" | "created" | "unconfirmed";
                    next_step: string;
                    reason: string;
                    recovery_action: "safe_to_redispatch" | "inspect_original_execution" | "hold_and_recheck";
                    source_message_id?: string | null;
                    source_turn_id?: string | null;
                    state: "not_committed" | "committed" | "unknown";
                } | null;
                kind: string;
                model_resolution?: {
                    policy_notes?: string[];
                    requested?: {
                        allow_fallback?: boolean | null;
                        /** Format: uint32 */
                        max_output_tokens?: number | null;
                        model: string;
                        provider: string;
                        reasoning_effort?: string | null;
                        /** Format: double */
                        temperature?: number | null;
                    } | null;
                    /** @enum {string} */
                    resolution_status: "inherited" | "accepted" | "normalized" | "fallback_used" | "rejected";
                    resolved_model: string;
                    resolved_parameters?: {
                        [key: string]: unknown;
                    } | null;
                    resolved_provider: string;
                } | null;
                parent_message_id?: string | null;
                /** @enum {string} */
                status: "queued" | "running" | "cancelling" | "completed" | "failed" | "cancelled" | "interrupted";
                summary?: string | null;
                target?: {
                    agent_id: string;
                    /**
                     * Format: uint64
                     * @description Absent for legacy evidence; must not be filled from a current identity.
                     */
                    incarnation?: number | null;
                    /** @enum {string} */
                    kind: "child_agent" | "agent_message_wait";
                } | null;
                task_id: string;
                token_usage?: {
                    last_turn?: {
                        /** Format: uint64 */
                        input_tokens: number;
                        /** Format: uint64 */
                        output_tokens: number;
                        /** Format: uint64 */
                        total_tokens: number;
                    } | null;
                    total: {
                        /** Format: uint64 */
                        input_tokens: number;
                        /** Format: uint64 */
                        output_tokens: number;
                        /** Format: uint64 */
                        total_tokens: number;
                    };
                    /** Format: uint64 */
                    total_model_rounds: number;
                } | null;
                /** Format: date-time */
                updated_at: string;
                /** @enum {string} */
                wait_policy: "background";
            };
        };
        /** @enum {string} */
        TaskTargetKind: "child_agent" | "agent_message_wait";
        TaskTargetRef: {
            agent_id: string;
            /**
             * Format: uint64
             * @description Absent for legacy evidence; must not be filled from a current identity.
             */
            incarnation?: number | null;
            kind: components["schemas"]["TaskTargetKind"];
        };
        /**
         * TimerContentPatch
         * @description Omitted fields are unchanged; an explicit null clears the value.
         */
        TimerContentPatch: {
            instruction?: string | null;
            /** @description Legacy alias for instruction; do not send both. */
            summary?: string | null;
            title?: string | null;
        };
        /** TimerRecord */
        TimerRecord: {
            agent_id: string;
            calendar?: {
                /** @description A standard five-field cron expression. */
                expression: string;
                /** @description An IANA timezone name, for example `America/Los_Angeles`. */
                timezone: string;
            } | null;
            /** Format: date-time */
            created_at: string;
            /** Format: uint64 */
            duration_ms: number;
            /**
             * Format: uint64
             * @default 0
             */
            fire_count: number;
            id: string;
            instruction?: string | null;
            /** Format: uint64 */
            interval_ms?: number | null;
            /**
             * Format: date-time
             * @default null
             */
            last_fired_at: string | null;
            /**
             * Format: date-time
             * @default null
             */
            next_fire_at: string | null;
            /**
             * Format: uint64
             * @description Frozen time until the next non-calendar trigger, in milliseconds.
             */
            paused_remaining_ms?: number | null;
            repeat: boolean;
            /**
             * Format: uint64
             * @description Fences scheduler producers across a pause, even if resumed at the same instant.
             */
            schedule_generation?: number;
            /**
             * @default active
             * @enum {string}
             */
            status: "active" | "paused" | "completed" | "cancelled";
            /** @description Legacy alias for `instruction`. */
            summary?: string | null;
            title?: string | null;
        };
        /** ToolExecutionArtifactContent */
        ToolExecutionArtifactContent: {
            /** Format: uint */
            artifact_index: number;
            content: string;
            /** Format: uint64 */
            size: number;
        };
        /** ToolExecutionRecord */
        ToolExecutionRecord: {
            agent_id: string;
            /** @enum {string} */
            authority_class: "operator_instruction" | "runtime_instruction" | "integration_signal" | "external_evidence";
            call_binding?: {
                assistant_round_id: string;
                /** Format: uint64 */
                incarnation: number;
                /** Format: uint */
                model_output_budget: number;
                tool_call_id: string;
            } | null;
            /**
             * Format: date-time
             * @default null
             */
            completed_at: string | null;
            /** Format: date-time */
            created_at: string;
            /**
             * Format: uint64
             * @default 0
             */
            duration_ms: number;
            id: string;
            input: unknown;
            invocation_surface?: string | null;
            output: unknown;
            /** @enum {string} */
            status: "pending" | "deferred" | "success" | "error" | "interrupted";
            summary: string;
            tool_name: string;
            turn_id?: string | null;
            /**
             * Format: uint64
             * @default 0
             */
            turn_index: number;
            work_item_id?: string | null;
        };
        /**
         * TurnContentDeletion
         * @description Successful deletion outcome. `already_deleted` retries keep the first
         *      timestamp and bump no revision.
         */
        TurnContentDeletion: {
            agent_id: string;
            already_deleted: boolean;
            content_deleted_at: string;
            /** Format: uint */
            invalidated_episodes: number;
            /** Format: uint */
            removed_evidence: number;
            /** Format: uint64 */
            revision: number;
            turn_id: string;
            /** Format: uint64 */
            turn_index: number;
        };
        /**
         * TurnContentDeletionPreview
         * @description Confirmation impact scope for a turn deletion. Never carries bodies.
         */
        TurnContentDeletionPreview: {
            agent_id: string;
            already_deleted: boolean;
            /** Format: uint */
            brief_count: number;
            content_deleted_at?: string | null;
            /**
             * @description Human-readable handling notes for derived content (episodes,
             *      compression, search index, artifacts). No bodies.
             */
            derived_handling: string[];
            /** Format: uint */
            input_count: number;
            /** Format: uint64 */
            revision: number;
            /** Format: uint */
            tool_execution_count: number;
            /** Format: uint */
            transcript_count: number;
            turn_id: string;
            /** Format: uint64 */
            turn_index: number;
        };
        /** @description Baseline request DTO schema. Per-field schemas will be tightened as HTTP envelope and DTO contracts stabilize. */
        UninstallSkillRequest: {
            [key: string]: unknown;
        };
        /** ReconcileSkillRequest */
        UpdateSkillRequest: {
            name?: string | null;
        };
        /** UpdateWorkItemRequest */
        UpdateWorkItemRequest: {
            /** @enum {string|null} */
            authority_class?: "operator_instruction" | "runtime_instruction" | "integration_signal" | "external_evidence" | null;
            blocked_by?: unknown;
            /**
             * @description Declaration-based provenance supplied to a CLI launched by an agent.
             *
             *      These values describe the caller and its source activation, but are not
             *      authentication material. A local process can forge them.
             */
            invocation_context?: {
                caller_agent_id: string;
                /** @enum {string|null} */
                inherited_authority_class?: "operator_instruction" | "runtime_instruction" | "integration_signal" | "external_evidence" | null;
                source_activation_id?: string | null;
                source_task_id?: string | null;
                source_turn_id?: string | null;
                source_work_item_id?: string | null;
            } | null;
            objective?: string | null;
            /** @enum {string|null} */
            plan_status?: "draft" | "ready" | "needs_input" | null;
            /** Format: uint64 */
            recheck_after?: number | null;
            todo_list?: {
                /** @enum {string} */
                state: "pending" | "in_progress" | "completed";
                text: string;
            }[] | null;
        };
        /** @enum {string} */
        WaitingReason: "awaiting_operator_input" | "awaiting_external_change" | "awaiting_task_result" | "awaiting_timer";
        /** WorkItemRecord */
        WorkItemRecord: {
            agent_id: string;
            /** @description Descriptive note; never used as a scheduling gate. */
            blocked_by?: string | null;
            /** @description Historical wait-derived blocker metadata. New waits do not write it. */
            blocked_by_wait_id?: string | null;
            completion_intent?: {
                /** Format: date-time */
                created_at: string;
                /** Format: uint64 */
                expected_work_revision: number;
                /** @enum {string} */
                report_requirement: "required";
                /** @enum {string} */
                report_state: "pending" | "bound" | "missing";
                result_brief_id?: string | null;
                source_activation_id?: string | null;
                source_message_id?: string | null;
                source_turn_id?: string | null;
                /** Format: date-time */
                updated_at: string;
                work_item_id: string;
            } | null;
            /** Format: date-time */
            created_at: string;
            id: string;
            objective: string;
            /**
             * Format: date-time
             * @description Stable entry timestamp of the current manual park (`blocked_by` set or
             *      `plan_status == NeedsInput`). Stamped on entering the park and cleared
             *      when leaving it, so attention `since` stays stable across unrelated
             *      objective/todo edits.
             */
            parked_at?: string | null;
            plan_artifact?: {
                /** Format: uint64 */
                bytes: number;
                hash: string;
                /** @default  */
                owner_agent_id: string;
                path: string;
                preview: string;
                preview_complete: boolean;
                /** @default  */
                relative_path: string;
                /** Format: date-time */
                updated_at: string;
                workspace_alias?: string | null;
                /** @default agent_home */
                workspace_id: string;
            } | null;
            /** @enum {string} */
            plan_status: "draft" | "ready" | "needs_input";
            /**
             * Format: date-time
             * @description Historical blocker recheck deadline; no longer scheduled.
             */
            recheck_at?: string | null;
            /** Format: date-time */
            recheck_consumed_at?: string | null;
            result_brief_id?: string | null;
            result_summary?: string | null;
            /**
             * Format: uint64
             * @default 1
             */
            revision: number;
            /** @enum {string} */
            state: "open" | "completing" | "completed";
            todo_list?: {
                /** @enum {string} */
                state: "pending" | "in_progress" | "completed";
                text: string;
            }[];
            turn_id?: string | null;
            /** Format: date-time */
            updated_at: string;
            work_refs?: {
                /** @enum {string} */
                kind: "file" | "tool_execution" | "issue" | "pr" | "url" | "memory" | "task" | "wait" | "workspace" | "other";
                /** Format: date-time */
                last_seen_at: string;
                metadata?: {
                    [key: string]: unknown;
                };
                reason: string;
                ref: string;
                source_ref?: string | null;
                /** @enum {string} */
                status: "active" | "resolved" | "stale" | "archived";
                title?: string | null;
            }[];
            /** @default agent_home */
            workspace_id: string;
        };
        /** @enum {string} */
        WorkspaceAccessMode: "shared_read" | "exclusive_write";
        /** WorkspaceListResponse */
        WorkspaceListResponse: {
            agent_id?: string | null;
            workspaces: {
                active: boolean;
                repo_name?: string | null;
                workspace_alias?: string | null;
                workspace_anchor: string;
                workspace_id: string;
            }[];
        };
        /** @enum {string} */
        WorkspaceProjectionKind: "canonical_root" | "git_worktree_root";
        /**
         * @description Typed metadata for workspace projections, replacing untyped `serde_json::Value`.
         *      Uses `untagged` serde for backward compatibility with previously serialized JSON.
         */
        WorkspaceProjectionMetadata: components["schemas"]["ManagedWorktreeProjectionMetadata"] | components["schemas"]["ExistingGitWorktreeProjectionMetadata"];
        /** WorkspaceReconcileReport */
        WorkspaceReconcileReport: {
            applied: boolean;
            batch_id: string;
            roots: {
                evidence: string;
                execution_root_id: string;
                next_step: string;
                /** @enum {string} */
                outcome: "eligible" | "archived" | "already_removed" | "present" | "referenced" | "repository_identity_unproven" | "uncertain" | "failed";
                released_occupancy_ids?: string[];
            }[];
            summary: {
                /** Format: uint */
                already_removed: number;
                /** Format: uint */
                archived: number;
                /** Format: uint */
                eligible: number;
                /** Format: uint */
                failed: number;
                /** Format: uint */
                present: number;
                /** Format: uint */
                referenced: number;
                /**
                 * Format: uint
                 * @default 0
                 */
                repository_identity_unproven: number;
                /** Format: uint */
                uncertain: number;
            };
            workspace_id: string;
        };
        /**
         * WorkspaceReconcileRequest
         * @description One workspace, with a read-only default. The wire request deliberately has
         *      no field for a previous preview or a caller-selected list of roots.
         */
        WorkspaceReconcileRequest: {
            /** @default false */
            apply: boolean;
        };
        /** WorkspaceRepairResponse */
        WorkspaceRepairResponse: {
            /** Format: uint32 */
            changed_rows: number;
            expected_workspace_id: string;
            old_workspace_id?: string | null;
            operator_hint?: string | null;
            reason?: string | null;
            /** @enum {string} */
            status: "repaired" | "unchanged" | "blocked";
        };
        /** WorkspaceStateResult */
        WorkspaceStateResult: {
            active?: {
                /** @enum {string} */
                access_mode: "shared_read" | "exclusive_write";
                cwd: string;
                execution_root: string;
                execution_root_id: string;
                occupancy_id?: string | null;
                /** @enum {string} */
                projection_kind: "canonical_root" | "git_worktree_root";
                projection_metadata?: ({
                    original_branch: string;
                    original_cwd: string;
                    worktree_branch: string;
                    worktree_path: string;
                } | {
                    worktree_root: string;
                }) | null;
                workspace_anchor: string;
                workspace_id: string;
            } | null;
            agent_id: string;
            attached_workspace_ids: string[];
            execution_roots: {
                /** Format: date-time */
                created_at: string;
                execution_root_id: string;
                filesystem_path: string;
                /** Format: date-time */
                removed_at?: string | null;
                /** @enum {string} */
                root_kind: "canonical_root" | "git_worktree_root";
                workspace_id: string;
                worktree?: {
                    authorized_agent_ids?: string[];
                    branch?: string | null;
                    branch_ref?: string | null;
                    /** @default false */
                    detached: boolean;
                    /**
                     * @description Identity collected when registering both the checkout and its Git
                     *      administrative state. A Git path or branch can be reused by a new checkout.
                     */
                    generation?: {
                        /** Format: date-time */
                        checkout_birth: string;
                        /** Format: date-time */
                        repository_birth: string;
                        token: string;
                    } | null;
                    git_common_dir?: string | null;
                    git_dir?: string | null;
                    head_commit?: string | null;
                    last_cleanup?: {
                        changed_files?: string[];
                        error?: string | null;
                        /** Format: date-time */
                        inspected_at: string;
                        status: string;
                    } | null;
                    /** @enum {string} */
                    provenance: "runtime_created" | "discovered";
                    registered_by_agent_id?: string | null;
                    /**
                     * Format: uint64
                     * @description Creating agent's identity generation captured at registration. Reclaim
                     *      retains it with the registration provenance while validating the current
                     *      Git identity and authorized owner before removal.
                     */
                    registered_by_incarnation?: number | null;
                    /**
                     * @description A generation token for historical cleanup, or a non-replayable
                     *      `explicit:` operation ID (never proof of the original checkout).
                     */
                    removal_intent?: string | null;
                    requested_base_ref?: string | null;
                    resolved_base_commit?: string | null;
                } | null;
            }[];
            occupancies: {
                /** @enum {string} */
                access_mode: "shared_read" | "exclusive_write";
                /** Format: date-time */
                acquired_at: string;
                execution_root_id: string;
                holder_agent_id: string;
                occupancy_id: string;
                /** Format: date-time */
                released_at?: string | null;
                workspace_id: string;
            }[];
            summary_text?: string | null;
            workspaces: {
                /** Format: date-time */
                created_at: string;
                owner_agent_id?: string | null;
                repo_name?: string | null;
                /** Format: date-time */
                updated_at: string;
                workspace_alias?: string | null;
                workspace_anchor: string;
                workspace_id: string;
                workspace_kind?: string | null;
            }[];
        };
    };
    responses: never;
    parameters: never;
    requestBodies: never;
    headers: never;
    pathItems: never;
}
export type $defs = Record<string, never>;
export interface operations {
    root: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    briefReadStates: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["BriefReadStates"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    listAgents: {
        parameters: {
            query?: {
                /** @description Exact direct parent agent id; filters only the lightweight public roster. */
                parent?: string;
            };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["AgentListResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    agentsSnapshot: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["AgentRosterSnapshot"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    getAgent: {
        parameters: {
            query?: {
                /** @description Response detail level. compact is the default and returns the lightweight projection. full is deprecated (#5336): it returns the complete AgentSummary read model during the deprecation window and will be removed in a future breaking release; prefer compact plus dedicated detail queries (model, state, tasks, work-items, timers, briefs, transcript, queue dispositions). */
                detail?: "compact" | "full";
            };
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    agentAvatar: {
        parameters: {
            query?: {
                /** @description Omission permanently selects this exact version, not latest. Unknown or repeated parameters return 400. */
                version?: "light-mech-1-vivid-2";
                /** @description Explicit artwork only; the server does not read runtime status. */
                expression?: "neutral" | "focused" | "questioning" | "waiting" | "sleeping";
                format?: "png" | "svg";
                /** @description PNG pixel dimensions. SVG uses viewBox 0 0 100 100 and rejects size. */
                size?: 32 | 64 | 128 | 256 | 512;
            };
            header?: {
                /** @description Compare the actual image byte ETag, after authenticating and checking the target. */
                "If-None-Match"?: string;
            };
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Built-in SVG or PNG, at most 2 MiB. No user strings or external resources. */
            200: {
                headers: {
                    "Cache-Control"?: "private, no-cache";
                    /** @description Strong SHA-256 ETag of actual bytes. */
                    ETag?: string;
                    "X-Content-Type-Options"?: "nosniff";
                    [name: string]: unknown;
                };
                content: {
                    "image/png": string;
                    "image/svg+xml": string;
                };
            };
            /** @description Not modified. No response body; authorization and target access were rechecked. */
            304: {
                headers: {
                    "Cache-Control"?: "private, no-cache";
                    ETag?: string;
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description Unknown, repeated, or invalid semantic parameter, or invalid Agent ID. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Bounded image generation capacity exhausted. Retry later. */
            503: {
                headers: {
                    "Retry-After"?: "1";
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Existing session and Agent access errors; never image content. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    markBriefRead: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["MarkBriefReadRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["MarkBriefReadResult"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    briefReadState: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["BriefReadState"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    agentBriefs: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    agentBrief: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
                /** @description Brief id. */
                brief_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["BriefRecord"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    agentBriefsBatchGet: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["BatchGetBriefsRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["BatchGetBriefsResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    agentConversation: {
        parameters: {
            query?: {
                /** @description Bounded page size. */
                limit?: number;
                /** @description Opaque pagination cursor returned by the preceding page. */
                before?: string;
                /** @description Opaque forward history cursor. Mutually exclusive with before; not a stream checkpoint. */
                after?: string;
            };
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ConversationSummaryResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    agentConversationLocate: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ConversationLocateRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ConversationLocateResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    agentConversationStream: {
        parameters: {
            query?: {
                /** @description Opaque conversation checkpoint. Last-Event-ID takes precedence when both are supplied. */
                after?: string;
                /** @description Maximum canonical ledger events recovered in one batch. */
                limit?: number;
                /** @description Maximum active-turn activity items recovered across one batch. */
                activity_limit?: number;
            };
            header?: {
                /** @description Opaque conversation checkpoint from the last fully consumed checkpoint event. */
                "Last-Event-ID"?: string;
            };
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Server-Sent Events stream. Each data frame contains a StreamEventEnvelope JSON object. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "text/event-stream": string;
                };
            };
            /** @description Client error before stream establishment. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    enqueueAgent: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["EnqueueRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    agentEvents: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["EventsPageResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    agentEventsStream: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Server-Sent Events stream. Each data frame contains a StreamEventEnvelope JSON object. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "text/event-stream": string;
                };
            };
            /** @description Client error before stream establishment. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    agentMessage: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
                /** @description Message id. */
                message_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    agentMessageWithdraw: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
                /** @description Message id. */
                message_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["InputWithdrawal"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    agentMessagesBatchGet: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["BatchGetMessagesRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["BatchGetMessagesResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    agentModel: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    agentProjectionSnapshot: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["AgentProjectionSnapshot"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    agentSkills: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    agentSkillDetail: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
                /** @description Root-qualified skill id. */
                skill_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    agentState: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["AgentStateSnapshotDto"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    agentStatus: {
        parameters: {
            query?: {
                /** @description Response detail level. compact is the default and returns the lightweight projection. full is deprecated (#5336): it returns the complete AgentSummary read model during the deprecation window and will be removed in a future breaking release; prefer compact plus dedicated detail queries (model, state, tasks, work-items, timers, briefs, transcript, queue dispositions). */
                detail?: "compact" | "full";
            };
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    listSubagents: {
        parameters: {
            query?: {
                filter?: "folded" | "active" | "all";
                limit?: number;
                /** @description Opaque next_cursor from a page for the same supervisor and filter. */
                cursor?: string;
            };
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["SubagentListPage"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    agentTasks: {
        parameters: {
            query?: {
                /** @description Select active tasks or terminal history. */
                status?: "active" | "terminal";
                /** @description Active tasks default to 50; terminal tasks default to and are capped at 20. */
                limit?: number;
            };
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["TaskListResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    agentTaskStatus: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
                /** @description Task id. */
                task_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["TaskStatusSnapshot"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    agentTaskOutput: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
                /** @description Task id. */
                task_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["TaskOutputResult"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    agentTimers: {
        parameters: {
            query?: {
                /** @description Select all records, nonterminal active records, or terminal history before limiting. */
                status?: "all" | "active" | "terminal";
                /** @description Maximum number of selected records; defaults to 50. */
                limit?: number;
            };
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    agentTimer: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
                /** @description Timer id. */
                timer_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    agentToolExecution: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
                /** @description Tool execution id. */
                tool_execution_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ToolExecutionRecord"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    agentToolExecutionArtifact: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
                /** @description Tool execution id. */
                tool_execution_id: string;
                /** @description Zero-based artifact index within the tool execution result. */
                artifact_index: number;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ToolExecutionArtifactContent"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    agentTranscript: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    agentTranscriptEntry: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    agentTranscriptBatchGet: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["BatchGetTranscriptEntriesRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["BatchGetTranscriptEntriesResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    agentConversationActivities: {
        parameters: {
            query?: {
                /** @description Bounded page size. */
                limit?: number;
                /** @description Opaque pagination cursor returned by the preceding page. */
                before?: string;
            };
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
                /** @description Native turn id. */
                turn_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ConversationActivityResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    agentTurnContentDelete: {
        parameters: {
            query?: {
                /** @description Optional turn summary revision captured at confirmation time. Deletion re-validates it and fails closed on drift, so content added after confirmation is never deleted silently. */
                expected_revision?: number;
            };
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
                /** @description Native turn id. */
                turn_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["TurnContentDeletion"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    agentTurnDeletionPreview: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
                /** @description Native turn id. */
                turn_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["TurnContentDeletionPreview"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    agentWorkItems: {
        parameters: {
            query?: {
                /** @description Select all records, nonterminal active records, or terminal history before limiting. */
                status?: "all" | "active" | "terminal";
                /** @description Maximum number of selected records; defaults to 50. */
                limit?: number;
            };
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    agentWorkItem: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
                /** @description Work item id. */
                work_item_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    agentWorktreeSummary: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    startCodexDeviceLogin: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    authMethod: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    pairingIssue: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["PairingIssueResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    pairingRedeem: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["PairingRedeemRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["SessionResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    pairingRedeemNative: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["PairingRedeemRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["NativeSessionResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    sessionExchange: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["SessionExchangeRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["SessionResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    sessionExchangeNative: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["SessionExchangeRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["NativeSessionResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    sessionMe: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["CurrentUserResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    startOAuthDeviceLogin: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Provider id taken verbatim from `GET /api/models/providers`. */
                provider: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    defaultBriefs: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    callbackWake: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Opaque callback capability token. This is a secret and must not be exposed in examples. */
                callback_token: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["CallbackBody"];
            };
        };
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    createContentReport: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["CreateContentReportRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["CreateContentReportResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    listAgentDeletions: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["AgentDeletionListResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    listDeletionResources: {
        parameters: {
            query?: {
                deletion_id?: string;
                incarnation?: number;
            };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["DeletionResources"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    retryDeletionResource: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["RetryDeletionResource"];
            };
        };
        responses: {
            /** @description Retry accepted; inspect the original deletion for the outcome. */
            202: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": {
                        accepted: boolean;
                    };
                };
            };
            /** @description Stale version or ineligible resource. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    getAgentDeletionRecord: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["AgentDeletionRecordResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    agentTree: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["AgentTreeProjection"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    deleteAgent: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["DeleteAgentRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["AgentDeletionResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    listAcpInteractions: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    resolveAcpInteraction: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    setAgentAcpModel: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["SetAgentAcpModelRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    refreshAgentAcpModels: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    preflightAgentCleanup: {
        parameters: {
            query: {
                /** @description Exact target identity incarnation to check against durable runtime state. */
                expected_incarnation: number;
            };
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["AgentCleanupPreflightResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    listAgentConnectors: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["McpInstallationListResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    ensureAgentConnectorBinding: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
                /** @description Connector ID. */
                connector_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ConnectorBindingUpsertRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ConnectorBindingWriteResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    removeAgentConnectorBinding: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
                /** @description Connector ID. */
                connector_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ConnectorBindingRemoveRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ConnectorBindingRemoveResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    syncAgentConnector: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
                /** @description Connector ID. */
                connector_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ConnectorSyncResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    listAgentConnectorTools: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
                /** @description Connector ID. */
                connector_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["McpToolListResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    callAgentConnectorTool: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
                /** @description Connector ID. */
                connector_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["McpToolCallRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["McpToolCallResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    controlAgent: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ControlRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    agentConversationShadowDiagnostics: {
        parameters: {
            query?: {
                /** @description Maximum recent canonical turns compared. The server applies the bounded maximum. */
                turn_limit?: number;
            };
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ConversationShadowDiagnostics"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    createAgent: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["CreateAgentRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    abortCurrentRun: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["AbortCurrentRunRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    debugPrompt: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["DebugPromptRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    agentDeleteStatus: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["AgentDeletionStatusResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    resolveAgentDeletion: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ResolveAgentDeletionRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["AgentDeletionResolveResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    agentDetail: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["AgentDetail"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    controlEnqueueAgent: {
        parameters: {
            query?: never;
            header?: {
                /** @description Optional ambient caller declaration for audit provenance. Declared caller context never grants or restricts peer access; malformed declarations fail closed. */
                "x-holon-caller-agent-id"?: string;
            };
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ControlAgentEnqueueRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["EnqueueResult"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    listExternalTriggers: {
        parameters: {
            query?: {
                limit?: number;
                cursor?: string;
                fingerprint?: string;
            };
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ExternalTriggerListResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    ensureExternalTrigger: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    "Cache-Control": "no-store";
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ExternalTriggerEnsureResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    revokeExternalTrigger: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: {
            content: {
                "application/json": components["schemas"]["ExternalTriggerRevokeRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ExternalTriggerRevokeResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    revealExternalTrigger: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    ackInboxEntries: {
        parameters: {
            query?: never;
            header?: {
                /** @description Optional ambient caller declaration. A declared caller may only access its own inbox; control authentication is still required. */
                "x-holon-caller-agent-id"?: string;
            };
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["InboxAckRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["InboxAckResponse"];
                };
            };
            /** @description position_beyond_head (includes head_position), or gap_detected (includes retained_floor_position) if read_next starts below the retained floor. No entries are acknowledged on conflict. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    getInboxContext: {
        parameters: {
            query: {
                /** @description Exact delivery position of the anchor in the target inbox. */
                position: number;
                /** @description Maximum number of matching entries preceding the anchor. */
                before?: number;
                /** @description Maximum number of matching entries following the anchor. */
                after?: number;
            };
            header?: {
                /** @description Optional ambient caller declaration. A declared caller may only access its own inbox; control authentication is still required. */
                "x-holon-caller-agent-id"?: string;
            };
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    "Cache-Control": "no-store";
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["InboxContextWindow"];
                };
            };
            /** @description No retained entry at this position in the authorized inbox. */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    listInboxEntries: {
        parameters: {
            query?: {
                after_position?: number;
                binding_id?: string;
                group_key?: string;
                group_by_key?: boolean;
                include_acked?: boolean;
                limit?: number;
            };
            header?: {
                /** @description Optional ambient caller declaration. A declared caller may only access its own inbox; control authentication is still required. */
                "x-holon-caller-agent-id"?: string;
            };
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["InboxReadPage"];
                };
            };
            /** @description gap_detected (includes retained_floor_position): the cursor is below the retained floor. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    getInboxEntry: {
        parameters: {
            query?: never;
            header?: {
                /** @description Optional ambient caller declaration. A declared caller may only access its own inbox; control authentication is still required. */
                "x-holon-caller-agent-id"?: string;
            };
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    "Cache-Control": "no-store";
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["InboxEntryDetail"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    lookupInboxBusinessKey: {
        parameters: {
            query?: {
                entity_key?: string;
                operation_key?: string;
                /** @description Exclusive position. Defaults to the current retained floor. */
                after_position?: number;
                limit?: number;
            };
            header?: {
                /** @description Optional ambient caller declaration. A declared caller may only access its own inbox; control authentication is still required. */
                "x-holon-caller-agent-id"?: string;
            };
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["InboxBusinessKeyPage"];
                };
            };
            /** @description gap_detected (includes retained_floor_position): the cursor is below the retained floor. */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    getInboxStatus: {
        parameters: {
            query?: never;
            header?: {
                /** @description Optional ambient caller declaration. A declared caller may only access its own inbox; control authentication is still required. */
                "x-holon-caller-agent-id"?: string;
            };
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["InboxAgentStatus"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    listInboxSubscriptions: {
        parameters: {
            query?: {
                /** @description Use diagnosis for read-only health evidence and recovery guidance without subscription arguments, checkpoint tokens, or worker error messages. Omit for the original subscription representation. */
                view?: "diagnosis";
            };
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["InboxMcpSubscriptionListResponse"] | components["schemas"]["InboxMcpSubscriptionDiagnosticListResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    addInboxSubscription: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["McpSubscriptionAddRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["InboxMcpSubscriptionAddResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    getInboxSubscriptionStatus: {
        parameters: {
            query?: {
                /** @description Use diagnosis for read-only health evidence and recovery guidance without subscription arguments, checkpoint tokens, or worker error messages. Omit for the original subscription representation. */
                view?: "diagnosis";
            };
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
                /** @description Inbox subscription binding id. */
                binding_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["InboxMcpSubscriptionStatusResponse"] | components["schemas"]["InboxMcpSubscriptionDiagnosticStatusResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    removeInboxSubscription: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
                /** @description Inbox subscription binding id. */
                binding_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["InboxMcpSubscriptionRemoveResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    listInboxWebhooks: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["InboxWebhookListResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    ensureInboxWebhook: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["InboxWebhookEnsureRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["InboxWebhookEnsureResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    revokeInboxWebhook: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["InboxWebhookRevokeRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["InboxWebhookRevokeResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    rotateInboxWebhook: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["InboxWebhookRotateRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["InboxWebhookEnsureResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    controlInvokeAgent: {
        parameters: {
            query?: never;
            header?: {
                /** @description Optional ambient caller declaration for audit provenance. Declared caller context never grants or restricts peer access; malformed declarations fail closed. */
                "x-holon-caller-agent-id"?: string;
            };
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ControlAgentInvokeRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["AgentInvocationReceipt"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    setAgentModel: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["SetAgentModelRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    clearAgentModel: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ClearAgentModelRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    renameAgent: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["RenameAgentRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["AgentDetail"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    createOperatorTransportBinding: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["OperatorTransportBindingRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    operatorIngress: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["OperatorIngressRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    promoteAgent: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["PromoteAgentRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["PromoteAgentResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    controlPrompt: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ControlPromptRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["EnqueueResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    retryConstructorQuarantine: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    acknowledgeQueueDeadLetter: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
                /** @description Message id. */
                message_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["AckDeadLetterRequest"];
            };
        };
        responses: {
            /** @description Acknowledged; an identical retry is also successful. */
            204: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description Client error; a missing dead letter or stale incarnation returns 404. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    queueDispositions: {
        parameters: {
            query?: {
                disposition?: "degraded" | "dead_lettered";
                include_acknowledged?: boolean;
                /** @description Use next_cursor from the previous page. */
                cursor?: string;
                /** @description Page size is clamped to 1–200. */
                limit?: number;
            };
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["QueueDispositionsPage"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    repairAgent: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["AgentDetail"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    resetCallback: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    inspectSchedulerRepair: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["SchedulerRepairInspection"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    applySchedulerRepair: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["SchedulerRepairRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["SchedulerRepairResult"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    controlSendAgentMessage: {
        parameters: {
            query?: never;
            header?: {
                /** @description Optional ambient caller declaration for audit provenance. Declared caller context never grants or restricts peer access; malformed declarations fail closed. */
                "x-holon-caller-agent-id"?: string;
            };
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ControlAgentSendMessageRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["AgentMessageDeliveryReceipt"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    disableSkill: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["DisableSkillRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    enableSkill: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["EnableSkillRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    installSkill: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["InstallSkillRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    uninstallSkill: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["UninstallSkillRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    createCommandTask: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["CreateCommandTaskRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    taskInput: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
                /** @description Task id. */
                task_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["TaskInputRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["TaskInputResult"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    taskStop: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
                /** @description Task id. */
                task_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["TaskStopRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["TaskStopResult"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    createTimer: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["CreateTimerRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["TimerRecord"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    editTimerContent: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
                /** @description Timer id. */
                timer_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["TimerContentPatch"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["TimerRecord"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    cancelTimer: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
                /** @description Timer id. */
                timer_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["CancelTimerRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["TimerRecord"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    pauseTimer: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
                /** @description Timer id. */
                timer_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["CancelTimerRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["TimerRecord"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    resumeTimer: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
                /** @description Timer id. */
                timer_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["CancelTimerRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["TimerRecord"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    getAgentTimezone: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    setAgentTimezone: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["SetAgentTimezoneRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    clearAgentTimezone: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ClearAgentTimezoneRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    controlWake: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ControlWakeRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    createWorkItem: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["CreateWorkItemRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["WorkItemRecord"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    updateWorkItem: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
                /** @description Work item id. */
                work_item_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["UpdateWorkItemRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["WorkItemRecord"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    completeWorkItem: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
                /** @description Work item id. */
                work_item_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["CompleteWorkItemRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["WorkItemRecord"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    pickWorkItem: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
                /** @description Work item id. */
                work_item_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["PickWorkItemRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["PickWorkItemResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    attachWorkspace: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["AttachWorkspaceRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    detachWorkspace: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["DetachWorkspaceRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    exitWorkspace: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ExitWorkspaceRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    workspaceState: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["WorkspaceStateResult"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    switchWorkspace: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["SwitchWorkspaceRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["SwitchWorkspaceResult"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    createWorktree: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["CreateWorktreeRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["CreateWorktreeResult"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    removeWorktree: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Agent id. */
                agent_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["RemoveWorktreeRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["RemoveWorktreeResult"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    listConnectorPackages: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ConnectorPackageListResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    listConnectorCatalog: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ConnectorCatalogListResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    importConnectorPackage: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ConnectorPackageImportRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ConnectorPackageImportResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    installConnectorPackage: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ConnectorPackageInstallRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ConnectorPackageInstallResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    uninstallConnectorPackage: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ConnectorPackageUninstallResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    exportConnectorPackage: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ConnectorPackageExportResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    listConnectors: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ConnectorDefinitionListResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    syncConnectors: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ConnectorSyncRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ConnectorSyncResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    getConnector: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Connector ID. */
                connector_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ConnectorDefinitionShowResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    ensureConnector: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Connector ID. */
                connector_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ConnectorInstanceConfigFile"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ConnectorDefinitionWriteResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    deleteConnector: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Connector ID. */
                connector_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ConnectorDefinitionRemoveResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    setConnectorEnabled: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Connector ID. */
                connector_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ConnectorEnabledRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ConnectorDefinitionWriteResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    setConnectorLaunchApproval: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Connector ID. */
                connector_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ConnectorLaunchApprovalRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ConnectorDefinitionWriteResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    rollbackConnectorPackage: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Connector ID. */
                connector_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ConnectorPackageSwitchRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ConnectorPackageSwitchResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    listConnectorSessions: {
        parameters: {
            query?: {
                /** @description Optional explicit agent ID filter for per-agent pooled sessions. Omitting agent_id returns all active sessions for the target connector. */
                agent_id?: string;
            };
            header?: never;
            path: {
                /** @description Connector ID. */
                connector_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["McpConnectorSessionListResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    killConnectorSession: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Connector ID. */
                connector_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["McpConnectorSessionKillRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["McpConnectorSessionKillResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    restartConnectorSessions: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Connector ID. */
                connector_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["McpConnectorSessionRestartResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    upgradeConnectorPackage: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Connector ID. */
                connector_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ConnectorPackageSwitchRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ConnectorPackageSwitchResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    tailscaleServeStatus: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["TailscaleServeStatus"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    disableTailscaleServe: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["TailscaleServeStatus"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    enableTailscaleServe: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["TailscaleServeStatus"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    runtimeConfig: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["RuntimeConfigReadResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    runtimeConfigUpdate: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["RuntimeConfigUpdateRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["RuntimeConfigUpdateResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    migrateModelConfigRoutes: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ModelConfigMigrationRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ModelConfigMigrationReport"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    runtimeCredentials: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    setRuntimeCredential: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["SetCredentialRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    deleteRuntimeCredential: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    runtimeDecisionLocalOnnxPreset: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    runtimeDecisionLocalOnnxPresetDownload: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    runtimeDecisionLocalOnnxPresetCancel: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    testDecision: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["RuntimeDecisionTestRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["RuntimeDecisionTestResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    runtimeMetrics: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description OpenMetrics 1.0 text exposition. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/openmetrics-text; version=1.0.0; charset=utf-8": string;
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    runtimePerformance: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["PerformanceDiagnosticsSnapshot"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    runtimeReadiness: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    runtimeShutdown: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    runtimeStatus: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    runtimeTraces: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["RecentTraceSummaryList"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    runtimeTraceSearch: {
        parameters: {
            query: {
                /** @description Case-insensitive trace or span attribute search text. */
                query: string;
            };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["RecentTraceSummaryList"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    runtimeTrace: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Trace id. */
                trace_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["RecentTrace"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    installTemplate: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["InstallTemplateRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    removeTemplate: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["RemoveTemplateRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    listWorkspaces: {
        parameters: {
            query?: {
                /** @description Exact agent ID whose bindings to list. Cannot be combined with all=true. */
                agent?: string;
                /** @description Set to true to list the entire registry, including unbound workspaces, without an active workspace. Requires operator access and cannot be combined with agent. */
                all?: boolean;
            };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["WorkspaceListResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    repairWorkspace: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["RepairWorkspaceRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["WorkspaceRepairResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    reconcileWorkspaceRoots: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Workspace id. */
                workspace_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["WorkspaceReconcileRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["WorkspaceReconcileReport"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    desktopCapabilities: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["DesktopCapabilities"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    desktopReveal: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["RevealFileRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    enqueueDefault: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["EnqueueRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    eventsStream: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Server-Sent Events stream. Each data frame contains a StreamEventEnvelope JSON object. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "text/event-stream": string;
                };
            };
            /** @description Client error before stream establishment. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    resolveFileReferences: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ResolveFileReferencesRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ResolveFileReferencesResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    handshake: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["HandshakeResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    inboxWebhookIngress: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["CallbackBody"];
            };
        };
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    createJob: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["CreateJobRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JobResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    jobStatus: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JobResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    runtimeMemoryGet: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["MemoryGetRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["MemoryGetResult"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    models: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    modelProviders: {
        parameters: {
            query?: {
                /** @description Restrict to entries with a model that is call-selectable for this media operation. Ignored when `include_unavailable=true`. */
                operation?: "view_image" | "generate_image";
                /** @description Diagnostic view. When true, both the availability and `operation` filters are skipped so every resolved entry is returned. */
                include_unavailable?: boolean;
            };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    providerModels: {
        parameters: {
            query?: {
                /** @description Restrict to entries with a model that is call-selectable for this media operation. Ignored when `include_unavailable=true`. */
                operation?: "view_image" | "generate_image";
                /** @description Diagnostic view. When true, both the availability and `operation` filters are skipped so every resolved entry is returned. */
                include_unavailable?: boolean;
                /** @description Maximum models returned in one page. Values outside the range are clamped. */
                limit?: number;
                /** @description Opaque `model_ref` cursor returned by the preceding page. Pages concatenate back into the full filtered sequence; an unknown cursor returns `invalid_cursor` instead of restarting. */
                cursor?: string;
            };
            header?: never;
            path: {
                /** @description Provider id taken verbatim from `GET /api/models/providers`. */
                provider: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    refreshModels: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    pendingNotifications: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["InboxNotificationList"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    recentNotifications: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["InboxNotificationList"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    runtimeSearch: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["SearchRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["SearchResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    skillsCatalog: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    addSkillToCatalog: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["AddSkillRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    checkSkillCatalog: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["CheckSkillRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    reconcileSkillCatalog: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ReconcileSkillRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    refreshSkillCatalog: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["RefreshCatalogRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    removeSkillFromCatalog: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["RemoveSkillRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    updateSkillCatalog: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["UpdateSkillRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JobResponse"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    skillDetail: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Root-qualified skill id. */
                skill_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    defaultState: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response using a stable DTO schema. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["AgentStateSnapshotDto"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    defaultStatus: {
        parameters: {
            query?: {
                /** @description Response detail level. compact is the default and returns the lightweight projection. full is deprecated (#5336): it returns the complete AgentSummary read model during the deprecation window and will be removed in a future breaking release; prefer compact plus dedicated detail queries (model, state, tasks, work-items, timers, briefs, transcript, queue dispositions). */
                detail?: "compact" | "full";
            };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    templatesCatalog: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    checkTemplate: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["CheckTemplateRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    templateDetail: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    syncTemplateRemoteSources: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["SyncTemplateRemoteSourcesRequest"];
            };
        };
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    defaultTranscript: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    workspaceFilesRoot: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Workspace id. */
                workspace_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    workspaceFiles: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Workspace id. */
                workspace_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
    defaultWorktreeSummary: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Successful JSON response. Baseline schema is intentionally loose until per-route response DTO contracts are stabilized. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["JsonValue"];
                };
            };
            /** @description Client error JSON response. */
            "4XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
            /** @description Server error JSON response. */
            "5XX": {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ErrorResponse"];
                };
            };
        };
    };
}
