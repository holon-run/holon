"use strict";
Object.defineProperty(exports, "__esModule", { value: true });
exports.StructuredRpcError = exports.AttachmentError = exports.InvalidParams = void 0;
/** A caller mistake that is safe to report verbatim. */
class InvalidParams extends Error {
}
exports.InvalidParams = InvalidParams;
/** A local attachment operation that failed for a reason safe to report verbatim. */
class AttachmentError extends Error {
}
exports.AttachmentError = AttachmentError;
/** A contract v1 structured JSON-RPC error with sanitized, closed error.data. */
class StructuredRpcError extends Error {
    rpcCode;
    data;
    constructor(rpcCode, message, code, scope, retryable, retryAfterMs) {
        super(message);
        this.rpcCode = rpcCode;
        this.data = {
            schemaVersion: 1,
            code,
            scope,
            retryable,
            ...(retryAfterMs === undefined ? {} : { retryAfterMs }),
        };
    }
}
exports.StructuredRpcError = StructuredRpcError;
