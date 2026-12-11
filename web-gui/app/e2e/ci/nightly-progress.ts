import type {
  FullConfig,
  FullResult,
  Reporter,
  Suite,
  TestCase,
  TestResult,
} from "@playwright/test/reporter";

// Keep checkpoints in the job log; HTML and post-test steps may not survive
// a hard timeout. Count a test once, only when no retry is pending.
export default class NightlyProgress implements Reporter {
  private planned = 0;
  private completed = new Map<string, boolean>();

  onBegin(_config: FullConfig, suite: Suite) {
    this.planned = suite.allTests().length;
    this.checkpoint();
  }

  onTestEnd(test: TestCase, result: TestResult) {
    if (result.status === "interrupted" || result.status === "skipped") return;
    const asExpected = result.status === test.expectedStatus;
    if (!asExpected && result.retry < test.retries) return;
    this.completed.set(test.id, !asExpected);
    this.checkpoint();
  }

  onEnd(result: FullResult) {
    this.checkpoint(result.status);
  }

  private checkpoint(status?: FullResult["status"]) {
    const failed = [...this.completed.values()].filter(Boolean).length;
    const progress = { planned: this.planned, completed: this.completed.size, failed, status };
    process.stdout.write(`\nHOLON_WEB_E2E_PROGRESS ${JSON.stringify(progress)}\n`);
  }
}
