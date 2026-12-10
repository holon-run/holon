import type { APIResponse, Route, TestInfo } from "@playwright/test";

// The fixture server keys all scripted state (configured fixtures, request
// counters, scripted sequences) by session id for the whole run. Every attempt,
// including retries, must use its own session, or a failed attempt leaks that
// state into the retry and turns a transient timeout into a permanent failure.
export function sessionFor(testInfo: TestInfo, prefix = "e2e"): string {
  const testCase = testInfo.testId.replace(/[^a-zA-Z0-9_-]/g, "-");
  return `${prefix}-${testInfo.workerIndex}-${testInfo.repeatEachIndex}-${testInfo.retry}-${testCase}`;
}

/**
 * Fulfill an intercepted request from its upstream JSON with a rewritten body.
 *
 * The page may abort a superseded read (StrictMode's mount/cleanup cycle, a
 * route change, or test teardown) between `fetch` and `json`; Playwright then
 * disposes the proxied response and `json()` throws "Response has been
 * disposed". Settle the abandoned request instead of failing the test. Rewrite
 * errors still propagate so a broken fixture cannot pass silently.
 */
export async function fetchJsonRoute(
  route: Route,
  rewrite: (json: any, response: APIResponse) => unknown | Promise<unknown>,
): Promise<void> {
  let response: APIResponse;
  let json: unknown;
  try {
    response = await route.fetch();
    json = await response.json();
  } catch {
    await route.continue().catch(() => {});
    return;
  }
  const body = await rewrite(json, response);
  await route.fulfill({ json: body, status: response.status() }).catch(async () => {
    await route.continue().catch(() => {});
  });
}
