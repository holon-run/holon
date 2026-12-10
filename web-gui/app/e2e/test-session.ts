import type { APIResponse, Route, TestInfo } from "@playwright/test";

// The fixture server keys all scripted state (configured fixtures, request
// counters, scripted sequences) by session id for the whole run. Every attempt,
// including retries, must use its own session, or a failed attempt leaks that
// state into the retry and turns a transient timeout into a permanent failure.
export function sessionFor(testInfo: TestInfo, prefix = "e2e"): string {
  const testCase = testInfo.testId.replace(/[^a-zA-Z0-9_-]/g, "-");
  return `${prefix}-${testInfo.workerIndex}-${testInfo.repeatEachIndex}-${testInfo.retry}-${testCase}`;
}

function routeErrorMessage(error: unknown): string | undefined {
  // Playwright may prefix the error with its API name and append a call log.
  return error instanceof Error
    ? error.message.split("\n", 1)[0].replace(/^\w+\.\w+: /, "")
    : undefined;
}

function isRouteTeardown(error: unknown): boolean {
  const message = routeErrorMessage(error);
  return message === "Target page, context or browser has been closed"
    || message === "Request context disposed."
    || message === "Response has been disposed"
    || message === "Fetch response has been disposed";
}

/** Run Playwright route I/O, settling only requests abandoned during teardown. */
export async function withRouteTeardown<T>(route: Route, io: () => Promise<T>): Promise<T | undefined> {
  try {
    return await io();
  } catch (error) {
    if (!isRouteTeardown(error)) throw error;
    try {
      await route.continue();
    } catch (settleError) {
      // Fulfill may already have consumed the route before noticing disposal.
      if (!isRouteTeardown(settleError) && routeErrorMessage(settleError) !== "Route is already handled!") {
        throw settleError;
      }
    }
    return undefined;
  }
}

/** Rewrite upstream JSON without catching parse or fixture errors as teardown. */
export async function fetchJsonRoute(
  route: Route,
  rewrite: (json: any, response: APIResponse) => unknown | Promise<unknown>,
  metadata: "status" | "response" | "none" = "status",
): Promise<boolean> {
  const upstream = await withRouteTeardown(route, async () => {
    const response = await route.fetch();
    return { response, json: await response.json() };
  });
  if (!upstream) return false;
  const { response, json } = upstream;
  const body = await rewrite(json, response);
  const options = metadata === "response" ? { response } : metadata === "status" ? { status: response.status() } : {};
  return (await withRouteTeardown(route, async () => {
    await route.fulfill({ ...options, json: body });
    return true;
  })) ?? false;
}
