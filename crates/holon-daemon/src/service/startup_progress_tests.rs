use super::*;

fn tracker() -> RuntimeStartupProgressTracker {
    RuntimeStartupProgressTracker::new(RuntimeStartupPhase::Starting)
}

#[test]
fn tracker_reports_phase_transitions_and_elapsed_time() {
    let tracker = tracker();
    let started = tracker.snapshot();
    assert_eq!(started.phase, RuntimeStartupPhase::Starting);
    assert_eq!(started.progress, RuntimeStartupProgressCounts::default());

    tracker.set_phase(RuntimeStartupPhase::Reconciling);
    let reconciling = tracker.snapshot();
    assert_eq!(reconciling.phase, RuntimeStartupPhase::Reconciling);
    // `elapsed_ms` is tracked from tracker creation across phases.
    assert!(reconciling.elapsed_ms >= started.elapsed_ms);

    tracker.set_phase(RuntimeStartupPhase::PreparingDefaultAgent);
    assert_eq!(
        tracker.snapshot().phase,
        RuntimeStartupPhase::PreparingDefaultAgent
    );
}

#[test]
fn tracker_ready_is_terminal() {
    let tracker = tracker();
    tracker.set_phase(RuntimeStartupPhase::Ready);
    // A late recovery counter or phase update must not reopen startup.
    tracker.set_phase(RuntimeStartupPhase::Reconciling);
    assert_eq!(tracker.snapshot().phase, RuntimeStartupPhase::Ready);
}

#[test]
fn tracker_derives_pending_from_candidate_and_terminal_counts() {
    let tracker = tracker();
    tracker.note_recovery_candidates(6);
    assert_eq!(tracker.snapshot().progress.pending, 6);

    tracker.note_recovery_completed();
    tracker.note_recovery_completed();
    tracker.note_recovery_skipped();
    let snapshot = tracker.snapshot();
    assert_eq!(snapshot.progress.candidates, 6);
    assert_eq!(snapshot.progress.completed, 2);
    assert_eq!(snapshot.progress.skipped, 1);
    assert_eq!(snapshot.progress.pending, 3);

    tracker.note_recovery_quarantined();
    tracker.note_recovery_failed();
    assert_eq!(tracker.snapshot().progress.pending, 1);

    // Never underflow when more terminal counters than candidates arrive.
    tracker.note_recovery_completed();
    tracker.note_recovery_completed();
    assert_eq!(tracker.snapshot().progress.pending, 0);
}
