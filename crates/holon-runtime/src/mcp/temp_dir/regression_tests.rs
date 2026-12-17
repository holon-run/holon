use super::*;
use std::collections::HashMap;

#[test]
fn mcp_stdio_temp_dir_keeps_per_installation_isolation() -> Result<()> {
    let home = tempfile::tempdir()?;
    let mut env_a = HashMap::new();
    let mut env_b = HashMap::new();
    configure_stdio(home.path(), "connector-alpha", &mut env_a)?;
    configure_stdio(home.path(), "connector-beta", &mut env_b)?;

    let expected_a = std::path::absolute(home.path())?.join("tmp/connectors/connector-alpha");
    let expected_b = std::path::absolute(home.path())?.join("tmp/connectors/connector-beta");
    assert_eq!(Path::new(&env_a["TMPDIR"]), expected_a);
    assert_eq!(Path::new(&env_b["TMPDIR"]), expected_b);
    assert_ne!(env_a["TMPDIR"], env_b["TMPDIR"]);
    assert!(expected_a.is_dir());
    assert!(expected_b.is_dir());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::symlink_metadata(&expected_a)?.permissions().mode() & 0o7777,
            0o700
        );
        assert_eq!(
            fs::symlink_metadata(&expected_b)?.permissions().mode() & 0o7777,
            0o700
        );
    }
    Ok(())
}
