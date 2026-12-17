"use strict";
Object.defineProperty(exports, "__esModule", { value: true });
exports.FeishuError = exports.InvalidParams = void 0;
exports.record = record;
exports.nonEmpty = nonEmpty;
exports.onlyKeys = onlyKeys;
exports.stringArg = stringArg;
exports.intArg = intArg;
function record(value) {
    return value !== null && typeof value === "object" && !Array.isArray(value) ? value : undefined;
}
function nonEmpty(value) {
    return typeof value === "string" && value.trim() ? value : undefined;
}
class InvalidParams extends Error {
}
exports.InvalidParams = InvalidParams;
class FeishuError extends Error {
}
exports.FeishuError = FeishuError;
function onlyKeys(input, allowed) {
    if (Object.keys(input).some((key) => !allowed.includes(key))) {
        throw new InvalidParams("Unexpected argument.");
    }
}
function stringArg(input, key, required = false) {
    const value = input[key];
    if (value === undefined && !required)
        return undefined;
    const text = nonEmpty(value);
    if (!text)
        throw new InvalidParams(`${key} must be a non-empty string.`);
    return text;
}
function intArg(value, key, fallback, max) {
    if (value === undefined)
        return fallback;
    if (typeof value !== "number" || !Number.isSafeInteger(value) || value < 1 || value > max) {
        throw new InvalidParams(`${key} must be an integer from 1 to ${max}.`);
    }
    return value;
}
