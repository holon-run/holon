import { renderToStaticMarkup as renderStatic } from "react-dom/server";
import type { ReactNode } from "react";
import { ClipboardProvider } from "../../components/ClipboardProvider";
import { describe, expect, it } from "vitest";

import type {
  BriefRecord,
  ConversationActivity,
  ConversationBriefLoadState,
  ConversationDetailLoadState,
  ConversationStateView,
  ConversationTurnSummary,
} from "@holon/conversation-sdk";

import "../../i18n";
import { ConversationSyncStatus, ConversationTimeline, TaskResultRow, deduplicateTurnResponseBriefs, executionProcessActivities, isInputPreviewTruncated, parseInputPreview, summarizeActivity, conversationActivityToInspectorActivity } from "./ConversationTimeline";
import { taskResultFailureReason, taskResultPreview } from "../../runtime/conversation-input";
import taskResultInputs from "../../../../../tests/fixtures/client-wire/task-result-inputs.json";
import { decodeTurnInputSummary } from "@holon/conversation-sdk";
import { buildConversationSessionModel } from "../../runtime/conversation-view-model";

function renderToStaticMarkup(node: ReactNode): string {
  return renderStatic(<ClipboardProvider>{node}</ClipboardProvider>);
}

function turnSummary(
  turnId: string,
  turnIndex: number,
  overrides: Partial<ConversationTurnSummary> = {},
): ConversationTurnSummary {
  return {
    turn_id: turnId,
    key: { turn_index: turnIndex, turn_id: turnId },
    revision: 1,
    presentation_class: "operator",
    inputs: [],
    execution: { kind: "active" },
    result: { kind: "pending" },
    settled: false,
    attention: null,
    detail_coverage: { kind: "complete" },
    brief_ids: [],
    ...overrides,
  };
}

function stateView(turns: ConversationTurnSummary[]): ConversationStateView {
  return {
    scope: {
      remote_id: "local",
      agent_id: "web",
      generation: 1,
      runtime_id: "runtime-a",
      event_log_epoch: "epoch-a",
      visibility_scope_id: "scope-a",
      schema_version: 1,
      query_version: 1,
    },
    turns,
    pending_inputs: [],
    details: [],
    next_before_cursor: null,
    has_more: false,
    checkpoint: "checkpoint" as never,
    through_seq: 10,
    reset_reason: null,
  };
}

const brief: BriefRecord = {
  id: "brief-1",
  agent_id: "web",
  workspace_id: "ws",
  kind: "result",
  created_at: "2026-09-15T08:00:00Z",
  content_source: { kind: "inline" },
  text: "这是结果内容 markdown",
  attachments: null,
  related_message_id: null,
  related_task_id: null,
};

function renderTimeline(
  turns: ConversationTurnSummary[],
  options: {
    status?: never;
    pendingInputs?: never;
    localPendingPrompts?: never;
    brief?: BriefRecord;
    onLoadBrief?: (briefId: string) => void;
    details?: ConversationStateView["details"];
    historyOnly?: boolean;
    onPreviewTurnDeletion?: () => Promise<never>;
    onDeleteTurnContent?: () => Promise<never>;
  } = {},
): string {
  const model = buildConversationSessionModel({
    status: options.status ?? { kind: "ready" },
    view: { ...stateView(turns), details: options.details ?? [] },
    historyState: { kind: "idle" },
    briefs: new Map([["brief-1", options.brief ?? brief]]),
    briefLoadStates: new Map(),
    detailLoadStates: new Map(),
  });
  const withPending =
    options.pendingInputs === undefined && options.localPendingPrompts === undefined
      ? model
      : {
        ...model,
        pendingInputs: options.pendingInputs ?? model.pendingInputs,
        localPendingPrompts: options.localPendingPrompts ?? model.localPendingPrompts,
      };
  return renderToStaticMarkup(
    <ConversationTimeline
      historyOnly={options.historyOnly}
      model={withPending}
      onPreviewTurnDeletion={options.onPreviewTurnDeletion}
      onDeleteTurnContent={options.onDeleteTurnContent}
      onLoadBrief={options.onLoadBrief ?? (() => { })}
      onLoadDetail={() => { }}
      onLoadOlderActivities={() => { }}
      onRetry={() => { }}
      briefRecord={(id) => (id === "brief-1" ? options.brief ?? brief : null)}
      briefLoadState={(id) =>
        id === "brief-1" ? ({ kind: "ready", brief: options.brief ?? brief } as ConversationBriefLoadState) : null
      }
      detailLoadState={(): ConversationDetailLoadState => ({ kind: "idle" })}
    />,
  );
}

describe("executionProcessActivities", () => {
  it("does not present a persisted active turn as live execution in the history-only shell", () => {
    const html = renderTimeline([turnSummary("unconfirmed", 1)], { historyOnly: true });
    expect(html).toContain("Execution unconfirmed");
    expect(html.split("</header>")[0]).not.toContain("is-spinning");
    expect(html).not.toContain("Running");
  });

  const activity = (id: string, summary: string, kind: ConversationActivity["kind"] = "assistant"): ConversationActivity => ({
    id, summary, kind, revision: 1, key: { event_seq: 1, activity_id: id },
  } as ConversationActivity);

  it("removes only the final duplicate and preserves progress, tools, errors and waits without mutating the log", () => {
    const entries = [activity("input", "Question", "operator"), activity("progress", "Done"),
    activity("tool", "Read file", "tool"), activity("final", "Done"),
    activity("error", "Delivery error", "error"), activity("wait", "Waiting", "wait")];
    const original = structuredClone(entries);
    const inputs = [{ message_id: "message", preview: "Question", activity_key: entries[0].key }];
    expect(executionProcessActivities(entries, ["Other brief", "Done"], true, inputs).map((item) => item.id))
      .toEqual(["progress", "tool", "error", "wait"]);
    expect(entries).toEqual(original);
  });

  it("preserves operator activities outside the bounded input summary", () => {
    const represented = activity("represented", "Question", "operator");
    const overflow = activity("overflow", "Earlier question", "operator");
    const inputs = [{ message_id: "message", preview: "Question", activity_key: represented.key }];
    expect(executionProcessActivities([represented, overflow], [], false, inputs)).toEqual([overflow]);
  });

  it("keeps the final output during execution and until a readable matching brief arrives", () => {
    const entries = [activity("final", "Done")];
    expect(executionProcessActivities(entries, ["Done"], false)).toEqual(entries);
    expect(executionProcessActivities(entries, [], true)).toEqual(entries);
    expect(executionProcessActivities(entries, ["Different"], true)).toEqual(entries);
  });

  it("deduplicates identical-body briefs within the same turn while preserving work_item_id and deep-link anchor", () => {
    const workBrief: BriefRecord = {
      ...brief,
      id: "brief-work",
      work_item_id: "work_123",
      text: "下一单 #4016 已关闭，不用再讨论。\n\n本轮候选已看完。",
    };
    const replyBrief: BriefRecord = {
      ...brief,
      id: "brief-reply",
      text: "  下一单 #4016 已关闭，不用再讨论。\r\n\r\n本轮候选已看完。  ",
    };
    const records = new Map<string, BriefRecord>([
      ["brief-work", workBrief],
      ["brief-reply", replyBrief],
    ]);
    const collapsed = deduplicateTurnResponseBriefs(
      ["brief-reply", "brief-work"],
      (id) => records.get(id) ?? null,
      "brief:brief-work",
    );
    expect(collapsed).toHaveLength(1);
    expect(collapsed[0].primaryId).toBe("brief-reply");
    expect(collapsed[0].anchorId).toBe("brief-work");
    expect(collapsed[0].mergedBrief?.work_item_id).toBe("work_123");

    const model = buildConversationSessionModel({
      status: { kind: "ready" },
      view: stateView([
        turnSummary("turn-dup", 4949, {
          execution: { kind: "terminal", outcome: "completed" },
          result: { kind: "available" },
          settled: true,
          brief_ids: ["brief-work", "brief-reply"],
        }),
      ]),
      historyState: { kind: "idle" },
      briefs: records,
      briefLoadStates: new Map(),
      detailLoadStates: new Map(),
    });
    const html = renderToStaticMarkup(
      <ConversationTimeline
        model={model}
        onOpenWorkItemId={() => { }}
        onLoadBrief={() => { }}
        onLoadDetail={() => { }}
        onLoadOlderActivities={() => { }}
        onRetry={() => { }}
        briefRecord={(id) => records.get(id) ?? null}
        briefLoadState={(id) => {
          const b = records.get(id);
          return b ? ({ kind: "ready", brief: b } as ConversationBriefLoadState) : null;
        }}
        detailLoadState={(): ConversationDetailLoadState => ({ kind: "idle" })}
      />,
    );
    expect(html.match(/data-conversation-anchor="brief:/g)).toHaveLength(1);
    expect(html).toContain("View work item");
  });

  it("does not remove earlier matching progress or a truncated prefix", () => {
    const entries = [activity("progress", "Done"), activity("final", "Done with details")];
    expect(executionProcessActivities(entries, ["Done"], true)).toEqual(entries);
    expect(executionProcessActivities([entries[0]], ["Done with details"], true)).toEqual([entries[0]]);
  });

  it("normalizes line endings and outer whitespace but preserves Markdown code indentation", () => {
    expect(executionProcessActivities([activity("final", "\nDone\r\n\r\n```\r\n  code\r\n```\n")],
      ["Done\n\n```\n  code\n```"], true)).toEqual([]);
    const entries = [activity("final", "Done\n\n```\n  code\n```")];
    expect(executionProcessActivities(entries, ["Done\n\n```\ncode\n```"], true)).toEqual(entries);
  });

  it("compares legacy assistant text blocks through the existing safe renderer", () => {
    const entries = [activity("final", JSON.stringify({
      blocks: [
        { type: "thinking", thinking: "private" }, { type: "text", text: "Done" },
        { type: "text", text: "Details" },
      ]
    }))];
    expect(executionProcessActivities(entries, ["Done\n\nDetails"], true)).toEqual([]);
    const hidden = [activity("thinking", JSON.stringify({ blocks: [{ type: "thinking", thinking: "private" }] }))];
    expect(executionProcessActivities(hidden, [""], true)).toEqual([]);
  });

  it.each([false, true])("skips assistant rounds without display text while preserving other activities (terminal=%s)", (terminal) => {
    const hidden = [activity("empty", ""), activity("space", " \n\t"),
    activity("tools-only", JSON.stringify({ blocks: [{ type: "tool_use", name: "ExecCommand" }] })),
    activity("partial-legacy", '{"blocks":[')];
    const visible = [activity("progress", "Reading files"), activity("tool", "", "tool"),
    activity("error", "", "error"), activity("wait", "", "wait")];
    expect(executionProcessActivities([...hidden, ...visible], [], terminal)).toEqual(visible);
    // An initially empty round becomes visible when the next revision contains text.
    expect(executionProcessActivities([{ ...hidden[0], revision: 2, summary: "Now reading" }], [], terminal))
      .toEqual([{ ...hidden[0], revision: 2, summary: "Now reading" }]);
  });
});

describe("ConversationTimeline", () => {
  it("shows budget exhaustion as a run failure rather than a create failure", () => {
    const html = renderTimeline([turnSummary("budget-failed", 1, {
      execution: { kind: "terminal", outcome: "baseline_over_budget" },
      result: { kind: "none", reason: { kind: "reducer_only", reason: "failed" } },
      settled: true,
    })]);
    expect(html).toContain("baseline_over_budget");
    expect(html).toContain("This is not a failed agent creation.");
    expect(html).not.toContain("Failed to create agent.");
  });
  it("renders operator inputs and briefs with a compact turn header", () => {
    const html = renderTimeline([
      turnSummary("turn-1", 1, {
        inputs: [{ message_id: "m-1", preview: '{"type":"text","text":"帮我检查发布"}' }],
      }),
      turnSummary("turn-2", 2, {
        execution: { kind: "terminal", outcome: "completed" },
        result: { kind: "available" },
        settled: true,
        brief_ids: ["brief-1"],
      }),
    ]);
    expect(html).toContain("帮我检查发布");
    expect(html).toContain('aria-label="Copy message"');
    expect(html).toContain("这是结果内容 markdown");
    expect(html).toContain('aria-label="Conversation turn 2"');
    expect(html).not.toContain("timeline-turn-rail");
    expect(html).toContain("Operator message");
    expect(html).not.toContain("Turn ended");
    expect(html.indexOf("Execution details")).toBeLessThan(html.indexOf("这是结果内容 markdown"));
  });

  it("keeps legacy historical briefs readable without claiming delivery is pending", () => {
    const html = renderTimeline([turnSummary("legacy", 1, {
      execution: { kind: "terminal", outcome: "completed" },
      result: { kind: "available" }, settled: false, brief_ids: ["brief-1"],
    })]);
    expect(html).toContain("这是结果内容 markdown");
    expect(html).toContain('aria-expanded="false"');
    expect(html).not.toContain("waiting for the result");
  });

  it.each(["operator", "timer", "external", "system", "task"] as const)(
    "omits the completed-without-brief fallback for %s turns while preserving input and details",
    (presentationClass) => {
      const html = renderTimeline([turnSummary("no-brief", 1, {
        presentation_class: presentationClass,
        inputs: [{ message_id: "source", preview: "Original prompt", presentation_class: presentationClass }],
        execution: { kind: "terminal", outcome: "completed" }, settled: true,
        result: { kind: "none", reason: { kind: "aborted" } },
      })]);
      expect(html).toContain('data-turn-id="no-brief"');
      expect(html).not.toContain("conversation-turn-notice");
      expect(html).not.toContain("conversation-brief");
      expect(html).toContain("Execution details");
      expect(html).toContain('aria-expanded="false"');
      if (presentationClass === "operator") {
        expect(html).toContain("Original prompt");
        expect(html).not.toContain(" is-compact");
      } else {
        expect(html).toContain(" is-compact");
      }
    },
  );

  it("preserves stopped and unavailable notices", () => {
    const html = renderTimeline([
      turnSummary("turn-a", 1, {
        execution: { kind: "terminal", outcome: "aborted" },
        result: { kind: "none", reason: { kind: "aborted" } },
      }),
      turnSummary("turn-b", 2, {
        execution: { kind: "terminal", outcome: "completed" },
        result: { kind: "unavailable", reason: "retention_gap", retryable: false },
      }),
    ]);
    expect(html).toContain("This turn was stopped");
    expect(html).toContain("Result unavailable");
    expect(html).not.toContain("waiting for the result");
  });

  it("keeps pending input chips visible while reconnecting", () => {
    const html = renderTimeline([], {
      status: { kind: "reconnecting", attempt: 2, delayMs: 1000 },
      pendingInputs: [{ message_id: "m-2", revision: 1, state: "queued", preview: "" }],
    } as never);
    expect(html).toContain("Queued, waiting to run");
    expect(html).not.toContain("conversation-status-banner");
  });

  it("echoes pending input preview text on the chip", () => {
    const html = renderTimeline([], {
      pendingInputs: [
        {
          message_id: "m-live",
          revision: 2,
          state: "assigning",
          preview: '{"type":"text","text":"看看这轮渲染"}',
        },
        { message_id: "m-legacy", revision: 1, state: "queued", preview: "" },
      ],
    } as never);
    expect(html).toContain("看看这轮渲染");
    expect(html).toContain("Queued, waiting to run");
  });

  it("renders local echo below server-queued operator inputs with a distinct label", () => {
    const html = renderTimeline([], {
      pendingInputs: [{ message_id: "m-queued", revision: 1, state: "queued", preview: "older queued prompt", presentation_class: "operator" }],
      localPendingPrompts: [{ clientId: "client-1", text: "newer local echo", createdAt: "2026-09-29T10:00:00Z" }],
    } as never);
    expect(html.indexOf("newer local echo")).toBeGreaterThan(html.indexOf("older queued prompt"));
    expect((html.match(/aria-label="Pending inputs"/g) ?? []).length).toBe(1);
    expect(html).toContain('aria-label="Sending…"');
  });

  it("renders an empty state when ready with no turns", () => {
    const html = renderTimeline([]);
    expect(html).toContain("No conversation activity yet");
  });

  it("renders the loading state for a scope-less view before bootstrap", () => {
    // Cold cache miss: the SDK has not bootstrapped a scoped view yet, so
    // the pane must show the loading spinner instead of a blank surface.
    const html = renderToStaticMarkup(
      <ConversationTimeline
        model={buildConversationSessionModel({
          status: { kind: "loading" },
          view: { ...stateView([]), scope: null },
          historyState: { kind: "idle" },
          briefs: new Map(),
          briefLoadStates: new Map(),
          detailLoadStates: new Map(),
        })}
        onLoadBrief={() => { }}
        onLoadDetail={() => { }}
        onLoadOlderActivities={() => { }}
        onRetry={() => { }}
        briefRecord={() => null}
        briefLoadState={() => null}
        detailLoadState={() => ({ kind: "idle" })}
      />,
    );
    expect(html).toContain("conversation-loading");
    expect(html).not.toContain("No conversation activity yet");
  });

  it("keeps terminal turns collapsed and active turns expanded by default", () => {
    const html = renderTimeline([
      turnSummary("turn-active", 1),
      turnSummary("turn-done", 2, {
        execution: { kind: "terminal", outcome: "completed" },
        result: { kind: "available" },
        brief_ids: ["brief-1"],
      }),
    ]);
    const expanded = renderToStaticMarkup(
      <ConversationTimeline
        model={buildConversationSessionModel({
          status: { kind: "ready" },
          view: stateView([turnSummary("turn-active", 1)]),
          historyState: { kind: "idle" },
          briefs: new Map(),
          briefLoadStates: new Map(),
          detailLoadStates: new Map(),
        })}
        onLoadBrief={() => { }}
        onLoadDetail={() => { }}
        onLoadOlderActivities={() => { }}
        onRetry={() => { }}
        briefRecord={() => null}
        briefLoadState={() => null}
        detailLoadState={() => ({ kind: "idle" })}
      />,
    );
    expect(html).toContain('aria-expanded="false"');
    expect(expanded).toContain('aria-expanded="true"');
  });
});

describe("parseInputPreview", () => {
  it("extracts text from serialized message bodies", () => {
    expect(parseInputPreview('{"type":"text","text":"hello"}')).toBe("hello");
    expect(parseInputPreview('{"type":"json","value":{"a":1}}')).toContain('"a"');
    expect(parseInputPreview("plain")).toBe("plain");
    expect(parseInputPreview("")).toBe("");
  });

  it("recovers readable text from byte-truncated serialized text bodies", () => {
    const text = 'First line\n\nQuoted "value" and a path\\name. ' + "More detail. ".repeat(300);
    const preview = JSON.stringify({ type: "text", text }).slice(0, 2048);
    const parsed = parseInputPreview(preview);
    expect(parsed).toContain('First line\n\nQuoted "value" and a path\\name.');
    expect(parsed).toMatch(/…$/);
    expect(parsed).not.toContain('{"type":"text"');

    expect(parseInputPreview('{"type":"text","text":"ends with an incomplete escape\\')).toBe("ends with an incomplete escape…");
    expect(parseInputPreview('{"unknown":"shape"')).toBe('{"unknown":"shape"');
  });
});

describe("isInputPreviewTruncated", () => {
  it("flags only byte-truncated serialized text bodies", () => {
    expect(isInputPreviewTruncated('{"type":"text","text":"hello"}')).toBe(false);
    expect(isInputPreviewTruncated("plain preview")).toBe(false);
    expect(isInputPreviewTruncated("")).toBe(false);
    const text = "y".repeat(3000);
    const preview = JSON.stringify({ type: "text", text }).slice(0, 2048);
    expect(isInputPreviewTruncated(preview)).toBe(true);
  });
});

describe("summarizeActivity", () => {
  it("preserves readable assistant text without flattening Markdown", () => {
    const long = "x".repeat(400);
    const summary = summarizeActivity({
      kind: "assistant",
      id: "a-1",
      key: { event_seq: 1, activity_id: "a-1" },
      revision: 1,
      summary: JSON.stringify({ blocks: [{ type: "text", text: long }] }),
    });
    expect(summary).toEqual({ display: long, plain: long });
  });

  it("surfaces tool summaries verbatim", () => {
    const summary = summarizeActivity({
      kind: "tool",
      id: "t-1",
      key: { event_seq: 2, activity_id: "t-1" },
      revision: 1,
      summary: "completed",
    });
    expect(summary.display).toBe("completed");
  });
});


describe("conversation presentation boundaries", () => {
  it("does not render reducer-only task updates as empty conversation turns", () => {
    const html = renderTimeline([turnSummary("receipt", 1, {
      presentation_class: "task", execution: { kind: "terminal", outcome: "completed" },
      result: { kind: "none", reason: { kind: "reducer_only", reason: "task_result_without_model_reentry" } },
      settled: true,
    }), turnSummary("response", 2, {
      presentation_class: "task", execution: { kind: "terminal", outcome: "completed" },
      brief_ids: ["brief-1"], result: { kind: "available" }, settled: true,
    })]);
    expect(html).not.toContain('data-turn-id="receipt"');
    expect(html).toContain('data-turn-id="response"');
    expect(html).toContain("这是结果内容 markdown");
  });

  it("omits elapsed time on waiting labels while keeping completed execution duration", () => {
    for (const attention of [null, { kind: "waiting" as const }]) {
      const html = renderTimeline([turnSummary("waiting", 1, {
        execution: { kind: "terminal", outcome: "completed" }, duration_ms: 60000, attention,
      })]);
      expect(html).not.toContain('class="conversation-turn-elapsed"');
    }
    const html = renderTimeline([turnSummary("completed", 1, {
      execution: { kind: "terminal", outcome: "completed" }, duration_ms: 60000,
      brief_ids: ["brief-1"], result: { kind: "available" }, settled: true,
    })]);
    expect(html).toContain('class="conversation-turn-elapsed"');
    expect(html).toContain("Took 1:00");
    expect(html).toContain('aria-label="Took 1:00">1:00</time>');
    expect(html).not.toContain(">Took ");
  });

  it("preserves Markdown links and ordinary JSON in display text", () => {
    for (const raw of ['[Source](https://example.com)', '{"files": 3}', '[1, 2]']) {
      expect(summarizeActivity({ kind: "assistant", id: "a", key: { event_seq: 1, activity_id: "a" }, revision: 1, summary: raw }))
        .toEqual({ display: raw, plain: raw });
    }
  });

  it("never returns hidden blocks or malformed transcript JSON as display or inspector text", () => {
    for (const raw of [
      '{"blocks":[{"type":"thinking","text":"private reasoning","signature":"secret"}]}',
      '{"blocks":[{"type":"text","text":"truncated',
      '{"active_model":"private","checkpoint":"secret"}',
    ]) {
      expect(summarizeActivity({ kind: "assistant", id: "a", key: { event_seq: 1, activity_id: "a" }, revision: 1, summary: raw }))
        .toEqual({ display: "", plain: "" });
    }
  });
  it("shows an early Brief while execution is still active", () => {
    const html = renderTimeline([turnSummary("active", 1, { brief_ids: ["brief-1"], result: { kind: "available" } })]);
    expect(html).toContain("Working");
    expect(html).toContain("这是结果内容 markdown");
  });
  it("does not present an unvalidated cached active turn as working", () => {
    const html = renderTimeline([turnSummary("cached", 1)], { status: { kind: "loading" } } as never);
    expect(html).toContain("Syncing");
    expect(html).not.toContain("Working");
  });
  it.each(["loading", "paused"] as const)("silences the %s banner during background access checks", (kind) => {
    const model = buildConversationSessionModel({
      status: { kind }, view: stateView([]), historyState: { kind: "idle" },
      briefs: new Map(), briefLoadStates: new Map(), detailLoadStates: new Map(),
    });
    expect(renderToStaticMarkup(<ConversationSyncStatus model={model} onRetry={() => { }} />))
      .toContain("conversation-status-banner");
    expect(renderToStaticMarkup(<ConversationSyncStatus model={model} onRetry={() => { }} backgroundAccessCheck />))
      .not.toContain("conversation-status-banner");
    expect(renderToStaticMarkup(<ConversationSyncStatus model={{
      ...model, status: { kind: "reconnecting", attempt: 1, delayMs: 500 },
    }} onRetry={() => { }} backgroundAccessCheck />)).toContain("is-reconnecting");
  });
  it.each(["loading", "paused", "reconnecting"])("keeps active execution expanded during %s without an inline banner", (kind) => {
    const html = renderTimeline([turnSummary("active", 1)], { status: { kind, attempt: 1, delayMs: 500 } } as never);
    expect(html).toContain('aria-expanded="true"');
    expect(html).toContain("Syncing");
    expect(html).not.toContain("conversation-status-banner");
  });
  it("puts queued input after history and exposes system provenance without a user bubble", () => {
    const html = renderTimeline([turnSummary("background", 1, {
      presentation_class: "system", inputs: [{ message_id: "system", preview: "recheck" }],
      started_at: "2026-09-16T01:02:03Z",
      execution: { kind: "terminal", outcome: "completed" }, result: { kind: "available" },
      settled: true, brief_ids: ["brief-1"],
    })], { pendingInputs: [{ message_id: "queued", revision: 1, state: "queued", preview: "new prompt", presentation_class: "operator" }] } as never);
    expect(html).toContain("System wake");
    expect(html).toContain('dateTime="2026-09-16T01:02:03Z"');
    expect(html).not.toContain('class="conversation-input-line"');
    expect(html.indexOf("new prompt")).toBeGreaterThan(html.indexOf("这是结果内容 markdown"));
  });

  it("keeps task and unknown pending sources in a collapsed event area before the latest turn", () => {
    const html = renderTimeline([turnSummary("latest", 1)], {
      pendingInputs: [
        { message_id: "task", revision: 1, state: "queued", preview: "command task completed", presentation_class: "task" },
        { message_id: "legacy", revision: 1, state: "queued", preview: "unknown provenance" },
      ]
    } as never);
    expect(html).toContain("Task result");
    expect(html).toContain("Incoming message");
    expect(html).not.toContain('class="conversation-pending-chip"');
    expect(html).not.toContain(' open=""');
    expect(html.indexOf("Pending events")).toBeLessThan(html.indexOf('data-turn-id="latest"'));
  });
});

describe("operator sender attribution", () => {
  it("shows each message's sender in initial, interjected and pending inputs", () => {
    const html = renderTimeline([turnSummary("senders", 1, {
      inputs: [
        { message_id: "alice", preview: "Initial", actor_display_name: "Alice" },
        { message_id: "bob", preview: "Correction", actor_display_name: "Bob", presentation_class: "operator", interjected: true },
        { message_id: "local", preview: "Local control" },
        { message_id: "empty", preview: "Blank name", actor_display_name: "  " },
      ]
    })], {
      pendingInputs: [
        { message_id: "pending", revision: 1, state: "queued", preview: "Next", presentation_class: "operator", actor_display_name: "Carol" },
        { message_id: "system", revision: 1, state: "queued", preview: "Event", presentation_class: "system", actor_display_name: "Not an operator" },
      ]
    } as never);
    expect(html.match(/class="conversation-input-sender"/g)).toHaveLength(3);
    for (const name of ["Alice", "Bob", "Carol"]) expect(html).toContain(`>${name}</span>`);
    expect(html).not.toContain("Not an operator");
  });
});

describe("input event presentation", () => {
  it.each(["operator", "system", "task", "timer"] as const)("renders initial %s inputs once while retaining execution progress", (source) => {
    const input = { message_id: "initial", preview: "Start work", presentation_class: source };
    const html = renderTimeline([turnSummary("dedup", 1, { presentation_class: source, inputs: [input] })], {
      details: [{
        turn_id: "dedup", detail_revision: 1, coverage: { kind: "complete" },
        has_more: false, next_before_cursor: null, invalidated: false, truncated: false,
        activities: [
          { kind: "operator", id: "operator:initial", key: { event_seq: 1, activity_id: "operator:initial" }, revision: 1, summary: "Start work" },
          { kind: "assistant", id: "progress", key: { event_seq: 2, activity_id: "progress" }, revision: 1, summary: "Checking results" },
        ],
      }],
    });
    expect(html.match(/Start work/g)).toHaveLength(1);
    expect(html).not.toContain('data-activity-id="operator:initial"');
    expect(html).toContain("Checking results");
  });

  it("renders whitelisted model rows and the observed route in the turn header", () => {
    const html = renderTimeline([turnSummary("model-turn", 1)], {
      details: [{
        turn_id: "model-turn", detail_revision: 2, coverage: { kind: "complete" },
        has_more: false, next_before_cursor: null, invalidated: false, truncated: false,
        activities: [
          {
            kind: "model_request", id: "model_request:model-turn:1",
            key: { event_seq: 1, activity_id: "model_request:model-turn:1" }, revision: 2,
            summary: "fixture/fixture@default/primary · succeeded · 12ms",
            provider: "fixture", model_ref: "fixture@default/primary",
            dispatch_reason: "initial", status: "succeeded", duration_ms: 12,
          },
          {
            kind: "model_switch", id: "model_switch:model-turn:1",
            key: { event_seq: 2, activity_id: "model_switch:model-turn:1" }, revision: 1,
            summary: "fixture@default/primary -> fixture@default/fallback · retry",
            from_provider: "fixture", from_model_ref: "fixture@default/primary",
            to_provider: "fixture", to_model_ref: "fixture@default/fallback",
            reason_category: "retry",
          },
        ],
      }],
    });
    expect(html).toContain("fixture/fixture@default/primary");
    expect(html).toContain("Succeeded");
    expect(html).toContain("fixture/fixture@default/primary → fixture/fixture@default/fallback");
    expect(html.split("</header>")[0]).toContain("fixture/fixture@default/fallback");
  });

  it("keeps unmatched input identity for full-message hydration without assuming a human sender", () => {
    const summary = JSON.stringify({ type: "text", text: "A long task result" }).slice(0, -5);
    const activity: ConversationActivity = {
      kind: "operator", id: "operator:old-message", revision: 1,
      key: { event_seq: 10, activity_id: "operator:old-message" }, summary
    };
    const inspector = conversationActivityToInspectorActivity(activity);
    expect(inspector).toMatchObject({ id: activity.id, messageId: "old-message", kind: "event", label: "Input message" });
    expect(inspector.body).toBe("Structured event");
    expect(summarizeActivity(activity).display).toBe("Structured event");
    expect(executionProcessActivities([activity], [], false, [])).toEqual([activity]);
  });
});

describe("message timestamps", () => {
  const terminalTurn = (overrides: Partial<ConversationTurnSummary> = {}) => turnSummary("ts-turn", 1, {
    execution: { kind: "terminal", outcome: "completed" },
    result: { kind: "available" },
    settled: true,
    brief_ids: ["brief-1"],
    ...overrides,
  });

  it("labels same-day messages with time only", () => {
    const today = new Date();
    const created = new Date(today.getFullYear(), today.getMonth(), today.getDate(), 9, 5);
    const html = renderTimeline([terminalTurn()], { brief: { ...brief, created_at: created.toISOString() } });
    expect(html).toContain(`>${created.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })}<`);
  });

  it("carries the date for cross-day brief messages", () => {
    const created = new Date("2020-01-02T03:04:00Z");
    const html = renderTimeline([terminalTurn()], { brief: { ...brief, created_at: "2020-01-02T03:04:00Z" } });
    expect(html).toContain(`>${created.toLocaleString([], { year: "numeric", month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit" })}<`);
  });

  it("shows the date on turn input timestamps from another day", () => {
    const html = renderTimeline([turnSummary("sys", 1, {
      presentation_class: "system",
      inputs: [{ message_id: "sys-input", preview: "recheck" }],
      started_at: "2020-01-02T03:04:00Z",
      execution: { kind: "terminal", outcome: "completed" }, result: { kind: "available" },
      settled: true, brief_ids: ["brief-1"],
    })]);
    const created = new Date("2020-01-02T03:04:00Z");
    expect(html).toContain(`>${created.toLocaleString([], { year: "numeric", month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit" })}<`);
  });
});


describe("task result presentation", () => {
  const input = {
    message_id: "result-message", preview: "raw body", presentation_class: "task" as const,
    task_result: {
      task_id: "task-secret-id", status: "completed" as const, summary: "Run verification",
      preview: "bounded runtime output", response_message_id: null
    }
  };
  it("hides completed task receipts that never triggered a model turn", () => {
    const html = renderTimeline([turnSummary("result-only", 1, {
      inputs: [input], presentation_class: "task",
      execution: { kind: "terminal", outcome: "completed" }, settled: true,
      result: { kind: "none", reason: { kind: "reducer_only", reason: "task_result_without_model_reentry" } },
    })]);
    expect(html).not.toContain('data-turn-id="result-only"');
    expect(html).not.toContain("Run verification");
    expect(html).not.toContain("bounded runtime output");
    expect(html).not.toContain("task-secret-id");
    const explicit = renderTimeline([turnSummary("explicit-model", 1, {
      presentation_class: "task",
      inputs: [{ ...input, task_result: { ...input.task_result, runtime_only: false } }],
      execution: { kind: "terminal", outcome: "completed" }, settled: true,
      result: { kind: "none", reason: { kind: "reducer_only", reason: "task_result_without_model_reentry" } },
    })]);
    expect(explicit).toContain('data-turn-id="explicit-model"');
  });
  it("keeps a collapsed receipt turn for explicit provenance without leaking task bodies", () => {
    const html = renderTimeline([turnSummary("collapsed-receipt", 1, {
      inputs: [{
        ...input,
        task_result: { ...input.task_result, runtime_only: false }
      }], presentation_class: "task",
      execution: { kind: "terminal", outcome: "completed" }, settled: true,
      result: { kind: "none", reason: { kind: "reducer_only", reason: "task_result_without_model_reentry" } },
    })]);
    expect(html).toContain("Execution details");
    expect(html).not.toContain("Run verification");
    expect(html).not.toContain("bounded runtime output");
    expect(html).not.toContain("task-secret-id");
    expect(html).not.toContain("conversation-turn-notice");
    expect(html).toContain('aria-expanded="false"');
    expect(html).toContain('conversation-turn is-completed is-compact');
    expect(html).not.toContain('class="conversation-task-result-row');
  });
  it("uses labelled icons without visible source or disclosure text", () => {
    const html = renderTimeline([turnSummary("icon-header", 1, {
      inputs: [{
        ...input,
        task_result: { ...input.task_result, runtime_only: false }
      }], presentation_class: "task",
      execution: { kind: "terminal", outcome: "completed" }, settled: true,
      result: { kind: "none", reason: { kind: "reducer_only", reason: "done" } },
    })]);
    const header = html.match(/<header class="conversation-turn-header">([\s\S]*?)<\/header>/)![1];
    expect(header.replace(/<[^>]*>/g, "")).toBe("#1");
    expect(header).toContain('role="img" aria-label="Task result"');
    expect(header).toContain('aria-label="Execution details"');
  });
  it("never compacts visible replies, prompts, steering, notices or active executions", () => {
    const base = turnSummary("not-empty", 1, {
      inputs: [{
        ...input,
        task_result: { ...input.task_result, runtime_only: false }
      }], presentation_class: "task",
      execution: { kind: "terminal", outcome: "completed" }, settled: true,
      result: { kind: "none", reason: { kind: "reducer_only", reason: "done" } },
    });
    const cases: Partial<ConversationTurnSummary>[] = [
      { brief_ids: ["brief-1"], result: { kind: "available" } },
      { presentation_class: "operator", inputs: [{ message_id: "prompt", preview: "User prompt", presentation_class: "operator" }] },
      { inputs: [...base.inputs, { message_id: "steering", preview: "Steering", interjected: true }] },
      { execution: { kind: "terminal", outcome: "provider_failed_needs_recovery" } },
      { execution: { kind: "active" }, result: { kind: "pending" } },
      { result: { kind: "unavailable", reason: "retention_gap", retryable: false } },
    ];
    for (const overrides of cases) {
      const html = renderTimeline([{ ...base, ...overrides }]);
      expect(html).toContain('data-turn-id="not-empty"');
      expect(html).not.toContain(" is-compact");
    }
  });
  it("compacts completed background turns whose only interjections are task receipts", () => {
    const html = renderTimeline([turnSummary("task-interjected", 1, {
      presentation_class: "task",
      inputs: [
        { ...input, task_result: { ...input.task_result, runtime_only: false } },
        { ...input, message_id: "mid-turn-task", interjected: true },
      ],
      execution: { kind: "terminal", outcome: "completed" },
      result: { kind: "none", reason: { kind: "reducer_only", reason: "done" } },
      settled: true,
    })]);
    expect(html).toContain("conversation-turn is-completed is-compact");
    expect(html).not.toContain('<div class="conversation-detail">');
    expect(html).not.toContain("Execution details</div>");
  });
  it("shows the model response once and folds its task source into the process", () => {
    const html = renderTimeline([turnSummary("response", 1, {
      inputs: [input], presentation_class: "task",
      execution: { kind: "terminal", outcome: "completed" }, brief_ids: ["brief-1"],
      result: { kind: "available" }, settled: true,
    })]);
    expect(html).toContain("Execution details");
    expect(html).not.toContain("1 task result received");
    expect(html).not.toContain("bounded runtime output");
    expect(html.match(/这是结果内容 markdown/g)).toHaveLength(1);
  });
  it("uses durable runtime provenance to hide legacy briefs and preserves explicit model replies", () => {
    const legacyBrief = { ...brief, text: "Legacy synthetic runtime result", related_message_id: input.message_id, related_task_id: input.task_result.task_id };
    const runtimeTurn = turnSummary("legacy-runtime", 1, {
      inputs: [{
        ...input,
        task_result: { ...input.task_result, runtime_only: true }
      }], presentation_class: "task",
      execution: { kind: "terminal", outcome: "completed" }, brief_ids: ["brief-1"],
      result: { kind: "available" }, settled: true
    });
    const html = renderTimeline([runtimeTurn], { brief: legacyBrief });
    expect(html).not.toContain("bounded runtime output");
    expect(html).not.toContain("Legacy synthetic runtime result");
    expect(html).not.toContain("conversation-response");
    const modelTurn = {
      ...runtimeTurn, inputs: [{
        ...input,
        task_result: { ...input.task_result, runtime_only: false }
      }]
    };
    const modelHtml = renderTimeline([modelTurn], { brief: legacyBrief });
    expect(modelHtml).toContain("Legacy synthetic runtime result");
    expect(modelHtml).not.toContain("bounded runtime output");
  });
  it("shows all terminal states and hides the reference signal body", () => {
    for (const status of ["failed", "cancelled", "interrupted"] as const) {
      const html = renderTimeline([turnSummary(status, 1, {
        inputs: [{ ...input, task_result: { ...input.task_result, status } }],
        presentation_class: "task",
        execution: { kind: "terminal", outcome: "completed" }, settled: true,
        result: { kind: "none", reason: { kind: "reducer_only", reason: "task_result_without_model_reentry" } },
      })]);
      expect(html).toContain(`data-turn-id="${status}"`);
      expect(html).not.toContain("conversation-task-summary");
      expect(html).not.toContain("bounded runtime output");
    }
    const html = renderTimeline([turnSummary("reference", 1, {
      inputs: [{
        ...input, task_result: {
          ...input.task_result, response_message_id: "reply-message", preview: "internal reference text"
        }
      }],
      presentation_class: "task",
      execution: { kind: "terminal", outcome: "completed" }, settled: true,
      result: { kind: "none", reason: { kind: "reducer_only", reason: "task_result_without_model_reentry" } },
    })]);
    expect(html).toContain('data-turn-id="reference"');
    expect(html).not.toContain("1 task result received");
    expect(html).not.toContain("internal reference text");
  });
});


describe("shared task result input fixtures", () => {
  it("renders bounded detail and links original replies without copying their signal preview", () => {
    for (const raw of taskResultInputs) {
      const input = decodeTurnInputSummary(raw);
      const html = renderToStaticMarkup(<TaskResultRow input={input} />);
      expect(html).toContain(input.task_result!.summary ?? "Completed");
      if (input.task_result!.response_message_id) {
        expect(html).toContain("View original reply");
        expect(html).not.toContain(input.task_result!.preview);
      } else {
        expect(html).toContain(input.task_result!.preview.split("\n")[0]);
      }
    }
  });
});


it("keeps a command failure cause visible without repeating its output path", () => {
  expect(taskResultFailureReason("command task failed: Build\noutput_path: /host/output\nexit_status: 7\noutput_summary:\nstderr:\nMissing manifest")).toBe("Missing manifest");
  expect(taskResultFailureReason("command task failed: Build\noutput_path: /host/output\nexit_status: 7")).toBe("exit_status: 7");
});

it("shows command output with its line breaks and keeps the host path in source details", () => {
  expect(taskResultPreview("command task completed: Check\noutput_path: /host/output\nexit_status: 0\noutput_summary:\nfirst\nsecond")).toBe("first\nsecond");
});

describe("turn content deletion entry", () => {
  const settledTurn = turnSummary("turn-1", 1, {
    execution: { kind: "terminal", outcome: "completed" },
    settled: true,
    result: { kind: "none", reason: { kind: "aborted" } },
  });
  const noop = () => Promise.resolve(null as never);

  it("renders the delete entry on settled terminal turns when deletion actions are wired", () => {
    const html = renderTimeline([settledTurn], {
      onPreviewTurnDeletion: noop,
      onDeleteTurnContent: noop,
    });
    expect(html).toContain("conversation-turn-delete");
    expect(html).toContain('aria-label="Delete turn content"');
  });

  it("hides the delete entry when deletion actions are not wired", () => {
    const html = renderTimeline([settledTurn]);
    expect(html).not.toContain("conversation-turn-delete");
  });

  it("hides the delete entry on turns whose execution is still running", () => {
    const html = renderTimeline([turnSummary("active-turn", 1)], {
      onPreviewTurnDeletion: noop,
      onDeleteTurnContent: noop,
    });
    expect(html).not.toContain("conversation-turn-delete");
  });

  // settled is the result-settlement bit, not a deletion gate: terminal turns
  // with an unsettled but readable result brief still offer the entry, and the
  // server-side DELETE transaction rejects turn-active/revision conflicts.
  it("renders the delete entry on terminal turns with an unsettled result brief", () => {
    const html = renderTimeline([turnSummary("unsettled-turn", 1, {
      execution: { kind: "terminal", outcome: "completed" },
      settled: false,
      result: { kind: "available" },
      brief_ids: ["brief-1"],
    })], { onPreviewTurnDeletion: noop, onDeleteTurnContent: noop });
    expect(html).toContain("conversation-turn-delete");
    expect(html).toContain('aria-label="Delete turn content"');
  });

  it("renders only placeholder without delete entry or waiting execution notices on unsettled deleted turns", () => {
    const html = renderTimeline([turnSummary("deleted-turn", 1, {
      content_deleted: true,
      execution: { kind: "terminal", outcome: "completed" },
      started_at: "2026-09-29T00:00:00Z",
      settled: false,
      result: { kind: "deleted" },
      brief_ids: [],
    })], { onPreviewTurnDeletion: noop, onDeleteTurnContent: noop });
    expect(html).toContain("#1");
    expect(html).toContain('dateTime="2026-09-29T00:00:00Z"');
    expect(html).toContain("conversation content was deleted.");
    expect(html).not.toContain("conversation-turn-delete");
    expect(html).not.toContain("Waiting for result");
    expect(html).not.toContain("waiting for the result");
    expect(html).not.toContain("conversation-turn-header-status");
    expect(html).not.toContain('role="status"');
  });

  it.each([
    "aborted",
    "interrupted",
    "deferred_to_fallback",
    "provider_failed_needs_recovery",
    "baseline_over_budget",
  ] as const)("suppresses execution notices and header status on deleted %s turns", (outcome) => {
    const html = renderTimeline([turnSummary("deleted-terminal", 2, {
      content_deleted: true,
      execution: { kind: "terminal", outcome },
      started_at: "2026-09-29T00:00:00Z",
      settled: false,
      result: { kind: "deleted" },
      brief_ids: [],
    })], { onPreviewTurnDeletion: noop, onDeleteTurnContent: noop });
    expect(html).toContain("#2");
    expect(html).toContain("conversation content was deleted.");
    expect(html).not.toContain("conversation-turn-delete");
    expect(html).not.toContain("conversation-turn-header-status");
    expect(html).not.toContain('role="status"');
    expect(html).not.toContain("conversation-turn-notice is-error");
  });

  it("keeps waitingResult notice on non-deleted unsettled pending turns", () => {
    const html = renderTimeline([turnSummary("pending-turn", 3, {
      execution: { kind: "terminal", outcome: "completed" },
      settled: false,
      result: { kind: "pending" },
      brief_ids: [],
    })]);
    expect(html).toContain("Waiting for result");
    expect(html).toContain("Execution ended, waiting for the result");
    expect(html).toContain("conversation-turn-header-status");
  });
});
