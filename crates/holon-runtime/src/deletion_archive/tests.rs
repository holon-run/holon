use super::*;

fn binding() -> ArchiveBinding {
    ArchiveBinding {
        agent_id: "archive-agent".into(),
        incarnation: 1,
        deletion_id: "delete-test".into(),
    }
}

#[test]
fn explicit_archive_is_sealed_idempotent_and_generation_bound() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let home = dir.path().join("home");
    std::fs::create_dir(&home)?;
    std::fs::write(home.join("memory.md"), "private memory")?;
    let path = dir.path().join("archives/export.tar.gz");
    write_archive(
        &path,
        &home,
        binding(),
        &serde_json::json!({"messages": [1]}),
        &HashSet::new(),
    )?;
    let original = std::fs::read(&path)?;
    write_archive(
        &path,
        &home,
        binding(),
        &serde_json::json!({"messages": [2]}),
        &HashSet::new(),
    )?;
    assert_eq!(std::fs::read(&path)?, original);
    let mut replacement = binding();
    replacement.incarnation = 2;
    assert!(write_archive(
        &path,
        &home,
        replacement,
        &serde_json::json!({}),
        &HashSet::new()
    )
    .is_err());
    Ok(())
}

#[test]
fn corrupt_archive_does_not_get_overwritten_or_remove_source() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let home = dir.path().join("home");
    std::fs::create_dir(&home)?;
    std::fs::write(home.join("memory.md"), "keep me")?;
    let path = dir.path().join("export.tar.gz");
    write_archive(
        &path,
        &home,
        binding(),
        &serde_json::json!({}),
        &HashSet::new(),
    )?;
    let mut bytes = std::fs::read(&path)?;
    bytes.truncate(bytes.len() - 6);
    std::fs::write(&path, &bytes)?;
    assert!(write_archive(
        &path,
        &home,
        binding(),
        &serde_json::json!({}),
        &HashSet::new()
    )
    .is_err());
    assert_eq!(std::fs::read(&path)?, bytes);
    assert_eq!(std::fs::read_to_string(home.join("memory.md"))?, "keep me");
    Ok(())
}

#[test]
fn archive_omits_excluded_pending_artifact_paths() -> Result<()> {
    use flate2::read::GzDecoder;
    use std::io::Read;

    let dir = tempfile::tempdir()?;
    let home = dir.path().join("home");
    std::fs::create_dir_all(home.join("task-output"))?;
    std::fs::write(home.join("work.txt"), "keep me")?;
    std::fs::write(home.join("task-output/gone.log"), "logically deleted")?;
    let path = dir.path().join("export.tar.gz");
    let excluded: HashSet<_> = std::iter::once(PathBuf::from("task-output/gone.log")).collect();
    write_archive(
        &path,
        &home,
        binding(),
        &serde_json::json!({"messages": []}),
        &excluded,
    )?;
    validate_archive(&path, &binding())?;

    let mut names = Vec::new();
    let mut archive = tar::Archive::new(GzDecoder::new(std::fs::File::open(&path)?));
    for entry in archive.entries()? {
        let name = entry?.header().path()?.display().to_string();
        if !name.ends_with('/') {
            names.push(name);
        }
    }
    assert!(
        names.contains(&"agent-home/work.txt".to_string()),
        "surviving file must be archived: {names:?}"
    );
    assert!(
        !names
            .iter()
            .any(|name| name == "agent-home/task-output/gone.log"),
        "excluded path must be omitted: {names:?}"
    );
    assert!(
        names.iter().any(|name| name == "agent-home/task-output"),
        "the excluded file's directory itself is not fenced: {names:?}"
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn archive_does_not_follow_home_symlinks() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let home = dir.path().join("home");
    std::fs::create_dir(&home)?;
    std::os::unix::fs::symlink("/definitely-not-a-readable-source", home.join("link"))?;
    let path = dir.path().join("export.tar.gz");
    write_archive(
        &path,
        &home,
        binding(),
        &serde_json::json!({}),
        &HashSet::new(),
    )?;
    validate_archive(&path, &binding())?;
    Ok(())
}
