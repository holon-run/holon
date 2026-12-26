use anyhow::{ensure, Result};

const CHILD_TEST: &str = "HOLON_TRACING_CHILD_TEST";

// Scoped subscribers route events locally, but callsite interest is cached
// process-wide. Isolate tests that assert on captured events from other callers.
pub(crate) fn run_tracing_test_in_child() -> Result<bool> {
    let thread = std::thread::current();
    let test_name = thread.name().expect("named libtest thread");
    if std::env::var(CHILD_TEST).as_deref() == Ok(test_name) {
        return Ok(false);
    }

    let output = std::process::Command::new(std::env::current_exe()?)
        .args([test_name, "--exact", "--nocapture", "--test-threads=1"])
        .env(CHILD_TEST, test_name)
        .output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    // libtest exits successfully even if an exact filter matches no tests.
    let passed_one = stdout
        .lines()
        .rev()
        .find(|line| line.starts_with("test result: "))
        .is_some_and(|line| line.starts_with("test result: ok. 1 passed; 0 failed; 0 ignored;"));
    ensure!(
        output.status.success() && passed_one,
        "isolated {test_name}: expected exactly one passing test ({}):\n{stdout}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr),
    );
    Ok(true)
}

pub(crate) fn assert_isolated_tracing_child() {
    let thread = std::thread::current();
    let test_name = thread.name().expect("named libtest thread");
    assert_eq!(
        std::env::var(CHILD_TEST).as_deref(),
        Ok(test_name),
        "tracing probe capture requires run_tracing_test_in_child() to isolate tracing-core's process-global callsite interest cache"
    );
}
