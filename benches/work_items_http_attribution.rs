//! Isolated synthetic-DB HTTP route benchmark and stage attribution for
//! `GET /api/agents/{agent_id}/work-items` (#6160).
//!
//! Compares the default array branch against `format=result` across small/large
//! completed history, serial/fixed-concurrency reads, and single-factor controls
//! (`filter=completed`, `limit=5`, and unrelated-agent rows/waits). Never opens
//! `$HOLON_HOME` or touches operator data.

use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    process::Command,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{ensure, Context, Result};
use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    Router,
};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use holon::{
    config::AppConfig,
    diagnostics::{
        attribution::{self, StageSnapshot},
        io_probe::{
            with_work_items_request_trace, IoProbe, IoProbeCounters, WorkItemsRequestTrace,
        },
        performance_snapshot, ReaderPoolDiagnosticsSnapshot, ReaderPoolRole,
    },
    host::RuntimeHost,
    http::{router, AppState},
    provider::StubProvider,
    runtime_db::{
        cold_fixture::{ColdFixtureEvidence, ColdFixtureWriter},
        RuntimeDb,
    },
    storage::AppStorage,
    types::{
        AgentState, AgentStatus, BriefContentSource, BriefContentSourceRelation, BriefKind,
        BriefRecord, ControlAction, DeliverySummaryRecord, TodoItem, TodoItemState,
        TranscriptEntry, TranscriptEntryKind, WaitConditionKind, WaitConditionRecord,
        WaitConditionStatus, WakeSource, WorkItemPlanStatus, WorkItemRecord, WorkItemState,
    },
};
use serde::Serialize;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::sync::Barrier;
use tower::ServiceExt;

const AGENT_ID: &str = "work-items-bench";
const OTHER_AGENT_ID: &str = "work-items-other";
const DEFAULT_SMALL_COMPLETED: usize = 64;
const DEFAULT_LARGE_COMPLETED: usize = 2_000;
const DEFAULT_OTHER_WAITS: usize = 100;
const DEFAULT_MANY_ITEM_SUMMARIES: usize = 250;
const DEFAULT_WARMUP: usize = 4;
const DEFAULT_REQUESTS: usize = 48;
const DEFAULT_CONCURRENCY: usize = 4;
const DEFAULT_TOKIO_WORKERS: usize = 4;
const REQUEST_TIMEOUT_SECS: u64 = 15;

#[derive(Clone, Debug)]
struct BenchSettings {
    small_completed: usize,
    large_completed: usize,
    other_waits: usize,
    warmup_requests: usize,
    measured_requests: usize,
    concurrency: usize,
    tokio_workers: usize,
    filter: Vec<String>,
}

fn env_usize(name: &str, default: usize, min: usize, max: usize) -> Result<usize> {
    let value = std::env::var(name)
        .ok()
        .map(|raw| raw.parse::<usize>())
        .transpose()
        .with_context(|| format!("{name} must be an integer"))?
        .unwrap_or(default);
    ensure!(
        (min..=max).contains(&value),
        "{name}={value} must be within {min}..={max}"
    );
    Ok(value)
}

impl BenchSettings {
    fn load() -> Result<Self> {
        let small_completed = env_usize(
            "HOLON_BENCH_SMALL_COMPLETED",
            DEFAULT_SMALL_COMPLETED,
            50,
            10_000,
        )?;
        let large_completed = env_usize(
            "HOLON_BENCH_LARGE_COMPLETED",
            DEFAULT_LARGE_COMPLETED,
            small_completed * 10,
            100_000,
        )?;
        let other_waits = env_usize("HOLON_BENCH_OTHER_WAITS", DEFAULT_OTHER_WAITS, 0, 5_000)?;
        let warmup_requests = env_usize("HOLON_BENCH_WARMUP", DEFAULT_WARMUP, 1, 200)?;
        let concurrency = env_usize("HOLON_BENCH_CONCURRENCY", DEFAULT_CONCURRENCY, 2, 32)?;
        let requested = env_usize("HOLON_BENCH_REQUESTS", DEFAULT_REQUESTS, 40, 5_000)?;
        let measured_requests = requested.div_ceil(concurrency) * concurrency;
        let tokio_workers = env_usize("HOLON_BENCH_TOKIO_WORKERS", DEFAULT_TOKIO_WORKERS, 2, 64)?;
        let filter = std::env::var("HOLON_BENCH_FILTER")
            .ok()
            .into_iter()
            .flat_map(|raw| {
                raw.split(',')
                    .map(str::trim)
                    .filter(|item| !item.is_empty())
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .collect();
        Ok(Self {
            small_completed,
            large_completed,
            other_waits,
            warmup_requests,
            measured_requests,
            concurrency,
            tokio_workers,
            filter,
        })
    }

    fn selects(&self, group_id: &str, is_collection_subset: bool) -> bool {
        if self.filter.is_empty() {
            return true;
        }
        self.filter.iter().any(|pattern| {
            (pattern == "collection_cross_check" && is_collection_subset)
                || group_id == pattern
                || group_id.contains(pattern)
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum BranchKind {
    DefaultArray,
    FormatResult,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum FixtureKind {
    Small,
    Large,
    SmallWithOtherAgentLoad,
    SmallStopped,
    SmallManyItemSummaries,
}

#[derive(Clone, Debug)]
struct CaseSpec {
    id: &'static str,
    is_main_group: bool,
    is_collection_subset: bool,
    branch: BranchKind,
    fixture: FixtureKind,
    concurrency: usize,
    limit: usize,
    filter_param: Option<&'static str>,
    expected_returned: usize,
}

struct SeededTemplate {
    _dir: TempDir,
    path: std::path::PathBuf,
    row_verification: Value,
    sql_plan_diagnostics: Value,
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let target = dst.join(entry.file_name());
        if file_type.is_dir() {
            copy_dir_recursive(&entry.path(), &target)?;
        } else if file_type.is_file() {
            fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

/// Isolates `HOME` and host configuration variables before any Tokio worker
/// threads start and before the first `AppConfig::load_with_home` call, then
/// self-verifies that `.claude/settings.json` outside the isolated temporary
/// `HOME` is never consulted.
fn isolate_process_home_and_verify() -> Result<TempDir> {
    const CANARY_ENV_KEY: &str = "OPENROUTER_API_KEY";
    const CANARY_VALUE: &str = "SYNTHETIC_BENCH_CANARY_MUST_NOT_BE_READ";

    for key in [
        "USERPROFILE",
        "HOMEDRIVE",
        "HOMEPATH",
        "HOLON_HOME",
        "HOLON_AGENT_ID",
        "HOLON_HTTP_ADDR",
        "HOLON_CONTROL_TOKEN",
        "HOLON_CONTROL_AUTH_MODE",
        "HOLON_WORKSPACE_DIR",
        "HOLON_SOCKET_PATH",
        "HOLON_MODEL",
        CANARY_ENV_KEY,
    ] {
        std::env::remove_var(key);
    }

    // Plant a canary `.claude/settings.json` in a decoy directory, switch HOME
    // to a clean isolated temporary directory, and verify AppConfig never sees
    // the decoy settings and resolves `user_home_dir` strictly to the isolated
    // temporary HOME.
    let decoy_home = tempfile::tempdir().context("creating decoy HOME for isolation check")?;
    fs::create_dir_all(decoy_home.path().join(".claude"))?;
    fs::write(
        decoy_home.path().join(".claude/settings.json"),
        format!(r#"{{"env":{{"{CANARY_ENV_KEY}":"{CANARY_VALUE}"}}}}"#),
    )?;
    std::env::set_var("HOME", decoy_home.path());

    let probe_holon_home = tempfile::tempdir().context("creating probe HOLON_HOME")?;
    fs::write(
        probe_holon_home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )?;
    let decoy_cfg = AppConfig::load_with_home(Some(probe_holon_home.path().to_path_buf()))?;
    ensure!(
        decoy_cfg
            .providers
            .values()
            .any(|provider| provider.credential.as_deref() == Some(CANARY_VALUE)),
        "isolation self-check expected decoy HOME .claude/settings.json canary to be observable"
    );

    let isolated_user_home =
        tempfile::tempdir().context("creating isolated temporary HOME for benchmark")?;
    std::env::set_var("HOME", isolated_user_home.path());
    std::env::set_var("XDG_CONFIG_HOME", isolated_user_home.path().join(".config"));

    let probe_cfg = AppConfig::load_with_home(Some(probe_holon_home.path().to_path_buf()))?;
    ensure!(
        probe_cfg.user_home_dir.as_deref() == Some(isolated_user_home.path()),
        "AppConfig resolved unexpected user_home_dir outside isolated temporary HOME"
    );
    ensure!(
        !probe_cfg
            .providers
            .values()
            .any(|provider| provider.credential.as_deref() == Some(CANARY_VALUE))
            && probe_cfg
                .providers
                .values()
                .filter_map(|provider| provider.codex_home.as_deref())
                .all(|codex_home| codex_home.starts_with(isolated_user_home.path()))
            && std::env::var(CANARY_ENV_KEY).is_err(),
        "AppConfig leaked settings from outside isolated temporary HOME"
    );
    drop(probe_holon_home);
    drop(decoy_home);
    Ok(isolated_user_home)
}

fn load_isolated_config(home: &Path, expected_user_home: &Path) -> Result<AppConfig> {
    fs::write(
        home.join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )?;
    let mut config = AppConfig::load_with_home(Some(home.to_path_buf()))?;
    ensure!(
        config.user_home_dir.as_deref() == Some(expected_user_home),
        "load_isolated_config observed non-isolated user_home_dir"
    );
    config.user_home_dir = None;
    config.default_agent_id = "main".into();
    config.default_agent_explicitly_configured = false;
    config.workspace_dir = home.join("workspace");
    fs::create_dir_all(&config.workspace_dir)?;
    Ok(config)
}

fn synthetic_todo_list(rank: usize) -> Vec<TodoItem> {
    (0..4)
        .map(|step| TodoItem {
            text: format!(
                "Synthetic verification step {step} for item {rank:06} keeping row payload realistic"
            ),
            state: TodoItemState::Completed,
        })
        .collect()
}

fn fixed_summary_text(rank: usize) -> String {
    format!(
        "Synthetic completion summary for work_completed_{rank:06}: verified deterministic HTTP projection and storage invariants without external side effects ({:06}).",
        rank
    )
}

async fn seed_template(
    expected_user_home: &Path,
    own_completed: usize,
    other_completed: usize,
    other_waits: usize,
    leave_stopped: bool,
    extra_item3_summaries: usize,
) -> Result<SeededTemplate> {
    let dir = tempfile::tempdir().context("creating template tempdir")?;
    let config = load_isolated_config(dir.path(), expected_user_home)?;
    let db_path = config.runtime_db_path();
    let lock_path = config.runtime_db_lock_path();

    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done")))?;
    host.create_public_named_agent(AGENT_ID, None, None, None)
        .await?;
    let runtime = host.get_or_create_agent(AGENT_ID).await?;
    runtime.control(ControlAction::Stop).await?;
    drop(runtime);
    if other_completed > 0 || other_waits > 0 {
        host.create_public_named_agent(OTHER_AGENT_ID, None, None, None)
            .await?;
        let other_rt = host.get_or_create_agent(OTHER_AGENT_ID).await?;
        other_rt.control(ControlAction::Stop).await?;
        drop(other_rt);
    }
    tokio::time::timeout(Duration::from_secs(15), host.shutdown())
        .await
        .context("template setup shutdown timed out")??;
    drop(host);

    let base_time: DateTime<Utc> = "2026-06-15T12:00:00Z".parse()?;
    let db = RuntimeDb::open_and_migrate(&db_path, &lock_path)?;
    let writer = ColdFixtureWriter::new(&db, AGENT_ID)?;
    let storage = AppStorage::new_for_agent(dir.path(), AGENT_ID, db.clone())?;

    // Insert completed history chronologically from oldest (own_completed - 1)
    // to newest (0) so rowids increase with updated_at while rank 0..64 stays
    // byte-identical across small and large history sizes.
    // - rank % 4 == 0: transcript-backed BriefRecord (BriefContentSource::TranscriptEntry)
    // - rank % 4 == 2: inline BriefRecord (BriefContentSource::Inline)
    // - rank % 4 == 1: WorkItem.result_summary + matching DeliverySummaryRecord
    // - rank % 4 == 3: DeliverySummaryRecord fallback only (with optional large
    //   per-item summary history on rank 3 when `extra_item3_summaries > 0`)
    for rank in (0..own_completed).rev() {
        let timestamp = base_time - ChronoDuration::seconds((rank as i64) + 10);
        let work_id = format!("work_completed_{rank:06}");
        let summary_text = fixed_summary_text(rank);
        let mut item = WorkItemRecord::new(
            AGENT_ID,
            format!(
                "Synthetic completed objective {rank:06} with deterministic width padding for isolated benchmark"
            ),
            WorkItemState::Completed,
        );
        item.id = work_id.clone();
        item.plan_status = WorkItemPlanStatus::Ready;
        item.todo_list = synthetic_todo_list(rank);
        item.created_at = timestamp - ChronoDuration::seconds(5);
        item.updated_at = timestamp;

        let mut transcript_to_insert = None;
        let brief_to_insert = if rank % 2 == 0 {
            let turn_idx = (own_completed - rank) as u64;
            let mut brief = BriefRecord::new(
                AGENT_ID,
                BriefKind::Result,
                if rank % 4 == 0 {
                    format!("Synthetic brief preview for work_completed_{rank:06}")
                } else {
                    summary_text.clone()
                },
                None,
                None,
            );
            brief.id = format!("brief_completed_{rank:06}");
            brief.work_item_id = Some(work_id.clone());
            brief.turn_index = Some(turn_idx);
            brief.created_at = timestamp;
            if rank % 4 == 0 {
                let mut transcript = TranscriptEntry::new(
                    AGENT_ID,
                    TranscriptEntryKind::AssistantRound,
                    Some(own_completed - rank),
                    None,
                    json!({
                        "blocks": [{"type": "text", "text": summary_text.clone()}]
                    }),
                );
                transcript.id = format!("transcript_completed_{rank:06}");
                transcript.created_at = timestamp;
                brief.content_source = BriefContentSource::TranscriptEntry {
                    entry_id: transcript.id.clone(),
                    relation: BriefContentSourceRelation::Finalizes,
                };
                transcript_to_insert = Some(transcript);
            }
            item.result_brief_id = Some(brief.id.clone());
            item.result_summary = Some(summary_text.clone());
            Some(brief)
        } else {
            if rank % 4 == 1 {
                item.result_summary = Some(summary_text.clone());
            }
            None
        };

        writer.insert_work(&item)?;
        if let Some(transcript) = &transcript_to_insert {
            writer.insert(ColdFixtureEvidence::Transcript(transcript))?;
        }
        if let Some(brief) = &brief_to_insert {
            writer.insert(ColdFixtureEvidence::Brief(brief))?;
        }
        if rank == 3 && extra_item3_summaries > 0 {
            let older_count = extra_item3_summaries.saturating_sub(2);
            for hist_idx in 0..older_count {
                let mut old_delivery = DeliverySummaryRecord::new(
                    AGENT_ID,
                    &work_id,
                    format!(
                        "Historical superseded delivery summary #{hist_idx:04} for {work_id} with synthetic padding payload ({:06})",
                        hist_idx
                    ),
                    Some(1),
                    None,
                );
                old_delivery.id = format!("delivery_hist_{rank:06}_{hist_idx:04}");
                old_delivery.created_at =
                    timestamp - ChronoDuration::milliseconds((older_count - hist_idx) as i64 + 10);
                storage.append_delivery_summary(&old_delivery)?;
            }
            let mut winner = DeliverySummaryRecord::new(
                AGENT_ID,
                &work_id,
                summary_text,
                Some((own_completed - rank) as u64),
                None,
            );
            winner.id = format!("delivery_completed_{rank:06}");
            winner.created_at = timestamp;
            storage.append_delivery_summary(&winner)?;

            let mut newest_empty = DeliverySummaryRecord::new(
                AGENT_ID,
                &work_id,
                "",
                Some((own_completed - rank) as u64),
                None,
            );
            newest_empty.id = format!("delivery_empty_newest_{rank:06}");
            newest_empty.created_at = timestamp + ChronoDuration::milliseconds(1);
            storage.append_delivery_summary(&newest_empty)?;
        } else {
            let mut delivery = DeliverySummaryRecord::new(
                AGENT_ID,
                &work_id,
                summary_text,
                Some((own_completed - rank) as u64),
                None,
            );
            delivery.id = format!("delivery_completed_{rank:06}");
            delivery.created_at = timestamp;
            storage.append_delivery_summary(&delivery)?;
        }
    }

    // Fixed active set (4 non-completed Open items that keep an Asleep agent
    // quiescent without triggering background LLM turns during read benchmarks).
    let mut open_secondary = WorkItemRecord::new(
        AGENT_ID,
        "Synthetic secondary open work item awaiting plan refinement",
        WorkItemState::Open,
    );
    open_secondary.id = "work_active_open_secondary".into();
    open_secondary.plan_status = WorkItemPlanStatus::NeedsInput;
    open_secondary.created_at = base_time - ChronoDuration::seconds(4);
    open_secondary.updated_at = base_time - ChronoDuration::seconds(4);
    writer.insert_work(&open_secondary)?;

    let mut waiting = WorkItemRecord::new(
        AGENT_ID,
        "Synthetic open work item waiting on operator confirmation",
        WorkItemState::Open,
    );
    waiting.id = "work_active_waiting".into();
    waiting.plan_status = WorkItemPlanStatus::Ready;
    waiting.created_at = base_time - ChronoDuration::seconds(3);
    waiting.updated_at = base_time - ChronoDuration::seconds(3);
    writer.insert_work(&waiting)?;
    storage.append_wait_condition(&WaitConditionRecord {
        id: "wait_active_operator".into(),
        agent_id: AGENT_ID.into(),
        work_item_id: Some(waiting.id.clone()),
        status: WaitConditionStatus::Active,
        kind: WaitConditionKind::Operator,
        source: None,
        subject_ref: None,
        waiting_for: "operator confirmation".into(),
        wake_sources: vec![WakeSource::OperatorInput],
        continuation: None,
        created_at: base_time - ChronoDuration::seconds(3),
        updated_at: base_time - ChronoDuration::seconds(3),
        expires_at: None,
        resolved_at: None,
        cancelled_at: None,
        turn_id: None,
        trigger_message_id: None,
        triggered_at: None,
    })?;

    let mut queued = WorkItemRecord::new(
        AGENT_ID,
        "Synthetic queued open work item behind current focus",
        WorkItemState::Open,
    );
    queued.id = "work_active_queued".into();
    queued.plan_status = WorkItemPlanStatus::NeedsInput;
    queued.created_at = base_time - ChronoDuration::seconds(2);
    queued.updated_at = base_time - ChronoDuration::seconds(2);
    writer.insert_work(&queued)?;

    let mut current = WorkItemRecord::new(
        AGENT_ID,
        "Synthetic current open work item in focus awaiting input",
        WorkItemState::Open,
    );
    current.id = "work_active_current".into();
    current.plan_status = WorkItemPlanStatus::NeedsInput;
    current.created_at = base_time - ChronoDuration::seconds(1);
    current.updated_at = base_time - ChronoDuration::seconds(1);
    writer.insert_work(&current)?;

    let mut state = storage
        .read_agent()?
        .unwrap_or_else(|| AgentState::new(AGENT_ID));
    state.status = AgentStatus::Stopped;
    state.current_run_id = None;
    state.current_work_item_id = Some(current.id.clone());
    writer.finish_state(&state)?;

    if other_completed > 0 || other_waits > 0 {
        let other_writer = ColdFixtureWriter::new(&db, OTHER_AGENT_ID)?;
        let other_storage = AppStorage::new_for_agent(dir.path(), OTHER_AGENT_ID, db.clone())?;
        for rank in (0..other_completed).rev() {
            let ts = base_time - ChronoDuration::seconds((rank as i64) + 10);
            let mut item = WorkItemRecord::new(
                OTHER_AGENT_ID,
                format!("Other agent completed objective {rank:06}"),
                WorkItemState::Completed,
            );
            item.id = format!("other_completed_{rank:06}");
            item.created_at = ts;
            item.updated_at = ts;
            other_writer.insert_work(&item)?;
        }
        for idx in 0..other_waits {
            let ts = base_time - ChronoDuration::seconds(2);
            let mut item = WorkItemRecord::new(
                OTHER_AGENT_ID,
                format!("Other agent waiting objective {idx:04}"),
                WorkItemState::Open,
            );
            item.id = format!("other_waiting_{idx:04}");
            item.plan_status = WorkItemPlanStatus::Ready;
            other_writer.insert_work(&item)?;
            other_storage.append_wait_condition(&WaitConditionRecord {
                id: format!("other_wait_{idx:04}"),
                agent_id: OTHER_AGENT_ID.into(),
                work_item_id: Some(item.id.clone()),
                status: WaitConditionStatus::Active,
                kind: WaitConditionKind::Operator,
                source: None,
                subject_ref: None,
                waiting_for: "other operator".into(),
                wake_sources: vec![WakeSource::OperatorInput],
                continuation: None,
                created_at: ts,
                updated_at: ts,
                expires_at: None,
                resolved_at: None,
                cancelled_at: None,
                turn_id: None,
                trigger_message_id: None,
                triggered_at: None,
            })?;
        }
        let mut other_state = other_storage
            .read_agent()?
            .unwrap_or_else(|| AgentState::new(OTHER_AGENT_ID));
        other_state.status = AgentStatus::Stopped;
        other_state.current_run_id = None;
        other_writer.finish_state(&other_state)?;
    }

    let (row_verification, sql_plan_diagnostics) = inspect_template_db(&db, own_completed)?;
    drop(storage);
    drop(writer);
    drop(db);

    if !leave_stopped {
        let resume_cfg = load_isolated_config(dir.path(), expected_user_home)?;
        let resume_host =
            RuntimeHost::new_with_provider(resume_cfg, Arc::new(StubProvider::new("done")))?;
        resume_host
            .control_public_agent(AGENT_ID, ControlAction::Start)
            .await?;
        let rt = resume_host.get_or_create_agent(AGENT_ID).await?;
        tokio::time::timeout(Duration::from_secs(5), async {
            let mut poll = tokio::time::interval(Duration::from_millis(5));
            loop {
                poll.tick().await;
                if rt
                    .storage()
                    .read_agent()?
                    .is_some_and(|agent| agent.status == AgentStatus::Asleep)
                {
                    break Ok::<_, anyhow::Error>(());
                }
            }
        })
        .await
        .context("waiting for seeded agent to reach Asleep state")??;
        drop(rt);
        tokio::time::timeout(Duration::from_secs(15), resume_host.shutdown())
            .await
            .context("resume host shutdown timed out")??;
        drop(resume_host);
    }

    let path = dir.path().to_path_buf();
    Ok(SeededTemplate {
        _dir: dir,
        path,
        row_verification,
        sql_plan_diagnostics,
    })
}

fn explain_and_count(
    conn: &rusqlite::Connection,
    label: &str,
    sql: &str,
    params: &[&dyn rusqlite::ToSql],
) -> Result<Value> {
    let explain_sql = format!("EXPLAIN QUERY PLAN {sql}");
    let mut eqp_stmt = conn.prepare(&explain_sql)?;
    let plan: Vec<String> = eqp_stmt
        .query_map(params, |row| row.get::<_, String>(3))?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let mut stmt = conn.prepare(sql)?;
    let mut returned_rows = 0usize;
    let mut rows = stmt.query(params)?;
    while rows.next()?.is_some() {
        returned_rows += 1;
    }
    drop(rows);
    let fullscan_steps = stmt.get_status(rusqlite::StatementStatus::FullscanStep);
    let sort_ops = stmt.get_status(rusqlite::StatementStatus::Sort);
    let autoindex_rows = stmt.get_status(rusqlite::StatementStatus::AutoIndex);
    let vm_steps = stmt.get_status(rusqlite::StatementStatus::VmStep);

    Ok(json!({
        "label": label,
        "returned_rows": returned_rows,
        "vm_steps": vm_steps,
        "fullscan_steps": fullscan_steps,
        "sort_ops": sort_ops,
        "autoindex_rows": autoindex_rows,
        "query_plan": plan,
    }))
}

fn inspect_template_db(db: &RuntimeDb, expected_own_completed: usize) -> Result<(Value, Value)> {
    let conn = db.connection()?;
    let count = |sql: &str| -> Result<usize> { Ok(conn.query_row(sql, [], |row| row.get(0))?) };
    let own_work_total =
        count("SELECT COUNT(*) FROM work_items WHERE agent_id = 'work-items-bench'")?;
    let own_completed = count(
        "SELECT COUNT(*) FROM work_items WHERE agent_id = 'work-items-bench' AND state = 'completed'",
    )?;
    let own_open = count(
        "SELECT COUNT(*) FROM work_items WHERE agent_id = 'work-items-bench' AND state = 'open'",
    )?;
    let own_completing = count(
        "SELECT COUNT(*) FROM work_items WHERE agent_id = 'work-items-bench' AND state = 'completing'",
    )?;
    let own_briefs = count("SELECT COUNT(*) FROM briefs WHERE agent_id = 'work-items-bench'")?;
    let own_transcripts =
        count("SELECT COUNT(*) FROM transcript_entries WHERE agent_id = 'work-items-bench'")?;
    let own_deliveries =
        count("SELECT COUNT(*) FROM delivery_summaries WHERE agent_id = 'work-items-bench'")?;
    let total_work_items = count("SELECT COUNT(*) FROM work_items")?;
    let active_waits = count("SELECT COUNT(*) FROM wait_conditions WHERE status = 'active'")?;
    ensure!(
        own_completed == expected_own_completed
            && own_open == 4
            && own_completing == 0
            && own_work_total == expected_own_completed + 4,
        "unexpected seeded row counts: total={own_work_total}, completed={own_completed}, open={own_open}"
    );

    let agent = AGENT_ID;
    let window_128 = 128_i64;
    let limit_max = i64::MAX;
    let sample_work_id = "work_completed_000001";
    let sql_diagnostics = json!([
        explain_and_count(
            &conn,
            "default_array.open_work_items",
            "SELECT agent_id, payload_json FROM work_items WHERE agent_id IN (?1) AND state = 'open'",
            &[&agent],
        )?,
        explain_and_count(
            &conn,
            "default_array.non_open_window_row_number",
            "SELECT agent_id, payload_json FROM (
               SELECT agent_id, payload_json,
                      ROW_NUMBER() OVER (
                        PARTITION BY agent_id
                        ORDER BY updated_at DESC, created_at DESC, work_item_id ASC
                      ) AS rn
               FROM work_items
               WHERE agent_id IN (?1) AND state != 'open'
             ) WHERE rn <= ?2",
            &[&agent, &window_128],
        )?,
        explain_and_count(
            &conn,
            "single_agent.non_open_order_by_limit",
            "SELECT payload_json FROM work_items
             WHERE agent_id = ?1 AND state != 'open'
             ORDER BY updated_at DESC, created_at DESC, work_item_id ASC
             LIMIT ?2",
            &[&agent, &window_128],
        )?,
        explain_and_count(
            &conn,
            "format_result.all_delivery_summaries_usize_max",
            "SELECT payload_json FROM delivery_summaries
             WHERE agent_id = ?1
             ORDER BY created_at DESC, evidence_id DESC
             LIMIT ?2",
            &[&agent, &limit_max],
        )?,
        explain_and_count(
            &conn,
            "format_result.batched_briefs_by_id_pk",
            "SELECT payload_json FROM briefs
             WHERE +agent_id = ?1 AND evidence_id IN (
               'brief_completed_000000','brief_completed_000002','brief_completed_000004',
               'brief_completed_000006','brief_completed_000008','brief_completed_000010',
               'brief_completed_000012','brief_completed_000014','brief_completed_000016',
               'brief_completed_000018','brief_completed_000020','brief_completed_000022',
               'brief_completed_000024','brief_completed_000026','brief_completed_000028',
               'brief_completed_000030','brief_completed_000032','brief_completed_000034',
               'brief_completed_000036','brief_completed_000038','brief_completed_000040',
               'brief_completed_000042','brief_completed_000044'
             )",
            &[&agent],
        )?,
        explain_and_count(
            &conn,
            "format_result.batched_transcripts_by_id_pk",
            "SELECT payload_json FROM transcript_entries
             WHERE +agent_id = ?1 AND evidence_id IN (
               'transcript_completed_000000','transcript_completed_000004','transcript_completed_000008',
               'transcript_completed_000012','transcript_completed_000016','transcript_completed_000020',
               'transcript_completed_000024','transcript_completed_000028','transcript_completed_000032',
               'transcript_completed_000036','transcript_completed_000040','transcript_completed_000044'
             )",
            &[&agent],
        )?,
        explain_and_count(
            &conn,
            "format_result.delivery_summary_headers_by_work_item_idx",
            "SELECT work_item_id, created_at, evidence_id FROM delivery_summaries
             WHERE +agent_id = ?1 AND work_item_id IN (
               'work_completed_000001','work_completed_000003','work_completed_000005',
               'work_completed_000007','work_completed_000009','work_completed_000011',
               'work_completed_000013','work_completed_000015','work_completed_000017',
               'work_completed_000019','work_completed_000021','work_completed_000023',
               'work_completed_000025','work_completed_000027','work_completed_000029',
               'work_completed_000031','work_completed_000033','work_completed_000035',
               'work_completed_000037','work_completed_000039','work_completed_000041',
               'work_completed_000043','work_completed_000045'
             )",
            &[&agent],
        )?,
        explain_and_count(
            &conn,
            "format_result.delivery_summary_winner_by_id_pk",
            "SELECT evidence_id, payload_json FROM delivery_summaries
             WHERE +agent_id = ?1 AND evidence_id IN (
               'delivery_completed_000001','delivery_completed_000003','delivery_completed_000005',
               'delivery_completed_000007','delivery_completed_000009','delivery_completed_000011'
             )",
            &[&agent],
        )?,
        explain_and_count(
            &conn,
            "format_result.scoped_delivery_summary_by_work_item",
            "SELECT payload_json FROM delivery_summaries
             WHERE agent_id = ?1 AND work_item_id = ?2
             ORDER BY created_at DESC, evidence_id DESC
             LIMIT 1",
            &[&agent, &sample_work_id],
        )?,
    ]);

    Ok((
        json!({
            "own_work_total": own_work_total,
            "own_completed": own_completed,
            "own_open": own_open,
            "own_completing": own_completing,
            "own_briefs": own_briefs,
            "own_transcript_entries": own_transcripts,
            "own_delivery_summaries": own_deliveries,
            "total_work_items_all_agents": total_work_items,
            "active_wait_conditions_all_agents": active_waits,
        }),
        sql_diagnostics,
    ))
}

#[derive(Clone, Debug, Serialize)]
struct RequestStageBreakdown {
    request_to_body_ready_ms: f64,
    handler_total_ms: f64,
    router_and_body_residual_ms: f64,
    // Default array stages
    host_preflight_ms: f64,
    read_block_await_parent_ms: f64,
    blocking_pool_queue_ms: f64,
    reader_checkout_wait_ms: f64,
    db_read_ms: f64,
    project_assemble_ms: f64,
    read_block_wakeup_residual_ms: f64,
    array_truncate_ms: f64,
    // format=result stages
    runtime_acquire_ms: f64,
    snapshot_capture_parent_ms: f64,
    mutation_owner_wait_ms: f64,
    snapshot_read_prepare_ms: f64,
    snapshot_capture_residual_ms: f64,
    filter_select_ms: f64,
    delivery_summaries_ms: f64,
    view_assemble_ms: f64,
    // Shared
    json_encode_ms: f64,
    handler_unattributed_residual_ms: f64,
    // Workload counts
    db_work_item_rows_read: u64,
    db_auxiliary_rows_read: u64,
    db_brief_rows_read: u64,
    db_transcript_rows_read: u64,
    db_message_rows_read: u64,
    db_delivery_summary_headers_scanned: u64,
    db_delivery_summary_rows_read: u64,
}

impl RequestStageBreakdown {
    fn from_trace(branch: BranchKind, total_ns: u64, trace: &WorkItemsRequestTrace) -> Self {
        let router_residual_ns = total_ns.saturating_sub(trace.handler_total_ns);
        let read_block_children_ns = match branch {
            BranchKind::DefaultArray => trace
                .blocking_pool_queue_ns
                .saturating_add(trace.reader_checkout_wait_ns)
                .saturating_add(trace.db_read_ns)
                .saturating_add(trace.project_assemble_ns),
            BranchKind::FormatResult => trace
                .blocking_pool_queue_ns
                .saturating_add(trace.reader_checkout_wait_ns)
                .saturating_add(trace.db_read_ns),
        };
        let read_block_wakeup_residual_ns = trace
            .read_block_await_ns
            .saturating_sub(read_block_children_ns);
        let snapshot_capture_residual_ns = trace.snapshot_capture_ns.saturating_sub(
            trace
                .mutation_owner_wait_ns
                .saturating_add(trace.snapshot_read_prepare_ns),
        );
        let handler_accounted_ns = match branch {
            BranchKind::DefaultArray => trace
                .host_preflight_ns
                .saturating_add(trace.read_block_await_ns)
                .saturating_add(trace.array_truncate_ns)
                .saturating_add(trace.json_encode_ns),
            BranchKind::FormatResult => trace
                .runtime_acquire_ns
                .saturating_add(trace.snapshot_capture_ns)
                .saturating_add(trace.filter_select_ns)
                .saturating_add(trace.delivery_summaries_ns)
                .saturating_add(trace.view_assemble_ns)
                .saturating_add(trace.json_encode_ns),
        };
        let handler_residual_ns = trace.handler_total_ns.saturating_sub(handler_accounted_ns);
        Self {
            request_to_body_ready_ms: ns_to_ms(total_ns),
            handler_total_ms: ns_to_ms(trace.handler_total_ns),
            router_and_body_residual_ms: ns_to_ms(router_residual_ns),
            host_preflight_ms: ns_to_ms(trace.host_preflight_ns),
            read_block_await_parent_ms: ns_to_ms(trace.read_block_await_ns),
            blocking_pool_queue_ms: ns_to_ms(trace.blocking_pool_queue_ns),
            reader_checkout_wait_ms: ns_to_ms(trace.reader_checkout_wait_ns),
            db_read_ms: ns_to_ms(trace.db_read_ns),
            project_assemble_ms: ns_to_ms(trace.project_assemble_ns),
            read_block_wakeup_residual_ms: ns_to_ms(read_block_wakeup_residual_ns),
            array_truncate_ms: ns_to_ms(trace.array_truncate_ns),
            runtime_acquire_ms: ns_to_ms(trace.runtime_acquire_ns),
            snapshot_capture_parent_ms: ns_to_ms(trace.snapshot_capture_ns),
            mutation_owner_wait_ms: ns_to_ms(trace.mutation_owner_wait_ns),
            snapshot_read_prepare_ms: ns_to_ms(trace.snapshot_read_prepare_ns),
            snapshot_capture_residual_ms: ns_to_ms(snapshot_capture_residual_ns),
            filter_select_ms: ns_to_ms(trace.filter_select_ns),
            delivery_summaries_ms: ns_to_ms(trace.delivery_summaries_ns),
            view_assemble_ms: ns_to_ms(trace.view_assemble_ns),
            json_encode_ms: ns_to_ms(trace.json_encode_ns),
            handler_unattributed_residual_ms: ns_to_ms(handler_residual_ns),
            db_work_item_rows_read: trace.db_work_item_rows_read,
            db_auxiliary_rows_read: trace.db_auxiliary_rows_read,
            db_brief_rows_read: trace.db_brief_rows_read,
            db_transcript_rows_read: trace.db_transcript_rows_read,
            db_message_rows_read: trace.db_message_rows_read,
            db_delivery_summary_headers_scanned: trace.db_delivery_summary_headers_scanned,
            db_delivery_summary_rows_read: trace.db_delivery_summary_rows_read,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
struct RequestSample {
    sequence: usize,
    worker: usize,
    status: u16,
    timed_out: bool,
    latency_ns: u64,
    latency_ms: f64,
    returned_items: usize,
    response_bytes: usize,
    breakdown: RequestStageBreakdown,
    #[serde(skip)]
    raw_trace: WorkItemsRequestTrace,
}

#[derive(Debug, Serialize)]
struct StageDelta {
    name: String,
    calls: u64,
    rows: u64,
    total_ns: u64,
    total_ms: f64,
    mean_per_request_ms: f64,
    /// Process-lifetime atomic maximum from `holon_observability::attribution::Stage`
    /// (not reset across cold requests, warmups, or prior benchmark groups).
    /// Use `per_request_stage_attribution[*].max_ms` for measured-interval maxima.
    process_lifetime_max_ns: u64,
}

fn diff_stages(
    before: &[StageSnapshot],
    after: &[StageSnapshot],
    requests: usize,
) -> Vec<StageDelta> {
    let denom = requests.max(1) as f64;
    after
        .iter()
        .filter_map(|cur| {
            let prev = before.iter().find(|item| item.name == cur.name)?;
            let calls = cur.count.saturating_sub(prev.count);
            if calls == 0 {
                return None;
            }
            let total_ns = cur.total_ns.saturating_sub(prev.total_ns);
            Some(StageDelta {
                name: cur.name.clone(),
                calls,
                rows: cur.rows.saturating_sub(prev.rows),
                total_ns,
                total_ms: ns_to_ms(total_ns),
                mean_per_request_ms: ns_to_ms(total_ns) / denom,
                process_lifetime_max_ns: cur.max_ns,
            })
        })
        .collect()
}

fn diff_reader_pool(
    before: &[ReaderPoolDiagnosticsSnapshot],
    after: &[ReaderPoolDiagnosticsSnapshot],
    role: ReaderPoolRole,
) -> Value {
    let Some(prev) = before.iter().find(|item| item.role == role) else {
        return Value::Null;
    };
    let Some(cur) = after.iter().find(|item| item.role == role) else {
        return Value::Null;
    };
    let checkout_ns = cur
        .checkout_duration
        .total_ns
        .saturating_sub(prev.checkout_duration.total_ns);
    let lease_ns = cur
        .lease_duration
        .total_ns
        .saturating_sub(prev.lease_duration.total_ns);
    let connect_ns = cur
        .connect_duration
        .total_ns
        .saturating_sub(prev.connect_duration.total_ns);
    json!({
        "configured_capacity": cur.configured_capacity,
        "connections_opened_delta": cur.connections_opened.saturating_sub(prev.connections_opened),
        "checkouts_started_delta": cur.checkouts_started.saturating_sub(prev.checkouts_started),
        "checkouts_succeeded_delta": cur.checkouts_succeeded.saturating_sub(prev.checkouts_succeeded),
        "checkouts_timed_out_delta": cur.checkouts_timed_out.saturating_sub(prev.checkouts_timed_out),
        "checkouts_failed_delta": cur.checkouts_failed.saturating_sub(prev.checkouts_failed),
        "checkout_total_ms": ns_to_ms(checkout_ns),
        "lease_total_ms": ns_to_ms(lease_ns),
        "connect_total_ms": ns_to_ms(connect_ns),
    })
}

fn ns_to_ms(ns: u64) -> f64 {
    (ns as f64) / 1_000_000.0
}

fn nearest_rank_percentile(sorted: &[u64], percent: usize) -> Option<u64> {
    if sorted.is_empty() {
        return None;
    }
    let idx = (sorted.len() * percent).div_ceil(100).saturating_sub(1);
    Some(sorted[idx])
}

fn build_uri(spec: &CaseSpec) -> String {
    let mut params = vec![format!("limit={}", spec.limit)];
    if let Some(filter) = spec.filter_param {
        params.push(format!("filter={filter}"));
    }
    if spec.branch == BranchKind::FormatResult {
        params.push("format=result".to_owned());
    }
    format!("/api/agents/{AGENT_ID}/work-items?{}", params.join("&"))
}

fn parse_returned_count(branch: BranchKind, body: &[u8]) -> Result<usize> {
    let value: Value = serde_json::from_slice(body).context("decoding JSON response body")?;
    match branch {
        BranchKind::DefaultArray => Ok(value
            .as_array()
            .context("default branch must return a JSON array")?
            .len()),
        BranchKind::FormatResult => {
            let returned = value["returned"]
                .as_u64()
                .context("format=result missing `returned`")? as usize;
            let items_len = value["work_items"]
                .as_array()
                .context("format=result missing `work_items` array")?
                .len();
            ensure!(
                returned == items_len,
                "format=result `returned` ({returned}) != work_items.len() ({items_len})"
            );
            Ok(items_len)
        }
    }
}

async fn execute_one_http_request(
    app: Router,
    uri: &str,
    branch: BranchKind,
    sequence: usize,
    worker: usize,
) -> Result<RequestSample> {
    let started = Instant::now();
    let (outcome, trace) = with_work_items_request_trace(tokio::time::timeout(
        Duration::from_secs(REQUEST_TIMEOUT_SECS),
        async {
            let request = Request::builder()
                .uri(uri)
                .header("x-holon-expected-incarnation", "1")
                .body(Body::empty())?;
            let response = app
                .oneshot(request)
                .await
                .expect("axum router is infallible");
            let status = response.status();
            let headers = response.headers().clone();
            let bytes = to_bytes(response.into_body(), 32 * 1024 * 1024).await?;
            Ok::<_, anyhow::Error>((status, headers, bytes))
        },
    ))
    .await;

    let latency_ns = started.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64;
    let breakdown = RequestStageBreakdown::from_trace(branch, latency_ns, &trace);
    match outcome {
        Err(_) => Ok(RequestSample {
            sequence,
            worker,
            status: 0,
            timed_out: true,
            latency_ns,
            latency_ms: ns_to_ms(latency_ns),
            returned_items: 0,
            response_bytes: 0,
            breakdown,
            raw_trace: trace,
        }),
        Ok(inner) => {
            let (status, headers, bytes) = inner?;
            let returned_items = if status == StatusCode::OK {
                if branch == BranchKind::DefaultArray {
                    ensure!(
                        headers
                            .get("x-holon-agent-incarnation")
                            .and_then(|v| v.to_str().ok())
                            == Some("1"),
                        "default branch missing incarnation response header"
                    );
                }
                parse_returned_count(branch, &bytes)?
            } else {
                0
            };
            Ok(RequestSample {
                sequence,
                worker,
                status: status.as_u16(),
                timed_out: false,
                latency_ns,
                latency_ms: ns_to_ms(latency_ns),
                returned_items,
                response_bytes: bytes.len(),
                breakdown,
                raw_trace: trace,
            })
        }
    }
}

fn summarize_metric_ns(
    samples: &[&RequestSample],
    extract: impl Fn(&RequestSample) -> u64,
) -> Value {
    let mut vals: Vec<u64> = samples.iter().map(|s| extract(s)).collect();
    vals.sort_unstable();
    let mean_ns = if vals.is_empty() {
        0.0
    } else {
        (vals.iter().map(|&v| v as f64).sum::<f64>()) / (vals.len() as f64)
    };
    json!({
        "min_ms": vals.first().copied().map(ns_to_ms),
        "mean_ms": mean_ns / 1_000_000.0,
        "p50_ms": nearest_rank_percentile(&vals, 50).map(ns_to_ms),
        "p95_ms": nearest_rank_percentile(&vals, 95).map(ns_to_ms),
        "max_ms": vals.last().copied().map(ns_to_ms),
    })
}

fn summarize_per_request_stages(branch: BranchKind, samples: &[RequestSample]) -> Value {
    let ok: Vec<&RequestSample> = samples
        .iter()
        .filter(|s| s.status == 200 && !s.timed_out)
        .collect();
    match branch {
        BranchKind::DefaultArray => json!({
            "hierarchy": "request_to_body_ready = router_and_body_residual + handler_total; handler_total = host_preflight + read_block_await_parent + array_truncate + json_encode + handler_unattributed_residual; read_block_await_parent = blocking_pool_queue + reader_checkout_wait + db_read + project_assemble + read_block_wakeup_residual. Do NOT sum stage p95 values.",
            "request_to_body_ready": summarize_metric_ns(&ok, |s| s.latency_ns),
            "router_and_body_residual": summarize_metric_ns(&ok, |s| s.latency_ns.saturating_sub(s.raw_trace.handler_total_ns)),
            "handler_total": summarize_metric_ns(&ok, |s| s.raw_trace.handler_total_ns),
            "host_preflight": summarize_metric_ns(&ok, |s| s.raw_trace.host_preflight_ns),
            "read_block_await_parent": summarize_metric_ns(&ok, |s| s.raw_trace.read_block_await_ns),
            "blocking_pool_queue": summarize_metric_ns(&ok, |s| s.raw_trace.blocking_pool_queue_ns),
            "reader_checkout_wait": summarize_metric_ns(&ok, |s| s.raw_trace.reader_checkout_wait_ns),
            "db_read": summarize_metric_ns(&ok, |s| s.raw_trace.db_read_ns),
            "project_assemble": summarize_metric_ns(&ok, |s| s.raw_trace.project_assemble_ns),
            "read_block_wakeup_residual": summarize_metric_ns(&ok, |s| {
                s.raw_trace.read_block_await_ns.saturating_sub(
                    s.raw_trace.blocking_pool_queue_ns
                        .saturating_add(s.raw_trace.reader_checkout_wait_ns)
                        .saturating_add(s.raw_trace.db_read_ns)
                        .saturating_add(s.raw_trace.project_assemble_ns),
                )
            }),
            "array_truncate": summarize_metric_ns(&ok, |s| s.raw_trace.array_truncate_ns),
            "json_encode": summarize_metric_ns(&ok, |s| s.raw_trace.json_encode_ns),
            "handler_unattributed_residual": summarize_metric_ns(&ok, |s| {
                s.raw_trace.handler_total_ns.saturating_sub(
                    s.raw_trace.host_preflight_ns
                        .saturating_add(s.raw_trace.read_block_await_ns)
                        .saturating_add(s.raw_trace.array_truncate_ns)
                        .saturating_add(s.raw_trace.json_encode_ns),
                )
            }),
            "rows_per_request": {
                "db_work_item_rows_read": ok.first().map(|s| s.raw_trace.db_work_item_rows_read),
                "db_auxiliary_rows_read": ok.first().map(|s| s.raw_trace.db_auxiliary_rows_read),
            }
        }),
        BranchKind::FormatResult => json!({
            "hierarchy": "request_to_body_ready = router_and_body_residual + handler_total; handler_total = runtime_acquire + snapshot_capture_parent + filter_select + delivery_summaries + view_assemble + json_encode + handler_unattributed_residual; snapshot_capture_parent = mutation_owner_wait (reservation acquisition only) + snapshot_read_prepare (reconciliation, identity lookup, live/work/scheduling preparation) + snapshot_capture_residual; delivery_summaries wraps read_block_await_parent = blocking_pool_queue + reader_checkout_wait + db_read + read_block_wakeup_residual. Do NOT sum stage p95 values.",
            "request_to_body_ready": summarize_metric_ns(&ok, |s| s.latency_ns),
            "router_and_body_residual": summarize_metric_ns(&ok, |s| s.latency_ns.saturating_sub(s.raw_trace.handler_total_ns)),
            "handler_total": summarize_metric_ns(&ok, |s| s.raw_trace.handler_total_ns),
            "runtime_acquire": summarize_metric_ns(&ok, |s| s.raw_trace.runtime_acquire_ns),
            "snapshot_capture_parent": summarize_metric_ns(&ok, |s| s.raw_trace.snapshot_capture_ns),
            "mutation_owner_wait": summarize_metric_ns(&ok, |s| s.raw_trace.mutation_owner_wait_ns),
            "snapshot_read_prepare": summarize_metric_ns(&ok, |s| s.raw_trace.snapshot_read_prepare_ns),
            "snapshot_capture_residual": summarize_metric_ns(&ok, |s| {
                s.raw_trace.snapshot_capture_ns.saturating_sub(
                    s.raw_trace.mutation_owner_wait_ns
                        .saturating_add(s.raw_trace.snapshot_read_prepare_ns),
                )
            }),
            "filter_select": summarize_metric_ns(&ok, |s| s.raw_trace.filter_select_ns),
            "delivery_summaries": summarize_metric_ns(&ok, |s| s.raw_trace.delivery_summaries_ns),
            "blocking_pool_queue": summarize_metric_ns(&ok, |s| s.raw_trace.blocking_pool_queue_ns),
            "reader_checkout_wait": summarize_metric_ns(&ok, |s| s.raw_trace.reader_checkout_wait_ns),
            "db_read": summarize_metric_ns(&ok, |s| s.raw_trace.db_read_ns),
            "view_assemble": summarize_metric_ns(&ok, |s| s.raw_trace.view_assemble_ns),
            "json_encode": summarize_metric_ns(&ok, |s| s.raw_trace.json_encode_ns),
            "handler_unattributed_residual": summarize_metric_ns(&ok, |s| {
                s.raw_trace.handler_total_ns.saturating_sub(
                    s.raw_trace.runtime_acquire_ns
                        .saturating_add(s.raw_trace.snapshot_capture_ns)
                        .saturating_add(s.raw_trace.filter_select_ns)
                        .saturating_add(s.raw_trace.delivery_summaries_ns)
                        .saturating_add(s.raw_trace.view_assemble_ns)
                        .saturating_add(s.raw_trace.json_encode_ns),
                )
            }),
            "rows_per_request": {
                "snapshot_work_items": ok.first().map(|s| s.raw_trace.db_work_item_rows_read),
                "db_brief_rows_read": ok.first().map(|s| s.raw_trace.db_brief_rows_read),
                "db_transcript_rows_read": ok.first().map(|s| s.raw_trace.db_transcript_rows_read),
                "db_message_rows_read": ok.first().map(|s| s.raw_trace.db_message_rows_read),
                "db_delivery_summary_headers_scanned": ok.first().map(|s| s.raw_trace.db_delivery_summary_headers_scanned),
                "db_delivery_summary_rows_read": ok.first().map(|s| s.raw_trace.db_delivery_summary_rows_read),
            }
        }),
    }
}

fn format_io_counters(counters: &IoProbeCounters, requests: usize) -> Value {
    let denom = requests.max(1) as f64;
    json!({
        "runtime_db_connection_opens": counters.runtime_db_connection_opens,
        "sql_read_statements": counters.sql_read_statements,
        "sql_read_statements_per_request": (counters.sql_read_statements as f64) / denom,
        "sql_write_statements": counters.sql_write_statements,
        "sql_control_statements": counters.sql_control_statements,
        "sql_control_statements_per_request": (counters.sql_control_statements as f64) / denom,
        "file_open_attempts": counters.file_open_attempts,
        "file_read_attempts": counters.file_read_attempts,
        "directory_read_attempts": counters.directory_read_attempts,
        "file_read_bytes": counters.file_read_bytes,
    })
}

async fn run_case(
    spec: &CaseSpec,
    template: &SeededTemplate,
    settings: &BenchSettings,
    expected_user_home: &Path,
) -> Result<Value> {
    let case_home = tempfile::tempdir().context("creating per-case isolated home")?;
    copy_dir_recursive(&template.path, case_home.path())?;
    let mut io_probe = IoProbe::start();
    let config = load_isolated_config(case_home.path(), expected_user_home)?;
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done")))?;
    let app = router(AppState::for_unix(host.clone()));
    let uri = build_uri(spec);

    ensure!(
        host.try_get_loaded_runtime(AGENT_ID).await.is_none(),
        "fresh host must start without a loaded agent runtime"
    );
    let storage = host.operator_agent_read_storage(AGENT_ID)?;
    let events_before = storage.latest_event_seq()?;

    // 1. First cold-host request (recorded separately, never mixed into steady state).
    io_probe.reset();
    let first_stages_before = attribution::snapshot();
    let first_sample = execute_one_http_request(app.clone(), &uri, spec.branch, 0, 0).await?;
    let first_stages_after = attribution::snapshot();
    let first_io = io_probe.snapshot().counters;
    ensure!(
        first_sample.status == 200 && first_sample.returned_items == spec.expected_returned,
        "case {} first request failed or returned unexpected count: {:?}",
        spec.id,
        first_sample
    );

    // 2. Warmup requests on the same host (excluded from steady-state percentiles).
    for warmup_idx in 0..settings.warmup_requests {
        let warm = execute_one_http_request(app.clone(), &uri, spec.branch, warmup_idx, 0).await?;
        ensure!(
            warm.status == 200 && warm.returned_items == spec.expected_returned,
            "case {} warmup request {} failed: {:?}",
            spec.id,
            warmup_idx,
            warm
        );
    }

    // 3. Steady-state measured requests.
    io_probe.reset();
    let stages_before = attribution::snapshot();
    let pools_before = performance_snapshot().reader_pools;
    let wall_started = Instant::now();

    let samples = if spec.concurrency <= 1 {
        let mut out = Vec::with_capacity(settings.measured_requests);
        for seq in 0..settings.measured_requests {
            out.push(execute_one_http_request(app.clone(), &uri, spec.branch, seq, 0).await?);
        }
        out
    } else {
        let per_worker = settings.measured_requests / spec.concurrency;
        let barrier = Arc::new(Barrier::new(spec.concurrency));
        let mut join_set = tokio::task::JoinSet::new();
        for worker in 0..spec.concurrency {
            let app = app.clone();
            let uri = uri.clone();
            let barrier = barrier.clone();
            let branch = spec.branch;
            join_set.spawn(async move {
                let mut local = Vec::with_capacity(per_worker);
                barrier.wait().await;
                for idx in 0..per_worker {
                    let seq = worker * per_worker + idx;
                    local.push(
                        execute_one_http_request(app.clone(), &uri, branch, seq, worker).await?,
                    );
                }
                Ok::<_, anyhow::Error>(local)
            });
        }
        let mut out = Vec::with_capacity(settings.measured_requests);
        while let Some(joined) = join_set.join_next().await {
            out.extend(joined??);
        }
        out.sort_by_key(|sample| sample.sequence);
        out
    };

    let batch_wall_ms = ns_to_ms(wall_started.elapsed().as_nanos() as u64);
    let stages_after = attribution::snapshot();
    let pools_after = performance_snapshot().reader_pools;
    let steady_io = io_probe.snapshot().counters;

    if spec.branch == BranchKind::DefaultArray {
        ensure!(
            host.try_get_loaded_runtime(AGENT_ID).await.is_none(),
            "default array branch must not wake or load runtime"
        );
        ensure!(
            storage.latest_event_seq()? == events_before && steady_io.sql_write_statements == 0,
            "default array branch must not perform business writes"
        );
    }

    let mut status_distribution = BTreeMap::<String, usize>::new();
    let mut timeout_count = 0usize;
    let mut error_count = 0usize;
    let mut ok_latencies = Vec::with_capacity(samples.len());
    let mut returned_items_set = BTreeMap::<usize, usize>::new();
    let mut response_bytes_set = BTreeMap::<usize, usize>::new();

    for sample in &samples {
        if sample.timed_out {
            timeout_count += 1;
            error_count += 1;
            *status_distribution.entry("timeout".into()).or_default() += 1;
        } else {
            *status_distribution
                .entry(sample.status.to_string())
                .or_default() += 1;
            if sample.status == 200 {
                ok_latencies.push(sample.latency_ns);
                *returned_items_set.entry(sample.returned_items).or_default() += 1;
                *response_bytes_set.entry(sample.response_bytes).or_default() += 1;
            } else {
                error_count += 1;
            }
        }
    }

    ensure!(
        ok_latencies.iter().all(|_| true)
            && samples
                .iter()
                .filter(|s| s.status == 200)
                .all(|s| s.returned_items == spec.expected_returned),
        "case {} returned count mismatch: {:?}",
        spec.id,
        returned_items_set
    );

    ok_latencies.sort_unstable();
    let ge_1500ms = ok_latencies
        .iter()
        .filter(|&&ns| ns >= 1_500_000_000)
        .count();
    let ge_5000ms = ok_latencies
        .iter()
        .filter(|&&ns| ns >= 5_000_000_000)
        .count();

    let per_request_stage_summary = summarize_per_request_stages(spec.branch, &samples);
    let mut slowest = samples.clone();
    slowest.sort_by(|a, b| b.latency_ns.cmp(&a.latency_ns));
    slowest.truncate(3);

    drop(app);
    drop(storage);
    tokio::time::timeout(Duration::from_secs(15), host.shutdown())
        .await
        .context("case host shutdown timed out")??;
    drop(host);
    drop(io_probe);

    Ok(json!({
        "group_id": spec.id,
        "is_main_group": spec.is_main_group,
        "branch": spec.branch,
        "fixture": spec.fixture,
        "uri": uri,
        "concurrency": spec.concurrency,
        "limit": spec.limit,
        "filter": spec.filter_param,
        "warmup_requests": settings.warmup_requests,
        "total_measured_requests": samples.len(),
        "batch_wall_ms": batch_wall_ms,
        "error_count": error_count,
        "timeout_count": timeout_count,
        "status_distribution": status_distribution,
        "returned_items": spec.expected_returned,
        "response_bytes_distribution": response_bytes_set,
        "first_cold_host_request": {
            "status": first_sample.status,
            "latency_ms": first_sample.latency_ms,
            "returned_items": first_sample.returned_items,
            "response_bytes": first_sample.response_bytes,
            "breakdown": first_sample.breakdown,
            "io_probe": format_io_counters(&first_io, 1),
            "stages": diff_stages(&first_stages_before, &first_stages_after, 1),
        },
        "steady_state_200": {
            "count": ok_latencies.len(),
            "percentile_method": "nearest_rank",
            "min_ms": ok_latencies.first().copied().map(ns_to_ms),
            "p50_ms": nearest_rank_percentile(&ok_latencies, 50).map(ns_to_ms),
            "p95_ms": nearest_rank_percentile(&ok_latencies, 95).map(ns_to_ms),
            "max_ms": ok_latencies.last().copied().map(ns_to_ms),
            "ge_1500ms_count": ge_1500ms,
            "ge_5000ms_count": ge_5000ms,
        },
        "per_request_stage_attribution": per_request_stage_summary,
        "steady_state_workload": {
            "io_probe": format_io_counters(&steady_io, samples.len()),
            "ordinary_reader_pool": diff_reader_pool(&pools_before, &pools_after, ReaderPoolRole::Ordinary),
            "preparation_reader_pool": diff_reader_pool(&pools_before, &pools_after, ReaderPoolRole::Preparation),
            "stage_attribution": diff_stages(&stages_before, &stages_after, samples.len()),
            "slowest_3_requests": slowest,
        },
    }))
}

fn command_output(command: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(command).args(args).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn build_case_matrix(concurrency: usize) -> Vec<CaseSpec> {
    vec![
        // 8 Main Groups (limit=50, no filter)
        CaseSpec {
            id: "default_array.small.c1.limit50",
            is_main_group: true,
            is_collection_subset: true,
            branch: BranchKind::DefaultArray,
            fixture: FixtureKind::Small,
            concurrency: 1,
            limit: 50,
            filter_param: None,
            expected_returned: 50,
        },
        CaseSpec {
            id: "default_array.small.c4.limit50",
            is_main_group: true,
            is_collection_subset: false,
            branch: BranchKind::DefaultArray,
            fixture: FixtureKind::Small,
            concurrency,
            limit: 50,
            filter_param: None,
            expected_returned: 50,
        },
        CaseSpec {
            id: "default_array.large.c1.limit50",
            is_main_group: true,
            is_collection_subset: false,
            branch: BranchKind::DefaultArray,
            fixture: FixtureKind::Large,
            concurrency: 1,
            limit: 50,
            filter_param: None,
            expected_returned: 50,
        },
        CaseSpec {
            id: "default_array.large.c4.limit50",
            is_main_group: true,
            is_collection_subset: true,
            branch: BranchKind::DefaultArray,
            fixture: FixtureKind::Large,
            concurrency,
            limit: 50,
            filter_param: None,
            expected_returned: 50,
        },
        CaseSpec {
            id: "format_result.small.c1.limit50",
            is_main_group: true,
            is_collection_subset: true,
            branch: BranchKind::FormatResult,
            fixture: FixtureKind::Small,
            concurrency: 1,
            limit: 50,
            filter_param: None,
            expected_returned: 50,
        },
        CaseSpec {
            id: "format_result.small.c4.limit50",
            is_main_group: true,
            is_collection_subset: false,
            branch: BranchKind::FormatResult,
            fixture: FixtureKind::Small,
            concurrency,
            limit: 50,
            filter_param: None,
            expected_returned: 50,
        },
        CaseSpec {
            id: "format_result.large.c1.limit50",
            is_main_group: true,
            is_collection_subset: false,
            branch: BranchKind::FormatResult,
            fixture: FixtureKind::Large,
            concurrency: 1,
            limit: 50,
            filter_param: None,
            expected_returned: 50,
        },
        CaseSpec {
            id: "format_result.large.c4.limit50",
            is_main_group: true,
            is_collection_subset: true,
            branch: BranchKind::FormatResult,
            fixture: FixtureKind::Large,
            concurrency,
            limit: 50,
            filter_param: None,
            expected_returned: 50,
        },
        // Single-factor controls: filter=completed
        CaseSpec {
            id: "default_array.small.c1.completed50",
            is_main_group: false,
            is_collection_subset: false,
            branch: BranchKind::DefaultArray,
            fixture: FixtureKind::Small,
            concurrency: 1,
            limit: 50,
            filter_param: Some("completed"),
            expected_returned: 50,
        },
        CaseSpec {
            id: "default_array.large.c1.completed50",
            is_main_group: false,
            is_collection_subset: false,
            branch: BranchKind::DefaultArray,
            fixture: FixtureKind::Large,
            concurrency: 1,
            limit: 50,
            filter_param: Some("completed"),
            expected_returned: 50,
        },
        CaseSpec {
            id: "format_result.small.c1.completed50",
            is_main_group: false,
            is_collection_subset: false,
            branch: BranchKind::FormatResult,
            fixture: FixtureKind::Small,
            concurrency: 1,
            limit: 50,
            filter_param: Some("completed"),
            expected_returned: 50,
        },
        CaseSpec {
            id: "format_result.large.c1.completed50",
            is_main_group: false,
            is_collection_subset: false,
            branch: BranchKind::FormatResult,
            fixture: FixtureKind::Large,
            concurrency: 1,
            limit: 50,
            filter_param: Some("completed"),
            expected_returned: 50,
        },
        // Single-factor controls: small limit (limit=5) on large history
        CaseSpec {
            id: "default_array.large.c1.limit5",
            is_main_group: false,
            is_collection_subset: false,
            branch: BranchKind::DefaultArray,
            fixture: FixtureKind::Large,
            concurrency: 1,
            limit: 5,
            filter_param: None,
            expected_returned: 5,
        },
        CaseSpec {
            id: "format_result.large.c1.limit5",
            is_main_group: false,
            is_collection_subset: false,
            branch: BranchKind::FormatResult,
            fixture: FixtureKind::Large,
            concurrency: 1,
            limit: 5,
            filter_param: None,
            expected_returned: 5,
        },
        // Single-factor controls: #2888 unrelated-agent completed items & active waits
        CaseSpec {
            id: "default_array.other_agent_load.c1.limit50",
            is_main_group: false,
            is_collection_subset: false,
            branch: BranchKind::DefaultArray,
            fixture: FixtureKind::SmallWithOtherAgentLoad,
            concurrency: 1,
            limit: 50,
            filter_param: None,
            expected_returned: 50,
        },
        CaseSpec {
            id: "format_result.other_agent_load.c1.limit50",
            is_main_group: false,
            is_collection_subset: false,
            branch: BranchKind::FormatResult,
            fixture: FixtureKind::SmallWithOtherAgentLoad,
            concurrency: 1,
            limit: 50,
            filter_param: None,
            expected_returned: 50,
        },
        // Single-factor control: stopped agent lifecycle state on format=result
        CaseSpec {
            id: "format_result.small_stopped.c1.limit50",
            is_main_group: false,
            is_collection_subset: false,
            branch: BranchKind::FormatResult,
            fixture: FixtureKind::SmallStopped,
            concurrency: 1,
            limit: 50,
            filter_param: None,
            expected_returned: 50,
        },
        // Single-factor controls: single legacy WorkItem with 250 historical
        // delivery summaries + newest empty summary fallback
        CaseSpec {
            id: "format_result.many_item_summaries.c1.completed4",
            is_main_group: false,
            is_collection_subset: false,
            branch: BranchKind::FormatResult,
            fixture: FixtureKind::SmallManyItemSummaries,
            concurrency: 1,
            limit: 4,
            filter_param: Some("completed"),
            expected_returned: 4,
        },
        CaseSpec {
            id: "format_result.many_item_summaries.c1.limit50",
            is_main_group: false,
            is_collection_subset: false,
            branch: BranchKind::FormatResult,
            fixture: FixtureKind::SmallManyItemSummaries,
            concurrency: 1,
            limit: 50,
            filter_param: None,
            expected_returned: 50,
        },
    ]
}

fn main() -> Result<()> {
    let isolated_user_home = isolate_process_home_and_verify()?;
    let expected_user_home = isolated_user_home.path().to_path_buf();
    let settings = BenchSettings::load()?;
    let started_at = Utc::now().to_rfc3339();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(settings.tokio_workers)
        .enable_all()
        .build()
        .context("building multi-thread Tokio runtime for work_items HTTP attribution")?;

    let cases: Vec<CaseSpec> = build_case_matrix(settings.concurrency)
        .into_iter()
        .filter(|spec| settings.selects(spec.id, spec.is_collection_subset))
        .collect();
    ensure!(
        !cases.is_empty(),
        "HOLON_BENCH_FILTER matched no benchmark groups"
    );

    let needs_small = cases.iter().any(|c| c.fixture == FixtureKind::Small);
    let needs_large = cases.iter().any(|c| c.fixture == FixtureKind::Large);
    let needs_other = cases
        .iter()
        .any(|c| c.fixture == FixtureKind::SmallWithOtherAgentLoad);
    let needs_stopped = cases.iter().any(|c| c.fixture == FixtureKind::SmallStopped);
    let needs_many_summaries = cases
        .iter()
        .any(|c| c.fixture == FixtureKind::SmallManyItemSummaries);

    let setup_started = Instant::now();
    let small_tpl = if needs_small {
        Some(runtime.block_on(seed_template(
            &expected_user_home,
            settings.small_completed,
            0,
            0,
            false,
            0,
        ))?)
    } else {
        None
    };
    let large_tpl = if needs_large {
        Some(runtime.block_on(seed_template(
            &expected_user_home,
            settings.large_completed,
            0,
            0,
            false,
            0,
        ))?)
    } else {
        None
    };
    let other_tpl = if needs_other {
        Some(runtime.block_on(seed_template(
            &expected_user_home,
            settings.small_completed,
            settings.large_completed,
            settings.other_waits,
            false,
            0,
        ))?)
    } else {
        None
    };
    let stopped_tpl = if needs_stopped {
        Some(runtime.block_on(seed_template(
            &expected_user_home,
            settings.small_completed,
            0,
            0,
            true,
            0,
        ))?)
    } else {
        None
    };
    let many_summaries_tpl = if needs_many_summaries {
        Some(runtime.block_on(seed_template(
            &expected_user_home,
            settings.small_completed,
            0,
            0,
            false,
            DEFAULT_MANY_ITEM_SUMMARIES,
        ))?)
    } else {
        None
    };
    let setup_wall_ms = ns_to_ms(setup_started.elapsed().as_nanos() as u64);

    let probe_dir = tempfile::tempdir()?;
    let probe_cfg = load_isolated_config(probe_dir.path(), &expected_user_home)?;
    let probe_db = RuntimeDb::open_and_migrate(
        probe_cfg.runtime_db_path(),
        probe_cfg.runtime_db_lock_path(),
    )?;
    let pools_snapshot = performance_snapshot().reader_pools;
    drop(probe_db);
    drop(probe_dir);

    let mut results = Vec::with_capacity(cases.len());
    for spec in &cases {
        let template = match spec.fixture {
            FixtureKind::Small => small_tpl.as_ref().expect("small template seeded"),
            FixtureKind::Large => large_tpl.as_ref().expect("large template seeded"),
            FixtureKind::SmallWithOtherAgentLoad => {
                other_tpl.as_ref().expect("other-agent template seeded")
            }
            FixtureKind::SmallStopped => stopped_tpl.as_ref().expect("stopped template seeded"),
            FixtureKind::SmallManyItemSummaries => many_summaries_tpl
                .as_ref()
                .expect("many-item-summaries template seeded"),
        };
        results.push(runtime.block_on(run_case(spec, template, &settings, &expected_user_home))?);
    }

    let artifact = json!({
        "schema_version": "holon.work-items-http-attribution.v1",
        "benchmark_suite": "work_items_http_attribution",
        "started_at": started_at,
        "environment": {
            "git_revision": command_output("git", &["rev-parse", "HEAD"]),
            "git_dirty": command_output("git", &["status", "--porcelain"]).map(|s| !s.is_empty()),
            "home_isolation_verified": true,
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "logical_cpus": std::thread::available_parallelism().ok().map(usize::from),
            "tokio_worker_threads": settings.tokio_workers,
            "rustc_version": command_output("rustc", &["--version"]),
            "sqlite_version": rusqlite::version(),
            "build_profile": if cfg!(debug_assertions) { "debug" } else { "bench_release" },
            "reader_pool_capacities": pools_snapshot.iter().map(|p| json!({
                "role": p.role,
                "configured_capacity": p.configured_capacity,
            })).collect::<Vec<_>>(),
        },
        "parameters": {
            "fixed_seed": "deterministic-rank-2026-06-15T12:00:00Z",
            "active_set": {
                "open_current_needs_input": 1,
                "open_queued_needs_input": 2,
                "open_waiting_operator": 1,
                "total_non_completed": 4,
            },
            "small_completed": settings.small_completed,
            "large_completed": settings.large_completed,
            "other_agent_waits": settings.other_waits,
            "many_item_summaries_per_selected_item": DEFAULT_MANY_ITEM_SUMMARIES,
            "warmup_requests": settings.warmup_requests,
            "measured_requests": settings.measured_requests,
            "concurrency": settings.concurrency,
            "request_timeout_secs": REQUEST_TIMEOUT_SECS,
            "template_setup_wall_ms": setup_wall_ms,
        },
        "templates": {
            "small": small_tpl.as_ref().map(|t| json!({
                "rows": t.row_verification,
                "sql_diagnostics": t.sql_plan_diagnostics,
            })),
            "large": large_tpl.as_ref().map(|t| json!({
                "rows": t.row_verification,
                "sql_diagnostics": t.sql_plan_diagnostics,
            })),
            "small_with_other_agent_load": other_tpl.as_ref().map(|t| json!({
                "rows": t.row_verification,
                "sql_diagnostics": t.sql_plan_diagnostics,
            })),
            "small_many_item_summaries": many_summaries_tpl.as_ref().map(|t| json!({
                "rows": t.row_verification,
                "sql_diagnostics": t.sql_plan_diagnostics,
            })),
        },
        "stage_hierarchy_note": "per_request_stage_attribution reports exact measured-interval min/mean/p50/p95/max with explicit parent-child nesting (never sum stage p95s). steady_state_workload.stage_attribution reports global holon_observability deltas where process_lifetime_max_ns is an unreset process-lifetime atomic maximum.",
        "results": results,
    });

    println!("{}", serde_json::to_string_pretty(&artifact)?);
    Ok(())
}
