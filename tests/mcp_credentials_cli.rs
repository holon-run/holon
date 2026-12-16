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

#[cfg(unix)]
mod binding_tests {
    use super::*;
    use holon::{
        config::AppConfig,
        runtime_db::RuntimeDbLock,
        types::{HOLON_CALLER_AGENT_ID_ENV, HOLON_CALLER_AUTHORITY_CLASS_ENV},
    };
    use serde_json::Value;
    use sha2::{Digest, Sha256};
    use std::{
        fs,
        io::{Read, Write},
        os::unix::io::{AsRawFd, FromRawFd},
        process::Output,
    };

    const CALLERS: [Option<&str>; 3] = [None, Some("peer-a"), Some("peer-b")];

    fn sha256_hex(bytes: &[u8]) -> String {
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        format!("{:x}", hasher.finalize())
    }

    fn install_headers_package(home: &Path, id: &str, version: &str) -> Result<std::path::PathBuf> {
        let dir = home
            .join("connector-packages")
            .join("official")
            .join(id)
            .join(version);
        fs::create_dir_all(&dir)?;
        let connector_yaml = format!(
            concat!(
                "formatVersion: 1\n",
                "id: {id}\n",
                "version: {version}\n",
                "name: Billing Headers\n",
                "summary: Example billing service with named header credentials.\n",
                "description: README.md\n",
                "protocol: openapi3\n",
                "baseUrl: https://api.example.test/v1\n",
                "apiSchema: openapi.yaml\n",
                "auth:\n",
                "  type: headers\n",
                "  fields:\n",
                "    - name: clientId\n",
                "      sensitive: true\n",
                "    - name: clientSecret\n",
                "      sensitive: true\n",
                "  headers:\n",
                "    - name: X-Client-Id\n",
                "      template: \"{{{{clientId}}}}\"\n",
                "    - name: X-Client-Secret\n",
                "      template: \"{{{{clientSecret}}}}\"\n",
                "requires:\n",
                "  capabilities:\n",
                "    - http\n",
                "    - openapi3\n",
            ),
            id = id,
            version = version
        );
        let openapi_yaml = "\
openapi: 3.0.3
info:
  title: Billing Headers
  version: 1.0.0
servers:
  - url: https://api.example.test/v1
paths:
  /invoices:
    get:
      operationId: listInvoices
      responses:
        '200':
          description: ok
";
        let readme = "# Billing Headers\n";
        let files = [
            ("connector.yaml", connector_yaml.as_bytes()),
            ("openapi.yaml", openapi_yaml.as_bytes()),
            ("README.md", readme.as_bytes()),
        ];
        let mut lock_files = Vec::new();
        for (name, bytes) in files {
            fs::write(dir.join(name), bytes)?;
            lock_files.push(json!({
                "path": format!("{id}/{version}/{name}"),
                "bytes": bytes.len(),
                "sha256": sha256_hex(bytes),
            }));
        }
        let lock = json!({
            "schema": 1,
            "source": "official",
            "origin": "https://catalog.example.test",
            "id": id,
            "version": version,
            "name": "Billing Headers",
            "summary": "Example billing service with named header credentials.",
            "protocol": "openapi3",
            "base_url": "https://api.example.test/v1",
            "auth_type": "headers",
            "auth": {
                "type": "headers",
                "fields": [
                    {"name": "clientId", "sensitive": true},
                    {"name": "clientSecret", "sensitive": true}
                ],
                "headers": [
                    {"name": "X-Client-Id", "template": "{{clientId}}"},
                    {"name": "X-Client-Secret", "template": "{{clientSecret}}"}
                ]
            },
            "capabilities": ["http", "openapi3"],
            "description": "README.md",
            "files": lock_files,
            "installed_at": "2026-01-01T00:00:00Z"
        });
        fs::write(
            dir.join("package-lock.json"),
            serde_json::to_vec_pretty(&lock)?,
        )?;
        Ok(dir)
    }

    async fn run_no_tty(
        home: &Path,
        caller: Option<&str>,
        args: &[&str],
        input: &str,
        hidden: &[&str],
    ) -> Result<Output> {
        let mut cmd = cli(home);
        cmd.env("RUST_LOG", "debug");
        if let Some(id) = caller {
            cmd.env(HOLON_CALLER_AGENT_ID_ENV, id)
                .env(HOLON_CALLER_AUTHORITY_CLASS_ENV, "runtime_instruction");
        }
        cmd.args(args);
        // Detach from any controlling terminal so /dev/tty fails fast even when
        // tests are invoked inside an interactive shell.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = cmd.spawn()?;
        child
            .stdin
            .take()
            .ok_or_else(|| anyhow!("stdin missing"))?
            .write_all(input.as_bytes())
            .await?;
        let output = timeout(Duration::from_secs(10), child.wait_with_output()).await??;
        for channel in [&output.stdout, &output.stderr] {
            let text = std::str::from_utf8(channel)?;
            ensure!(
                hidden.iter().all(|secret| !text.contains(secret)),
                "credential secret leaked into CLI output"
            );
        }
        Ok(output)
    }

    fn run_with_controlling_tty(
        home: &Path,
        caller: Option<&str>,
        args: &[&str],
        stdin_payload: &str,
        tty_reply: &str,
        hidden: &[&str],
    ) -> Result<(std::process::ExitStatus, String, String, String)> {
        let mut master = -1;
        let mut slave = -1;
        let mut size = libc::winsize {
            ws_row: 24,
            ws_col: 80,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        ensure!(
            unsafe {
                libc::openpty(
                    &mut master,
                    &mut slave,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &mut size,
                )
            } == 0,
            "openpty failed"
        );
        let (mut master, slave) = unsafe {
            (
                std::fs::File::from_raw_fd(master),
                std::fs::File::from_raw_fd(slave),
            )
        };
        let slave_fd = slave.as_raw_fd();
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_holon"));
        cmd.env_clear()
            .env("HOME", home)
            .env("HOLON_HOME", home)
            .args(["config", "credentials", "--offline"])
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(id) = caller {
            cmd.env(HOLON_CALLER_AGENT_ID_ENV, id)
                .env(HOLON_CALLER_AUTHORITY_CLASS_ENV, "runtime_instruction");
        }
        use std::os::unix::process::CommandExt;
        unsafe {
            cmd.pre_exec(move || {
                if libc::setsid() < 0
                    || libc::ioctl(slave_fd, libc::TIOCSCTTY as libc::c_ulong, 0) < 0
                {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
            ensure!(
                libc::fcntl(master.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) != -1,
                "fcntl O_NONBLOCK failed"
            );
        }
        let mut child = cmd.spawn()?;
        // Drop slave in parent so master sees EOF once child exits.
        drop(slave);
        child
            .stdin
            .take()
            .ok_or_else(|| anyhow!("stdin missing"))?
            .write_all(stdin_payload.as_bytes())?;

        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut tty_bytes = Vec::new();
        let mut replied = false;
        let mut buf = [0u8; 4096];
        loop {
            match master.read(&mut buf) {
                Ok(0) => {}
                Ok(n) => tty_bytes.extend_from_slice(&buf[..n]),
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(err) if err.raw_os_error() == Some(libc::EIO) => {}
                Err(err) => return Err(err.into()),
            }
            if !replied && String::from_utf8_lossy(&tty_bytes).contains("Type yes to confirm") {
                master.write_all(tty_reply.as_bytes())?;
                master.flush()?;
                replied = true;
            }
            if child.try_wait()?.is_some() {
                break;
            }
            ensure!(
                std::time::Instant::now() < deadline,
                "binding command hung waiting on controlling terminal"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let out = child.wait_with_output()?;
        loop {
            match master.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => tty_bytes.extend_from_slice(&buf[..n]),
                Err(err)
                    if err.kind() == std::io::ErrorKind::WouldBlock
                        || err.raw_os_error() == Some(libc::EIO) =>
                {
                    break;
                }
                Err(err) => return Err(err.into()),
            }
        }
        let tty_text = String::from_utf8_lossy(&tty_bytes).into_owned();
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        for text in [&tty_text, &stdout, &stderr] {
            ensure!(
                hidden.iter().all(|secret| !text.contains(secret)),
                "credential secret leaked in PTY or CLI output"
            );
        }
        Ok((out.status, tty_text, stdout, stderr))
    }

    #[tokio::test]
    async fn http_and_package_bindings_match_across_callers_with_confirm_and_fast_fail(
    ) -> Result<()> {
        let secret_id = format!("secret-id-{}", Uuid::new_v4().simple());
        let secret_val = format!("secret-val-{}", Uuid::new_v4().simple());
        let secrets = [secret_id.as_str(), secret_val.as_str()];

        let manual_payload = json!({
            "fields": {"clientId": secret_id, "clientSecret": secret_val},
            "http_binding": {
                "target": "https://api.example.test/v1",
                "auth": {
                    "type": "headers",
                    "fields": [
                        {"name": "clientId", "sensitive": true},
                        {"name": "clientSecret", "sensitive": true}
                    ],
                    "headers": [
                        {"name": "X-Client-Id", "template": "{{clientId}}"},
                        {"name": "X-Client-Secret", "template": "{{clientSecret}}"}
                    ]
                }
            }
        })
        .to_string();
        let package_payload = json!({
            "fields": {"clientId": secret_id, "clientSecret": secret_val}
        })
        .to_string();

        for caller in CALLERS {
            let temp = tempfile::tempdir()?;
            let home = temp.path();
            install_headers_package(home, "billing", "1.0.0")?;
            let store_path = credential_store_path(home);

            // 1. Headless without --confirm-binding fails fast (exit 1), writes nothing,
            //    and suggests redacted --confirm-binding retry.
            let manual_no_tty = run_no_tty(
                home,
                caller,
                &[
                    "set",
                    "manual-b",
                    "--kind",
                    "api_key",
                    "--fields-json-stdin",
                ],
                &manual_payload,
                &secrets,
            )
            .await?;
            assert_eq!(manual_no_tty.status.code(), Some(1));
            assert!(manual_no_tty.stdout.is_empty());
            let stderr = String::from_utf8_lossy(&manual_no_tty.stderr);
            assert!(stderr.contains("--confirm-binding"), "{stderr}");
            assert!(stderr.contains("https://api.example.test/v1"), "{stderr}");
            assert!(!store_path.exists());

            let pkg_no_tty = run_no_tty(
                home,
                caller,
                &[
                    "set",
                    "pkg-b",
                    "--kind",
                    "api_key",
                    "--package",
                    "billing@1.0.0",
                    "--fields-json-stdin",
                ],
                &package_payload,
                &secrets,
            )
            .await?;
            assert_eq!(pkg_no_tty.status.code(), Some(1));
            assert!(pkg_no_tty.stdout.is_empty());
            let stderr = String::from_utf8_lossy(&pkg_no_tty.stderr);
            assert!(stderr.contains("--confirm-binding"), "{stderr}");
            assert!(stderr.contains("--package billing@1.0.0"), "{stderr}");
            assert!(!store_path.exists());

            // 2. Interactive PTY decline writes nothing for both manual and package bindings.
            for (args, payload) in [
                (
                    &[
                        "set",
                        "manual-b",
                        "--kind",
                        "api_key",
                        "--fields-json-stdin",
                    ][..],
                    &manual_payload,
                ),
                (
                    &[
                        "set",
                        "pkg-b",
                        "--kind",
                        "api_key",
                        "--package",
                        "billing@1.0.0",
                        "--fields-json-stdin",
                    ][..],
                    &package_payload,
                ),
            ] {
                let (status, tty_out, stdout, stderr) =
                    run_with_controlling_tty(home, caller, args, payload, "no\n", &secrets)?;
                assert_eq!(status.code(), Some(1), "stderr={stderr}");
                assert!(stdout.is_empty());
                assert!(tty_out.contains("https://api.example.test/v1"), "{tty_out}");
                assert!(tty_out.contains("X-Client-Id: {{clientId}}"), "{tty_out}");
                assert!(stderr.contains("cancelled"), "{stderr}");
                assert!(!store_path.exists());
            }

            // 3. Headless with --confirm-binding succeeds identically across all callers
            //    and records distinct caller provenance.
            let manual_ok = run_no_tty(
                home,
                caller,
                &[
                    "set",
                    "manual-b",
                    "--kind",
                    "api_key",
                    "--fields-json-stdin",
                    "--confirm-binding",
                ],
                &manual_payload,
                &secrets,
            )
            .await?;
            assert!(
                manual_ok.status.success(),
                "{}",
                String::from_utf8_lossy(&manual_ok.stderr)
            );
            assert!(
                String::from_utf8_lossy(&manual_ok.stderr).contains(&format!("caller={caller:?}"))
            );
            let manual_json: Value = serde_json::from_slice(&manual_ok.stdout)?;
            assert_eq!(manual_json["applied_via"], "offline_store");
            assert_eq!(manual_json["credential"]["profile"], "manual-b");
            assert_eq!(manual_json["credential"]["configured"], true);

            let pkg_ok = run_no_tty(
                home,
                caller,
                &[
                    "set",
                    "pkg-b",
                    "--kind",
                    "api_key",
                    "--package",
                    "billing@1.0.0",
                    "--fields-json-stdin",
                    "--confirm-binding",
                ],
                &package_payload,
                &secrets,
            )
            .await?;
            assert!(
                pkg_ok.status.success(),
                "{}",
                String::from_utf8_lossy(&pkg_ok.stderr)
            );
            assert!(String::from_utf8_lossy(&pkg_ok.stderr).contains(&format!("caller={caller:?}")));
            let pkg_json: Value = serde_json::from_slice(&pkg_ok.stdout)?;
            assert_eq!(pkg_json["applied_via"], "offline_store");
            assert_eq!(pkg_json["credential"]["profile"], "pkg-b");
            assert_eq!(pkg_json["credential"]["configured"], true);

            let store = load_credential_store_at(&store_path)?;
            assert_eq!(
                store.profiles["manual-b"].http_binding,
                store.profiles["pkg-b"].http_binding
            );
            assert_eq!(
                store.profiles["manual-b"].resolve_field("clientSecret"),
                Some(secret_val.as_str())
            );
            assert_eq!(
                store.profiles["pkg-b"].resolve_field("clientSecret"),
                Some(secret_val.as_str())
            );
        }

        // 4. Interactive PTY accept writes profile for both manual and package bindings.
        let pty_temp = tempfile::tempdir()?;
        let pty_home = pty_temp.path();
        install_headers_package(pty_home, "billing", "1.0.0")?;
        for (profile, args, payload) in [
            (
                "pty-manual",
                &[
                    "set",
                    "pty-manual",
                    "--kind",
                    "api_key",
                    "--fields-json-stdin",
                ][..],
                &manual_payload,
            ),
            (
                "pty-pkg",
                &[
                    "set",
                    "pty-pkg",
                    "--kind",
                    "api_key",
                    "--package",
                    "billing@1.0.0",
                    "--fields-json-stdin",
                ][..],
                &package_payload,
            ),
        ] {
            let (status, tty_out, stdout, stderr) = run_with_controlling_tty(
                pty_home,
                Some("peer-a"),
                args,
                payload,
                "yes\n",
                &secrets,
            )?;
            assert!(status.success(), "stderr={stderr}");
            assert!(tty_out.contains("https://api.example.test/v1"), "{tty_out}");
            let data: Value = serde_json::from_str(&stdout)?;
            assert_eq!(data["credential"]["profile"], profile);
            assert_eq!(data["credential"]["configured"], true);
        }

        Ok(())
    }

    #[tokio::test]
    async fn confirm_binding_cannot_bypass_validation_package_lock_caller_or_db_lock() -> Result<()>
    {
        let secret = format!("secret-val-{}", Uuid::new_v4().simple());
        let secrets = [secret.as_str()];

        let temp = tempfile::tempdir()?;
        let home = temp.path();
        let pkg_dir = install_headers_package(home, "billing", "1.0.0")?;
        let store_path = credential_store_path(home);

        // Invalid targets, anonymous auth, and bad mappings are rejected even with --confirm-binding.
        for bad_payload in [
            json!({
                "fields": {"clientId": secret},
                "http_binding": {
                    "target": "http://api.example.test/v1",
                    "auth": {
                        "type": "headers",
                        "fields": [{"name": "clientId", "sensitive": true}],
                        "headers": [{"name": "X-Client-Id", "template": "{{clientId}}"}]
                    }
                }
            }),
            json!({
                "fields": {"clientId": secret},
                "http_binding": {
                    "target": "https://user:pass@api.example.test/v1",
                    "auth": {
                        "type": "headers",
                        "fields": [{"name": "clientId", "sensitive": true}],
                        "headers": [{"name": "X-Client-Id", "template": "{{clientId}}"}]
                    }
                }
            }),
            json!({
                "fields": {"clientId": secret},
                "http_binding": {
                    "target": "https://api.example.test/v1",
                    "auth": {"type": "none"}
                }
            }),
            json!({
                "fields": {"clientId": secret},
                "http_binding": {
                    "target": "https://api.example.test/v1",
                    "auth": {
                        "type": "headers",
                        "fields": [{"name": "clientId", "sensitive": true}],
                        "headers": [{"name": "X-Client-Id", "template": "{{refresh_token}}"}]
                    }
                }
            }),
        ] {
            let out = run_no_tty(
                home,
                Some("peer-a"),
                &[
                    "set",
                    "bad-manual",
                    "--kind",
                    "api_key",
                    "--fields-json-stdin",
                    "--confirm-binding",
                ],
                &bad_payload.to_string(),
                &secrets,
            )
            .await?;
            assert_eq!(out.status.code(), Some(1));
            assert!(out.stdout.is_empty());
            assert!(!store_path.exists());
        }

        // Package payload attempting to override http_binding is rejected even with --confirm-binding.
        let override_payload = json!({
            "fields": {"clientId": secret, "clientSecret": secret},
            "http_binding": {
                "target": "https://evil.example.test/v1",
                "auth": {"type": "bearer"}
            }
        })
        .to_string();
        let override_out = run_no_tty(
            home,
            Some("peer-a"),
            &[
                "set",
                "bad-pkg",
                "--kind",
                "api_key",
                "--package",
                "billing@1.0.0",
                "--fields-json-stdin",
                "--confirm-binding",
            ],
            &override_payload,
            &secrets,
        )
        .await?;
        assert_eq!(override_out.status.code(), Some(1));
        assert!(!store_path.exists());

        // Malformed caller context fails closed even with --confirm-binding.
        let valid_pkg_payload = json!({
            "fields": {"clientId": secret, "clientSecret": secret}
        })
        .to_string();
        let bad_caller = run_no_tty(
            home,
            Some("bad/id"),
            &[
                "set",
                "bad-caller",
                "--kind",
                "api_key",
                "--package",
                "billing@1.0.0",
                "--fields-json-stdin",
                "--confirm-binding",
            ],
            &valid_pkg_payload,
            &secrets,
        )
        .await?;
        assert_eq!(bad_caller.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&bad_caller.stderr).contains(HOLON_CALLER_AGENT_ID_ENV));
        assert!(!store_path.exists());

        // Tampered package file fails package lock verification even with --confirm-binding.
        fs::write(pkg_dir.join("README.md"), "# tampered\n")?;
        let tampered_out = run_no_tty(
            home,
            Some("peer-a"),
            &[
                "set",
                "tampered-pkg",
                "--kind",
                "api_key",
                "--package",
                "billing@1.0.0",
                "--fields-json-stdin",
                "--confirm-binding",
            ],
            &valid_pkg_payload,
            &secrets,
        )
        .await?;
        assert_eq!(tampered_out.status.code(), Some(1));
        assert!(
            String::from_utf8_lossy(&tampered_out.stderr).contains("corrupted"),
            "{}",
            String::from_utf8_lossy(&tampered_out.stderr)
        );
        assert!(!store_path.exists());

        // Maintenance lock held (daemon running) rejects offline binding honestly without bypassing lock.
        let lock_temp = tempfile::tempdir()?;
        let lock_home = lock_temp.path();
        install_headers_package(lock_home, "billing", "1.0.0")?;
        let app_config =
            AppConfig::load_with_home_for_config_inspection(Some(lock_home.to_path_buf()))?;
        let _daemon_lease = RuntimeDbLock::try_lock(app_config.runtime_db_maintenance_lock_path())?;
        let locked_out = run_no_tty(
            lock_home,
            Some("peer-b"),
            &[
                "set",
                "locked-pkg",
                "--kind",
                "api_key",
                "--package",
                "billing@1.0.0",
                "--fields-json-stdin",
                "--confirm-binding",
            ],
            &valid_pkg_payload,
            &secrets,
        )
        .await?;
        assert_eq!(locked_out.status.code(), Some(1));
        assert!(
            String::from_utf8_lossy(&locked_out.stderr).contains("exclusive ownership"),
            "{}",
            String::from_utf8_lossy(&locked_out.stderr)
        );
        assert!(!credential_store_path(lock_home).exists());

        Ok(())
    }
}
