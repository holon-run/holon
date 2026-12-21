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
mod tests;

#[cfg(all(test, holon_lib_test_shard = "d"))]
mod regression_tests;
