use super::*;
use crate::{context::ContextConfig, provider::StubProvider, types::CommandTaskSpec};
use std::{collections::BTreeMap, path::Path, sync::Arc};
use tempfile::{tempdir, TempDir};

#[cfg(unix)]
use crate::{
    tool::{spec::ToolExecutionContext, tools::exec_command_batch},
    types::{
        AuthorityClass, ExecCommandBatchItemStatus, ExecCommandBatchResult,
        ExecCommandDuplicatePolicy, ExecCommandOutcome,
    },
};
#[cfg(unix)]
use serde_json::json;
#[cfg(unix)]
use std::{fs, path::PathBuf};

#[cfg(unix)]
struct RestoreModeGuard {
    path: PathBuf,
    mode: u32,
}

#[cfg(unix)]
impl Drop for RestoreModeGuard {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&self.path, fs::Permissions::from_mode(self.mode));
    }
}

fn runtime_in(agent_id: &str, home: &Path, workspace: &Path) -> RuntimeHandle {
    let runtime = RuntimeHandle::new(
        agent_id,
        home.to_path_buf(),
        workspace.to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        ContextConfig::default(),
    )
    .unwrap();
    crate::runtime::tests::support::isolate_test_user_home(&runtime);
    runtime
}

fn runtime_with_dirs(agent_id: &str) -> (TempDir, TempDir, RuntimeHandle) {
    let home = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = runtime_in(agent_id, home.path(), workspace.path());
    (home, workspace, runtime)
}

fn shell_spec(cmd: impl Into<String>, tty: bool) -> CommandTaskSpec {
    CommandTaskSpec {
        cmd: cmd.into(),
        workdir: None,
        shell: Some("sh".into()),
        login: false,
        tty,
        yield_time_ms: 10_000,
        max_output_tokens: None,
        accepts_input: false,
        terminal_reentry: false,
    }
}

#[cfg(unix)]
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

#[tokio::test]
async fn resolve_command_task_injects_platform_temp_env_for_agent_home() {
    let (_home, _workspace, runtime) = runtime_with_dirs("agent-resolve-tmp");
    let expected = std::path::absolute(runtime.agent_home())
        .unwrap()
        .join("tmp");
    let resolved = runtime
        .resolve_command_task(&shell_spec("echo ok", false))
        .await
        .unwrap();
    let env_map: BTreeMap<String, String> = resolved.env.into_iter().collect();
    for &key in crate::private_temp_dir::temp_env_keys(cfg!(windows)) {
        assert_eq!(
            env_map.get(key).map(Path::new),
            Some(expected.as_path()),
            "expected `{key}` to point to agent_home/tmp"
        );
    }
    assert!(expected.is_dir());
}

#[cfg(unix)]
fn python_temp_probe_cmd() -> &'static str {
    "python3 -c 'import os, tempfile; f = tempfile.NamedTemporaryFile(prefix=\"holon-probe-\", delete=False); f.write(b\"ok\"); f.close(); print(os.environ.get(\"TMPDIR\", \"\")); print(f.name)'"
}

#[cfg(unix)]
#[tokio::test]
async fn exec_command_pty_batch_and_two_agents_isolate_agent_tmp_without_mutating_host() {
    let (_home_a, workspace_a, runtime_a) = runtime_with_dirs("agent-alpha");
    let (_home_b, _workspace_b, runtime_b) = runtime_with_dirs("agent-beta");
    let host_tmpdir_before = std::env::var_os("TMPDIR");
    let host_tmp_before = std::env::var_os("TMP");
    let host_temp_before = std::env::var_os("TEMP");
    let expected_a = std::path::absolute(runtime_a.agent_home())
        .unwrap()
        .join("tmp");
    let expected_b = std::path::absolute(runtime_b.agent_home())
        .unwrap()
        .join("tmp");
    assert_ne!(expected_a, expected_b);
    assert_ne!(expected_a, std::env::temp_dir());
    assert_ne!(expected_a, workspace_a.path());

    // 1. Single ExecCommand (non-PTY): verifies TMPDIR and real temp file creation.
    let single = runtime_a
        .execute_exec_command(
            shell_spec(python_temp_probe_cmd(), false),
            ExecCommandDuplicatePolicy::StartNew,
            &AuthorityClass::OperatorInstruction,
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let lines: Vec<String> = completed_stdout(single)
        .lines()
        .map(|line| line.trim().to_string())
        .filter(|line| !line.is_empty())
        .collect();
    assert_eq!(lines.len(), 2, "unexpected probe output: {lines:?}");
    assert_eq!(Path::new(&lines[0]), expected_a);
    let created_a = PathBuf::from(&lines[1]);
    assert!(created_a.is_file(), "temp file must exist: {created_a:?}");
    assert_eq!(
        fs::canonicalize(created_a.parent().unwrap()).unwrap(),
        fs::canonicalize(&expected_a).unwrap(),
        "standard tempfile API must create files inside agent-alpha/tmp"
    );

    // 2. PTY ExecCommand (`tty: true`): verifies TMPDIR inside PTY subprocess.
    let pty_marker = workspace_a.path().join("pty-tmpdir.txt");
    let pty_cmd = format!("printf '%s\\n' \"$TMPDIR\" > \"{}\"", pty_marker.display());
    let pty = runtime_a
        .execute_exec_command(
            shell_spec(pty_cmd, true),
            ExecCommandDuplicatePolicy::StartNew,
            &AuthorityClass::OperatorInstruction,
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let _ = completed_stdout(pty);
    assert_eq!(
        Path::new(fs::read_to_string(&pty_marker).unwrap().trim()),
        expected_a
    );

    // 3. ExecCommandBatch: every item receives `<agent_home>/tmp` and writes temp files there.
    let batch_input = json!({
        "shell": "sh",
        "login": false,
        "items": [
            { "cmd": python_temp_probe_cmd() },
            { "cmd": python_temp_probe_cmd() }
        ]
    });
    let batch_result = exec_command_batch::execute(
        &runtime_a,
        "agent-alpha",
        &AuthorityClass::OperatorInstruction,
        &batch_input,
        &ToolExecutionContext::default(),
    )
    .await
    .unwrap();
    let batch: ExecCommandBatchResult =
        serde_json::from_value(batch_result.envelope.result.unwrap()).unwrap();
    assert_eq!(batch.item_count, 2);
    assert_eq!(batch.completed_count, 2);
    for item in batch.items {
        assert_eq!(item.status, ExecCommandBatchItemStatus::Completed);
        let item_lines: Vec<String> = completed_stdout(item.result.unwrap())
            .lines()
            .map(|line| line.trim().to_string())
            .filter(|line| !line.is_empty())
            .collect();
        assert_eq!(
            item_lines.len(),
            2,
            "unexpected batch item output: {item_lines:?}"
        );
        assert_eq!(Path::new(&item_lines[0]), expected_a);
        let created = PathBuf::from(&item_lines[1]);
        assert!(created.is_file());
        assert_eq!(
            fs::canonicalize(created.parent().unwrap()).unwrap(),
            fs::canonicalize(&expected_a).unwrap()
        );
    }

    // 4. Second agent (`agent-beta`) uses its own `<agent_home>/tmp`, never crossing into agent-alpha or host_tmp.
    let single_b = runtime_b
        .execute_exec_command(
            shell_spec(python_temp_probe_cmd(), false),
            ExecCommandDuplicatePolicy::StartNew,
            &AuthorityClass::OperatorInstruction,
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let lines_b: Vec<String> = completed_stdout(single_b)
        .lines()
        .map(|line| line.trim().to_string())
        .filter(|line| !line.is_empty())
        .collect();
    assert_eq!(Path::new(&lines_b[0]), expected_b);
    let created_b = PathBuf::from(&lines_b[1]);
    assert_eq!(
        fs::canonicalize(created_b.parent().unwrap()).unwrap(),
        fs::canonicalize(&expected_b).unwrap()
    );
    assert_ne!(
        fs::canonicalize(created_b.parent().unwrap()).unwrap(),
        fs::canonicalize(&expected_a).unwrap()
    );

    // 5. Host process environment stays completely unchanged.
    assert_eq!(std::env::var_os("TMPDIR"), host_tmpdir_before);
    assert_eq!(std::env::var_os("TMP"), host_tmp_before);
    assert_eq!(std::env::var_os("TEMP"), host_temp_before);
}

#[cfg(unix)]
#[tokio::test]
async fn inline_shell_override_and_valid_long_path_behave_per_spec() {
    // Build an isolated home path whose `<agent_home>/tmp` exceeds 110 bytes (SUN_LEN is 104/108).
    let outer = tempdir().unwrap();
    let long_home = outer
        .path()
        .join("long-home-segment-alpha-0123456789")
        .join("long-home-segment-beta-0123456789")
        .join("long-home-segment-gamma-0123456789");
    fs::create_dir_all(&long_home).unwrap();
    let workspace = tempdir().unwrap();
    let runtime = runtime_in("agent-long", &long_home, workspace.path());
    let expected_long_tmp = std::path::absolute(runtime.agent_home())
        .unwrap()
        .join("tmp");
    assert!(
        expected_long_tmp.to_string_lossy().len() > 110,
        "expected long path > 110 bytes, got {}",
        expected_long_tmp.display()
    );

    // Valid long path is injected verbatim with no fallback.
    let res = runtime
        .execute_exec_command(
            shell_spec("printf '%s\\n' \"$TMPDIR\"", false),
            ExecCommandDuplicatePolicy::StartNew,
            &AuthorityClass::OperatorInstruction,
            None,
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(Path::new(completed_stdout(res).trim()), expected_long_tmp);

    // Inline shell assignment overrides TMPDIR to an explicit short path.
    let short_dir = tempdir().unwrap();
    let cmd = format!(
        "TMPDIR='{}' {}",
        short_dir.path().display(),
        python_temp_probe_cmd()
    );
    let override_res = runtime
        .execute_exec_command(
            shell_spec(cmd, false),
            ExecCommandDuplicatePolicy::StartNew,
            &AuthorityClass::OperatorInstruction,
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let lines: Vec<String> = completed_stdout(override_res)
        .lines()
        .map(|line| line.trim().to_string())
        .filter(|line| !line.is_empty())
        .collect();
    assert_eq!(Path::new(&lines[0]), short_dir.path());
    let created = PathBuf::from(&lines[1]);
    assert_eq!(
        fs::canonicalize(created.parent().unwrap()).unwrap(),
        fs::canonicalize(short_dir.path()).unwrap()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn shell_commands_fail_closed_without_starting_process_when_agent_tmp_is_unsafe() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    // 1. Missing tmp created with 0700; wide existing tmp tightened to 0700.
    {
        let (_home, _workspace, runtime) = runtime_with_dirs("agent-perms");
        let tmp = runtime.agent_home().join("tmp");
        let _ = fs::remove_dir_all(&tmp);
        assert!(!tmp.exists());

        let res = runtime
            .execute_exec_command(
                shell_spec("printf '%s' \"$TMPDIR\"", false),
                ExecCommandDuplicatePolicy::StartNew,
                &AuthorityClass::OperatorInstruction,
                None,
                None,
                None,
            )
            .await
            .unwrap();
        let _ = completed_stdout(res);
        assert_eq!(
            fs::symlink_metadata(&tmp).unwrap().permissions().mode() & 0o7777,
            0o700
        );

        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755)).unwrap();
        let res = runtime
            .execute_exec_command(
                shell_spec("printf '%s' \"$TMPDIR\"", false),
                ExecCommandDuplicatePolicy::StartNew,
                &AuthorityClass::OperatorInstruction,
                None,
                None,
                None,
            )
            .await
            .unwrap();
        let _ = completed_stdout(res);
        assert_eq!(
            fs::symlink_metadata(&tmp).unwrap().permissions().mode() & 0o7777,
            0o700
        );
    }

    // 2. Regular file at `<agent_home>/tmp`: fails closed, process never starts (ExecCommand & Batch).
    {
        let (_home, workspace, runtime) = runtime_with_dirs("agent-file");
        let tmp = runtime.agent_home().join("tmp");
        let _ = fs::remove_dir_all(&tmp);
        fs::write(&tmp, "regular-file").unwrap();
        let marker = workspace.path().join("started-file.marker");
        let cmd = format!("touch '{}' && echo ran", marker.display());

        let err = runtime
            .execute_exec_command(
                shell_spec(cmd.clone(), false),
                ExecCommandDuplicatePolicy::StartNew,
                &AuthorityClass::OperatorInstruction,
                None,
                None,
                None,
            )
            .await
            .unwrap_err();
        let tool_err = crate::tool::tool_error_from_anyhow(&err);
        assert_eq!(tool_err.kind, "agent_temp_dir_unavailable");
        assert!(
            !marker.exists(),
            "command must not start when tmp is a file"
        );

        let batch_input = json!({
            "shell": "sh",
            "login": false,
            "items": [{ "cmd": cmd }]
        });
        let batch_res = exec_command_batch::execute(
            &runtime,
            "agent-file",
            &AuthorityClass::OperatorInstruction,
            &batch_input,
            &ToolExecutionContext::default(),
        )
        .await
        .unwrap();
        let batch: ExecCommandBatchResult =
            serde_json::from_value(batch_res.envelope.result.unwrap()).unwrap();
        assert_eq!(batch.items[0].status, ExecCommandBatchItemStatus::Failed);
        assert_eq!(
            batch.items[0].error_kind.as_deref(),
            Some("agent_temp_dir_unavailable")
        );
        assert!(
            !marker.exists(),
            "batch item must not start when tmp is a file"
        );
    }

    // 3. Symlink at `<agent_home>/tmp`: fails closed, process never starts, external target content & mode unchanged.
    {
        let (_home, workspace, runtime) = runtime_with_dirs("agent-symlink");
        let tmp = runtime.agent_home().join("tmp");
        let _ = fs::remove_dir_all(&tmp);
        let outside = tempdir().unwrap();
        fs::set_permissions(outside.path(), fs::Permissions::from_mode(0o755)).unwrap();
        let sentinel = outside.path().join("keep");
        fs::write(&sentinel, "untouched").unwrap();
        symlink(outside.path(), &tmp).unwrap();

        let marker = workspace.path().join("started-symlink.marker");
        let cmd = format!("touch '{}'", marker.display());
        let err = runtime
            .execute_exec_command(
                shell_spec(cmd, false),
                ExecCommandDuplicatePolicy::StartNew,
                &AuthorityClass::OperatorInstruction,
                None,
                None,
                None,
            )
            .await
            .unwrap_err();
        let tool_err = crate::tool::tool_error_from_anyhow(&err);
        assert_eq!(tool_err.kind, "agent_temp_dir_unavailable");
        assert!(tool_err.message.contains("symlink"), "{tool_err:?}");
        assert!(
            !marker.exists(),
            "command must not start when tmp is a symlink"
        );
        assert_eq!(fs::read_to_string(&sentinel).unwrap(), "untouched");
        assert_eq!(
            fs::symlink_metadata(outside.path())
                .unwrap()
                .permissions()
                .mode()
                & 0o7777,
            0o755,
            "external symlink target permissions must remain unchanged"
        );
    }

    // 4. Cannot create (read-only agent_home) and cannot tighten (mode 0000 tmp).
    if unsafe { libc::geteuid() } != 0 {
        // Cannot create:
        let (_home, workspace, runtime) = runtime_with_dirs("agent-ro-home");
        let tmp = runtime.agent_home().join("tmp");
        let _ = fs::remove_dir_all(&tmp);
        let agent_home = runtime.agent_home();
        fs::set_permissions(&agent_home, fs::Permissions::from_mode(0o500)).unwrap();
        let _restore = RestoreModeGuard {
            path: agent_home.clone(),
            mode: 0o700,
        };
        let marker = workspace.path().join("started-ro.marker");
        let err = runtime
            .execute_exec_command(
                shell_spec(format!("touch '{}'", marker.display()), false),
                ExecCommandDuplicatePolicy::StartNew,
                &AuthorityClass::OperatorInstruction,
                None,
                None,
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(
            crate::tool::tool_error_from_anyhow(&err).kind,
            "agent_temp_dir_unavailable"
        );
        assert!(
            !marker.exists(),
            "command must not start when tmp cannot be created"
        );

        // Cannot tighten:
        let (_home2, workspace2, runtime2) = runtime_with_dirs("agent-locked-tmp");
        let tmp2 = runtime2.agent_home().join("tmp");
        fs::create_dir_all(&tmp2).unwrap();
        fs::set_permissions(&tmp2, fs::Permissions::from_mode(0o000)).unwrap();
        let _restore2 = RestoreModeGuard {
            path: tmp2.clone(),
            mode: 0o700,
        };
        let marker2 = workspace2.path().join("started-locked.marker");
        let err2 = runtime2
            .execute_exec_command(
                shell_spec(format!("touch '{}'", marker2.display()), false),
                ExecCommandDuplicatePolicy::StartNew,
                &AuthorityClass::OperatorInstruction,
                None,
                None,
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(
            crate::tool::tool_error_from_anyhow(&err2).kind,
            "agent_temp_dir_unavailable"
        );
        assert!(
            !marker2.exists(),
            "command must not start when tmp permissions cannot be tightened"
        );
    }
}
