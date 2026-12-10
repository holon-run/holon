import { execFileSync } from "node:child_process";
import { appendFileSync } from "node:fs";
import { pathToFileURL } from "node:url";

export function readProgress(logs) {
  let latest;
  for (const [, json] of logs.matchAll(/(?:^|\s)HOLON_WEB_E2E_PROGRESS (\{[^\r\n]*\})(?=\r?$)/gm)) {
    try {
      const progress = JSON.parse(json);
      const { planned, completed, failed, status } = progress;
      if ([planned, completed, failed].every(Number.isSafeInteger) &&
          0 <= failed && failed <= completed && completed <= planned &&
          (status === undefined || ["passed", "failed", "timedout", "interrupted"].includes(status))) {
        latest = progress;
      }
    } catch {
      // The last line can be truncated when the runner is killed.
    }
  }
  return latest;
}

export function summarize({ job, annotations, logs, artifacts }) {
  const progress = readProgress(logs ?? "");
  const { planned, completed, failed, status } = progress ?? {};
  const hardTimeout = job?.conclusion === "timed_out" ||
    annotations?.some(({ message }) => /^The job has exceeded the maximum execution time of\b/i.test(message));
  const workTimeout = /(?:^|\s)(?:HOLON_WEB_E2E_BUDGET_EXHAUSTED\s*$|timeout: sending signal ALRM to command )/m.test(logs ?? "");
  const full = planned > 0 && completed === planned && ["passed", "failed"].includes(status);
  let verdict;
  let success = false;
  if (hardTimeout || workTimeout) {
    verdict = hardTimeout ? "Job time limit exceeded (hard timeout)" : "Preparation/test budget exhausted";
  } else if (job?.conclusion === "cancelled") {
    verdict = "Cancelled (no confirmed timeout)";
  } else if (failed > 0) {
    verdict = full ? "Failed (all scenarios completed)" : "Failed scenarios; suite incomplete";
  } else if (full && status === "passed" && job?.conclusion === "success" && artifacts?.length) {
    verdict = "Passed (all scenarios completed)";
    success = true;
  } else {
    verdict = "No complete passing result (setup, runner, report or artifact failure)";
  }

  const elapsed = Math.round((Date.parse(job?.completed_at) - Date.parse(job?.started_at)) / 1000);
  const duration = Number.isFinite(elapsed) && elapsed >= 0
    ? `${Math.floor(elapsed / 60)}m ${elapsed % 60}s`
    : "unknown";
  const uploaded = artifacts === undefined ? "unknown" : artifacts.length
    ? artifacts.map(({ name }) => `\`${name}\``).join(", ")
    : "none found";
  const result = [
    `- Result: **${verdict}**`,
    `- Real-daemon job: ${job?.conclusion ?? "unknown"}; elapsed ${duration}`,
    `- Scenarios planned: ${planned ?? "unknown"}; confirmed completed: ${completed ?? "unknown"}; failed after retries: ${failed ?? "unknown"}`,
    `- Playwright final status: ${status ?? "unknown"}`,
    `- Artifacts available on the workflow run: ${uploaded}`,
    ...(annotations === undefined ? ["- GitHub job annotations unavailable."] : []),
    ...(logs === undefined ? ["- GitHub job logs unavailable."] : []),
  ].join("\n");
  return { success, verdict, result };
}

function api(endpoint, format = "json") {
  // Job logs contain ANSI escapes. Capture them in memory only, never forward
  // raw log text into the summary or the observer's own log.
  const flags = format === "pages" ? ["--paginate", "--slurp"]
    : format === "text" ? ["--allow-escape-sequences"] : [];
  try {
    const output = execFileSync("gh", ["api", ...flags, endpoint], {
      encoding: "utf8",
      maxBuffer: 16 * 1024 * 1024,
      stdio: ["ignore", "pipe", "ignore"],
      timeout: 20_000,
    });
    return format === "text" ? output : JSON.parse(output);
  } catch {
    console.warn(`Evidence unavailable: ${endpoint}`);
    return undefined;
  }
}

function main() {
  const { GITHUB_REPOSITORY, GITHUB_RUN_ID, GITHUB_RUN_ATTEMPT, GITHUB_STEP_SUMMARY } = process.env;
  const repo = `repos/${GITHUB_REPOSITORY}`;
  const run = `${repo}/actions/runs/${GITHUB_RUN_ID}`;
  const jobs = api(`${run}/attempts/${GITHUB_RUN_ATTEMPT}/jobs`, "pages")?.flatMap(({ jobs }) => jobs);
  const job = jobs?.find(({ name }) => name === "Real daemon (nightly)");
  const annotations = job && api(`${repo}/check-runs/${job.id}/annotations`, "pages")?.flat();
  const logs = job && api(`${repo}/actions/jobs/${job.id}/logs`, "text");
  const name = `web-e2e-real-daemon-${GITHUB_RUN_ATTEMPT}`;
  const artifacts = api(`${run}/artifacts?name=${name}`)?.artifacts?.filter((artifact) => !artifact.expired);
  const { success, verdict, result } = summarize({ job, annotations, logs, artifacts });
  appendFileSync(GITHUB_STEP_SUMMARY, `## Real-daemon nightly\n\n${result}\n`);
  console.log(result);
  if (!success) {
    console.error(`::error title=Real-daemon nightly::${verdict}. See the job summary for progress and artifacts.`);
    process.exitCode = 1;
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) main();
