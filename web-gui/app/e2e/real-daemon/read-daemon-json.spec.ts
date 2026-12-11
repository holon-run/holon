import { expect, test } from "@playwright/test";

import { readDaemonJsonWithRetry } from "./read-daemon-json";

const pathname = "/agents/default/tasks/task-fixture";
const publicationBusy = {
  code: "runtime_db_busy",
  retryable: true,
  context: {
    operation: "child observer publication",
    persistence_certainty: "definitely_not_committed",
  },
};

test("retries both observer publication 503s and returns the successful JSON", async () => {
  const responses = [
    Response.json(publicationBusy, { status: 503 }),
    Response.json({
      ...publicationBusy,
      context: { ...publicationBusy.context, operation: "observer publication" },
    }, { status: 503 }),
    Response.json({ status: "completed" }),
  ];
  const paths: string[] = [];
  const daemon = {
    api: async (path: string) => {
      paths.push(path);
      return responses[paths.length - 1];
    },
  };
  await expect(readDaemonJsonWithRetry(daemon, pathname)).resolves.toEqual({ status: "completed" });
  expect(paths).toEqual([pathname, pathname, pathname]);
});

test("fails once with status and body for responses outside the publication retry contract", async () => {
  const cases: Array<[string, number, unknown]> = [
    ["4xx even with the busy body", 409, publicationBusy],
    ["another server status", 500, publicationBusy],
    ["another error code", 503, { ...publicationBusy, code: "runtime_unavailable" }],
    ["retryable false", 503, { ...publicationBusy, retryable: false }],
    ["retryable string", 503, { ...publicationBusy, retryable: "true" }],
    ["missing retryable", 503, { ...publicationBusy, retryable: undefined }],
    ["another operation", 503, {
      ...publicationBusy,
      context: { ...publicationBusy.context, operation: "cold observer publication" },
    }],
    ["unknown persistence certainty", 503, {
      ...publicationBusy,
      context: { ...publicationBusy.context, persistence_certainty: "unknown" },
    }],
    ["missing context", 503, { ...publicationBusy, context: undefined }],
    ["malformed JSON", 503, "<unavailable>"],
    ["null JSON", 503, null],
  ];
  for (const [label, status, value] of cases) {
    const body = typeof value === "string" ? value : JSON.stringify(value);
    let attempts = 0;
    const daemon = {
      api: async () => {
        attempts++;
        return new Response(body, { status });
      },
    };
    await expect(readDaemonJsonWithRetry(daemon, pathname), label).rejects.toThrow(`${pathname}: HTTP ${status} ${body}`);
    expect(attempts, label).toBe(1);
  }
});

test("reports the last busy response when the read deadline expires", async () => {
  test.setTimeout(3_000);
  const body = JSON.stringify(publicationBusy);
  const daemon = { api: async () => new Response(body, { status: 503 }) };

  await expect(readDaemonJsonWithRetry(daemon, pathname, 250)).rejects.toThrow(`${pathname}: HTTP 503 ${body}`);
});

test("the read deadline also bounds a stalled request", async () => {
  test.setTimeout(3_000);
  let attempts = 0;
  const daemon = {
    api: async (_path: string, init?: RequestInit) => {
      attempts++;
      const signal = init?.signal;
      signal?.throwIfAborted();
      return await new Promise<Response>((_, reject) => {
        signal?.addEventListener("abort", () => reject(signal.reason), { once: true });
      });
    },
  };

  await expect(readDaemonJsonWithRetry(daemon, pathname, 250)).rejects.toMatchObject({ name: "TimeoutError" });
  expect(attempts).toBe(1);
});

test("does not retry transport errors", async () => {
  const failure = new Error("transport failed");
  let attempts = 0;
  const daemon = {
    api: async () => {
      attempts++;
      throw failure;
    },
  };
  await expect(readDaemonJsonWithRetry(daemon, pathname)).rejects.toBe(failure);
  expect(attempts).toBe(1);
});
