//! Serial integration test verifying `<agent_home>/tmp` injection against an
//! explicit host `TMPDIR`/`TMP`/`TEMP` that differs from both the system temp
//! directory and each agent's default temp directory (#5515 AC1).
//!
//! Kept in its own integration target (owned by the serial `misc` CI shard) so
//! overriding the OS process's `TMPDIR` never races with concurrent lib tests.

#[cfg(unix)]
mod unix_host_env_isolation {
    use holon::{
        context::ContextConfig,
        provider::StubProvider,
        runtime::RuntimeHandle,
        tool::{ToolCall, ToolRegistry},
        types::{
            AuthorityClass, ExecCommandBatchItemStatus, ExecCommandBatchResult, ExecCommandOutcome,
            ExecCommandResult,
        },
    };
    use serde_json::json;
    use std::{
        ffi::OsString,
        fs,
        path::{Path, PathBuf},
        sync::Arc,
    };
    use tempfile::tempdir;

    struct ProcessTempEnvGuard {
        snapshots: Vec<(&'static str, Option<OsString>)>,
    }

    impl ProcessTempEnvGuard {
        fn set(host_tmp: &Path) -> Self {
            let keys = ["TMPDIR", "TMP", "TEMP"];
            let mut snapshots = Vec::with_capacity(keys.len());
            for key in keys {
                snapshots.push((key, std::env::var_os(key)));
                std::env::set_var(key, host_tmp);
            }
            Self { snapshots }
        }
    }

    impl Drop for ProcessTempEnvGuard {
        fn drop(&mut self) {
            for (key, original) in &self.snapshots {
                match original {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    fn completed_stdout(result: ExecCommandResult) -> String {
        match result.outcome {
            ExecCommandOutcome::Completed {
                exit_status,
                stdout_preview,
                stderr_preview,
                ..
            } => {
                assert_eq!(
                    exit_status,
                    Some(0),
                    "command failed: stdout={stdout_preview:?}, stderr={stderr_preview:?}"
                );
                stdout_preview.unwrap_or_default()
            }
            other => panic!("expected completed command outcome, got {other:?}"),
        }
    }

    fn python_temp_probe_cmd() -> &'static str {
        "python3 -c 'import os, tempfile; f = tempfile.NamedTemporaryFile(prefix=\"holon-int-\", delete=False); f.write(b\"ok\"); f.close(); print(os.environ.get(\"TMPDIR\", \"\")); print(f.name)'"
    }

    #[tokio::test]
    async fn shell_pty_and_batch_override_explicit_host_tmpdir_and_keep_host_unchanged() {
        let home_a = tempdir().unwrap();
        let ws_a = tempdir().unwrap();
        let runtime_a = RuntimeHandle::new(
            "int-agent-a",
            home_a.path().to_path_buf(),
            ws_a.path().to_path_buf(),
            "http://127.0.0.1:7878".into(),
            Arc::new(StubProvider::new("done")),
            "default".into(),
            ContextConfig::default(),
        )
        .unwrap();
        let home_b = tempdir().unwrap();
        let ws_b = tempdir().unwrap();
        let runtime_b = RuntimeHandle::new(
            "int-agent-b",
            home_b.path().to_path_buf(),
            ws_b.path().to_path_buf(),
            "http://127.0.0.1:7878".into(),
            Arc::new(StubProvider::new("done")),
            "default".into(),
            ContextConfig::default(),
        )
        .unwrap();

        let host_tmp = tempdir().unwrap();
        let _host_guard = ProcessTempEnvGuard::set(host_tmp.path());

        let expected_a = std::path::absolute(runtime_a.agent_home())
            .unwrap()
            .join("tmp");
        let expected_b = std::path::absolute(runtime_b.agent_home())
            .unwrap()
            .join("tmp");
        assert_ne!(expected_a, host_tmp.path());
        assert_ne!(expected_b, host_tmp.path());

        // 1. Single ExecCommand (non-PTY).
        let (res_a, _) = ToolRegistry
            .execute(
                &runtime_a,
                "int-agent-a",
                &AuthorityClass::OperatorInstruction,
                &ToolCall {
                    id: "call-single-a".into(),
                    name: "ExecCommand".into(),
                    input: json!({
                        "cmd": python_temp_probe_cmd(),
                        "shell": "sh",
                        "login": false,
                        "yield_time_ms": 10000
                    }),
                },
            )
            .await
            .unwrap();
        let parsed_a: ExecCommandResult =
            serde_json::from_value(res_a.envelope.result.unwrap()).unwrap();
        let lines_a: Vec<String> = completed_stdout(parsed_a)
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();
        assert_eq!(Path::new(&lines_a[0]), expected_a);
        assert_eq!(
            fs::canonicalize(PathBuf::from(&lines_a[1]).parent().unwrap()).unwrap(),
            fs::canonicalize(&expected_a).unwrap()
        );

        // 2. PTY ExecCommand (`tty: true`).
        let pty_out = ws_a.path().join("pty-out.txt");
        let (res_pty, _) = ToolRegistry
            .execute(
                &runtime_a,
                "int-agent-a",
                &AuthorityClass::OperatorInstruction,
                &ToolCall {
                    id: "call-pty-a".into(),
                    name: "ExecCommand".into(),
                    input: json!({
                        "cmd": format!("printf '%s\\n' \"$TMPDIR\" > '{}'", pty_out.display()),
                        "shell": "sh",
                        "login": false,
                        "tty": true,
                        "yield_time_ms": 10000
                    }),
                },
            )
            .await
            .unwrap();
        let parsed_pty: ExecCommandResult =
            serde_json::from_value(res_pty.envelope.result.unwrap()).unwrap();
        let _ = completed_stdout(parsed_pty);
        assert_eq!(
            Path::new(fs::read_to_string(&pty_out).unwrap().trim()),
            expected_a
        );

        // 3. ExecCommandBatch (every item).
        let (res_batch, _) = ToolRegistry
            .execute(
                &runtime_a,
                "int-agent-a",
                &AuthorityClass::OperatorInstruction,
                &ToolCall {
                    id: "call-batch-a".into(),
                    name: "ExecCommandBatch".into(),
                    input: json!({
                        "shell": "sh",
                        "login": false,
                        "items": [
                            { "cmd": python_temp_probe_cmd() },
                            { "cmd": python_temp_probe_cmd() }
                        ]
                    }),
                },
            )
            .await
            .unwrap();
        let batch: ExecCommandBatchResult =
            serde_json::from_value(res_batch.envelope.result.unwrap()).unwrap();
        assert_eq!(batch.completed_count, 2);
        for item in batch.items {
            assert_eq!(item.status, ExecCommandBatchItemStatus::Completed);
            let lines: Vec<String> = completed_stdout(item.result.unwrap())
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect();
            assert_eq!(Path::new(&lines[0]), expected_a);
            assert_eq!(
                fs::canonicalize(PathBuf::from(&lines[1]).parent().unwrap()).unwrap(),
                fs::canonicalize(&expected_a).unwrap()
            );
        }

        // 4. Second agent (`int-agent-b`) uses its own `<agent_home>/tmp`.
        let (res_b, _) = ToolRegistry
            .execute(
                &runtime_b,
                "int-agent-b",
                &AuthorityClass::OperatorInstruction,
                &ToolCall {
                    id: "call-single-b".into(),
                    name: "ExecCommand".into(),
                    input: json!({
                        "cmd": python_temp_probe_cmd(),
                        "shell": "sh",
                        "login": false,
                        "yield_time_ms": 10000
                    }),
                },
            )
            .await
            .unwrap();
        let parsed_b: ExecCommandResult =
            serde_json::from_value(res_b.envelope.result.unwrap()).unwrap();
        let lines_b: Vec<String> = completed_stdout(parsed_b)
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();
        assert_eq!(Path::new(&lines_b[0]), expected_b);
        assert_eq!(
            fs::canonicalize(PathBuf::from(&lines_b[1]).parent().unwrap()).unwrap(),
            fs::canonicalize(&expected_b).unwrap()
        );

        // 5. Host temp directory stayed completely untouched and host env stayed unchanged.
        assert!(
            fs::read_dir(host_tmp.path()).unwrap().next().is_none(),
            "host temp dir must remain completely unused"
        );
        assert_eq!(
            std::env::var_os("TMPDIR"),
            Some(host_tmp.path().as_os_str().to_os_string())
        );
        assert_eq!(
            std::env::var_os("TMP"),
            Some(host_tmp.path().as_os_str().to_os_string())
        );
        assert_eq!(
            std::env::var_os("TEMP"),
            Some(host_tmp.path().as_os_str().to_os_string())
        );
    }
}
