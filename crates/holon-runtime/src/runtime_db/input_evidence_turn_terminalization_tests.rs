//! A terminal Turn stays readable through its canonical owner and version after reopen.
use super::*;
use holon_domain::{TurnTerminalKind, TurnTerminalSummary};

#[test]
fn terminal_turn_remains_owned_at_the_committed_revision_after_reopen() -> Result<()> {
    for kind in [TurnTerminalKind::Completed, TurnTerminalKind::Interrupted] {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("runtime.sqlite");
        let lock = directory.path().join("runtime.lock");
        let db = RuntimeDb::open_and_migrate(&path, &lock)?;
        let scope = scope();
        let key = Key::new(Family::Turn, "terminal-turn");
        let mut turn = TurnRecord::new("agent-a", &key.id, 1);
        let started_revision = db.transaction(|tx| {
            upsert_agent_identity_tx(tx, &identity())?;
            upsert_agent_state_tx(tx, &AgentState::new("agent-a"))?;
            upsert_turn_record_tx(tx, &turn)?;
            register_committed_input_evidence_tx(
                tx,
                &scope,
                &[CanonicalInputEvidence::Turn(turn.clone())],
            )?;
            canonical_input::revision_on(tx, &scope, &key)?.context("started Turn revision")
        })?;

        turn.terminal = Some(TurnTerminalSummary {
            kind,
            reason: None,
            no_brief_reason: None,
            completed_at: turn.created_at,
            duration_ms: 42,
        });
        let finished_revision = db.transaction(|tx| {
            upsert_turn_record_tx(tx, &turn)?;
            register_committed_input_evidence_tx(
                tx,
                &scope,
                &[CanonicalInputEvidence::Turn(turn.clone())],
            )?;
            canonical_input::revision_on(tx, &scope, &key)?.context("terminal Turn revision")
        })?;
        assert!(finished_revision > started_revision);
        drop(db);

        let reopened = RuntimeDb::open_and_migrate(&path, &lock)?;
        let mut wanted = request(InputWindowSelector::RecentBriefs, 0);
        wanted.windows.clear();
        wanted.mandatory_roots.insert(key.clone());
        reopened.transaction(|tx| {
            let captured = current(load_input_evidence_snapshot_tx(tx, &scope, &wanted)?)
                .resident
                .capture()?;
            let actual = captured.lookup(&key)?.context("terminal Turn missing")?;
            let PreparedInputEvidence::Turn(actual_turn) = &actual.record else {
                panic!("expected a Turn");
            };
            assert_eq!(
                actual_turn.terminal.as_ref().map(|terminal| terminal.kind),
                Some(kind)
            );
            assert_eq!(actual.locator.revision, finished_revision);
            let other = InputEvidenceScope {
                identity_incarnation: 2,
                ..scope.clone()
            };
            assert_eq!(canonical_input::revision_on(tx, &other, &key)?, None);
            Ok(())
        })?;
    }
    Ok(())
}
