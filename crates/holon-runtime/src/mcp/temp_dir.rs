use super::schema::installation_component;
use anyhow::{ensure, Context, Result};
use std::{
    collections::HashMap,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

fn paths(home: &Path, id: &str) -> [PathBuf; 3] {
    // Keep temp files outside the catalog tree: sync atomically replaces that tree.
    let tmp = home.join("tmp");
    let connectors = tmp.join("connectors");
    let installation = connectors.join(installation_component(id));
    [tmp, connectors, installation]
}

fn directory_metadata(path: &Path) -> Result<Option<fs::Metadata>> {
    let metadata = match path.symlink_metadata() {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("inspect connector temp directory {path:?}"));
        }
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // A directory junction is a reparse point even when is_symlink() is false.
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        ensure!(
            metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "connector temp directory must not be a reparse point: {path:?}"
        );
    }
    ensure!(
        metadata.is_dir(),
        "connector temp path is not a real directory: {path:?}"
    );
    Ok(Some(metadata))
}

fn create_private_directory(path: &Path) -> Result<()> {
    let builder = fs::DirBuilder::new();
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = builder;
        builder.mode(0o700);
        builder
    };
    match builder.create(path) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => {
            return Err(error).with_context(|| format!("create connector temp directory {path:?}"));
        }
    }
    let metadata = directory_metadata(path)?
        .with_context(|| format!("connector temp directory disappeared: {path:?}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        if metadata.permissions().mode() & 0o7777 != 0o700 {
            let file = fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
                .open(path)
                .with_context(|| format!("open connector temp directory {path:?}"))?;
            file.set_permissions(fs::Permissions::from_mode(0o700))
                .with_context(|| format!("set connector temp directory permissions: {path:?}"))?;
        }
    }
    #[cfg(not(unix))]
    drop(metadata);
    Ok(())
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
        create_private_directory(path)?;
    }

    let keys: &[&str] = if cfg!(windows) {
        &["TMPDIR", "TMP", "TEMP"]
    } else {
        &["TMPDIR"]
    };
    for &key in keys {
        // Windows environment variable names are case-insensitive.
        if cfg!(windows) && env.keys().any(|name| name.eq_ignore_ascii_case(key)) {
            continue;
        }
        env.entry(key.to_owned())
            .or_insert_with(|| value.to_owned());
    }
    Ok(())
}

pub(super) fn remove(home: &Path, id: &str) -> Result<()> {
    let [tmp, connectors, installation] = paths(home, id);
    for path in [&tmp, &connectors, &installation] {
        if directory_metadata(path)?.is_none() {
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
