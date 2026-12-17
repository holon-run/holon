"use strict";
Object.defineProperty(exports, "__esModule", { value: true });
exports.queryTools = void 0;
exports.callQuery = callQuery;
const node_crypto_1 = require("node:crypto");
const node_fs_1 = require("node:fs");
const promises_1 = require("node:fs/promises");
const node_path_1 = require("node:path");
const node_stream_1 = require("node:stream");
const promises_2 = require("node:stream/promises");
const common_1 = require("./common");
const feishu_1 = require("./feishu");
const text = { type: "string", minLength: 1 };
const windowSize = { type: "integer", minimum: 0, maximum: 50 };
const formats = ["original", "markdown", "xlsx", "csv", "base"];
const page = { limit: { type: "integer", minimum: 1, maximum: 50, default: 20 }, pageToken: text };
const readOnly = { readOnlyHint: true, openWorldHint: true };
exports.queryTools = [
    {
        name: "list_chats", description: "List one page of groups joined by the bot.", annotations: readOnly,
        inputSchema: { type: "object", properties: page, additionalProperties: false },
    },
    {
        name: "search_chats", description: "Filter one page of joined groups. Follow hasMore even on empty pages; disambiguate by chatId.",
        annotations: readOnly,
        inputSchema: { type: "object", properties: { query: text, ...page }, required: ["query"], additionalProperties: false },
    },
    {
        name: "get_chat", description: "Look up bot-visible details for a chat ID.", annotations: readOnly,
        inputSchema: { type: "object", properties: { chatId: text }, required: ["chatId"], additionalProperties: false },
    },
    {
        name: "list_recent_messages", description: "Read a chat history page newest first, optionally before a Unix time in seconds.",
        annotations: readOnly,
        inputSchema: { type: "object", properties: { chatId: text, before: { type: "string", pattern: "^[0-9]{1,10}$" }, ...page },
            required: ["chatId"], additionalProperties: false },
    },
    {
        name: "get_message_context", description: "Fetch a message, nearby chat history and bounded thread history.",
        inputSchema: { type: "object", properties: { messageId: text, windowBefore: windowSize, windowAfter: windowSize },
            required: ["messageId"], additionalProperties: false },
    },
    {
        name: "list_message_attachments", description: "List Feishu message resources and cloud document references. Links are not fetched.",
        inputSchema: { type: "object", properties: { messageId: text }, required: ["messageId"], additionalProperties: false },
    },
    {
        name: "save_attachment", description: "Save a listed attachment inside FEISHU_ATTACHMENT_DIR or export it to Markdown, XLSX, CSV or Base (bitable only).",
        inputSchema: { type: "object", properties: {
                messageId: text, attachmentId: text, outputPath: text, outputDir: text,
                format: { type: "string", enum: formats }, subId: text, overwrite: { type: "boolean" },
            }, required: ["messageId", "attachmentId"],
            oneOf: [{ required: ["outputPath"] }, { required: ["outputDir"] }], additionalProperties: false },
    },
];
function messageIdArg(args) {
    const id = args.messageId;
    if (!(0, feishu_1.isApiId)(id))
        throw new common_1.InvalidParams("Invalid messageId.");
    return id;
}
async function callQuery(name, args, api, root) {
    switch (name) {
        case "list_chats":
        case "search_chats": {
            const search = name === "search_chats";
            (0, common_1.onlyKeys)(args, search ? ["query", "limit", "pageToken"] : ["limit", "pageToken"]);
            const query = search ? (0, common_1.stringArg)(args, "query", true).trim().toLowerCase() : undefined;
            // Filter the entire joined-chat page locally; never discard matches before advancing the token.
            const data = await api.listChats(pageArgs(args));
            const chats = rows(data).flatMap((row) => (0, feishu_1.isApiId)(row.chat_id) ? [chatInfo(row, row.chat_id)] : [])
                .filter((chat) => !query || [chat.chatId, chat.name, chat.description, chat.type]
                .some((field) => field?.toLowerCase().includes(query)));
            return { chats, ...pageResult(data) };
        }
        case "get_chat": {
            (0, common_1.onlyKeys)(args, ["chatId"]);
            const chatId = chatIdArg(args);
            return { chat: chatInfo(await api.getChat(chatId), chatId) };
        }
        case "list_recent_messages": {
            (0, common_1.onlyKeys)(args, ["chatId", "before", "limit", "pageToken"]);
            const chatId = chatIdArg(args);
            const before = (0, common_1.stringArg)(args, "before");
            if (before && !/^[0-9]{1,10}$/.test(before))
                throw new common_1.InvalidParams("before must be a Unix time in seconds.");
            const data = await api.listMessages({ container_id_type: "chat", container_id: chatId,
                sort_type: "ByCreateTimeDesc", ...(before ? { end_time: before } : {}), ...pageArgs(args) });
            return { chatId, messages: rows(data), ...pageResult(data) };
        }
        case "get_message_context":
            (0, common_1.onlyKeys)(args, ["messageId", "windowBefore", "windowAfter"]);
            return context(api, messageIdArg(args), windowArg(args.windowBefore), windowArg(args.windowAfter));
        case "list_message_attachments": {
            (0, common_1.onlyKeys)(args, ["messageId"]);
            const id = messageIdArg(args);
            return { messageId: id, attachments: attachments(await api.getMessage(id), id), warnings: [] };
        }
        case "save_attachment":
            return saveAttachment(api, messageIdArg(args), args, root);
        default:
            throw new common_1.InvalidParams("Unknown Feishu tool.");
    }
}
function chatIdArg(args) {
    if (!(0, feishu_1.isApiId)(args.chatId))
        throw new common_1.InvalidParams("Invalid chatId.");
    return args.chatId;
}
function chatInfo(row, chatId) {
    return { chatId, name: (0, common_1.nonEmpty)(row.name), description: (0, common_1.nonEmpty)(row.description),
        type: (0, common_1.nonEmpty)(row.chat_type) ?? (0, common_1.nonEmpty)(row.chat_mode), status: (0, common_1.nonEmpty)(row.chat_status),
        userCount: (0, common_1.nonEmpty)(row.user_count), external: typeof row.external === "boolean" ? row.external : undefined };
}
function pageArgs(args) {
    const token = (0, common_1.stringArg)(args, "pageToken");
    return { page_size: (0, common_1.intArg)(args.limit, "limit", 20, 50), ...(token ? { page_token: token } : {}) };
}
function pageResult(data) {
    const pageToken = (0, common_1.nonEmpty)(data.page_token);
    if (data.has_more === true && !pageToken)
        throw new common_1.FeishuError("Feishu omitted the next page token.");
    return data.has_more !== false && pageToken ? { hasMore: true, pageToken } : { hasMore: false };
}
function windowArg(value) {
    if (value === undefined)
        return 5;
    if (typeof value !== "number" || !Number.isInteger(value) || value < 0 || value > windowSize.maximum) {
        throw new common_1.InvalidParams(`Window sizes must be integers from 0 to ${windowSize.maximum}.`);
    }
    return value;
}
function rows(data) {
    return Array.isArray(data.items) ? data.items.map(common_1.record).filter((row) => !!row) : [];
}
function timestamp(row) {
    const value = Number(row.create_time);
    return Number.isSafeInteger(value) && value > 0 ? value : NaN;
}
async function context(api, id, before, after) {
    const anchorMessage = await api.getMessage(id);
    const warnings = [];
    const timestampMs = timestamp(anchorMessage);
    const chatId = (0, common_1.nonEmpty)(anchorMessage.chat_id);
    let chatWindowMessages = [];
    let threadMessages = [];
    if (before || after) {
        if (!chatId || !Number.isFinite(timestampMs)) {
            warnings.push({ code: "chat_window_unavailable", message: "The anchor has no chat ID or creation time." });
        }
        else {
            const second = Math.floor(timestampMs / 1000);
            async function side(limit, earlier) {
                if (!limit)
                    return [];
                try {
                    // Feishu's time filters use whole seconds; filter the boundary again in milliseconds.
                    const data = await api.listMessages({ container_id_type: "chat", container_id: chatId,
                        sort_type: earlier ? "ByCreateTimeDesc" : "ByCreateTimeAsc",
                        ...(earlier ? { end_time: String(second + 1) } : { start_time: String(second) }),
                        page_size: 50 });
                    const matched = rows(data).filter((row) => row.message_id && row.message_id !== id &&
                        (earlier ? timestamp(row) <= timestampMs : timestamp(row) > timestampMs));
                    if (matched.length < limit && data.has_more === true) {
                        warnings.push({ code: "chat_window_truncated", message: "The history page was exhausted at the anchor boundary." });
                    }
                    return matched.slice(0, limit);
                }
                catch {
                    warnings.push({ code: "chat_window_unavailable", message: "Could not read one side of the chat window." });
                    return [];
                }
            }
            const previous = await side(before, true);
            const following = await side(after, false);
            chatWindowMessages = [...previous.reverse(), ...following];
        }
    }
    const threadId = (0, common_1.nonEmpty)(anchorMessage.thread_id);
    if (threadId) {
        try {
            const data = await api.listMessages({ container_id_type: "thread", container_id: threadId,
                sort_type: "ByCreateTimeDesc", page_size: 50 });
            threadMessages = rows(data).reverse();
            if (data.has_more === true)
                warnings.push({ code: "thread_truncated", message: "Only the latest thread page was read." });
        }
        catch {
            warnings.push({ code: "thread_unavailable", message: "Could not read Feishu thread history." });
        }
    }
    return { anchorMessage, chatWindowMessages, threadMessages, warnings };
}
const linkKinds = new Map([
    ["doc", "doc"], ["docx", "docx"], ["wiki", "wiki"], ["sheets", "sheet"], ["sheet", "sheet"],
    ["base", "bitable"], ["bitable", "bitable"], ["file", "drive_file"],
]);
function attachments(message, id) {
    const all = new Map();
    const content = (0, common_1.record)(message.body)?.content;
    if (typeof content !== "string")
        return [];
    let parsed;
    try {
        parsed = JSON.parse(content);
    }
    catch {
        parsed = content;
    }
    function key(kind, ref) {
        return `att_${(0, node_crypto_1.createHash)("sha256").update(JSON.stringify([id, kind, ref])).digest("hex").slice(0, 20)}`;
    }
    function addResource(kind, ref, name) {
        if (!(0, feishu_1.isApiId)(ref))
            return;
        const attachmentId = key(kind, ref);
        if (!all.has(attachmentId))
            all.set(attachmentId, { attachmentId, kind, fileKey: ref, name, messageId: id });
    }
    const queue = [parsed];
    for (let i = 0; i < queue.length; i++) {
        const node = queue[i];
        if (typeof node === "string") {
            for (const match of node.matchAll(/https:\/\/[^\s"'<>]+/g)) {
                try {
                    const url = new URL(match[0].replace(/[),.;，。]+$/, ""));
                    if (url.username || url.password || !/(^|\.)(feishu\.cn|larksuite\.com)$/i.test(url.hostname))
                        continue;
                    const [, section, token] = url.pathname.split("/");
                    const kind = linkKinds.get(section);
                    if (!kind || !(0, feishu_1.isApiId)(token))
                        continue;
                    const attachmentId = key(kind, token);
                    if (!all.has(attachmentId))
                        all.set(attachmentId, {
                            attachmentId, kind, token, name: token, url: url.href, messageId: id,
                        });
                }
                catch {
                    // Invalid or non-Feishu URL.
                }
            }
        }
        else if (Array.isArray(node)) {
            for (const value of node)
                queue.push(value);
        }
        else {
            const fields = (0, common_1.record)(node);
            if (!fields)
                continue;
            addResource("image", fields.image_key);
            addResource("file", fields.file_key, (0, common_1.nonEmpty)(fields.file_name));
            for (const value of Object.values(fields))
                queue.push(value);
        }
    }
    return [...all.values()];
}
async function saveAttachment(api, id, args, root) {
    (0, common_1.onlyKeys)(args, ["messageId", "attachmentId", "outputPath", "outputDir", "format", "subId", "overwrite"]);
    const attachmentId = (0, common_1.stringArg)(args, "attachmentId", true);
    const path = (0, common_1.stringArg)(args, "outputPath");
    const dir = (0, common_1.stringArg)(args, "outputDir");
    if ((!path && !dir) || (path && dir))
        throw new common_1.InvalidParams("Provide exactly one of outputPath and outputDir.");
    const subId = (0, common_1.stringArg)(args, "subId");
    const overwrite = args.overwrite ?? false;
    if (typeof overwrite !== "boolean")
        throw new common_1.InvalidParams("overwrite must be boolean.");
    const requested = args.format;
    if (requested !== undefined && !formats.some((value) => value === requested))
        throw new common_1.InvalidParams("Invalid format.");
    const attachment = attachments(await api.getMessage(id), id).find((item) => item.attachmentId === attachmentId);
    if (!attachment)
        throw new common_1.FeishuError("Attachment was not found on the requested message.");
    const kind = attachment.kind;
    const supported = kind === "bitable" ? ["xlsx", "csv", "base"] : kind === "sheet" ? ["xlsx", "csv"] :
        kind === "doc" || kind === "docx" || kind === "wiki" ? ["markdown"] : ["original"];
    const format = (requested ?? supported[0]);
    if (!supported.includes(format))
        throw new common_1.InvalidParams("That format is not supported for this attachment.");
    if (format === "csv" ? !subId : !!subId) {
        throw new common_1.InvalidParams("CSV requires subId; other formats do not accept it.");
    }
    const target = await outputPath(root, path ?? (0, node_path_1.join)(dir, defaultFileName(attachment, format)));
    await writeAttachment(target, overwrite, async () => {
        if ("fileKey" in attachment)
            return api.messageResource(id, attachment.fileKey, attachment.kind);
        if (attachment.kind === "drive_file")
            return api.driveFile(attachment.token);
        const resolved = attachment.kind === "wiki" ? await api.wikiDocument(attachment.token) :
            { type: attachment.kind, token: attachment.token };
        return api.exportDocument(resolved.type, resolved.token, format, subId);
    });
    return { attachmentId, kind, messageId: id, path: target, format };
}
function defaultFileName(attachment, format) {
    let name = (attachment.name ?? ("fileKey" in attachment ? attachment.fileKey : attachment.token))
        .replace(/[/\\:\x00-\x1f\x7f]/g, "_").replace(/^\.+/, "").trim().slice(0, 80);
    if (!name || name === "." || name === "..")
        name = attachment.attachmentId;
    if (format === "original")
        return name;
    return `${name}.${format === "markdown" ? "md" : format}`;
}
function within(root, path, allowRoot = false) {
    const rel = (0, node_path_1.relative)(root, path);
    return (allowRoot || !!rel) && rel !== ".." && !rel.startsWith(`..${node_path_1.sep}`) && !(0, node_path_1.isAbsolute)(rel);
}
async function outputPath(root, input) {
    if (!root || !(0, node_path_1.isAbsolute)(root))
        throw new common_1.InvalidParams("Local files require an absolute FEISHU_ATTACHMENT_DIR.");
    try {
        const base = await (0, promises_1.realpath)(root);
        const requested = (0, node_path_1.resolve)(root, input);
        if (!within((0, node_path_1.resolve)(root), requested) || input.includes("\0"))
            throw new Error();
        const parent = await (0, promises_1.realpath)((0, node_path_1.dirname)(requested));
        if (!within(base, parent, true) || !(await (0, promises_1.stat)(parent)).isDirectory())
            throw new Error();
        return (0, node_path_1.join)(parent, (0, node_path_1.basename)(requested));
    }
    catch {
        throw new common_1.InvalidParams("Output must have an existing parent directory inside FEISHU_ATTACHMENT_DIR.");
    }
}
async function writeAttachment(target, overwrite, getStream) {
    let staging;
    try {
        const existing = await (0, promises_1.lstat)(target).catch((error) => {
            if (error.code !== "ENOENT")
                throw error;
            return undefined;
        });
        if (existing && (!overwrite || !existing.isFile())) {
            throw new common_1.InvalidParams("Output exists; only regular files can be replaced with overwrite.");
        }
        staging = await (0, promises_1.mkdtemp)((0, node_path_1.join)((0, node_path_1.dirname)(target), ".feishu-"));
        const temp = (0, node_path_1.join)(staging, "download");
        let bytes = 0;
        const limit = new node_stream_1.Transform({
            transform(chunk, _encoding, callback) {
                bytes += chunk.length;
                callback(bytes > 100 * 1024 * 1024 ? new common_1.FeishuError("Feishu download exceeds 100 MiB.") : null, chunk);
            },
        });
        await (0, promises_2.pipeline)(await getStream(), limit, (0, node_fs_1.createWriteStream)(temp, { flags: "wx", mode: 0o600 }));
        // Atomically publish without following an output symlink or truncating a file in place.
        if (overwrite)
            await (0, promises_1.rename)(temp, target);
        else
            await (0, promises_1.link)(temp, target);
    }
    catch (error) {
        if (error instanceof common_1.FeishuError || error instanceof common_1.InvalidParams)
            throw error;
        throw new common_1.FeishuError("Feishu attachment could not be saved.");
    }
    finally {
        if (staging)
            await (0, promises_1.rm)(staging, { recursive: true, force: true }).catch(() => undefined);
    }
}
