import {
  ConversationCapabilityError,
  ConversationCompatibilityError,
  ConversationDecodeError,
  ConversationHttpError,
  ConversationProtocolError,
  ConversationResetError,
  ConversationTimeoutError,
} from "./errors.js";
import {
  decodeBriefRecord,
  decodeConversationActivityResponse,
  decodeConversationHandshake,
  decodeConversationHttpError,
  decodeConversationSummaryResponse,
  decodeConversationLocateResponse,
  decodeInputWithdrawal,
  decodeQueueMessageDiscard,
  decodeTurnContentDeletion,
  decodeTurnContentDeletionPreview,
  isConversationResetReason,
} from "./decode.js";
import { ConversationBatchAssembler, parseSseStream } from "./sse.js";
import {
  CONVERSATION_CAPABILITY,
  CONVERSATION_INCARNATION_CAPABILITY,
  type ConversationIdentity,
  CONVERSATION_HISTORY_BIDIRECTIONAL_CAPABILITY,
  CONVERSATION_LOCATE_CAPABILITY,
  HOLON_CONTROL_PROTOCOL_NAME,
  HOLON_CONTROL_PROTOCOL_VERSION,
  type BriefRecord,
  type ConversationActivityResponse,
  type ConversationCheckpoint,
  type ConversationDetailCursor,
  type ConversationHandshake,
  type ConversationHistoryCursor,
  type ConversationLocateResponse,
  type ConversationStreamItem,
  type ConversationSummaryResult,
  type ConversationSummaryResponse,
  type InputWithdrawal,
  type QueueMessageDiscard,
  type TurnContentDeletion,
  type TurnContentDeletionPreview,
} from "./types.js";

const DEFAULT_REQUEST_TIMEOUT_MS = 30_000;

export type FetchLike = (
  input: RequestInfo | URL,
  init?: RequestInit,
) => Promise<Response>;

type MaybePromise<T> = T | Promise<T>;

export type ConversationHeadersProvider =
  | HeadersInit
  | (() => MaybePromise<HeadersInit>);

export type ConversationBearerTokenProvider =
  | string
  | (() => MaybePromise<string | undefined>);

export interface ConversationClientOptions {
  readonly baseUrl: string;
  readonly fetch?: FetchLike;
  readonly headers?: ConversationHeadersProvider;
  readonly bearerToken?: ConversationBearerTokenProvider;
  /**
   * Abort JSON requests (handshake, summary, briefs, activities) after this
   * many milliseconds so a stalled connection fails retryably instead of
   * hanging the supervise loop. 0 disables the timeout. Default: 30s.
   */
  readonly requestTimeoutMs?: number;
  /** Require the negotiated incarnation binding on every decoded delivery. */
  readonly expectedIdentity?: ConversationIdentity;
}

export interface ConversationPageOptions {
  readonly limit?: number;
  readonly before?: ConversationHistoryCursor;
  readonly after?: ConversationHistoryCursor;
  readonly ifNoneMatch?: string;
  readonly signal?: AbortSignal;
}

export interface ConversationActivityOptions {
  readonly limit?: number;
  readonly before?: ConversationDetailCursor;
  readonly signal?: AbortSignal;
}

export interface ConversationLocateOptions {
  readonly contextLimit?: number;
  readonly signal?: AbortSignal;
}

export interface ConversationStreamOptions {
  readonly after?: ConversationCheckpoint;
  readonly cursorTransport?: "header" | "query";
  readonly limit?: number;
  readonly activityLimit?: number;
  readonly signal?: AbortSignal;
}

export class ConversationClient {
  readonly baseUrl: string;
  readonly #fetch: FetchLike;
  readonly #headers: ConversationHeadersProvider | undefined;
  readonly #bearerToken: ConversationBearerTokenProvider | undefined;
  readonly #requestTimeoutMs: number;
  readonly #options: ConversationClientOptions;
  readonly #identity: ConversationIdentity | undefined;
  #invalid: ConversationHttpError | undefined;
  #bindingVerified = false;
  #handshake: ConversationHandshake | undefined;

  constructor(options: ConversationClientOptions) {
    this.#options = options;
    this.#identity = options.expectedIdentity === undefined ? undefined : { ...options.expectedIdentity };
    if (this.#identity !== undefined &&
        (!Number.isSafeInteger(this.#identity.incarnation) || this.#identity.incarnation < 1 ||
          this.#identity.agentId.length === 0)) {
      throw new ConversationProtocolError("invalid conversation identity");
    }
    this.baseUrl = options.baseUrl.replace(/\/+$/, "");
    if (this.baseUrl.length === 0) {
      throw new ConversationProtocolError("baseUrl must not be empty");
    }
    const injectedFetch = options.fetch ?? globalThis.fetch;
    if (injectedFetch === undefined) {
      throw new ConversationProtocolError(
        "fetch is unavailable; inject a browser/Node compatible fetch implementation",
      );
    }
    this.#fetch = injectedFetch.bind(globalThis);
    this.#headers = options.headers;
    this.#bearerToken = options.bearerToken;
    this.#requestTimeoutMs =
      options.requestTimeoutMs ?? DEFAULT_REQUEST_TIMEOUT_MS;
  }

  async handshake(signal?: AbortSignal): Promise<ConversationHandshake> {
    return this.#getJson(
      "/handshake",
      signal,
      decodeConversationHandshake,
    );
  }

  /** Create an independently invalidatable client for one immutable identity. */
  withIncarnationFence(identity: ConversationIdentity): ConversationClient {
    const client = new ConversationClient({ ...this.#options, expectedIdentity: identity });
    client.#bindingVerified = this.#handshake?.capabilities.includes(CONVERSATION_INCARNATION_CAPABILITY) === true;
    return client;
  }

  async requireCapability(signal?: AbortSignal): Promise<ConversationHandshake> {
    const handshake = await this.handshake(signal);
    if (
      handshake.protocol.name !== HOLON_CONTROL_PROTOCOL_NAME ||
      handshake.protocol.version !== HOLON_CONTROL_PROTOCOL_VERSION
    ) {
      throw new ConversationCompatibilityError(
        handshake.protocol.name,
        handshake.protocol.version,
      );
    }
    if (!handshake.capabilities.includes(CONVERSATION_CAPABILITY)) {
      throw new ConversationCapabilityError(CONVERSATION_CAPABILITY);
    }
    if (this.#identity !== undefined &&
        !handshake.capabilities.includes(CONVERSATION_INCARNATION_CAPABILITY)) {
      throw new ConversationCapabilityError(CONVERSATION_INCARNATION_CAPABILITY);
    }
    this.#handshake = handshake;
    this.#bindingVerified = this.#identity !== undefined;
    return handshake;
  }

  async summary(
    agentId: string,
    options: ConversationPageOptions = {},
  ): Promise<ConversationSummaryResult> {
    await this.#ensureBindingCapability(options.signal);
    if (options.before !== undefined && options.after !== undefined) {
      throw new ConversationProtocolError("before and after are mutually exclusive");
    }
    if (options.after !== undefined) {
      const handshake = await this.requireCapability(options.signal);
      if (!handshake.capabilities.includes(CONVERSATION_HISTORY_BIDIRECTIONAL_CAPABILITY)) {
        throw new ConversationCapabilityError(CONVERSATION_HISTORY_BIDIRECTIONAL_CAPABILITY);
      }
    }
    const query = new URLSearchParams();
    if (options.limit !== undefined) {
      query.set("limit", String(options.limit));
    }
    if (options.before !== undefined) {
      query.set("before", options.before);
    }
    const headers = await this.#requestHeaders();
    if (options.after !== undefined) query.set("after", options.after);
    headers.set("accept", "application/json");
    if (options.ifNoneMatch !== undefined) {
      headers.set("if-none-match", options.ifNoneMatch);
    }
    const path = this.#agentPath(
      agentId,
      `/conversation${query.size === 0 ? "" : `?${query}`}`,
    );
    return await this.#withRequestTimeout(options.signal, async (signal) => {
      const response = await this.#fetch(this.#url(path), {
        method: "GET",
        headers,
        ...(signal === undefined ? {} : { signal }),
      });
      const etag = response.headers.get("etag");
      if (response.status === 304) {
        this.#verifyResponse(response, options.signal);
        return { summary: null, etag };
      }
      if (!response.ok) {
        await this.#throwResponseError(response);
      }
      let value: unknown;
      try {
        value = await response.json();
      } catch (error) {
        throw new ConversationDecodeError("$response", "invalid JSON", {
          cause: error,
        });
      }
      const summary = decodeConversationSummaryResponse(value);
      this.#verifyResponse(response, options.signal);
      return { summary, etag };
    });
  }

  async locateSource(
    agentId: string,
    sourceRef: string,
    options: ConversationLocateOptions = {},
  ): Promise<ConversationLocateResponse> {
    const handshake = await this.requireCapability(options.signal);
    if (!handshake.capabilities.includes(CONVERSATION_LOCATE_CAPABILITY)) {
      throw new ConversationCapabilityError(CONVERSATION_LOCATE_CAPABILITY);
    }
    const headers = await this.#requestHeaders();
    headers.set("accept", "application/json");
    headers.set("content-type", "application/json");
    return this.#withRequestTimeout(options.signal, async (signal) => {
      const response = await this.#fetch(this.#url(this.#agentPath(agentId, "/conversation/locate")), {
        method: "POST", headers,
        body: JSON.stringify({ source_ref: sourceRef, ...(options.contextLimit === undefined ? {} : { limit: options.contextLimit }) }),
        ...(signal === undefined ? {} : { signal }),
      });
      if (!response.ok) await this.#throwResponseError(response);
      let value: unknown;
      try { value = await response.json(); }
      catch (error) { throw new ConversationDecodeError("$response", "invalid JSON", { cause: error }); }
      const result = decodeConversationLocateResponse(value);
      this.#verifyResponse(response, options.signal);
      return result;
    });
  }

  async activities(
    agentId: string,
    turnId: string,
    options: ConversationActivityOptions = {},
  ): Promise<ConversationActivityResponse> {
    const query = new URLSearchParams();
    if (options.limit !== undefined) {
      query.set("limit", String(options.limit));
    }
    if (options.before !== undefined) {
      query.set("before", options.before);
    }
    return this.#getJson(
      this.#agentPath(
        agentId,
        `/turns/${encodeURIComponent(turnId)}/activities${query.size === 0 ? "" : `?${query}`}`,
      ),
      options.signal,
      decodeConversationActivityResponse,
    );
  }

  async brief(
    agentId: string,
    briefId: string,
    signal?: AbortSignal,
  ): Promise<BriefRecord> {
    return this.#getJson(
      this.#agentPath(agentId, `/briefs/${encodeURIComponent(briefId)}`),
      signal,
      decodeBriefRecord,
    );
  }

  /** Body-free impact preview for deleting one turn's content. */
  async turnDeletionPreview(
    agentId: string,
    turnId: string,
    signal?: AbortSignal,
  ): Promise<TurnContentDeletionPreview> {
    return this.#getJson(
      this.#agentPath(agentId, `/turns/${encodeURIComponent(turnId)}/deletion-preview`),
      signal,
      decodeTurnContentDeletionPreview,
    );
  }

  /** Delete one turn's conversation content. Idempotent. */
  async deleteTurnContent(
    agentId: string,
    turnId: string,
    expectedRevision?: number,
    signal?: AbortSignal,
  ): Promise<TurnContentDeletion> {
    const query =
      expectedRevision === undefined
        ? ""
        : `?expected_revision=${encodeURIComponent(String(expectedRevision))}`;
    return this.#requestJson(
      "DELETE",
      this.#agentPath(agentId, `/turns/${encodeURIComponent(turnId)}/content${query}`),
      signal,
      decodeTurnContentDeletion,
    );
  }

  /** @deprecated Use {@link discardQueueMessage} instead; retained for
   * compatibility during the #5859 migration window. */
  async withdrawMessage(
    agentId: string,
    messageId: string,
    signal?: AbortSignal,
  ): Promise<InputWithdrawal> {
    const discard = await this.discardQueueMessage(
      agentId,
      messageId,
      "withdrawn by operator via legacy withdraw API",
      { confirm: true, ...(signal === undefined ? {} : { signal }) },
    );
    return {
      agent_id: discard.agent_id,
      message_id: discard.message_id,
      withdrawn_at: discard.discarded_at,
      first_withdrawal: discard.first_discard,
    };
  }

  /** Discard one pending queue message (issue #5859). Idempotent for
   * terminal entries; operator-submitted input requires `confirm: true`
   * and keeps the original withdrawal guarantees (atomic claim exclusion,
   * body deletion, body-free audit marker). */
  async discardQueueMessage(
    agentId: string,
    messageId: string,
    reason: string,
    options: { confirm?: boolean | undefined; signal?: AbortSignal | undefined } = {},
  ): Promise<QueueMessageDiscard> {
    await this.#ensureBindingCapability(options.signal);
    const headers = await this.#requestHeaders();
    headers.set("accept", "application/json");
    headers.set("content-type", "application/json");
    const path = this.#agentPath(
      agentId,
      `/queue/messages/${encodeURIComponent(messageId)}/discard`,
    );
    return this.#withRequestTimeout(options.signal, async (signal) => {
      const response = await this.#fetch(this.#url(path), {
        method: "POST",
        headers,
        body: JSON.stringify({ reason, confirm: options.confirm ?? false }),
        ...(signal === undefined ? {} : { signal }),
      });
      if (!response.ok) await this.#throwResponseError(response);
      let value: unknown;
      try {
        value = await response.json();
      } catch (error) {
        throw new ConversationDecodeError("$response", "invalid JSON", {
          cause: error,
        });
      }
      const result = decodeQueueMessageDiscard(value);
      this.#verifyResponse(response, options.signal);
      return result;
    });
  }

  async *stream(
    agentId: string,
    options: ConversationStreamOptions = {},
  ): AsyncGenerator<ConversationStreamItem> {
    await this.#ensureBindingCapability(options.signal);
    const query = new URLSearchParams();
    const cursorTransport = options.cursorTransport ?? "header";
    if (options.after !== undefined && cursorTransport === "query") {
      query.set("after", options.after);
    }
    if (options.limit !== undefined) {
      query.set("limit", String(options.limit));
    }
    if (options.activityLimit !== undefined) {
      query.set("activity_limit", String(options.activityLimit));
    }
    const headers = await this.#requestHeaders();
    headers.set("accept", "text/event-stream");
    if (options.after !== undefined && cursorTransport === "header") {
      headers.set("last-event-id", options.after);
    }
    const response = await this.#fetch(
      this.#url(
        this.#agentPath(
          agentId,
          `/conversation/stream${query.size === 0 ? "" : `?${query}`}`,
        ),
      ),
      {
        method: "GET",
        headers,
        ...(options.signal === undefined ? {} : { signal: options.signal }),
      },
    );
    if (!response.ok) {
      await this.#throwResponseError(response);
    }
    if (response.body === null) {
      throw new ConversationDecodeError(
        "$stream",
        "response has no readable body",
      );
    }
    this.#verifyResponse(response, options.signal);
    const assembler = new ConversationBatchAssembler();
    try {
      for await (const frame of parseSseStream(response.body)) {
        options.signal?.throwIfAborted();
        if (this.#identity !== undefined) this.#verifyFrame(JSON.parse(frame.data));
        const item = assembler.push(frame);
        if (item !== null) {
          options.signal?.throwIfAborted();
          if (this.#invalid) throw this.#invalid;
          yield item;
          if (item.type === "reset_required") {
            return;
          }
        }
      }
    } finally {
      assembler.discardIncompleteBatch();
    }
  }

  #agentPath(agentId: string, suffix: string): string {
    if (this.#invalid) throw this.#invalid;
    if (this.#identity !== undefined && agentId !== this.#identity.agentId) this.#rejectIdentity();
    if (agentId.length === 0) {
      throw new ConversationProtocolError("agentId must not be empty");
    }
    return `/agents/${encodeURIComponent(agentId)}${suffix}`;
  }

  #url(path: string): string {
    return `${this.baseUrl}${path}`;
  }

  async #requestHeaders(): Promise<Headers> {
    const provided =
      typeof this.#headers === "function"
        ? await this.#headers()
        : this.#headers;
    const headers = new Headers(provided);
    if (this.#identity !== undefined) {
      headers.set("x-holon-expected-incarnation", String(this.#identity.incarnation));
    }
    if (this.#bearerToken !== undefined) {
      const token =
        typeof this.#bearerToken === "function"
          ? await this.#bearerToken()
          : this.#bearerToken;
      if (token !== undefined) {
        headers.set("authorization", `Bearer ${token}`);
      }
    }
    return headers;
  }

  /**
   * GET + decode with a bounded request lifetime via the shared timeout
   * envelope.
   */
  async #getJson<T>(
    path: string,
    signal: AbortSignal | undefined,
    decode: (value: unknown) => T,
  ): Promise<T> {
    return this.#requestJson("GET", path, signal, decode);
  }

  /** Method-explicit JSON request + decode with a bounded lifetime. */
  async #requestJson<T>(
    method: string,
    path: string,
    signal: AbortSignal | undefined,
    decode: (value: unknown) => T,
  ): Promise<T> {
    if (path !== "/handshake") await this.#ensureBindingCapability(signal);
    const headers = await this.#requestHeaders();
    headers.set("accept", "application/json");
    return await this.#withRequestTimeout(signal, (inner) =>
      this.#readJson(method, path, headers, inner, decode),
    );
  }

  /**
   * Bounded request lifetime for caller-provided request work. Elapsing the
   * timeout aborts the inner signal and converts the rejection into a
   * retryable ConversationTimeoutError, even when the caller aborts right
   * after the timer fires; caller-initiated aborts keep their original
   * rejection (AbortError) so intentional stops stay silent.
   */
  async #withRequestTimeout<T>(
    signal: AbortSignal | undefined,
    run: (inner: AbortSignal | undefined) => Promise<T>,
  ): Promise<T> {
    const timeoutMs = this.#requestTimeoutMs;
    if (timeoutMs <= 0) {
      return await run(signal);
    }
    const controller = new AbortController();
    const abortFromCaller = () => controller.abort(signal?.reason);
    if (signal !== undefined) {
      if (signal.aborted) {
        abortFromCaller();
      } else {
        signal.addEventListener("abort", abortFromCaller, { once: true });
      }
    }
    let timedOut = false;
    const timeoutError =
      typeof DOMException === "function"
        ? new DOMException(
            `conversation request timed out after ${timeoutMs}ms`,
            "TimeoutError",
          )
        : Object.assign(
            new Error(`conversation request timed out after ${timeoutMs}ms`),
            { name: "TimeoutError" },
          );
    const timer = setTimeout(() => {
      timedOut = true;
      controller.abort(timeoutError);
    }, timeoutMs);
    try {
      return await run(controller.signal);
    } catch (error) {
      // Identity-match the timeout abort reason first: a caller abort that
      // lands right after the timer fires must not downgrade the failure to
      // the raw (terminal-classified) TimeoutError rejection.
      if (timedOut && (error === timeoutError || signal?.aborted !== true)) {
        throw new ConversationTimeoutError(timeoutMs, { cause: error });
      }
      throw error;
    } finally {
      clearTimeout(timer);
      if (signal !== undefined) {
        signal.removeEventListener("abort", abortFromCaller);
      }
    }
  }

  async #readJson<T>(
    method: string,
    path: string,
    headers: Headers,
    signal: AbortSignal | undefined,
    decode: (value: unknown) => T,
  ): Promise<T> {
    const response = await this.#fetch(this.#url(path), {
      method,
      headers,
      ...(signal === undefined ? {} : { signal }),
    });
    if (!response.ok) {
      await this.#throwResponseError(response);
    }
    let value: unknown;
    try {
      value = await response.json();
    } catch (error) {
      throw new ConversationDecodeError("$response", "invalid JSON", {
        cause: error,
      });
    }
    const decoded = decode(value);
    if (path !== "/handshake") this.#verifyResponse(response, signal);
    signal?.throwIfAborted();
    return decoded;
  }

  #rejectIdentity(): never {
    this.#invalid ??= new ConversationHttpError(409, {
      ok: false, code: "conversation_identity_changed",
      error: "The conversation identity binding is missing or no longer valid.",
      retryable: false,
    });
    throw this.#invalid;
  }

  async #ensureBindingCapability(signal?: AbortSignal): Promise<void> {
    signal?.throwIfAborted();
    if (this.#invalid) throw this.#invalid;
    if (this.#identity !== undefined && !this.#bindingVerified) await this.requireCapability(signal);
    signal?.throwIfAborted();
  }

  #verifyResponse(response: Response, signal?: AbortSignal): void {
    signal?.throwIfAborted();
    if (this.#invalid) throw this.#invalid;
    if (this.#identity === undefined) return;
    if (response.headers.get("x-holon-agent-id") !== this.#identity.agentId ||
        response.headers.get("x-holon-agent-incarnation") !== String(this.#identity.incarnation)) {
      this.#rejectIdentity();
    }
  }

  #verifyFrame(value: unknown): void {
    if (this.#invalid) throw this.#invalid;
    const frame = value as Record<string, unknown> | null;
    if (frame === null || typeof frame !== "object" ||
        frame.agent_id !== this.#identity!.agentId ||
        frame.agent_incarnation !== this.#identity!.incarnation ||
        (frame.type === "reset_required" && frame.reason === "agent_identity_changed")) {
      this.#rejectIdentity();
    }
  }

  async #throwResponseError(response: Response): Promise<never> {
    let value: unknown;
    try {
      value = await response.json();
    } catch (error) {
      throw new ConversationProtocolError(
        `HTTP ${response.status} returned a non-JSON error`,
        { cause: error },
      );
    }
    const body = decodeConversationHttpError(value, "$response");
    if (this.#identity !== undefined &&
        ([401, 403].includes(response.status) || body.code === "agent_not_found" || body.code === "conversation_identity_changed")) {
      this.#invalid ??= new ConversationHttpError(response.status, { ...body, retryable: false });
      throw this.#invalid;
    }
    if (body.code === "capability_unavailable") {
      throw new ConversationCapabilityError(CONVERSATION_CAPABILITY);
    }
    if (
      body.code === "conversation_reset_required" &&
      isConversationResetReason(body.reason)
    ) {
      throw new ConversationResetError(body.reason, {
        oldestRetainedSeq: resetSequence(
          body.oldest_retained_seq,
          "$response.oldest_retained_seq",
        ),
        eventHeadSeq: resetSequence(
          body.event_head_seq,
          "$response.event_head_seq",
        ),
        ...(body.hint === undefined ? {} : { hint: body.hint }),
      });
    }
    throw new ConversationHttpError(response.status, body);
  }
}

function resetSequence(value: unknown, path: string): number | null {
  if (value === undefined || value === null) {
    return null;
  }
  if (
    typeof value !== "number" ||
    !Number.isSafeInteger(value) ||
    value < 0
  ) {
    throw new ConversationDecodeError(
      path,
      "expected non-negative safe integer or null",
    );
  }
  return value;
}
