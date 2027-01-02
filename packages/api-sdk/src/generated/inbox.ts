// Generated from docs/website/reference/openapi.json by web-gui/openapi-tools.
// Do not edit by hand. Run `make transport-types` from the repository root.
export interface paths {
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
    "/api/control/agents/{agent_id}/inbox/entries": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Read inbox entries
         * @description Reads a bounded page with optional payload previews without acknowledging entries. Grouping applies within the page only.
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
}
export type webhooks = Record<string, never>;
export interface components {
    schemas: {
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
        /** InboxAckRequest */
        InboxAckRequest: {
            entry_ids: string[];
        } | {
            read_next?: {
                /**
                 * Format: uint64
                 * @description Exclusive cursor. Defaults to retained_floor_position when omitted on GET, or through_position when omitted in read_next; an explicit cursor below retained_floor_position returns 409 gap_detected.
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
                /** @default false */
                include_payload: boolean;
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
                /**
                 * Format: uint
                 * @default 0
                 */
                acked_count: number;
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
                    latest_payload?: {
                        content_type: string;
                        payload_json?: unknown;
                        payload_sha256: string;
                        /** Format: uint64 */
                        payload_size: number;
                        payload_text?: string | null;
                        truncated: boolean;
                    } | null;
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
            /** Format: uint */
            acked_count: number;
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
        /** ReadPage */
        InboxReadPage: {
            /**
             * Format: uint
             * @default 0
             */
            acked_count: number;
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
                latest_payload?: {
                    content_type: string;
                    payload_json?: unknown;
                    payload_sha256: string;
                    /** Format: uint64 */
                    payload_size: number;
                    payload_text?: string | null;
                    truncated: boolean;
                } | null;
            }[];
            has_more: boolean;
            /** Format: uint64 */
            last_position?: number | null;
            /** Format: uint64 */
            next_after_position: number;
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
    };
    responses: never;
    parameters: never;
    requestBodies: never;
    headers: never;
    pathItems: never;
}
export type $defs = Record<string, never>;
export interface operations {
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
    listInboxEntries: {
        parameters: {
            query?: {
                /** @description Exclusive cursor. Defaults to the current retained floor; an explicit value below the floor returns 409 gap_detected. */
                after_position?: number;
                binding_id?: string;
                group_key?: string;
                group_by_key?: boolean;
                include_acked?: boolean;
                /** @description Include latest_payload previews of up to 16 KiB each. */
                include_payload?: boolean;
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
                    "Cache-Control": "no-store";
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
}
