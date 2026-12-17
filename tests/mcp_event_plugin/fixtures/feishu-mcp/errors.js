"use strict";
Object.defineProperty(exports, "__esModule", { value: true });
exports.StructuredRpcError = void 0;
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
