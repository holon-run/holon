// @vitest-environment happy-dom
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { TurnContentDeletion, TurnContentDeletionPreview } from "@holon/conversation-sdk";

import "../../i18n";
import { TurnDeleteDialog } from "./TurnDeleteDialog";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const TURN = { turnId: "turn-1", turnIndex: 3 };

function previewFixture(overrides: Partial<TurnContentDeletionPreview> = {}): TurnContentDeletionPreview {
  return {
    agent_id: "web",
    turn_id: "turn-1",
    turn_index: 3,
    revision: 7,
    input_count: 2,
    brief_count: 1,
    tool_execution_count: 4,
    transcript_count: 5,
    already_deleted: false,
    content_deleted_at: null,
    derived_handling: ["Prunes derived cache"],
    ...overrides,
  };
}

function deletionFixture(): TurnContentDeletion {
  return {
    agent_id: "web",
    turn_id: "turn-1",
    turn_index: 3,
    revision: 8,
    content_deleted_at: "2026-12-04T03:00:00Z",
    already_deleted: true,
    removed_evidence: 12,
    invalidated_episodes: 1,
  };
}

type Deferred<T> = { promise: Promise<T>; resolve: (value: T) => void; reject: (reason?: unknown) => void };
function deferred<T>(): Deferred<T> {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => { resolve = res; reject = rej; });
  return { promise, resolve, reject };
}

let root: Root;
let container: HTMLDivElement;
const onPreview = vi.fn<() => Promise<TurnContentDeletionPreview | null>>();
const onDelete = vi.fn<(turnId: string, expectedRevision: number) => Promise<TurnContentDeletion | null>>();
const onClose = vi.fn();

function confirmButton(): HTMLButtonElement {
  const buttons = Array.from(container.querySelectorAll("button"));
  const button = buttons.find((b) => b.textContent?.includes("Delete content"));
  if (button === undefined) throw new Error("confirm button not found");
  return button;
}

function cancelButton(): HTMLButtonElement {
  const buttons = Array.from(container.querySelectorAll("button"));
  const button = buttons.find((b) => b.textContent?.includes("Cancel"));
  if (button === undefined) throw new Error("cancel button not found");
  return button;
}

async function mount(
  preview: () => Promise<TurnContentDeletionPreview | null>,
  deleteFn: (turnId: string, expectedRevision: number) => Promise<TurnContentDeletion | null>,
) {
  onPreview.mockImplementation(preview);
  onDelete.mockImplementation(deleteFn);
  await act(async () => {
    root.render(createElement(TurnDeleteDialog, {
      turn: TURN, onPreview: () => onPreview(), onDelete: (turnId, expectedRevision) => onDelete(turnId, expectedRevision), onClose,
    }));
  });
}

beforeEach(() => {
  onPreview.mockReset();
  onDelete.mockReset();
  onClose.mockReset();
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});
afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

describe("TurnDeleteDialog", () => {
  it("renders impact counts, derived handling and the preservation note once the preview resolves", async () => {
    await mount(() => Promise.resolve(previewFixture()), () => Promise.resolve(deletionFixture()));
    expect(onPreview).toHaveBeenCalledTimes(1);
    const html = container.innerHTML;
    expect(html).toContain("Turn #3: 2 inputs, 1 responses, 4 tool executions and 5 transcript entries");
    expect(html).toContain("Prunes derived cache");
    expect(html).toContain("Turn identity, timing and settlement references are preserved");
  });

  it("shows a loading status and keeps confirm disabled until the preview resolves", async () => {
    const gate = deferred<TurnContentDeletionPreview>();
    await mount(() => gate.promise, () => Promise.resolve(deletionFixture()));
    expect(container.querySelector('[role="status"]')?.textContent).toContain("Loading deletion impact");
    expect(confirmButton().disabled).toBe(true);
    await act(async () => { gate.resolve(previewFixture()); });
    expect(confirmButton().disabled).toBe(false);
  });

  it("surfaces a rejected preview as an alert", async () => {
    await mount(() => Promise.reject(new Error("409 conflict: revision drift")), () => Promise.resolve(deletionFixture()));
    const alert = container.querySelector('[role="alert"]');
    expect(alert?.textContent).toContain("409 conflict: revision drift");
    expect(confirmButton().disabled).toBe(true);
  });

  it("reports unavailability when the preview resolves null", async () => {
    await mount(() => Promise.resolve(null), () => Promise.resolve(deletionFixture()));
    const alert = container.querySelector('[role="alert"]');
    expect(alert?.textContent).toContain("Turn content deletion is unavailable for this conversation");
    expect(confirmButton().disabled).toBe(true);
  });

  it("keeps confirm disabled when the turn content is already deleted", async () => {
    await mount(
      () => Promise.resolve(previewFixture({ already_deleted: true, derived_handling: [] })),
      () => Promise.resolve(deletionFixture()),
    );
    expect(container.innerHTML).toContain("This turn's content is already deleted");
    expect(confirmButton().disabled).toBe(true);
    expect(onDelete).not.toHaveBeenCalled();
  });

  it("confirms with the preview revision, closes on success and passes the result through", async () => {
    await mount(() => Promise.resolve(previewFixture()), () => Promise.resolve(deletionFixture()));
    await act(async () => { confirmButton().click(); });
    expect(onDelete).toHaveBeenCalledWith("turn-1", 7);
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("cancels without firing the deletion", async () => {
    await mount(() => Promise.resolve(previewFixture()), () => Promise.resolve(deletionFixture()));
    await act(async () => { cancelButton().click(); });
    expect(onDelete).not.toHaveBeenCalled();
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("keeps the turn content when the server rejects an active turn with 409 turn_active", async () => {
    await mount(
      () => Promise.resolve(previewFixture()),
      () => Promise.reject(new Error("409 turn_active: turn still has an open execution attempt")),
    );
    await act(async () => { confirmButton().click(); });
    const alert = container.querySelector('[role="alert"]');
    expect(alert?.textContent).toContain("409 turn_active");
    expect(onClose).not.toHaveBeenCalled();
    expect(onDelete).toHaveBeenCalledTimes(1);
  });

  it("keeps the turn content when the server rejects a stale preview revision with 409 turn_revision_conflict", async () => {
    await mount(
      () => Promise.resolve(previewFixture()),
      () => Promise.reject(new Error("409 turn_revision_conflict: turn revision changed since the preview")),
    );
    await act(async () => { confirmButton().click(); });
    const alert = container.querySelector('[role="alert"]');
    expect(alert?.textContent).toContain("409 turn_revision_conflict");
    expect(onClose).not.toHaveBeenCalled();
    expect(onDelete).toHaveBeenCalledWith("turn-1", 7);
  });

  it("surfaces a rejected deletion as an alert and keeps the dialog open for retry", async () => {
    await mount(() => Promise.resolve(previewFixture()), () => Promise.reject(new Error("409 conflict: turn is claimed")));
    await act(async () => { confirmButton().click(); });
    const alert = container.querySelector('[role="alert"]');
    expect(alert?.textContent).toContain("409 conflict: turn is claimed");
    expect(onClose).not.toHaveBeenCalled();
    // Retry path: the wiring is re-invoked with the same stored revision.
    onDelete.mockImplementation(() => Promise.resolve(deletionFixture()));
    await act(async () => { confirmButton().click(); });
    expect(onDelete).toHaveBeenLastCalledWith("turn-1", 7);
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("reports unavailability when the deletion resolves null instead of closing", async () => {
    await mount(() => Promise.resolve(previewFixture()), () => Promise.resolve(null));
    await act(async () => { confirmButton().click(); });
    const alert = container.querySelector('[role="alert"]');
    expect(alert?.textContent).toContain("Turn content deletion is unavailable for this conversation");
    expect(onClose).not.toHaveBeenCalled();
  });
});
