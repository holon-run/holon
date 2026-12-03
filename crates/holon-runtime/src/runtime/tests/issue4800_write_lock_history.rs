use super::super::*;
use super::support::*;
use crate::provider::ProviderTurnRequest;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tracing_subscriber::prelude::*;

/// Offline attribution regression test for #4800 (v0.63.0): drives full
/// operator turns through `process_interactive_message` with a stub provider
/// and captures the storage layer's per-write `runtime db write committed`
/// trace events (operation, begin_mode, callback_us, held_write_lock_us,
/// commit_us). With history-sensitive writes split onto DEFERRED attempts,
/// queue claim/settle and tool execution callbacks must hold the SQLite
/// write lock only from their first write statement, not across their
/// read-only preflight prefix.

#[derive(Clone, Debug, Default)]
struct WriteSample {
    operation: String,
    begin_mode: Option<String>,
    callback_us: u128,
    held_write_lock_us: u128,
    commit_us: u128,
    phases: Vec<(String, u128)>,
}

#[derive(Clone, Debug, Default)]
struct StageSample {
    stage: String,
    elapsed_ns: u128,
    rows: u64,
}

#[derive(Default)]
struct CollectorInner {
    samples: Vec<WriteSample>,
    stages: Vec<StageSample>,
    measuring: bool,
}

#[derive(Clone, Default)]
struct WriteCollector(Arc<Mutex<CollectorInner>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for WriteCollector {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _context: tracing_subscriber::layer::Context<'_, S>,
    ) {
        let fields = event.metadata().fields();
        let is_stage = event.metadata().target() == "holon::performance";
        if is_stage {
            let mut grab = FieldGrab::default();
            event.record(&mut grab);
            if let (Some(stage), Some(elapsed_ns)) = (grab.stage.clone(), grab.elapsed_ns) {
                let sample = StageSample {
                    stage,
                    elapsed_ns,
                    rows: grab.stage_rows.unwrap_or(0),
                };
                let mut inner = self.0.lock().unwrap();
                if inner.measuring {
                    inner.stages.push(sample);
                }
            }
            return;
        }
        if fields.field("held_write_lock_us").is_none() || fields.field("operation").is_none() {
            return;
        }
        let mut grab = FieldGrab::default();
        event.record(&mut grab);
        let sample = WriteSample {
            operation: grab.operation.unwrap_or_default(),
            begin_mode: grab.begin_mode,
            callback_us: grab.callback_us.unwrap_or_default(),
            held_write_lock_us: grab.held_write_lock_us.unwrap_or_default(),
            commit_us: grab.commit_us.unwrap_or_default(),
            phases: grab.phases.unwrap_or_default(),
        };
        let mut inner = self.0.lock().unwrap();
        if inner.measuring {
            inner.samples.push(sample);
        }
    }
}

#[derive(Default)]
struct FieldGrab {
    operation: Option<String>,
    begin_mode: Option<String>,
    callback_us: Option<u128>,
    held_write_lock_us: Option<u128>,
    commit_us: Option<u128>,
    phases: Option<Vec<(String, u128)>>,
    stage: Option<String>,
    elapsed_ns: Option<u128>,
    stage_rows: Option<u64>,
}

impl tracing::field::Visit for FieldGrab {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if field.name() == "operation" {
            self.operation = Some(value.to_string());
        } else if field.name() == "begin_mode" {
            self.begin_mode = Some(value.to_string());
        } else if field.name() == "callback_phases_us" {
            self.phases = Some(parse_phases(value));
        } else if field.name() == "stage" {
            self.stage = Some(value.to_string());
        }
    }

    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        let text = format!("{value:?}");
        match field.name() {
            "callback_us" => self.callback_us = text.parse().ok(),
            "held_write_lock_us" => self.held_write_lock_us = text.parse().ok(),
            "commit_us" => self.commit_us = text.parse().ok(),
            "elapsed_ns" => self.elapsed_ns = text.parse().ok(),
            "rows" => self.stage_rows = text.parse().ok(),
            // tracing::field::display records through record_debug with quotes.
            "callback_phases_us" => {
                let trimmed = text.trim_matches('"');
                if !trimmed.is_empty() {
                    self.phases = Some(parse_phases(trimmed));
                }
            }
            _ => {}
        }
    }

    fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
        match field.name() {
            "rows" => self.stage_rows = Some(value),
            "elapsed_ns" => self.elapsed_ns = Some(u128::from(value)),
            _ => {}
        }
    }
}

fn parse_phases(value: &str) -> Vec<(String, u128)> {
    value
        .split(',')
        .filter_map(|entry| {
            let (name, us) = entry.split_once(':')?;
            Some((name.trim().to_string(), us.trim().parse().ok()?))
        })
        .collect()
}

fn median(values: &mut [u128]) -> Option<u128> {
    if values.is_empty() {
        return None;
    }
    values.sort();
    Some(values[values.len() / 2])
}

fn print_stages(stages: &[StageSample]) {
    use std::collections::BTreeMap;
    let mut by_stage: BTreeMap<&str, Vec<u128>> = BTreeMap::new();
    for stage in stages {
        by_stage
            .entry(stage.stage.as_str())
            .or_default()
            .push(stage.elapsed_ns / 1000);
    }
    for (stage, mut values) in by_stage {
        let total: u128 = values.iter().sum();
        if total < 1_000 {
            continue;
        }
        println!(
            "ISSUE4800 stage={stage} n={} us_med={:?} us_total={total} us_max={}",
            values.len(),
            median(&mut values),
            values.iter().copied().max().unwrap_or(0),
        );
    }
}

struct AttributionProvider {
    text: StubProvider,
    emit_tool_once: AtomicBool,
}

#[async_trait]
impl AgentProvider for AttributionProvider {
    async fn complete_turn(&self, request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        let mut response = self.text.complete_turn(request).await?;
        if self.emit_tool_once.swap(false, Ordering::Relaxed) {
            response.blocks = vec![ModelBlock::ToolUse {
                id: "issue4800_tool".into(),
                name: "ExecCommand".into(),
                input: serde_json::json!({ "cmd": "echo attribution" }),
                kind: Default::default(),
                provider_data: None,
            }];
        }
        Ok(response)
    }

    fn configured_model_refs(&self) -> Vec<String> {
        self.text.configured_model_refs()
    }
}

#[tokio::test(flavor = "current_thread")]
async fn issue4800_write_lock_history_attribution() {
    // Include a zero-history baseline and opt in to the largest case.
    let matrix: &[(usize, usize)] = match std::env::var("ISSUE4800_FULL_MATRIX") {
        Ok(value) if value == "1" => &[(0, 3), (200, 3), (1000, 5)],
        _ => &[(0, 3), (200, 3)],
    };
    let collector = WriteCollector::default();
    // Stage events may be emitted from blocking worker threads; a thread-local
    // default subscriber would drop them. This test runs alone in its process.
    tracing::subscriber::set_global_default(tracing_subscriber::registry().with(collector.clone()))
        .expect("global tracing subscriber");

    for &(history_turns, measured_turns) in matrix.iter() {
        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let provider = Arc::new(AttributionProvider {
            text: StubProvider::new("offline attribution reply"),
            emit_tool_once: AtomicBool::new(false),
        });
        let runtime = RuntimeHandle::new(
            "default",
            dir.path().to_path_buf(),
            workspace.path().to_path_buf(),
            "http://127.0.0.1:7878".into(),
            provider.clone(),
            "default".into(),
            context_config(),
        )
        .unwrap();

        for index in 0..history_turns {
            send_operator_turn(&runtime, format!("history filler turn {index}")).await;
        }

        {
            let mut inner = collector.0.lock().unwrap();
            inner.samples.clear();
            inner.stages.clear();
            inner.measuring = true;
        }
        // Keep filler turns unchanged and exercise both tool writes in the
        // measured window at every history size.
        provider.emit_tool_once.store(true, Ordering::Relaxed);
        let measured_started = Instant::now();
        for index in 0..measured_turns {
            send_operator_turn(&runtime, format!("measured turn {index}")).await;
        }
        let measured_wall = measured_started.elapsed();
        let samples = {
            let mut inner = collector.0.lock().unwrap();
            inner.measuring = false;
            std::mem::take(&mut inner.samples)
        };
        {
            let stages = collector.0.lock().unwrap().stages.clone();
            print_stages(&stages);
        }
        issue4800_probe_statements(dir.path(), history_turns);

        let mut by_operation: std::collections::BTreeMap<String, Vec<WriteSample>> =
            Default::default();
        for sample in samples {
            by_operation
                .entry(sample.operation.clone())
                .or_default()
                .push(sample);
        }
        let total_writes: usize = by_operation.values().map(Vec::len).sum();
        println!(
            "ISSUE4800 history_turns={history_turns} measured_turns={measured_turns} wall_ms={} total_writes={total_writes}",
            measured_wall.as_millis(),
        );
        for (operation, group) in &by_operation {
            let mut callbacks: Vec<u128> = group.iter().map(|s| s.callback_us).collect();
            let mut held: Vec<u128> = group.iter().map(|s| s.held_write_lock_us).collect();
            let mut commits: Vec<u128> = group.iter().map(|s| s.commit_us).collect();
            let held_max = group
                .iter()
                .map(|s| s.held_write_lock_us)
                .max()
                .unwrap_or(0);
            println!(
                "ISSUE4800 op={operation} n={} callback_us_med={:?} held_us_med={:?} commit_us_med={:?} held_us_max={held_max} history_turns={history_turns}",
                group.len(),
                median(&mut callbacks),
                median(&mut held),
                median(&mut commits),
            );
        }
        // Per-phase attribution for the operation with the largest callback cost.
        let (heaviest_op, heaviest_group): (String, Vec<WriteSample>) = by_operation
            .iter()
            .max_by_key(|(_, group)| group.iter().map(|s| s.callback_us).sum::<u128>())
            .map(|(op, group)| (op.clone(), group.clone()))
            .unwrap_or_default();
        if !heaviest_group.is_empty() {
            let mut phase_names: Vec<String> = heaviest_group
                .iter()
                .flat_map(|s| s.phases.iter().map(|(name, _)| name.clone()))
                .collect();
            phase_names.sort();
            phase_names.dedup();
            for phase in phase_names {
                let mut values: Vec<u128> = heaviest_group
                    .iter()
                    .filter_map(|s| {
                        s.phases
                            .iter()
                            .find(|(name, _)| *name == phase)
                            .map(|(_, us)| *us)
                    })
                    .collect();
                println!(
                    "ISSUE4800 phase op={heaviest_op} phase={phase} n={} phase_us_med={:?} phase_us_max={}",
                    values.len(),
                    median(&mut values),
                    values.iter().copied().max().unwrap_or(0),
                );
            }
        }
        // #4800 regression: history-sensitive queue and tool writes run
        // DEFERRED, so the SQLite write lock is held only from the first
        // write statement and must not cover the read-only preflight prefix.
        for op in [
            "runtime_db.prepared_input.queue_admit",
            "runtime_db.prepared_input.queue_claim",
            "runtime_db.prepared_input.queue_settle",
            "runtime_db.tool_execution",
            "runtime_db.tool_result",
        ] {
            let group = by_operation.get(op).unwrap_or_else(|| {
                panic!("ISSUE4800 history_turns={history_turns} op={op} has no write samples")
            });
            let non_deferred: Vec<&WriteSample> = group
                .iter()
                .filter(|sample| sample.begin_mode.as_deref() != Some("deferred"))
                .collect();
            assert!(
                non_deferred.is_empty(),
                "ISSUE4800 {op} writes must begin DEFERRED; found {} non-deferred attempts (begin_mode={:?})",
                non_deferred.len(),
                non_deferred.first().and_then(|s| s.begin_mode.clone()),
            );
            // queue_admit/tool_result also begin DEFERRED, but their
            // history-read prefix is short, so the hold/callback ratio check
            // only applies where history reads dominate the callback.
            let history_read_heavy = matches!(
                op,
                "runtime_db.prepared_input.queue_claim"
                    | "runtime_db.prepared_input.queue_settle"
                    | "runtime_db.tool_execution"
            );
            if !history_read_heavy {
                continue;
            }
            let mut held: Vec<u128> = group.iter().map(|s| s.held_write_lock_us).collect();
            let mut callbacks: Vec<u128> = group.iter().map(|s| s.callback_us).collect();
            let held_med = median(&mut held).unwrap_or(0);
            let callback_med = median(&mut callbacks).unwrap_or(0);
            assert!(
                callback_med == 0 || held_med < callback_med,
                "ISSUE4800 {op} write-lock hold must not cover the read-only preflight prefix: held_med={held_med}us callback_med={callback_med}us",
            );
        }
        drop(runtime);
    }
}

/// Read-only statement-level attribution against the synthetic runtime DB.
/// Diagnostic tooling only: no product code is instrumented by this probe.
fn issue4800_probe_statements(data_dir: &std::path::Path, history_turns: usize) {
    use rusqlite::OpenFlags;

    let db_path = data_dir.join(".holon/state/runtime.sqlite");
    let conn = rusqlite::Connection::open_with_flags(
        &db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .expect("open read-only runtime db");
    let agent_id: String = conn
        .query_row("SELECT agent_id FROM wait_conditions LIMIT 1", [], |row| {
            row.get(0)
        })
        .unwrap_or_else(|_| "default".into());
    let latest_turn: String = conn
        .query_row(
            "SELECT turn_id FROM turn_records ORDER BY rowid DESC LIMIT 1",
            [],
            |row| row.get(0),
        )
        .unwrap_or_default();

    for table in [
        "wait_conditions",
        "queue_entries",
        "turn_records",
        "messages",
        "tool_executions",
        "conversation_input_assignments",
        "work_item_continuations",
        "transcript_entries",
        "briefs",
    ] {
        let count: i64 = conn
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap_or(-1);
        println!("ISSUE4800 rows history_turns={history_turns} table={table} count={count}");
        if table == "tool_executions" {
            assert!(
                count > 0,
                "ISSUE4800 history_turns={history_turns} must persist a tool execution, got count={count}",
            );
        }
    }

    let battery: Vec<(&str, &str, Vec<Box<dyn rusqlite::ToSql>>)> = vec![
        (
            "wait_count_sum",
            "SELECT COUNT(*),COALESCE(SUM(length(CAST(payload_json AS BLOB))),0) FROM wait_conditions WHERE agent_id=?1 AND status IN ('active','triggered')",
            vec![Box::new(agent_id.clone())],
        ),
        (
            "wait_pool_materialize",
            "SELECT payload_json FROM wait_conditions WHERE agent_id=?1 AND status IN ('active','triggered') ORDER BY updated_at DESC, created_at DESC, wait_condition_id DESC LIMIT -1",
            vec![Box::new(agent_id.clone())],
        ),
        (
            "queue_entry_count",
            "SELECT (SELECT COUNT(*) FROM queue_entries WHERE agent_id=?1 AND status IN ('queued','interrupted')),EXISTS(SELECT 1 FROM queue_entries WHERE agent_id=?1 AND message_id='nonexistent')",
            vec![Box::new(agent_id.clone())],
        ),
        (
            "tool_deferred_scan",
            "SELECT evidence_id FROM tool_executions WHERE agent_id=?1 AND turn_id=?2 AND json_extract(payload_json,'$.status') IN ('deferred','pending') ORDER BY evidence_id",
            vec![Box::new(agent_id.clone()), Box::new(latest_turn.clone())],
        ),
        (
            "continuation_active_scan",
            "SELECT continuation_id FROM work_item_continuations WHERE agent_id=?1 AND state='active' ORDER BY continuation_id",
            vec![Box::new(agent_id.clone())],
        ),
        (
            "transcript_agent_count",
            "SELECT COUNT(*) FROM transcript_entries WHERE agent_id=?1",
            vec![Box::new(agent_id.clone())],
        ),
        (
            "turn_terminal_extract",
            "SELECT json_extract(payload_json,'$.terminal.kind') FROM turn_records WHERE turn_id=?1",
            vec![Box::new(latest_turn.clone())],
        ),
        (
            "assignment_join",
            "SELECT COALESCE(t.agent_id=?1 AND json_extract(t.payload_json,'$.agent_id')=?1,0),t.turn_id IS NOT ?3 AND json_type(t.payload_json,'$.terminal') IS NOT 'object' FROM conversation_input_assignments a LEFT JOIN turn_records t ON t.turn_id=a.turn_id WHERE a.agent_id=?1 AND a.message_id=(SELECT message_id FROM conversation_input_assignments ORDER BY rowid DESC LIMIT 1)",
            vec![Box::new(agent_id.clone()), Box::new(latest_turn.clone())],
        ),
    ];
    for (name, sql, params) in battery {
        let mut timings_us: Vec<u128> = Vec::new();
        let mut rows_returned: Option<usize> = None;
        for _ in 0..5 {
            let started = std::time::Instant::now();
            let mut statement = match conn.prepare(sql) {
                Ok(statement) => statement,
                Err(error) => {
                    println!("ISSUE4800 stmt history_turns={history_turns} name={name} prepare_error={error}");
                    break;
                }
            };
            let mut counted = 0usize;
            let bound: Vec<&dyn rusqlite::ToSql> =
                params.iter().map(|value| value.as_ref()).collect();
            let mut rows = match statement.query(bound.as_slice()) {
                Ok(rows) => rows,
                Err(error) => {
                    println!("ISSUE4800 stmt history_turns={history_turns} name={name} query_error={error}");
                    break;
                }
            };
            while let Ok(Some(_)) = rows.next() {
                counted += 1;
            }
            timings_us.push(started.elapsed().as_micros());
            rows_returned = Some(counted);
        }
        if !timings_us.is_empty() {
            timings_us.sort();
            println!(
                "ISSUE4800 stmt history_turns={history_turns} name={name} us_med={} rows={:?} runs={}",
                timings_us[timings_us.len() / 2],
                rows_returned,
                timings_us.len()
            );
        }
        let plan: String = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .and_then(|mut statement| {
                let mut rows = statement.query([])?;
                let mut lines = Vec::new();
                while let Some(row) = rows.next()? {
                    let detail: String = row.get(3)?;
                    lines.push(detail);
                }
                Ok(lines.join(" | "))
            })
            .unwrap_or_else(|error| format!("plan_error={error}"));
        println!("ISSUE4800 plan history_turns={history_turns} name={name} plan={plan}");
    }
}

async fn send_operator_turn(runtime: &RuntimeHandle, text: String) {
    let message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text { text },
    );
    runtime
        .process_interactive_message(
            &message,
            LoopControlOptions {
                max_tool_rounds: None,
            },
        )
        .await
        .unwrap();
}
