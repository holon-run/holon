use tempfile::{tempdir, TempDir};
use tokio::io::AsyncReadExt;

use super::*;
use crate::{CaptureSpec, ExecutionProfile, ExecutionScopeKind, ProcessPurpose};

fn effective_execution() -> (TempDir, EffectiveExecution) {
    let dir = tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("workspace")).unwrap();
    let view = WorkspaceView::new(
        Some("ws-test".into()),
        dir.path().join("workspace"),
        dir.path().join("workspace"),
        dir.path().join("workspace"),
        None,
        None,
        crate::WorkspaceProjectionKind::CanonicalRoot,
        None,
    )
    .unwrap();
    (
        dir,
        EffectiveExecution {
            profile: ExecutionProfile::default(),
            workspace: view,
            scope: ExecutionScopeKind::AgentTurn,
            attached_workspaces: vec![],
        },
    )
}

#[tokio::test]
async fn runs_shell_and_argv_commands() {
    let (_dir, execution) = effective_execution();
    let system = LocalSystem::new();
    let shell = system
        .run(
            &execution,
            ProcessRequest {
                program: ProgramInvocation::Shell {
                    command: "printf shell".into(),
                    shell: Some("sh".into()),
                    login: false,
                },
                cwd: None,
                env: vec![],
                env_policy: ProcessEnvPolicy::default(),
                stdin: StdioSpec::Null,
                tty: false,
                capture: CaptureSpec::BOTH,
                timeout: None,
                purpose: ProcessPurpose::ToolExec,
            },
        )
        .await
        .unwrap();
    assert!(shell.exit_status.success());
    assert_eq!(String::from_utf8_lossy(&shell.stdout), "shell");

    let argv = system
        .run(
            &execution,
            ProcessRequest {
                program: ProgramInvocation::Argv {
                    program: "sh".into(),
                    args: vec!["-lc".into(), "printf argv".into()],
                },
                cwd: None,
                env: vec![],
                env_policy: ProcessEnvPolicy::default(),
                stdin: StdioSpec::Null,
                tty: false,
                capture: CaptureSpec::BOTH,
                timeout: None,
                purpose: ProcessPurpose::ToolExec,
            },
        )
        .await
        .unwrap();
    assert!(argv.exit_status.success());
    assert_eq!(String::from_utf8_lossy(&argv.stdout), "argv");
}

#[tokio::test]
async fn supports_file_round_trips() {
    let (_dir, execution) = effective_execution();
    let system = LocalSystem::new();
    system
        .write(
            &execution,
            "notes/demo.txt",
            FileContent::Text("before".into()),
            WriteOptions {
                create_parents: true,
            },
        )
        .await
        .unwrap();
    system
        .edit(
            &execution,
            "notes/demo.txt",
            "before",
            "after",
            EditOptions { replace_all: false },
        )
        .await
        .unwrap();
    let read = system.read(&execution, "notes/demo.txt").await.unwrap();
    assert_eq!(read.content, "after");
    let stat = system.stat(&execution, "notes/demo.txt").await.unwrap();
    assert!(stat.exists);
    system
        .rename(&execution, "notes/demo.txt", "notes/renamed.txt")
        .await
        .unwrap();
    system
        .remove(
            &execution,
            "notes/renamed.txt",
            RemoveOptions { recursive: false },
        )
        .await
        .unwrap();
    let stat = system.stat(&execution, "notes/renamed.txt").await.unwrap();
    assert!(!stat.exists);
}

#[tokio::test]
async fn spawns_and_stops_background_processes() {
    let (_dir, execution) = effective_execution();
    let system = LocalSystem::new();
    let mut process = system
        .spawn(
            &execution,
            ProcessRequest {
                program: ProgramInvocation::Shell {
                    command: "sleep 5".into(),
                    shell: Some("sh".into()),
                    login: false,
                },
                cwd: None,
                env: vec![],
                env_policy: ProcessEnvPolicy::default(),
                stdin: StdioSpec::Null,
                tty: false,
                capture: CaptureSpec::NONE,
                timeout: None,
                purpose: ProcessPurpose::CommandTask,
            },
        )
        .await
        .unwrap();
    assert!(process.try_status().await.unwrap().is_none());
    process.stop(StopSignal::Graceful).await.unwrap();
    let status = process.wait().await.unwrap();
    assert!(!status.success());
}

#[tokio::test]
async fn force_stops_background_process_without_grace_period() {
    let (_dir, execution) = effective_execution();
    let system = LocalSystem::new();
    let mut process = system
        .spawn(
            &execution,
            ProcessRequest {
                program: ProgramInvocation::Shell {
                    command: "trap '' TERM; sleep 5".into(),
                    shell: Some("sh".into()),
                    login: false,
                },
                cwd: None,
                env: vec![],
                env_policy: ProcessEnvPolicy::default(),
                stdin: StdioSpec::Null,
                tty: false,
                capture: CaptureSpec::NONE,
                timeout: None,
                purpose: ProcessPurpose::CommandTask,
            },
        )
        .await
        .unwrap();
    assert!(process.try_status().await.unwrap().is_none());
    process.stop(StopSignal::Force).await.unwrap();
    let status = process.wait().await.unwrap();
    assert!(!status.success());
}

#[tokio::test]
async fn spawns_processes_with_writable_piped_stdin() {
    let (_dir, execution) = effective_execution();
    let system = LocalSystem::new();
    let mut process = system
        .spawn(
            &execution,
            ProcessRequest {
                program: ProgramInvocation::Shell {
                    command: "IFS= read -r line; printf \"heard:%s\" \"$line\"".into(),
                    shell: Some("sh".into()),
                    login: false,
                },
                cwd: None,
                env: vec![],
                env_policy: ProcessEnvPolicy::default(),
                stdin: StdioSpec::Piped,
                tty: false,
                capture: CaptureSpec::BOTH,
                timeout: None,
                purpose: ProcessPurpose::CommandTask,
            },
        )
        .await
        .unwrap();
    process.write_stdin(b"hello\n").await.unwrap();
    let mut stdout = process.take_stdout().unwrap();
    let mut output = String::new();
    stdout.read_to_string(&mut output).await.unwrap();
    let status = process.wait().await.unwrap();
    assert!(status.success());
    assert_eq!(output, "heard:hello");
}

#[tokio::test]
async fn spawns_tty_processes_with_writable_terminal_input() {
    let (_dir, execution) = effective_execution();
    let system = LocalSystem::new();
    let mut process = system
        .spawn(
            &execution,
            ProcessRequest {
                program: ProgramInvocation::Shell {
                    command:
                        "stty -echo; printf ready; IFS= read -r line; printf \"heard:%s\" \"$line\""
                            .into(),
                    shell: Some("sh".into()),
                    login: false,
                },
                cwd: None,
                env: vec![],
                env_policy: ProcessEnvPolicy::default(),
                stdin: StdioSpec::Null,
                tty: true,
                capture: CaptureSpec::BOTH,
                timeout: None,
                purpose: ProcessPurpose::CommandTask,
            },
        )
        .await
        .unwrap();

    process.write_stdin(b"hello\n").await.unwrap();
    let mut stdout = process.take_stdout().unwrap();
    let mut output = String::new();
    stdout.read_to_string(&mut output).await.unwrap();
    let status = process.wait().await.unwrap();
    assert!(status.success());
    assert!(output.contains("readyheard:hello"));
    assert!(process.take_stderr().is_none());
}

#[tokio::test]
async fn read_allows_absolute_paths_outside_execution_root() {
    let (dir, execution) = effective_execution();
    let system = LocalSystem::new();
    let external = dir.path().join("user-skills/demo/SKILL.md");
    std::fs::create_dir_all(external.parent().unwrap()).unwrap();
    std::fs::write(&external, "skill body").unwrap();

    let read = system
        .read(&execution, external.to_string_lossy().as_ref())
        .await
        .unwrap();
    assert_eq!(read.path, external);
    assert_eq!(read.content, "skill body");
}

// --- ProcessEnvPolicy isolation tests (#4937 AC1) ---

/// Host-inherited keys simulating a polluted `holon serve` environment.
const POLLUTED_ENV_KEYS: &[&str] = &[
    "HOLON_AGENT_ID",
    "HOLON_CALLER_AGENT_ID",
    "HOLON_CONTROL_TOKEN",
    "HOLON_EXTERNAL_TRIGGER_URL",
];

/// Serializes tests that mutate the process environment.
static ENV_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct PollutedEnvGuard {
    snapshots: Vec<(String, Option<std::ffi::OsString>)>,
    _lock: std::sync::MutexGuard<'static, ()>,
}

/// Pollutes the host environment with the listed keys, restoring each original
/// value on drop. Tests touching the environment run serialized.
fn pollute_host_env(extra: &[&str]) -> PollutedEnvGuard {
    let lock = ENV_TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut snapshots = Vec::new();
    for key in POLLUTED_ENV_KEYS
        .iter()
        .copied()
        .chain(extra.iter().copied())
    {
        snapshots.push((key.to_string(), std::env::var_os(key)));
        std::env::set_var(key, "host-polluted");
    }
    PollutedEnvGuard {
        snapshots,
        _lock: lock,
    }
}

impl Drop for PollutedEnvGuard {
    fn drop(&mut self) {
        for (key, original) in &self.snapshots {
            match original {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
}

fn parse_env_dump(output: &str) -> std::collections::BTreeMap<String, String> {
    output
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.trim().to_string(), value.trim().to_string()))
        .collect()
}

#[tokio::test]
async fn exclusive_env_policy_replaces_the_host_environment() {
    let _guard = pollute_host_env(&["NON_ALLOWLIST_MARKER"]);
    let (_dir, execution) = effective_execution();
    let system = LocalSystem::new();
    let result = system
        .run(
            &execution,
            ProcessRequest {
                program: ProgramInvocation::Argv {
                    program: "env".into(),
                    args: vec![],
                },
                cwd: None,
                env: vec![("ENV_POLICY_PROBE".to_string(), "exclusive".to_string())],
                env_policy: ProcessEnvPolicy::Exclusive,
                stdin: StdioSpec::Null,
                tty: false,
                capture: CaptureSpec::BOTH,
                timeout: None,
                purpose: ProcessPurpose::ToolExec,
            },
        )
        .await
        .unwrap();
    assert!(result.exit_status.success());
    let seen = parse_env_dump(&String::from_utf8_lossy(&result.stdout));
    assert_eq!(
        seen.keys().collect::<Vec<_>>(),
        vec!["ENV_POLICY_PROBE"],
        "exclusive policy must expose only the request env, saw: {seen:?}"
    );
}

#[tokio::test]
async fn inherit_stripped_env_policy_keeps_regular_keys_and_removes_listed() {
    let _guard = pollute_host_env(&[]);
    let (_dir, execution) = effective_execution();
    let system = LocalSystem::new();
    let result = system
        .run(
            &execution,
            ProcessRequest {
                program: ProgramInvocation::Argv {
                    program: "env".into(),
                    args: vec![],
                },
                cwd: None,
                env: vec![("ENV_POLICY_PROBE".to_string(), "stripped".to_string())],
                env_policy: ProcessEnvPolicy::InheritStripped {
                    remove: POLLUTED_ENV_KEYS
                        .iter()
                        .map(|key| key.to_string())
                        .collect(),
                },
                stdin: StdioSpec::Null,
                tty: false,
                capture: CaptureSpec::BOTH,
                timeout: None,
                purpose: ProcessPurpose::ToolExec,
            },
        )
        .await
        .unwrap();
    assert!(result.exit_status.success());
    let seen = parse_env_dump(&String::from_utf8_lossy(&result.stdout));
    assert!(
        seen.contains_key("PATH"),
        "inherit-stripped policy must keep regular host variables"
    );
    for key in POLLUTED_ENV_KEYS {
        assert!(
            !seen.contains_key(*key),
            "inherit-stripped policy must remove `{key}`, saw: {seen:?}"
        );
    }
    assert_eq!(
        seen.get("ENV_POLICY_PROBE").map(String::as_str),
        Some("stripped")
    );
}

#[tokio::test]
async fn pty_exclusive_env_policy_replaces_the_host_environment() {
    let _guard = pollute_host_env(&["NON_ALLOWLIST_MARKER"]);
    let (_dir, execution) = effective_execution();
    let system = LocalSystem::new();
    // portable-pty resolves the program through the *child* environment, so
    // an exclusive PTY env must carry PATH the way the harness allowlist does.
    let path_value = std::env::var("PATH").unwrap_or_default();
    let mut process = system
        .spawn(
            &execution,
            ProcessRequest {
                program: ProgramInvocation::Shell {
                    command: "env".into(),
                    shell: Some("sh".into()),
                    login: false,
                },
                cwd: None,
                env: vec![
                    ("ENV_POLICY_PROBE".to_string(), "exclusive".to_string()),
                    ("PATH".to_string(), path_value),
                ],
                env_policy: ProcessEnvPolicy::Exclusive,
                stdin: StdioSpec::Null,
                tty: true,
                capture: CaptureSpec::BOTH,
                timeout: None,
                purpose: ProcessPurpose::CommandTask,
            },
        )
        .await
        .unwrap();
    let mut stdout = process.take_stdout().unwrap();
    let mut output = String::new();
    stdout.read_to_string(&mut output).await.unwrap();
    let status = process.wait().await.unwrap();
    assert!(status.success());
    let seen = parse_env_dump(&output);
    // The shell itself injects bookkeeping variables such as PWD/SHELL, so a
    // strict key-set assertion is not stable here. What the exclusive policy
    // guarantees is that nothing from the polluted host environment passes
    // through: the HOLON_* keys, the non-allowlisted marker, and any other
    // host variable the shell does not re-create.
    for key in POLLUTED_ENV_KEYS {
        assert!(
            !seen.contains_key(*key),
            "pty exclusive policy must not leak `{key}`, saw: {seen:?}"
        );
    }
    assert!(
        !seen.contains_key("NON_ALLOWLIST_MARKER"),
        "pty exclusive policy must not leak non-allowlisted host variables: {seen:?}"
    );
    assert_eq!(
        seen.get("ENV_POLICY_PROBE").map(String::as_str),
        Some("exclusive")
    );
    assert!(seen.contains_key("PATH"));
}

#[cfg(unix)]
#[tokio::test]
async fn run_timeout_and_cancellation_terminate_entire_process_group() {
    fn pid_is_gone(pid: i32) -> bool {
        let rc = unsafe { libc::kill(pid, 0) };
        rc != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
    }

    let (dir, execution) = effective_execution();
    let system = LocalSystem::new();

    // 1. Explicit timeout kills the spawned shell AND its background grandchild process.
    let pid_file_timeout = dir.path().join("grandchild_timeout.pid");
    let cmd_timeout = format!("sleep 30 & echo $! > {}; wait", pid_file_timeout.display());
    let err = system
        .run(
            &execution,
            ProcessRequest {
                program: ProgramInvocation::Shell {
                    command: cmd_timeout,
                    shell: Some("sh".into()),
                    login: false,
                },
                cwd: None,
                env: vec![],
                env_policy: ProcessEnvPolicy::default(),
                stdin: StdioSpec::Null,
                tty: false,
                capture: CaptureSpec::BOTH,
                timeout: Some(Duration::from_millis(150)),
                purpose: ProcessPurpose::InternalGit,
            },
        )
        .await
        .unwrap_err();
    assert!(
        format!("{err:#}").contains("process timed out"),
        "expected timeout error, got: {err:#}"
    );
    let grandchild_pid: i32 = std::fs::read_to_string(&pid_file_timeout)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while !pid_is_gone(grandchild_pid) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        pid_is_gone(grandchild_pid),
        "grandchild pid {grandchild_pid} must be killed and reaped on timeout"
    );

    // 2. Future cancellation (dropping `run`) also kills and reaps the entire process group.
    let pid_file_cancel = dir.path().join("grandchild_cancel.pid");
    let cmd_cancel = format!("sleep 30 & echo $! > {}; wait", pid_file_cancel.display());
    let system_cancel = LocalSystem::new();
    let task = tokio::spawn(async move {
        system_cancel
            .run(
                &execution,
                ProcessRequest {
                    program: ProgramInvocation::Shell {
                        command: cmd_cancel,
                        shell: Some("sh".into()),
                        login: false,
                    },
                    cwd: None,
                    env: vec![],
                    env_policy: ProcessEnvPolicy::default(),
                    stdin: StdioSpec::Null,
                    tty: false,
                    capture: CaptureSpec::BOTH,
                    timeout: Some(Duration::from_secs(30)),
                    purpose: ProcessPurpose::InternalGit,
                },
            )
            .await
    });
    let wait_pid_deadline = Instant::now() + Duration::from_secs(2);
    while !pid_file_cancel.exists() && Instant::now() < wait_pid_deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let cancel_grandchild_pid: i32 = std::fs::read_to_string(&pid_file_cancel)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    task.abort();
    let _ = task.await;

    let cancel_deadline = Instant::now() + Duration::from_secs(2);
    while !pid_is_gone(cancel_grandchild_pid) && Instant::now() < cancel_deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        pid_is_gone(cancel_grandchild_pid),
        "grandchild pid {cancel_grandchild_pid} must be killed and reaped on cancellation"
    );
}
