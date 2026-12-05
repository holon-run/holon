use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

fn recent_tools_fixture(rows: i64) -> Result<Connection> {
    let mut connection = Connection::open_in_memory()?;
    ensure_migration_table(&connection)?;
    for migration in MIGRATIONS {
        apply_migration(&mut connection, migration)?;
    }
    let tx = connection.transaction()?;
    tx.execute_batch(&format!(
        "WITH RECURSIVE history(seq) AS (
           VALUES(1) UNION ALL SELECT seq+1 FROM history WHERE seq<{rows}
         )
         INSERT INTO tool_executions(evidence_id,agent_id,created_at,kind,payload_json)
         SELECT printf('old-%07d',seq),'agent-a',
                '2026-10-01T00:00:00.' || printf('%06d',seq),
                'command','{{}}'
           FROM history;"
    ))?;
    tx.execute_batch(
        "WITH RECURSIVE tools(seq) AS (
           VALUES(0) UNION ALL SELECT seq+1 FROM tools WHERE seq<19
         )
         INSERT INTO tool_executions(
           evidence_id,agent_id,created_at,kind,payload_json,
           identity_incarnation,input_evidence_revision
         ) SELECT printf('tool-%02d',seq),'agent-a',
                  CASE WHEN seq<8 THEN '2026-10-02T00:00:00' ELSE '2026-10-01T12:00:00' END,
                  'command','{}',1,1 FROM tools;
         INSERT INTO tool_executions(
           evidence_id,agent_id,created_at,kind,payload_json,
           identity_incarnation,input_evidence_revision
         ) VALUES
           ('tool-20','agent-a','2026-10-03T00:00:00','command','{}',2,1),
           ('tool-21','agent-b','2026-10-03T00:00:00','command','{}',1,1),
           ('tool-22','agent-a','2026-10-03T00:00:00','command','{}',NULL,NULL);
         DELETE FROM tool_executions WHERE evidence_id IN ('tool-10','tool-14');
         INSERT INTO input_evidence_prune_tombstones(
           agent_id,identity_incarnation,family,record_id,prune_revision
         ) VALUES
           ('agent-a',1,'tool_execution','tool-10',2),
           ('agent-a',1,'tool_execution','tool-14',2),
           ('agent-a',1,'tool_execution','tool-20',2);",
    )?;
    tx.commit()?;
    Ok(connection)
}

#[test]
fn recent_tools_window_work_follows_canonical_scope_index() -> Result<()> {
    let expected = [
        "tool-07", "tool-06", "tool-05", "tool-04", "tool-03", "tool-02", "tool-01", "tool-00",
        "tool-19", "tool-18", "tool-17", "tool-16", "tool-15", "tool-13", "tool-12", "tool-11",
        "tool-09", "tool-08",
    ];
    let window = |connection: &mut Connection,
                  scope: &InputEvidenceScope,
                  limit: usize|
     -> Result<Vec<String>> {
        let tx = connection.transaction()?;
        Ok(qualified_window_keys(
            &tx,
            scope,
            &Binding { seed_id: None },
            &InputWindowSelector::RecentTools,
            limit,
        )?
        .into_iter()
        .map(|key| key.id)
        .collect())
    };

    let mut connection = recent_tools_fixture(20_000)?;
    for limit in [5, 17, 18, 19, 65] {
        assert_eq!(
            window(&mut connection, &scope(), limit)?,
            &expected[..limit.min(expected.len())]
        );
    }
    assert_eq!(
        window(
            &mut connection,
            &InputEvidenceScope {
                identity_incarnation: 2,
                ..scope()
            },
            65
        )?,
        ["tool-20"],
        "an old incarnation's tombstone cannot hide the new incarnation's row"
    );
    assert_eq!(
        window(
            &mut connection,
            &InputEvidenceScope {
                agent_id: "agent-b".into(),
                ..scope()
            },
            65
        )?,
        ["tool-21"],
    );

    // Count VM work instead of wall time: the unowned canonical tail must
    // not be scanned just to pick the scoped window.
    let mut smallest = usize::MAX;
    let mut largest = 0usize;
    for rows in [20_000, 80_000, 320_000] {
        let mut connection = recent_tools_fixture(rows)?;
        for limit in [5, 65] {
            let ticks = Arc::new(AtomicUsize::new(0));
            connection.progress_handler(
                1_000,
                Some({
                    let ticks = ticks.clone();
                    move || {
                        ticks.fetch_add(1, Ordering::Relaxed);
                        false
                    }
                }),
            );
            let keys = window(&mut connection, &scope(), limit);
            connection.progress_handler(0, None::<fn() -> bool>);
            assert_eq!(keys?, &expected[..limit.min(expected.len())]);
            let ticks = ticks.load(Ordering::Relaxed);
            assert!(
                ticks < 10,
                "recent tools window used at least {} VM steps for {rows} canonical rows",
                ticks * 1_000
            );
            smallest = smallest.min(ticks);
            largest = largest.max(ticks);
        }
    }
    assert!(
        largest <= smallest + 1,
        "window VM steps grew with canonical history: {smallest}..{largest}"
    );
    Ok(())
}
