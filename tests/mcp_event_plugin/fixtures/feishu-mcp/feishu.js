"use strict";
Object.defineProperty(exports, "__esModule", { value: true });
exports.FeishuClient = exports.uploadTypes = exports.FeishuRateLimitError = exports.FeishuTransportError = exports.FeishuIdentityError = exports.FeishuPermissionError = exports.FeishuAuthError = exports.MESSAGE_EVENT = void 0;
exports.validatePrincipalId = validatePrincipalId;
exports.isApiId = isApiId;
exports.apiResult = apiResult;
const node_fs_1 = require("node:fs");
const node_path_1 = require("node:path");
const node_stream_1 = require("node:stream");
const promises_1 = require("node:timers/promises");
const node_sdk_1 = require("@larksuiteoapi/node-sdk");
const common_1 = require("./common");
exports.MESSAGE_EVENT = "im.message.receive_v1";
const DEFAULT_BASE = "https://open.feishu.cn/open-apis";
const MAX_RETRY_AFTER_MS = 600_000;
const silentLogger = { error() { }, warn() { }, info() { }, debug() { }, trace() { } };
const AUTH_API_CODES = new Set([10003, 10014, 99991661, 99991663, 99991664, 99991668, 99991671, 99991677]);
const PERMISSION_API_CODES = new Set([99991672, 99991679]);
const CREDENTIAL_MARKERS = ["token", "secret", "bearer", "password", "api_key", "api-key", "apikey"];
class FeishuAuthError extends common_1.FeishuError {
}
exports.FeishuAuthError = FeishuAuthError;
class FeishuPermissionError extends common_1.FeishuError {
}
exports.FeishuPermissionError = FeishuPermissionError;
class FeishuIdentityError extends common_1.FeishuError {
}
exports.FeishuIdentityError = FeishuIdentityError;
class FeishuTransportError extends common_1.FeishuError {
}
exports.FeishuTransportError = FeishuTransportError;
class FeishuRateLimitError extends common_1.FeishuError {
    retryAfterMs;
    constructor(message, retryAfterMs) {
        super(message);
        this.retryAfterMs = retryAfterMs;
    }
}
exports.FeishuRateLimitError = FeishuRateLimitError;
exports.uploadTypes = ["opus", "mp4", "pdf", "doc", "xls", "ppt", "stream"];
function validatePrincipalId(value) {
    if (!value || Buffer.byteLength(value, "utf8") > 128 || /[\s@?#\x00-\x1f\x7f]/.test(value)) {
        return false;
    }
    const lower = value.toLowerCase();
    return !CREDENTIAL_MARKERS.some((marker) => lower.includes(marker));
}
function parseRetryAfterMs(headers) {
    const raw = headers?.["retry-after"] ?? headers?.["Retry-After"];
    if (typeof raw !== "string" && typeof raw !== "number")
        return undefined;
    const trimmed = String(raw).trim();
    if (!/^\d+$/.test(trimmed))
        return undefined;
    const seconds = Number(trimmed);
    if (!Number.isSafeInteger(seconds) || seconds < 0)
        return undefined;
    return Math.min(seconds * 1000, MAX_RETRY_AFTER_MS);
}
function classifyUpstreamFailure(error) {
    if (error instanceof FeishuAuthError ||
        error instanceof FeishuPermissionError ||
        error instanceof FeishuIdentityError ||
        error instanceof FeishuRateLimitError ||
        error instanceof FeishuTransportError) {
        throw error;
    }
    const errObj = (0, common_1.record)(error);
    const response = (0, common_1.record)(errObj?.response);
    const status = typeof response?.status === "number" ? response.status : undefined;
    const data = (0, common_1.record)(response?.data);
    const apiCode = typeof data?.code === "number" ? data.code : undefined;
    if (status === 401 || (apiCode !== undefined && AUTH_API_CODES.has(apiCode))) {
        throw new FeishuAuthError("Feishu authentication failed.");
    }
    if (status === 403 || (apiCode !== undefined && PERMISSION_API_CODES.has(apiCode))) {
        throw new FeishuPermissionError("Feishu permission denied.");
    }
    if (status === 429) {
        throw new FeishuRateLimitError("Feishu upstream rate limited.", parseRetryAfterMs((0, common_1.record)(response?.headers)));
    }
    if ((status !== undefined && status >= 500) || status === undefined) {
        throw new FeishuTransportError("Feishu upstream is unavailable.");
    }
    throw new FeishuIdentityError("Could not verify Feishu app identity.");
}
class FeishuClient {
    env;
    environment;
    domain;
    appId;
    appSecret;
    token;
    api;
    botIdentity;
    verifiedApp;
    ws;
    closed = false;
    constructor(env = process.env) {
        this.env = env;
        this.appId = (0, common_1.nonEmpty)(env.FEISHU_APP_ID);
        this.appSecret = (0, common_1.nonEmpty)(env.FEISHU_APP_SECRET);
        this.token = (0, common_1.nonEmpty)(env.FEISHU_TENANT_ACCESS_TOKEN);
        if (this.token && (this.appId || this.appSecret)) {
            throw new FeishuAuthError("Configure either a Feishu app credential pair or a tenant token, not both.");
        }
        if ((!this.appId || !this.appSecret) && !this.token) {
            throw new FeishuAuthError("Configure FEISHU_APP_ID and FEISHU_APP_SECRET, or FEISHU_TENANT_ACCESS_TOKEN for tools only.");
        }
        const parsed = parseDomain(env.FEISHU_API_BASE);
        this.domain = parsed.domain;
        this.environment = parsed.environment;
        this.api = new node_sdk_1.Client({
            // SDK construction requires an app pair even with token exchange disabled.
            // These sentinels are never sent; options supplies the explicit bearer token.
            appId: this.appId ?? "tenant-token-only", appSecret: this.appSecret ?? "unused",
            domain: this.domain, logger: silentLogger, disableTokenCache: Boolean(this.token),
        });
    }
    get options() {
        return this.token ? (0, node_sdk_1.withTenantToken)(this.token) : undefined;
    }
    start(receive, transition) {
        if (!this.appId || !this.appSecret) {
            throw new FeishuAuthError("Live Feishu events require FEISHU_APP_ID and FEISHU_APP_SECRET.");
        }
        if (this.closed || this.ws)
            return;
        const safeReceive = (event) => {
            if (this.closed)
                return;
            const obj = (0, common_1.record)(event);
            if (obj && !(0, common_1.nonEmpty)(obj.event_type) && !(0, common_1.nonEmpty)((0, common_1.record)(obj.header)?.event_type)) {
                receive({ ...obj, event_type: exports.MESSAGE_EVENT });
                return;
            }
            receive(event);
        };
        const safeTransition = (status) => {
            if (this.closed)
                return;
            transition(status);
        };
        const eventDispatcher = new node_sdk_1.EventDispatcher({ logger: silentLogger }).register({
            [exports.MESSAGE_EVENT]: async (event) => { safeReceive(event); },
        });
        const ws = new node_sdk_1.WSClient({
            appId: this.appId, appSecret: this.appSecret, domain: this.domain, logger: silentLogger,
            autoReconnect: true, handshakeTimeoutMs: 10_000, wsConfig: { pingTimeout: 45 },
            onReady: () => safeTransition("connected"),
            onReconnecting: () => safeTransition("reconnecting"),
            onReconnected: () => safeTransition("connected"),
            onError: () => safeTransition("failed"),
        });
        this.ws = ws;
        safeTransition("connecting");
        void ws.start({ eventDispatcher }).catch(() => safeTransition("failed"));
    }
    close() {
        this.closed = true;
        const ws = this.ws;
        this.ws = undefined;
        ws?.close({ force: true });
    }
    /**
     * Side-effect-free upstream app and environment verification for `events/resolve`
     * and `events/collect`. Verifies app credentials via `GET /open-apis/bot/v3/info`
     * without opening a WebSocket or consuming events.
     */
    verifyAppIdentity() {
        if (!this.appId || !this.appSecret) {
            return Promise.reject(new FeishuAuthError("Live Feishu events require FEISHU_APP_ID and FEISHU_APP_SECRET."));
        }
        if (!validatePrincipalId(this.appId)) {
            return Promise.reject(new FeishuIdentityError("FEISHU_APP_ID is invalid."));
        }
        const appId = this.appId;
        this.verifiedApp ??= this.fetchBotOpenId()
            .then((botOpenId) => ({ appId, environment: this.environment, botOpenId }))
            .catch((error) => {
            this.verifiedApp = undefined;
            throw error;
        });
        return this.verifiedApp;
    }
    botOpenId() {
        this.botIdentity ??= this.fetchBotOpenId().catch(() => {
            this.botIdentity = undefined;
            throw new common_1.FeishuError("Could not resolve the Feishu bot open_id.");
        });
        return this.botIdentity;
    }
    async fetchBotOpenId() {
        let raw;
        try {
            raw = await this.api.request({ method: "GET", url: "/open-apis/bot/v3/info" }, this.options);
        }
        catch (error) {
            classifyUpstreamFailure(error);
        }
        const response = (0, common_1.record)(raw);
        const code = response?.code;
        if (typeof code === "number" && code !== 0) {
            if (AUTH_API_CODES.has(code)) {
                throw new FeishuAuthError("Feishu authentication failed.");
            }
            if (PERMISSION_API_CODES.has(code)) {
                throw new FeishuPermissionError("Feishu permission denied.");
            }
            throw new FeishuIdentityError("Could not verify Feishu app identity.");
        }
        const bot = (0, common_1.record)(response?.bot ?? (0, common_1.record)(response?.data)?.bot);
        const id = (0, common_1.nonEmpty)(bot?.open_id);
        if (code !== 0 || !id) {
            throw new FeishuIdentityError("Could not resolve the Feishu bot open_id.");
        }
        return id;
    }
    async send(destination, type, content) {
        const data = { msg_type: type, content, uuid: destination.uuid };
        const result = await apiResult("Feishu message delivery failed.", () => "replyToMessageId" in destination
            ? this.api.im.message.reply({ path: { message_id: destination.replyToMessageId },
                data: { ...data, reply_in_thread: destination.replyInThread } }, this.options)
            : this.api.im.message.create({ params: { receive_id_type: "chat_id" }, data: { ...data, receive_id: destination.chatId } }, this.options));
        const messageId = (0, common_1.nonEmpty)(result.message_id);
        if (!messageId)
            throw new common_1.FeishuError("Feishu did not return a message ID.");
        return { messageId, chatId: (0, common_1.nonEmpty)(result.chat_id) ?? ("chatId" in destination ? destination.chatId : undefined) };
    }
    async upload(path, fileName = (0, node_path_1.basename)(path), fileType = "stream") {
        const file = (0, node_fs_1.createReadStream)(path);
        try {
            const result = await apiResult("Feishu file upload failed.", () => 
            // The generated upload helper drops the API envelope; use the SDK's
            // generic request so upload failures are checked against the API code.
            this.api.request({ method: "POST", url: "/open-apis/im/v1/files",
                headers: { "Content-Type": "multipart/form-data" },
                data: { file_type: fileType, file_name: fileName, file } }, this.options));
            const key = (0, common_1.nonEmpty)(result.file_key);
            if (!key)
                throw new common_1.FeishuError("Feishu did not return a file key.");
            return key;
        }
        finally {
            file.destroy();
        }
    }
    listChats(params) {
        return apiResult("Feishu chat listing failed. Check bot permissions.", () => this.api.im.chat.list({ params }, this.options));
    }
    getChat(id) {
        return apiResult("Feishu chat lookup failed. Check bot access.", () => this.api.im.chat.get({ path: { chat_id: id } }, this.options));
    }
    async getMessage(id) {
        const data = await apiResult("Feishu message lookup failed.", () => this.api.im.message.get({ path: { message_id: id } }, this.options));
        const item = Array.isArray(data.items) ? data.items.map(common_1.record).find((row) => row?.message_id === id) : undefined;
        if (!item)
            throw new common_1.FeishuError("Feishu did not return the requested message.");
        return item;
    }
    listMessages(params) {
        return apiResult("Feishu message history lookup failed.", () => this.api.im.message.list({ params }, this.options));
    }
    messageResource(messageId, key, type) {
        return download(() => this.api.im.messageResource.get({
            path: { message_id: messageId, file_key: key }, params: { type },
        }, this.options));
    }
    driveFile(token) {
        return download(() => this.api.drive.file.download({ path: { file_token: token } }, this.options));
    }
    async wikiDocument(token) {
        const data = await apiResult("Feishu wiki node lookup failed.", () => this.api.wiki.space.getNode({ params: { token } }, this.options));
        const node = (0, common_1.record)(data.node);
        if ((node?.obj_type !== "doc" && node?.obj_type !== "docx") || !isApiId(node.obj_token)) {
            throw new common_1.FeishuError("Feishu wiki node does not reference a supported document.");
        }
        return { type: node.obj_type, token: node.obj_token };
    }
    async exportDocument(type, token, format, subId) {
        // Like the official CLI, fetch Markdown directly instead of starting a Drive export job.
        if (format === "markdown") {
            const data = await apiResult("Feishu Markdown export failed.", () => this.api.request({ method: "POST", url: `/open-apis/docs_ai/v1/documents/${token}/fetch`,
                data: { format: "markdown" } }, this.options));
            const content = (0, common_1.record)(data.document)?.content;
            if (typeof content !== "string")
                throw new common_1.FeishuError("Feishu did not return Markdown content.");
            return node_stream_1.Readable.from([Buffer.from(content, "utf8")]);
        }
        const created = await apiResult("Feishu document export could not be started.", () => this.api.drive.exportTask.create({ data: { type, token, file_extension: format, sub_id: subId } }, this.options));
        if (!isApiId(created.ticket))
            throw new common_1.FeishuError("Feishu did not return an export ticket.");
        const ticket = created.ticket;
        for (let attempt = 0; attempt < 10; attempt++) {
            if (attempt > 0)
                await (0, promises_1.setTimeout)(1_000);
            const data = await apiResult("Feishu document export status lookup failed.", () => this.api.drive.exportTask.get({ path: { ticket }, params: { token } }, this.options));
            const result = (0, common_1.record)(data.result);
            const status = result?.job_status;
            const fileToken = result?.file_token;
            if (status === 0 && isApiId(fileToken)) {
                return download(() => this.api.drive.exportTask.download({ path: { file_token: fileToken } }, this.options));
            }
            if (status !== 0 && status !== 1 && status !== 2)
                throw new common_1.FeishuError("Feishu document export failed.");
        }
        throw new common_1.FeishuError("Feishu document export is still pending; nothing was saved.");
    }
}
exports.FeishuClient = FeishuClient;
function isApiId(value) {
    // The SDK interpolates path parameters without escaping them.
    return typeof value === "string" && /^[A-Za-z0-9_-]{1,256}$/.test(value);
}
async function download(request) {
    try {
        const result = await request();
        const stream = result.getReadableStream();
        const contentType = String(result.headers?.["content-type"] ?? "");
        // JSON error envelopes can arrive with a successful HTTP status.
        if (/[/+]json(?:[;\s]|$)/i.test(contentType) && !result.headers?.["content-disposition"]) {
            stream.destroy();
            throw new Error();
        }
        return stream;
    }
    catch {
        throw new common_1.FeishuError("Feishu attachment download failed.");
    }
}
async function apiResult(message, request) {
    try {
        const response = (0, common_1.record)(await request());
        const data = (0, common_1.record)(response?.data);
        if (response?.code === 0 && data)
            return data;
    }
    catch {
        // SDK errors can include the complete request config (including credentials).
    }
    throw new common_1.FeishuError(message);
}
function parseDomain(raw) {
    try {
        const url = new URL(raw ?? DEFAULT_BASE);
        if (url.username || url.password || url.search || url.hash ||
            !["/", "/open-apis", "/open-apis/"].includes(url.pathname) ||
            (url.protocol !== "https:" && !(url.protocol === "http:" && ["localhost", "127.0.0.1", "[::1]"].includes(url.hostname)))) {
            throw new Error();
        }
        const host = url.host.toLowerCase();
        const schemePrefix = url.protocol === "http:" && url.port === "" ? "http:" : "";
        const environment = `${schemePrefix}${host}`;
        if (!environment || Buffer.byteLength(environment, "utf8") > 128 || /[\s@?#\x00-\x1f\x7f]/.test(environment)) {
            throw new Error();
        }
        return { domain: url.origin, environment };
    }
    catch {
        throw new common_1.FeishuError("FEISHU_API_BASE must be an HTTPS origin or its /open-apis base (HTTP only for localhost tests).");
    }
}
