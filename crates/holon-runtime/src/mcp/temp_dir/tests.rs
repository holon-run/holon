use super::*;
use crate::mcp::schema::remove_installation_cache;

#[test]
fn legacy_ids_use_the_catalog_path_encoding() -> Result<()> {
    let home = tempfile::tempdir()?;
    let mut env = HashMap::new();
    let id = "../../outside";
    configure_stdio(home.path(), id, &mut env)?;
    let managed = home
        .path()
        .join("tmp/connectors")
        .join(installation_component(id));
    assert_eq!(Path::new(&env["TMPDIR"]), managed);
    assert!(managed.is_dir());
    remove_installation_cache(home.path(), id)?;
    remove_installation_cache(home.path(), id)?;
    assert!(!managed.exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn spawn_and_remove_reject_symlinks_at_each_managed_component() -> Result<()> {
    use std::os::unix::fs::symlink;

    for (component, suffix) in ["connectors/example", "example", ""]
        .into_iter()
        .enumerate()
    {
        let home = tempfile::tempdir()?;
        let outside = tempfile::tempdir()?;
        let protected_dir = outside.path().join(suffix);
        fs::create_dir_all(&protected_dir)?;
        let sentinel = protected_dir.join("keep");
        fs::write(&sentinel, "untouched")?;
        let path = &paths(home.path(), "example")[component];
        fs::create_dir_all(path.parent().unwrap())?;
        symlink(outside.path(), path)?;

        assert!(configure_stdio(home.path(), "example", &mut HashMap::new()).is_err());
        assert!(remove_installation_cache(home.path(), "example").is_err());
        assert!(path.symlink_metadata()?.is_symlink());
        assert_eq!(fs::read_to_string(sentinel)?, "untouched");
    }
    Ok(())
}
