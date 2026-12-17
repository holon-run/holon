"use strict";
Object.defineProperty(exports, "__esModule", { value: true });
exports.AttachmentStore = exports.DEFAULT_ATTACHMENT_DIRNAME = exports.MAX_UPLOAD_BYTES = void 0;
exports.defaultAttachmentDir = defaultAttachmentDir;
exports.isSafeFileName = isSafeFileName;
const promises_1 = require("node:fs/promises");
const node_os_1 = require("node:os");
const node_path_1 = require("node:path");
const errors_1 = require("./errors");
/** Bot API: a bot may upload files up to 50 MiB and download files up to 20 MiB. */
exports.MAX_UPLOAD_BYTES = 50 * 1024 * 1024;
/**
 * Transfers are transient staging, so the plugin-owned default lives in the OS temp
 * directory instead of the user's home: nothing to discover, configure, or clean up.
 */
exports.DEFAULT_ATTACHMENT_DIRNAME = "agentinbox-telegram-mcp";
/** The OS temp directory, resolved from the same variables Node's `tmpdir()` consults. */
function tempRoot(env) {
    for (const name of ["TMPDIR", "TMP", "TEMP"]) {
        const value = env[name]?.trim();
        if (value && (0, node_path_1.isAbsolute)(value))
            return value;
    }
    return (0, node_os_1.tmpdir)();
}
/** The plugin owns this directory and creates it on first use, so file tools need no configuration. */
function defaultAttachmentDir(env = process.env) {
    // On POSIX the temp root may be shared by every user, so the directory is per-uid.
    const uid = typeof process.getuid === "function" ? process.getuid() : undefined;
    const name = uid === undefined ? exports.DEFAULT_ATTACHMENT_DIRNAME : `${exports.DEFAULT_ATTACHMENT_DIRNAME}-${uid}`;
    return (0, node_path_1.join)(tempRoot(env), name);
}
function isWithin(root, file) {
    const rel = (0, node_path_1.relative)(root, file);
    return !!rel && rel !== ".." && !rel.startsWith(`..${node_path_1.sep}`) && !(0, node_path_1.isAbsolute)(rel);
}
function freeName(name, attempt) {
    if (attempt === 0)
        return name;
    const extension = (0, node_path_1.extname)(name);
    return `${name.slice(0, name.length - extension.length)}-${attempt}${extension}`;
}
/** A single path component, no separators, no leading dot: it can only land in the directory itself. */
function isSafeFileName(value) {
    return value === (0, node_path_1.basename)(value) && /^[A-Za-z0-9][A-Za-z0-9._-]{0,120}$/.test(value);
}
/**
 * Confines every file transfer to one directory: the host's `TELEGRAM_ATTACHMENT_DIR` when
 * set, otherwise a plugin-managed default created on first use. Uploads must be regular files
 * inside it; downloads always become new files directly inside it.
 */
class AttachmentStore {
    #root;
    #tempRoot;
    #configured;
    constructor(env = process.env) {
        const configured = env.TELEGRAM_ATTACHMENT_DIR?.trim();
        this.#configured = configured ? configured : undefined;
        this.#tempRoot = tempRoot(env);
        this.#root = this.#configured ?? defaultAttachmentDir(env);
    }
    async uploadPath(input) {
        const base = await this.#resolveDirectory();
        try {
            // Resolve first, then confine: the input may reach the directory through a symlinked
            // prefix (`/var` -> `/private/var` on macOS), while a file that really lives outside
            // the directory still resolves outside it and is refused.
            const file = await (0, promises_1.realpath)((0, node_path_1.resolve)(base, input));
            if (!isWithin(base, file))
                throw new Error();
            const details = await (0, promises_1.stat)(file);
            if (!details.isFile() || details.size === 0 || details.size > exports.MAX_UPLOAD_BYTES)
                throw new Error();
            return file;
        }
        catch {
            throw new errors_1.InvalidParams(`File must be a non-empty regular file no larger than 50 MiB inside ${base}.`);
        }
    }
    async checkDownloadDirectory() {
        await this.#resolveDirectory();
    }
    async #resolveDirectory() {
        if (this.#configured !== undefined && (!(0, node_path_1.isAbsolute)(this.#configured) || this.#configured.length <= 1)) {
            throw new errors_1.InvalidParams("TELEGRAM_ATTACHMENT_DIR must be an absolute path.");
        }
        try {
            // A host-chosen directory must already exist: a typo fails closed. The plugin's own
            // default is created lazily, so file tools work without any configuration.
            const base = this.#configured === undefined ? await this.#prepareDefault() : await (0, promises_1.realpath)(this.#root);
            if (!(await (0, promises_1.stat)(base)).isDirectory())
                throw new Error();
            return base;
        }
        catch {
            throw new errors_1.InvalidParams(this.#configured === undefined
                ? `Unable to use the default attachment directory ${this.#root}; set TELEGRAM_ATTACHMENT_DIR to an existing directory to choose another location.`
                : "TELEGRAM_ATTACHMENT_DIR must be an existing directory.");
        }
    }
    /**
     * Creates the plugin-owned default lazily, then proves it is really ours: it must resolve
     * inside the temp root, belong to this user, and be mode 0700. A pre-created symlink or a
     * foreign directory in a shared `/tmp` is refused instead of followed.
     */
    async #prepareDefault() {
        await (0, promises_1.mkdir)(this.#root, { recursive: true, mode: 0o700 });
        const root = await (0, promises_1.realpath)(this.#tempRoot);
        const base = await (0, promises_1.realpath)(this.#root);
        if (!isWithin(root, base))
            throw new Error();
        const details = await (0, promises_1.stat)(base);
        if (!details.isDirectory())
            throw new Error();
        const uid = typeof process.getuid === "function" ? process.getuid() : undefined;
        if (uid !== undefined && details.uid !== uid)
            throw new Error();
        await (0, promises_1.chmod)(base, 0o700);
        return base;
    }
    async save(requestedName, suggestedPath, bytes) {
        const base = await this.#resolveDirectory();
        let name;
        if (requestedName === undefined) {
            name = isSafeFileName((0, node_path_1.basename)(suggestedPath)) ? (0, node_path_1.basename)(suggestedPath) : "telegram-file";
        }
        else {
            if (!isSafeFileName(requestedName))
                throw new errors_1.InvalidParams("Invalid fileName.");
            name = requestedName;
        }
        for (let attempt = 0; attempt < 100; attempt++) {
            const path = (0, node_path_1.join)(base, freeName(name, attempt));
            const handle = await (0, promises_1.open)(path, "wx", 0o600).catch((error) => {
                if (error.code === "EEXIST")
                    return undefined;
                throw new errors_1.AttachmentError("Unable to save the downloaded Telegram file inside TELEGRAM_ATTACHMENT_DIR.");
            });
            if (handle === undefined)
                continue;
            try {
                await handle.writeFile(bytes);
            }
            catch {
                await handle.close().catch(() => undefined);
                await (0, promises_1.rm)(path, { force: true }).catch(() => undefined);
                throw new errors_1.AttachmentError("Unable to save the downloaded Telegram file inside TELEGRAM_ATTACHMENT_DIR.");
            }
            await handle.close().catch(() => {
                throw new errors_1.AttachmentError("Unable to save the downloaded Telegram file inside TELEGRAM_ATTACHMENT_DIR.");
            });
            return path;
        }
        throw new errors_1.AttachmentError("Unable to choose a free file name inside TELEGRAM_ATTACHMENT_DIR.");
    }
}
exports.AttachmentStore = AttachmentStore;
