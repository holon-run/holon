import { setTimeout as sleep } from "node:timers/promises";

const READ_DEADLINE_MS = 30_000;
const RETRY_DELAY_MS = 100;

interface DaemonApi {
  api(pathname: string, init?: RequestInit): Promise<Response>;
}

function isTransientPublicationBusy(text: string): boolean {
  let body: {
    code?: string;
    retryable?: boolean;
    context?: { persistence_certainty?: string; operation?: string };
  } | null;
  try {
    body = JSON.parse(text);
  } catch {
    return false;
  }
  // Match the Rust real-daemon status-read contract in tests/support/http_control.rs.
  return body?.code === "runtime_db_busy"
    && body.retryable === true
    && body.context?.persistence_certainty === "definitely_not_committed"
    && (body.context.operation === "observer publication"
      || body.context.operation === "child observer publication");
}

export async function readDaemonJsonWithRetry<T>(
  daemon: DaemonApi,
  pathname: string,
  timeoutMs = READ_DEADLINE_MS,
): Promise<T> {
  const deadline = performance.now() + timeoutMs;
  const signal = AbortSignal.timeout(timeoutMs);
  let lastBusyMessage: string | undefined;

  for (;;) {
    let response: Response;
    let body: string;
    try {
      response = await daemon.api(pathname, { signal });
      if (response.ok) return await response.json() as T;
      body = await response.text();
    } catch (error) {
      if (signal.aborted && error === signal.reason && lastBusyMessage) {
        throw new Error(lastBusyMessage, { cause: error });
      }
      throw error;
    }

    const message = `${pathname}: HTTP ${response.status} ${body}`;
    if (response.status !== 503 || !isTransientPublicationBusy(body)) {
      throw new Error(message);
    }
    lastBusyMessage = message;

    const remaining = deadline - performance.now();
    if (remaining > 0) await sleep(Math.min(RETRY_DELAY_MS, remaining));
    if (signal.aborted || performance.now() >= deadline) throw new Error(message);
  }
}
