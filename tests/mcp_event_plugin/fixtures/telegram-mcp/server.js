#!/usr/bin/env node
"use strict";
Object.defineProperty(exports, "__esModule", { value: true });
exports.createPollCoordinator = createPollCoordinator;
exports.createServer = createServer;
exports.runStdio = runStdio;
const node_readline_1 = require("node:readline");
const bot_api_1 = require("./bot_api");
const errors_1 = require("./errors");
const events_1 = require("./events");
const files_1 = require("./files");
const tools_1 = require("./tools");
const VERSION = "2026-07-28";
const LEGACY_VERSION = "2025-11-25";
const capabilities = { tools: {}, extensions: { "io.modelcontextprotocol/events": {} } };
const serverInfo = { name: "agentinbox-telegram-mcp", version: "0.1.0" };
// Modern discovery carries server identity in `_meta`; `initialize` keeps the top-level field.
const serverInfoMeta = { "io.modelcontextprotocol/serverInfo": serverInfo };
function errorText(error) {
    // Only trusted, constant messages and HTTP status codes get propagated.
    return error instanceof bot_api_1.BotApiError ||
        error instanceof errors_1.InvalidParams ||
        error instanceof errors_1.AttachmentError ||
        error instanceof errors_1.StructuredRpcError
        ? error.message
        : "Internal Telegram plugin error.";
}
function classifyExclusiveError(method, error) {
    if (error instanceof errors_1.StructuredRpcError) {
        return { code: error.rpcCode, message: error.message, data: error.data };
    }
    if (error instanceof errors_1.InvalidParams) {
        return {
            code: -32602,
            message: error.message,
            data: {
                schemaVersion: 1,
                code: "INVALID_ARGUMENTS",
                scope: method === "events/resolve" ? "subscription" : "stream",
                retryable: false,
            },
        };
    }
    if (error instanceof bot_api_1.GetUpdatesConflictError) {
        return {
            code: -32000,
            message: error.message,
            data: {
                schemaVersion: 1,
                code: "GET_UPDATES_CONFLICT",
                scope: "host",
                retryable: true,
                retryAfterMs: events_1.DEFAULT_CONFLICT_RETRY_AFTER_MS,
            },
        };
    }
    if (error instanceof bot_api_1.BotApiAuthError) {
        return {
            code: -32000,
            message: error.message,
            data: {
                schemaVersion: 1,
                code: "AUTHENTICATION_FAILED",
                scope: "host",
                retryable: false,
            },
        };
    }
    if (error instanceof bot_api_1.BotApiIdentityError) {
        return {
            code: -32000,
            message: error.message,
            data: {
                schemaVersion: 1,
                code: "IDENTITY_UNAVAILABLE",
                scope: "host",
                retryable: false,
            },
        };
    }
    if (error instanceof bot_api_1.BotApiHttpError) {
        if (error.status === 401) {
            return {
                code: -32000,
                message: error.message,
                data: {
                    schemaVersion: 1,
                    code: "AUTHENTICATION_FAILED",
                    scope: "host",
                    retryable: false,
                },
            };
        }
        if (error.status === 403) {
            return {
                code: -32000,
                message: error.message,
                data: {
                    schemaVersion: 1,
                    code: "PERMISSION_DENIED",
                    scope: "host",
                    retryable: false,
                },
            };
        }
        if (error.status === 429) {
            return {
                code: -32000,
                message: error.message,
                data: {
                    schemaVersion: 1,
                    code: "RATE_LIMITED",
                    scope: "host",
                    retryable: true,
                    ...(error.retryAfterMs === undefined ? {} : { retryAfterMs: error.retryAfterMs }),
                },
            };
        }
        if (error.status !== undefined && error.status >= 500) {
            return {
                code: -32000,
                message: error.message,
                data: {
                    schemaVersion: 1,
                    code: "UPSTREAM_UNAVAILABLE",
                    scope: "host",
                    retryable: true,
                },
            };
        }
        return { code: -32000, message: error.message };
    }
    if (error instanceof bot_api_1.BotApiTransportError) {
        return {
            code: -32000,
            message: error.message,
            data: {
                schemaVersion: 1,
                code: "UPSTREAM_UNAVAILABLE",
                scope: "host",
                retryable: true,
            },
        };
    }
    if (error instanceof bot_api_1.BotApiError) {
        // Unclassified Bot API errors (e.g. HTTP 200 ok:false or malformed JSON) intentionally
        // omit error.data so hosts never guess GET_UPDATES_CONFLICT from untrusted text.
        return { code: -32000, message: error.message };
    }
    return { code: -32603, message: "Internal Telegram plugin error." };
}
function createPollCoordinator() {
    const tails = new Map();
    return {
        enqueue(scope, task) {
            const run = (tails.get(scope) ?? Promise.resolve()).then(task);
            const tail = run.then(() => undefined, () => undefined);
            tails.set(scope, tail);
            void tail.then(() => {
                if (tails.get(scope) === tail)
                    tails.delete(scope);
            });
            return run;
        },
    };
}
// A replacement server in this process must wait for the old server's poll to drain.
const processPollCoordinator = createPollCoordinator();
function createServer(apiFactory = () => new bot_api_1.TelegramBotApi(), now = Date.now, coordinator = processPollCoordinator, filesFactory = () => new files_1.AttachmentStore()) {
    // Per-server cache of verified bot identity for `events/collect` so each long-lived
    // Source Host connection verifies `getMe` once rather than on every collect cycle.
    const verifiedIdentities = new Map();
    async function ensureVerifiedIdentity(api) {
        const cached = verifiedIdentities.get(api.authScope);
        if (cached)
            return cached;
        const verified = await api.getMe();
        verifiedIdentities.set(api.authScope, verified);
        return verified;
    }
    return async (value) => {
        const request = (0, bot_api_1.record)(value);
        const id = request?.id;
        const validId = id === undefined || id === null || typeof id === "string" || (typeof id === "number" && Number.isFinite(id));
        const jsonrpc = "2.0";
        if (!request || request.jsonrpc !== jsonrpc || typeof request.method !== "string" || !validId) {
            return { jsonrpc, id: null, error: { code: -32600, message: "Invalid JSON-RPC request." } };
        }
        if (id === undefined)
            return null;
        const params = (0, bot_api_1.record)(request.params);
        const ok = (result) => ({ jsonrpc, id, result });
        const fail = (code, message, data) => ({
            jsonrpc,
            id,
            error: { code, message, ...(data === undefined ? {} : { data: data }) },
        });
        try {
            if (request.params !== undefined && !params)
                throw new errors_1.InvalidParams("params must be an object.");
            switch (request.method) {
                case "server/discover":
                    return ok({ resultType: "complete", supportedVersions: [VERSION], capabilities, _meta: serverInfoMeta });
                case "initialize":
                    return ok({
                        protocolVersion: params?.protocolVersion === VERSION ? VERSION : LEGACY_VERSION,
                        capabilities,
                        serverInfo,
                    });
                case "ping":
                    return ok({});
                case "events/list":
                    return ok({ resultType: "complete", events: [events_1.EVENT_DESCRIPTOR] });
                case "events/resolve": {
                    const resolveParams = params ?? {};
                    if (typeof resolveParams.schemaVersion !== "number" || resolveParams.schemaVersion !== 1) {
                        throw new errors_1.StructuredRpcError(-32602, "Unsupported exclusive event contract version.", "UNSUPPORTED_CONTRACT_VERSION", "protocol", false);
                    }
                    const api = apiFactory();
                    const { result, identity } = await (0, events_1.resolveEvent)(api, resolveParams);
                    verifiedIdentities.set(api.authScope, identity);
                    return ok(result);
                }
                case "events/collect": {
                    const collectParams = params ?? {};
                    if (typeof collectParams.schemaVersion !== "number" || collectParams.schemaVersion !== 1) {
                        throw new errors_1.StructuredRpcError(-32602, "Unsupported exclusive event contract version.", "UNSUPPORTED_CONTRACT_VERSION", "protocol", false);
                    }
                    const api = apiFactory();
                    return ok(await coordinator.enqueue(api.scope, async () => {
                        const identity = await ensureVerifiedIdentity(api);
                        return (0, events_1.collectEvents)(api, collectParams, identity, now());
                    }));
                }
                case "events/poll": {
                    if (typeof params?.name !== "string")
                        throw new errors_1.InvalidParams("events/poll requires params.name.");
                    if (params.name !== events_1.EVENT_NAME)
                        return fail(-32023, "Unknown Telegram event.", { kind: "event" });
                    const api = apiFactory();
                    return ok(await coordinator.enqueue(api.scope, () => (0, events_1.pollEvents)(api, params, now())));
                }
                case "tools/list":
                    return ok({ tools: tools_1.TOOLS });
                case "tools/call":
                    if (typeof params?.name !== "string" || !tools_1.TOOL_BY_NAME.has(params.name)) {
                        throw new errors_1.InvalidParams("Unknown Telegram tool.");
                    }
                    try {
                        const args = (0, bot_api_1.record)(params.arguments);
                        if (!args)
                            throw new errors_1.InvalidParams("Telegram tool requires arguments.");
                        const result = await (0, tools_1.callTool)(params.name, args, apiFactory(), filesFactory());
                        return ok({ content: [{ type: "text", text: JSON.stringify(result) }], structuredContent: result });
                    }
                    catch (error) {
                        return ok({ isError: true, content: [{ type: "text", text: errorText(error) }] });
                    }
                default:
                    return fail(-32601, "Method not found.");
            }
        }
        catch (error) {
            if (request.method === "events/resolve" || request.method === "events/collect") {
                const classified = classifyExclusiveError(request.method, error);
                return fail(classified.code, classified.message, classified.data);
            }
            if (request.method === "events/poll" && error instanceof bot_api_1.GetUpdatesConflictError) {
                return fail(-32000, errorText(error), {
                    schemaVersion: 1,
                    code: "GET_UPDATES_CONFLICT",
                    scope: "host",
                    retryable: true,
                    retryAfterMs: events_1.DEFAULT_CONFLICT_RETRY_AFTER_MS,
                });
            }
            if (error instanceof errors_1.StructuredRpcError) {
                return fail(error.rpcCode, error.message, error.data);
            }
            return fail(error instanceof errors_1.InvalidParams ? -32602 : error instanceof bot_api_1.BotApiError ? -32000 : -32603, errorText(error));
        }
    };
}
async function runStdio(input, output) {
    const handle = createServer();
    const pending = new Set();
    // A closed client surfaces an asynchronous EPIPE 'error' on the writable, which no promise
    // `.catch` can observe. Swallow it here so a dying client ends this process with code 0.
    let closed = false;
    const onOutputError = () => { closed = true; };
    output.on?.("error", onOutputError);
    function write(response) {
        if (response === null || closed)
            return;
        try {
            output.write(`${JSON.stringify(response)}\n`);
        }
        catch {
            closed = true;
        }
    }
    const listener = (0, node_readline_1.createInterface)({ input, crlfDelay: Infinity });
    listener.on("line", (line) => {
        if (closed || !line.trim())
            return;
        let value;
        try {
            value = JSON.parse(line);
        }
        catch {
            write({ jsonrpc: "2.0", id: null, error: { code: -32700, message: "Invalid JSON." } });
            return;
        }
        const task = handle(value).then(write).catch(() => undefined).finally(() => pending.delete(task));
        pending.add(task);
    });
    await new Promise((resolve) => listener.once("close", resolve));
    await Promise.all(pending);
    output.off?.("error", onOutputError);
}
if (require.main === module) {
    void runStdio(process.stdin, process.stdout).catch(() => {
        process.stderr.write("agentinbox-telegram-mcp: stdio transport failed.\n");
        process.exitCode = 1;
    });
}
