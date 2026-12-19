//! End-to-end CLI contract tests for #5602:
//! - `holon agent deletions --resources` default vs `--include-incomplete` and
//!   `--execution-root-id` read-only filtering (including pre-completion handoff,
//!   post-completion retained resource, history purge, and same-ID recreation);
//! - `holon agent deletions --deletion-id <id>` surviving history purge and
//!   same-ID reincarnation + replacement of `agent_deletion_jobs`;
//! - `holon agent delete <agent> --resolve migrate-handoff-policy --dry-run`
//!   followed by confirmed `--reason` + `--confirmation-token`.

mod support;

use anyhow::Result;
use chrono::Utc;
use holon::{
    host::RuntimeHost,
    system::{WorkspaceAccessMode, WorkspaceProjectionKind},
    types::{
        AgentDeletionFailureKind, AgentDeletionPhase, AgentDeletionStatus, ExecutionRootEntry,
        WorkspaceOccupancyRecord,
    },
};
use serde_json::Value;
use std::path::PathBuf;
use support::{spawn_server_with_config, TestConfigBuilder, TestServerHandle};
use tokio::process::Command;

const TOKEN: &str = "cli-5602-token";

struct CliFixture {
    host: RuntimeHost,
    base: String,
    _server: TestServerHandle,
    home: tempfile::TempDir,
}

impl CliFixture {
    async fn new(spawn_coordinator: bool) -> Result<Self> {
        let mut config = TestConfigBuilder::new()
            .with_control_token(TOKEN)
            .build_retained();
        support::persist_reload_config(&mut config)?;
        let (host, base, server) = spawn_server_with_config(config).await?;
        if spawn_coordinator {
            host.spawn_daemon_deletion_coordinator();
        }
        Ok(Self {
            host,
            base,
            _server: server,
            home: tempfile::tempdir()?,
        })
    }

    fn cli(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_holon"));
        cmd.env_clear()
            .env("HOME", self.home.path())
            .env("HOLON_HOME", self.home.path())
            .env("HOLON_HTTP_ADDR", self.base.trim_start_matches("http://"))
            .env("HOLON_CONTROL_TOKEN", TOKEN)
            .env("HOLON_MODEL", "openai/gpt-5.4")
            .current_dir(self.home.path())
            .kill_on_drop(true)
            .args(args);
        cmd
    }
}

#[tokio::test]
async fn cli_deletion_resources_and_policy_migration_contracts() -> Result<()> {
    let f = CliFixture::new(true).await?;
    let db = f.host.runtime_db();

    // === Part 1: CLI --resources default vs --include-incomplete, disposal fence,
    //     post-completion retained visibility, and same-ID reincarnation ===
    let agent_id = "cli-5602-res";
    let identity = f.host.create_named_agent(agent_id, None).await?;
    db.execution_root_entries().upsert(&ExecutionRootEntry {
        execution_root_id: "er-cli-5602".into(),
        workspace_id: "ws-cli-5602".into(),
        filesystem_path: PathBuf::from("/tmp/er-cli-5602"),
        root_kind: WorkspaceProjectionKind::GitWorktreeRoot,
        created_at: Utc::now() - chrono::Duration::seconds(5),
        removed_at: None,
        worktree: None,
    })?;
    db.workspace_occupancies()
        .upsert(&WorkspaceOccupancyRecord {
            occupancy_id: "occ-cli-5602".into(),
            execution_root_id: "er-cli-5602".into(),
            workspace_id: "ws-cli-5602".into(),
            holder_agent_id: agent_id.into(),
            access_mode: WorkspaceAccessMode::ExclusiveWrite,
            acquired_at: Utc::now(),
            released_at: None,
        })?;

    // Park at Home after Workspace handoff by replacing home with a symlink temporarily.
    let home_dir = f.host.agent_data_dir(agent_id);
    if home_dir.exists() {
        std::fs::remove_dir_all(&home_dir)?;
    }
    if let Some(parent) = home_dir.parent() {
        std::fs::create_dir_all(parent)?;
    }
    #[cfg(unix)]
    {
        let symlink_target = tempfile::tempdir()?;
        std::os::unix::fs::symlink(symlink_target.path(), &home_dir)?;
        let (_, job, _) = f
            .host
            .begin_public_agent_deletion(agent_id, false, "operator")
            .await?;
        let del_id = job.deletion_id.clone();
        // Wait for the real daemon deletion coordinator to hand off Workspace and fail at Home.
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                if let Ok((_, Some(j))) = f.host.operator_agent_deletion_status(agent_id) {
                    if j.phase == AgentDeletionPhase::Home
                        && matches!(
                            j.status,
                            AgentDeletionStatus::RetryableFailed
                                | AgentDeletionStatus::NeedsAttention
                        )
                    {
                        break;
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await?;

        // Default CLI `--resources --json` returns empty while identity is incomplete.
        let out = f
            .cli(&["agent", "deletions", "--resources", "--json"])
            .output()
            .await?;
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let default_rows: Value = serde_json::from_slice(&out.stdout)?;
        assert_eq!(default_rows.as_array().unwrap().len(), 0);

        // Explicit `--include-incomplete --deletion-id --incarnation --execution-root-id`
        // exposes separated identity phase/blocker and resource state with disposal_allowed = false!
        let inc_s = identity.incarnation.to_string();
        let out = f
            .cli(&[
                "agent",
                "deletions",
                "--resources",
                "--include-incomplete",
                "--deletion-id",
                &del_id,
                "--incarnation",
                &inc_s,
                "--execution-root-id",
                "er-cli-5602",
                "--json",
            ])
            .output()
            .await?;
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let inc_rows: Value = serde_json::from_slice(&out.stdout)?;
        assert_eq!(inc_rows.as_array().unwrap().len(), 1);
        assert_eq!(inc_rows[0]["identity_completed"], false);
        assert_eq!(inc_rows[0]["identity_phase"], "home");
        assert!(inc_rows[0]["identity_blocker"].is_string());
        assert_eq!(inc_rows[0]["disposal_allowed"], false);
        assert_eq!(inc_rows[0]["retryable"], false);

        // Attempting `--retry-root` before identity completion fails (409 Conflict).
        let ver_s = inc_rows[0]["version"].as_u64().unwrap().to_string();
        let retry_before = f
            .cli(&[
                "agent",
                "deletions",
                "--resources",
                "--deletion-id",
                &del_id,
                "--incarnation",
                &inc_s,
                "--retry-root",
                "er-cli-5602",
                "--expected-version",
                &ver_s,
            ])
            .output()
            .await?;
        assert!(!retry_before.status.success());

        // Remove the symlink blocker and make the job immediately due so the coordinator completes it.
        std::fs::remove_file(&home_dir)?;
        let updated = db.transaction(|tx| {
            let changed = tx.execute(
                "UPDATE agent_deletion_jobs
                 SET status = 'pending', next_attempt_at = NULL
                 WHERE deletion_id = ?1 AND status IN ('retryable_failed', 'needs_attention')",
                [&del_id],
            )?;
            Ok(changed)
        })?;
        if updated > 0 {
            let _ = f
                .host
                .begin_public_agent_deletion(agent_id, false, "operator")
                .await;
        }
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                if let Ok((_, Some(j))) = f.host.operator_agent_deletion_status(agent_id) {
                    if j.status == AgentDeletionStatus::Completed {
                        break;
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await?;

        // Wait for resource worker to settle `er-cli-5602` to retained.
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                let rows = f
                    .host
                    .operator_deletion_resources(Some((&del_id, identity.incarnation)))
                    .unwrap();
                if rows.len() == 1 && rows[0].status == "retained" {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await?;

        let recreated = f
            .host
            .create_public_named_agent(agent_id, None, None, None)
            .await?;
        assert_eq!(recreated.identity.incarnation, identity.incarnation + 1);
        let (_, job2, _) = f
            .host
            .begin_public_agent_deletion(agent_id, false, "operator")
            .await?;
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                if let Ok((_, Some(j))) = f.host.operator_agent_deletion_status(agent_id) {
                    if j.deletion_id == job2.deletion_id
                        && j.status == AgentDeletionStatus::Completed
                    {
                        break;
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await?;

        // Both `--deletion-id` and `--resources --deletion-id --incarnation` remain readable via CLI!
        let rec_out = f
            .cli(&["agent", "deletions", "--deletion-id", &del_id, "--json"])
            .output()
            .await?;
        assert!(
            rec_out.status.success(),
            "{}",
            String::from_utf8_lossy(&rec_out.stderr)
        );
        let rec_val: Value = serde_json::from_slice(&rec_out.stdout)?;
        assert_eq!(rec_val["record"]["status"], "completed");
        assert_eq!(rec_val["record"]["incarnation"], identity.incarnation);
        assert_eq!(rec_val["record"]["policy_version"], 2);
        assert_eq!(rec_val["record"]["resources"]["retained"], 1);

        let res_out = f
            .cli(&[
                "agent",
                "deletions",
                "--resources",
                "--deletion-id",
                &del_id,
                "--incarnation",
                &inc_s,
                "--json",
            ])
            .output()
            .await?;
        assert!(
            res_out.status.success(),
            "{}",
            String::from_utf8_lossy(&res_out.stderr)
        );
        let res_val: Value = serde_json::from_slice(&res_out.stdout)?;
        assert_eq!(res_val.as_array().unwrap().len(), 1);
        assert_eq!(res_val[0]["identity_completed"], true);
        assert_eq!(res_val[0]["status"], "retained");
    }

    // === Part 2: CLI `--resolve migrate-handoff-policy --dry-run` -> confirmed submit ===
    // Use an isolated fixture without the background deletion coordinator running so setup of the
    // parked v1 pre-handoff job cannot race with automatic v2 handoff execution.
    let f_mig = CliFixture::new(false).await?;
    let mig_db = f_mig.host.runtime_db();
    let mig_agent = "cli-5602-mig";
    let mig_id = f_mig.host.create_named_agent(mig_agent, None).await?;
    let (_, mut mig_job, _) = f_mig
        .host
        .begin_public_agent_deletion(mig_agent, false, "operator")
        .await?;
    let now = Utc::now();
    mig_db.transaction(|tx| {
        tx.execute(
            "INSERT INTO runtime_metadata (key, value, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?3)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            rusqlite::params![
                format!("agent_deletion_cleanup:{mig_agent}"),
                serde_json::json!({
                    "incarnation": mig_id.incarnation,
                    "settled": true,
                    "purged": false
                })
                .to_string(),
                now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            ],
        )?;
        tx.execute(
            "UPDATE deletion_handoffs SET policy_version = 1 WHERE deletion_id = ?1",
            [&mig_job.deletion_id],
        )?;
        Ok(())
    })?;
    mig_job.phase = AgentDeletionPhase::Workspace;
    mig_job.park_for_attention(
        AgentDeletionFailureKind::TerminalInvariant,
        "parked under v1".into(),
        now,
    );
    mig_db.agent_deletions().update(&mig_job)?;

    let mig_inc_s = mig_id.incarnation.to_string();
    // Dry-run rejects confirmation-only flags and mismatched --from-policy-version.
    let bad_dry_reason = f_mig
        .cli(&[
            "agent",
            "delete",
            mig_agent,
            "--resolve",
            "migrate-handoff-policy",
            "--expected-incarnation",
            &mig_inc_s,
            "--deletion-id",
            &mig_job.deletion_id,
            "--dry-run",
            "--reason",
            "should-fail",
        ])
        .output()
        .await?;
    assert!(!bad_dry_reason.status.success());

    let bad_dry_from = f_mig
        .cli(&[
            "agent",
            "delete",
            mig_agent,
            "--resolve",
            "migrate-handoff-policy",
            "--expected-incarnation",
            &mig_inc_s,
            "--deletion-id",
            &mig_job.deletion_id,
            "--dry-run",
            "--from-policy-version",
            "2",
        ])
        .output()
        .await?;
    assert!(!bad_dry_from.status.success());

    let pf_out = f_mig
        .cli(&[
            "agent",
            "delete",
            mig_agent,
            "--resolve",
            "migrate-handoff-policy",
            "--expected-incarnation",
            &mig_inc_s,
            "--deletion-id",
            &mig_job.deletion_id,
            "--from-policy-version",
            "1",
            "--dry-run",
            "--json",
        ])
        .output()
        .await?;
    assert!(
        pf_out.status.success(),
        "{}",
        String::from_utf8_lossy(&pf_out.stderr)
    );
    let pf_val: Value = serde_json::from_slice(&pf_out.stdout)?;
    assert_eq!(pf_val["preflight"]["eligible"], true, "{pf_val}");
    let token = pf_val["preflight"]["confirmation_token"]
        .as_str()
        .unwrap()
        .to_owned();

    let commit_out = f_mig
        .cli(&[
            "agent",
            "delete",
            mig_agent,
            "--resolve",
            "migrate-handoff-policy",
            "--expected-incarnation",
            &mig_inc_s,
            "--deletion-id",
            &mig_job.deletion_id,
            "--reason",
            "cli explicit policy v2 migration",
            "--confirmation-token",
            &token,
            "--json",
        ])
        .output()
        .await?;
    assert!(
        commit_out.status.success(),
        "{}",
        String::from_utf8_lossy(&commit_out.stderr)
    );
    let commit_val: Value = serde_json::from_slice(&commit_out.stdout)?;
    assert_eq!(commit_val["job"]["status"], "pending");
    assert_eq!(commit_val["job"]["phase"], "workspace");
    assert_eq!(
        commit_val["job"]["policy_migration"]["to_policy_version"],
        2
    );

    // Spawning the coordinator after migration completes the migrated job cleanly under v2.
    f_mig.host.spawn_daemon_deletion_coordinator();
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            if let Ok((_, Some(j))) = f_mig.host.operator_agent_deletion_status(mig_agent) {
                if j.status == AgentDeletionStatus::Completed {
                    break;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await?;

    Ok(())
}
