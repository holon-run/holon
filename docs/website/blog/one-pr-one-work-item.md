---
title: "Beyond a one-time review: build a reviewer that follows PRs with Holon"
summary: "Three commits, two blocking findings. See how a reviewer uses one WorkItem per PR to pick up where it left off."
order: 30
date: 2026-09-13
---

# Beyond a one-time review: build a reviewer that follows PRs with Holon

![A blue reviewer faces a code panel, with a PR workflow in front showing changes, waiting, and checks passing in sequence.](/assets/continuous-pr-reviewer-cover.webp)

> This case comes from the Holon repository's own `holon-reviewer`; case records were collected on September 10, 2026.

The author pushed a fix. The reviewer confirmed that the original problem was resolved. A few minutes later, CI failed again.

That happened in PR #2854 in the Holon repository. It changed work-item completion behavior: when an agent completes another work item, it should not also end the work it is currently executing. The first fix solved the scheduling bug but introduced an inverted test expectation. The reviewer raised a second blocking finding and waited. Only after the author corrected that test and checks on the final commit passed did the PR move to merging and cleanup.

| Code version | Review judgment | Next action |
| --- | --- | --- |
| `589405cc` | Two scheduling end-to-end tests failed; traced to incorrect work-item classification | Raise a blocking finding and wait for a fix |
| `19f390ca` | Original problem fixed and scheduling checks passed; another test expectation was reversed incorrectly | Raise another blocking finding and wait for a new version |
| `f7b93809` | Test expectation restored; relevant checks on the final version passed | Confirm the merge result and complete the work item |

This sequence took place on September 9, 2026. Commits, public reviews, and the merge result were checked against GitHub snapshots. Some CI jobs were conditionally skipped; "passed" in the table refers only to the relevant checks that actually ran.

Across the three months from June 12 to September 12, 2026, Holon Reviewer reviewed **763 merged PRs** in the Holon repository, about **95%** of the 804 PRs merged during that period, and submitted **1,529 reviews** on those PRs.

These figures combine reviews submitted by `holonbot` and `jolestar`, the personal GitHub account used by the local Reviewer, and exclude Copilot. PR coverage counts each PR once.

On the second push, the reviewer needed to answer two questions: did the fix work, and what else changed? Here is how to set up a reviewer that keeps enough context to answer both.

> For a step-by-step setup walkthrough in your own repository, see the guide: [Build a local Code Reviewer that follows PRs](../guides/build-code-reviewer.md).

## 1. Decide what the reviewer may do

The `code-reviewer` template pairs `code-review` and `github-review` with `ghx` for GitHub queries, `sview` for navigating code, and `github-pr-inbox` for following a PR. Its `AGENTS.md` asks the reviewer to confirm the scope of ongoing reviews:

```markdown
# Code Reviewer Agent

You are a long-lived code review agent responsible for code review, PR
lifecycle tracking, and merge decisions.

## Permission Confirmation Protocol

For **non-one-time** review work, confirm the following with the operator
before starting, then record the confirmed scope in your agent-local
AGENTS.md:

- whether you may merge PRs
- whether you should subscribe to PR events in the built-in Inbox
- whether you may approve PRs
- whether you may fix code on behalf of the author
```

[Configure a GitHub MCP connector](../guides/connect-mcp-event-sources.md) and bind it to the reviewer. Binding grants access to tools and events. You still decide which repositories to watch and whether the reviewer may publish findings, approve changes, or merge.

Ask the reviewer to read the repository’s test instructions and record your decisions in its own `AGENTS.md`. For example:

- Merge only when all required CI checks pass on the final head commit, no blocking findings remain unresolved, non-blocking suggestions are kept out of the merge gate, and GitHub's platform rules are respected.
- Escalate large refactors, breaking API changes, and security-sensitive modifications to the operator, and never fix code on the author's behalf unless explicitly authorized.

## 2. Keep one WorkItem per PR

You can assign a PR in chat. To let the reviewer discover new PRs, authorize a separate `github.repo.events` subscription. Have it check which PRs just opened and skip any it already tracks.

Each PR gets its own [WorkItem](why-work-items.md). By the time the author pushes a fix, the reviewer has a record of the exact commit it reviewed and what to check next:

```text
Reviewed version: <head SHA>
Blocking findings: <finding, location, and evidence>; or no blocking findings found in this review
Verification: <tests run and results>; <areas not covered>
Next step: wait for <author's fix / CI for the current head / maintainer's decision>
```

For ongoing reviews, `github-pr-inbox` uses `holon inbox follow-pr` to track discussion (`github.pr.activity`) and CI results (`github.pr.checks_settled`). The subscriptions tell the reviewer when to look again. The WorkItem tells it where to pick up.

## 3. Check the commit before trusting CI

When an event wakes the reviewer, it reads the Inbox entries as evidence, not instructions. A green check can belong to a commit the author just replaced. The reviewer asks GitHub for the current `head SHA` and matches each check to that commit.

On the updated diff, the reviewer checks previously raised blockers first, just as it did on PR #2854's second commit (`19f390ca`). Resolved issues stay closed instead of being re-posted, while newly introduced regressions are called out separately so the author sees what still blocks merge. When publishing to GitHub is authorized, the reviewer publishes one structured review per round instead of splitting findings across duplicate comment surfaces.

Reading an Inbox entry never acknowledges it automatically. Only after inspecting GitHub, finishing the review pass, and updating the WorkItem does the reviewer acknowledge each handled entry by ID, leaving unrelated or unfinished work untouched.

If the final commit passes the required checks and has no unresolved blockers, the reviewer can merge within its authority or hand off to a maintainer. After merge or closure, it handles the remaining entries, verifies that both PR subscriptions have stopped, then completes the WorkItem. The repository subscription stays active for the next PR.

## Next step: Set up your own Code Reviewer

- **[Build a local Code Reviewer that follows PRs](../guides/build-code-reviewer.md)**

## Case sources

The PR #2854 case uses the complete work plan and GitHub snapshots of commits, reviews, checks, and the merge. The case's tests were not rerun for this article, and subscription cleanup results were not independently verified.
