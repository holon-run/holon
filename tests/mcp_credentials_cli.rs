use anyhow::{anyhow, ensure, Result};
use holon::config::{credential_store_path, load_credential_store_at, CredentialKind};
use serde_json::json;
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{io::AsyncWriteExt, process::Command, time::timeout};
use uuid::Uuid;

fn cli(home: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_holon"));
    cmd.env_clear()
        .env("HOME", home)
        .env("HOLON_HOME", home)
        .args(["config", "credentials", "--offline"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    cmd
}

async fn run(mut cmd: Command, input: &str, expected_success: bool, hidden: &[&str]) -> Result<()> {
    let mut child = cmd.spawn()?;
    if !input.is_empty() {
        child
            .stdin
            .take()
            .ok_or_else(|| anyhow!("stdin missing"))?
            .write_all(input.as_bytes())
            .await?;
    }
    let output = timeout(Duration::from_secs(10), child.wait_with_output()).await??;
    for channel in [&output.stdout, &output.stderr] {
        let text = std::str::from_utf8(channel)?;
        ensure!(
            hidden.iter().all(|secret| !text.contains(secret)),
            "credential leaked"
        );
    }
    ensure!(
        output.status.success() == expected_success,
        "unexpected credential command outcome"
    );
    Ok(())
}

#[tokio::test]
async fn default_credentials_never_touch_a_stopped_store() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path();
    let store = credential_store_path(home);
    // Reading the store here would surface a JSON error instead of the daemon diagnostic.
    let invalid = "synthetic-unreadable-store";
    std::fs::write(&store, invalid)?;
    for args in [
        &["list"][..],
        &[
            "set",
            "demo",
            "--kind",
            "bearer_token",
            "--material",
            invalid,
        ],
        &["remove", "demo"],
        &["import", "--from", "gh", "demo"],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_holon"))
            .env_clear()
            .env("HOME", home)
            .env("HOLON_HOME", home)
            .env("PATH", home)
            .args(["config", "credentials"])
            .args(args)
            .output()
            .await?;
        assert!(!out.status.success());
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!stderr.contains(invalid));
        assert!(
            stderr.contains("daemon") && stderr.contains("--offline"),
            "{stderr}"
        );
        assert!(out.stdout.is_empty());
        assert!(std::fs::read_to_string(&store)? == invalid);
    }
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn offline_credentials_exclude_startup_during_import() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir()?;
    let home = temp.path();
    let gh = home.join("gh");
    std::fs::write(&gh, "#!/bin/sh\n: > ready\nwhile [ ! -e release ]; do /bin/sleep 0.05; done\nprintf 'synthetic-import\\n'\n")?;
    std::fs::set_permissions(gh, std::fs::Permissions::from_mode(0o700))?;
    let import = cli(home)
        .env("PATH", home)
        .current_dir(home)
        .args(["import", "--from", "gh", "demo"])
        .spawn()?;
    let ready = timeout(Duration::from_secs(5), async {
        while !home.join("ready").exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    let serve = timeout(
        Duration::from_secs(5),
        Command::new(env!("CARGO_BIN_EXE_holon"))
            .env_clear()
            .env("HOME", home)
            .env("HOLON_HOME", home)
            .arg("serve")
            .kill_on_drop(true)
            .output(),
    )
    .await;
    std::fs::write(home.join("release"), "")?;
    ready?;
    let serve = serve??;
    assert!(!serve.status.success());
    let stderr = String::from_utf8_lossy(&serve.stderr);
    assert!(
        stderr.contains("exclusive runtime database maintenance ownership"),
        "{stderr}"
    );
    assert!(import.wait_with_output().await?.status.success());
    Ok(())
}

#[tokio::test]
async fn single_field_and_json_credentials_remain_compatible() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path();
    let material = Uuid::new_v4().simple().to_string();
    let password = Uuid::new_v4().simple().to_string();
    let mut legacy = cli(home);
    legacy.args(["set", "legacy", "--kind", "api_key", "--stdin"]);
    run(legacy, &format!("{material}\r\n"), true, &[&material]).await?;
    let mut multi = cli(home);
    multi.args(["set", "multi", "--kind", "api_key", "--fields-json-stdin"]);
    run(
        multi,
        &json!({
            "username": "app", "password": password,
            "fields": {"app_id": "abc", "app_secret": material},
            "headers": {"X-App-Id": "{{app_id}}"},
        })
        .to_string(),
        true,
        &[&material, &password],
    )
    .await?;
    let mut fields = cli(home);
    fields.args([
        "set",
        "flags",
        "--kind",
        "api_key",
        "--username",
        "bot",
        "--password",
        &password,
        "--field",
        "app_id=second",
        "--header",
        "x-app-id={{app_id}}",
    ]);
    run(fields, "", true, &[&password]).await?;
    let path = credential_store_path(home);
    let store = load_credential_store_at(&path)?;
    ensure!(
        store.profiles["legacy"].primary_secret() == Some(material.as_str()),
        "legacy secret was not preserved"
    );
    ensure!(
        store.profiles["multi"].resolve_field("app_secret") == Some(material.as_str())
            && store.profiles["multi"].resolve_field("password") == Some(password.as_str())
            && store.profiles["multi"].resolve_field("username") == Some("app"),
        "multi-field profile did not round-trip"
    );
    ensure!(
        store.profiles["flags"].headers["x-app-id"] == "{{app_id}}"
            && store.profiles["flags"].resolve_field("app_id") == Some("second"),
        "flag profile did not round-trip"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            path.metadata()?.permissions().mode() & 0o777 == 0o600,
            "credential store permissions are not private"
        );
    }
    let version = std::fs::read(&path)?;
    let mut malformed = cli(home);
    malformed.args(["set", "multi", "--kind", "api_key", "--fields-json-stdin"]);
    run(
        malformed,
        &format!("{{\"fields\":\"{material}\"}}"),
        false,
        &[&material],
    )
    .await?;
    ensure!(
        std::fs::read(path)? == version,
        "invalid mutation wrote the credential store"
    );
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn github_cli_import_is_explicit_and_does_not_echo() -> Result<()> {
    use std::{fs, os::unix::fs::PermissionsExt};
    let temp = tempfile::tempdir()?;
    let home = temp.path();
    let test_secret = Uuid::new_v4().simple().to_string();
    let gh = home.join("gh");
    fs::write(&gh, "#!/bin/sh\n[ \"$*\" = 'auth token --hostname example.invalid' ] || exit 1\nprintf '%s\\n' \"$MOCK_TOKEN\"\nprintf '%s\\n' \"$MOCK_TOKEN\" >&2\n")?;
    fs::set_permissions(gh, fs::Permissions::from_mode(0o700))?;
    let mut import = cli(home);
    import
        .env("PATH", home)
        .env("MOCK_TOKEN", &test_secret)
        .args([
            "import",
            "github",
            "--from",
            "gh",
            "--hostname",
            "example.invalid",
        ]);
    run(import, "", true, &[&test_secret]).await?;
    let store = load_credential_store_at(&credential_store_path(home))?;
    let profile = &store.profiles["github"];
    ensure!(
        profile.kind == CredentialKind::BearerToken
            && profile.resolve_field("secret") == Some(test_secret.as_str()),
        "GitHub token did not populate the plugin secret field"
    );
    Ok(())
}
