//! Safe preparation and environment injection for runtime-managed private temp directories.
//!
//! Shared by agent shell commands (`ExecCommand` / `ExecCommandBatch`), ACP
//! harness subprocesses, and stdio MCP connectors.

use anyhow::{ensure, Context, Result};
use std::{
    collections::HashMap,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

pub(crate) const UNIX_TEMP_ENV_KEYS: &[&str] = &["TMPDIR"];
pub(crate) const WINDOWS_TEMP_ENV_KEYS: &[&str] = &["TMPDIR", "TMP", "TEMP"];

/// Return the platform-appropriate temporary-directory environment keys.
pub(crate) fn temp_env_keys(windows: bool) -> &'static [&'static str] {
    if windows {
        WINDOWS_TEMP_ENV_KEYS
    } else {
        UNIX_TEMP_ENV_KEYS
    }
}

/// Whether `key` is a temporary-directory environment variable name
/// (`TMPDIR`, `TMP`, or `TEMP`, matched ASCII case-insensitively).
pub(crate) fn is_temp_env_key(key: &str) -> bool {
    WINDOWS_TEMP_ENV_KEYS
        .iter()
        .any(|candidate| key.eq_ignore_ascii_case(candidate))
}

/// Inspect `path` without following symlinks and verify it is a real directory
/// (never a symlink, Windows reparse point, or non-directory).
pub(crate) fn directory_metadata(path: &Path, label: &str) -> Result<Option<fs::Metadata>> {
    let metadata = match path.symlink_metadata() {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("inspect {label} {path:?}"));
        }
    };
    ensure!(
        !metadata.is_symlink(),
        "{label} must not be a symlink: {path:?}"
    );
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // A directory junction is a reparse point even when is_symlink() is false.
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        ensure!(
            metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "{label} must not be a reparse point: {path:?}"
        );
    }
    ensure!(
        metadata.is_dir(),
        "{label} is not a real directory: {path:?}"
    );
    Ok(Some(metadata))
}

/// Ensure `path` exists as a real private directory (`0700` on Unix), rejecting
/// symlinks, Windows reparse points, and non-directories without modifying any
/// external link target.
pub(crate) fn create_private_directory(path: &Path, label: &str) -> Result<()> {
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
            return Err(error).with_context(|| format!("create {label} {path:?}"));
        }
    }
    let metadata = directory_metadata(path, label)?
        .with_context(|| format!("{label} disappeared: {path:?}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        if metadata.permissions().mode() & 0o7777 != 0o700 {
            let file = fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
                .open(path)
                .with_context(|| format!("open {label} {path:?}"))?;
            file.set_permissions(fs::Permissions::from_mode(0o700))
                .with_context(|| format!("set {label} permissions: {path:?}"))?;
        }
    }
    #[cfg(not(unix))]
    drop(metadata);
    Ok(())
}

/// Resolve the absolute `<agent_home>/tmp` path without following symlinks.
pub(crate) fn agent_temp_dir_path(agent_home: &Path) -> Result<PathBuf> {
    ensure!(
        !agent_home.as_os_str().is_empty(),
        "agent home path must not be empty"
    );
    Ok(std::path::absolute(agent_home)
        .with_context(|| format!("resolve absolute agent home path {agent_home:?}"))?
        .join("tmp"))
}

/// Safely prepare `<agent_home>/tmp` as a private directory (`0700` on Unix)
/// and return its absolute UTF-8 path.
///
/// Valid long paths are returned verbatim with no length warning or short-path
/// fallback (#5515).
pub(crate) fn prepare_agent_temp_dir(agent_home: &Path) -> Result<String> {
    let tmp = agent_temp_dir_path(agent_home)?;
    let value = tmp
        .to_str()
        .with_context(|| format!("agent temp directory path must be valid UTF-8: {tmp:?}"))?
        .to_owned();
    create_private_directory(&tmp, "agent temp directory")?;
    Ok(value)
}

/// Return the platform temp env keys missing from `env`.
///
/// On Windows, keys are matched ASCII case-insensitively per key; on Unix,
/// exact case matching is used.
pub(crate) fn missing_temp_env_keys_in_pairs(
    env: &[(String, String)],
    windows: bool,
) -> Vec<&'static str> {
    temp_env_keys(windows)
        .iter()
        .copied()
        .filter(|&key| {
            !env.iter().any(|(name, _)| {
                if windows {
                    name.eq_ignore_ascii_case(key)
                } else {
                    name == key
                }
            })
        })
        .collect()
}

/// Prepare `<agent_home>/tmp` and inject it for every missing platform temp
/// env key in `env`, leaving explicit entries untouched.
///
/// When all platform temp env keys are already explicitly present, neither
/// `<agent_home>/tmp` nor any explicit external directory is created,
/// modified, or cleaned.
pub(crate) fn inject_agent_temp_env_for_platform(
    agent_home: &Path,
    env: &mut Vec<(String, String)>,
    windows: bool,
) -> Result<()> {
    let missing = missing_temp_env_keys_in_pairs(env, windows);
    if missing.is_empty() {
        return Ok(());
    }
    let value = prepare_agent_temp_dir(agent_home)?;
    for key in missing {
        env.push((key.to_owned(), value.clone()));
    }
    Ok(())
}

/// Prepare `<agent_home>/tmp` and inject it for every missing temp env key for
/// the current host platform.
pub(crate) fn inject_agent_temp_env(
    agent_home: &Path,
    env: &mut Vec<(String, String)>,
) -> Result<()> {
    inject_agent_temp_env_for_platform(agent_home, env, cfg!(windows))
}

/// Insert `value` for every missing platform temp env key in `env`.
pub(crate) fn inject_temp_env_map_for_platform(
    env: &mut HashMap<String, String>,
    value: &str,
    windows: bool,
) {
    for &key in temp_env_keys(windows) {
        if windows && env.keys().any(|name| name.eq_ignore_ascii_case(key)) {
            continue;
        }
        env.entry(key.to_owned())
            .or_insert_with(|| value.to_owned());
    }
}

#[cfg(all(test, holon_lib_test_shard = "d"))]
mod tests;
