import assert from "node:assert/strict";
import test from "node:test";

import {
  CONVERSATION_CAPABILITY,
  ConversationCapabilityError,
  ConversationClient,
  ConversationCompatibilityError,
  ConversationDecodeError,
  ConversationProtocolState,
  ConversationResetError,
  ConversationTimeoutError,
  classifyConversationError,
  decodeBriefRecord,
  decodeConversationActivity,
  decodeConversationSummaryResponse,
} from "../dist/index.js";
import { identity, summary, turn } from "./helpers.mjs";

test("projects snapshot-only system notices separately from turns and inputs", () => {
  const notice = {
    message_id: "message-disk-notice",
    created_at: "2026-09-13T12:00:00Z",
    subsystem: "daemon_disk_monitor",
    text: "Daemon filesystem is low on available disk space",
  };
  const state = new ConversationProtocolState();
  const legacy = decodeConversationSummaryResponse(summary());
  state.bootstrap(
    identity,
    decodeConversationSummaryResponse(summary({ turns: [], system_notices: [notice] })),
  );
  assert.deepEqual(state.view().system_notices, [notice]);
  assert.deepEqual(state.view().turns, []);
  assert.deepEqual(state.view().pending_inputs, []);
  state.bootstrap(identity, legacy);
  assert.equal(state.view().system_notices, undefined);
});

test("decodes pending input previews and defaults missing previews to empty", () => {
  const decoded = decodeConversationSummaryResponse(
    summary({
      pending_inputs: [
        {
          message_id: "message-pending",
          revision: 2,
          state: "assigning",
          preview: '{"type":"text","text":"check this"}',
        },
        {
          message_id: "message-legacy",
          revision: 1,
          state: "queued",
        },
        {
          message_id: "message-empty",
          revision: 3,
          state: "queued",
          preview: "",
        },
      ],
    }),
  );
  assert.deepEqual(decoded.pending_inputs, [
    {
      message_id: "message-pending",
      revision: 2,
      state: "assigning",
      preview: '{"type":"text","text":"check this"}',
    },
    {
      message_id: "message-legacy",
      revision: 1,
      state: "queued",
      preview: "",
    },
    {
      message_id: "message-empty",
      revision: 3,
      state: "queued",
      preview: "",
    },
  ]);
});

test("JSON requests time out retryably when the connection stalls", async () => {
  const client = new ConversationClient({
    baseUrl: "http://127.0.0.1:7878",
    // A fetch that never settles on its own and only rejects on abort,
    // mirroring a black-holed connection.
    fetch: (_input, init) =>
      new Promise((_resolve, reject) => {
        const signal = init?.signal;
        if (signal?.aborted) {
          reject(signal.reason);
          return;
        }
        signal?.addEventListener("abort", () => {
          reject(signal.reason);
        });
      }),
    requestTimeoutMs: 20,
  });
  await assert.rejects(
    client.handshake(),
    (error) =>
      error instanceof ConversationTimeoutError && error.timeoutMs === 20,
  );
  assert.equal(
    classifyConversationError(new ConversationTimeoutError(20)),
    "retryable",
  );
});

test("caller aborts keep their AbortError and never become timeouts", async () => {
  const client = new ConversationClient({
    baseUrl: "http://127.0.0.1:7878",
    fetch: (_input, init) =>
      new Promise((_resolve, reject) => {
        const signal = init?.signal;
        if (signal?.aborted) {
          reject(signal.reason);
          return;
        }
        signal?.addEventListener("abort", () => {
          reject(signal.reason);
        });
      }),
    requestTimeoutMs: 20,
  });
  const caller = new AbortController();
  const pending = client.handshake(caller.signal);
  caller.abort();
  await assert.rejects(pending, (error) => error.name === "AbortError");
});

test("summary requests time out retryably when the connection stalls", async () => {
  const client = new ConversationClient({
    baseUrl: "http://127.0.0.1:7878",
    fetch: (_input, init) =>
      new Promise((_resolve, reject) => {
        const signal = init?.signal;
        if (signal?.aborted) {
          reject(signal.reason);
          return;
        }
        signal?.addEventListener("abort", () => {
          reject(signal.reason);
        });
      }),
    requestTimeoutMs: 20,
  });
  await assert.rejects(
    client.summary("agent-1"),
    (error) =>
      error instanceof ConversationTimeoutError && error.timeoutMs === 20,
  );
});

test("a caller abort landing after the timer still yields a retryable timeout", async () => {
  const client = new ConversationClient({
    baseUrl: "http://127.0.0.1:7878",
    // Rejects late so the caller's abort lands between the timer firing and
    // the fetch rejection, exercising the race the identity check repairs.
    fetch: (_input, init) =>
      new Promise((_resolve, reject) => {
        const signal = init?.signal;
        const rejectSoon = () => {
          setTimeout(() => reject(signal.reason), 40);
        };
        if (signal?.aborted) {
          rejectSoon();
          return;
        }
        signal?.addEventListener("abort", rejectSoon);
      }),
    requestTimeoutMs: 20,
  });
  const caller = new AbortController();
  const pending = client.summary("agent-1", { signal: caller.signal });
  setTimeout(() => caller.abort(), 30);
  await assert.rejects(
    pending,
    (error) =>
      error instanceof ConversationTimeoutError && error.timeoutMs === 20,
  );
});

test("requestTimeoutMs 0 disables the request timeout", async () => {
  const client = new ConversationClient({
    baseUrl: "http://127.0.0.1:7878",
    fetch: async () =>
      new Response(
        JSON.stringify({
          ok: true,
          protocol: { name: "holon-control", version: 1 },
          auth: { mode: "none", required: false },
          capabilities: [CONVERSATION_CAPABILITY],
          runtime: {},
        }),
        { headers: { "content-type": "application/json" } },
      ),
    requestTimeoutMs: 0,
  });
  const handshake = await client.handshake();
  assert.equal(handshake.protocol.name, "holon-control");
});

test("decodes turn input previews that are present but empty", () => {
  const decoded = decodeConversationSummaryResponse(
    summary({
      turns: [
        turn("turn-empty-preview", 3, 1, {
          inputs: [
            { message_id: "message-text", preview: "operator text" },
            { message_id: "message-blank", preview: "" },
          ],
        }),
      ],
    }),
  );
  assert.deepEqual(decoded.turns[0].inputs, [
    { message_id: "message-text", preview: "operator text" },
    { message_id: "message-blank", preview: "" },
  ]);
});

test("decodes bounded conversation responses and rejects unsafe u64 values", () => {
  const decoded = decodeConversationSummaryResponse(summary());
  assert.equal(decoded.snapshot_cursor, "checkpoint-10");
  assert.equal(decoded.next_before_cursor, "history-before-10");
  assert.equal(decoded.turns[0].turn_id, "turn-10");

  const unsafe = summary({
    turns: [
      {
        ...summary().turns[0],
        revision: Number.MAX_SAFE_INTEGER + 1,
      },
    ],
  });
  assert.throws(
    () => decodeConversationSummaryResponse(unsafe),
    (error) =>
      error instanceof ConversationDecodeError &&
      error.path === "$.turns[0].revision",
  );

  assert.throws(
    () =>
      decodeConversationSummaryResponse(
        summary({
          turns: [
            {
              ...summary().turns[0],
              key: { turn_index: 10, turn_id: "different-turn" },
            },
          ],
        }),
      ),
    (error) =>
      error instanceof ConversationDecodeError &&
      error.path === "$.turns[0].key.turn_id",
  );

  assert.throws(
    () =>
      decodeConversationActivity({
        kind: "assistant",
        id: "activity-a",
        key: { event_seq: 10, activity_id: "activity-b" },
        revision: 1,
        summary: "activity",
      }),
    (error) =>
      error instanceof ConversationDecodeError &&
      error.path === "$.key.activity_id",
  );
});

test("decodes deferred brief bodies without following transcript linkage", () => {
  const decoded = decodeBriefRecord({
    id: "brief-a",
    agent_id: "web",
    workspace_id: "agent_home:web",
    turn_index: 10,
    turn_id: "turn-10",
    kind: "result",
    created_at: "2026-09-14T00:00:00Z",
    content_source: {
      kind: "transcript_entry",
      entry_id: "transcript-a",
      relation: "finalizes",
    },
    text: "bounded result",
    citations: null,
    attachments: null,
    related_message_id: null,
    related_task_id: null,
  });
  assert.equal(decoded.text, "bounded result");
  assert.deepEqual(decoded.content_source, {
    kind: "transcript_entry",
    entry_id: "transcript-a",
    relation: "finalizes",
  });
});

test("injects fetch, base URL, bearer auth, and cursor transport", async () => {
  const requests = [];
  const fetch = async (input, init) => {
    requests.push({
      url: String(input),
      headers: new Headers(init?.headers),
    });
    return Response.json(summary());
  };
  const client = new ConversationClient({
    baseUrl: "http://runtime.test/api/",
    fetch,
    bearerToken: async () => "secret",
    headers: () => ({ "x-test-principal": "sdk" }),
  });
  await client.summary("web agent", {
    limit: 20,
    before: "opaque-history",
  });
  assert.equal(
    requests[0].url,
    "http://runtime.test/api/agents/web%20agent/conversation?limit=20&before=opaque-history",
  );
  assert.equal(requests[0].headers.get("authorization"), "Bearer secret");
  assert.equal(requests[0].headers.get("x-test-principal"), "sdk");
});

test("fails closed on incompatible handshakes, capability absence, and typed resets", async () => {
  for (const protocol of [
    { name: "other-control", version: 1 },
    { name: "holon-control", version: 2 },
  ]) {
    const incompatible = new ConversationClient({
      baseUrl: "http://runtime.test/api",
      fetch: async () =>
        Response.json({
          ok: true,
          protocol,
          auth: { mode: "local", required: false },
          capabilities: [CONVERSATION_CAPABILITY],
          runtime: {},
        }),
    });
    await assert.rejects(
      incompatible.requireCapability(),
      (error) =>
        error instanceof ConversationCompatibilityError &&
        error.protocolName === protocol.name &&
        error.protocolVersion === protocol.version,
    );
  }

  const missing = new ConversationClient({
    baseUrl: "http://runtime.test/api",
    fetch: async () =>
      Response.json({
        ok: true,
        protocol: { name: "holon-control", version: 1 },
        auth: { mode: "local", required: false },
        capabilities: [],
        runtime: {},
      }),
  });
  await assert.rejects(
    missing.requireCapability(),
    (error) =>
      error instanceof ConversationCapabilityError &&
      error.capability === CONVERSATION_CAPABILITY,
  );

  const reset = new ConversationClient({
    baseUrl: "http://runtime.test/api",
    fetch: async () =>
      Response.json(
        {
          ok: false,
          error: "conversation recovery reset required",
          code: "conversation_reset_required",
          reason: "retention_expired",
          oldest_retained_seq: 50,
          event_head_seq: 100,
          hint: "bootstrap a fresh conversation snapshot",
        },
        { status: 409 },
      ),
  });
  await assert.rejects(
    reset.summary("web"),
    (error) =>
      error instanceof ConversationResetError &&
      error.reason === "retention_expired" &&
      error.oldestRetainedSeq === 50 &&
      error.eventHeadSeq === 100,
  );

  for (const malformed of [-1, 1.5, Number.MAX_SAFE_INTEGER + 1]) {
    const invalidReset = new ConversationClient({
      baseUrl: "http://runtime.test/api",
      fetch: async () =>
        Response.json(
          {
            ok: false,
            error: "conversation recovery reset required",
            code: "conversation_reset_required",
            reason: "retention_expired",
            oldest_retained_seq: malformed,
            event_head_seq: 100,
          },
          { status: 409 },
        ),
    });
    await assert.rejects(
      invalidReset.summary("web"),
      (error) =>
        error instanceof ConversationDecodeError &&
        error.path === "$response.oldest_retained_seq",
    );
  }
});

test("decodes canonical turn timing and tolerates older runtimes without it", () => {
  const record = turn("timed", 1, 1, {
    started_at: "2026-09-16T00:00:00Z",
    completed_at: "2026-09-16T00:01:23Z",
    duration_ms: 83000,
    execution: { kind: "terminal", outcome: "completed" },
  });
  const decode = (value) => decodeConversationSummaryResponse(summary({ turns: [value] })).turns[0];
  assert.equal(decode(record).started_at, record.started_at);
  assert.equal(decode(record).completed_at, record.completed_at);
  assert.equal(decode(record).duration_ms, 83000);
  const legacy = decode(turn("old", 1));
  assert.equal(legacy.started_at, null);
  assert.equal(legacy.completed_at, null);
  assert.equal(legacy.duration_ms, null);
  for (const invalid of [{ started_at: "invalid" }, { completed_at: 123 }, { duration_ms: -1 }, { duration_ms: Number.MAX_SAFE_INTEGER + 1 }]) {
    assert.throws(() => decode({ ...record, ...invalid }), ConversationDecodeError);
  }
});

test("decodes interrupted terminal turns without a brief", () => {
  const interrupted = turn("interrupted", 1, 1, {
    execution: { kind: "terminal", outcome: "interrupted" },
    result: { kind: "none", reason: { kind: "interrupted" } },
    settled: true,
    attention: { kind: "interrupted" },
  });
  assert.deepEqual(
    decodeConversationSummaryResponse(summary({ turns: [interrupted] })).turns[0],
    {
      ...interrupted,
      started_at: null,
      completed_at: null,
      duration_ms: null,
    },
  );
});

test("pending source and arrival time are decoded without inferring provenance from text", () => {
  const input = { message_id: "task-result", revision: 1, state: "queued", preview: "operator-looking text",
    presentation_class: "task", created_at: "2026-09-16T01:00:00Z" };
  assert.deepEqual(decodeConversationSummaryResponse(summary({ pending_inputs: [input] })).pending_inputs, [input]);
  for (const patch of [{ presentation_class: "made-up" }, { created_at: "invalid" }]) {
    assert.throws(() => decodeConversationSummaryResponse(summary({ pending_inputs: [{ ...input, ...patch }] })), ConversationDecodeError);
  }
});

test("decodes interjection provenance and ordering without requiring it from older servers", () => {
  const input = { message_id: "steer", preview: "Do not restart", presentation_class: "operator",
    interjected: true, activity_key: { event_seq: 42, activity_id: "operator:steer" } };
  const response = summary({ turns: [turn("wake", 1, 2, { presentation_class: "system", inputs: [input], inputs_truncated: true })] });
  const decoded = decodeConversationSummaryResponse(response);
  assert.deepEqual(decoded.turns[0].inputs[0], input);
  assert.equal(decoded.turns[0].inputs_truncated, true);
  input.activity_key.event_seq = Number.MAX_SAFE_INTEGER + 1;
  assert.throws(() => decodeConversationSummaryResponse(response), ConversationDecodeError);
});

test("preserves send-time names on pending and assigned inputs, tolerating older servers", () => {
  const inputs = [
    { message_id: "alice", preview: "First", actor_display_name: "Alice" },
    { message_id: "bob", preview: "Follow-up", actor_display_name: "Bob", interjected: true },
    { message_id: "local", preview: "Local" },
    { message_id: "legacy", preview: "Old", actor_display_name: null },
  ];
  const decoded = decodeConversationSummaryResponse(summary({
    turns: [turn("senders", 1, 1, { inputs })],
    pending_inputs: inputs.map((input) => ({ ...input, state: "queued", revision: 1 })),
  }));
  for (const decodedInputs of [decoded.turns[0].inputs, decoded.pending_inputs]) {
    assert.deepEqual(decodedInputs.map((input) => input.actor_display_name), ["Alice", "Bob", undefined, undefined]);
  }
  assert.equal(decoded.turns[0].inputs[1].interjected, true);
});


test("decodes optional task result cards and rejects invalid statuses", () => {
  const task_result = { task_id: "task", status: "completed", summary: "Build", preview: "done", response_message_id: null };
  const payload = summary({ pending_inputs: [{ message_id: "message", revision: 1, state: "queued", task_result }] });
  assert.deepEqual(decodeConversationSummaryResponse(payload).pending_inputs[0].task_result, task_result);
  payload.pending_inputs[0].task_result.status = "invalid";
  assert.throws(() => decodeConversationSummaryResponse(payload), ConversationDecodeError);
});

test("task cards tolerate omitted nullable fields on pending and assigned inputs", () => {
  const task_result = { task_id: "task", status: "completed", preview: "done", runtime_only: true };
  const input = { message_id: "result", preview: "done", task_result };
  const decoded = decodeConversationSummaryResponse(summary({
    pending_inputs: [{ ...input, revision: 1, state: "queued" }],
    turns: [turn("runtime", 1, 1, { inputs: [input] })],
  }));
  for (const card of [decoded.pending_inputs[0].task_result, decoded.turns[0].inputs[0].task_result]) {
    assert.equal(card.summary, null);
    assert.equal(card.response_message_id, null);
    assert.equal(card.runtime_only, true);
  }
});

test("decodes whitelisted model activities and rejects unbounded statuses", () => {
  const request = decodeConversationActivity({
    kind: "model_request",
    id: "model_request:turn-10:1",
    key: { event_seq: 12, activity_id: "model_request:turn-10:1" },
    revision: 2,
    summary: "fixture/fixture@default/primary · succeeded · 12ms",
    provider: "fixture",
    model_ref: "fixture@default/primary",
    dispatch_reason: "initial",
    status: "succeeded",
    duration_ms: 12,
  });
  assert.equal(request.kind, "model_request");
  assert.equal(request.status, "succeeded");
  assert.equal(request.duration_ms, 12);
  assert.equal("failure_kind" in request, false);

  const failed = decodeConversationActivity({
    kind: "model_request",
    id: "model_request:turn-10:2",
    key: { event_seq: 13, activity_id: "model_request:turn-10:2" },
    revision: 1,
    summary: "fixture/fixture@default/primary · failed · timeout",
    provider: "fixture",
    model_ref: "fixture@default/primary",
    dispatch_reason: "retry",
    status: "failed",
    failure_kind: "timeout",
  });
  assert.equal(failed.failure_kind, "timeout");

  const switched = decodeConversationActivity({
    kind: "model_switch",
    id: "model_switch:turn-10:1",
    key: { event_seq: 14, activity_id: "model_switch:turn-10:1" },
    revision: 1,
    summary: "fixture@default/primary -> fixture@default/fallback · retry",
    from_provider: "fixture",
    from_model_ref: "fixture@default/primary",
    to_provider: "fixture",
    to_model_ref: "fixture@default/fallback",
    reason_category: "retry",
  });
  assert.equal(switched.to_model_ref, "fixture@default/fallback");

  assert.throws(
    () =>
      decodeConversationActivity({
        kind: "model_request",
        id: "model_request:turn-10:3",
        key: { event_seq: 15, activity_id: "model_request:turn-10:3" },
        revision: 1,
        summary: "unbounded",
        provider: "fixture",
        model_ref: "fixture@default/primary",
        dispatch_reason: "initial",
        status: "raw_error_body",
      }),
    (error) =>
      error instanceof ConversationDecodeError && error.path === "$.status",
  );
});
