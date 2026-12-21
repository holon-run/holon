use super::*;
use crate::{config::StateMemoryLimits, runtime::input_evidence_budget::InputEvidenceBudgetLedger};

fn subscriber(
    gate: &ContextResources,
    paths: &[&str],
) -> Result<(Arc<ContextResourceRegistry>, Arc<Notify>)> {
    let registry = Arc::new(ContextResourceRegistry::new(
        InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?,
    ));
    let notify = Arc::new(Notify::new());
    gate.subscribe(&registry, &notify)?;
    gate.set_paths(&registry, paths.iter().map(PathBuf::from).collect())?;
    Ok((registry, notify))
}

#[tokio::test]
async fn scoped_resource_writers_only_invalidate_and_block_matching_consumers() -> Result<()> {
    let gate = Arc::new(ContextResources::default());
    let (first, _first_notify) =
        subscriber(&gate, &["/agents/first", "/workspace/shared/AGENTS.md"])?;
    let (second, _second_notify) =
        subscriber(&gate, &["/agents/second", "/workspace/other/AGENTS.md"])?;
    let (shared, _shared_notify) =
        subscriber(&gate, &["/agents/shared", "/workspace/shared/AGENTS.md"])?;
    let private = gate.begin_path_write(vec!["/agents/first/notes/file.md".into()])?;
    assert!(gate.ready_for(&first).is_err());
    drop(gate.ready_for(&second)?);
    drop(gate.ready_for(&shared)?);
    assert_eq!(first.generation_for_test()?, 1);
    assert_eq!(second.generation_for_test()?, 0);
    assert_eq!(shared.generation_for_test()?, 0);
    drop(private);
    assert_eq!(first.generation_for_test()?, 2);
    let writer = gate.begin_path_write(vec!["/workspace/shared/subdir/../AGENTS.md".into()])?;
    assert!(gate.ready_for(&first).is_err());
    assert!(gate.ready_for(&shared).is_err());
    drop(gate.ready_for(&second)?);
    let (late, _late_notify) = subscriber(&gate, &["/workspace/shared/AGENTS.md"])?;
    assert!(gate.ready_for(&late).is_err());
    assert!(tokio::time::timeout(
        std::time::Duration::from_millis(20),
        gate.wait_for_writers(&late)
    )
    .await
    .is_err());
    drop(writer);
    gate.wait_for_writers(&late).await?;
    assert_eq!(first.generation_for_test()?, 4);
    assert_eq!(shared.generation_for_test()?, 2);
    assert_eq!(late.generation_for_test()?, 1);
    assert_eq!(second.generation_for_test()?, 0);
    first.close()?;
    drop(gate.begin_path_write(vec!["/agents/first/notes/file.md".into()])?);
    assert_eq!(second.generation_for_test()?, 0);
    gate.begin_close()?;
    assert!(gate.ready_for(&second).is_err());
    assert!(gate.begin_path_write(vec!["/unrelated".into()]).is_err());
    Ok(())
}

#[test]
fn relative_dependencies_match_absolute_writes_from_the_captured_base() -> Result<()> {
    let home = tempfile::tempdir()?;
    let gate = Arc::new(ContextResources::with_base_dir(home.path().to_path_buf()));
    let (peer, _notify) = subscriber(&gate, &["./state/agents/peer"])?;
    let (other, _notify_other) = subscriber(&gate, &["state/agents/other"])?;
    let writer = gate.begin_path_write(vec![home
        .path()
        .join("state/agents/peer/memory/operator.md")])?;
    assert!(gate.ready_for(&peer).is_err());
    drop(gate.ready_for(&other)?);
    assert_eq!(peer.generation_for_test()?, 1);
    drop(writer);
    assert_eq!(peer.generation_for_test()?, 2);
    assert_eq!(other.generation_for_test()?, 0);
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn physical_aliases_fence_shared_missing_targets_until_writer_exit() -> Result<()> {
    let home = tempfile::tempdir()?;
    let base = std::fs::canonicalize(home.path())?;
    let gate = Arc::new(ContextResources::with_base_dir(base.clone()));
    std::fs::create_dir_all(base.join("first/skills"))?;
    std::fs::create_dir_all(base.join("peer/skills"))?;
    // The shared library and its entrypoint do not exist at subscription time.
    for agent in ["first", "peer"] {
        std::os::unix::fs::symlink("../../library/demo", base.join(agent).join("skills/demo"))?;
    }
    let (peer, _notify) = subscriber(&gate, &["peer/skills"])?;
    gate.set_paths(
        &peer,
        gate.resolve_paths(vec!["peer/skills/demo/SKILL.md".into()])?,
    )?;
    let writer = gate.begin_path_write(vec!["first/skills/demo/SKILL.md".into()])?;
    drop(gate.ready_for(&peer)?);
    assert_eq!(peer.generation_for_test()?, 0);
    writer.enter_physical()?;
    assert!(gate.ready_for(&peer).is_err());
    assert_eq!(peer.generation_for_test()?, 1);
    std::fs::create_dir_all(base.join("library/demo"))?;
    std::fs::write(base.join("first/skills/demo/SKILL.md"), "new shared skill")?;
    let (late, _late_notify) = subscriber(&gate, &["library/demo"])?;
    assert!(gate.ready_for(&late).is_err());
    gate.begin_close()?;
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(20), gate.join_writers())
            .await
            .is_err()
    );
    drop(writer);
    gate.join_writers().await?;
    assert_eq!(peer.generation_for_test()?, 2);
    assert_eq!(late.generation_for_test()?, 1);
    Ok(())
}
