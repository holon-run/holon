// @vitest-environment happy-dom
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const mocks = vi.hoisted(() => ({
  acquire: vi.fn(),
  release: vi.fn(),
  peek: vi.fn(),
  deletionPreview: vi.fn(),
  deletionDelete: vi.fn(),
  state: {
    currentUser: { authMethod: "token", userId: "alice" },
    currentUserLoaded: true,
    bootstrap: { connection: { mode: "local", baseUrl: "/api", authRequired: false } },
    discovery: { freshness: "fresh" },
    briefReadStateByAgentId: {},
    sessionsByAgentId: {},
    pruneOperatorPrompts: vi.fn(),
  },
}));
vi.mock("./runtime-store", () => ({
  getRuntimeConnectionConfig: () => ({ mode: "local" }),
  refreshBriefReadStatesInView: vi.fn(),
  retryPendingReadMarker: vi.fn(),
  useRuntimeStore: (select: (state: typeof mocks.state) => unknown) => select(mocks.state),
}));
vi.mock("@holon/conversation-sdk", async (original) => ({
  ...await original<typeof import("@holon/conversation-sdk")>(),
  ConversationClient: class MockConversationClient {
    turnDeletionPreview = mocks.deletionPreview;
    deleteTurnContent = mocks.deletionDelete;
  },
}));
vi.mock("./conversation-scope-store", async (original) => ({
  ...await original<typeof import("./conversation-scope-store")>(),
  acquireConversationScope: mocks.acquire,
  releaseConversationScope: mocks.release,
  peekConversationScope: mocks.peek,
}));

import { conversationCacheKey, resolveConversationScopeKey, useConversationScopeStore } from "./conversation-scope-store";
import { refreshBriefReadStatesInView, retryPendingReadMarker } from "./runtime-store";
import { useConversationSession } from "./useConversationSession";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
let root: Root;
let container: HTMLDivElement;
let current: ReturnType<typeof useConversationSession>;
function Probe({ id, incarnation, readOnly, historyRead }: { id?: string; incarnation?: number; readOnly?: boolean; historyRead?: boolean }) {
  current = useConversationSession(id, undefined, incarnation, readOnly, historyRead);
  return null;
}
async function render(id?: string, incarnation?: number, readOnly?: boolean, historyRead?: boolean) {
  await act(async () => { root.render(createElement(Probe, { id, incarnation, readOnly, historyRead })); });
}
beforeEach(() => {
  mocks.acquire.mockReset();
  mocks.release.mockReset();
  mocks.peek.mockReset().mockReturnValue(null);
  vi.mocked(retryPendingReadMarker).mockClear();
  vi.mocked(refreshBriefReadStatesInView).mockClear();
  useConversationScopeStore.setState({ scopes: {} });
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});
afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

describe("conversation session identity binding", () => {
  it("permits independently admitted history reads but never read-marker writes or a control handle", async () => {
    const actions = {
      loadOlderHistory: vi.fn(), loadNewerHistory: vi.fn(), loadDetail: vi.fn(),
      loadOlderActivities: vi.fn(), loadBrief: vi.fn(), retry: vi.fn(),
    };
    const restoreCachedBrief = vi.fn();
    mocks.peek.mockReturnValue({
      ...actions, restoreCachedBrief, browseState: () => null, historyState: () => ({ kind: "idle" }),
      view: () => ({ reset_reason: null }),
    });
    const key = resolveConversationScopeKey("local", "child", mocks.state.currentUser, 1);
    const view = { scope: {}, turns: [], pending_inputs: [], details: [], through_seq: 1,
      next_before_cursor: null, has_more: false, checkpoint: null, reset_reason: null } as never;
    useConversationScopeStore.setState({ scopes: { [key]: {
      status: { kind: "ready" }, view, displayView: view, version: 1,
    } } });
    await render("child", 1, true, true);
    expect(mocks.acquire).toHaveBeenCalledWith(expect.objectContaining({ readOnly: true, historyRead: true }));
    act(() => {
      current.loadOlderHistory(); current.loadNewerHistory(); current.loadDetail("t");
      current.loadOlderActivities("t"); current.loadBrief("b"); current.retry();
    });
    for (const action of Object.values(actions)) expect(action).toHaveBeenCalledTimes(1);
    expect(restoreCachedBrief).not.toHaveBeenCalled();
    expect(current.conversationReady).toBe(false);
    expect(current.controller).toBeNull();
    expect(retryPendingReadMarker).not.toHaveBeenCalled();
    expect(refreshBriefReadStatesInView).not.toHaveBeenCalled();
    await render(undefined);
    expect(mocks.release).toHaveBeenCalledWith(key, true, true);
  });
  it("blocks preview network actions and pending read-marker writes even with a ready cached view", async () => {
    const actions = {
      loadOlderHistory: vi.fn(), loadNewerHistory: vi.fn(), loadDetail: vi.fn(),
      loadOlderActivities: vi.fn(), loadBrief: vi.fn(), locateSource: vi.fn(),
      returnToLatest: vi.fn(), retry: vi.fn(),
    };
    const restoreCachedBrief = vi.fn();
    mocks.peek.mockReturnValue({
      ...actions, restoreCachedBrief, browseState: () => null, historyState: () => ({ kind: "idle" }),
      view: () => ({ reset_reason: null }),
    });
    const key = resolveConversationScopeKey("local", "child", mocks.state.currentUser, 1);
    const view = { scope: {}, turns: [], pending_inputs: [], details: [], through_seq: 1,
      next_before_cursor: null, has_more: false, checkpoint: null, reset_reason: null } as never;
    useConversationScopeStore.setState({ scopes: { [key]: {
      status: { kind: "ready" }, view, displayView: view, version: 1,
    } } });
    await render("child", 1, true);
    act(() => {
      current.loadOlderHistory(); current.loadNewerHistory(); current.loadDetail("t");
      current.loadOlderActivities("t"); current.loadBrief("b"); current.locateSource();
      current.returnToLatest(); current.retry();
    });
    for (const action of Object.values(actions)) expect(action).not.toHaveBeenCalled();
    expect(restoreCachedBrief).toHaveBeenCalledWith("b");
    expect(retryPendingReadMarker).not.toHaveBeenCalled();
    expect(refreshBriefReadStatesInView).not.toHaveBeenCalled();
    expect(current.conversationReady).toBe(false);
    await render("child", 1, false);
    expect(current.conversationReady).toBe(true);
    expect(retryPendingReadMarker).toHaveBeenCalledWith("child");
    vi.mocked(retryPendingReadMarker).mockClear();
    await act(async () => {
      useConversationScopeStore.setState({ scopes: { [key]: {
        status: { kind: "ready" }, view: {
          ...useConversationScopeStore.getState().scopes[key].view!, through_seq: 2,
        },
        displayView: view, version: 2,
      } } });
    });
    expect(retryPendingReadMarker).toHaveBeenCalledWith("child");
    act(() => current.loadOlderHistory());
    expect(actions.loadOlderHistory).toHaveBeenCalledTimes(1);
  });

  it("revalidates unread state on a hidden conversation head update without a roster refresh", async () => {
    const visibility = vi.spyOn(document, "visibilityState", "get").mockReturnValue("hidden");
    const key = resolveConversationScopeKey("local", "child", mocks.state.currentUser, 1);
    const view = { scope: {}, turns: [], pending_inputs: [], details: [], through_seq: 1,
      next_before_cursor: null, has_more: false, checkpoint: null, reset_reason: null } as never;
    try {
      useConversationScopeStore.setState({ scopes: { [key]: {
        status: { kind: "ready" }, view, displayView: view, version: 1,
      } } });
      await render("child", 1, false);
      vi.mocked(refreshBriefReadStatesInView).mockClear();
      await act(async () => {
        const nextView = { ...useConversationScopeStore.getState().scopes[key].view!, through_seq: 2 };
        useConversationScopeStore.setState({ scopes: { [key]: {
          status: { kind: "ready" }, view: nextView, displayView: nextView, version: 2,
        } } });
      });
      expect(refreshBriefReadStatesInView).toHaveBeenCalledExactlyOnceWith(true);
      await render("child", 1, false);
      expect(refreshBriefReadStatesInView).toHaveBeenCalledTimes(1);
    } finally {
      visibility.mockRestore();
    }
  });

  it("does not re-arm the read-marker retry when a refresh carries the same read-state boundary", async () => {
    const key = resolveConversationScopeKey("local", "child", mocks.state.currentUser, 1);
    const view = { scope: {}, turns: [], pending_inputs: [], details: [], through_seq: 1,
      next_before_cursor: null, has_more: false, checkpoint: null, reset_reason: null } as never;
    useConversationScopeStore.setState({ scopes: { [key]: {
      status: { kind: "ready" }, view, displayView: view, version: 1,
    } } });
    const boundary = {
      event_log_epoch: "epoch-1", visibility_scope_id: "scope-1",
      event_head_seq: 4, read_through_event_seq: 3,
    };
    mocks.state.briefReadStateByAgentId = { child: { ...boundary, revision: 1 } };
    try {
      await render("child", 1, false);
      expect(retryPendingReadMarker).toHaveBeenCalledWith("child");
      vi.mocked(retryPendingReadMarker).mockClear();

      // A new store object with the same epoch/scope/head/cursor boundary is
      // the steady-state refresh outcome; it must not retrigger the advance.
      mocks.state.briefReadStateByAgentId = { child: { ...boundary, revision: 2 } };
      await render("child", 1, false);
      expect(retryPendingReadMarker).not.toHaveBeenCalled();

      // A moved head is a real boundary change and retriggers the retry.
      mocks.state.briefReadStateByAgentId = {
        child: { ...boundary, revision: 3, event_head_seq: 5 },
      };
      await render("child", 1, false);
      expect(retryPendingReadMarker).toHaveBeenCalledWith("child");
    } finally {
      mocks.state.briefReadStateByAgentId = {};
    }
  });

  it("attaches previews explicitly read-only and does not expose readiness or network actions", async () => {
    await render("child", 1, true);
    expect(mocks.acquire).toHaveBeenLastCalledWith(expect.objectContaining({ readOnly: true, incarnation: 1 }));
    expect(current.conversationReady).toBe(false);
    expect(current.controller).toBeNull();
    act(() => {
      current.retry();
      current.loadOlderHistory();
      current.loadNewerHistory();
      current.loadDetail("turn");
      current.loadOlderActivities("turn");
      current.loadBrief("brief");
      current.locateSource();
      current.returnToLatest();
    });
    const key = current.scopeKey;
    await render("child", 1, false);
    expect(mocks.release).toHaveBeenCalledWith(key, true, false);
    expect(mocks.acquire).toHaveBeenLastCalledWith(expect.objectContaining({ readOnly: false, key }));
  });

  it("binds controller acquisition and persistent storage to the admitted incarnation", async () => {
    await render("child", 1);
    const oldKey = resolveConversationScopeKey("local", "child", mocks.state.currentUser, 1);
    expect(current.scopeKey).toBe(oldKey);
    expect(mocks.acquire).toHaveBeenLastCalledWith(expect.objectContaining({
      key: oldKey, agentId: "child", incarnation: 1,
      cacheKey: conversationCacheKey("local", mocks.state.currentUser, 1),
    }));
    await render("child", 2);
    expect(mocks.release).toHaveBeenCalledWith(oldKey, false, false);
    expect(current.scopeKey).not.toBe(oldKey);
    expect(mocks.acquire).toHaveBeenLastCalledWith(expect.objectContaining({
      incarnation: 2,
      cacheKey: conversationCacheKey("local", mocks.state.currentUser, 2),
    }));
  });

  it("does not start before admission and keeps legacy unpinned callers compatible", async () => {
    await render();
    expect(current.scopeKey).toBeNull();
    expect(mocks.acquire).not.toHaveBeenCalled();
    await render("child");
    expect(mocks.acquire).toHaveBeenLastCalledWith(expect.objectContaining({
      incarnation: undefined,
      key: resolveConversationScopeKey("local", "child", mocks.state.currentUser),
    }));
  });
});

describe("turn content deletion wiring", () => {
  const deletionPreview = {
    agent_id: "child", turn_id: "turn-1", turn_index: 3, revision: 7,
    input_count: 2, brief_count: 1, tool_execution_count: 4, transcript_count: 5,
    already_deleted: false, content_deleted_at: null, derived_handling: [],
  } as const;
  const deletionResult = {
    agent_id: "child", turn_id: "turn-1", turn_index: 3,
    content_deleted_at: "2026-12-04T03:00:00Z",
  } as const;

  function mountReadyScope() {
    const controllerRetry = vi.fn();
    const controller = {
      retry: controllerRetry,
      historyState: () => ({ kind: "idle" }),
      briefState: () => null,
      detailState: () => ({ kind: "idle" }),
      view: () => ({ reset_reason: null }),
      browseState: () => null,
      restoreCachedBrief: vi.fn(),
      loadOlderHistory: vi.fn(),
      loadNewerHistory: vi.fn(),
      loadDetail: vi.fn(),
      loadOlderActivities: vi.fn(),
      loadBrief: vi.fn(),
      locateSource: vi.fn(),
      returnToLatest: vi.fn(),
    };
    mocks.peek.mockReturnValue(controller);
    const key = resolveConversationScopeKey("local", "child", mocks.state.currentUser, 1);
    const view = { scope: {}, turns: [], pending_inputs: [], details: [], through_seq: 1,
      next_before_cursor: null, has_more: false, checkpoint: null, reset_reason: null } as never;
    useConversationScopeStore.setState({ scopes: { [key]: {
      status: { kind: "ready" }, view, displayView: view, version: 1,
    } } });
    return { controllerRetry };
  }

  it("hides the delete wiring in preview-only shells instead of exposing a dead entry", async () => {
    await render("child", 1, true, false);
    expect(current.previewTurnDeletion).toBeUndefined();
    expect(current.deleteTurnContent).toBeUndefined();
    expect(mocks.deletionPreview).not.toHaveBeenCalled();
    expect(mocks.deletionDelete).not.toHaveBeenCalled();
  });

  it("delegates the deletion preview to the conversation client for the active agent", async () => {
    mountReadyScope();
    mocks.deletionPreview.mockResolvedValue(deletionPreview);
    await render("child", 1, false);
    await act(async () => { await current.previewTurnDeletion?.("turn-1"); });
    expect(mocks.deletionPreview).toHaveBeenCalledWith("child", "turn-1");
  });

  it("deletes through the client with the expected revision and re-syncs the conversation", async () => {
    const { controllerRetry } = mountReadyScope();
    mocks.deletionDelete.mockResolvedValue(deletionResult);
    await render("child", 1, false);
    let result: unknown;
    await act(async () => { result = await current.deleteTurnContent?.("turn-1", 7); });
    expect(mocks.deletionDelete).toHaveBeenCalledWith("child", "turn-1", 7);
    expect(controllerRetry).toHaveBeenCalledTimes(1);
    expect(result).toEqual(deletionResult);
  });
});
