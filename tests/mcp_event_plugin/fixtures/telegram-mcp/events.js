"use strict";
Object.defineProperty(exports, "__esModule", { value: true });
exports.EVENT_DESCRIPTOR = exports.DEFAULT_CONFLICT_RETRY_AFTER_MS = exports.PRINCIPAL_KIND = exports.CONTRACT_VERSION = exports.STREAM_ID = exports.EVENT_NAME = void 0;
exports.isPositiveId = isPositiveId;
exports.isChatId = isChatId;
exports.nonNegative = nonNegative;
exports.parseInstallationAllowedUpdates = parseInstallationAllowedUpdates;
exports.computeIntakeScopeDigest = computeIntakeScopeDigest;
exports.computeStreamCursorScope = computeStreamCursorScope;
exports.encodeStreamCursor = encodeStreamCursor;
exports.resolveEvent = resolveEvent;
exports.collectEvents = collectEvents;
exports.pollEvents = pollEvents;
const node_crypto_1 = require("node:crypto");
const bot_api_1 = require("./bot_api");
const errors_1 = require("./errors");
exports.EVENT_NAME = "telegram.bot.updates";
exports.STREAM_ID = "updates";
exports.CONTRACT_VERSION = 1;
exports.PRINCIPAL_KIND = "telegram_bot";
exports.DEFAULT_CONFLICT_RETRY_AFTER_MS = 2_000;
const CURSOR_VERSION = 2;
const RETENTION_MS = 24 * 60 * 60 * 1000;
const DEFAULT_POLL_INTERVAL_MS = 2_000;
const MAX_CHAT_IDS = 128;
const MAX_ROUTING_VALUE_BYTES = 256;
const UPDATE_TYPE_RE = /^[a-z][a-z0-9_]*$/;
const RESOLVE_PARAM_KEYS = new Set(["schemaVersion", "name", "arguments", "installationScope", "_meta"]);
const COLLECT_PARAM_KEYS = new Set(["schemaVersion", "streamId", "intakeArguments", "cursor", "maxEvents", "maxAgeMs", "_meta"]);
const INSTALLATION_SCOPE_KEYS = new Set(["allowedUpdates"]);
const INTAKE_ARGUMENT_KEYS = new Set(["allowedUpdates"]);
exports.EVENT_DESCRIPTOR = {
    name: exports.EVENT_NAME,
    description: "Exclusive single-consumer Telegram bot updates stream with offset recovery. " +
        "Resolves verified bot identity without consuming updates, collects one bot-wide " +
        "unconfirmed queue per verified bot, and routes matched events downstream by predicate.",
    inputSchema: {
        type: "object",
        additionalProperties: false,
        properties: {
            allowedUpdates: { type: "array", items: { type: "string", minLength: 1 } },
            chatId: { anyOf: [{ type: "string", minLength: 1 }, { type: "integer" }] },
            chatIds: {
                type: "array",
                minItems: 1,
                maxItems: MAX_CHAT_IDS,
                items: { anyOf: [{ type: "string", minLength: 1 }, { type: "integer" }] },
            },
            botUsername: { type: "string", pattern: "^@?[A-Za-z0-9_]+$" },
            pollIntervalSecs: { type: "integer", minimum: 1, maximum: 60, default: 10 },
        },
    },
    payloadSchema: {
        type: "object",
        required: ["updateId", "updateType", "update"],
        properties: {
            updateId: { type: "integer" },
            updateType: { type: "string" },
            chatId: { type: "string" },
            chatType: { type: "string" },
            messageId: { type: "integer" },
            messageThreadId: { type: "integer" },
            update: { type: "object" },
        },
    },
    delivery: ["poll"],
    _meta: {
        "io.holon.consumption": {
            schemaVersion: exports.CONTRACT_VERSION,
            mode: "exclusive_single_consumer",
            recovery: "offset",
        },
    },
};
function isPositiveId(value) {
    return typeof value === "number" && Number.isSafeInteger(value) && value > 0;
}
function isChatId(value) {
    return (typeof value === "string" && value.trim().length > 0) || Number.isSafeInteger(value);
}
function nonNegative(value, field) {
    if (value === undefined)
        return undefined;
    if (typeof value !== "number" || !Number.isSafeInteger(value) || value < 0) {
        throw new errors_1.InvalidParams(`${field} must be a non-negative integer.`);
    }
    return value;
}
function assertContractVersion(value) {
    if (typeof value !== "number" || value !== exports.CONTRACT_VERSION) {
        throw new errors_1.StructuredRpcError(-32602, "Unsupported exclusive event contract version.", "UNSUPPORTED_CONTRACT_VERSION", "protocol", false);
    }
}
function normalizeChatIdValue(value, scope) {
    if (typeof value === "number" && Number.isSafeInteger(value)) {
        return String(value);
    }
    if (typeof value === "string") {
        if (value.length === 0 ||
            value !== value.trim() ||
            Buffer.byteLength(value, "utf8") > MAX_ROUTING_VALUE_BYTES) {
            throw new errors_1.StructuredRpcError(-32602, "Invalid chatId.", "INVALID_ARGUMENTS", scope, false);
        }
        return value;
    }
    throw new errors_1.StructuredRpcError(-32602, "Invalid chatId.", "INVALID_ARGUMENTS", scope, false);
}
function parseAllowedUpdatesList(value, scope, fieldName = "allowedUpdates") {
    if (value === undefined)
        return [];
    if (!Array.isArray(value) ||
        value.length > MAX_CHAT_IDS ||
        !value.every((kind) => typeof kind === "string" &&
            kind.length > 0 &&
            Buffer.byteLength(kind, "utf8") <= 128 &&
            UPDATE_TYPE_RE.test(kind))) {
        throw new errors_1.StructuredRpcError(-32602, `${fieldName} must contain valid Telegram update types.`, "INVALID_ARGUMENTS", scope, false);
    }
    return [...new Set(value)].sort();
}
function parseInstallationAllowedUpdates(installationScope, env) {
    if (installationScope !== undefined) {
        for (const key of Object.keys(installationScope)) {
            if (!INSTALLATION_SCOPE_KEYS.has(key)) {
                throw new errors_1.StructuredRpcError(-32602, "Unsupported installationScope parameter.", "INVALID_ARGUMENTS", "host", false);
            }
        }
        if (installationScope.allowedUpdates !== undefined) {
            return parseAllowedUpdatesList(installationScope.allowedUpdates, "host", "installationScope.allowedUpdates");
        }
    }
    return parseEnvAllowedUpdates(env);
}
function parseEnvAllowedUpdates(env) {
    const raw = env.TELEGRAM_ALLOWED_UPDATES?.trim();
    if (!raw)
        return [];
    if (raw.startsWith("[")) {
        let parsed;
        try {
            parsed = JSON.parse(raw);
        }
        catch {
            throw new errors_1.StructuredRpcError(-32602, "TELEGRAM_ALLOWED_UPDATES is invalid.", "INVALID_ARGUMENTS", "host", false);
        }
        return parseAllowedUpdatesList(parsed, "host", "TELEGRAM_ALLOWED_UPDATES");
    }
    const items = raw.split(",").map((part) => part.trim()).filter((part) => part.length > 0);
    if (items.length === 0)
        return [];
    return parseAllowedUpdatesList(items, "host", "TELEGRAM_ALLOWED_UPDATES");
}
function installationPollIntervalMs(env) {
    const rawMs = env.TELEGRAM_POLL_INTERVAL_MS?.trim();
    if (rawMs) {
        if (!/^\d+$/.test(rawMs)) {
            throw new errors_1.StructuredRpcError(-32602, "TELEGRAM_POLL_INTERVAL_MS must be an integer between 0 and 60000.", "INVALID_ARGUMENTS", "host", false);
        }
        const ms = Number(rawMs);
        if (!Number.isSafeInteger(ms) || ms < 0 || ms > 60_000) {
            throw new errors_1.StructuredRpcError(-32602, "TELEGRAM_POLL_INTERVAL_MS must be an integer between 0 and 60000.", "INVALID_ARGUMENTS", "host", false);
        }
        return ms;
    }
    const rawSecs = env.TELEGRAM_POLL_INTERVAL_SECS?.trim();
    if (rawSecs) {
        if (!/^\d+$/.test(rawSecs)) {
            throw new errors_1.StructuredRpcError(-32602, "TELEGRAM_POLL_INTERVAL_SECS must be an integer between 1 and 60.", "INVALID_ARGUMENTS", "host", false);
        }
        const secs = Number(rawSecs);
        if (!Number.isSafeInteger(secs) || secs < 1 || secs > 60) {
            throw new errors_1.StructuredRpcError(-32602, "TELEGRAM_POLL_INTERVAL_SECS must be an integer between 1 and 60.", "INVALID_ARGUMENTS", "host", false);
        }
        return secs * 1000;
    }
    return DEFAULT_POLL_INTERVAL_MS;
}
function parseSubscriptionArguments(args) {
    for (const key of Object.keys(args)) {
        if (!Object.hasOwn(exports.EVENT_DESCRIPTOR.inputSchema.properties, key)) {
            throw new errors_1.StructuredRpcError(-32602, "Unsupported event argument.", "INVALID_ARGUMENTS", "subscription", false);
        }
    }
    if (args.chatId !== undefined && args.chatIds !== undefined) {
        throw new errors_1.StructuredRpcError(-32602, "Specify either chatId or chatIds, not both.", "INVALID_ARGUMENTS", "subscription", false);
    }
    const chatId = args.chatId === undefined ? undefined : normalizeChatIdValue(args.chatId, "subscription");
    let chatIds;
    if (args.chatIds !== undefined) {
        if (!Array.isArray(args.chatIds) || args.chatIds.length === 0 || args.chatIds.length > MAX_CHAT_IDS) {
            throw new errors_1.StructuredRpcError(-32602, "chatIds must be a non-empty array of valid chat IDs.", "INVALID_ARGUMENTS", "subscription", false);
        }
        chatIds = [...new Set(args.chatIds.map((entry) => normalizeChatIdValue(entry, "subscription")))].sort();
    }
    const allowedUpdates = parseAllowedUpdatesList(args.allowedUpdates, "subscription");
    if (args.botUsername !== undefined) {
        if (typeof args.botUsername !== "string" || !/^@?[A-Za-z0-9_]+$/.test(args.botUsername)) {
            throw new errors_1.StructuredRpcError(-32602, "Invalid botUsername.", "INVALID_ARGUMENTS", "subscription", false);
        }
    }
    if (args.pollIntervalSecs !== undefined) {
        if (typeof args.pollIntervalSecs !== "number" ||
            !Number.isSafeInteger(args.pollIntervalSecs) ||
            args.pollIntervalSecs < 1 ||
            args.pollIntervalSecs > 60) {
            throw new errors_1.StructuredRpcError(-32602, "pollIntervalSecs must be between 1 and 60.", "INVALID_ARGUMENTS", "subscription", false);
        }
    }
    return { chatId, chatIds, allowedUpdates };
}
function compileRoutePredicate(sub) {
    const terms = [];
    if (sub.chatId !== undefined) {
        terms.push({ key: "chat_id", op: "eq", values: [sub.chatId] });
    }
    else if (sub.chatIds !== undefined) {
        terms.push({
            key: "chat_id",
            op: sub.chatIds.length === 1 ? "eq" : "in",
            values: sub.chatIds,
        });
    }
    if (sub.allowedUpdates.length === 1) {
        terms.push({ key: "update_type", op: "eq", values: sub.allowedUpdates });
    }
    else if (sub.allowedUpdates.length > 1) {
        terms.push({ key: "update_type", op: "in", values: sub.allowedUpdates });
    }
    if (terms.length === 0) {
        return { schemaVersion: exports.CONTRACT_VERSION, mode: "match_all" };
    }
    return {
        schemaVersion: exports.CONTRACT_VERSION,
        mode: "filtered",
        anyOf: [{ allOf: terms }],
    };
}
function computeIntakeScopeDigest(allowedUpdates) {
    const canonical = JSON.stringify({ allowedUpdates });
    return `sha256:${(0, node_crypto_1.createHash)("sha256").update(canonical).digest("hex")}`;
}
function computeStreamCursorScope(environment, botId, allowedUpdates) {
    return (0, node_crypto_1.createHash)("sha256")
        .update(JSON.stringify(["telegram:v2", environment, botId, exports.STREAM_ID, allowedUpdates]))
        .digest("base64url");
}
function encodeStreamCursor(scope, lastUpdateId, observedAtMs) {
    return Buffer.from(JSON.stringify([CURSOR_VERSION, scope, lastUpdateId, observedAtMs])).toString("base64url");
}
function decodeStreamCursor(raw, expectedScope) {
    if (raw === undefined || raw === null || raw === "")
        return undefined;
    if (typeof raw !== "string" || raw.length > 256 || !/^[A-Za-z0-9_-]+$/.test(raw)) {
        throw new errors_1.StructuredRpcError(-32602, "Invalid Telegram stream cursor.", "INVALID_CURSOR", "stream", false);
    }
    try {
        const parsed = JSON.parse(Buffer.from(raw, "base64url").toString("utf8"));
        if (!Array.isArray(parsed) || parsed.length !== 4)
            throw new Error();
        const [version, cursorScope, id, observedAt] = parsed;
        if (version !== CURSOR_VERSION ||
            cursorScope !== expectedScope ||
            !isPositiveId(id) ||
            id === Number.MAX_SAFE_INTEGER ||
            !Number.isSafeInteger(observedAt) ||
            observedAt < 0) {
            throw new Error();
        }
        return { id, observedAt };
    }
    catch {
        throw new errors_1.StructuredRpcError(-32602, "Invalid Telegram stream cursor or installation scope changed.", "INVALID_CURSOR", "stream", false);
    }
}
function safeRoutingValue(value) {
    if (value === undefined || value.length === 0)
        return undefined;
    if (Buffer.byteLength(value, "utf8") > MAX_ROUTING_VALUE_BYTES)
        return undefined;
    return value;
}
function extractUpdateFields(update, updateId, botId, username, now) {
    const updateTypeRaw = Object.keys(update).find((key) => key !== "update_id" && (0, bot_api_1.record)(update[key])) ?? "unknown";
    const updateType = updateTypeRaw.length > 0 && Buffer.byteLength(updateTypeRaw, "utf8") <= 128 ? updateTypeRaw : "unknown";
    const payload = (0, bot_api_1.record)(update[updateType]) ?? {};
    const message = (0, bot_api_1.record)(payload.message) ?? payload;
    const chat = (0, bot_api_1.record)(message.chat);
    const chatId = isChatId(chat?.id) ? safeRoutingValue(String(chat.id)) : undefined;
    const chatType = typeof chat?.type === "string" ? safeRoutingValue(chat.type) : undefined;
    const messageId = isPositiveId(message.message_id) ? message.message_id : undefined;
    const messageThreadId = isPositiveId(message.message_thread_id) ? message.message_thread_id : undefined;
    const text = typeof message.text === "string"
        ? message.text
        : typeof message.caption === "string"
            ? message.caption
            : undefined;
    const entities = message.text !== undefined ? message.entities : message.caption_entities;
    const mentioned = username !== undefined &&
        text !== undefined &&
        (Array.isArray(entities)
            ? entities.some((value) => {
                const entity = (0, bot_api_1.record)(value);
                return (entity?.type === "mention" &&
                    typeof entity.offset === "number" &&
                    typeof entity.length === "number" &&
                    text.slice(entity.offset, entity.offset + entity.length).toLowerCase() === `@${username}`);
            })
            : new RegExp(`(^|[^A-Za-z0-9_@])@${username}(?![A-Za-z0-9_])`, "i").test(text));
    // An old callback's embedded message is not the time of the callback.
    const date = updateType === "edited_message" || updateType === "edited_channel_post" || updateType === "edited_business_message"
        ? payload.edit_date
        : payload.date;
    const timestampMs = typeof date === "number" && Number.isFinite(date) && date > 0 && date < 8.64e12 ? date * 1000 : now;
    const timestamp = new Date(timestampMs).toISOString();
    const data = {
        updateId,
        updateType,
        ...(chatId === undefined ? {} : { chatId }),
        ...(chatType === undefined ? {} : { chatType }),
        ...(messageId === undefined ? {} : { messageId }),
        ...(messageThreadId === undefined ? {} : { messageThreadId }),
        update,
    };
    const inboxHints = {
        subject: `Telegram ${updateType}`,
        ...(chatId === undefined ? {} : { groupKey: `chat:${chatId}` }),
        summary: text?.replace(/\s+/g, " ").trim().slice(0, 180) || `Telegram ${updateType}`,
        wakeClass: (chatType === "private" || mentioned ? "immediate" : "windowed"),
    };
    const routingKeys = {
        update_type: [updateType],
        ...(chatId === undefined ? {} : { chat_id: [chatId] }),
        ...(chatType === undefined ? {} : { chat_type: [chatType] }),
        ...(messageThreadId === undefined ? {} : { message_thread_id: [String(messageThreadId)] }),
    };
    return {
        sourceEventId: `telegram:${botId}:${updateId}`,
        updateType,
        timestamp,
        routingKeys,
        data,
        inboxHints,
    };
}
/**
 * Side-effect-free resolution (`events/resolve`, Contract v1).
 * Verifies bot identity via `getMe` without calling `getUpdates` or mutating offsets,
 * derives installation-level stream intake scope, and compiles subscription filters
 * into a bounded downstream `RoutePredicate`.
 */
async function resolveEvent(api, params) {
    for (const key of Object.keys(params)) {
        if (!RESOLVE_PARAM_KEYS.has(key)) {
            throw new errors_1.StructuredRpcError(-32602, "Unsupported events/resolve parameter.", "INVALID_ARGUMENTS", "subscription", false);
        }
    }
    assertContractVersion(params.schemaVersion);
    if (typeof params.name !== "string" || params.name.length === 0) {
        throw new errors_1.StructuredRpcError(-32602, "events/resolve requires params.name.", "INVALID_ARGUMENTS", "subscription", false);
    }
    if (params.name !== exports.EVENT_NAME) {
        throw new errors_1.StructuredRpcError(-32023, "Unknown Telegram event.", "INVALID_ARGUMENTS", "subscription", false);
    }
    const args = params.arguments === undefined ? {} : (0, bot_api_1.record)(params.arguments);
    if (!args) {
        throw new errors_1.StructuredRpcError(-32602, "events/resolve arguments must be an object.", "INVALID_ARGUMENTS", "subscription", false);
    }
    const installationScope = params.installationScope === undefined ? undefined : (0, bot_api_1.record)(params.installationScope);
    if (params.installationScope !== undefined && !installationScope) {
        throw new errors_1.StructuredRpcError(-32602, "events/resolve installationScope must be an object.", "INVALID_ARGUMENTS", "host", false);
    }
    const sub = parseSubscriptionArguments(args);
    const installAllowedUpdates = parseInstallationAllowedUpdates(installationScope, api.env);
    if (installAllowedUpdates.length > 0 &&
        sub.allowedUpdates.some((kind) => !installAllowedUpdates.includes(kind))) {
        throw new errors_1.StructuredRpcError(-32602, "Subscription allowedUpdates exceeds installation scope.", "INVALID_ARGUMENTS", "subscription", false);
    }
    const identity = await api.getMe();
    const route = compileRoutePredicate(sub);
    return {
        result: {
            schemaVersion: exports.CONTRACT_VERSION,
            consumption: {
                mode: "exclusive_single_consumer",
                recovery: "offset",
            },
            verifiedUpstream: {
                environment: api.environment,
                principalKind: exports.PRINCIPAL_KIND,
                principalId: identity.id,
            },
            stream: {
                streamId: exports.STREAM_ID,
                intakeScopeDigest: computeIntakeScopeDigest(installAllowedUpdates),
                intakeArguments: {
                    allowedUpdates: installAllowedUpdates,
                },
            },
            route,
        },
        identity,
    };
}
/**
 * Exclusive single-bot offset collection (`events/collect`, Contract v1).
 * Calls `getUpdates` at most once per RPC so uncommitted batches are never acknowledged
 * prematurely; returns structured non-replayable gaps on retention expiry.
 */
async function collectEvents(api, params, identity, now = Date.now()) {
    for (const key of Object.keys(params)) {
        if (!COLLECT_PARAM_KEYS.has(key)) {
            throw new errors_1.StructuredRpcError(-32602, "Unsupported events/collect parameter.", "INVALID_ARGUMENTS", "stream", false);
        }
    }
    assertContractVersion(params.schemaVersion);
    if (typeof params.streamId !== "string" || params.streamId !== exports.STREAM_ID) {
        throw new errors_1.StructuredRpcError(-32602, "Unknown Telegram streamId.", "INVALID_ARGUMENTS", "stream", false);
    }
    const intakeArgs = params.intakeArguments === undefined ? {} : (0, bot_api_1.record)(params.intakeArguments);
    if (!intakeArgs) {
        throw new errors_1.StructuredRpcError(-32602, "events/collect intakeArguments must be an object.", "INVALID_ARGUMENTS", "stream", false);
    }
    for (const key of Object.keys(intakeArgs)) {
        if (!INTAKE_ARGUMENT_KEYS.has(key)) {
            throw new errors_1.StructuredRpcError(-32602, "Unsupported intakeArguments parameter.", "INVALID_ARGUMENTS", "stream", false);
        }
    }
    const allowedUpdates = intakeArgs.allowedUpdates !== undefined
        ? parseAllowedUpdatesList(intakeArgs.allowedUpdates, "stream", "intakeArguments.allowedUpdates")
        : parseEnvAllowedUpdates(api.env);
    const pollIntervalMs = installationPollIntervalMs(api.env);
    const streamScope = computeStreamCursorScope(api.environment, identity.id, allowedUpdates);
    const previous = decodeStreamCursor(params.cursor, streamScope);
    let limit;
    let maxAgeMs;
    try {
        limit = Math.min(nonNegative(params.maxEvents, "maxEvents") ?? 100, 100);
        maxAgeMs = nonNegative(params.maxAgeMs, "maxAgeMs");
    }
    catch (error) {
        throw new errors_1.StructuredRpcError(-32602, error instanceof errors_1.InvalidParams ? error.message : "Invalid events/collect parameter.", "INVALID_ARGUMENTS", "stream", false);
    }
    if (limit === 0) {
        return {
            schemaVersion: exports.CONTRACT_VERSION,
            streamId: exports.STREAM_ID,
            events: [],
            cursor: previous ? "" : null,
            hasMore: false,
            nextPollMs: pollIntervalMs,
            gap: null,
        };
    }
    const expired = previous !== undefined && now - previous.observedAt >= RETENTION_MS;
    // Never call a second page from inside this RPC: that would ACK uncommitted output.
    // Telegram drops pending updates older than 24h and may reset update_id after inactivity.
    const offset = previous && !expired ? previous.id + 1 : undefined;
    const batch = await api.getUpdates(offset, limit, allowedUpdates, { conflictDelaysMs: [] });
    const events = [];
    let lastId;
    let consumed = 0;
    for (const update of batch) {
        if (consumed === limit)
            break;
        const id = update.update_id;
        if (!isPositiveId(id) || id === Number.MAX_SAFE_INTEGER || (lastId !== undefined && id <= lastId)) {
            throw new bot_api_1.BotApiError("Telegram returned an invalid or unordered update ID.");
        }
        if (offset !== undefined && id < offset) {
            throw new bot_api_1.BotApiError("Telegram returned an update below the requested offset.");
        }
        lastId = id;
        consumed++;
        const extracted = extractUpdateFields(update, id, identity.id, identity.username, now);
        if (maxAgeMs !== undefined && now - Date.parse(extracted.timestamp) > maxAgeMs)
            continue;
        events.push({
            sourceEventId: extracted.sourceEventId,
            eventType: extracted.updateType,
            eligibleDescriptors: [exports.EVENT_NAME],
            timestamp: extracted.timestamp,
            routingKeys: extracted.routingKeys,
            payload: extracted.data,
            inboxHints: extracted.inboxHints,
        });
    }
    const gap = expired
        ? {
            kind: "upstream_retention_exceeded",
            replayable: false,
            reason: "checkpoint_older_than_24h_retention",
            sinceCursor: typeof params.cursor === "string" ? params.cursor : null,
            observedAt: new Date(now).toISOString(),
        }
        : null;
    let cursor;
    if (lastId !== undefined) {
        cursor = encodeStreamCursor(streamScope, lastId, now);
    }
    else if (expired) {
        // Clear the expired cursor once the non-replayable gap has been reported.
        cursor = null;
    }
    else if (previous !== undefined) {
        // Explicitly preserve the existing committed cursor across empty pages.
        cursor = "";
    }
    else {
        cursor = null;
    }
    const hasMore = consumed === limit;
    return {
        schemaVersion: exports.CONTRACT_VERSION,
        streamId: exports.STREAM_ID,
        events,
        cursor,
        hasMore,
        nextPollMs: hasMore ? 0 : pollIntervalMs,
        gap,
    };
}
/**
 * Legacy bot-wide `events/poll` compatibility entrypoint retained strictly for standalone
 * package smoke verification (`scripts/mcp_plugin_smoke.mjs`). Per-chat `chatId`/`chatIds`
 * filtering and legacy v1 per-chat cursors are rejected; exclusive hosts use `events/resolve`
 * and `events/collect`.
 */
async function pollEvents(api, params, now = Date.now()) {
    const args = params.arguments === undefined ? {} : (0, bot_api_1.record)(params.arguments);
    if (!args)
        throw new errors_1.InvalidParams("events/poll arguments must be an object.");
    for (const key of Object.keys(args)) {
        if (!Object.hasOwn(exports.EVENT_DESCRIPTOR.inputSchema.properties, key)) {
            throw new errors_1.InvalidParams("Unsupported event argument.");
        }
    }
    if (args.chatId !== undefined || args.chatIds !== undefined) {
        throw new errors_1.InvalidParams("Per-chat events/poll is not supported; use exclusive events/resolve and events/collect.");
    }
    const allowedUpdates = args.allowedUpdates !== undefined
        ? parseAllowedUpdatesList(args.allowedUpdates, "stream")
        : parseEnvAllowedUpdates(api.env);
    if (args.botUsername !== undefined && (typeof args.botUsername !== "string" || !/^@?[A-Za-z0-9_]+$/.test(args.botUsername))) {
        throw new errors_1.InvalidParams("Invalid botUsername.");
    }
    const secs = nonNegative(args.pollIntervalSecs ?? 10, "pollIntervalSecs");
    if (secs < 1 || secs > 60)
        throw new errors_1.InvalidParams("pollIntervalSecs must be between 1 and 60.");
    const botUsername = args.botUsername?.replace(/^@/, "").toLowerCase();
    const streamScope = computeStreamCursorScope(api.environment, api.botId, allowedUpdates);
    let previous;
    try {
        previous = decodeStreamCursor(params.cursor, streamScope);
    }
    catch (error) {
        throw new errors_1.InvalidParams(error instanceof Error ? error.message : "Invalid Telegram stream cursor.");
    }
    const limit = Math.min(nonNegative(params.maxEvents, "maxEvents") ?? 100, 100);
    const maxAgeMs = nonNegative(params.maxAgeMs, "maxAgeMs");
    const events = [];
    let cursor = typeof params.cursor === "string" ? params.cursor : undefined;
    let hasMore = false;
    const truncated = limit > 0 && previous !== undefined && now - previous.observedAt >= RETENTION_MS;
    if (limit > 0) {
        const offset = previous && !truncated ? previous.id + 1 : undefined;
        const batch = await api.getUpdates(offset, limit, allowedUpdates);
        let lastId;
        let consumed = 0;
        for (const update of batch) {
            if (consumed === limit)
                break;
            const id = update.update_id;
            if (!isPositiveId(id) || id === Number.MAX_SAFE_INTEGER || (lastId !== undefined && id <= lastId)) {
                throw new bot_api_1.BotApiError("Telegram returned an invalid or unordered update ID.");
            }
            if (offset !== undefined && id < offset) {
                throw new bot_api_1.BotApiError("Telegram returned an update below the requested offset.");
            }
            lastId = id;
            consumed++;
            const extracted = extractUpdateFields(update, id, api.botId, botUsername, now);
            if (maxAgeMs !== undefined && now - Date.parse(extracted.timestamp) > maxAgeMs)
                continue;
            events.push({
                eventId: extracted.sourceEventId,
                name: exports.EVENT_NAME,
                timestamp: extracted.timestamp,
                data: extracted.data,
                _meta: { "io.holon.inbox": extracted.inboxHints },
            });
        }
        if (lastId !== undefined) {
            cursor = encodeStreamCursor(streamScope, lastId, now);
        }
        else if (truncated) {
            cursor = undefined;
        }
        hasMore = consumed === limit;
    }
    return {
        resultType: "complete",
        events,
        ...(cursor === undefined ? {} : { cursor }),
        truncated,
        hasMore,
        nextPollMs: hasMore ? 0 : secs * 1000,
    };
}
