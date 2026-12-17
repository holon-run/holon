"use strict";
Object.defineProperty(exports, "__esModule", { value: true });
exports.TOOL_BY_NAME = exports.TOOLS = void 0;
exports.callTool = callTool;
const node_path_1 = require("node:path");
const errors_1 = require("./errors");
const events_1 = require("./events");
const files_1 = require("./files");
const ATTACHMENT_DIR_HINT = "default: a plugin-owned directory under the OS temp directory, override with TELEGRAM_ATTACHMENT_DIR";
const chatId = { anyOf: [{ type: "string", minLength: 1 }, { type: "integer" }] };
const messageId = { type: "integer", minimum: 1 };
const parseMode = { enum: ["MarkdownV2", "HTML"] };
const disableNotification = { type: "boolean" };
const messageThreadId = { type: "integer", minimum: 1 };
const replyToMessageId = { type: "integer", minimum: 1 };
exports.TOOLS = [
    {
        name: "send_message",
        description: "Send with the installed Telegram bot. Use chatId, replyToMessageId, and (for forum topics) messageThreadId from the inbound event.",
        inputSchema: {
            type: "object",
            required: ["chatId", "text"],
            additionalProperties: false,
            properties: {
                chatId,
                text: { type: "string", minLength: 1 },
                replyToMessageId,
                messageThreadId,
                parseMode,
                disableNotification,
            },
        },
    },
    {
        name: "edit_message",
        description: "Edit a message the installed bot sent. Telegram rejects edits of other users' messages.",
        inputSchema: {
            type: "object",
            required: ["chatId", "messageId", "text"],
            additionalProperties: false,
            properties: {
                chatId,
                messageId,
                text: { type: "string", minLength: 1 },
                parseMode,
            },
        },
    },
    {
        name: "delete_message",
        description: "Delete a message the installed bot sent, or another message where the bot is an administrator with delete rights.",
        inputSchema: {
            type: "object",
            required: ["chatId", "messageId"],
            additionalProperties: false,
            properties: { chatId, messageId },
        },
    },
    {
        name: "get_chat",
        description: "Read a chat's type, title, username, description, forum flag, and member count when available.",
        inputSchema: {
            type: "object",
            required: ["chatId"],
            additionalProperties: false,
            properties: { chatId },
        },
    },
    {
        name: "set_message_reaction",
        description: "Set an emoji reaction on a message, or clear it by omitting emoji. Bots may set one reaction per message.",
        inputSchema: {
            type: "object",
            required: ["chatId", "messageId"],
            additionalProperties: false,
            properties: {
                chatId,
                messageId,
                emoji: { type: "string", minLength: 1, maxLength: 64 },
                isBig: { type: "boolean" },
            },
        },
    },
    {
        name: "send_document",
        description: `Upload a local file from the attachment directory (${ATTACHMENT_DIR_HINT}) with the installed bot, optionally as a reply.`,
        inputSchema: {
            type: "object",
            required: ["chatId", "filePath"],
            additionalProperties: false,
            properties: {
                chatId,
                filePath: { type: "string", minLength: 1 },
                caption: { type: "string", minLength: 1, maxLength: 1024 },
                replyToMessageId,
                messageThreadId,
                parseMode,
                disableNotification,
            },
        },
    },
    {
        name: "download_file",
        description: `Download a Telegram file by file_id into the attachment directory (${ATTACHMENT_DIR_HINT}). The Bot API caps downloads at 20 MiB.`,
        inputSchema: {
            type: "object",
            required: ["fileId"],
            additionalProperties: false,
            properties: {
                fileId: { type: "string", minLength: 1, maxLength: 512 },
                fileName: { type: "string", minLength: 1, maxLength: 121 },
            },
        },
    },
];
exports.TOOL_BY_NAME = new Map(exports.TOOLS.map((tool) => [tool.name, tool]));
function onlyKeys(tool, args) {
    if (Object.keys(args).some((key) => !Object.hasOwn(tool.inputSchema.properties, key))) {
        throw new errors_1.InvalidParams(`Unsupported ${tool.name} argument.`);
    }
}
function text(value, tool) {
    if (typeof value !== "string" || !value.trim())
        throw new errors_1.InvalidParams(`${tool} requires text.`);
    return value;
}
function parse(value) {
    if (value !== undefined && value !== "MarkdownV2" && value !== "HTML")
        throw new errors_1.InvalidParams("Invalid parseMode.");
    return value;
}
async function callTool(name, args, api, files) {
    const tool = exports.TOOL_BY_NAME.get(name);
    onlyKeys(tool, args);
    switch (name) {
        case "send_message": {
            const { chatId: chat, replyToMessageId: reply, messageThreadId: thread } = args;
            if (!(0, events_1.isChatId)(chat))
                throw new errors_1.InvalidParams("send_message requires a valid chatId.");
            if (reply !== undefined && !(0, events_1.isPositiveId)(reply))
                throw new errors_1.InvalidParams("Invalid replyToMessageId.");
            if (thread !== undefined && !(0, events_1.isPositiveId)(thread))
                throw new errors_1.InvalidParams("Invalid messageThreadId.");
            const mode = parse(args.parseMode);
            if (args.disableNotification !== undefined && typeof args.disableNotification !== "boolean") {
                throw new errors_1.InvalidParams("Invalid disableNotification.");
            }
            return api.sendMessage({
                chat_id: chat,
                text: text(args.text, "send_message"),
                ...(reply === undefined ? {} : { reply_parameters: { message_id: reply, allow_sending_without_reply: false } }),
                ...(thread === undefined ? {} : { message_thread_id: thread }),
                ...(mode === undefined ? {} : { parse_mode: mode }),
                ...(args.disableNotification === undefined ? {} : { disable_notification: args.disableNotification }),
            });
        }
        case "edit_message": {
            const chat = args.chatId;
            if (!(0, events_1.isChatId)(chat))
                throw new errors_1.InvalidParams("edit_message requires a valid chatId.");
            if (!(0, events_1.isPositiveId)(args.messageId))
                throw new errors_1.InvalidParams("edit_message requires a valid messageId.");
            const mode = parse(args.parseMode);
            return api.editMessageText({
                chat_id: chat,
                message_id: args.messageId,
                text: text(args.text, "edit_message"),
                ...(mode === undefined ? {} : { parse_mode: mode }),
            });
        }
        case "delete_message": {
            const chat = args.chatId;
            if (!(0, events_1.isChatId)(chat))
                throw new errors_1.InvalidParams("delete_message requires a valid chatId.");
            if (!(0, events_1.isPositiveId)(args.messageId))
                throw new errors_1.InvalidParams("delete_message requires a valid messageId.");
            return api.deleteMessage(chat, args.messageId);
        }
        case "get_chat": {
            if (!(0, events_1.isChatId)(args.chatId))
                throw new errors_1.InvalidParams("get_chat requires a valid chatId.");
            return api.getChat(args.chatId);
        }
        case "set_message_reaction": {
            const chat = args.chatId;
            if (!(0, events_1.isChatId)(chat))
                throw new errors_1.InvalidParams("set_message_reaction requires a valid chatId.");
            if (!(0, events_1.isPositiveId)(args.messageId))
                throw new errors_1.InvalidParams("set_message_reaction requires a valid messageId.");
            const emoji = args.emoji;
            if (emoji !== undefined && (typeof emoji !== "string" || !emoji.trim() || emoji.length > 64)) {
                throw new errors_1.InvalidParams("Invalid emoji.");
            }
            if (args.isBig !== undefined && typeof args.isBig !== "boolean")
                throw new errors_1.InvalidParams("Invalid isBig.");
            const result = await api.setMessageReaction({
                chat_id: chat,
                message_id: args.messageId,
                reaction: emoji === undefined ? [] : [{ type: "emoji", emoji }],
                ...(args.isBig === undefined ? {} : { is_big: args.isBig }),
            });
            return { ...result, reactions: emoji === undefined ? [] : [emoji] };
        }
        case "send_document": {
            const chat = args.chatId;
            if (!(0, events_1.isChatId)(chat))
                throw new errors_1.InvalidParams("send_document requires a valid chatId.");
            if (typeof args.filePath !== "string" || !args.filePath.trim())
                throw new errors_1.InvalidParams("send_document requires filePath.");
            const caption = args.caption;
            if (caption !== undefined && (typeof caption !== "string" || !caption.trim() || caption.length > 1024)) {
                throw new errors_1.InvalidParams("Invalid caption.");
            }
            if (args.replyToMessageId !== undefined && !(0, events_1.isPositiveId)(args.replyToMessageId))
                throw new errors_1.InvalidParams("Invalid replyToMessageId.");
            if (args.messageThreadId !== undefined && !(0, events_1.isPositiveId)(args.messageThreadId))
                throw new errors_1.InvalidParams("Invalid messageThreadId.");
            const mode = parse(args.parseMode);
            if (args.disableNotification !== undefined && typeof args.disableNotification !== "boolean") {
                throw new errors_1.InvalidParams("Invalid disableNotification.");
            }
            const file = await files.uploadPath(args.filePath);
            return {
                ...await api.sendDocument(file, {
                    chat_id: chat,
                    ...(caption === undefined ? {} : { caption }),
                    ...(args.replyToMessageId === undefined ? {} : {
                        reply_parameters: { message_id: args.replyToMessageId, allow_sending_without_reply: false },
                    }),
                    ...(args.messageThreadId === undefined ? {} : { message_thread_id: args.messageThreadId }),
                    ...(mode === undefined ? {} : { parse_mode: mode }),
                    ...(args.disableNotification === undefined ? {} : { disable_notification: args.disableNotification }),
                }),
                fileName: (0, node_path_1.basename)(file),
            };
        }
        case "download_file": {
            if (typeof args.fileId !== "string" || !args.fileId.trim() || args.fileId.length > 512) {
                throw new errors_1.InvalidParams("download_file requires fileId.");
            }
            if (args.fileName !== undefined && (typeof args.fileName !== "string" || !(0, files_1.isSafeFileName)(args.fileName))) {
                throw new errors_1.InvalidParams("Invalid fileName.");
            }
            await files.checkDownloadDirectory();
            const remote = await api.getFile(args.fileId);
            const bytes = await api.downloadFile(String(remote.filePath));
            const path = await files.save(args.fileName, String(remote.filePath), bytes);
            return {
                path,
                size: bytes.byteLength,
                fileId: args.fileId,
                ...(typeof remote.fileUniqueId === "string" ? { fileUniqueId: remote.fileUniqueId } : {}),
            };
        }
    }
}
