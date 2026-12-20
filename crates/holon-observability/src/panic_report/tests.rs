use super::*;

#[test]
fn panic_hook_writes_report_with_message_and_thread() {
    let report_dir = tempfile::tempdir().expect("tempdir");
    let previous = std::panic::take_hook();
    install_panic_report_hook(report_dir.path());
    let caught = std::panic::catch_unwind(|| {
        panic!("panic report integration marker");
    });
    let our_hook = std::panic::take_hook();
    std::panic::set_hook(previous);
    drop(our_hook);
    assert!(caught.is_err());

    let reports: Vec<_> = std::fs::read_dir(report_dir.path())
        .expect("report dir")
        .map(|entry| entry.expect("entry").path())
        .collect();
    assert_eq!(reports.len(), 1, "one report per panic");
    let body = std::fs::read_to_string(&reports[0]).expect("report body");
    assert!(body.contains("panic report integration marker"));
    assert!(body.contains("thread: "));
    assert!(body.contains("backtrace:"));
}
