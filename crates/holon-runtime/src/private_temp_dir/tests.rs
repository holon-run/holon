use super::*;

#[cfg(unix)]
struct RestoreModeGuard {
    path: PathBuf,
    mode: u32,
}

#[cfg(unix)]
impl Drop for RestoreModeGuard {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&self.path, fs::Permissions::from_mode(self.mode));
    }
}

#[test]
fn prepare_creates_missing_dir_and_tightens_permissions_on_unix() -> Result<()> {
    let agent_home = tempfile::tempdir()?;
    let tmp = agent_home.path().join("tmp");
    assert!(!tmp.exists());

    let prepared = prepare_agent_temp_dir(agent_home.path())?;
    let expected = std::path::absolute(agent_home.path())?.join("tmp");
    assert_eq!(Path::new(&prepared), expected);
    assert!(tmp.is_dir());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::symlink_metadata(&tmp)?.permissions().mode() & 0o7777,
            0o700
        );

        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755))?;
        assert_eq!(
            fs::symlink_metadata(&tmp)?.permissions().mode() & 0o7777,
            0o755
        );

        let prepared_again = prepare_agent_temp_dir(agent_home.path())?;
        assert_eq!(Path::new(&prepared_again), expected);
        assert_eq!(
            fs::symlink_metadata(&tmp)?.permissions().mode() & 0o7777,
            0o700
        );
    }
    Ok(())
}

#[test]
fn prepare_rejects_regular_file_at_tmp() -> Result<()> {
    let agent_home = tempfile::tempdir()?;
    let tmp = agent_home.path().join("tmp");
    fs::write(&tmp, "not a directory")?;

    let err = prepare_agent_temp_dir(agent_home.path()).unwrap_err();
    let msg = format!("{err:#}");
    assert!(
        msg.contains("not a real directory"),
        "expected diagnostic non-directory error, got: {msg}"
    );
    assert_eq!(fs::read_to_string(&tmp)?, "not a directory");
    Ok(())
}

#[cfg(unix)]
#[test]
fn prepare_rejects_symlink_without_mutating_target_content_or_permissions() -> Result<()> {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let agent_home = tempfile::tempdir()?;
    let outside = tempfile::tempdir()?;
    fs::set_permissions(outside.path(), fs::Permissions::from_mode(0o755))?;
    let sentinel = outside.path().join("keep");
    fs::write(&sentinel, "untouched")?;

    let tmp = agent_home.path().join("tmp");
    symlink(outside.path(), &tmp)?;

    let err = prepare_agent_temp_dir(agent_home.path()).unwrap_err();
    let msg = format!("{err:#}");
    assert!(
        msg.contains("symlink"),
        "expected diagnostic symlink error, got: {msg}"
    );
    assert!(tmp.symlink_metadata()?.is_symlink());
    assert_eq!(fs::read_to_string(&sentinel)?, "untouched");
    assert_eq!(
        fs::symlink_metadata(outside.path())?.permissions().mode() & 0o7777,
        0o755,
        "symlink target permissions must remain unchanged"
    );
    Ok(())
}

#[cfg(windows)]
#[test]
fn prepare_rejects_windows_directory_junction_without_mutating_target() -> Result<()> {
    let agent_home = tempfile::tempdir()?;
    let outside = tempfile::tempdir()?;
    let sentinel = outside.path().join("keep");
    fs::write(&sentinel, "untouched")?;

    let tmp = agent_home.path().join("tmp");
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&tmp)
        .arg(outside.path())
        .status()?;
    assert!(status.success(), "failed to create directory junction");

    let err = prepare_agent_temp_dir(agent_home.path()).unwrap_err();
    let msg = format!("{err:#}");
    assert!(
        msg.contains("reparse point") || msg.contains("symlink"),
        "expected reparse point rejection, got: {msg}"
    );
    assert_eq!(fs::read_to_string(&sentinel)?, "untouched");
    Ok(())
}

#[cfg(unix)]
#[test]
fn prepare_rejects_uncreatable_or_untightenable_directory() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    // Missing parent always fails even as root.
    let missing_root = tempfile::tempdir()?;
    let nonexistent_home = missing_root.path().join("missing-agent-home");
    let err = prepare_agent_temp_dir(&nonexistent_home).unwrap_err();
    assert!(
        format!("{err:#}").contains("create agent temp directory"),
        "expected create error for missing agent_home, got: {err:#}"
    );

    if unsafe { libc::geteuid() } == 0 {
        return Ok(());
    }

    // Cannot create when agent_home is read-only.
    let readonly_home = tempfile::tempdir()?;
    fs::set_permissions(readonly_home.path(), fs::Permissions::from_mode(0o500))?;
    let _restore_home = RestoreModeGuard {
        path: readonly_home.path().to_path_buf(),
        mode: 0o700,
    };
    let err = prepare_agent_temp_dir(readonly_home.path()).unwrap_err();
    assert!(
        format!("{err:#}").contains("create agent temp directory"),
        "expected permission failure when creating tmp, got: {err:#}"
    );
    assert!(!readonly_home.path().join("tmp").exists());

    // Cannot open/tighten when existing tmp has mode 0000 (not 0700 and unreadable).
    let locked_home = tempfile::tempdir()?;
    let locked_tmp = locked_home.path().join("tmp");
    fs::create_dir(&locked_tmp)?;
    fs::set_permissions(&locked_tmp, fs::Permissions::from_mode(0o000))?;
    let _restore_tmp = RestoreModeGuard {
        path: locked_tmp.clone(),
        mode: 0o700,
    };
    let err = prepare_agent_temp_dir(locked_home.path()).unwrap_err();
    assert!(
        format!("{err:#}").contains("open agent temp directory"),
        "expected failure when tightening unreadable tmp, got: {err:#}"
    );
    Ok(())
}

#[test]
fn inject_handles_unix_and_windows_case_insensitive_partial_and_full_overrides() -> Result<()> {
    let agent_home = tempfile::tempdir()?;
    let expected = std::path::absolute(agent_home.path())?.join("tmp");
    let expected_str = expected.to_str().unwrap().to_owned();

    // Unix: injects TMPDIR only; lowercase `tmpdir` does not suppress `TMPDIR`.
    let mut unix_env = vec![("tmpdir".to_string(), "/lower".to_string())];
    inject_agent_temp_env_for_platform(agent_home.path(), &mut unix_env, false)?;
    assert!(unix_env
        .iter()
        .any(|(k, v)| k == "TMPDIR" && v == &expected_str));
    assert!(!unix_env.iter().any(|(k, _)| k == "TMP" || k == "TEMP"));

    // Unix: explicit TMPDIR skips injection and does not touch explicit dir or agent tmp.
    let untouched_home = tempfile::tempdir()?;
    let explicit_missing = untouched_home.path().join("explicit-not-created");
    let mut explicit_unix = vec![(
        "TMPDIR".to_string(),
        explicit_missing.to_string_lossy().into_owned(),
    )];
    inject_agent_temp_env_for_platform(untouched_home.path(), &mut explicit_unix, false)?;
    assert_eq!(explicit_unix.len(), 1);
    assert!(!untouched_home.path().join("tmp").exists());
    assert!(!explicit_missing.exists());

    // Windows: mixed-case partial override (`Temp`) leaves `Temp` intact and injects only `TMPDIR` and `TMP`.
    let mut win_partial = vec![("Temp".to_string(), r"C:\ShortTemp".to_string())];
    inject_agent_temp_env_for_platform(agent_home.path(), &mut win_partial, true)?;
    assert_eq!(
        win_partial
            .iter()
            .find(|(k, _)| k == "Temp")
            .map(|(_, v)| v.as_str()),
        Some(r"C:\ShortTemp")
    );
    assert_eq!(
        win_partial
            .iter()
            .find(|(k, _)| k == "TMPDIR")
            .map(|(_, v)| v.as_str()),
        Some(expected_str.as_str())
    );
    assert_eq!(
        win_partial
            .iter()
            .find(|(k, _)| k == "TMP")
            .map(|(_, v)| v.as_str()),
        Some(expected_str.as_str())
    );
    assert!(!win_partial.iter().any(|(k, _)| k == "TEMP"));

    // Windows: all three keys provided in mixed case -> skips injection & touches nothing.
    let untouched_win_home = tempfile::tempdir()?;
    let mut win_full = vec![
        ("tmpdir".to_string(), r"C:\A".to_string()),
        ("Tmp".to_string(), r"C:\B".to_string()),
        ("TEMP".to_string(), r"C:\C".to_string()),
    ];
    inject_agent_temp_env_for_platform(untouched_win_home.path(), &mut win_full, true)?;
    assert_eq!(win_full.len(), 3);
    assert!(!untouched_win_home.path().join("tmp").exists());
    Ok(())
}

#[test]
fn prepare_keeps_valid_long_path_verbatim_without_fallback() -> Result<()> {
    let root = tempfile::tempdir()?;
    let long_home = root
        .path()
        .join("agent-with-deliberately-long-name-segment-one")
        .join("agent-with-deliberately-long-name-segment-two")
        .join("agent-with-deliberately-long-name-segment-three");
    fs::create_dir_all(&long_home)?;
    let expected = std::path::absolute(&long_home)?.join("tmp");
    assert!(
        expected.to_string_lossy().len() > 110,
        "test path must exceed Unix SUN_LEN (104/108 bytes): {}",
        expected.display()
    );

    let prepared = prepare_agent_temp_dir(&long_home)?;
    assert_eq!(Path::new(&prepared), expected);
    assert!(expected.is_dir());
    Ok(())
}
