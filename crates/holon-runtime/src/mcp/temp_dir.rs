use super::schema::installation_component;
use crate::private_temp_dir::{
    create_private_directory, directory_metadata, inject_temp_env_map_for_platform,
};
use anyhow::{Context, Result};
use std::{
    collections::HashMap,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

const CONNECTOR_TEMP_LABEL: &str = "connector temp directory";

fn paths(home: &Path, id: &str) -> [PathBuf; 3] {
    // Keep temp files outside the catalog tree: sync atomically replaces that tree.
    let tmp = home.join("tmp");
    let connectors = tmp.join("connectors");
    let installation = connectors.join(installation_component(id));
    [tmp, connectors, installation]
}

pub(crate) fn connector_dir(home: &Path, id: &str) -> PathBuf {
    paths(home, id)[2].clone()
}

pub(super) fn configure_stdio(
    home: &Path,
    id: &str,
    env: &mut HashMap<String, String>,
) -> Result<()> {
    let [tmp, connectors, installation] = paths(&std::path::absolute(home)?, id);
    let value = installation
        .to_str()
        .context("connector temp directory path must be valid UTF-8")?;
    for path in [&tmp, &connectors, &installation] {
        create_private_directory(path, CONNECTOR_TEMP_LABEL)?;
    }

    inject_temp_env_map_for_platform(env, value, cfg!(windows));
    Ok(())
}

pub(super) fn remove(home: &Path, id: &str) -> Result<()> {
    let [tmp, connectors, installation] = paths(home, id);
    for path in [&tmp, &connectors, &installation] {
        if directory_metadata(path, CONNECTOR_TEMP_LABEL)?.is_none() {
            return Ok(());
        }
    }
    match fs::remove_dir_all(&installation) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => {
            Err(error).with_context(|| format!("remove connector temp directory {installation:?}"))
        }
    }
}

#[cfg(all(test, holon_lib_test_shard = "d"))]
mod tests {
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
}

#[cfg(all(test, holon_lib_test_shard = "d"))]
mod regression_tests;
