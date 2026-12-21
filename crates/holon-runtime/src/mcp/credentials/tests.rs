use super::{
    is_stdio_command_available, missing_stdio_command_message, validate_stdio_command_available,
};
use crate::mcp::{McpHostError, StdioLaunchFailureKind};
use std::fs;
use tempfile::tempdir;

#[test]
fn stdio_command_availability_checks_files_directories_and_permissions() {
    let dir = tempdir().unwrap();

    // Directory paths are rejected.
    assert!(!is_stdio_command_available(dir.path().to_str().unwrap()));
    assert!(!is_stdio_command_available(&format!(
        "{}/",
        dir.path().display()
    )));
    assert!(!is_stdio_command_available(""));
    assert!(!is_stdio_command_available("."));
    assert!(!is_stdio_command_available(".."));

    // Missing absolute path is rejected.
    let missing = dir.path().join("does-not-exist-holon-5710");
    assert!(!is_stdio_command_available(missing.to_str().unwrap()));

    // Non-executable file is rejected on Unix.
    let non_exec = dir.path().join("plain-file");
    fs::write(&non_exec, "#!/bin/sh\nexit 0\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&non_exec, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!is_stdio_command_available(non_exec.to_str().unwrap()));
    }

    // Executable file is accepted.
    let exec_file = dir.path().join("runnable-tool");
    fs::write(&exec_file, "#!/bin/sh\nexit 0\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&exec_file, fs::Permissions::from_mode(0o755)).unwrap();
    }
    assert!(is_stdio_command_available(exec_file.to_str().unwrap()));

    // Missing bare command is rejected.
    assert!(!is_stdio_command_available(
        "holon-nonexistent-bare-cmd-5710"
    ));

    // Standard bare command in PATH is accepted.
    #[cfg(unix)]
    assert!(is_stdio_command_available("sh"));
}

#[test]
fn validate_stdio_command_available_returns_secret_free_missing_command_error() {
    let err = validate_stdio_command_available("demo-stdio", "/nonexistent/binary-5710")
        .expect_err("missing command should fail");
    match err {
        McpHostError::StdioLaunchFailed { kind, message } => {
            assert_eq!(kind, StdioLaunchFailureKind::MissingCommand);
            assert_eq!(
                message,
                missing_stdio_command_message("demo-stdio", "/nonexistent/binary-5710")
            );
            assert!(message.contains("demo-stdio"));
            assert!(message.contains("/nonexistent/binary-5710"));
            assert!(message.contains("install the required runtime tool independently"));
        }
        other => panic!("unexpected error variant: {other:?}"),
    }
}
