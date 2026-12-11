import { afterEach, describe, expect, it, vi } from "vitest";

import {
  ConversationHttpError,
  CONVERSATION_QUERY_VERSION,
  CONVERSATION_SCHEMA_VERSION,
  decodeConversationSummaryResponse,
  type ConversationSnapshotCacheEntry,
} from "@holon/conversation-sdk";
import type {
  ConversationClientLike,
  ConversationStreamItem,
} from "@holon/conversation-sdk";

import {
  acquireConversationScope,
  recoveryDisplayView,
  CONVERSATION_SCOPE_KEEP_ALIVE,
  activeConversationScopeCount,
  conversationScopeKey,
  conversationCacheKey,
  resolveConversationScopeKey,
  disposeAllConversationScopes,
  idleConversationScopeCount,
  peekConversationScope,
  releaseConversationScope,
  setConversationNavigationActive,
  useConversationScopeStore,
} from "./conversation-scope-store";

class StreamQueue {
  #items: unknown[] = [];
  #waiters: Array<(result: { done: boolean; value?: unknown }) => void> = [];
  #closed = false;

  push(item: unknown): void {
    const waiter = this.#waiters.shift();
    if (waiter !== undefined) {
      waiter({ done: false, value: item });
    } else {
      this.#items.push(item);
    }
  }

  async *iterate(signal: AbortSignal) {
    while (true) {
      const item = this.#items.shift();
      if (item !== undefined) {
        yield item;
        continue;
      }
      if (this.#closed) return;
      await new Promise<void>((resolve, reject) => {
        const waiter = (result: { done: boolean; value?: unknown }) => {
          signal.removeEventListener("abort", onAbort);
          if (result.done) {
            resolve();
            return;
          }
          this.#items.push(result.value);
          resolve();
        };
        const onAbort = () => {
          const index = this.#waiters.indexOf(waiter);
          if (index !== -1) this.#waiters.splice(index, 1);
          reject(signal.reason ?? new Error("aborted"));
        };
        signal.addEventListener("abort", onAbort, { once: true });
        this.#waiters.push(waiter);
      });
    }
  }
}

function summarySnapshot(throughSeq = 10) {
  return {
    schema_version: 1,
    query_version: 1,
    runtime_id: "runtime-a",
    event_log_epoch: "epoch-a",
    visibility_scope_id: "scope-a",
    snapshot_through_seq: throughSeq,
    event_head_seq: throughSeq,
    oldest_retained_seq: 1,
    snapshot_cursor: `checkpoint-${throughSeq}`,
    turns: [
      {
        turn_id: `turn-${throughSeq}`,
        key: { turn_index: throughSeq, turn_id: `turn-${throughSeq}` },
        revision: 1,
        presentation_class: "operator",
        execution: { kind: "active" },
        result: { kind: "pending" },
        settled: false,
        attention: null,
        detail_coverage: { kind: "complete" },
        brief_ids: [],
      },
    ],
    active_turns: [],
    pending_inputs: [],
    next_before_cursor: null,
    has_more: false,
  };
}

function fakeClient() {
  const hub = new StreamQueue();
  const calls = { capability: 0, summary: 0, stream: 0, open: 0 };
  const client: ConversationClientLike = {
    baseUrl: "http://fake.local/api",
    async requireCapability() {
      calls.capability += 1;
      return { ok: true };
    },
    async summary() {
      calls.summary += 1;
      return { summary: summarySnapshot(), etag: null } as never;
    },
    async activities() {
      throw new Error("not used");
    },
    async brief() {
      throw new Error("not used");
    },
    async *stream(_agent, options): AsyncGenerator<ConversationStreamItem> {
      calls.stream += 1;
      calls.open += 1;
      try { yield* hub.iterate(options?.signal ?? new AbortController().signal) as AsyncGenerator<ConversationStreamItem>; }
      finally { calls.open -= 1; }
    },
  };
  return { client, hub, calls };
}

async function waitFor(predicate: () => boolean, timeoutMs = 2_000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (predicate()) return;
    await new Promise((resolve) => setTimeout(resolve, 1));
  }
  expect(predicate()).toBe(true);
}

const sleep = async () => {};

afterEach(() => {
  disposeAllConversationScopes();
});

describe("conversation scope store", () => {
  it("starts a cold independently admitted history scope, then pauses it on release", async () => {
    const { client, calls } = fakeClient();
    const options = { key: "cold-history", agentId: "child", baseUrl: client.baseUrl,
      clientFactory: () => client, readOnly: true, historyRead: true };
    const history = acquireConversationScope(options);
    await waitFor(() => calls.stream === 1);
    expect(history.controller.view().turns).toHaveLength(1);
    releaseConversationScope(options.key, true, true);
    expect(history.controller.status.kind).toBe("paused");
    const summaryCalls = calls.summary;
    acquireConversationScope({ ...options, historyRead: false });
    await Promise.resolve();
    expect(calls.summary).toBe(summaryCalls);
    expect(history.controller.status.kind).toBe("paused");
  });

  it("retains independently acquired history after stream failure without raw events", async () => {
    const { client, calls } = fakeClient();
    client.stream = async function* () { calls.stream += 1; throw new TypeError("Failed to fetch"); };
    acquireConversationScope({ key: "history-stream-failure", agentId: "child",
      baseUrl: client.baseUrl, clientFactory: () => client, readOnly: true, historyRead: true,
      controllerOptions: { sleep, retry: { maxAttempts: 0 } } });
    await waitFor(() => useConversationScopeStore.getState().scopes["history-stream-failure"]?.status.kind === "recoverable_error");
    const snapshot = useConversationScopeStore.getState().scopes["history-stream-failure"];
    expect(snapshot.displayView?.turns[0].turn_id).toBe("turn-10");
    expect(calls.summary).toBe(1);
  });

  it("retains a pending cache restore across access admission when the summary is unavailable", async () => {
    const { client, calls } = fakeClient();
    client.summary = async () => {
      calls.summary += 1;
      throw new ConversationHttpError(503, { ok: false, error: "unavailable" });
    };
    let finishRead!: (entry: ConversationSnapshotCacheEntry) => void;
    const pending = new Promise<ConversationSnapshotCacheEntry>((resolve) => { finishRead = resolve; });
    const load = vi.fn(() => pending);
    const key = "pending-preview";
    const options = { key, agentId: "child", baseUrl: client.baseUrl, clientFactory: () => client,
      controllerOptions: {
        snapshotCache: { load, store: async () => {} },
        sleep: () => new Promise<void>(() => {}),
      } };
    const preview = acquireConversationScope({ ...options, readOnly: true });
    expect(load).toHaveBeenCalledTimes(1);
    expect(calls.capability).toBe(0);
    releaseConversationScope(key, true);
    expect(preview.controller.status.kind).toBe("paused");
    const admitted = acquireConversationScope(options);
    expect(admitted.controller).toBe(preview.controller);
    const snapshot = summarySnapshot();
    finishRead({
      summary: decodeConversationSummaryResponse({
        ...snapshot,
        schema_version: CONVERSATION_SCHEMA_VERSION,
        query_version: CONVERSATION_QUERY_VERSION,
        turns: snapshot.turns.map((turn) => ({ ...turn, inputs: [] })),
      }),
      etag: null,
    });
    await waitFor(() => admitted.controller.status.kind === "reconnecting");
    expect(useConversationScopeStore.getState().scopes[key].displayView?.turns.map((turn) => turn.turn_id))
      .toEqual(["turn-10"]);
    expect(load).toHaveBeenCalledTimes(1);
    expect(calls.summary).toBe(1);
  });

  it("reattaches warm history without restarting the same controller until verified", async () => {
    const { client, calls } = fakeClient();
    const options = { key: "warm-preview", agentId: "child", baseUrl: client.baseUrl, clientFactory: () => client };
    const first = acquireConversationScope(options);
    await waitFor(() => first.controller.status.kind === "ready");
    const before = first.controller.view();
    releaseConversationScope(options.key);
    const requests = { ...calls };
    const preview = acquireConversationScope({ ...options, readOnly: true });
    expect(preview.controller).toBe(first.controller);
    expect(preview.controller.view()).toEqual(before);
    expect(preview.controller.status.kind).toBe("paused");
    await Promise.resolve();
    expect(calls.summary).toBe(requests.summary);
    expect(calls.stream).toBe(requests.stream);
    releaseConversationScope(options.key, true);
    const verified = acquireConversationScope(options);
    expect(verified.controller).toBe(first.controller);
    await waitFor(() => calls.stream > requests.stream);
  });

  it("isolates scopes by incarnation while retaining remote and login identity", () => {
    const user = { authMethod: "token", userId: "alice" };
    const oldKey = resolveConversationScopeKey("local", "child", user, 1);
    const newKey = resolveConversationScopeKey("local", "child", user, 2);
    const { client } = fakeClient();
    const first = acquireConversationScope({
      key: oldKey, agentId: "child", baseUrl: client.baseUrl, clientFactory: () => client,
    });
    const second = acquireConversationScope({
      key: newKey, agentId: "child", baseUrl: client.baseUrl, clientFactory: () => client,
    });
    expect(second.controller).not.toBe(first.controller);
    expect(newKey).not.toBe(oldKey);
    expect(newKey).not.toBe(resolveConversationScopeKey("local", "child", { ...user, userId: "bob" }, 2));
    expect(newKey).not.toBe(resolveConversationScopeKey("remote", "child", user, 2));
    expect(newKey).not.toBe(resolveConversationScopeKey("local", "child", undefined, 2));
    expect(conversationCacheKey("local", user, 1)).not.toBe(conversationCacheKey("local", user, 2));
    expect(conversationCacheKey("local", undefined, 1)).toBeUndefined();
    expect(resolveConversationScopeKey("local", "child", user)).toBe(conversationScopeKey(conversationCacheKey("local", user)!, "child"));
  });

  it("never publishes or caches the first summary if the admitted agent is rebuilt", async () => {
    const { client, calls } = fakeClient();
    let incarnation = 1;
    const fetchIdentity = vi.fn(async () => new Response(JSON.stringify({
      identity: { incarnation, status: "active" },
    }), { headers: { "content-type": "application/json" } }));
    client.summary = async () => {
      calls.summary += 1;
      incarnation = 2;
      return { summary: summarySnapshot(99), etag: "new-agent" } as never;
    };
    const stored = vi.fn(async () => {});
    const cleared = vi.fn(async () => {});
    const observed: Array<string | null> = [];
    const key = conversationScopeKey("local", "child", 1);
    const unsubscribe = useConversationScopeStore.subscribe(() => observed.push(firstMirrorTurn(key)));
    const { controller } = acquireConversationScope({
      key, agentId: "child", incarnation: 1, baseUrl: client.baseUrl,
      fetchImpl: fetchIdentity, clientFactory: () => client,
      controllerOptions: { snapshotCache: { load: async () => null, store: stored, clear: cleared } },
    });
    await waitFor(() => controller.status.kind === "recoverable_error");
    unsubscribe();
    expect(fetchIdentity).toHaveBeenCalledTimes(2);
    expect(calls.summary).toBe(1);
    expect(calls.stream).toBe(0);
    expect(observed).not.toContain("turn-99");
    expect(controller.view().turns).toHaveLength(0);
    expect(stored).not.toHaveBeenCalled();
    await waitFor(() => cleared.mock.calls.length === 1);
    expect(controller.status).toMatchObject({ error: { status: 403, body: { retryable: false } } });
  });

  it("clears a mounted conversation on replacement before yielding the next stream item", async () => {
    const { client, hub, calls } = fakeClient();
    let incarnation = 1;
    const { controller } = acquireConversationScope({
      key: conversationScopeKey("local", "mounted", 1), agentId: "mounted", incarnation: 1,
      baseUrl: client.baseUrl, clientFactory: () => client,
      fetchImpl: async () => new Response(JSON.stringify({ identity: { incarnation, status: "active" } })),
    });
    await waitFor(() => calls.stream === 1);
    expect(controller.view().turns).toHaveLength(1);
    incarnation = 2;
    hub.push({ type: "reset_required", reset: {
      type: "reset_required", reason: "retention_expired", oldest_retained_seq: 1, event_head_seq: 20,
    } });
    await waitFor(() => controller.status.kind === "recoverable_error");
    expect(controller.view().turns).toHaveLength(0);
    // The reset was not applied and no rebootstrap/reconnect occurred.
    expect(calls.summary).toBe(1);
    expect(calls.stream).toBe(1);
    expect(calls.open).toBe(0);
  });

  it("publishes the located window for display while preserving live tail authority", async () => {
    const { client } = fakeClient();
    const historical = summarySnapshot(5);
    client.locateSource = async () => ({
      status: "located",
      target: { kind: "turn", turn_id: "turn-5" },
      window: {
        ...historical,
        next_after_cursor: "after-5",
        coverage: {
          has_older: false, has_newer: true,
          reaches_oldest: true, reaches_latest: false,
          first_turn_key: { turn_index: 5, turn_id: "turn-5" },
          last_turn_key: { turn_index: 5, turn_id: "turn-5" },
          membership_upper_bound: { turn_index: 10, turn_id: "turn-10" },
        },
      },
    }) as never;
    const key = conversationScopeKey("local", "history-display");
    const { controller } = acquireConversationScope({
      key, agentId: "history-display", baseUrl: "http://fake.local/api",
      clientFactory: () => client, controllerOptions: { sleep },
    });
    await waitFor(() => controller.status.kind === "ready");
    await controller.locateSource("turn:turn-5");
    expect(controller.browseState()?.status).toBe("ready");
    const mirror = useConversationScopeStore.getState().scopes[key];
    expect(mirror.displayView?.turns[0].turn_id).toBe("turn-5");
    expect(mirror.displayView?.checkpoint).toBeNull();
    expect(mirror.view?.turns[0].turn_id).toBe("turn-10");
    expect(mirror.view?.checkpoint).toBe("checkpoint-10");
    expect(mirror.browsing).toBe(true);

    controller.returnToLatest();
    const latest = useConversationScopeStore.getState().scopes[key];
    expect(latest.displayView).toBe(latest.view);
    expect(latest.browsing).toBe(false);
  });

  it("keeps a live-connected browse window gated until explicitly returning to latest", async () => {
    const { client } = fakeClient();
    const located = summarySnapshot();
    client.locateSource = async () => ({
      status: "located",
      target: { kind: "turn", turn_id: "turn-10" },
      window: {
        ...located,
        next_after_cursor: null,
        coverage: {
          has_older: false, has_newer: false,
          reaches_oldest: true, reaches_latest: true,
          first_turn_key: { turn_index: 10, turn_id: "turn-10" },
          last_turn_key: { turn_index: 10, turn_id: "turn-10" },
          membership_upper_bound: { turn_index: 10, turn_id: "turn-10" },
        },
      },
    }) as never;
    const key = conversationScopeKey("local", "live-browse");
    const { controller } = acquireConversationScope({
      key, agentId: "live-browse", baseUrl: "http://fake.local/api",
      clientFactory: () => client, controllerOptions: { sleep },
    });
    await waitFor(() => controller.status.kind === "ready");
    await controller.locateSource("turn:turn-10");
    expect(controller.browseState()?.liveConnected).toBe(true);
    const mirror = useConversationScopeStore.getState().scopes[key];
    expect(mirror.navigationActive).toBeFalsy();
    expect(mirror.browsing).toBe(true);
    expect(mirror.displayView?.checkpoint).toBeNull();
    expect(mirror.displayView?.through_seq).toBeNull();
    expect(mirror.view?.checkpoint).toBe("checkpoint-10");

    controller.returnToLatest();
    const latest = useConversationScopeStore.getState().scopes[key];
    expect(latest.browsing).toBe(false);
    expect(latest.displayView).toBe(latest.view);
    expect(latest.displayView?.checkpoint).toBe("checkpoint-10");
  });

  it("preserves navigation read gates through controller publishes without repeat updates", async () => {
    const { client } = fakeClient();
    const key = conversationScopeKey("local", "located");
    setConversationNavigationActive(key, true);
    const first = acquireConversationScope({
      key, agentId: "located", baseUrl: "http://fake.local/api",
      clientFactory: () => client, controllerOptions: { sleep },
    });
    await waitFor(() => first.controller.status.kind === "ready");
    expect(useConversationScopeStore.getState().scopes[key]?.navigationActive).toBe(true);
    const version = useConversationScopeStore.getState().scopes[key]?.version;
    setConversationNavigationActive(key, true);
    expect(useConversationScopeStore.getState().scopes[key]?.version).toBe(version);
    setConversationNavigationActive(key, false);
    expect(useConversationScopeStore.getState().scopes[key]?.navigationActive).toBe(false);
  });

  it("shares one controller per scope key and retains its data after last release", async () => {
    const { client, calls } = fakeClient();
    const key = conversationScopeKey("local", "web");
    const first = acquireConversationScope({
      key,
      agentId: "web",
      baseUrl: "http://fake.local/api",
      clientFactory: () => client,
      controllerOptions: { sleep, random: () => 0.5 },
    });
    const second = acquireConversationScope({
      key,
      agentId: "web",
      baseUrl: "http://fake.local/api",
      clientFactory: () => client,
      controllerOptions: { sleep, random: () => 0.5 },
    });
    expect(second.controller).toBe(first.controller);
    await waitFor(() => first.controller.status.kind === "ready");
    expect(calls.capability).toBe(1);
    expect(calls.summary).toBe(1);
    expect(peekConversationScope(key)).not.toBeNull();

    releaseConversationScope(key);
    // Last release retains the data but closes the idle stream.
    expect(peekConversationScope(key)).not.toBeNull();
    releaseConversationScope(key);
    expect(peekConversationScope(key)).not.toBeNull();
    expect(idleConversationScopeCount()).toBe(1);
    await waitFor(() => calls.open === 0);

    const third = acquireConversationScope({
      key,
      agentId: "web",
      baseUrl: "http://fake.local/api",
      clientFactory: () => client,
      controllerOptions: { sleep, random: () => 0.5 },
    });
    expect(third.controller).toBe(first.controller);
    expect(calls.capability).toBe(1);
    expect(calls.summary).toBe(1);
    expect(idleConversationScopeCount()).toBe(0);
    await waitFor(() => calls.stream === 2);
    expect(calls.open).toBe(1);
  });

  it("publishes view snapshots into the mirror store", async () => {
    const { client } = fakeClient();
    const key = conversationScopeKey("local", "web");
    acquireConversationScope({
      key,
      agentId: "web",
      baseUrl: "http://fake.local/api",
      clientFactory: () => client,
      controllerOptions: { sleep, random: () => 0.5 },
    });
    await waitFor(() => firstMirrorTurn(key) === "turn-10");
    const mirror = useConversationScopeStore.getState().scopes[key];
    expect(mirror?.status.kind).toBe("ready");
    expect(mirror?.view?.turns).toHaveLength(1);
    expect(mirror?.version).toBeGreaterThan(0);
    releaseConversationScope(key);
  });

  it("isolates scopes per agent", () => {
    const { client } = fakeClient();
    const keyA = conversationScopeKey("local", "agent-a");
    const keyB = conversationScopeKey("local", "agent-b");
    const a = acquireConversationScope({
      key: keyA,
      agentId: "agent-a",
      baseUrl: "http://fake.local/api",
      clientFactory: () => client,
      controllerOptions: { sleep, random: () => 0.5 },
    });
    const b = acquireConversationScope({
      key: keyB,
      agentId: "agent-b",
      baseUrl: "http://fake.local/api",
      clientFactory: () => client,
      controllerOptions: { sleep, random: () => 0.5 },
    });
    expect(a.controller).not.toBe(b.controller);
    expect(activeConversationScopeCount()).toBe(2);
    releaseConversationScope(keyA);
    releaseConversationScope(keyB);
    expect(idleConversationScopeCount()).toBe(2);
  });

  it("evicts idle scopes in LRU order beyond the keep-alive budget", async () => {
    const scopes = ["a", "b", "c", "d"].map((agent) => {
      const fake = fakeClient();
      return {
        agent,
        fake,
        key: conversationScopeKey("local", agent),
        handle: acquireConversationScope({
          key: conversationScopeKey("local", agent),
          agentId: agent,
          baseUrl: "http://fake.local/api",
          clientFactory: () => fake.client,
          controllerOptions: { sleep, random: () => 0.5 },
        }),
      };
    });
    await waitFor(() => scopes.every(({ handle }) => handle.controller.status.kind === "ready"));
    for (const { key } of scopes) {
      releaseConversationScope(key);
    }
    expect(idleConversationScopeCount()).toBe(CONVERSATION_SCOPE_KEEP_ALIVE);
    // "a" was released first and is the LRU victim.
    expect(peekConversationScope(scopes[0].key)).toBeNull();
    expect(useConversationScopeStore.getState().scopes[scopes[0].key]).toBeUndefined();
    for (const scope of scopes.slice(1)) {
      expect(peekConversationScope(scope.key)).not.toBeNull();
    }

    // Reacquiring a kept-alive scope reuses the controller without refetching.
    const reused = acquireConversationScope({
      key: scopes[1].key,
      agentId: scopes[1].agent,
      baseUrl: "http://fake.local/api",
      clientFactory: () => scopes[1].fake.client,
      controllerOptions: { sleep, random: () => 0.5 },
    });
    expect(reused.controller).toBe(scopes[1].handle.controller);
    expect(scopes[1].fake.calls.summary).toBe(1);
    expect(idleConversationScopeCount()).toBe(2);
  });

  it("restarts a kept-alive controller that died while idle", async () => {
    const { client, calls } = fakeClient();
    let capabilityAttempts = 0;
    (client as { requireCapability: () => Promise<unknown> }).requireCapability =
      async () => {
        capabilityAttempts += 1;
        if (capabilityAttempts === 1) {
          throw new (class CapabilityError extends Error {})();
        }
        return { ok: true };
      };
    const key = conversationScopeKey("local", "web");
    const first = acquireConversationScope({
      key,
      agentId: "web",
      baseUrl: "http://fake.local/api",
      clientFactory: () => client,
      controllerOptions: { sleep, random: () => 0.5 },
    });
    await waitFor(() => first.controller.status.kind === "terminal_error");
    releaseConversationScope(key);
    const second = acquireConversationScope({
      key,
      agentId: "web",
      baseUrl: "http://fake.local/api",
      clientFactory: () => client,
      controllerOptions: { sleep, random: () => 0.5 },
    });
    expect(second.controller).toBe(first.controller);
    await waitFor(() => second.controller.status.kind === "ready");
    expect(capabilityAttempts).toBeGreaterThanOrEqual(2);
  });
});

function firstMirrorTurn(key: string): string | null {
  const turn = useConversationScopeStore.getState().scopes[key]?.view?.turns[0];
  return turn?.turn_id ?? null;
}


describe("conversation recovery presentation", () => {
  it("retains the previous display while the protocol reboots, then replaces it atomically", async () => {
    const { client, hub, calls } = fakeClient();
    const handle = acquireConversationScope({ key: "recovery", agentId: "web", baseUrl: client.baseUrl,
      clientFactory: () => client, controllerOptions: { sleep, random: () => 0.5 } });
    await waitFor(() => calls.stream === 1);
    const previous = useConversationScopeStore.getState().scopes.recovery.displayView;
    let release!: () => void;
    client.summary = async () => {
      await new Promise<void>((resolve) => { release = resolve; });
      return { summary: summarySnapshot(20), etag: null } as never;
    };
    hub.push({ type: "reset_required", reset: { type: "reset_required", reason: "retention_expired",
      oldest_retained_seq: 5, event_head_seq: 20, hint: "expired" } });
    await waitFor(() => release !== undefined);
    const recovering = useConversationScopeStore.getState().scopes.recovery;
    expect(recovering.view?.turns).toHaveLength(0);
    expect(recovering.displayView?.turns).toEqual(previous?.turns);
    expect(recovering.displayView?.checkpoint).toBeNull();
    expect(handle.controller.view().scope).toBeNull();
    release();
    await waitFor(() => calls.stream === 2);
    const recovered = useConversationScopeStore.getState().scopes.recovery;
    expect(recovered.displayView).toBe(recovered.view);
    expect(recovered.displayView?.turns[0].turn_id).toBe("turn-20");
  });

  it("drops retained content for identity resets and access errors", async () => {
    const { client, calls } = fakeClient();
    acquireConversationScope({ key: "boundaries", agentId: "web", baseUrl: client.baseUrl,
      clientFactory: () => client, controllerOptions: { sleep } });
    await waitFor(() => calls.stream === 1);
    const previous = useConversationScopeStore.getState().scopes.boundaries.view!;
    const empty = { ...previous, scope: null, turns: [], details: [], checkpoint: null };
    for (const reason of ["event_log_epoch_mismatch", "agent_not_found", "cursor_rejected", "schema_version_mismatch", "query_version_mismatch"] as const) {
      const next = { ...empty, reset_reason: reason };
      expect(recoveryDisplayView(previous, next, { kind: "loading" })).toBe(next);
    }
    const reset = { ...empty, reset_reason: "stream_recovery_failed" as const };
    expect(recoveryDisplayView(previous, reset, { kind: "recoverable_error", error: new Error("access revoked") })).toBe(reset);
  });
});
