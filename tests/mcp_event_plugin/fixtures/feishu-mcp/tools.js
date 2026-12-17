"use strict";
Object.defineProperty(exports, "__esModule", { value: true });
exports.outboundTools = void 0;
exports.callOutbound = callOutbound;
const promises_1 = require("node:fs/promises");
const node_path_1 = require("node:path");
const common_1 = require("./common");
const feishu_1 = require("./feishu");
const text = { type: "string", minLength: 1 };
const destination = { chatId: text, replyToMessageId: text, replyInThread: { type: "boolean" }, uuid: text };
const exactlyOneDestination = [{ required: ["chatId"], not: { anyOf: [{ required: ["replyInThread"] }, { required: ["replyToMessageId"] }] } },
    { required: ["replyToMessageId"], not: { required: ["chatId"] } }];
exports.outboundTools = [
    {
        name: "send_text", description: "Send text to a chat or reply to an existing message. Provide exactly one destination.",
        inputSchema: { type: "object", properties: { ...destination, text }, required: ["text"], oneOf: exactlyOneDestination, additionalProperties: false },
    },
    {
        name: "send_post", description: "Send a localized Feishu post object to a chat or as a reply (for example, { en_us: { title, content } }).",
        inputSchema: { type: "object", properties: { ...destination, post: { type: "object", minProperties: 1 } }, required: ["post"], oneOf: exactlyOneDestination, additionalProperties: false },
    },
    {
        name: "send_file", description: "Send an existing fileKey or upload a local file from the host-configured attachment directory and send it.",
        inputSchema: {
            type: "object", properties: { ...destination, fileKey: text, filePath: text,
                fileName: text, fileType: { type: "string", enum: feishu_1.uploadTypes } }, additionalProperties: false,
            allOf: [{ oneOf: exactlyOneDestination }, { oneOf: [
                        { required: ["fileKey"], not: { anyOf: [{ required: ["filePath"] }, { required: ["fileName"] }, { required: ["fileType"] }] } },
                        { required: ["filePath"], not: { required: ["fileKey"] } },
                    ] }],
        },
    },
];
async function callOutbound(name, args, api, root) {
    const keys = Object.keys(destination);
    const chatId = (0, common_1.stringArg)(args, "chatId");
    const replyToMessageId = (0, common_1.stringArg)(args, "replyToMessageId");
    if (replyToMessageId && !/^[A-Za-z0-9_-]+$/.test(replyToMessageId)) {
        throw new common_1.InvalidParams("Invalid replyToMessageId.");
    }
    if ((!chatId && !replyToMessageId) || (chatId && replyToMessageId)) {
        throw new common_1.InvalidParams("Provide exactly one of chatId and replyToMessageId.");
    }
    const uuid = (0, common_1.stringArg)(args, "uuid");
    const { replyInThread } = args;
    if (replyInThread !== undefined && (!replyToMessageId || typeof replyInThread !== "boolean")) {
        throw new common_1.InvalidParams("replyInThread must be a boolean and requires replyToMessageId.");
    }
    const dest = chatId ? { chatId, uuid } : { replyToMessageId: replyToMessageId, replyInThread, uuid };
    switch (name) {
        case "send_text":
            (0, common_1.onlyKeys)(args, [...keys, "text"]);
            return api.send(dest, "text", JSON.stringify({ text: (0, common_1.stringArg)(args, "text", true) }));
        case "send_post": {
            (0, common_1.onlyKeys)(args, [...keys, "post"]);
            const post = (0, common_1.record)(args.post);
            if (!post || !Object.keys(post).length)
                throw new common_1.InvalidParams("post must be a non-empty Feishu post object.");
            return api.send(dest, "post", JSON.stringify(post));
        }
        case "send_file": {
            (0, common_1.onlyKeys)(args, [...keys, "fileKey", "filePath", "fileName", "fileType"]);
            const fileKey = (0, common_1.stringArg)(args, "fileKey");
            const filePath = (0, common_1.stringArg)(args, "filePath");
            if ((!fileKey && !filePath) || (fileKey && filePath))
                throw new common_1.InvalidParams("Provide exactly one of fileKey and filePath.");
            const fileName = (0, common_1.stringArg)(args, "fileName");
            const fileType = (0, common_1.stringArg)(args, "fileType");
            if (fileKey && (fileName || fileType))
                throw new common_1.InvalidParams("Upload options require filePath.");
            if (fileName && (fileName === "." || fileName === ".." || /[/\\\x00-\x1f\x7f]/.test(fileName))) {
                throw new common_1.InvalidParams("fileName must be a single file name.");
            }
            const type = feishu_1.uploadTypes.find((value) => value === fileType);
            if (fileType && !type)
                throw new common_1.InvalidParams("Invalid fileType.");
            const key = fileKey ?? await api.upload(await attachmentInputPath(root, filePath), fileName, type);
            return api.send(dest, "file", JSON.stringify({ file_key: key }));
        }
        default:
            throw new common_1.InvalidParams("Unknown Feishu tool.");
    }
}
function isWithin(root, file) {
    const rel = (0, node_path_1.relative)(root, file);
    return !!rel && rel !== ".." && !rel.startsWith(`..${node_path_1.sep}`) && !(0, node_path_1.isAbsolute)(rel);
}
async function attachmentInputPath(root, input) {
    if (!root || !(0, node_path_1.isAbsolute)(root))
        throw new common_1.InvalidParams("Local files require an absolute FEISHU_ATTACHMENT_DIR.");
    try {
        const base = await (0, promises_1.realpath)(root);
        const requested = (0, node_path_1.resolve)(root, input);
        if (!isWithin((0, node_path_1.resolve)(root), requested))
            throw new Error();
        const file = await (0, promises_1.realpath)(requested);
        if (!isWithin(base, file))
            throw new Error();
        const details = await (0, promises_1.stat)(file);
        if (!details.isFile() || details.size === 0 || details.size > 30 * 1024 * 1024)
            throw new Error();
        return file;
    }
    catch {
        throw new common_1.InvalidParams("File must be a non-empty regular file no larger than 30 MiB inside FEISHU_ATTACHMENT_DIR.");
    }
}
