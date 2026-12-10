import assert from "node:assert/strict";
import test from "node:test";
import { readProgress, summarize } from "./report-real-daemon.mjs";

const checkpoint = (planned, completed, failed, status) =>
  `2026-12-10T23:59:05.001Z HOLON_WEB_E2E_PROGRESS ${JSON.stringify({ planned, completed, failed, status })}\r\n`;
const job = {
  started_at: "2026-12-10T23:58:00Z",
  completed_at: "2026-12-10T23:59:30Z",
};
const artifacts = [{ name: "web-e2e-real-daemon-1" }];

test("the last intact checkpoint counts completed scenarios, not tests started", () => {
  const logs = checkpoint(3, 0, 0) + checkpoint(3, 2, 1) +
    "2026-12-10T23:59:06Z [3/3] last case\nHOLON_WEB_E2E_PROGRESS {";
  assert.deepEqual(readProgress(logs), { planned: 3, completed: 2, failed: 1 });
});

test("a successful job or upload alone cannot certify that the suite finished", () => {
  const run = { job: { ...job, conclusion: "success" }, artifacts, annotations: [] };
  assert.equal(summarize({ ...run, logs: checkpoint(3, 3, 0) }).success, false);
  assert.equal(summarize({ ...run, logs: checkpoint(3, 2, 0, "passed") }).success, false);
  assert.equal(summarize({ ...run, logs: checkpoint(3, 3, 0, "passed") }).success, true);
});

test("final failed cases are distinct from an exhausted execution budget", () => {
  const result = summarize({
    job: { ...job, conclusion: "failure" }, artifacts, annotations: [],
    logs: checkpoint(3, 3, 1, "failed"),
  });
  assert.equal(result.success, false);
  assert.match(result.verdict, /^Failed \(all scenarios completed\)/);
  assert.match(result.result, /failed after retries: 1/);
});

test("a soft budget signal preserves partial scenario and artifact evidence", () => {
  const result = summarize({
    job: { ...job, conclusion: "failure" }, artifacts, annotations: [],
    logs: checkpoint(3, 1, 0) + "2026-12-10T23:59:06Z timeout: sending signal ALRM to command 'bash'\n",
  });
  assert.equal(result.success, false);
  assert.match(result.verdict, /budget exhausted/);
  assert.match(result.result, /elapsed 1m 30s/);
  assert.match(result.result, /Scenarios planned: 3; confirmed completed: 1/);
  assert.match(result.result, /web-e2e-real-daemon-1/);
});

test("the GitHub hard-timeout annotation is enough even without logs or artifacts", () => {
  const result = summarize({
    job: { ...job, conclusion: "cancelled" },
    annotations: [{ message: "The job has exceeded the maximum execution time of 1m0s" }],
  });
  assert.equal(result.success, false);
  assert.match(result.verdict, /hard timeout/);
  assert.match(result.result, /confirmed completed: unknown/);
  assert.match(result.result, /Artifacts available on the workflow run: unknown/);
});

test("manual cancellation and missing evidence never masquerade as timeout", () => {
  for (const annotations of [[], undefined, [{ message: "The operation was canceled." }]]) {
    const result = summarize({
      job: { ...job, conclusion: "cancelled" }, annotations,
      logs: "timeout: sending signal INT to command 'bash'\n",
    });
    assert.equal(result.success, false);
    assert.match(result.verdict, /^Cancelled/);
  }
});
