#!/usr/bin/env node
"use strict";
Object.defineProperty(exports, "__esModule", { value: true });
exports.createServer = createServer;
exports.runStdio = runStdio;
const node_readline_1 = require("node:readline");
const common_1 = require("./common");
const errors_1 = require("./errors");
const events_1 = require("./events");
const feishu_1 = require("./feishu");
const queries_1 = require("./queries");
const tools_1 = require("./tools");
const VERSION = "2026-07-28";
const LEGACY_VERSION = "2025-11-25";
const jsonrpc = "2.0";
const capabilities = { tools: {}, extensions: { "io.modelcontextprotocol/events": {} } };
const serverInfo = { name: "agentinbox-feishu-mcp", version: "0.1.0" };
// Modern discovery carries server identity in `_meta`; `initialize` keeps the top-level field.
const serverInfoMeta = { "io.modelcontextprotocol/serverInfo": serverInfo };
function errorText(error) {
    return error instanceof common_1.FeishuError || error instanceof common_1.InvalidParams || error instanceof errors_1.StructuredRpcError
        ? error.message
        : "Feishu request failed.";
}
function classifyExclusiveError(method, error) {
    if (error instanceof errors_1.StructuredRpcError) {
        return { code: error.rpcCode, message: error.message, data: error.data };
    }
    if (error instanceof common_1.InvalidParams) {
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
    if (error instanceof feishu_1.FeishuAuthError) {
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
    if (error instanceof feishu_1.FeishuPermissionError) {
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
    if (error instanceof feishu_1.FeishuIdentityError) {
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
    if (error instanceof feishu_1.FeishuRateLimitError) {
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
    if (error instanceof feishu_1.FeishuTransportError) {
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
    if (error instanceof common_1.FeishuError) {
        return { code: -32000, message: error.message };
    }
    return { code: -32603, message: "Feishu request failed." };
}
function defaultDiagnosticLogger(entry) {
    try {
        process.stderr.write(`${JSON.stringify({ component: "agentinbox-feishu-mcp", event: "unidentifiable_event", ...entry })}\n`);
    }
    catch {
        // Ignore stderr write errors during shutdown.
    }
}
function createServer(createClient = () => new feishu_1.FeishuClient(), attachmentRoot = process.env.FEISHU_ATTACHMENT_DIR, eventOptions = {}) {
    let client;
    let events;
    let verifiedIdentity;
    let collectChain = Promise.resolve();
    const api = () => (client ??= createClient());
    function enqueueCollect(task) {
        const run = collectChain.then(task);
        collectChain = run.then(() => undefined, () => undefined);
        return run;
    }
    async function ensureVerifiedIdentity() {
        if (verifiedIdentity)
            return verifiedIdentity;
        verifiedIdentity = await api().verifyAppIdentity();
        return verifiedIdentity;
    }
    function ensureEvents(instance) {
        return (events ??= new events_1.FeishuEvents(instance, instance.env, {
            onDiagnostic: defaultDiagnosticLogger,
            ...eventOptions,
        }));
    }
    async function handle(value) {
        const request = (0, common_1.record)(value);
        const id = request?.id;
        if (!request || request.jsonrpc !== jsonrpc || typeof request.method !== "string" ||
            !(id === undefined || id === null || typeof id === "string" || (typeof id === "number" && Number.isFinite(id)))) {
            return { jsonrpc, id: null, error: { code: -32600, message: "Invalid JSON-RPC request." } };
        }
        if (id === undefined)
            return null;
        const ok = (result) => ({ jsonrpc, id, result });
        const fail = (code, message, data) => ({
            jsonrpc,
            id,
            error: { code, message, ...(data === undefined ? {} : { data: data }) },
        });
        const params = (0, common_1.record)(request.params);
        try {
            if (request.params !== undefined && !params)
                throw new common_1.InvalidParams("params must be an object.");
            switch (request.method) {
                case "server/discover":
                    return ok({ resultType: "complete", supportedVersions: [VERSION], capabilities, _meta: serverInfoMeta });
                case "initialize":
                    return ok({ protocolVersion: params?.protocolVersion === VERSION ? VERSION : LEGACY_VERSION, capabilities, serverInfo });
                case "ping":
                    return ok({});
                case "events/list":
                    return ok({ resultType: "complete", events: events_1.eventDescriptors });
                case "events/resolve": {
                    const resolveParams = params ?? {};
                    if (typeof resolveParams.schemaVersion !== "number" || resolveParams.schemaVersion !== events_1.CONTRACT_VERSION) {
                        throw new errors_1.StructuredRpcError(-32602, "Unsupported exclusive event contract version.", "UNSUPPORTED_CONTRACT_VERSION", "protocol", false);
                    }
                    // Strictly side-effect-free: never initializes or starts FeishuEvents/LiveFeed.
                    const { result, identity } = await (0, events_1.resolveEvent)(api(), resolveParams);
                    verifiedIdentity = identity;
                    return ok(result);
                }
                case "events/collect": {
                    const collectParams = params ?? {};
                    if (typeof collectParams.schemaVersion !== "number" || collectParams.schemaVersion !== events_1.CONTRACT_VERSION) {
                        throw new errors_1.StructuredRpcError(-32602, "Unsupported exclusive event contract version.", "UNSUPPORTED_CONTRACT_VERSION", "protocol", false);
                    }
                    return ok(await enqueueCollect(async () => {
                        const identity = await ensureVerifiedIdentity();
                        const collector = ensureEvents(api());
                        return collector.collect(collectParams, identity);
                    }));
                }
                case "events/poll":
                    throw new errors_1.StructuredRpcError(-32602, "Feishu uses exclusive single-consumer contract v1; use events/resolve and events/collect.", "INVALID_ARGUMENTS", "protocol", false);
                case "tools/list":
                    return ok({ tools: [...tools_1.outboundTools, ...queries_1.queryTools] });
                case "tools/call":
                    try {
                        const args = (0, common_1.record)(params?.arguments);
                        if (!args || typeof params?.name !== "string")
                            throw new common_1.InvalidParams("tools/call requires name and arguments.");
                        const result = queries_1.queryTools.some((tool) => tool.name === params.name)
                            ? await (0, queries_1.callQuery)(params.name, args, api(), attachmentRoot)
                            : await (0, tools_1.callOutbound)(params.name, args, api(), attachmentRoot);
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
            if (error instanceof errors_1.StructuredRpcError) {
                return fail(error.rpcCode, error.message, error.data);
            }
            return fail(error instanceof common_1.InvalidParams ? -32602 : error instanceof common_1.FeishuError ? -32000 : -32603, errorText(error));
        }
    }
    return {
        handle,
        diagnostics: () => events?.diagnostics() ?? null,
        close: () => {
            events?.close();
            client?.close();
        },
    };
}
async function runStdio(input, output) {
    const { handle, close } = createServer();
    const pending = new Set();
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
            write({ jsonrpc, id: null, error: { code: -32700, message: "Invalid JSON." } });
            return;
        }
        const task = handle(value).then(write).catch(() => undefined).finally(() => pending.delete(task));
        pending.add(task);
    });
    await new Promise((complete) => listener.once("close", complete));
    close();
    await Promise.all(pending);
    output.off?.("error", onOutputError);
}
if (require.main === module) {
    void runStdio(process.stdin, process.stdout).catch(() => {
        process.stderr.write("agentinbox-feishu-mcp: stdio transport failed.\n");
        process.exitCode = 1;
    });
}
