"use strict";
Object.defineProperty(exports, "__esModule", { value: true });
exports.TelegramBotApi = exports.GetUpdatesConflictError = exports.BotApiHttpError = exports.BotApiIdentityError = exports.BotApiTransportError = exports.BotApiAuthError = exports.BotApiError = exports.MAX_RETRY_AFTER_MS = exports.MAX_DOWNLOAD_BYTES = void 0;
exports.record = record;
const node_crypto_1 = require("node:crypto");
const node_fs_1 = require("node:fs");
const node_path_1 = require("node:path");
const promises_1 = require("node:timers/promises");
const REQUEST_TIMEOUT_MS = 10_000;
const TRANSFER_TIMEOUT_MS = 120_000;
exports.MAX_DOWNLOAD_BYTES = 20 * 1024 * 1024;
exports.MAX_RETRY_AFTER_MS = 600_000;
const POLL_CONFLICT_DELAYS_MS = [1_000, 2_000];
function record(value) {
    return value !== null && typeof value === "object" && !Array.isArray(value) ? value : undefined;
}
class BotApiError extends Error {
    status;
    constructor(message, status) {
        super(message);
        this.status = status;
    }
}
exports.BotApiError = BotApiError;
class BotApiAuthError extends BotApiError {
    constructor(message, status) {
        super(message, status);
    }
}
exports.BotApiAuthError = BotApiAuthError;
class BotApiTransportError extends BotApiError {
    constructor(message) {
        super(message);
    }
}
exports.BotApiTransportError = BotApiTransportError;
class BotApiIdentityError extends BotApiError {
    constructor(message) {
        super(message);
    }
}
exports.BotApiIdentityError = BotApiIdentityError;
class BotApiHttpError extends BotApiError {
    method;
    retryAfterMs;
    constructor(method, status, retryAfterMs) {
        super(`Telegram ${method} failed (HTTP ${status}).`, status);
        this.method = method;
        this.retryAfterMs = retryAfterMs;
    }
}
exports.BotApiHttpError = BotApiHttpError;
/** Raised only when the last getUpdates attempt still received HTTP 409. */
class GetUpdatesConflictError extends BotApiHttpError {
    constructor() {
        super("getUpdates", 409);
    }
}
exports.GetUpdatesConflictError = GetUpdatesConflictError;
function parseRetryAfterMs(header) {
    if (!header)
        return undefined;
    const trimmed = header.trim();
    if (!/^\d+$/.test(trimmed))
        return undefined;
    const seconds = Number(trimmed);
    if (!Number.isSafeInteger(seconds) || seconds < 0)
        return undefined;
    return Math.min(seconds * 1000, exports.MAX_RETRY_AFTER_MS);
}
function normalizeEnvironment(base) {
    const host = base.host.toLowerCase();
    const path = base.pathname.replace(/\/+$/, "");
    const schemePrefix = base.protocol === "http:" && base.port === "" ? "http:" : "";
    const environment = `${schemePrefix}${host}${path}`;
    if (!environment || Buffer.byteLength(environment, "utf8") > 128 || /[\s@?#\x00-\x1f\x7f]/.test(environment)) {
        throw new BotApiError("TELEGRAM_API_BASE is invalid.");
    }
    return environment;
}
/** Standalone Bot API adapter, derived from src/sources/telegram.ts. Never expose upstream error text. */
class TelegramBotApi {
    transport;
    botId;
    environment;
    scope;
    authScope;
    env;
    #base;
    #token;
    constructor(env = process.env, transport = fetch) {
        this.transport = transport;
        this.env = env;
        const token = env.TELEGRAM_BOT_TOKEN;
        const match = token?.match(/^([1-9]\d*):[A-Za-z0-9_-]+$/);
        if (!token || !match) {
            throw new BotApiAuthError("TELEGRAM_BOT_TOKEN is missing or invalid.");
        }
        this.botId = match[1];
        this.#token = token;
        try {
            const base = new URL(env.TELEGRAM_API_BASE ?? "https://api.telegram.org");
            if (!["http:", "https:"].includes(base.protocol) || base.username || base.password || base.search || base.hash) {
                throw new Error();
            }
            this.#base = base.href.replace(/\/+$/, "");
            this.environment = normalizeEnvironment(base);
        }
        catch {
            throw new BotApiError("TELEGRAM_API_BASE is invalid.");
        }
        this.scope = (0, node_crypto_1.createHash)("sha256").update(JSON.stringify([this.#base, this.botId])).digest("base64url");
        this.authScope = (0, node_crypto_1.createHash)("sha256").update(JSON.stringify([this.#base, this.#token])).digest("base64url");
    }
    async #post(method, body, contentType, signal) {
        let response;
        try {
            response = await this.transport(`${this.#base}/bot${this.#token}/${method}`, {
                method: "POST",
                ...(contentType === undefined ? {} : { headers: { "content-type": contentType } }),
                body,
                redirect: "error",
                signal,
            });
        }
        catch {
            throw new BotApiTransportError(`Telegram ${method} transport failed.`);
        }
        if (!response.ok) {
            const retryAfterMs = response.status === 429 ? parseRetryAfterMs(response.headers.get("retry-after")) : undefined;
            await response.body?.cancel().catch(() => undefined);
            throw new BotApiHttpError(method, response.status, retryAfterMs);
        }
        let result;
        try {
            result = record(await response.json());
        }
        catch {
            throw new BotApiError(`Telegram ${method} returned invalid JSON.`);
        }
        if (result?.ok !== true) {
            throw new BotApiError(`Telegram ${method} was rejected.`);
        }
        return result.result;
    }
    async #request(method, body, signal = AbortSignal.timeout(REQUEST_TIMEOUT_MS)) {
        return this.#post(method, JSON.stringify(body), "application/json", signal);
    }
    /** Side-effect-free upstream identity verification against Telegram Bot API `getMe`. */
    async getMe() {
        let raw;
        try {
            raw = await this.#request("getMe", {});
        }
        catch (error) {
            if (error instanceof BotApiHttpError || error instanceof BotApiTransportError) {
                throw error;
            }
            throw new BotApiIdentityError("Telegram getMe did not return a verified bot identity.");
        }
        const result = record(raw);
        const id = result?.id;
        if (!result || result.is_bot !== true || typeof id !== "number" || !Number.isSafeInteger(id) || id <= 0) {
            throw new BotApiIdentityError("Telegram getMe returned an invalid bot identity.");
        }
        const username = typeof result.username === "string" && /^[A-Za-z0-9_]+$/.test(result.username)
            ? result.username.toLowerCase()
            : undefined;
        return {
            id: String(id),
            ...(username === undefined ? {} : { username }),
        };
    }
    async getUpdates(offset, limit, allowedUpdates, options) {
        const body = {
            ...(offset === undefined ? {} : { offset }),
            limit,
            timeout: 0,
            // An omitted value reuses the previous server-side selection, including a legacy poller's.
            allowed_updates: allowedUpdates,
        };
        const conflictDelays = options?.conflictDelaysMs ?? POLL_CONFLICT_DELAYS_MS;
        const signal = AbortSignal.timeout(REQUEST_TIMEOUT_MS);
        let result;
        for (let attempt = 0;; attempt++) {
            try {
                result = await this.#request("getUpdates", body, signal);
                break;
            }
            catch (error) {
                if (!(error instanceof BotApiHttpError) || error.method !== "getUpdates" || error.status !== 409)
                    throw error;
                const delay = conflictDelays[attempt];
                if (delay === undefined) {
                    if (signal.aborted)
                        throw error;
                    throw new GetUpdatesConflictError();
                }
                // A previous request may still be active upstream after a local abort. Keep the same
                // offset and deadline; an abort during backoff is not an exhausted retry sequence.
                await (0, promises_1.setTimeout)(delay, undefined, { signal }).catch(() => { throw error; });
                if (signal.aborted)
                    throw error;
            }
        }
        if (!Array.isArray(result) || !result.every((item) => record(item))) {
            throw new BotApiError("Telegram getUpdates returned an invalid batch.");
        }
        return result;
    }
    async sendMessage(body) {
        const result = record(await this.#request("sendMessage", body));
        if (!result || !Number.isSafeInteger(result.message_id)) {
            throw new BotApiError("Telegram sendMessage returned an invalid message acknowledgement.");
        }
        return {
            chatId: record(result.chat)?.id ?? body.chat_id,
            messageId: result.message_id,
            ...(Number.isSafeInteger(result.message_thread_id) ? { messageThreadId: result.message_thread_id } : {}),
        };
    }
    async editMessageText(body) {
        const result = record(await this.#request("editMessageText", body));
        if (!result || !Number.isSafeInteger(result.message_id)) {
            throw new BotApiError("Telegram editMessageText returned an invalid message acknowledgement.");
        }
        return { chatId: record(result.chat)?.id ?? body.chat_id, messageId: result.message_id };
    }
    async deleteMessage(chatId, messageId) {
        if (await this.#request("deleteMessage", { chat_id: chatId, message_id: messageId }) !== true) {
            throw new BotApiError("Telegram deleteMessage was rejected.");
        }
        return { chatId, messageId, deleted: true };
    }
    async getChat(chatId) {
        const result = record(await this.#request("getChat", { chat_id: chatId }));
        const id = result?.id;
        if (!result || typeof id !== "number" || !Number.isSafeInteger(id))
            throw new BotApiError("Telegram getChat returned an invalid chat.");
        const summary = { chatId: id };
        const copy = (from, to) => {
            if (result[from] !== undefined)
                summary[to] = result[from];
        };
        copy("type", "type");
        copy("title", "title");
        copy("username", "username");
        copy("first_name", "firstName");
        copy("last_name", "lastName");
        copy("description", "description");
        if (typeof result.is_forum === "boolean")
            summary.isForum = result.is_forum;
        try {
            // Use the resolved ID so the count refers to the same chat even if a username changes.
            const count = await this.#request("getChatMemberCount", { chat_id: id });
            if (typeof count === "number" && Number.isSafeInteger(count) && count >= 0)
                summary.memberCount = count;
        }
        catch (error) {
            // The count is optional; a Bot API failure must not discard the chat details.
            if (!(error instanceof BotApiError))
                throw error;
        }
        return summary;
    }
    async setMessageReaction(body) {
        if (await this.#request("setMessageReaction", body) !== true) {
            throw new BotApiError("Telegram setMessageReaction was rejected.");
        }
        return { chatId: body.chat_id, messageId: body.message_id };
    }
    async sendDocument(filePath, body) {
        const form = new FormData();
        for (const [key, value] of Object.entries(body)) {
            if (value === undefined)
                continue;
            form.set(key, typeof value === "string" ? value : JSON.stringify(value));
        }
        let blob;
        try {
            blob = await (0, node_fs_1.openAsBlob)(filePath);
        }
        catch {
            throw new BotApiError("Telegram sendDocument could not read the attachment.");
        }
        form.set("document", blob, (0, node_path_1.basename)(filePath));
        const result = record(await this.#post("sendDocument", form, undefined, AbortSignal.timeout(TRANSFER_TIMEOUT_MS)));
        if (!result || !Number.isSafeInteger(result.message_id)) {
            throw new BotApiError("Telegram sendDocument returned an invalid message acknowledgement.");
        }
        const document = record(result.document);
        return {
            chatId: record(result.chat)?.id ?? body.chat_id,
            messageId: result.message_id,
            ...(Number.isSafeInteger(result.message_thread_id) ? { messageThreadId: result.message_thread_id } : {}),
            ...(typeof document?.file_id === "string" ? { documentFileId: document.file_id } : {}),
        };
    }
    async getFile(fileId) {
        const result = record(await this.#request("getFile", { file_id: fileId }));
        const filePath = result?.file_path;
        if (typeof filePath !== "string" || !safeRemotePath(filePath)) {
            throw new BotApiError("Telegram getFile returned an invalid file path.");
        }
        const details = { fileId, filePath };
        const uniqueId = result?.file_unique_id;
        const size = result?.file_size;
        if (typeof uniqueId === "string")
            details.fileUniqueId = uniqueId;
        if (Number.isSafeInteger(size))
            details.fileSize = size;
        return details;
    }
    async downloadFile(filePath) {
        if (!safeRemotePath(filePath))
            throw new BotApiError("Telegram file path is invalid.");
        let response;
        try {
            response = await this.transport(`${this.#base}/file/bot${this.#token}/${filePath}`, {
                method: "GET",
                redirect: "error",
                signal: AbortSignal.timeout(TRANSFER_TIMEOUT_MS),
            });
        }
        catch {
            throw new BotApiTransportError("Telegram file download transport failed.");
        }
        if (!response.ok) {
            await response.body?.cancel().catch(() => undefined);
            throw new BotApiError(`Telegram file download failed (HTTP ${response.status}).`, response.status);
        }
        const declared = Number(response.headers.get("content-length"));
        if (Number.isFinite(declared) && declared > exports.MAX_DOWNLOAD_BYTES) {
            await response.body?.cancel().catch(() => undefined);
            throw new BotApiError("Telegram file download exceeded the 20 MiB limit.");
        }
        let bytes;
        try {
            bytes = await response.arrayBuffer();
        }
        catch {
            throw new BotApiTransportError("Telegram file download failed.");
        }
        if (bytes.byteLength > exports.MAX_DOWNLOAD_BYTES)
            throw new BotApiError("Telegram file download exceeded the 20 MiB limit.");
        return new Uint8Array(bytes);
    }
}
exports.TelegramBotApi = TelegramBotApi;
function safeRemotePath(filePath) {
    // Telegram returns a server-relative path. Reject anything that could escape the file
    // endpoint when interpolated into its URL.
    return filePath.length > 0 && filePath.length <= 256 && !filePath.startsWith("/") && !filePath.includes("\\") &&
        filePath.split("/").every((segment) => segment.length > 0 && segment !== "." && segment !== "..");
}
