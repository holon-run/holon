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
        AgentDeletionFailureKind, AgentDeletionPhase, AgentDeletionResolution, AgentDeletionStatus,
        ExecutionRootEntry, WorkspaceOccupancyRecord,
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
    // Start Part 1 without the background coordinator so we can seed the post-Workspace Archive
    // failure fixture before spawning the real daemon deletion coordinator.
    let f = CliFixture::new(false).await?;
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
    let mut state = db
        .agent_states()
        .latest(agent_id)?
        .unwrap_or_else(|| holon_domain::AgentState::new(agent_id.to_owned()));
    state.attached_workspaces.push("ws-cli-5602".into());
    state.active_workspace_entry = Some(holon_domain::ActiveWorkspaceEntry {
        workspace_id: "ws-cli-5602".into(),
        workspace_anchor: PathBuf::from("/tmp/ws-cli-5602"),
        execution_root_id: "er-cli-5602".into(),
        execution_root: PathBuf::from("/tmp/er-cli-5602"),
        projection_kind: WorkspaceProjectionKind::GitWorktreeRoot,
        access_mode: WorkspaceAccessMode::ExclusiveWrite,
        cwd: PathBuf::from("/tmp/er-cli-5602"),
        occupancy_id: Some("occ-cli-5602".into()),
        projection_metadata: None,
    });
    db.agent_states().upsert_for_fixture(&state)?;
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

    // Park stably in NeedsAttention at Archive (after Workspace handoff) by enabling archival,
    // placing a corrupt file at the archive destination, and starting on the final retry attempt
    // so the real daemon coordinator executes Workspace handoff, hits the Archive failure, and
    // stops in NeedsAttention without a 250ms retry loop racing against the CLI subprocesses.
    let (_, mut job, _) = f
        .host
        .begin_public_agent_deletion_with_archive(agent_id, false, "operator", true)
        .await?;
    let del_id = job.deletion_id.clone();
    let archive_path = job
        .archive_path
        .clone()
        .expect("archive enabled on deletion job");
    if let Some(parent) = archive_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&archive_path, b"corrupt-partial-archive")?;
    job.attempts = 49;
    db.agent_deletions().update(&job)?;
    f.host.spawn_daemon_deletion_coordinator();

    // Wait for the real daemon deletion coordinator to hand off Workspace and park at Archive.
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            if let Ok((_, Some(j))) = f.host.operator_agent_deletion_status(agent_id) {
                if j.phase == AgentDeletionPhase::Archive
                    && j.status == AgentDeletionStatus::NeedsAttention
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
    assert_eq!(inc_rows.as_array().unwrap().len(), 1, "{inc_rows}");
    assert_eq!(inc_rows[0]["identity_completed"], false, "{inc_rows}");
    assert_eq!(
        inc_rows[0]["identity_status"], "needs_attention",
        "{inc_rows}"
    );
    assert_eq!(inc_rows[0]["identity_phase"], "archive", "{inc_rows}");
    assert!(
        inc_rows[0]["identity_blocker"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "{inc_rows}"
    );
    assert_eq!(inc_rows[0]["disposal_allowed"], false, "{inc_rows}");
    assert_eq!(inc_rows[0]["retryable"], false, "{inc_rows}");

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

    // Remove the corrupt archive file and resume via explicit RetryArchive resolution, which
    // wakes the real daemon deletion coordinator to finish Archive -> Finalize.
    std::fs::remove_file(&archive_path)?;
    let (_, resumed, _) = f
        .host
        .resolve_agent_deletion(
            agent_id,
            AgentDeletionResolution::RetryArchive {
                incarnation: identity.incarnation,
                deletion_id: del_id.clone(),
            },
            "operator",
        )
        .await?;
    assert_eq!(resumed.status, AgentDeletionStatus::Pending);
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
                if j.deletion_id == job2.deletion_id && j.status == AgentDeletionStatus::Completed {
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

#[tokio::test]
async fn cli_deletion_record_human_output_renders_quarantine_evidence() -> Result<()> {
    let f = CliFixture::new(false).await?;
    let db = f.host.runtime_db();

    // 1. Safe-prefix Archive quarantine: concrete residue_retained=false and
    //    AbandonDecision + retry/abandon next_action.
    let safe_agent = "cli-quarantine-safe";
    let _safe_id = f.host.create_named_agent(safe_agent, None).await?;
    let (_, mut safe_job, _) = f
        .host
        .begin_public_agent_deletion(safe_agent, false, "operator")
        .await?;
    safe_job.phase = AgentDeletionPhase::Archive;
    safe_job.attempts = 50;
    safe_job.quarantine_force_delete(
        AgentDeletionFailureKind::RetryBudgetExhausted,
        "archive seal checksum mismatch".into(),
        Utc::now(),
        Some(false),
    );
    db.agent_deletions().update(&safe_job)?;
    let safe_expected = safe_job
        .quarantine
        .as_ref()
        .expect("safe quarantine evidence populated");

    let safe_out = f
        .cli(&["agent", "deletions", "--deletion-id", &safe_job.deletion_id])
        .output()
        .await?;
    assert!(
        safe_out.status.success(),
        "{}",
        String::from_utf8_lossy(&safe_out.stderr)
    );
    let safe_stderr = String::from_utf8_lossy(&safe_out.stderr);
    assert!(
        safe_stderr.contains(&format!(
            "  quarantine: phase=Archive, failure_kind=RetryBudgetExhausted, required_input=AbandonDecision, residue_retained=false, attempts=50, next_action={}, reason=archive seal checksum mismatch",
            safe_expected.next_action
        )),
        "human CLI output must render all safe-prefix quarantine evidence fields:\n{safe_stderr}"
    );

    // 2. Irreversible Home-phase quarantine: residue_retained=unknown,
    //    RetryQuarantined required_input, and repair/retry next_action without abandon.
    let irrev_agent = "cli-quarantine-home";
    let _irrev_id = f.host.create_named_agent(irrev_agent, None).await?;
    let (_, mut irrev_job, _) = f
        .host
        .begin_public_agent_deletion(irrev_agent, false, "operator")
        .await?;
    irrev_job.phase = AgentDeletionPhase::Home;
    irrev_job.attempts = 50;
    irrev_job.quarantine_force_delete(
        AgentDeletionFailureKind::RetryBudgetExhausted,
        "agent home is not a directory".into(),
        Utc::now(),
        None,
    );
    db.agent_deletions().update(&irrev_job)?;
    let irrev_expected = irrev_job
        .quarantine
        .as_ref()
        .expect("irreversible quarantine evidence populated");

    let irrev_out = f
        .cli(&[
            "agent",
            "deletions",
            "--deletion-id",
            &irrev_job.deletion_id,
        ])
        .output()
        .await?;
    assert!(
        irrev_out.status.success(),
        "{}",
        String::from_utf8_lossy(&irrev_out.stderr)
    );
    let irrev_stderr = String::from_utf8_lossy(&irrev_out.stderr);
    assert!(
        irrev_stderr.contains(&format!(
            "  quarantine: phase=Home, failure_kind=RetryBudgetExhausted, required_input=RetryQuarantined, residue_retained=unknown, attempts=50, next_action={}, reason=agent home is not a directory",
            irrev_expected.next_action
        )),
        "human CLI output must render all irreversible quarantine evidence fields:\n{irrev_stderr}"
    );
    assert!(
        !irrev_expected.next_action.contains("--resolve abandon"),
        "irreversible Home quarantine next_action must not suggest abandon: {}",
        irrev_expected.next_action
    );

    Ok(())
}

#[tokio::test]
async fn cli_batch_deletion_repair_all_stopped_and_force_takeover_converge_to_zero() -> Result<()> {
    let f = CliFixture::new(true).await?;
    let db = f.host.runtime_db();

    // Seed two clean 0-row missing-proof Deleted tombstones parked in
    // NeedsAttention / Finalize (production 1,783 shape).
    for name in ["batch-missing-proof-a", "batch-missing-proof-b"] {
        let _id = f.host.create_named_agent(name, None).await?;
        let (_, _, _) = f
            .host
            .begin_public_agent_deletion(name, false, "operator")
            .await?;
        let mut completed_job = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                if let Ok((_, Some(j))) = f.host.operator_agent_deletion_status(name) {
                    if j.status == AgentDeletionStatus::Completed {
                        break j;
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await?;
        let now = Utc::now();
        let tombstone_rev = f
            .host
            .agent_identity_record(name)?
            .expect("deleted tombstone")
            .revision;
        completed_job.mode = holon::types::AgentDeletionMode::CleanupRepair;
        completed_job.expected_identity_revision = tombstone_rev;
        completed_job.phase = AgentDeletionPhase::Finalize;
        completed_job.completed_at = None;
        completed_job.residue_verified_at = None;
        completed_job.park_for_attention(
            AgentDeletionFailureKind::TerminalInvariant,
            "private history cleanup proof is missing".into(),
            now,
        );
        db.transaction(|tx| {
            tx.execute(
                "DELETE FROM runtime_metadata WHERE key = ?1",
                [format!("agent_deletion_cleanup:{name}")],
            )?;
            Ok(())
        })?;
        db.agent_deletions().update(&completed_job)?;
    }

    // Seed one genuinely blocked NeedsAttention / Index job (foreign work_item_delegations).
    let blocked_name = "batch-index-blocked";
    let blocked_id = f.host.create_named_agent(blocked_name, None).await?;
    let now_ts = Utc::now().to_rfc3339();
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO work_item_delegations
                 (delegation_id, parent_agent_id, parent_work_item_id,
                  child_agent_id, child_work_item_id, state,
                  created_at, updated_at, payload_json)
             VALUES ('del-cli-batch-1', 'foreign-parent', 'wi-p1',
                     ?1, 'wi-c1', 'open', ?2, ?2, '{}')",
            rusqlite::params![blocked_name, &now_ts],
        )?;
        Ok(())
    })?;
    let (_, _, _) = f
        .host
        .begin_public_agent_deletion(blocked_name, false, "operator")
        .await?;
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            if let Ok((_, Some(j))) = f.host.operator_agent_deletion_status(blocked_name) {
                if j.status == AgentDeletionStatus::NeedsAttention
                    && j.phase == AgentDeletionPhase::Index
                {
                    break;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await?;

    // 1. Batch dry-run accurately separates the 2 repairable tombstones from the
    //    1 blocked Index job (no false safe_to_repair = true!).
    let dry_out = f
        .cli(&["agent", "deletion-repair", "--all-stopped", "--json"])
        .output()
        .await?;
    assert!(
        dry_out.status.success(),
        "{}",
        String::from_utf8_lossy(&dry_out.stderr)
    );
    let dry_val: Value = serde_json::from_slice(&dry_out.stdout)?;
    assert_eq!(dry_val["total_stopped"], 3, "{dry_val}");
    assert_eq!(dry_val["eligible_count"], 2, "{dry_val}");
    assert_eq!(dry_val["blocked_count"], 1, "{dry_val}");
    let token = dry_val["confirmation_token"]
        .as_str()
        .expect("batch confirmation token")
        .to_owned();
    assert!(token.starts_with("batch_deletion_repair:2:"), "{token}");

    // 1b. `--reason-filter` matches public snake_case enum values (case-insensitively)
    //     even when `last_error` does not contain the serialized enum text.
    let ownership_filter_out = f
        .cli(&[
            "agent",
            "deletion-repair",
            "--all-stopped",
            "--reason-filter",
            "Ownership_Resolution",
            "--json",
        ])
        .output()
        .await?;
    assert!(
        ownership_filter_out.status.success(),
        "{}",
        String::from_utf8_lossy(&ownership_filter_out.stderr)
    );
    let ownership_val: Value = serde_json::from_slice(&ownership_filter_out.stdout)?;
    assert_eq!(ownership_val["total_stopped"], 3, "{ownership_val}");
    assert_eq!(ownership_val["matched_filter"], 1, "{ownership_val}");
    assert_eq!(ownership_val["eligible_count"], 0, "{ownership_val}");
    assert_eq!(ownership_val["blocked_count"], 1, "{ownership_val}");
    assert_eq!(
        ownership_val["blocked"][0]["agent_id"], blocked_name,
        "{ownership_val}"
    );

    let manual_filter_out = f
        .cli(&[
            "agent",
            "deletion-repair",
            "--all-stopped",
            "--reason-filter",
            "MANUAL_INTERVENTION",
            "--json",
        ])
        .output()
        .await?;
    assert!(
        manual_filter_out.status.success(),
        "{}",
        String::from_utf8_lossy(&manual_filter_out.stderr)
    );
    let manual_val: Value = serde_json::from_slice(&manual_filter_out.stdout)?;
    assert_eq!(manual_val["matched_filter"], 2, "{manual_val}");
    assert_eq!(manual_val["eligible_count"], 2, "{manual_val}");
    assert_eq!(manual_val["blocked_count"], 0, "{manual_val}");
    assert_eq!(
        manual_val["eligible_by_next_action"]["finish_deleted_cleanup"], 2,
        "{manual_val}"
    );

    // 2. Mismatched token fails closed without mutating stopped jobs.
    let bad_apply = f
        .cli(&[
            "agent",
            "deletion-repair",
            "--all-stopped",
            "--apply",
            "--confirmation-token",
            "batch_deletion_repair:2:0000",
        ])
        .output()
        .await?;
    assert!(!bad_apply.status.success());

    // 3. Matching `--apply --confirmation-token` converges the 2 missing-proof
    //    tombstones to Completed in short transactions.
    let apply_out = f
        .cli(&[
            "agent",
            "deletion-repair",
            "--all-stopped",
            "--apply",
            "--confirmation-token",
            &token,
            "--json",
        ])
        .output()
        .await?;
    assert!(
        apply_out.status.success(),
        "{}",
        String::from_utf8_lossy(&apply_out.stderr)
    );
    let apply_val: Value = serde_json::from_slice(&apply_out.stdout)?;
    assert_eq!(apply_val["applied_count"], 2, "{apply_val}");
    assert_eq!(apply_val["blocked_count"], 1, "{apply_val}");
    assert_eq!(apply_val["failed_count"], 0, "{apply_val}");

    // 4. Rescue the remaining blocked Index job via `--force` takeover and verify
    //    needs_attention converges to 0.
    let inc_s = blocked_id.incarnation.to_string();
    let force_out = f
        .cli(&[
            "agent",
            "delete",
            blocked_name,
            "--force",
            "--expected-incarnation",
            &inc_s,
            "--no-archive",
            "--yes",
            "--reason",
            "converge blocked index job",
            "--wait",
        ])
        .output()
        .await?;
    assert!(
        force_out.status.success(),
        "{}",
        String::from_utf8_lossy(&force_out.stderr)
    );

    let list_out = f.cli(&["agent", "deletions", "--json"]).output().await?;
    assert!(list_out.status.success());
    let list_val: Value = serde_json::from_slice(&list_out.stdout)?;
    assert_eq!(
        list_val["deletions"].as_array().unwrap().len(),
        0,
        "all stopped deletions must converge to 0: {list_val}"
    );

    Ok(())
}

#[tokio::test]
async fn cli_deleted_cleanup_repair_previews_and_applies_lifecycle_audit_cleanup() -> Result<()> {
    let f = CliFixture::new(true).await?;
    let db = f.host.runtime_db();
    let name = "cli-sealed-ops-6047";

    let _id = f.host.create_named_agent(name, None).await?;
    let (_, _, _) = f
        .host
        .begin_public_agent_deletion(name, false, "operator")
        .await?;
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            if let Ok((_, Some(j))) = f.host.operator_agent_deletion_status(name) {
                if j.status == AgentDeletionStatus::Completed {
                    break;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await?;

    let now = Utc::now();
    let mut tombstone = f
        .host
        .agent_identity_record(name)?
        .expect("deleted tombstone");
    tombstone.incarnation = 2;
    tombstone.revision = 5;
    let mut parked_job = db
        .agent_deletions()
        .latest_for_agent(name)?
        .expect("completed deletion job");
    parked_job.deletion_id = "agentdel_cli_6047".into();
    parked_job.mode = holon::types::AgentDeletionMode::CleanupRepair;
    parked_job.expected_identity_revision = 5;
    parked_job.status = AgentDeletionStatus::NeedsAttention;
    parked_job.phase = AgentDeletionPhase::Finalize;
    parked_job.completed_at = Some(now - chrono::Duration::days(3));
    parked_job.required_input = Some(holon::types::AgentDeletionRequiredInput::RepairReconcile);
    parked_job.last_error = Some("private history cleanup proof is missing".into());

    db.transaction(|tx| {
        tx.execute(
            "UPDATE agent_identities SET payload_json = ?2 WHERE agent_id = ?1",
            rusqlite::params![name, serde_json::to_string(&tombstone)?],
        )?;
        tx.execute("DELETE FROM agent_deletion_jobs WHERE agent_id = ?1", [name])?;
        tx.execute(
            "INSERT INTO agent_deletion_jobs
               (deletion_id, agent_id, status, phase, created_at, updated_at, completed_at, payload_json)
             VALUES (?1, ?2, 'needs_attention', 'finalize', ?3, ?3, ?4, ?5)",
            rusqlite::params![
                &parked_job.deletion_id,
                name,
                parked_job.created_at.to_rfc3339(),
                parked_job.completed_at.unwrap().to_rfc3339(),
                serde_json::to_string(&parked_job)?,
            ],
        )?;
        tx.execute(
            "DELETE FROM runtime_metadata WHERE key = ?1",
            [format!("agent_deletion_cleanup:{name}")],
        )?;
        tx.execute(
            "INSERT INTO agent_brief_read_cursors
               (principal_id, visibility_scope_id, agent_id, event_log_epoch,
                read_through_event_seq, revision, updated_at)
             VALUES ('operator', 'private', ?1, 'epoch-cli', 5, 1, '2026-10-22T04:07:00Z')",
            [name],
        )?;
        tx.execute(
            "INSERT INTO audit_events
               (audit_event_id, event_seq, agent_id, kind, created_at, data_json, identity_incarnation)
             VALUES
               ('cli_evt_q1', 1, ?1, 'deletion_quiesce', '2026-10-22T04:07:03.538Z',
                '{\"secret\":\"CLI_QUIESCE_SECRET_1\"}', NULL),
               ('cli_evt_rec', 2, ?1, 'agent_recreated', '2026-10-22T04:07:08.793Z',
                '{\"incarnation\":2,\"secret\":\"CLI_RECREATED_SECRET\"}', 2),
               ('cli_evt_q2', 3, ?1, 'deletion_quiesce', '2026-10-24T01:55:34.727Z',
                '{\"secret\":\"CLI_QUIESCE_SECRET_2\"}', NULL)",
            [name],
        )?;
        Ok(())
    })?;

    // 1. CLI read-only preview (`holon agent deletion-repair <id> --json`)
    let preview_out = f
        .cli(&["agent", "deletion-repair", name, "--json"])
        .output()
        .await?;
    assert!(
        preview_out.status.success(),
        "{}",
        String::from_utf8_lossy(&preview_out.stderr)
    );
    let preview_stdout = String::from_utf8_lossy(&preview_out.stdout);
    assert!(!preview_stdout.contains("CLI_QUIESCE_SECRET_1"));
    assert!(!preview_stdout.contains("CLI_RECREATED_SECRET"));
    assert!(!preview_stdout.contains("CLI_QUIESCE_SECRET_2"));
    let preview: Value = serde_json::from_slice(&preview_out.stdout)?;
    assert_eq!(preview["dry_run"], true, "{preview}");
    assert_eq!(preview["applied"], false, "{preview}");
    assert_eq!(preview["diagnostic"]["safe_to_repair"], true, "{preview}");
    assert_eq!(
        preview["diagnostic"]["next_action"], "finish_deleted_cleanup",
        "{preview}"
    );
    assert_eq!(
        preview["diagnostic"]["sealed_id_cleanup"]["deletion_quiesce_audits"], 2,
        "{preview}"
    );
    assert_eq!(
        preview["diagnostic"]["sealed_id_cleanup"]["agent_recreated_audits"], 1,
        "{preview}"
    );
    assert_eq!(
        preview["diagnostic"]["sealed_id_cleanup"]["irreversible_audit_erasure"], true,
        "{preview}"
    );
    assert!(
        preview["diagnostic"]["sealed_id_cleanup"]["audit_erasure_notice"]
            .as_str()
            .is_some_and(|s| s.contains("permanently deleted")),
        "{preview}"
    );

    let target_rows_after_preview: i64 = db.connection()?.query_row(
        "SELECT COUNT(*) FROM audit_events WHERE agent_id = ?1",
        [name],
        |r| r.get(0),
    )?;
    assert_eq!(target_rows_after_preview, 3);

    // 2. CLI confirmed `--apply`
    let diag = &preview["diagnostic"];
    let inc_s = diag["expected_incarnation"].as_u64().unwrap().to_string();
    let del_id = diag["deletion_id"].as_str().unwrap();
    let phase = diag["observed_phase"].as_str().unwrap();
    let id_rev_s = diag["identity_revision"].as_u64().unwrap().to_string();
    let job_rev_s = diag["job_revision"].as_u64().unwrap().to_string();
    let ev_rev_s = diag["evidence_revision"].as_u64().unwrap().to_string();
    let ev_hash = diag["evidence_hash"].as_str().unwrap();
    let tok = diag["confirmation_token"].as_str().unwrap();

    let apply_out = f
        .cli(&[
            "agent",
            "deletion-repair",
            name,
            "--apply",
            "--expected-incarnation",
            &inc_s,
            "--deletion-id",
            del_id,
            "--observed-phase",
            phase,
            "--identity-revision",
            &id_rev_s,
            "--job-revision",
            &job_rev_s,
            "--evidence-revision",
            &ev_rev_s,
            "--evidence-hash",
            ev_hash,
            "--confirmation-token",
            tok,
            "--json",
        ])
        .output()
        .await?;
    assert!(
        apply_out.status.success(),
        "{}",
        String::from_utf8_lossy(&apply_out.stderr)
    );
    let apply_val: Value = serde_json::from_slice(&apply_out.stdout)?;
    assert_eq!(apply_val["applied"], true, "{apply_val}");
    assert_eq!(
        apply_val["after"]["deletion_status"], "completed",
        "{apply_val}"
    );

    let target_rows_after_apply: i64 = db.connection()?.query_row(
        "SELECT COUNT(*) FROM audit_events WHERE agent_id = ?1",
        [name],
        |r| r.get(0),
    )?;
    assert_eq!(target_rows_after_apply, 0);

    // 3. Subsequent independent `holon agent create <id>` succeeds at incarnation 3.
    let create_out = f.cli(&["agent", "create", name, "--json"]).output().await?;
    assert!(
        create_out.status.success(),
        "{}",
        String::from_utf8_lossy(&create_out.stderr)
    );
    let recreated = f
        .host
        .agent_identity_record(name)?
        .expect("recreated identity");
    assert_eq!(recreated.incarnation, 3);

    Ok(())
}
