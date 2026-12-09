// Serial-isolation binary for the #5044/#5063 interleaving acceptance.
//
// `parent_waitfor_survives_child_running_update_interleave` drives a real
// parent/child race window and previously shared the `runtime_subagents`
// binary with nine other reentry tests (maintainer review of PR #5063:
// 2-core CPU contention could exhaust the observation budget). Keeping it
// as the single test of its own binary removes intra-binary parallelism;
// the CI `misc` shard already runs integration binaries with
// `--test-threads=1`.
#[path = "support/runtime_subagents.rs"]
mod runtime_subagents;

mod support;

#[tokio::test]
async fn parent_waitfor_survives_child_running_update_interleave() -> anyhow::Result<()> {
    runtime_subagents::parent_waitfor_survives_child_running_update_interleave().await
}
