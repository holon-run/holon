import { spawn, type ChildProcessWithoutNullStreams } from "node:child_process";
import { randomBytes } from "node:crypto";
import { createWriteStream, type WriteStream } from "node:fs";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import http from "node:http";
import net from "node:net";
import os from "node:os";
import path from "node:path";

import { expect, type Page, test as base } from "@playwright/test";

const DEFAULT_AGENT_ID = "default";
const START_TIMEOUT_MS = 30_000;
const STOP_TIMEOUT_MS = 10_000;

interface DaemonController {
  readonly agentId: string;
  /** Isolated fixture home, for deterministic on-disk file/registry setup. */
  readonly home: string;
  readonly baseUrl: string;
  readonly token: string;
  api(pathname: string, init?: RequestInit): Promise<Response>;
  enqueue(text: string): Promise<string>;
  restart(): Promise<void>;
  stop(): Promise<void>;
  start(): Promise<void>;
}

interface DaemonOptions {
  webDist: string;
  /** Start without a model, provider credentials, or inherited runtime config. */
  emptyConfig?: boolean;
  /** Skip the normal default-agent bootstrap for empty-runtime onboarding tests. */
  createInitialAgent?: boolean;
  /** Extra environment variables for the daemon process (e.g. provider overrides). */
  env?: Record<string, string>;
}

interface AgentCreateApi {
  api(pathname: string, init?: RequestInit): Promise<Response>;
}

interface AgentBootstrapStepView {
  status: "pending" | "succeeded" | "failed";
}

interface AgentDetailView {
  identity: { agent_id: string; incarnation: number; status: string };
  bootstrap?: {
    status: string;
    template: AgentBootstrapStepView;
    runtime: AgentBootstrapStepView;
    workspace: AgentBootstrapStepView;
    model: AgentBootstrapStepView;
    initial_message: AgentBootstrapStepView;
  };
}

export interface AgentCreateResult {
  identity: { agent_id: string; incarnation: number; status: string };
  receipt: {
    receipt_id: string;
    agent_id: string;
    stage: string;
    lifecycle: string;
    created: boolean;
    job_id?: string;
    bootstrap: AgentDetailView["bootstrap"];
  };
}

function pendingBootstrapSteps(bootstrap: AgentCreateResult["receipt"]["bootstrap"]): string[] {
  if (!bootstrap) return [];
  return (["template", "runtime", "workspace", "model", "initial_message"] as const)
    .filter((step) => bootstrap[step].status === "pending");
}

/**
 * Create a named agent and return only once *that* created instance is usable.
 *
 * Creation answers `200` when the agent is already bootstrapped and `202`
 * when the receipt's bootstrap still runs in the background. A `202` is
 * resolved against the receipt's own identity (`agent_id` + `incarnation`),
 * never against an arbitrary later 2xx for the same agent id; other statuses
 * fail with the response body instead of being treated as success.
 */
export async function createAgentReady(
  daemon: AgentCreateApi,
  agentId: string,
  body: Record<string, unknown> = { template: null },
): Promise<AgentCreateResult> {
  const response = await daemon.api(`/control/agents/${agentId}/create`, {
    method: "POST",
    body: JSON.stringify(body),
  });
  const text = await response.text();
  if (response.status !== 200 && response.status !== 202) {
    throw new Error(`agent '${agentId}' creation failed with ${response.status}: ${text}`);
  }
  const created = JSON.parse(text) as AgentCreateResult;
  expect(created.receipt.agent_id, text).toBe(agentId);
  expect(created.identity.agent_id, text).toBe(agentId);
  expect(created.identity.incarnation, text).toBeGreaterThan(0);
  if (response.status === 200) {
    expect(created.receipt.stage, text).toBe("bootstrapped");
    expect(created.identity.status, text).toBe("active");
    expect(created.receipt.bootstrap?.status, text).toBe("ready");
    expect(pendingBootstrapSteps(created.receipt.bootstrap), text).toEqual([]);
    return created;
  }

  expect(created.receipt.stage, text).toBe("provisioning");
  const { incarnation } = created.identity;
  await expect.poll(async () => {
    const detail = await daemon.api(`/control/agents/${agentId}/detail`);
    if (!detail.ok) return `detail ${detail.status}`;
    const current = await detail.json() as AgentDetailView;
    const state = `${current.identity.agent_id}@${current.identity.incarnation}:${current.identity.status}`;
    if (current.identity.agent_id !== agentId || current.identity.incarnation !== incarnation) {
      return state;
    }
    return `${state}:${current.bootstrap?.status}:${pendingBootstrapSteps(current.bootstrap).join(",") || "settled"}`;
  }, {
    timeout: 60_000,
    message: `agent '${agentId}' incarnation ${incarnation} did not settle after a 202 receipt`,
  }).toBe(`${agentId}@${incarnation}:active:ready:settled`);
  return created;
}

export interface PromptSendBody {
  text?: string;
  expected_incarnation?: number | null;
}

/**
 * Record operator-input attempts for one agent and answer them with a
 * retryable failure. The app, not this probe, decides when to send: a cached
 * preview may render an enabled composer, and a failed send must keep the
 * draft without resending it on its own.
 */
export async function captureFailedPromptSends(
  page: Page,
  agentId = DEFAULT_AGENT_ID,
): Promise<PromptSendBody[]> {
  const sends: PromptSendBody[] = [];
  await page.route(new RegExp(`/api/control/agents/${agentId}/prompt(?:\\?|$)`), async (route) => {
    sends.push(JSON.parse(route.request().postData() ?? "{}") as PromptSendBody);
    await route.fulfill({
      status: 503,
      contentType: "application/json",
      body: JSON.stringify({ error: "operator input is not available in this preview" }),
    });
  });
  return sends;
}

type Fixtures = {
  artifacts: void;
  daemonFactory: (options: DaemonOptions) => Promise<DaemonController>;
};

async function reservePort(): Promise<number> {
  return await new Promise((resolve, reject) => {
    const server = net.createServer();
    server.unref();
    server.on("error", reject);
    server.listen(0, "127.0.0.1", () => {
      const address = server.address();
      if (!address || typeof address === "string") {
        server.close();
        reject(new Error("failed to allocate a daemon port"));
        return;
      }
      server.close((error) => error ? reject(error) : resolve(address.port));
    });
  });
}

/**
 * The daemon fails fast at startup unless the configured model chain has a
 * usable provider, and CI runners hold no provider credentials. Every daemon
 * normally gets a local stub provider that rejects requests quickly, so
 * startup succeeds and turns settle as deterministic provider errors without
 * external network calls. Specs that need real provider behavior override
 * OPENAI_API_KEY / HOLON_OPENAI_BASE_URL through `options.env`. First-run specs
 * opt into emptyConfig instead and configure credentials through the real UI.
 */
async function startStubProvider(): Promise<{ baseUrl: string; stop: () => Promise<void> }> {
  const port = await reservePort();
  const server = http.createServer((_request, response) => {
    response.writeHead(500, { "Content-Type": "application/json" });
    response.end(JSON.stringify({ error: { message: "e2e stub provider rejection" } }));
  });
  await new Promise<void>((resolve, reject) => {
    server.once("error", reject);
    server.listen(port, "127.0.0.1", resolve);
  });
  return {
    baseUrl: `http://127.0.0.1:${port}/v1`,
    async stop() {
      server.closeAllConnections?.();
      await new Promise<void>((resolve) => server.close(() => resolve()));
    },
  };
}

function waitForExit(child: ChildProcessWithoutNullStreams, timeoutMs: number): Promise<void> {
  if (child.exitCode !== null || child.signalCode !== null) return Promise.resolve();
  return new Promise((resolve, reject) => {
    const timeout = setTimeout(() => {
      cleanup();
      reject(new Error(`daemon did not exit within ${timeoutMs}ms`));
    }, timeoutMs);
    const cleanup = () => {
      clearTimeout(timeout);
      child.off("exit", onExit);
    };
    const onExit = () => {
      cleanup();
      resolve();
    };
    child.once("exit", onExit);
  });
}

async function waitForReady(
  baseUrl: string,
  token: string,
  child: ChildProcessWithoutNullStreams,
): Promise<void> {
  const deadline = Date.now() + START_TIMEOUT_MS;
  let lastError: unknown;
  while (Date.now() < deadline) {
    if (child.exitCode !== null) {
      throw new Error(`daemon exited before readiness with code ${child.exitCode}`);
    }
    try {
      const response = await fetch(`${baseUrl}/api/handshake`, {
        headers: { Authorization: `Bearer ${token}` },
        signal: AbortSignal.timeout(1_000),
      });
      if (response.ok) return;
      lastError = new Error(`handshake returned ${response.status}`);
    } catch (error) {
      lastError = error;
    }
    await new Promise((resolve) => setTimeout(resolve, 50));
  }
  throw new Error(`daemon readiness timed out: ${String(lastError)}`);
}

async function createDaemon(
  options: DaemonOptions,
  workerIndex: number,
): Promise<{ controller: DaemonController; cleanup: () => Promise<void> }> {
  const root = await mkdtemp(path.join(os.tmpdir(), "holon-web-e2e-"));
  const home = path.join(root, "home");
  const userHome = path.join(root, "user-home");
  const tokenFile = path.join(root, "control-token");
  const controlToken = randomBytes(24).toString("hex");
  const artifactDir = path.resolve("test-results", "real-daemon", `worker-${workerIndex}`);
  const stdoutPath = path.join(artifactDir, "daemon.stdout.log");
  const stderrPath = path.join(artifactDir, "daemon.stderr.log");
  const stubProvider = await startStubProvider();
  const port = await reservePort();
  const baseUrl = `http://127.0.0.1:${port}`;
  const binary = path.resolve(
    process.env.HOLON_E2E_DAEMON_BIN ?? "../../target/debug/holon",
  );
  // The test runner itself may be launched inside an agent process. Do not let
  // that process identity become the daemon's default public Agent.
  const { HOLON_AGENT_ID: _inheritedAgentId, ...inheritedEnv } = process.env;
  if (options.emptyConfig) {
    // Keep only process-launch essentials: neither parent-agent provenance nor
    // provider credentials, alternate config roots, or proxy settings may leak.
    for (const key of Object.keys(inheritedEnv)) {
      if (!["PATH", "LANG", "LC_ALL", "TZ", "RUST_BACKTRACE", "RUST_LOG", "RUST_MIN_STACK", "SYSTEMROOT", "WINDIR"].includes(key)) {
        delete inheritedEnv[key];
      }
    }
  }
  let child: ChildProcessWithoutNullStreams | undefined;
  let agentCreated = false;
  let stderrStream: WriteStream | undefined;

  await mkdir(home, { recursive: true });
  await mkdir(userHome, { recursive: true });
  await mkdir(artifactDir, { recursive: true });
  await writeFile(tokenFile, `${controlToken}\n`, { mode: 0o600 });

  const start = async () => {
    if (child && child.exitCode === null && child.signalCode === null) {
      throw new Error("daemon is already running");
    }
    child = spawn(binary, [
      "serve",
      "--listen",
      `127.0.0.1:${port}`,
      "--token-file",
      tokenFile,
      "--web-dist",
      path.resolve(options.webDist),
    ], {
      env: {
        ...inheritedEnv,
        // Nested delegation futures need more stack in unoptimized debug builds.
        RUST_MIN_STACK: inheritedEnv.RUST_MIN_STACK ?? "33554432",
        ...(options.emptyConfig ? {
          HOLON_BOOTSTRAP: "true",
          HOME: userHome,
          USERPROFILE: userHome,
          XDG_CONFIG_HOME: path.join(userHome, ".config"),
          XDG_DATA_HOME: path.join(userHome, ".local", "share"),
          XDG_CACHE_HOME: path.join(userHome, ".cache"),
        } : {}),
        HOLON_HOME: home,
        HOLON_AGENT_ID: DEFAULT_AGENT_ID,
        ...(options.emptyConfig ? {} : {
          HOLON_MODEL: "openai/gpt-5.4",
          OPENAI_API_KEY: "e2e-provider-key",
        }),
        HOLON_OPENAI_BASE_URL: stubProvider.baseUrl,
        HOLON_DISABLE_PROVIDER_FALLBACK: "true",
        HOLON_CONTROL_AUTH_MODE: "required",
        HOLON_CALLBACK_BASE_URL: baseUrl,
        ...(options.env ?? {}),
      },
      stdio: ["ignore", "pipe", "pipe"],
    });
    child.stdout.pipe(createWriteStream(stdoutPath, { flags: "a" }));
    stderrStream = createWriteStream(stderrPath, { flags: "a" });
    child.stderr.pipe(stderrStream);
    await waitForReady(baseUrl, controlToken, child);
    if (!agentCreated && !options.emptyConfig && options.createInitialAgent !== false) {
      await createAgentReady({ api }, DEFAULT_AGENT_ID, {
        authority_class: "operator_instruction",
        template: null,
      });
      agentCreated = true;
    }
  };

  const stop = async () => {
    if (!child || child.exitCode !== null || child.signalCode !== null) return;
    const running = child;
    running.kill("SIGTERM");
    try {
      await waitForExit(running, STOP_TIMEOUT_MS);
    } catch {
      running.kill("SIGKILL");
      await waitForExit(running, STOP_TIMEOUT_MS);
    }
  };

  const api = async (pathname: string, init: RequestInit = {}) => {
    const headers = new Headers(init.headers);
    headers.set("Authorization", `Bearer ${controlToken}`);
    if (init.body && !headers.has("Content-Type")) {
      headers.set("Content-Type", "application/json");
    }
    return await fetch(`${baseUrl}/api${pathname}`, { ...init, headers });
  };

  const controller: DaemonController = {
    agentId: DEFAULT_AGENT_ID,
    home,
    baseUrl,
    token: controlToken,
    api,
    async enqueue(text: string) {
      const response = await api(`/agents/${DEFAULT_AGENT_ID}/enqueue`, {
        method: "POST",
        body: JSON.stringify({
          text,
          origin: { kind: "webhook", source: "web-e2e", event_type: "marker" },
        }),
      });
      if (!response.ok) {
        throw new Error(`enqueue failed with ${response.status}: ${await response.text()}`);
      }
      const body = await response.json() as { message_id: string };
      return body.message_id;
    },
    restart: async () => {
      await stop();
      await start();
    },
    start,
    stop,
  };

  try {
    await start();
  } catch (error) {
    await stop();
    if (stderrStream && !stderrStream.closed) {
      await new Promise<void>((resolve) => stderrStream!.close(() => resolve()));
    }
    let stderrTail = "";
    try {
      stderrTail = (await readFile(stderrPath, "utf8")).slice(-2000).trim();
    } catch {
      // Diagnostics only; keep the original error when the log is unavailable.
    }
    await stubProvider.stop();
    await rm(root, { recursive: true, force: true });
    throw stderrTail
      ? new Error(`${String(error)}\n--- daemon stderr (tail) ---\n${stderrTail}`)
      : error;
  }
  return {
    controller,
    cleanup: async () => {
      await stop();
      await stubProvider.stop();
      await rm(root, { recursive: true, force: true });
    },
  };
}

export const test = base.extend<Fixtures>({
  artifacts: [async ({ page }, use, testInfo) => {
    const consoleMessages: string[] = [];
    const requestFailures: string[] = [];
    const errorResponses: string[] = [];
    const pendingErrorReads: Promise<void>[] = [];
    page.on("console", (message) => {
      consoleMessages.push(`[${message.type()}] ${message.text()}`);
    });
    page.on("requestfailed", (request) => {
      requestFailures.push(
        `${request.method()} ${request.url()} ${request.failure()?.errorText ?? "unknown failure"}`,
      );
    });
    page.on("response", (response) => {
      if (response.status() >= 400) {
        const entry = `${response.status()} ${response.request().method()} ${response.url()}`;
        if (response.status() === 503) {
          const retryAfter = response.headers()["retry-after"] ?? null;
          pendingErrorReads.push(response.text().then((text) => {
            try {
              const body = JSON.parse(text) as {
                code?: unknown;
                retryable?: unknown;
                context?: { operation?: unknown; persistence_certainty?: unknown };
              };
              const fields = {
                code: typeof body?.code === "string" ? body.code : null,
                retryable: typeof body?.retryable === "boolean" ? body.retryable : null,
                retry_after: retryAfter,
                operation: typeof body?.context?.operation === "string" ? body.context.operation : null,
                persistence_certainty: typeof body?.context?.persistence_certainty === "string"
                  ? body.context.persistence_certainty : null,
              };
              errorResponses.push(`${entry} ${JSON.stringify(fields)}`);
            } catch {
              errorResponses.push(`${entry} {"retry_after":${JSON.stringify(retryAfter)},"parse_error":true}`);
            }
          }).catch(() => {
            errorResponses.push(`${entry} {"retry_after":${JSON.stringify(retryAfter)},"body_unavailable":true}`);
          }));
        } else {
          errorResponses.push(entry);
        }
      }
    });

    await use();

    if (testInfo.status === testInfo.expectedStatus) return;
    await Promise.allSettled(pendingErrorReads);
    await testInfo.attach("browser-console", {
      body: Buffer.from(consoleMessages.join("\n")),
      contentType: "text/plain",
    });
    await testInfo.attach("request-failures", {
      body: Buffer.from([...requestFailures, ...errorResponses].join("\n")),
      contentType: "text/plain",
    });
    const diagnostics = await page.evaluate(async () => {
      const bridge = window.__HOLON_E2E__;
      if (!bridge) return null;
      const snapshot = bridge.snapshot();
      // The ledger bridges are retired tombstones (#3808); attach the
      // conversation read-model probe for every visible agent instead.
      const conversations = snapshot.agentIds.map((agentId) => ({
        agentId,
        conversation: bridge.conversation(agentId),
      })).filter((entry) => entry.conversation !== null);
      return { snapshot, conversations };
    }).catch((error: unknown) => ({ error: String(error) }));
    await testInfo.attach("diagnostics", {
      body: Buffer.from(JSON.stringify(diagnostics, null, 2)),
      contentType: "application/json",
    });
  }, { auto: true }],
  daemonFactory: async ({}, use, workerInfo) => {
    const daemons: Array<() => Promise<void>> = [];
    await use(async (options) => {
      const daemon = await createDaemon(options, workerInfo.workerIndex);
      daemons.push(daemon.cleanup);
      return daemon.controller;
    });
    for (const cleanup of daemons.reverse()) await cleanup();
  },
});

export { expect };
