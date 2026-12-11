import http from "node:http";
import type { ConversationSummaryResponse } from "@holon/conversation-sdk";

import { expect, test } from "./daemon-fixture";

const FIRST_PROMPT = "first turn that must be stopped";
const SECOND_PROMPT = "second turn after the turn-scoped abort";
const INTERJECTION_PROMPT = "follow-up inside the second turn";
const BOOTSTRAP_REPLY = "Initialization complete.";

type ProviderInput = string | Array<{
  role?: string;
  content?: string | Array<{ type: string; text?: string }>;
}>;

function userInputTexts(input: ProviderInput = "") {
  return typeof input === "string" ? [input] : input
    .filter((item) => item.role === "user")
    .flatMap(({ content }) => typeof content === "string" ? [content] :
      (content ?? []).flatMap((part) => part.type === "input_text" && part.text ? [part.text] : []));
}

function currentOperatorPrompt(texts: string[]) {
  // The request can carry the first prompt again as history in the second run.
  const currentLines = texts.flatMap((text) => {
    const lines = text.split("\n");
    const start = lines.indexOf("## current_input");
    if (start === -1) return [];
    const end = lines.findIndex((line, index) => index > start && line.startsWith("## "));
    return lines.slice(start + 1, end === -1 ? lines.length : end).map((line) => line.trim());
  });
  return [FIRST_PROMPT, SECOND_PROMPT].find((prompt) => currentLines.includes(prompt));
}

async function startHangingProvider() {
  const heldPrompts = new Set<string>();
  const heldInterjections = new Set<string>();
  let releaseSecondPrompt: (() => void) | undefined;
  let sequence = 0;
  const completion = (text: string) => {
    const id = ++sequence;
    return {
      id: `resp_abort_fixture_${id}`,
      status: "completed",
      output: [{
        type: "message",
        id: `msg_abort_fixture_${id}`,
        status: "completed",
        role: "assistant",
        content: [{ type: "output_text", text }],
      }],
      usage: { input_tokens: 1, output_tokens: 1 },
    };
  };
  const server = http.createServer(async (req, res) => {
    try {
      let raw = "";
      for await (const chunk of req) raw += chunk.toString();
      const { input, stream } = JSON.parse(raw || "{}") as { input?: ProviderInput; stream?: boolean };
      if (req.method === "POST" && req.url === "/v1/responses") {
        const texts = userInputTexts(input);
        // A follow-up is a separate user input, not a new ## current_input.
        const interjection = texts.find((text) =>
          text.startsWith("[Operator message received while this turn was in progress]\n") &&
          text.trimEnd().endsWith(`\n\n${INTERJECTION_PROMPT}`));
        const interjectionId = interjection?.match(/^message_id=(\S+)$/m)?.[1];
        const prompt = currentOperatorPrompt(texts);
        if (prompt || interjectionId) {
          res.writeHead(200, { "Content-Type": stream ? "text/event-stream" : "application/json" });
          res.flushHeaders();
          if (interjectionId) {
            heldInterjections.add(interjectionId);
          } else if (prompt) {
            heldPrompts.add(prompt);
            if (prompt === SECOND_PROMPT) {
              releaseSecondPrompt = () => {
                const response = completion("Ready for follow-up.");
                if (stream) {
                  const event = { type: "response.completed", response };
                  res.end(`event: response.completed\ndata: ${JSON.stringify(event)}\n\n`);
                } else {
                  res.end(JSON.stringify(response));
                }
              };
            }
          }
          return;
        }
      }
      // Finish the default initialization turn and the capability probe.
      res.writeHead(200, { "Content-Type": "application/json" });
      res.end(JSON.stringify(completion(BOOTSTRAP_REPLY)));
    } catch (error) {
      res.writeHead(500, { "Content-Type": "application/json" });
      res.end(JSON.stringify({ error: { message: String(error) } }));
    }
  });
  await new Promise<void>((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", resolve);
  });
  const address = server.address();
  if (!address || typeof address === "string") throw new Error("provider port unavailable");
  return {
    baseUrl: `http://127.0.0.1:${address.port}/v1`,
    heldPrompts,
    heldInterjections,
    finishSecondPromptRound() {
      if (!releaseSecondPrompt) throw new Error("second prompt's provider round is not held");
      releaseSecondPrompt();
      releaseSecondPrompt = undefined;
    },
    async stop() {
      // The daemon keeps hung provider sockets pooled; close() alone would
      // wait for them forever, so drop the connections explicitly.
      server.closeAllConnections?.();
      await new Promise<void>((resolve) => server.close(() => resolve()));
    },
  };
}

interface AgentRuntimeState {
  agent: {
    agent: {
      status: string;
      current_run_id: string | null;
      pending: number;
    };
  };
}

interface AgentEventPage {
  events?: Array<{
    type?: string;
    payload?: {
      run_id?: string;
      turn_id?: string;
      message_id?: string;
      kind?: string;
      last_assistant_message?: string;
      boundary?: string;
    };
  }>;
}

interface DaemonApi {
  api(pathname: string, init?: RequestInit): Promise<Response>;
}

async function agentState(daemon: DaemonApi, agentId: string): Promise<AgentRuntimeState> {
  return await daemon.api(`/agents/${agentId}/state`).then((response) => response.json() as Promise<AgentRuntimeState>);
}

test("turn-scoped abort settles the current run and keeps the agent schedulable against a real daemon", async ({
  daemonFactory,
  page,
}) => {
  test.setTimeout(60000);
  const provider = await startHangingProvider();
  try {
    const daemon = await daemonFactory({
      webDist: "dist",
      env: {
        HOLON_OPENAI_BASE_URL: provider.baseUrl,
        OPENAI_API_KEY: "e2e-provider-key",
      },
    });
    const agentId = daemon.agentId;
    const conversation = () => daemon.api(`/agents/${agentId}/conversation`)
      .then((response) => response.json() as Promise<ConversationSummaryResponse>);
    const events = async () => {
      const response = await daemon.api(`/agents/${agentId}/events?limit=100&order=desc`);
      expect(response.status).toBe(200);
      return ((await response.json()) as AgentEventPage).events ?? [];
    };
    const waitForIdle = async () => {
      await expect.poll(async () => (await agentState(daemon, agentId)).agent.agent, {
        timeout: 20_000,
        message: "agent must have no active run or queued input before starting a fresh turn",
      }).toMatchObject({ current_run_id: null, pending: 0 });
    };
    const submitPrompt = async (text: string) => {
      const response = await daemon.api(`/control/agents/${agentId}/prompt`, {
        method: "POST",
        body: JSON.stringify({ text }),
      });
      expect(response.status).toBe(200);
      const { message_id: messageId } = await response.json() as { message_id: string };
      expect(messageId).toBeTruthy();
      return messageId;
    };
    const startPrompt = async (text: string) => {
      await waitForIdle();
      const messageId = await submitPrompt(text);
      const started = async () => (await events()).find((event) =>
        event.type === "turn_started" && event.payload?.message_id === messageId)?.payload;
      await expect.poll(started, { timeout: 20_000 }).toEqual(expect.objectContaining({
        run_id: expect.any(String),
        turn_id: expect.any(String),
      }));
      const { run_id: runId, turn_id: turnId } = (await started())!;
      await expect.poll(() => provider.heldPrompts.has(text), { timeout: 20_000 }).toBe(true);
      expect((await agentState(daemon, agentId)).agent.agent.current_run_id).toBe(runId);
      return { messageId, runId, turnId };
    };

    // Agent creation is ready before its default initialization turn finishes.
    // An idle snapshot alone can precede that background turn.
    await expect.poll(events, { timeout: 20_000, message: "initialization turn has finished" })
      .toEqual(expect.arrayContaining([expect.objectContaining({
        type: "turn_terminal",
        payload: expect.objectContaining({ kind: "completed", last_assistant_message: BOOTSTRAP_REPLY }),
      })]));
    const first = await startPrompt(FIRST_PROMPT);
    const activeTurn = async () => (await conversation()).active_turns.find((turn) => turn.turn_id === first.turnId);
    await expect.poll(activeTurn).toBeDefined();
    const active = (await activeTurn())!;
    expect(active.inputs).toEqual(expect.arrayContaining([expect.objectContaining({ message_id: first.messageId })]));
    expect(Number.isFinite(Date.parse(active.started_at!))).toBe(true);
    expect(active.completed_at).toBeNull();
    expect(active.duration_ms).toBeNull();
    await page.addInitScript((token) => {
      sessionStorage.setItem("holon.webGui.activeRuntimeConnection.v1", JSON.stringify({ mode: "local", token }));
    }, daemon.token);
    await page.goto(`${daemon.baseUrl}/agents/${agentId}/conversation`);
    const clock = page.locator(`[data-turn-id="${active.turn_id}"] .conversation-turn-elapsed`);
    await expect(clock).toBeVisible();
    const firstDuration = await clock.getAttribute("datetime");
    await expect.poll(() => clock.getAttribute("datetime")).not.toBe(firstDuration);
    await page.reload();
    await expect(clock).toBeVisible();
    expect((await activeTurn())?.started_at).toBe(active.started_at);

    // The turn-scoped abort carries the run id and settles quickly.
    const abort = await daemon.api(`/control/agents/${agentId}/current-run/abort`, {
      method: "POST",
      body: JSON.stringify({
        run_id: first.runId,
        mode: "idle_after_abort",
        authority_class: "operator_instruction",
      }),
    });
    expect(abort.status).toBe(200);
    await expect.poll(events, { timeout: 20_000 }).toEqual(expect.arrayContaining([
      expect.objectContaining({
        type: "message_processing_aborted",
        payload: expect.objectContaining({ message_id: first.messageId, run_id: first.runId }),
      }),
      expect.objectContaining({
        type: "turn_terminal_aborted",
        payload: expect.objectContaining({ turn_id: first.turnId, run_id: first.runId }),
      }),
    ]));
    await expect.poll(async () => (await agentState(daemon, agentId)).agent.agent.current_run_id, { timeout: 20_000 }).toBeNull();
    expect((await agentState(daemon, agentId)).agent.agent.status).not.toBe("stopped");

    const finished = (await conversation()).turns.find((turn) => turn.turn_id === active.turn_id)!;
    expect(finished.started_at).toBe(active.started_at);
    expect(Number.isFinite(Date.parse(finished.completed_at!))).toBe(true);
    expect(finished.duration_ms).toBeGreaterThan(0);
    const finalDuration = `PT${Math.floor(finished.duration_ms! / 1000)}S`;
    await expect(clock).toHaveAttribute("datetime", finalDuration);
    await expect(page.locator(`[data-turn-id="${active.turn_id}"] .conversation-turn-header-status`)).toContainText("Stopped");
    await page.reload();
    await expect(clock).toHaveAttribute("datetime", finalDuration);

    // The abort is turn-scoped, not a lifecycle stop: the very next prompt is
    // admitted without a start and begins a fresh provider turn.
    const second = await startPrompt(SECOND_PROMPT);
    expect(second.runId).not.toBe(first.runId);
    expect(second.turnId).not.toBe(first.turnId);

    // A stale run id conflicts instead of silently aborting the new run.
    const staleAbort = await daemon.api(`/control/agents/${agentId}/current-run/abort`, {
      method: "POST",
      body: JSON.stringify({
        run_id: first.runId,
        mode: "idle_after_abort",
        authority_class: "operator_instruction",
      }),
    });
    expect(staleAbort.status).toBe(409);
    expect((await agentState(daemon, agentId)).agent.agent.current_run_id).toBe(second.runId);

    // Queue a follow-up while the second run is in a provider request, then
    // release that round so the runtime can admit it into the same turn.
    const followUpId = await submitPrompt(INTERJECTION_PROMPT);
    await expect.poll(events, { timeout: 20_000 }).toEqual(expect.arrayContaining([
      expect.objectContaining({
        type: "message_enqueued",
        payload: expect.objectContaining({ message_id: followUpId }),
      }),
    ]));
    provider.finishSecondPromptRound();
    await expect.poll(events, { timeout: 20_000 }).toEqual(expect.arrayContaining([
      expect.objectContaining({
        type: "operator_interjection_admitted",
        payload: expect.objectContaining({
          message_id: followUpId,
          turn_id: second.turnId,
          boundary: "after_provider_round",
        }),
      }),
    ]));
    await expect.poll(() => provider.heldInterjections.has(followUpId), { timeout: 20_000 }).toBe(true);
    await expect.poll(async () => (await conversation()).active_turns
      .find((turn) => turn.turn_id === second.turnId)?.inputs)
      .toEqual(expect.arrayContaining([
        expect.objectContaining({ message_id: second.messageId }),
        expect.objectContaining({ message_id: followUpId }),
      ]));
    expect((await agentState(daemon, agentId)).agent.agent.current_run_id).toBe(second.runId);

    // Clean up the second run so the daemon can settle before teardown.
    const cleanup = await daemon.api(`/control/agents/${agentId}/current-run/abort`, {
      method: "POST",
      body: JSON.stringify({
        run_id: second.runId,
        mode: "idle_after_abort",
        authority_class: "operator_instruction",
      }),
    });
    expect(cleanup.status).toBe(200);
    await expect.poll(async () => (await agentState(daemon, agentId)).agent.agent.current_run_id, { timeout: 20_000 }).toBeNull();
  } finally {
    await provider.stop();
  }
});
