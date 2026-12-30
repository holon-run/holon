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
///
/// Timing windows (#6097): `callback_us` ends when the callback returns,
/// while `held_write_lock_us` for an upgraded DEFERRED attempt spans from the
/// first-write mark to commit end and therefore contains `commit_us`. Only
/// `held - commit` of the same event is comparable with `callback_us`.

#[derive(Clone, Debug, Default)]
struct WriteSample {
    operation: String,
    begin_mode: Option<String>,
    /// Database file of the emitting writer; the global subscriber also sees
    /// runtimes of other tests in this process.
    path: Option<String>,
    callback_us: Option<u128>,
    held_write_lock_us: Option<u128>,
    commit_us: Option<u128>,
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
        // Only `runtime db write committed` carries any of the three timings;
        // a partially instrumented one is kept so classification reports the
        // missing field instead of silently dropping the event.
        let is_committed_write = fields.field("callback_us").is_some()
            || fields.field("held_write_lock_us").is_some()
            || fields.field("commit_us").is_some();
        if fields.field("operation").is_none() || !is_committed_write {
            return;
        }
        let mut grab = FieldGrab::default();
        event.record(&mut grab);
        let sample = WriteSample {
            operation: grab.operation.unwrap_or_default(),
            begin_mode: grab.begin_mode,
            path: grab.path,
            callback_us: grab.callback_us,
            held_write_lock_us: grab.held_write_lock_us,
            commit_us: grab.commit_us,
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
    path: Option<String>,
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
        } else if field.name() == "path" {
            self.path = Some(value.to_string());
        } else if field.name() == "callback_phases_us" {
            self.phases = Some(parse_phases(value));
        } else if field.name() == "stage" {
            self.stage = Some(value.to_string());
        }
    }

    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        let text = format!("{value:?}");
        match field.name() {
            "path" => self.path = Some(text.trim_matches('"').to_string()),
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

/// How one committed write attempt relates to the SQLite write lock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WriteHold {
    /// DEFERRED attempt that returned before its first write statement; the
    /// write lock was never held, so no hold/callback ratio applies.
    ReadOnly,
    /// Real write: the lock hold inside the callback, commit time excluded.
    Write {
        callback_us: u128,
        held_us: u128,
        commit_us: u128,
        in_callback_hold_us: u128,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SampleProblem {
    MissingField(&'static str),
    /// `held_write_lock_us` spans first write to commit end and can never be
    /// shorter than `commit_us` on a consistent event.
    Underflow {
        held_us: u128,
        commit_us: u128,
    },
}

/// `callback_us` ends when the callback returns. For an upgraded DEFERRED
/// attempt `held_write_lock_us` runs from the first-write mark to commit end
/// and therefore contains `commit_us`; only `held - commit` of the same event
/// covers the same window as `callback_us`.
fn classify_write(sample: &WriteSample) -> Result<WriteHold, SampleProblem> {
    let callback_us = sample
        .callback_us
        .ok_or(SampleProblem::MissingField("callback_us"))?;
    let held_us = sample
        .held_write_lock_us
        .ok_or(SampleProblem::MissingField("held_write_lock_us"))?;
    let commit_us = sample
        .commit_us
        .ok_or(SampleProblem::MissingField("commit_us"))?;
    if held_us == 0 {
        return Ok(WriteHold::ReadOnly);
    }
    let in_callback_hold_us = held_us
        .checked_sub(commit_us)
        .ok_or(SampleProblem::Underflow { held_us, commit_us })?;
    Ok(WriteHold::Write {
        callback_us,
        held_us,
        commit_us,
        in_callback_hold_us,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct HoldVerdict {
    valid_writes: usize,
    read_only: usize,
    /// Raw medians over the valid write samples, reported for diagnosis only.
    held_us_med: u128,
    commit_us_med: u128,
    callback_us_med: u128,
    in_callback_hold_us_med: u128,
}

impl HoldVerdict {
    /// #4800 guard: the in-callback lock hold must stay strictly shorter than
    /// the callback, i.e. the read-only preflight ran without the lock.
    fn passes(&self) -> bool {
        self.in_callback_hold_us_med < self.callback_us_med
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HoldEvaluationError {
    /// A group without a single real write cannot pass the ratio check.
    NoValidWrites {
        read_only: usize,
    },
    Problem(SampleProblem),
}

/// Pair `held - commit` per event first, then take the median; subtracting
/// column medians mixes different events and can hide a full-callback hold.
fn evaluate_holds(group: &[WriteSample]) -> Result<HoldVerdict, HoldEvaluationError> {
    let mut callbacks: Vec<u128> = Vec::new();
    let mut held: Vec<u128> = Vec::new();
    let mut commits: Vec<u128> = Vec::new();
    let mut in_callback_holds: Vec<u128> = Vec::new();
    let mut read_only = 0usize;
    for sample in group {
        match classify_write(sample).map_err(HoldEvaluationError::Problem)? {
            WriteHold::ReadOnly => read_only += 1,
            WriteHold::Write {
                callback_us,
                held_us,
                commit_us,
                in_callback_hold_us,
            } => {
                callbacks.push(callback_us);
                held.push(held_us);
                commits.push(commit_us);
                in_callback_holds.push(in_callback_hold_us);
            }
        }
    }
    // Every column holds values from the same valid write events; only the
    // per-event difference is paired, the raw medians are diagnostic.
    let mut raw_held = held;
    let mut raw_commits = commits;
    let callback_us_med =
        median(&mut callbacks).ok_or(HoldEvaluationError::NoValidWrites { read_only })?;
    let in_callback_hold_us_med =
        median(&mut in_callback_holds).ok_or(HoldEvaluationError::NoValidWrites { read_only })?;
    Ok(HoldVerdict {
        valid_writes: raw_held.len(),
        read_only,
        held_us_med: median(&mut raw_held).unwrap_or_default(),
        commit_us_med: median(&mut raw_commits).unwrap_or_default(),
        callback_us_med,
        in_callback_hold_us_med,
    })
}

/// The pre-#6097 assertion over the medians it would have computed, kept only
/// to report how it judged the same samples.
fn legacy_passes(held_us_med: u128, callback_us_med: u128) -> bool {
    callback_us_med == 0 || held_us_med < callback_us_med
}

/// The pre-#6097 assertion over the whole group, with its missing-as-zero
/// defaults, kept only to report the old verdict on the same samples.
fn legacy_hold_verdict(group: &[WriteSample]) -> Option<(u128, u128)> {
    let mut held: Vec<u128> = group
        .iter()
        .map(|s| s.held_write_lock_us.unwrap_or_default())
        .collect();
    let mut callbacks: Vec<u128> = group
        .iter()
        .map(|s| s.callback_us.unwrap_or_default())
        .collect();
    Some((median(&mut held)?, median(&mut callbacks)?))
}

fn deferred_sample(callback_us: u128, held_us: u128, commit_us: u128) -> WriteSample {
    WriteSample {
        operation: "runtime_db.tool_execution".into(),
        begin_mode: Some("deferred".into()),
        path: None,
        callback_us: Some(callback_us),
        held_write_lock_us: Some(held_us),
        commit_us: Some(commit_us),
        phases: Vec::new(),
    }
}

/// Column medians subtracted after the fact: the shortcut #6097 forbids.
fn column_median_difference(group: &[WriteSample]) -> u128 {
    let mut held: Vec<u128> = group.iter().filter_map(|s| s.held_write_lock_us).collect();
    let mut commits: Vec<u128> = group.iter().filter_map(|s| s.commit_us).collect();
    median(&mut held)
        .unwrap_or_default()
        .saturating_sub(median(&mut commits).unwrap_or_default())
}

#[test]
fn issue4800_slow_commit_keeps_the_hold_check_passing() {
    // lib-a run 52628712363 counted a 17.2 ms commit inside the hold. The
    // commit follows the callback, so it extends `held` but not `callback`.
    const CALLBACK_US: u128 = 6589;
    const IN_CALLBACK_HOLD_US: u128 = 5951;
    const SLOW_COMMIT_US: u128 = 17226;
    const FAST_COMMIT_US: u128 = 400;
    let slow = deferred_sample(
        CALLBACK_US,
        IN_CALLBACK_HOLD_US + SLOW_COMMIT_US,
        SLOW_COMMIT_US,
    );
    let fast = deferred_sample(
        CALLBACK_US,
        IN_CALLBACK_HOLD_US + FAST_COMMIT_US,
        FAST_COMMIT_US,
    );
    for sample in [&slow, &fast] {
        let verdict = evaluate_holds(std::slice::from_ref(sample)).expect("valid write sample");
        assert_eq!(verdict.in_callback_hold_us_med, IN_CALLBACK_HOLD_US);
        assert!(
            verdict.passes(),
            "held_us={:?} commit_us={:?}: the commit stays outside the compared hold",
            sample.held_write_lock_us,
            sample.commit_us
        );
    }
    // The old assertion judged the raw hold, so only the commit time told the
    // CI failure apart from a passing sample.
    let (legacy_held_med, legacy_callback_med) =
        legacy_hold_verdict(std::slice::from_ref(&slow)).expect("legacy medians");
    assert_eq!((legacy_held_med, legacy_callback_med), (23177, CALLBACK_US));
    assert!(
        !legacy_passes(legacy_held_med, legacy_callback_med),
        "the old assertion rejected the slow commit"
    );
    assert!(
        legacy_passes(IN_CALLBACK_HOLD_US + FAST_COMMIT_US, CALLBACK_US),
        "the old assertion accepted the same hold with a fast commit"
    );
}

#[test]
fn issue4800_hold_covering_the_whole_callback_fails() {
    // Lock taken when the callback starts: the hold equals the callback.
    for commit_us in [17226, 40] {
        let group = vec![deferred_sample(6589, 6589 + commit_us, commit_us)];
        let verdict = evaluate_holds(&group).expect("valid write sample");
        assert_eq!(verdict.in_callback_hold_us_med, 6589);
        assert!(
            !verdict.passes(),
            "commit_us={commit_us} must not rescue the verdict"
        );
    }
}

#[test]
fn issue4800_paired_holds_are_not_median_subtraction() {
    // Half the samples hold the lock for their whole callback. Column
    // medians come from different events (1010 - 90 = 920 < 1000) and hide
    // it; pairing per event fails (upper median of [10, 10, 1000, 1000]).
    let group = vec![
        deferred_sample(1000, 1010, 10),
        deferred_sample(1000, 1010, 10),
        deferred_sample(1000, 100, 90),
        deferred_sample(1000, 100, 90),
    ];
    assert_eq!(column_median_difference(&group), 920);
    let verdict = evaluate_holds(&group).expect("valid write samples");
    assert_eq!(verdict.in_callback_hold_us_med, 1000);
    assert!(
        !verdict.passes(),
        "a full-callback hold must fail the paired check"
    );
}

#[test]
fn issue4800_invalid_samples_cannot_pass() {
    // Only read-only attempts: no real write to judge.
    let read_only = vec![deferred_sample(500, 0, 100)];
    assert_eq!(
        evaluate_holds(&read_only),
        Err(HoldEvaluationError::NoValidWrites { read_only: 1 })
    );
    // Read-only attempts are reported but do not dilute a real write.
    let mixed = vec![deferred_sample(500, 0, 100), deferred_sample(1000, 110, 10)];
    let verdict = evaluate_holds(&mixed).expect("one real write");
    assert_eq!((verdict.valid_writes, verdict.read_only), (1, 1));
    assert!(verdict.passes());
    // A real write that holds the lock for its whole callback still fails
    // when read-only attempts outnumber it: counted as zero holds they would
    // pull the old median down and hide it.
    let mut diluted = vec![deferred_sample(500, 0, 100); 3];
    diluted.push(deferred_sample(1000, 1010, 10));
    let verdict = evaluate_holds(&diluted).expect("one real write");
    assert_eq!((verdict.valid_writes, verdict.read_only), (1, 3));
    assert!(
        !verdict.passes(),
        "the full-callback hold must stay visible"
    );
    let (legacy_held_med, legacy_callback_med) =
        legacy_hold_verdict(&diluted).expect("legacy medians");
    assert!(
        legacy_passes(legacy_held_med, legacy_callback_med),
        "the old medians {legacy_held_med}us/{legacy_callback_med}us hid the hold"
    );
    // Missing fields are not zero.
    let mut missing = deferred_sample(1000, 1010, 10);
    missing.commit_us = None;
    assert_eq!(
        evaluate_holds(&[missing]),
        Err(HoldEvaluationError::Problem(SampleProblem::MissingField(
            "commit_us"
        )))
    );
    // An underflow is an inconsistent event, not a zero hold.
    let underflow = vec![deferred_sample(1000, 10, 20)];
    assert_eq!(
        evaluate_holds(&underflow),
        Err(HoldEvaluationError::Problem(SampleProblem::Underflow {
            held_us: 10,
            commit_us: 20
        }))
    );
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
        let db_path = dir.path().join(".holon/state/runtime.sqlite");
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

        // The global subscriber sees every runtime in this process. Only the
        // writes of this test's own database describe its lock history; other
        // lib-a tests may run on the second test thread inside the window.
        let mut own_samples: Vec<WriteSample> = Vec::new();
        let mut foreign_by_operation: std::collections::BTreeMap<String, usize> =
            Default::default();
        let mut foreign_paths: std::collections::BTreeSet<String> = Default::default();
        for sample in samples {
            if sample.path.as_deref() == db_path.to_str() {
                own_samples.push(sample);
            } else {
                *foreign_by_operation
                    .entry(sample.operation.clone())
                    .or_default() += 1;
                foreign_paths.insert(sample.path.clone().unwrap_or_default());
            }
        }
        println!(
            "ISSUE4800 history_turns={history_turns} db={} own_writes={} foreign_writes={} foreign_databases={} foreign_by_operation={foreign_by_operation:?}",
            db_path.display(),
            own_samples.len(),
            foreign_by_operation.values().sum::<usize>(),
            foreign_paths.len(),
        );
        let mut by_operation: std::collections::BTreeMap<String, Vec<WriteSample>> =
            Default::default();
        for sample in own_samples {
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
            let mut callbacks: Vec<u128> = group.iter().filter_map(|s| s.callback_us).collect();
            let mut held: Vec<u128> = group.iter().filter_map(|s| s.held_write_lock_us).collect();
            let mut commits: Vec<u128> = group.iter().filter_map(|s| s.commit_us).collect();
            let held_max = group
                .iter()
                .filter_map(|s| s.held_write_lock_us)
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
            .max_by_key(|(_, group)| group.iter().filter_map(|s| s.callback_us).sum::<u128>())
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
            let verdict = evaluate_holds(group).unwrap_or_else(|error| {
                panic!(
                    "ISSUE4800 history_turns={history_turns} {op} hold samples cannot be judged: {error:?}"
                )
            });
            let (legacy_held_med, legacy_callback_med) =
                legacy_hold_verdict(group).unwrap_or_default();
            let legacy_verdict = legacy_passes(legacy_held_med, legacy_callback_med);
            println!(
                "ISSUE4800 verdict history_turns={history_turns} op={op} n={} valid_writes={} read_only={} callback_us_med={} held_us_med={} commit_us_med={} in_callback_hold_us_med={} legacy_held_us_med={legacy_held_med} legacy_callback_us_med={legacy_callback_med} legacy_passes={} passes={}",
                group.len(),
                verdict.valid_writes,
                verdict.read_only,
                verdict.callback_us_med,
                verdict.held_us_med,
                verdict.commit_us_med,
                verdict.in_callback_hold_us_med,
                legacy_verdict,
                verdict.passes(),
            );
            for sample in group {
                let WriteHold::Write {
                    callback_us,
                    held_us,
                    commit_us,
                    in_callback_hold_us,
                } = classify_write(sample).expect("already judged sample")
                else {
                    continue;
                };
                println!(
                    "ISSUE4800 sample history_turns={history_turns} op={op} callback_us={callback_us} held_us={held_us} commit_us={commit_us} in_callback_hold_us={in_callback_hold_us}"
                );
            }
            assert!(
                verdict.passes(),
                "ISSUE4800 {op} write-lock hold must not cover the read-only preflight prefix: in_callback_hold_us_med={}us callback_us_med={}us (raw held_us_med={}us commit_us_med={}us)",
                verdict.in_callback_hold_us_med,
                verdict.callback_us_med,
                verdict.held_us_med,
                verdict.commit_us_med,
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
