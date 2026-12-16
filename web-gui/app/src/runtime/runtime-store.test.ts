import { afterEach, describe, expect, it, vi } from "vitest";

import type { ConversationStateView, ConversationSummaryResponse } from "@holon/conversation-sdk";

import {
  agentBriefPatchFromEvents,
  agentDetailErrorKind,
  backfillRetryDelayMs,
  isSessionCacheContextCurrent,
  markResumeReconciliationScheduled,
  mergeBootstrapAgentState,
  mergeAgentDetailIntoSession,
  modelCatalogCacheKey,
  READ_MARKER_ADVANCE_QUIET_WINDOW_MS,
  observerSyncDiagnostics,
  clearStoredRuntimeConnectionToken,
  resetSessionsForResume,
  resetTransientRuntimeStateForResume,
  readStoredRuntimeConnectionConfig,
  reconcileFoldedSubagentsOnRosterSnapshot,
  runWithConcurrencyLimit,
  retryPendingReadMarker,
  skillDetailCacheKey,
  useRuntimeStore,
  writeStoredRuntimeConnectionConfig,
} from "./runtime-store";
import { useResumeAdmission } from "./selected-agent-refresh-context";
import type { BriefReadStateDto, StreamEventEnvelopeDto } from "./client";
import {
  getRuntimeTraceRecords,
  setRuntimeTraceEnabled,
} from "./runtime-trace";
import {
  resolveConversationScopeKey,
  useConversationScopeStore,
} from "./conversation-scope-store";
import type { AgentSessionState } from "./runtime-store";
import { createSessionProjectionState, reduceSessionProjection } from "./session-projection";
import type { AgentSummary } from "./types";

/** Seeds the conversation scope mirror the read-marker gate consumes. */
function seedReadyConversationScope(agentId: string, gate: { navigationActive?: boolean; browsing?: boolean; throughSeq?: number } = {}, scopeKey?: string): void {
  const { throughSeq = 8, ...navigation } = gate;
  useRuntimeStore.setState((state) => ({
    discovery: { ...state.discovery, identity: {
      runtimeId: "runtime-1", visibilityScopeId: "scope-1", eventLogEpoch: "epoch-1",
    } },
  }));
  useConversationScopeStore.setState({
    scopes: {
      [scopeKey ?? resolveConversationScopeKey("local", agentId, useRuntimeStore.getState().currentUser)]: {
        status: { kind: "ready" },
        view: { scope: {
          agent_id: agentId, runtime_id: "runtime-1", visibility_scope_id: "scope-1", event_log_epoch: "epoch-1",
        }, through_seq: throughSeq, reset_reason: null } as ConversationStateView,
        displayView: null,
        version: 1,
        ...navigation,
      },
    },
  });
}

const OBSERVER_SYNC_CAPABILITIES = [
  "agents.roster-snapshot.v1",
  "agents.projection-snapshot.v1",
  "events.projection-effect.v1",
  "briefs.atomic-created-event.v1",
];

describe("resolved file locations", () => {
  it("opens a resolved file in its execution-root-scoped browser", () => {
    const previous = useRuntimeStore.getState();
    try {
      useRuntimeStore.setState({
        rightPanelOpen: false,
        rightPanelView: undefined,
        rightPanelViewStack: [],
      });
      useRuntimeStore.getState().openResolvedFile("agent-a", {
        workspaceId: "ws-a",
        executionRootId: "root-a",
        path: "docs/readme.md",
        absolutePath: "/workspace/docs/readme.md",
        kind: "file",
        rootKind: "git_worktree_root",
      });
      expect(useRuntimeStore.getState().rightPanelView).toEqual({
        kind: "file_browser",
        agentId: "agent-a",
        workspaceId: "ws-a",
        executionRootId: "root-a",
        initialPath: "docs",
        initialFilePath: "docs/readme.md",
      });
    } finally {
      useRuntimeStore.setState(previous, true);
    }
  });

  it("opens a resolved directory without treating it as an initial file", () => {
    const previous = useRuntimeStore.getState();
    try {
      useRuntimeStore.setState({
        rightPanelOpen: false,
        rightPanelView: undefined,
        rightPanelViewStack: [],
      });
      useRuntimeStore.getState().openResolvedFile("agent-a", {
        workspaceId: "ws-a",
        executionRootId: "root-a",
        path: "docs/generated",
        absolutePath: "/workspace/docs/generated",
        kind: "directory",
        rootKind: "git_worktree_root",
      });
      expect(useRuntimeStore.getState().rightPanelView).toEqual({
        kind: "file_browser",
        agentId: "agent-a",
        workspaceId: "ws-a",
        executionRootId: "root-a",
        initialPath: "docs/generated",
        initialFilePath: undefined,
      });
    } finally {
      useRuntimeStore.setState(previous, true);
    }
  });
});

class MemoryStorage implements Storage {
  private readonly items = new Map<string, string>();

  get length() {
    return this.items.size;
  }

  clear(): void {
    this.items.clear();
  }

  getItem(key: string): string | null {
    return this.items.get(key) ?? null;
  }

  key(index: number): string | null {
    return Array.from(this.items.keys())[index] ?? null;
  }

  removeItem(key: string): void {
    this.items.delete(key);
  }

  setItem(key: string, value: string): void {
    this.items.set(key, value);
  }
}

function sessionState(overrides: Partial<AgentSessionState> = {}): AgentSessionState {
  return {
    ...createSessionProjectionState(),
    loading: false,
    liveStatus: "idle",
    contentStatus: "unknown",
    syncStatus: "idle",
    sendingPrompt: false,
    abortingRun: false,
    pendingOperatorPrompts: [],
    detail: null,
    workItemDetailsById: {},
    taskDetailsById: {},
    toolExecutionDetailsById: {},
    ...overrides,
  };
}

describe("sendOperatorPrompt", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("reports UUID generation failures instead of silently ignoring the send", async () => {
    const previous = useRuntimeStore.getState();
    useRuntimeStore.setState({
      ...previous,
      sessionsByAgentId: {
        "agent-a": sessionState(),
      },
    }, true);
    vi.stubGlobal("crypto", {});

    try {
      await expect(
        useRuntimeStore.getState().sendOperatorPrompt("agent-a", "hello"),
      ).rejects.toThrow("Secure random number generation is unavailable");

      expect(useRuntimeStore.getState().sessionsByAgentId["agent-a"]).toMatchObject({
        sendingPrompt: false,
        promptError: "Secure random number generation is unavailable",
      });
    } finally {
      useRuntimeStore.setState(previous, true);
    }
  });
});

describe("abortCurrentRun", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  function abortFetchMock(handlers: {
    abort?: (init?: RequestInit) => Response;
  } = {}) {
    vi.stubGlobal("window", {
      localStorage: new MemoryStorage(),
      sessionStorage: new MemoryStorage(),
      setTimeout,
      clearTimeout,
      location: { hostname: "localhost", protocol: "http:" },
    });
    return vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.endsWith("/control/agents/agent-a/current-run/abort")) {
        return handlers.abort
          ? handlers.abort(init)
          : jsonResponse({ ok: true, aborted: true });
      }
      if (url.endsWith("/handshake")) {
        return jsonResponse({ capabilities: OBSERVER_SYNC_CAPABILITIES });
      }
      if (url.endsWith("/agents/list")) return jsonResponse([]);
      if (url.endsWith("/agents/snapshot")) {
        return jsonResponse({
          contract_version: 1,
          runtime_id: "runtime-1",
          event_log_epoch: "epoch-1",
          visibility_scope_id: "scope-1",
          agents: [],
        });
      }
      throw new Error(`Unexpected request: ${url}`);
    });
  }

  it("posts a turn-scoped abort with the current run id", async () => {
    const bodies: unknown[] = [];
    const fetchMock = abortFetchMock({
      abort: (init) => {
        bodies.push(init?.body ? JSON.parse(String(init.body)) : undefined);
        return jsonResponse({ ok: true, aborted: true });
      },
    });
    vi.stubGlobal("fetch", fetchMock);
    await useRuntimeStore.getState().setRuntimeConnection({ mode: "local" });

    useRuntimeStore.setState({
      sessionsByAgentId: { "agent-a": sessionState() },
    });

    await useRuntimeStore.getState().abortCurrentRun("agent-a", "run-1");

    expect(bodies).toEqual([
      { run_id: "run-1", mode: "idle_after_abort", authority_class: "operator_instruction" },
    ]);
    expect(useRuntimeStore.getState().sessionsByAgentId["agent-a"]).toMatchObject({
      abortingRun: false,
      abortError: undefined,
    });
  });

  it("treats stale run conflicts as benign convergence instead of an error", async () => {
    const fetchMock = abortFetchMock({
      abort: () =>
        new Response(
          JSON.stringify({
            error: "stale run_id run-old; current run is run-new",
            code: "stale_run_id",
          }),
          { status: 409, headers: { "content-type": "application/json" } },
        ),
    });
    vi.stubGlobal("fetch", fetchMock);
    await useRuntimeStore.getState().setRuntimeConnection({ mode: "local" });

    useRuntimeStore.setState({
      sessionsByAgentId: { "agent-a": sessionState() },
    });

    await useRuntimeStore.getState().abortCurrentRun("agent-a", "run-old");

    expect(useRuntimeStore.getState().sessionsByAgentId["agent-a"]).toMatchObject({
      abortingRun: false,
      abortError: undefined,
    });
  });

  it("surfaces abort failures as abortError and rethrows", async () => {
    const fetchMock = abortFetchMock({
      abort: () =>
        new Response(JSON.stringify({ error: "gateway exploded" }), {
          status: 502,
          headers: { "content-type": "application/json" },
        }),
    });
    vi.stubGlobal("fetch", fetchMock);
    await useRuntimeStore.getState().setRuntimeConnection({ mode: "local" });

    useRuntimeStore.setState({
      sessionsByAgentId: { "agent-a": sessionState() },
    });

    await expect(
      useRuntimeStore.getState().abortCurrentRun("agent-a", "run-1"),
    ).rejects.toThrow("current-run/abort failed with 502");

    expect(useRuntimeStore.getState().sessionsByAgentId["agent-a"]).toMatchObject({
      abortingRun: false,
    });
    expect(
      useRuntimeStore.getState().sessionsByAgentId["agent-a"]?.abortError,
    ).toContain("gateway exploded");
  });

  it("ignores abort requests without an agent or run id", async () => {
    const fetchMock = abortFetchMock();
    vi.stubGlobal("fetch", fetchMock);
    await useRuntimeStore.getState().setRuntimeConnection({ mode: "local" });

    await useRuntimeStore.getState().abortCurrentRun(undefined, "run-1");
    await useRuntimeStore.getState().abortCurrentRun("agent-a", null);
    await useRuntimeStore.getState().abortCurrentRun("agent-a", undefined);

    expect(fetchMock).not.toHaveBeenCalledWith(
      expect.stringContaining("current-run/abort"),
      expect.anything(),
    );
  });
});

describe("refreshAgentDetail last-known-good", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  function stubWindow() {
    vi.stubGlobal("window", {
      localStorage: new MemoryStorage(),
      sessionStorage: new MemoryStorage(),
      setTimeout,
      clearTimeout,
      location: { hostname: "localhost", protocol: "http:" },
    });
  }

  function lastKnownGoodSummary(): AgentSummary {
    return {
      id: "agent-a",
      badge: "W",
      profile: "developer",
      lifecycle: "awake-idle",
      focusSummary: "Idle",
      workspace: "workspace-a",
      attention: "none",
      model: "test-model-live",
      footer: "",
      subtitle: "",
      lastBrief: "",
      lastTurnTime: "",
      pending: 0,
      activeTaskCount: 0,
      waitingCount: 0,
      posture: "idle",
      postureReason: "",
      tasks: [],
      workItems: [],
    };
  }

  function failingDetailFetchMock() {
    return vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/handshake")) {
        return jsonResponse({ capabilities: OBSERVER_SYNC_CAPABILITIES });
      }
      if (url.endsWith("/agents/list")) return jsonResponse([]);
      if (url.endsWith("/agents/snapshot")) {
        return jsonResponse({
          contract_version: 1,
          runtime_id: "runtime-1",
          event_log_epoch: "epoch-1",
          visibility_scope_id: "scope-1",
          agents: [],
        });
      }
      if (url.endsWith("/agents/agent-a/state")) {
        return new Response("server error", { status: 500 });
      }
      if (url.includes("/agents/agent-a/events")) {
        return jsonResponse({ events: [], has_older: false });
      }
      if (url.includes("/agents/agent-a/work-items")) return jsonResponse([]);
      throw new Error(`Unexpected request: ${url}`);
    });
  }

  it("keeps the last-known-good detail and marks the session reconnecting when the detail fetch fails", async () => {
    stubWindow();
    vi.stubGlobal("fetch", failingDetailFetchMock());
    await useRuntimeStore.getState().setRuntimeConnection({ mode: "local" });

    const previous = useRuntimeStore.getState();
    try {
      useRuntimeStore.setState({
        ...previous,
        sessionsByAgentId: {
          "agent-a": sessionState({
            contentStatus: "available",
            detail: {
              agent: lastKnownGoodSummary(),
              timeline: [],
              source: "http",
              events: [],
            },
          }),
        },
      }, true);

      await useRuntimeStore.getState().refreshAgentDetail("agent-a");

      const session = useRuntimeStore.getState().sessionsByAgentId["agent-a"];
      expect(session?.detail?.agent.model).toBe("test-model-live");
      expect(session?.detail?.agent.badge).toBe("W");
      expect(session?.syncStatus).toBe("reconnecting");
      expect(session?.error).toBeTruthy();
      expect(session?.detail?.error).toBeUndefined();
    } finally {
      useRuntimeStore.setState(previous, true);
    }
  });

  it("still renders the disconnected placeholder on a cold start without cached detail", async () => {
    stubWindow();
    vi.stubGlobal("fetch", failingDetailFetchMock());
    await useRuntimeStore.getState().setRuntimeConnection({ mode: "local" });

    const previous = useRuntimeStore.getState();
    try {
      useRuntimeStore.setState({
        ...previous,
        sessionsByAgentId: { "agent-a": sessionState() },
      }, true);

      await useRuntimeStore.getState().refreshAgentDetail("agent-a");

      const session = useRuntimeStore.getState().sessionsByAgentId["agent-a"];
      expect(session?.detail?.agent.model).toBe("unavailable");
      expect(session?.detail?.agent.badge).toBe("!");
      expect(session?.syncStatus).toBe("error");
    } finally {
      useRuntimeStore.setState(previous, true);
    }
  });
});

describe("conversation-backed agent detail", () => {
  function conversation(overrides: Partial<ConversationSummaryResponse> = {}): ConversationSummaryResponse {
    return {
      schema_version: 1, query_version: 1, runtime_id: "runtime-a",
      event_log_epoch: "epoch-a", visibility_scope_id: "scope-a",
      snapshot_through_seq: 23, event_head_seq: 23, oldest_retained_seq: 5,
      snapshot_cursor: "checkpoint-23" as ConversationSummaryResponse["snapshot_cursor"],
      turns: [], active_turns: [], pending_inputs: [],
      next_before_cursor: null, has_more: false,
      ...overrides,
    };
  }

  function merge(snapshot: ConversationSummaryResponse | undefined, current = sessionState()) {
    const state = useRuntimeStore.getState();
    return mergeAgentDetailIntoSession({
      ...state,
      bootstrap: { ...state.bootstrap, agents: [agentSummary({ lastBrief: "Roster preview" })] },
      sessionsByAgentId: { "agent-a": current },
    }, "agent-a", {
      agent: agentSummary(), source: "http", timeline: [], conversation: snapshot,
    }).sessionsByAgentId!["agent-a"]!;
  }

  it("hydrates epoch and sequence boundaries without raw event reduction", () => {
    const result = merge(conversation());
    expect(result.eventLogEpoch).toBe("epoch-a");
    expect(result.newestSeq).toBe(23);
    expect(result.oldestSeq).toBe(5);
    expect(result.eventSeqs).toEqual([]);
    expect(result.contentStatus).toBe("confirmed-empty");
    expect(result.syncStatus).toBe("idle");
    expect(result.detail?.agent.lastBrief).toBe("Roster preview");
  });

  it("does not infer emptiness from an unfilled history window", () => {
    expect(merge(conversation({ has_more: true })).contentStatus).toBe("available");
    expect(merge(conversation({
      coverage: { has_older: false, has_newer: true, reaches_oldest: true, reaches_latest: false },
    })).contentStatus).toBe("available");
  });

  it("retires confirmed local prompts and keeps unconfirmed echoes", () => {
    const current = sessionState({
      pendingOperatorPrompts: ["confirmed", "unconfirmed"].map((messageId) => ({
        clientId: messageId, messageId, text: messageId, createdAt: new Date().toISOString(),
      })),
    });
    const result = merge(conversation({
      pending_inputs: [{ message_id: "confirmed", revision: 1, state: "queued", preview: "Sent" }],
    }), current);
    expect(result.contentStatus).toBe("available");
    expect(result.pendingOperatorPrompts.map((entry) => entry.messageId)).toEqual(["unconfirmed"]);
  });

  it("preserves content and boundaries when the optional snapshot is unavailable", () => {
    const result = merge(undefined, sessionState({
      contentStatus: "available", eventLogEpoch: "epoch-a", newestSeq: 50, oldestSeq: 5,
    }));
    expect(result.contentStatus).toBe("available");
    expect(result.newestSeq).toBe(50);
    expect(result.oldestSeq).toBe(5);
  });

  it("resets old epoch boundaries but never rewinds the same epoch head", () => {
    expect(merge(conversation(), sessionState({
      eventLogEpoch: "old-epoch", newestSeq: 100, oldestSeq: 99,
    })).newestSeq).toBe(23);
    expect(merge(conversation(), sessionState({
      eventLogEpoch: "epoch-a", newestSeq: 100,
    })).newestSeq).toBe(100);
  });
});

describe("credential mutations", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("returns durable credential success when the later model refresh fails", async () => {
    const previous = useRuntimeStore.getState();
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.endsWith("/handshake")) {
        return jsonResponse({ capabilities: OBSERVER_SYNC_CAPABILITIES });
      }
      if (url.endsWith("/agents/list")) return jsonResponse([]);
      if (url.endsWith("/agents/snapshot")) {
        return jsonResponse({
          contract_version: 1,
          runtime_id: "runtime-1",
          event_log_epoch: "epoch-1",
          visibility_scope_id: "scope-1",
          agents: [],
        });
      }
      if (url.endsWith("/control/runtime/credentials/openai%3Adefault") && init?.method === "PUT") {
        return jsonResponse({
          ok: true,
          profile: { profile: "openai:default", kind: "api_key", configured: true },
          reload_generation: 1,
        });
      }
      if (url.endsWith("/control/runtime/credentials")) {
        return jsonResponse({
          ok: true,
          profiles: [{ profile: "openai:default", kind: "api_key", configured: true }],
        });
      }
      if (url.endsWith("/control/runtime/config")) {
        return jsonResponse({
          ok: true,
          runtime_surface: {},
          reload: {
            requested_generation: 1,
            completed_generation: 1,
            state: "completed",
          },
        });
      }
      if (url.endsWith("/models/refresh")) {
        return new Response(JSON.stringify({ error: "catalog refresh failed" }), {
          status: 500,
          headers: { "content-type": "application/json" },
        });
      }
      throw new Error(`Unexpected request: ${url}`);
    });
    vi.stubGlobal("fetch", fetchMock);
    await useRuntimeStore.getState().setRuntimeConnection({ mode: "local" });

    try {
      const result = await useRuntimeStore
        .getState()
        .setCredential("openai:default", "api_key", "secret");

      expect(result).toMatchObject({
        reloadGeneration: 1,
        profile: { profile: "openai:default", configured: true },
      });
      await vi.waitFor(() => {
        expect(useRuntimeStore.getState().modelCatalogError).toContain("catalog refresh failed");
      });
    } finally {
      useRuntimeStore.setState(previous, true);
    }
  });
});

describe("device login model discovery", () => {
  afterEach(() => {
    vi.clearAllTimers();
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  function installLoginFetch(providerId: string) {
    const control = {
      completedGeneration: 1,
      reloadState: "applying",
      lastError: undefined as string | undefined,
      catalogFails: false,
      credentialsFail: false,
      configFailsAfter: undefined as number | undefined,
      refreshes: 0,
      configReads: 0,
      jobReads: 0,
    };
    vi.stubGlobal("fetch", vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/handshake")) {
        return jsonResponse({ capabilities: OBSERVER_SYNC_CAPABILITIES });
      }
      if (url.endsWith("/agents/list")) return jsonResponse([]);
      if (url.endsWith("/agents/snapshot")) {
        return jsonResponse({
          contract_version: 1,
          runtime_id: "runtime-1",
          event_log_epoch: "epoch-1",
          visibility_scope_id: "scope-1",
          agents: [],
        });
      }
      if (url.endsWith(`/auth/${providerId}/device/start`)) {
        return jsonResponse({ ok: true, job: { id: "login-job" }, user_code: "TEST-CODE", interval: 3 });
      }
      if (url.endsWith("/jobs/login-job")) {
        control.jobReads += 1;
        return jsonResponse({
          job: { id: "login-job", status: "completed", result: { reload_generation: 5 } },
        });
      }
      if (url.endsWith("/control/runtime/credentials")) {
        if (control.credentialsFail) {
          return new Response(JSON.stringify({ error: "credentials unavailable" }), {
            status: 500,
            headers: { "content-type": "application/json" },
          });
        }
        return jsonResponse({ profiles: [{ profile: providerId, kind: "oauth", configured: true }] });
      }
      if (url.endsWith("/control/runtime/config")) {
        control.configReads += 1;
        if (control.configFailsAfter !== undefined && control.configReads > control.configFailsAfter) {
          return new Response(JSON.stringify({ error: "configuration unavailable" }), {
            status: 500,
            headers: { "content-type": "application/json" },
          });
        }
        return jsonResponse({
          runtime_surface: {},
          reload: {
            requested_generation: 5,
            completed_generation: control.completedGeneration,
            state: control.reloadState,
            last_error: control.lastError,
          },
        });
      }
      if (url.endsWith("/models/refresh")) {
        control.refreshes += 1;
        if (control.catalogFails) {
          return new Response(JSON.stringify({ error: "model discovery unavailable" }), {
            status: 500,
            headers: { "content-type": "application/json" },
          });
        }
        return jsonResponse({ available_models: [`${providerId}/gpt-4o`] });
      }
      throw new Error(`Unexpected request: ${url}`);
    }));
    return control;
  }

  it.each([
    { providerId: "github-copilot", reloadState: "applying" },
    { providerId: "github-copilot", reloadState: "completed" },
    { providerId: "openai-codex", reloadState: "applying" },
  ])("waits for the login generation: $providerId, $reloadState", async ({ providerId, reloadState }) => {
    const previous = useRuntimeStore.getState();
    const control = installLoginFetch(providerId);
    control.reloadState = reloadState;
    await useRuntimeStore.getState().setRuntimeConnection({ mode: "local" });
    vi.useFakeTimers();
    try {
      await useRuntimeStore.getState().startCodexDeviceLogin(providerId);
      await vi.advanceTimersByTimeAsync(3_000);
      expect(control.configReads).toBeGreaterThan(0);
      expect(control.refreshes).toBe(0);

      control.completedGeneration = 5;
      control.reloadState = "completed";
      await vi.advanceTimersByTimeAsync(100);
      expect(control.refreshes).toBe(1);
      expect(useRuntimeStore.getState().codexDeviceLogin.status).toBe("completed");
      expect(useRuntimeStore.getState().modelCatalog.options).toEqual([
        expect.objectContaining({ model: `${providerId}/gpt-4o` }),
      ]);
    } finally {
      useRuntimeStore.setState(previous, true);
    }
  });

  it.each(["failed", "applying"])("does not refresh when reload state is %s", async (reloadState) => {
    const previous = useRuntimeStore.getState();
    const control = installLoginFetch("github-copilot");
    control.reloadState = reloadState;
    control.lastError = reloadState === "failed" ? "reload rejected" : undefined;
    await useRuntimeStore.getState().setRuntimeConnection({ mode: "local" });
    vi.useFakeTimers();
    try {
      await useRuntimeStore.getState().startCodexDeviceLogin("github-copilot");
      await vi.advanceTimersByTimeAsync(30_000);
      expect(control.refreshes).toBe(0);
      expect(useRuntimeStore.getState().codexDeviceLogin.status).toBe("completed");
      expect(useRuntimeStore.getState().runtimeConfigError).toBe(
        control.lastError ?? "OAuth credentials were saved, but the configuration reload has not completed.",
      );
    } finally {
      useRuntimeStore.setState(previous, true);
    }
  });

  it.each(["config", "credentials"])("reports %s read errors without polling a completed login again", async (failure) => {
    const previous = useRuntimeStore.getState();
    const control = installLoginFetch("github-copilot");
    control.credentialsFail = failure === "credentials";
    await useRuntimeStore.getState().setRuntimeConnection({ mode: "local" });
    vi.useFakeTimers();
    try {
      await useRuntimeStore.getState().startCodexDeviceLogin("github-copilot");
      await vi.advanceTimersByTimeAsync(3_000);
      expect(control.configReads).toBeGreaterThan(0);
      expect(control.refreshes).toBe(0);
      if (failure === "config") {
        control.configFailsAfter = control.configReads;
      } else {
        control.completedGeneration = 5;
        control.reloadState = "completed";
      }
      await vi.advanceTimersByTimeAsync(30_000);
      expect(control.jobReads).toBe(1);
      expect(useRuntimeStore.getState().codexDeviceLogin.status).toBe("completed");
      if (failure === "config") {
        expect(control.refreshes).toBe(0);
        expect(useRuntimeStore.getState().runtimeConfigError).toContain("configuration unavailable");
        expect(useRuntimeStore.getState().credentialStoreError).toBeUndefined();
      } else {
        expect(control.refreshes).toBe(1);
        expect(useRuntimeStore.getState().credentialStoreError).toContain("credentials unavailable");
        expect(useRuntimeStore.getState().runtimeConfigError).toBeUndefined();
      }
    } finally {
      useRuntimeStore.setState(previous, true);
    }
  });

  it("reports catalog errors without polling an already completed login again", async () => {
    const previous = useRuntimeStore.getState();
    const control = installLoginFetch("github-copilot");
    control.completedGeneration = 5;
    control.reloadState = "completed";
    control.catalogFails = true;
    await useRuntimeStore.getState().setRuntimeConnection({ mode: "local" });
    vi.useFakeTimers();
    try {
      await useRuntimeStore.getState().startCodexDeviceLogin("github-copilot");
      await vi.advanceTimersByTimeAsync(30_000);
      expect(control.refreshes).toBe(1);
      expect(useRuntimeStore.getState().codexDeviceLogin.status).toBe("completed");
      expect(useRuntimeStore.getState().modelCatalogError).toContain("model discovery unavailable");
    } finally {
      useRuntimeStore.setState(previous, true);
    }
  });

  it("does not publish a login cleared while its reload was pending", async () => {
    const previous = useRuntimeStore.getState();
    const control = installLoginFetch("github-copilot");
    await useRuntimeStore.getState().setRuntimeConnection({ mode: "local" });
    vi.useFakeTimers();
    try {
      await useRuntimeStore.getState().startCodexDeviceLogin("github-copilot");
      await vi.advanceTimersByTimeAsync(3_000);
      useRuntimeStore.getState().clearCodexDeviceLogin();
      control.completedGeneration = 5;
      control.reloadState = "completed";
      await vi.advanceTimersByTimeAsync(100);
      expect(control.refreshes).toBe(0);
      expect(useRuntimeStore.getState().codexDeviceLogin.status).toBe("idle");
    } finally {
      useRuntimeStore.setState(previous, true);
    }
  });
});

describe("runtime config save ownership", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  function deferredResponse() {
    let resolve!: (response: Response) => void;
    const promise = new Promise<Response>((done) => { resolve = done; });
    return { promise, resolve };
  }

  function configResponse(model: string, generation = 1) {
    return {
      ok: true,
      runtime_surface: { model_default: model },
      reload: {
        requested_generation: generation,
        completed_generation: generation,
        state: "completed",
      },
    };
  }

  function installFetch(handle: (url: string, init?: RequestInit) => Response | Promise<Response>) {
    vi.stubGlobal("fetch", vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.endsWith("/handshake")) {
        return Promise.resolve(jsonResponse({ capabilities: OBSERVER_SYNC_CAPABILITIES }));
      }
      if (url.endsWith("/agents/list")) return Promise.resolve(jsonResponse([]));
      if (url.endsWith("/agents/snapshot")) {
        return Promise.resolve(jsonResponse({
          contract_version: 1,
          runtime_id: "runtime-1",
          event_log_epoch: "epoch-1",
          visibility_scope_id: "scope-1",
          agents: [],
        }));
      }
      return Promise.resolve(handle(url, init));
    }));
  }

  const interleavings = (["set", "delete"] as const).flatMap((operation) =>
    [true, false].flatMap((credentialSucceeds) =>
      [true, false].map((saveSucceeds) => ({ operation, credentialSucceeds, saveSucceeds })),
    ),
  );

  it.each(interleavings)(
    "releases a superseded save: $operation credential success=$credentialSucceeds, save success=$saveSucceeds",
    async ({ operation, credentialSucceeds, saveSucceeds }) => {
      const previous = useRuntimeStore.getState();
      const saveReply = deferredResponse();
      let saveCalls = 0;
      let configReads = 0;
      installFetch((url, init) => {
        if (url.endsWith("/control/runtime/config")) {
          if (init?.method === "PATCH") {
            saveCalls += 1;
            return saveCalls === 1 ? saveReply.promise : jsonResponse(configResponse("latest"));
          }
          configReads += 1;
          return jsonResponse(configResponse("latest"));
        }
        if (url.endsWith("/control/runtime/credentials/openai%3Adefault")) {
          return credentialSucceeds
            ? jsonResponse({
                ok: true,
                profile: { profile: "openai:default", kind: "api_key", configured: true },
                reload_generation: 1,
              })
            : new Response("credential failed", { status: 500 });
        }
        if (url.endsWith("/control/runtime/credentials")) {
          return jsonResponse({ ok: true, profiles: [] });
        }
        if (url.endsWith("/models/refresh")) return jsonResponse({ providers: [] });
        throw new Error(`Unexpected request: ${url}`);
      });
      await useRuntimeStore.getState().setRuntimeConnection({ mode: "local" });

      try {
        const save = useRuntimeStore.getState().updateRuntimeConfig([{ key: "model.default", value: "old" }]);
        expect(useRuntimeStore.getState().runtimeConfigSaving).toBe(true);
        if (operation === "set") {
          await useRuntimeStore.getState().setCredential("openai:default", "api_key", "secret");
        } else {
          await useRuntimeStore.getState().deleteCredential("openai:default");
        }
        if (credentialSucceeds) {
          await vi.waitFor(() => {
            expect(useRuntimeStore.getState().runtimeConfig.surface?.modelDefault).toBe("latest");
          });
        } else {
          expect(useRuntimeStore.getState().credentialStoreError).toContain("failed with 500");
        }
        const currentConfig = useRuntimeStore.getState().runtimeConfig;
        saveReply.resolve(saveSucceeds
          ? jsonResponse(configResponse("old"))
          : new Response("save failed", { status: 500 }));

        expect(await save).toBeUndefined();
        expect(useRuntimeStore.getState().runtimeConfigSaving).toBe(false);
        expect(useRuntimeStore.getState().runtimeConfig).toBe(currentConfig);
        expect(useRuntimeStore.getState().runtimeConfigError).toBeUndefined();
        const readsBeforeRefresh = configReads;
        await useRuntimeStore.getState().refreshRuntimeConfig();
        expect(configReads).toBe(readsBeforeRefresh + 1);
        expect(await useRuntimeStore.getState().updateRuntimeConfig([])).toMatchObject({
          surface: { modelDefault: "latest" },
        });
        expect(saveCalls).toBe(2);
        expect(useRuntimeStore.getState().runtimeConfigSaving).toBe(false);
      } finally {
        useRuntimeStore.setState(previous, true);
      }
    },
  );

  it.each([false, true])("waits for reload confirmation (superseded=%s)", async (superseded) => {
    const previous = useRuntimeStore.getState();
    const reloadReply = deferredResponse();
    let configReads = 0;
    installFetch((url, init) => {
      if (url.endsWith("/control/runtime/config")) {
        if (init?.method === "PATCH") {
          return jsonResponse({
            ...configResponse("saved"),
            changed: true,
            reload: { requested_generation: 1, completed_generation: 0, state: "applying" },
          });
        }
        configReads += 1;
        return configReads === 1 ? reloadReply.promise : jsonResponse(configResponse("latest", 2));
      }
      if (url.endsWith("/control/runtime/credentials/openai%3Adefault")) {
        return jsonResponse({ ok: true, reload_generation: 2 });
      }
      if (url.endsWith("/control/runtime/credentials")) return jsonResponse({ profiles: [] });
      if (url.endsWith("/models/refresh")) return jsonResponse({ providers: [] });
      if (url.endsWith("/models")) return jsonResponse({ providers: [] });
      throw new Error(`Unexpected request: ${url}`);
    });
    await useRuntimeStore.getState().setRuntimeConnection({ mode: "local" });

    try {
      const save = useRuntimeStore.getState().updateRuntimeConfig([]);
      await vi.waitFor(() => expect(configReads).toBe(1));
      expect(useRuntimeStore.getState().runtimeConfig.reload?.state).toBe("applying");
      expect(useRuntimeStore.getState().runtimeConfigSaving).toBe(true);
      if (superseded) {
        await useRuntimeStore.getState().deleteCredential("openai:default");
        await vi.waitFor(() => {
          expect(useRuntimeStore.getState().runtimeConfig.surface?.modelDefault).toBe("latest");
        });
      }
      expect(useRuntimeStore.getState().runtimeConfigSaving).toBe(true);
      reloadReply.resolve(jsonResponse(configResponse("saved")));
      const result = await save;
      if (superseded) {
        expect(result).toBeUndefined();
      } else {
        expect(result).toMatchObject({ changed: true, reload: { state: "completed" } });
      }
      expect(useRuntimeStore.getState().runtimeConfig.surface?.modelDefault).toBe(superseded ? "latest" : "saved");
      expect(useRuntimeStore.getState().runtimeConfigSaving).toBe(false);
    } finally {
      useRuntimeStore.setState(previous, true);
    }
  });

  it("does not let a previous save's model refresh release a later save", async () => {
    const previous = useRuntimeStore.getState();
    const modelsReply = deferredResponse();
    const nextSaveReply = deferredResponse();
    let saveCalls = 0;
    let modelReads = 0;
    installFetch((url, init) => {
      if (url.endsWith("/control/runtime/config") && init?.method === "PATCH") {
        saveCalls += 1;
        return saveCalls === 1
          ? jsonResponse({ ...configResponse("first"), changed: true, reload: undefined })
          : nextSaveReply.promise;
      }
      if (url.endsWith("/models")) {
        modelReads += 1;
        return modelsReply.promise;
      }
      throw new Error(`Unexpected request: ${url}`);
    });
    await useRuntimeStore.getState().setRuntimeConnection({ mode: "local" });

    try {
      const firstSave = useRuntimeStore.getState().updateRuntimeConfig([]);
      await vi.waitFor(() => expect(modelReads).toBe(1));
      expect(useRuntimeStore.getState().runtimeConfigSaving).toBe(false);
      const nextSave = useRuntimeStore.getState().updateRuntimeConfig([]);
      expect(useRuntimeStore.getState().runtimeConfigSaving).toBe(true);
      modelsReply.resolve(jsonResponse({ providers: [] }));
      await firstSave;
      expect(useRuntimeStore.getState().runtimeConfigSaving).toBe(true);
      nextSaveReply.resolve(jsonResponse(configResponse("second")));
      await nextSave;
      expect(useRuntimeStore.getState().runtimeConfigSaving).toBe(false);
    } finally {
      useRuntimeStore.setState(previous, true);
    }
  });

  it("does not let an old client save release a new client's save", async () => {
    const previous = useRuntimeStore.getState();
    const oldReply = deferredResponse();
    const newReply = deferredResponse();
    let saveCalls = 0;
    installFetch((url, init) => {
      if (url.endsWith("/control/runtime/config") && init?.method === "PATCH") {
        saveCalls += 1;
        return saveCalls === 1 ? oldReply.promise : newReply.promise;
      }
      throw new Error(`Unexpected request: ${url}`);
    });
    await useRuntimeStore.getState().setRuntimeConnection({ mode: "local" });

    try {
      const oldSave = useRuntimeStore.getState().updateRuntimeConfig([]);
      await useRuntimeStore.getState().setRuntimeConnection({ mode: "local" });
      const newSave = useRuntimeStore.getState().updateRuntimeConfig([]);
      oldReply.resolve(jsonResponse(configResponse("old")));
      expect(await oldSave).toBeUndefined();
      expect(useRuntimeStore.getState().runtimeConfigSaving).toBe(true);
      expect(useRuntimeStore.getState().runtimeConfig.surface).toBeUndefined();
      newReply.resolve(jsonResponse(configResponse("new")));
      expect(await newSave).toMatchObject({ surface: { modelDefault: "new" } });
      expect(useRuntimeStore.getState().runtimeConfigSaving).toBe(false);
    } finally {
      useRuntimeStore.setState(previous, true);
    }
  });
});

describe("pendingOperatorPrompts lifecycle", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  function promptFetchMock(prompt: () => Response = () => jsonResponse({ ok: true, message_id: "msg-1" })) {
    vi.stubGlobal("window", {
      localStorage: new MemoryStorage(),
      sessionStorage: new MemoryStorage(),
      setTimeout,
      clearTimeout,
      location: { hostname: "localhost", protocol: "http:" },
    });
    return vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/control/agents/agent-a/prompt")) return prompt();
      if (url.endsWith("/handshake")) {
        return jsonResponse({ capabilities: OBSERVER_SYNC_CAPABILITIES });
      }
      if (url.endsWith("/agents/list")) return jsonResponse([]);
      if (url.endsWith("/agents/snapshot")) {
        return jsonResponse({
          contract_version: 1,
          runtime_id: "runtime-1",
          event_log_epoch: "epoch-1",
          visibility_scope_id: "scope-1",
          agents: [],
        });
      }
      throw new Error(`Unexpected request: ${url}`);
    });
  }

  it("echoes the prompt locally, confirms it with the server message id, and prunes once echoed", async () => {
    const fetchMock = promptFetchMock();
    vi.stubGlobal("fetch", fetchMock);
    await useRuntimeStore.getState().setRuntimeConnection({ mode: "local" });
    useRuntimeStore.setState({ currentUser: { displayName: "Alice" } as never });
    useRuntimeStore.setState({ sessionsByAgentId: { "agent-a": sessionState() } });

    await useRuntimeStore.getState().sendOperatorPrompt("agent-a", "hello");

    const session = useRuntimeStore.getState().sessionsByAgentId["agent-a"];
    expect(session?.pendingOperatorPrompts).toHaveLength(1);
    expect(session?.pendingOperatorPrompts[0]).toMatchObject({
      text: "hello",
      senderName: "Alice",
      messageId: "msg-1",
    });

    useRuntimeStore.getState().pruneOperatorPrompts("agent-a", ["msg-1"]);
    expect(useRuntimeStore.getState().sessionsByAgentId["agent-a"]?.pendingOperatorPrompts)
      .toHaveLength(0);
  });

  it("drops the local echo when the enqueue fails so the draft stays the only copy", async () => {
    const fetchMock = promptFetchMock(() =>
      new Response(JSON.stringify({ error: "gateway exploded" }), {
        status: 502,
        headers: { "content-type": "application/json" },
      }));
    vi.stubGlobal("fetch", fetchMock);
    await useRuntimeStore.getState().setRuntimeConnection({ mode: "local" });
    useRuntimeStore.setState({ sessionsByAgentId: { "agent-a": sessionState() } });

    await expect(
      useRuntimeStore.getState().sendOperatorPrompt("agent-a", "hello"),
    ).rejects.toThrow();

    expect(useRuntimeStore.getState().sessionsByAgentId["agent-a"]?.pendingOperatorPrompts)
      .toHaveLength(0);
  });
});

describe("skillDetailCacheKey", () => {
  it("keeps global and agent-scoped versions separate", () => {
    expect(skillDetailCacheKey("workspace:root:demo")).toBe("workspace:root:demo");
    expect(skillDetailCacheKey("workspace:root:demo", "agent-a")).toBe(
      "agent-a\u0000workspace:root:demo",
    );
  });
});

describe("modelCatalogCacheKey", () => {
  it("isolates model catalogs by runtime and credential without storing the token", () => {
    const first = modelCatalogCacheKey({
      mode: "remote",
      baseUrl: "https://runtime.example/",
      token: "secret-a",
    });
    const second = modelCatalogCacheKey({
      mode: "remote",
      baseUrl: "https://runtime.example",
      token: "secret-b",
    });

    expect(first).not.toBe(second);
    expect(first).toContain("https://runtime.example#auth-");
    expect(first).not.toContain("secret-a");
    expect(modelCatalogCacheKey({ mode: "local" })).toBe("local#anonymous");
  });
});

describe("backfillRetryDelayMs", () => {
  it("uses deterministic capped exponential backoff", () => {
    expect([1, 2, 3, 4, 5, 6].map(backfillRetryDelayMs)).toEqual([
      1_000,
      2_000,
      4_000,
      8_000,
      15_000,
      15_000,
    ]);
  });
});

function agentSummary(overrides: Partial<AgentSummary> = {}): AgentSummary {
  return {
    id: "agent-a",
    badge: "A",
    profile: "default",
    lifecycle: "asleep",
    focusSummary: "",
    workspace: "",
    attention: "",
    model: "default",
    footer: "",
    subtitle: "",
    lastBrief: "",
    lastTurnTime: "",
    pending: 0,
    activeTaskCount: 0,
    waitingCount: 0,
    posture: "",
    postureReason: "",
    ...overrides,
  };
}

describe("observerSyncDiagnostics", () => {
  it("reports only synchronization metadata for Agents in the authorized roster", () => {
    const previous = useRuntimeStore.getState();
    useRuntimeStore.setState({
      bootstrap: {
        ...previous.bootstrap,
        agents: [agentSummary({ id: "visible-agent", lastBrief: "private brief text" })],
      },
      discovery: {
        mode: "authoritative",
        freshness: "fresh",
        identity: {
          runtimeId: "runtime-1",
          visibilityScopeId: "scope-1",
          eventLogEpoch: "epoch-1",
        },
        retryAttempt: 0,
      },
      sessionsByAgentId: {
        "hidden-agent": sessionState(),
      },
    });

    const diagnostics = observerSyncDiagnostics();
    expect(diagnostics.agents.map((agent) => agent.agentId)).toEqual(["visible-agent"]);
    expect(diagnostics.discovery).toEqual({
      mode: "authoritative",
      freshness: "fresh",
      runtimeId: "runtime-1",
      visibilityScopeId: "scope-1",
      eventLogEpoch: "epoch-1",
    });
    expect(JSON.stringify(diagnostics)).not.toContain("private brief text");
    expect(JSON.stringify(diagnostics)).not.toContain("hidden-agent");
    expect(diagnostics.agents[0]).toMatchObject({ state: "retired", durability: "unavailable" });
    expect(diagnostics.agents[0].ingestedThroughSeq).toBeUndefined();

    useRuntimeStore.setState(previous, true);
  });
});

describe("agent snapshot merging", () => {
  it("clears a cached cooldown wait when the authoritative snapshot has none", () => {
    const cached = agentSummary({
      providerCooldownWait: {
        turn_index: 4,
        started_at: "2026-10-27T10:00:00Z",
        not_before: "2026-10-27T11:00:00Z",
        cause: {},
      },
    });
    expect(mergeBootstrapAgentState(agentSummary(), cached).providerCooldownWait).toBeUndefined();
  });

  it("lets a fresh bootstrap snapshot clear cached running state and counts", () => {
    const cached = agentSummary({
      lifecycle: "awake-running",
      currentRunId: "run-old",
      pending: 3,
      activeTaskCount: 2,
      waitingCount: 1,
      tasks: [{ id: "task-old", kind: "command", status: "running", summary: "old" }],
    });
    const fresh = agentSummary({
      lifecycle: "asleep",
      currentRunId: null,
      pending: 0,
      activeTaskCount: 0,
      waitingCount: 0,
      tasks: [],
    });

    expect(mergeBootstrapAgentState(fresh, cached)).toMatchObject({
      lifecycle: "asleep",
      currentRunId: null,
      pending: 0,
      activeTaskCount: 0,
      waitingCount: 0,
    });
  });

  it("preserves rich detail omitted by the bootstrap snapshot", () => {
    const cachedWorkItem = { id: "work-1", objective: "Preserve me", state: "open", current: true };
    const cached = agentSummary({
      currentWork: cachedWorkItem,
      workItems: [cachedWorkItem],
      tasks: [{ id: "task-old", kind: "command", status: "completed", summary: "cached" }],
      attachedWorkspaces: [{ workspaceId: "ws-1", name: "repo", anchor: "/repo" }],
    });

    expect(mergeBootstrapAgentState(agentSummary(), cached)).toMatchObject({
      currentWork: cachedWorkItem,
      workItems: [cachedWorkItem],
      tasks: cached.tasks,
      attachedWorkspaces: cached.attachedWorkspaces,
    });
  });

  it("backfills legacy list entries only from reliable same-agent same-incarnation state with known drivers", () => {
    const acpModel = {
      source: "agent" as const,
      current_model: "gemini-2.5-pro",
      choices: [],
    };
    const legacyList = agentSummary({
      id: "agent-a",
      incarnation: 2,
      model: "",
      executionDriver: undefined,
      acpModel: undefined,
    });
    const matchingAcpState = agentSummary({
      id: "agent-a",
      incarnation: 2,
      executionDriver: { kind: "acp", harnessProfile: "antigravity" },
      acpModel,
    });
    expect(mergeBootstrapAgentState(legacyList, matchingAcpState)).toMatchObject({
      executionDriver: { kind: "acp", harnessProfile: "antigravity" },
      acpModel,
    });

    const matchingNativeState = agentSummary({
      id: "agent-a",
      incarnation: 2,
      model: "openai@default/gpt-5.4",
      modelSelection: "openai@default/gpt-5.4",
      modelSource: "agent_override",
      executionDriver: { kind: "native" },
    });
    expect(mergeBootstrapAgentState(legacyList, matchingNativeState)).toMatchObject({
      executionDriver: { kind: "native" },
      model: "openai@default/gpt-5.4",
      modelSource: "agent_override",
      acpModel: undefined,
    });

    // Stale incarnation must never merge into the new incarnation.
    const staleIncarnationState = agentSummary({
      id: "agent-a",
      incarnation: 1,
      executionDriver: { kind: "acp", harnessProfile: "antigravity" },
      acpModel,
    });
    const staleMerged = mergeBootstrapAgentState(legacyList, staleIncarnationState);
    expect(staleMerged.executionDriver).toBeUndefined();
    expect(staleMerged.acpModel).toBeUndefined();

    // Different agent id must never merge.
    const otherAgentState = agentSummary({
      id: "agent-b",
      incarnation: 2,
      executionDriver: { kind: "acp", harnessProfile: "antigravity" },
      acpModel,
    });
    expect(mergeBootstrapAgentState(legacyList, otherAgentState).executionDriver).toBeUndefined();

    // Unknown cached driver must not backfill a legacy list entry.
    const unknownCachedState = agentSummary({
      id: "agent-a",
      incarnation: 2,
      executionDriver: { kind: "future_v3" },
      acpModel,
    });
    const unknownCachedMerged = mergeBootstrapAgentState(legacyList, unknownCachedState);
    expect(unknownCachedMerged.executionDriver).toBeUndefined();
    expect(unknownCachedMerged.acpModel).toBeUndefined();
  });

  it("never overwrites explicit unknown drivers or splices acpModel across drivers or ACP profiles", () => {
    const cachedAcpModel = {
      source: "agent" as const,
      current_model: "gemini-2.5-pro",
      choices: [],
    };
    const cachedAcp = agentSummary({
      id: "agent-a",
      incarnation: 1,
      executionDriver: { kind: "acp", harnessProfile: "antigravity" },
      acpModel: cachedAcpModel,
    });

    // Explicit unknown driver must stay untouched and ignore cached ACP data.
    const explicitUnknown = agentSummary({
      id: "agent-a",
      incarnation: 1,
      executionDriver: { kind: "future_v3" },
      acpModel: undefined,
    });
    const unknownMerged = mergeBootstrapAgentState(explicitUnknown, cachedAcp);
    expect(unknownMerged.executionDriver).toEqual({ kind: "future_v3" });
    expect(unknownMerged.acpModel).toBeUndefined();

    // Explicit native driver must never inherit cached acpModel.
    const explicitNative = agentSummary({
      id: "agent-a",
      incarnation: 1,
      executionDriver: { kind: "native" },
      acpModel: undefined,
    });
    expect(mergeBootstrapAgentState(explicitNative, cachedAcp).acpModel).toBeUndefined();

    // Different ACP profile must not inherit cached acpModel.
    const differentProfileAcp = agentSummary({
      id: "agent-a",
      incarnation: 1,
      executionDriver: { kind: "acp", harnessProfile: "claude-code" },
      acpModel: undefined,
    });
    expect(mergeBootstrapAgentState(differentProfileAcp, cachedAcp).acpModel).toBeUndefined();

    // Matching ACP profile preserves cached acpModel when list omits it.
    const sameProfileAcp = agentSummary({
      id: "agent-a",
      incarnation: 1,
      executionDriver: { kind: "acp", harnessProfile: "antigravity" },
      acpModel: undefined,
    });
    expect(mergeBootstrapAgentState(sameProfileAcp, cachedAcp).acpModel).toEqual(cachedAcpModel);
  });
});

describe("resume session reset", () => {
  it("clears stale transport loading state before reconciliation restarts", () => {
    const reset = resetSessionsForResume({
      "agent-a": sessionState({
        loading: true,
        sendingPrompt: true,
        liveStatus: "recovering",
        reconnectAttempt: 4,
        briefHydrationById: {
          loading: { briefId: "loading", status: "loading", attempt: 2 },
          failed: { briefId: "failed", status: "failed", attempt: 5, errorKind: "timeout" },
        },
        workItemDetailsById: { "work-1": { loading: true } },
        taskDetailsById: { "task-1": { loading: true } },
        toolExecutionDetailsById: { "tool-1": { loading: true } },
      }),
    });

    expect(reset["agent-a"]).toMatchObject({
      loading: false,
      sendingPrompt: false,
      liveStatus: "stale",
      reconnectAttempt: 0,
      briefHydrationById: {
        loading: { briefId: "loading", status: "pending", attempt: 2 },
        failed: { briefId: "failed", status: "failed", attempt: 5, errorKind: "timeout" },
      },
      workItemDetailsById: { "work-1": { loading: false } },
      taskDetailsById: { "task-1": { loading: false } },
      toolExecutionDetailsById: { "tool-1": { loading: false } },
    });
  });

  it("clears global transient loading state invalidated by the new generation", () => {
    const patch = resetTransientRuntimeStateForResume({
      ...useRuntimeStore.getState(),
      modelCatalogLoading: true,
      runtimeConfigLoading: true,
      runtimeConfigSaving: true,
      skillCatalogLoading: true,
      skillDetailLoadingById: { skill: true },
      templateCatalogLoading: true,
      templateSyncInProgress: true,
      templateDetailLoadingById: { template: true },
      agentSkillCatalogLoadingByAgentId: { agent: true },
      credentialStoreLoading: true,
      codexDeviceLogin: { status: "waiting", jobId: "job-1" },
      searchLoading: true,
      searchResultContentLoadingBySourceRef: { source: true },
      rightPanelView: {
        kind: "task_detail",
        agentId: "agent-a",
        task: { id: "task-current", kind: "command", status: "running", summary: "Current" },
        detailState: { loading: true },
      },
      rightPanelViewStack: [{
        kind: "tool_execution_detail",
        agentId: "agent-a",
        toolExecutionId: "tool-stacked",
        detailState: { loading: true },
      }],
    });

    expect(patch).toMatchObject({
      modelCatalogLoading: false,
      runtimeConfigLoading: false,
      runtimeConfigSaving: false,
      skillCatalogLoading: false,
      skillDetailLoadingById: { skill: false },
      templateCatalogLoading: false,
      templateSyncInProgress: false,
      templateDetailLoadingById: { template: false },
      agentSkillCatalogLoadingByAgentId: { agent: false },
      credentialStoreLoading: false,
      codexDeviceLogin: { status: "idle" },
      searchLoading: false,
      searchResultContentLoadingBySourceRef: { source: false },
      rightPanelView: { detailState: { loading: false } },
      rightPanelViewStack: [{ detailState: { loading: false } }],
    });
  });
});

describe("session cache restoration", () => {
  it("rejects cache hydration captured for an older remote or generation", () => {
    const captured = { remoteKey: "https://old.example", generation: 7 };

    expect(isSessionCacheContextCurrent(captured, "https://old.example", 7)).toBe(true);
    expect(isSessionCacheContextCurrent(captured, "https://new.example", 7)).toBe(false);
    expect(isSessionCacheContextCurrent(captured, "https://old.example", 8)).toBe(false);
  });

});

function installWindow(localStorage: Storage, sessionStorage: Storage, hostname = "localhost") {
  vi.stubGlobal("window", {
    clearTimeout: () => undefined,
    location: { hostname },
    localStorage,
    sessionStorage,
  });
}

describe("runtime connection storage", () => {
  afterEach(() => vi.unstubAllGlobals());

  it.each(["localhost", "127.0.0.1", "::1", "holon.example.test"])(
    "ignores old remote selections and credentials on %s", (hostname) => {
      const local = new MemoryStorage();
      const session = new MemoryStorage();
      installWindow(local, session, hostname);
      const remote = { mode: "remote", baseUrl: "https://old.example", token: "remote-secret" };
      local.setItem("holon.webGui.runtimeConnection.v1", JSON.stringify(remote));
      local.setItem("holon.webGui.runtimeConnectionProfiles.v1", JSON.stringify({ "https://old.example": remote }));
      session.setItem("holon.webGui.activeRuntimeConnection.v1", JSON.stringify(remote));
      expect(readStoredRuntimeConnectionConfig()).toEqual({ mode: "local" });
      expect(session.getItem("holon.webGui.activeRuntimeConnection.v1")).not.toContain("remote-secret");
      // Legacy selections also cannot reactivate a remote in a fresh tab.
      installWindow(local, new MemoryStorage(), hostname);
      expect(readStoredRuntimeConnectionConfig()).toEqual({ mode: "local" });
    },
  );

  it("does not save a remote credential as a same-origin credential", () => {
    installWindow(new MemoryStorage(), new MemoryStorage());
    writeStoredRuntimeConnectionConfig({ mode: "remote", baseUrl: "https://old.example", token: "remote-secret" });
    expect(readStoredRuntimeConnectionConfig()).toEqual({ mode: "local" });
  });

  it("keeps same-origin credentials isolated per window session", () => {
    const local = new MemoryStorage();
    const session = new MemoryStorage();
    installWindow(local, session);
    writeStoredRuntimeConnectionConfig({ mode: "local", token: "same-origin-token" });
    expect(readStoredRuntimeConnectionConfig()).toEqual({ mode: "local", token: "same-origin-token" });
    installWindow(local, new MemoryStorage());
    expect(readStoredRuntimeConnectionConfig()).toEqual({ mode: "local" });
    installWindow(local, session);
    expect(readStoredRuntimeConnectionConfig()).toEqual({ mode: "local", token: "same-origin-token" });
    clearStoredRuntimeConnectionToken();
    expect(readStoredRuntimeConnectionConfig()).toEqual({ mode: "local" });
  });

  it("migrates legacy same-origin tokens and tolerates malformed stored tokens", () => {
    const local = new MemoryStorage();
    const session = new MemoryStorage();
    installWindow(local, session);
    local.setItem("holon.webGui.runtimeConnection.v1", JSON.stringify({ mode: "local", token: "legacy-token" }));
    expect(readStoredRuntimeConnectionConfig()).toEqual({ mode: "local", token: "legacy-token" });
    expect(local.getItem("holon.webGui.runtimeConnection.v1")).toBeNull();
    session.setItem("holon.webGui.activeRuntimeConnection.v1", JSON.stringify({ mode: "local", token: 42 }));
    expect(readStoredRuntimeConnectionConfig()).toEqual({ mode: "local" });
  });
});

describe("agent deletion cache cleanup", () => {
  const management = { agentId: "agent-a", incarnation: 1, isAdmitted: () => true };
  afterEach(() => {
    useRuntimeStore.setState({
      selectedAgentId: "",
      route: "dashboard",
      sessionsByAgentId: {},
      rosterActivityByAgentId: {},
    });
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  it("does not dispatch management actions after admission is revoked or the selection changes", async () => {
    const fetch = vi.fn();
    vi.stubGlobal("fetch", fetch);
    const store = useRuntimeStore.getState();
    for (const selectedAgentId of ["agent-a", "agent-b"]) {
      useRuntimeStore.setState({ selectedAgentId, route: "agent" });
      const stale = { ...management, isAdmitted: () => selectedAgentId !== "agent-a" };
      await store.controlAgent(stale, "start");
      await store.renameAgent(stale, "new name");
      expect(await store.deleteAgent(stale)).toBe(false);
      expect(await store.enableAgentSkill(stale, "test")).toBe(false);
      expect(await store.disableAgentSkill(stale, "test")).toBe(false);
    }
    expect(fetch).not.toHaveBeenCalled();
  });

  it.each(["success", "switched", "revoked", "during-cache-delete", "failed"])(
    "only cleans up and redirects a still-current successful deletion (%s)", async (outcome) => {
    const localStorage = new MemoryStorage();
    const sessionStorage = new MemoryStorage();
    vi.stubGlobal("window", {
      localStorage,
      sessionStorage,
      setTimeout,
      clearTimeout,
      location: { hostname: "localhost", protocol: "http:" },
    });
    let deletePayload: unknown;
    const fetchMock = vi.fn((input: string | URL | Request, init?: RequestInit) => {
      const url = String(input);
      if (url.endsWith("/handshake")) return Promise.resolve(jsonResponse({ capabilities: OBSERVER_SYNC_CAPABILITIES }));
      if (url.endsWith("/agents/list")) return Promise.resolve(jsonResponse([]));
      if (
        url.endsWith("/control/agents/agent-a") &&
        init?.method === "DELETE"
      ) {
        deletePayload = init.body ? JSON.parse(String(init.body)) : undefined;
        if (outcome === "failed") return Promise.resolve(new Response("denied", { status: 403 }));
        return Promise.resolve(jsonResponse({
          created: true,
          ok: true,
          identity: { agent_id: "agent-a", status: "deleting" },
          job: {
            deletion_id: "delete-1",
            status: "completed",
            phase: "completed",
            attempts: 1,
            created_at: "2026-08-10T00:00:00Z",
            updated_at: "2026-08-10T00:00:01Z",
            completed_at: "2026-08-10T00:00:01Z",
          },
        }));
      }
      throw new Error(`Unexpected request: ${url}`);
    });
    vi.stubGlobal("fetch", fetchMock);
    const idbModule = await import("./idb-cache");
    const deleteSpy = vi.spyOn(idbModule, "cacheDeleteSession").mockResolvedValue(undefined);

    await useRuntimeStore.getState().setRuntimeConnection({ mode: "local" });
    useRuntimeStore.setState({
      selectedAgentId: "agent-a",
      route: "agent",
      sessionsByAgentId: {
        "agent-a": sessionState({
          eventSeqs: [1],
          eventsBySeq: { 1: { id: "event-1", event_seq: 1 } },
        }),
      },
      rosterActivityByAgentId: {
        "agent-a": {
        },
      },
      foldedSubagentsByRootId: {
        "root-parent": {
          items: [
            {
              agentId: "agent-a",
              status: "asleep",
              posture: "idle",
              postureReason: "idle",
              updatedAt: "2026-12-13T10:00:00Z",
            },
            {
              agentId: "agent-b",
              status: "asleep",
              posture: "idle",
              postureReason: "idle",
              updatedAt: "2026-12-13T09:00:00Z",
            },
          ],
          nextCursor: null,
          loading: false,
          loaded: true,
          stale: false,
          revision: 0,
        },
      },
    });

    let admitted = true;
    if (outcome === "during-cache-delete") {
      deleteSpy.mockImplementationOnce(async () => { useRuntimeStore.getState().openAgent("agent-b"); });
    }
    const deletion = useRuntimeStore.getState().deleteAgent({ ...management, isAdmitted: () => admitted });
    if (outcome === "switched") useRuntimeStore.getState().openAgent("agent-b");
    if (outcome === "revoked") admitted = false;
    if (outcome !== "success") {
      if (outcome === "failed") await expect(deletion).rejects.toThrow();
      else expect(await deletion).toBe(false);
      expect(deleteSpy).toHaveBeenCalledTimes(outcome === "during-cache-delete" ? 1 : 0);
      expect(useRuntimeStore.getState()).toMatchObject({
        route: "agent",
        selectedAgentId: outcome === "switched" || outcome === "during-cache-delete" ? "agent-b" : "agent-a",
      });
      expect(useRuntimeStore.getState().sessionsByAgentId["agent-a"]).toBeDefined();
      return;
    }
    expect(await deletion).toBe(true);

    expect(deletePayload).toEqual({ cascade_supervised_children: true });
    expect(deleteSpy).toHaveBeenCalledWith("local", "agent-a");
    expect(useRuntimeStore.getState().sessionsByAgentId["agent-a"]).toBeUndefined();
    expect(useRuntimeStore.getState().rosterActivityByAgentId["agent-a"]).toBeUndefined();
    expect(useRuntimeStore.getState().foldedSubagentsByRootId["root-parent"]).toMatchObject({
      stale: true,
      revision: 1,
      items: [expect.objectContaining({ agentId: "agent-b" })],
    });
    expect(useRuntimeStore.getState()).toMatchObject({
      selectedAgentId: "",
      route: "dashboard",
    });
  });
});

describe("server brief read state", () => {
  afterEach(() => {
    vi.restoreAllMocks();
    vi.useRealTimers();
    vi.unstubAllGlobals();
    useRuntimeStore.setState({
      currentUser: undefined,
      route: "dashboard",
      selectedAgentId: "",
      sessionsByAgentId: {},
      briefReadStateByAgentId: {},
      briefReadStatesLoading: false,
      briefReadStatesError: undefined,
    });
  });

  const state = (overrides: Partial<BriefReadStateDto> = {}): BriefReadStateDto => ({
    agent_id: "agent-a",
    event_log_epoch: "epoch-1",
    visibility_scope_id: "scope-1",
    oldest_retained_seq: 0,
    read_through_event_seq: 3,
    event_head_seq: 8,
    reset_required: false,
    retention_gap: false,
    revision: 1,
    unread_count: 5,
    ...overrides,
  });

  it("pulls server brief read states into the store", async () => {
    const fetchMock = vi.fn((input: RequestInfo | URL) => {
      const url = String(input);
      return Promise.resolve(
        new Response(
          url.includes("/agents/brief-read-states")
            ? JSON.stringify([state()])
            : JSON.stringify({}),
          { status: 200 },
        ),
      );
    });
    vi.stubGlobal("fetch", fetchMock);
    await useRuntimeStore.getState().setRuntimeConnection({ mode: "local" });
    await useRuntimeStore.getState().refreshBriefReadStates();

    expect(useRuntimeStore.getState().briefReadStateByAgentId["agent-a"]).toMatchObject(state());
    expect(fetchMock).toHaveBeenCalledWith(expect.stringContaining("/agents/brief-read-states"), expect.anything());
  });

  it("keeps unread state until the displayed conversation catches up", async () => {
    const fetchMock = vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      return Promise.resolve(
        new Response(
          url.includes("/agents/brief-read-states") ? JSON.stringify([state()]) : JSON.stringify({}),
          { status: 200 },
        ),
      );
    });
    vi.stubGlobal("fetch", fetchMock);
    await useRuntimeStore.getState().setRuntimeConnection({ mode: "local" });
    await useRuntimeStore.getState().refreshBriefReadStates();

    useRuntimeStore.setState({
      route: "agent",
      selectedAgentId: "agent-a",
      discovery: {
        ...useRuntimeStore.getState().discovery,
        freshness: "fresh",
      },
    });
    seedReadyConversationScope("agent-a", { throughSeq: 7 });
    useRuntimeStore.getState().markAgentConversationRead("agent-a");
    await vi.waitFor(() =>
      expect(useRuntimeStore.getState().briefReadStatesError).toBeUndefined(),
    );
    expect(useRuntimeStore.getState().briefReadStateByAgentId["agent-a"]?.unread_count).toBe(5);
    expect(
      fetchMock.mock.calls.some(
        ([input, init]) =>
          String(input).includes("/agents/agent-a/brief-read-cursor") && init?.method === "POST",
      ),
    ).toBe(false);
  });

  it.each(["runtimeId", "visibilityScopeId", "eventLogEpoch"] as const)(
    "does not clear unread from an old conversation %s", async (field) => {
      const fetchMock = vi.fn((input: RequestInfo | URL) => Promise.resolve(new Response(
        JSON.stringify(String(input).includes("/agents/brief-read-states") ? [state()] : {}),
        { status: 200 },
      )));
      vi.stubGlobal("fetch", fetchMock);
      vi.stubGlobal("document", { visibilityState: "visible" });
      await useRuntimeStore.getState().setRuntimeConnection({ mode: "local" });
      await useRuntimeStore.getState().refreshBriefReadStates();
      seedReadyConversationScope("agent-a");
      useRuntimeStore.setState((current) => ({
        route: "agent", selectedAgentId: "agent-a",
        discovery: { ...current.discovery, freshness: "fresh",
          identity: { ...current.discovery.identity!, [field]: "new-identity" } },
      }));
      useRuntimeStore.getState().markAgentConversationRead("agent-a");
      await Promise.resolve();
      expect(useRuntimeStore.getState().briefReadStateByAgentId["agent-a"]?.unread_count).toBe(5);
      expect(fetchMock.mock.calls.some(([input]) => String(input).includes("/brief-read-cursor"))).toBe(false);
    },
  );

  it.each([{ navigationActive: true }, { browsing: true }])("does not clear unread or POST read markers during source navigation: %j", async (gate) => {
    const fetchMock = vi.fn((input: RequestInfo | URL) => Promise.resolve(new Response(
      JSON.stringify(String(input).includes("/agents/brief-read-states") ? [state()] : {}), { status: 200 },
    )));
    vi.stubGlobal("fetch", fetchMock);
    vi.stubGlobal("document", { visibilityState: "visible" });
    await useRuntimeStore.getState().setRuntimeConnection({ mode: "local" });
    await useRuntimeStore.getState().refreshBriefReadStates();
    useRuntimeStore.setState({
      route: "agent", selectedAgentId: "agent-a",
      discovery: { ...useRuntimeStore.getState().discovery, freshness: "fresh" },
    });
    seedReadyConversationScope("agent-a", gate);
    useRuntimeStore.getState().markAgentConversationRead("agent-a");
    await Promise.resolve();
    expect(useRuntimeStore.getState().briefReadStateByAgentId["agent-a"]).toMatchObject({
      unread_count: 5, read_through_event_seq: 3,
    });
    expect(fetchMock.mock.calls.some(([input]) => String(input).includes("/brief-read-cursor"))).toBe(false);
  });

  it("reports whether the read-marker gate accepted the advance", async () => {
    const fetchMock = vi.fn((input: RequestInfo | URL) => Promise.resolve(new Response(
      JSON.stringify(String(input).includes("/agents/brief-read-states")
        ? [state({ read_through_event_seq: 0, event_head_seq: 3, unread_count: 2 })]
        : {}),
      { status: 200 },
    )));
    vi.stubGlobal("fetch", fetchMock);
    vi.stubGlobal("document", { visibilityState: "visible" });
    await useRuntimeStore.getState().setRuntimeConnection({ mode: "local" });
    await useRuntimeStore.getState().refreshBriefReadStates();
    useRuntimeStore.setState({
      route: "agent",
      selectedAgentId: "agent-a",
      discovery: { ...useRuntimeStore.getState().discovery, freshness: "fresh" },
    });
    // The accepted advance schedules a quiet-window timer; keep it fake so the
    // deadline cannot leak into a later test's client generation reset.
    vi.useFakeTimers();
    try {
      // A reload can settle before the displayed conversation catches up. The
      // caller must see false so it can retry instead of assuming success.
      seedReadyConversationScope("agent-a", { throughSeq: 1 });
      expect(useRuntimeStore.getState().markAgentConversationRead("agent-a")).toBe(false);

      seedReadyConversationScope("agent-a", { throughSeq: 3 });
      expect(useRuntimeStore.getState().markAgentConversationRead("agent-a")).toBe(true);
      expect(useRuntimeStore.getState().briefReadStateByAgentId["agent-a"]?.unread_count).toBe(0);
    } finally {
      vi.clearAllTimers();
      vi.useRealTimers();
    }
  });

  it.each([undefined, 7])("gates reads and retries on the displayed scope (incarnation %s)", async (incarnation) => {
    const fetchMock = vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.includes("/agents/brief-read-states")) {
        return Promise.resolve(new Response(JSON.stringify([state({
          read_through_event_seq: 0,
          event_head_seq: 3,
          unread_count: 2,
        })]), { status: 200 }));
      }
      if (url.includes("/brief-read-cursor") && init?.method === "POST") {
        return Promise.resolve(
          new Response(
            JSON.stringify({ state: state({ read_through_event_seq: 3, event_head_seq: 3, unread_count: 0 }) }),
            { status: 200 },
          ),
        );
      }
      return Promise.resolve(new Response(JSON.stringify({}), { status: 200 }));
    });
    vi.stubGlobal("fetch", fetchMock);
    await useRuntimeStore.getState().setRuntimeConnection({ mode: "local" });
    await useRuntimeStore.getState().refreshBriefReadStates();
    useRuntimeStore.setState({
      route: "agent",
      selectedAgentId: "agent-a",
      discovery: {
        ...useRuntimeStore.getState().discovery,
        freshness: "fresh",
      },
    });
    const scopeKey = resolveConversationScopeKey("local", "agent-a", useRuntimeStore.getState().currentUser, incarnation);
    seedReadyConversationScope("agent-a", {}, scopeKey);
    seedReadyConversationScope("agent-a", { throughSeq: 1 }, scopeKey);
    vi.stubGlobal("document", { visibilityState: "visible" });

    useRuntimeStore.getState().markAgentConversationRead("agent-a", scopeKey);
    await Promise.resolve();

    expect(useRuntimeStore.getState().briefReadStateByAgentId["agent-a"]).toMatchObject({
      read_through_event_seq: 0,
      unread_count: 2,
    });
    expect(
      fetchMock.mock.calls.some(
        ([input, init]) =>
          String(input).includes("/agents/agent-a/brief-read-cursor") && init?.method === "POST",
      ),
    ).toBe(false);

    seedReadyConversationScope("agent-a", { throughSeq: 3 }, scopeKey);
    // The flush path mirrors the quiet-window deadline firing after the
    // caught-up retry scheduled the debounced advance.
    await retryPendingReadMarker("agent-a", { flush: true });
    await vi.waitFor(() =>
      expect(
        fetchMock.mock.calls.filter(
          ([input, init]) =>
            String(input).includes("/agents/agent-a/brief-read-cursor") && init?.method === "POST",
        ),
      ).toHaveLength(1),
    );
  });

  it("does not let a stale refresh restore an optimistic read", async () => {
    let resolveStaleRefresh!: (response: Response) => void;
    let briefReadStatesRequestCount = 0;
    const staleRefresh = new Promise<Response>((resolve) => {
      resolveStaleRefresh = resolve;
    });
    const fetchMock = vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.includes("/agents/brief-read-states")) {
        briefReadStatesRequestCount += 1;
        return briefReadStatesRequestCount === 2
          ? staleRefresh
          : Promise.resolve(new Response(JSON.stringify([state()]), { status: 200 }));
      }
      if (url.includes("/brief-read-cursor") && init?.method === "POST") {
        return Promise.resolve(
          new Response(
            JSON.stringify({ state: state({ read_through_event_seq: 8, unread_count: 0 }) }),
            { status: 200 },
          ),
        );
      }
      return Promise.resolve(new Response(JSON.stringify({}), { status: 200 }));
    });
    vi.stubGlobal("fetch", fetchMock);
    await useRuntimeStore.getState().setRuntimeConnection({ mode: "local" });
    await useRuntimeStore.getState().refreshBriefReadStates();
    useRuntimeStore.setState({
      route: "agent",
      selectedAgentId: "agent-a",
      discovery: {
        ...useRuntimeStore.getState().discovery,
        freshness: "fresh",
      },
    });
    seedReadyConversationScope("agent-a");
    vi.stubGlobal("document", { visibilityState: "visible" });

    vi.useFakeTimers();
    const refreshPromise = useRuntimeStore.getState().refreshBriefReadStates();
    useRuntimeStore.getState().markAgentConversationRead("agent-a");
    resolveStaleRefresh(new Response(JSON.stringify([state()]), { status: 200 }));
    await refreshPromise;
    await vi.advanceTimersByTimeAsync(READ_MARKER_ADVANCE_QUIET_WINDOW_MS);
    await vi.waitFor(() =>
      expect(
        fetchMock.mock.calls.filter(
          ([input, init]) =>
            String(input).includes("/brief-read-cursor") && init?.method === "POST",
        ),
      ).toHaveLength(1),
    );

    expect(useRuntimeStore.getState().briefReadStateByAgentId["agent-a"]).toMatchObject({
      read_through_event_seq: 8,
      unread_count: 0,
    });
  });

  it("collapses a moving head into at most one advance POST per quiet window", async () => {
    vi.useFakeTimers();
    const cursors: number[] = [];
    const fetchMock = vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.includes("/brief-read-cursor") && init?.method === "POST") {
        const requested = (JSON.parse(String(init.body)) as { read_through_event_seq: number })
          .read_through_event_seq;
        cursors.push(requested);
        return Promise.resolve(new Response(JSON.stringify({
          state: state({ read_through_event_seq: requested, event_head_seq: requested, unread_count: 0 }),
        }), { status: 200 }));
      }
      return Promise.resolve(new Response(JSON.stringify([state()]), { status: 200 }));
    });
    vi.stubGlobal("fetch", fetchMock);
    await useRuntimeStore.getState().setRuntimeConnection({ mode: "local" });
    await useRuntimeStore.getState().refreshBriefReadStates();
    useRuntimeStore.setState({
      route: "agent",
      selectedAgentId: "agent-a",
      discovery: { ...useRuntimeStore.getState().discovery, freshness: "fresh" },
    });
    seedReadyConversationScope("agent-a");
    vi.stubGlobal("document", { visibilityState: "visible" });

    useRuntimeStore.getState().markAgentConversationRead("agent-a");
    // A producing agent: every event batch moves the observed head and the
    // rendered boundary together, retriggering the read-marker retry.
    for (let head = 9; head <= 16; head += 1) {
      useRuntimeStore.setState({
        briefReadStateByAgentId: { "agent-a": state({ event_head_seq: head, unread_count: 2 }) },
      });
      seedReadyConversationScope("agent-a", { throughSeq: head });
      void retryPendingReadMarker("agent-a");
      await vi.advanceTimersByTimeAsync(250);
    }
    // The head kept moving inside every quiet window: no POST has fired yet.
    expect(cursors).toEqual([]);
    await vi.advanceTimersByTimeAsync(READ_MARKER_ADVANCE_QUIET_WINDOW_MS);
    await vi.waitFor(() => expect(cursors).toEqual([16]));
    expect(useRuntimeStore.getState().briefReadStateByAgentId["agent-a"]).toMatchObject({
      read_through_event_seq: 16,
      unread_count: 0,
    });
    // Caught up and quiet: further retries stay free of write traffic.
    void retryPendingReadMarker("agent-a");
    await vi.advanceTimersByTimeAsync(READ_MARKER_ADVANCE_QUIET_WINDOW_MS * 2);
    expect(cursors).toEqual([16]);
  });

  it("flushes a pending quiet-window advance with a keepalive POST on pagehide", async () => {
    vi.useFakeTimers();
    const pageHideListeners: Array<() => void> = [];
    vi.stubGlobal("window", {
      addEventListener: (type: string, listener: () => void) => {
        if (type === "pagehide") pageHideListeners.push(listener);
      },
    });
    const advances: Array<{ seq: number; keepalive: boolean }> = [];
    const fetchMock = vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.includes("/brief-read-cursor") && init?.method === "POST") {
        const requested = (JSON.parse(String(init.body)) as { read_through_event_seq: number })
          .read_through_event_seq;
        advances.push({ seq: requested, keepalive: init?.keepalive === true });
        return Promise.resolve(new Response(JSON.stringify({
          state: state({ read_through_event_seq: requested, event_head_seq: requested, unread_count: 0 }),
        }), { status: 200 }));
      }
      return Promise.resolve(new Response(JSON.stringify([state()]), { status: 200 }));
    });
    vi.stubGlobal("fetch", fetchMock);
    await useRuntimeStore.getState().setRuntimeConnection({ mode: "local" });
    await useRuntimeStore.getState().refreshBriefReadStates();
    useRuntimeStore.setState({
      route: "agent",
      selectedAgentId: "agent-a",
      discovery: { ...useRuntimeStore.getState().discovery, freshness: "fresh" },
    });
    seedReadyConversationScope("agent-a");
    vi.stubGlobal("document", { visibilityState: "visible" });

    useRuntimeStore.getState().markAgentConversationRead("agent-a");
    // Still inside the quiet window: the advance has not been posted yet.
    expect(advances).toEqual([]);
    expect(pageHideListeners).toHaveLength(1);
    // During teardown the document may already report itself hidden; the
    // flush must deliver the recorded boundary without re-running the gate.
    vi.stubGlobal("document", { visibilityState: "hidden" });
    for (const listener of pageHideListeners) listener();
    await vi.waitFor(() => expect(advances).toEqual([{ seq: 8, keepalive: true }]));
    // Let the abandoned debounce timer fire (gate stays closed while hidden)
    // so no timer leaks into the next test's connection reset.
    await vi.advanceTimersByTimeAsync(READ_MARKER_ADVANCE_QUIET_WINDOW_MS);
    expect(advances).toEqual([{ seq: 8, keepalive: true }]);
  });

  it("retries a failed read cursor advance with backoff", async () => {
    vi.useFakeTimers();
    let markAttempts = 0;
    const fetchMock = vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.includes("/agents/brief-read-states")) {
        return Promise.resolve(new Response(JSON.stringify([state()]), { status: 200 }));
      }
      if (url.includes("/brief-read-cursor") && init?.method === "POST") {
        markAttempts += 1;
        if (markAttempts === 1) return Promise.reject(new Error("offline"));
        return Promise.resolve(
          new Response(
            JSON.stringify({ state: state({ read_through_event_seq: 8, unread_count: 0 }) }),
            { status: 200 },
          ),
        );
      }
      return Promise.resolve(new Response(JSON.stringify({}), { status: 200 }));
    });
    vi.stubGlobal("fetch", fetchMock);
    await useRuntimeStore.getState().setRuntimeConnection({ mode: "local" });
    await useRuntimeStore.getState().refreshBriefReadStates();
    useRuntimeStore.setState({
      route: "agent",
      selectedAgentId: "agent-a",
      discovery: {
        ...useRuntimeStore.getState().discovery,
        freshness: "fresh",
      },
    });
    seedReadyConversationScope("agent-a");
    vi.stubGlobal("document", { visibilityState: "visible" });

    useRuntimeStore.getState().markAgentConversationRead("agent-a");
    await vi.advanceTimersByTimeAsync(READ_MARKER_ADVANCE_QUIET_WINDOW_MS);
    await vi.waitFor(() => expect(markAttempts).toBe(1));
    expect(useRuntimeStore.getState().briefReadStateByAgentId["agent-a"]?.unread_count).toBe(0);

    await vi.advanceTimersByTimeAsync(1_000 + READ_MARKER_ADVANCE_QUIET_WINDOW_MS);
    await vi.waitFor(() => expect(markAttempts).toBe(2));
    expect(useRuntimeStore.getState().briefReadStateByAgentId["agent-a"]).toMatchObject({
      read_through_event_seq: 8,
      unread_count: 0,
    });
  });

  it("keeps repeated refreshes consistent with the server response", async () => {
    const fetchMock = vi.fn((input: RequestInfo | URL) => {
      const url = String(input);
      return Promise.resolve(
        new Response(
          url.includes("/agents/brief-read-states")
            ? JSON.stringify([state({ unread_count: 2 })])
            : JSON.stringify({}),
          { status: 200 },
        ),
      );
    });
    vi.stubGlobal("fetch", fetchMock);
    await useRuntimeStore.getState().setRuntimeConnection({ mode: "local" });
    await useRuntimeStore.getState().refreshBriefReadStates();
    const first = useRuntimeStore.getState().briefReadStateByAgentId;
    await useRuntimeStore.getState().refreshBriefReadStates();
    expect(useRuntimeStore.getState().briefReadStateByAgentId).toEqual(first);
    expect(
      fetchMock.mock.calls.filter(([input]) => String(input).includes("/agents/brief-read-states")),
    ).toHaveLength(2);
  });
});

describe("brief projection and hydration", () => {
  afterEach(() => {
    useRuntimeStore.setState({
      sessionsByAgentId: {},
      selectedAgentId: "",
    });
    vi.unstubAllGlobals();
  });


  it("uses persisted brief text for roster patches", () => {
    const patch = agentBriefPatchFromEvents(
      [
        {
          agent_id: "agent-a",
          event_seq: 23,
          ts: "2026-07-10T00:00:00Z",
          type: "brief_created",
          payload: {
            brief_id: "brief-123",
            finalizes_assistant_round_id: "round-123",
          },
        },
      ],
      {
        "brief-123": {
          id: "brief-123",
          text: "Canonical persisted brief.",
        },
      },
    );

    expect(patch).toEqual(
      expect.objectContaining({
        lastBrief: "Canonical persisted brief.",
      }),
    );
  });


  it("tracks loading, transient failure, manual retry, and not found brief states", () => {
    let projection = reduceSessionProjection(createSessionProjectionState(), {
      type: "briefs_hydration_started",
      briefIds: ["brief-123"],
    });
    expect(projection.briefHydrationById["brief-123"]).toEqual({
      briefId: "brief-123",
      status: "loading",
      attempt: 1,
    });

    projection = reduceSessionProjection(projection, {
      type: "briefs_hydration_failed",
      briefIds: ["brief-123"],
      errorKind: "request_failed",
    });
    expect(projection.briefHydrationById["brief-123"]).toEqual({
      briefId: "brief-123",
      status: "failed",
      attempt: 1,
      errorKind: "request_failed",
    });

    projection = reduceSessionProjection(projection, {
      type: "briefs_hydration_started",
      briefIds: ["brief-123"],
    });
    expect(projection.briefHydrationById["brief-123"]?.attempt).toBe(2);

    projection = reduceSessionProjection(projection, {
      type: "briefs_hydrated",
      recordsById: {},
      missingIds: ["brief-123"],
    });
    expect(projection.briefHydrationById["brief-123"]).toEqual({
      briefId: "brief-123",
      status: "not_found",
      attempt: 2,
    });
  });
});


describe("runtime client generation", () => {
  it("drops an old work-item response after switching clients with the same agent id", async () => {
    const localStorage = new MemoryStorage();
    const sessionStorage = new MemoryStorage();
    vi.stubGlobal("window", {
      localStorage,
      sessionStorage,
      setTimeout,
      clearTimeout,
      location: { hostname: "localhost", protocol: "http:" },
    });

    let resolveOldWorkItems!: (response: Response) => void;
    const oldWorkItems = new Promise<Response>((resolve) => {
      resolveOldWorkItems = resolve;
    });
    const fetchMock = vi.fn((input: string | URL | Request) => {
      const url = String(input);
      if (url.includes("/agents/agent-a/work-items")) return oldWorkItems;
      if (url.endsWith("/auth/session/me")) {
        return Promise.resolve(jsonResponse({ user_id: "test-user", auth_method: "token" }));
      }
      if (url.endsWith("/handshake")) return Promise.resolve(jsonResponse({ capabilities: OBSERVER_SYNC_CAPABILITIES }));
      if (url.endsWith("/agents/list")) {
        return Promise.resolve(jsonResponse([{ id: "agent-a", lifecycle: "asleep" }]));
      }
      throw new Error(`Unexpected request: ${url}`);
    });
    vi.stubGlobal("fetch", fetchMock);

    try {
      await useRuntimeStore.getState().setRuntimeConnection({ mode: "local" });
      const staleRefresh = useRuntimeStore.getState().refreshAgentWorkItems("agent-a");
      await vi.waitFor(() => {
        expect(fetchMock).toHaveBeenCalledWith(
          expect.stringContaining("/agents/agent-a/work-items"),
          expect.anything(),
        );
      });

      await useRuntimeStore.getState().setRuntimeConnection({ mode: "local" });
      resolveOldWorkItems(jsonResponse([{ id: "old-work", objective: "old remote", state: "open" }]));
      await staleRefresh;

      expect(useRuntimeStore.getState().bootstrap.agents[0]?.workItems).toEqual([]);
    } finally {
      vi.unstubAllGlobals();
    }
  });
});

describe("projection saturation refresh handling", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("keeps the current roster when a best-effort bootstrap refresh is rejected", async () => {
    const localStorage = new MemoryStorage();
    const sessionStorage = new MemoryStorage();
    vi.stubGlobal("window", {
      localStorage,
      sessionStorage,
      setTimeout,
      clearTimeout,
      location: { hostname: "localhost", protocol: "http:" },
    });

    let saturated = false;
    vi.stubGlobal("fetch", vi.fn((input: string | URL | Request) => {
      const url = String(input);
      if (url.endsWith("/auth/session/me")) return Promise.resolve(jsonResponse({ user_id: "test-user", auth_method: "none" }));
      if (url.endsWith("/handshake")) return Promise.resolve(jsonResponse({ capabilities: OBSERVER_SYNC_CAPABILITIES }));
      if (url.endsWith("/agents/list")) {
        return Promise.resolve(
          saturated
            ? new Response(
                JSON.stringify({
                  ok: false,
                  error: "projection capacity is busy; retry later",
                  code: "projection_busy",
                  retryable: true,
                }),
                {
                  status: 429,
                  headers: {
                    "content-type": "application/json",
                    "retry-after": "1",
                  },
                },
              )
            : jsonResponse([{ id: "agent-a", lifecycle: "asleep" }]),
        );
      }
      throw new Error(`Unexpected request: ${url}`);
    }));

    await useRuntimeStore.getState().setRuntimeConnection({ mode: "local" });
    await Promise.resolve();
    const currentRoster = useRuntimeStore.getState().bootstrap.agents;

    saturated = true;
    await useRuntimeStore.getState().refreshBootstrap({ syncEvents: false });

    expect(useRuntimeStore.getState()).toMatchObject({
      bootstrap: { agents: currentRoster },
      bootstrapLoading: false,
      bootstrapError: undefined,
    });
  });
});

describe("bounded resume refresh scheduling", () => {
  it("limits concurrent refreshes", async () => {
    let active = 0;
    let maxActive = 0;
    const releases: Array<() => void> = [];

    const scheduled = runWithConcurrencyLimit(
      Array.from({ length: 10 }, (_, index) => index),
      4,
      async () => {
        active += 1;
        maxActive = Math.max(maxActive, active);
        await new Promise<void>((resolve) => releases.push(resolve));
        active -= 1;
      },
    );

    await vi.waitFor(() => expect(active).toBe(4));
    while (releases.length) {
      releases.shift()?.();
      await Promise.resolve();
    }
    await scheduled;

    expect(maxActive).toBe(4);
  });

  it("stops starting queued refreshes after the generation becomes stale", async () => {
    let current = true;
    const started: number[] = [];

    await runWithConcurrencyLimit(
      [1, 2, 3, 4, 5],
      1,
      async (value) => {
        started.push(value);
        current = false;
      },
      () => current,
    );

    expect(started).toEqual([1]);
  });
});

describe("resume reconciliation admission", () => {
  afterEach(() => {
    useResumeAdmission.setState({ status: { pending: false, token: 0 } });
    vi.unstubAllGlobals();
  });

  it("holds admission pending for the duration of a deferred reconciliation", async () => {
    vi.stubGlobal("window", {
      localStorage: new MemoryStorage(),
      sessionStorage: new MemoryStorage(),
      setTimeout,
      clearTimeout,
      location: { hostname: "localhost", protocol: "http:" },
    });
    vi.stubGlobal("fetch", vi.fn(() => Promise.reject(new Error("offline"))));

    markResumeReconciliationScheduled();
    expect(useResumeAdmission.getState().status.pending).toBe(true);

    await useRuntimeStore.getState().reconcileAfterResume().catch(() => undefined);
    expect(useResumeAdmission.getState().status.pending).toBe(false);
  });

  it("stays pending when another reconciliation is scheduled mid-run", async () => {
    vi.stubGlobal("window", {
      localStorage: new MemoryStorage(),
      sessionStorage: new MemoryStorage(),
      setTimeout,
      clearTimeout,
      location: { hostname: "localhost", protocol: "http:" },
    });
    vi.stubGlobal("fetch", vi.fn(() => Promise.reject(new Error("offline"))));

    markResumeReconciliationScheduled();
    const first = useRuntimeStore.getState().reconcileAfterResume().catch(() => undefined);
    markResumeReconciliationScheduled();
    await first;
    expect(useResumeAdmission.getState().status.pending).toBe(true);

    await useRuntimeStore.getState().reconcileAfterResume().catch(() => undefined);
    expect(useResumeAdmission.getState().status.pending).toBe(false);
  });
});

describe("agentDetailErrorKind", () => {
  it("classifies AbortError as timeout", () => {
    expect(agentDetailErrorKind(new DOMException("aborted", "AbortError"))).toBe("timeout");
  });

  it("classifies error with timeout message as timeout", () => {
    const err = new Error("Request timed out after 8000ms");
    expect(agentDetailErrorKind(err)).toBe("timeout");
  });

  it("classifies RuntimeHttpError name as http_error", () => {
    const err = new Error("GET /agents/x failed with 500");
    err.name = "RuntimeHttpError";
    expect(agentDetailErrorKind(err)).toBe("http_error");
  });

  it("classifies TypeError as network_error", () => {
    expect(agentDetailErrorKind(new TypeError("fetch failed"))).toBe("network_error");
  });

  it("classifies SyntaxError as parse_error", () => {
    expect(agentDetailErrorKind(new SyntaxError("Unexpected token in JSON"))).toBe("parse_error");
  });

  it("returns unknown for unclassified errors", () => {
    expect(agentDetailErrorKind(new Error("something broke"))).toBe("unknown");
    expect(agentDetailErrorKind("string error")).toBe("unknown");
  });
});

describe("right panel expanded mode", () => {
  afterEach(() => {
    useRuntimeStore.setState({
      rightPanelOpen: true,
      rightPanelMode: "normal",
      rightPanelExpandedNavWasCollapsed: undefined,
      navCollapsed: false,
    });
  });

  it("collapses the nav rail while expanded and restores the pre-expansion nav state", () => {
    useRuntimeStore.setState({ navCollapsed: true, rightPanelMode: "normal" });

    useRuntimeStore.getState().toggleRightPanelExpanded();
    expect(useRuntimeStore.getState()).toMatchObject({
      rightPanelMode: "expanded",
      rightPanelOpen: true,
      navCollapsed: true,
      rightPanelExpandedNavWasCollapsed: true,
    });

    // Nav toggles issued while expanded must not leak into the restore value.
    useRuntimeStore.getState().toggleNavCollapsed();
    expect(useRuntimeStore.getState().navCollapsed).toBe(false);

    useRuntimeStore.getState().toggleRightPanelExpanded();
    expect(useRuntimeStore.getState()).toMatchObject({
      rightPanelMode: "normal",
      navCollapsed: true,
      rightPanelExpandedNavWasCollapsed: undefined,
    });
  });

  it("resets expansion when the panel is closed", () => {
    useRuntimeStore.setState({ navCollapsed: false, rightPanelMode: "normal" });

    useRuntimeStore.getState().toggleRightPanelExpanded();
    useRuntimeStore.getState().setRightPanelOpen(false);
    expect(useRuntimeStore.getState()).toMatchObject({
      rightPanelOpen: false,
      rightPanelMode: "normal",
      navCollapsed: false,
      rightPanelExpandedNavWasCollapsed: undefined,
    });
  });
});

describe("refreshAgentSkillCatalog bounded retry", () => {
  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  function stubSkillWindow() {
    vi.stubGlobal("window", {
      localStorage: new MemoryStorage(),
      sessionStorage: new MemoryStorage(),
      setTimeout,
      clearTimeout,
      location: { hostname: "localhost", protocol: "http:" },
    });
  }

  function skillsFetchMock(skills: () => Response) {
    let calls = 0;
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/agents/agent-a/skills")) {
        calls += 1;
        return skills();
      }
      if (url.endsWith("/handshake")) {
        return jsonResponse({ capabilities: OBSERVER_SYNC_CAPABILITIES });
      }
      if (url.endsWith("/agents/list")) return jsonResponse([]);
      if (url.endsWith("/agents/snapshot")) {
        return jsonResponse({
          contract_version: 1,
          runtime_id: "runtime-1",
          event_log_epoch: "epoch-1",
          visibility_scope_id: "scope-1",
          agents: [],
        });
      }
      throw new Error(`Unexpected request: ${url}`);
    });
    return { fetchMock, calls: () => calls };
  }

  async function connectStreaming() {
    await useRuntimeStore.getState().setRuntimeConnection({ mode: "local" });
    useRuntimeStore.setState({
      discovery: { mode: "authoritative", freshness: "fresh", retryAttempt: 0 },
    });
  }

  it("stores an error placeholder so the fetch effect terminates, then retries with bounded backoff", async () => {
    vi.useFakeTimers();
    stubSkillWindow();
    const { fetchMock, calls } = skillsFetchMock(() => new Response("server error", { status: 500 }));
    vi.stubGlobal("fetch", fetchMock);
    await connectStreaming();

    await useRuntimeStore.getState().refreshAgentSkillCatalog("agent-a");

    // The catalog slot must be filled with an error-carrying entry so the
    // App-level fetch effect does not immediately re-fire (the ~209 rps storm).
    expect(useRuntimeStore.getState().agentSkillCatalogByAgentId["agent-a"]).toMatchObject({
      source: "http",
      error: "GET /agents/agent-a/skills failed with 500",
    });
    expect(useRuntimeStore.getState().agentSkillCatalogErrorByAgentId["agent-a"]).toBe(
      "GET /agents/agent-a/skills failed with 500",
    );
    expect(useRuntimeStore.getState().agentSkillCatalogLoadingByAgentId["agent-a"]).toBe(false);

    await vi.advanceTimersByTimeAsync(90_000);
    // Initial call plus exactly three bounded retries.
    expect(calls()).toBe(4);
    await vi.advanceTimersByTimeAsync(90_000);
    expect(calls()).toBe(4);
  });

  it("pauses retries while the runtime connection is down and resumes after reconnect", async () => {
    vi.useFakeTimers();
    stubSkillWindow();
    const { fetchMock, calls } = skillsFetchMock(() => new Response("server error", { status: 500 }));
    vi.stubGlobal("fetch", fetchMock);
    await connectStreaming();
    useRuntimeStore.setState({ discovery: { mode: "authoritative", freshness: "stale", staleReason: "test", retryAttempt: 1 } });

    await useRuntimeStore.getState().refreshAgentSkillCatalog("agent-a");
    expect(calls()).toBe(1);

    await vi.advanceTimersByTimeAsync(120_000);
    // Paused while disconnected: no additional fetches at all.
    expect(calls()).toBe(1);

    useRuntimeStore.setState({ discovery: { mode: "authoritative", freshness: "fresh", retryAttempt: 0 } });
    await vi.advanceTimersByTimeAsync(120_000);
    // Resumed, and still bounded to three retries.
    expect(calls()).toBe(4);
  });

  it("clears the retry schedule once a retry succeeds", async () => {
    vi.useFakeTimers();
    stubSkillWindow();
    let failing = true;
    const { fetchMock, calls } = skillsFetchMock(() =>
      failing ? new Response("server error", { status: 500 }) : jsonResponse({ skills: [] }),
    );
    vi.stubGlobal("fetch", fetchMock);
    await connectStreaming();

    await useRuntimeStore.getState().refreshAgentSkillCatalog("agent-a");
    failing = false;
    await vi.advanceTimersByTimeAsync(10_000);

    const state = useRuntimeStore.getState();
    expect(calls()).toBe(2);
    expect(state.agentSkillCatalogByAgentId["agent-a"]).toMatchObject({
      source: "http",
      agentId: "agent-a",
      catalog: [],
    });
    expect(state.agentSkillCatalogByAgentId["agent-a"]?.error).toBeUndefined();
    expect(state.agentSkillCatalogErrorByAgentId["agent-a"]).toBeUndefined();

    await vi.advanceTimersByTimeAsync(120_000);
    expect(calls()).toBe(2);
  });

  it("drops error placeholders on resume reset while keeping clean catalogs", () => {
    const previous = useRuntimeStore.getState();
    try {
      useRuntimeStore.setState({
        agentSkillCatalogByAgentId: {
          "agent-clean": { source: "http", catalog: [] },
          "agent-failed": { source: "http", catalog: [], error: "GET failed with 500" },
        },
      });
      const patch = resetTransientRuntimeStateForResume(useRuntimeStore.getState());
      expect(patch.agentSkillCatalogByAgentId).toEqual({
        "agent-clean": { source: "http", catalog: [] },
      });
    } finally {
      useRuntimeStore.setState(previous, true);
    }
  });
});

describe("reconcileFoldedSubagentsOnRosterSnapshot", () => {
  it("marks cached folded subagents stale when folded count changes or active child membership changes", () => {
    const prevAgents = [
      agentSummary({ id: "holon-ops", incarnation: 1, foldedSubagentCount: 3 }),
      agentSummary({
        id: "sub-active",
        incarnation: 1,
        lifecycleAttachment: "supervision_attached",
        rootSupervisorAgentId: "holon-ops",
        directSupervisorAgentId: "holon-ops",
      }),
      agentSummary({ id: "holon-dev", incarnation: 1, foldedSubagentCount: 2 }),
      agentSummary({ id: "holon-gone", incarnation: 1, foldedSubagentCount: 1 }),
    ];
    const nextAgents = [
      // Active child finished and folded: count 3 -> 4, active set changed.
      agentSummary({ id: "holon-ops", incarnation: 1, foldedSubagentCount: 4 }),
      // Unchanged root.
      agentSummary({ id: "holon-dev", incarnation: 1, foldedSubagentCount: 2 }),
      // Count dropped to 0.
      agentSummary({ id: "holon-empty", incarnation: 1, foldedSubagentCount: 0 }),
    ];
    const current = {
      "holon-ops": { items: [], nextCursor: null, loading: false, loaded: true, stale: false, revision: 0 },
      "holon-dev": { items: [], nextCursor: null, loading: false, loaded: true, stale: false, revision: 0 },
      "holon-gone": { items: [], nextCursor: null, loading: false, loaded: true, stale: false, revision: 0 },
      "holon-empty": { items: [], nextCursor: null, loading: false, loaded: true, stale: false, revision: 0 },
    };

    const next = reconcileFoldedSubagentsOnRosterSnapshot(current, prevAgents, nextAgents, false);
    expect(next["holon-ops"]).toMatchObject({ loaded: true, stale: true, revision: 1 });
    expect(next["holon-dev"]).toBe(current["holon-dev"]);
    expect(next["holon-gone"]).toBeUndefined();
    expect(next["holon-empty"]).toBeUndefined();
  });

  it("marks cached folded subagents stale when active children swap even if foldedSubagentCount stays equal", () => {
    const prevAgents = [
      agentSummary({ id: "holon-ops", incarnation: 1, foldedSubagentCount: 3 }),
      agentSummary({
        id: "sub-a",
        incarnation: 1,
        lifecycleAttachment: "supervision_attached",
        rootSupervisorAgentId: "holon-ops",
      }),
    ];
    const nextAgents = [
      agentSummary({ id: "holon-ops", incarnation: 1, foldedSubagentCount: 3 }),
      agentSummary({
        id: "sub-b",
        incarnation: 1,
        lifecycleAttachment: "supervision_attached",
        rootSupervisorAgentId: "holon-ops",
      }),
    ];
    const current = {
      "holon-ops": { items: [], nextCursor: null, loading: false, loaded: true, stale: false, revision: 2 },
    };
    const next = reconcileFoldedSubagentsOnRosterSnapshot(current, prevAgents, nextAgents, false);
    expect(next["holon-ops"]).toMatchObject({ stale: true, revision: 3 });
  });

  it("keeps stale=true if an in-flight loadFoldedSubagents fetch finishes after a newer snapshot bumped revision", async () => {
    const previous = useRuntimeStore.getState();
    let resolveSubagents: ((res: Response) => void) | undefined;
    const fetchMock = vi.fn((input: string | URL | Request) => {
      const url = String(input);
      if (url.endsWith("/handshake")) return Promise.resolve(jsonResponse({ capabilities: OBSERVER_SYNC_CAPABILITIES }));
      if (url.includes("/api/agents/holon-ops/subagents")) {
        return new Promise<Response>((resolve) => {
          resolveSubagents = resolve;
        });
      }
      return Promise.resolve(jsonResponse({}));
    });
    vi.stubGlobal("fetch", fetchMock);
    try {
      await useRuntimeStore.getState().setRuntimeConnection({ mode: "local" });
      useRuntimeStore.setState({
        foldedSubagentsByRootId: {
          "holon-ops": { items: [], nextCursor: null, loading: false, loaded: false, stale: false, revision: 0 },
        },
      });
      const pending = useRuntimeStore.getState().loadFoldedSubagents("holon-ops");
      // Simulate a newer roster snapshot invalidating the cache while the fetch is in flight.
      useRuntimeStore.setState((state) => ({
        foldedSubagentsByRootId: {
          ...state.foldedSubagentsByRootId,
          "holon-ops": {
            ...state.foldedSubagentsByRootId["holon-ops"],
            stale: true,
            revision: 1,
          },
        },
      }));
      resolveSubagents?.(
        jsonResponse({
          limit: 20,
          next_cursor: null,
          subagents: [
            {
              identity: { agent_id: "old-1", name: "Old", incarnation: 1, can_rename: true },
              direct_supervisor_agent_id: "holon-ops",
              status: "asleep",
              scheduling_posture: { posture: "idle", reason: "idle" },
              updated_at: "2026-12-13T10:00:00Z",
              latest_brief: null,
            },
          ],
        }),
      );
      await pending;
      expect(useRuntimeStore.getState().foldedSubagentsByRootId["holon-ops"]).toMatchObject({
        loading: false,
        loaded: true,
        stale: true,
        revision: 1,
      });
    } finally {
      useRuntimeStore.setState(previous, true);
      vi.unstubAllGlobals();
    }
  });
});


function jsonResponse(body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status: 200,
    headers: { "content-type": "application/json" },
  });
}
