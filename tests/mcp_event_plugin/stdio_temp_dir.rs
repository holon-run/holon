use super::{config_connector_command, spawn_server_with_config, TestConfigBuilder, CONTROL_TOKEN};
use anyhow::{ensure, Context, Result};
use holon::config::ControlAuthMode;
use serde_json::Value;
use std::{fs, io::ErrorKind, path::Path};
use tokio::process::Command;

#[tokio::test]
async fn operator_stdio_mcp_managed_temp_dir_lifecycle() -> Result<()> {
    let node = match Command::new("node")
        .args(["-p", "process.execPath"])
        .output()
        .await
    {
        Err(error) if error.kind() == ErrorKind::NotFound => {
            eprintln!("skipping stdio temp directory lifecycle test: Node.js is not installed");
            return Ok(());
        }
        result => result?,
    };
    ensure!(node.status.success(), "Node.js executable lookup failed");
    let node = String::from_utf8(node.stdout)?;
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/mcp_event_plugin/stdio_temp_dir.cjs");
    let config = TestConfigBuilder::new()
        .with_control_auth_mode(ControlAuthMode::Required)
        .with_control_token(CONTROL_TOKEN)
        .build();
    let home = &config.config().home_dir;
    let (_host, base, _server) = spawn_server_with_config(config.config().clone()).await?;
    let scratch = tempfile::tempdir()?;
    let probe_path = scratch.path().join("probe.json");
    let explicit = scratch.path().join("explicit");
    fs::create_dir(&explicit)?;
    let run = |args: &[&str]| {
        let mut command = config_connector_command(home, &base);
        command.args(args);
        async move {
            let result = command.output().await?;
            ensure!(
                result.status.success(),
                "config connector failed: {}",
                String::from_utf8_lossy(&result.stderr)
            );
            Ok::<_, anyhow::Error>(())
        }
    };
    let read_probe = || -> Result<Value> { Ok(serde_json::from_slice(&fs::read(&probe_path)?)?) };
    let fixture = fixture.to_str().context("fixture path is not UTF-8")?;
    let probe_path_arg = probe_path.to_str().context("probe path is not UTF-8")?;
    let add = |id| {
        [
            "add",
            id,
            "--stdio",
            node.trim(),
            "--arg",
            fixture,
            "--arg",
            probe_path_arg,
        ]
    };

    assert!(!home.join("tmp").exists());
    run(&add("managed")).await?;
    let managed = home.join("tmp/connectors/managed");
    assert!(managed.is_dir());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for path in [&managed, managed.parent().unwrap(), &home.join("tmp")] {
            assert_eq!(fs::metadata(path)?.permissions().mode() & 0o7777, 0o700);
        }
    }
    let probe = read_probe()?;
    assert_eq!(probe["tmpdir"], managed.to_str().unwrap());
    assert_eq!(probe["TMPDIR"], managed.to_str().unwrap());
    if cfg!(windows) {
        assert_eq!(probe["TMP"], managed.to_str().unwrap());
        assert_eq!(probe["TEMP"], managed.to_str().unwrap());
    }

    // Second sync replaces the schema catalog but must not replace the temp tree.
    // Catalog replacement itself is only supported on Linux and macOS.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let catalog = home.join("connectors/managed");
        fs::write(catalog.join("old-catalog-marker"), "discard")?;
        fs::write(managed.join("saved-path"), "retain")?;
        run(&["sync", "managed"]).await?;
        assert!(!catalog.join("old-catalog-marker").exists());
        assert_eq!(fs::read_to_string(managed.join("saved-path"))?, "retain");
    }

    // Test per-key overrides; Node on Windows uses TEMP before TMP.
    let mut args = add("overridden").to_vec();
    let key = if cfg!(windows) { "temp" } else { "TMPDIR" };
    let override_env = format!("{key}={}", explicit.display());
    args.extend(["--env", &override_env]);
    run(&args).await?;
    let overridden = home.join("tmp/connectors/overridden");
    let probe = read_probe()?;
    assert_eq!(probe["tmpdir"], explicit.to_str().unwrap());
    if cfg!(windows) {
        assert_eq!(probe["TEMP"], explicit.to_str().unwrap());
        assert_eq!(probe["TMP"], overridden.to_str().unwrap());
        assert_eq!(probe["TMPDIR"], overridden.to_str().unwrap());
    } else {
        assert_eq!(probe["TMPDIR"], explicit.to_str().unwrap());
    }

    run(&["remove", "managed"]).await?;
    assert!(!managed.exists());
    assert!(overridden.is_dir());
    run(&["remove", "overridden"]).await?;
    assert!(!overridden.exists());
    assert!(explicit.is_dir());
    Ok(())
}
