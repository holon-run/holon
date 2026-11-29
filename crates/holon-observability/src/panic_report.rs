//! Process-wide panic capture that survives an immediately-exiting daemon.
//!
//! A worker-thread panic in a tokio runtime tears the whole runtime down and
//! the daemon process exits (#4697). Whatever evidence exists at that moment
//! must be written synchronously inside the panic hook: relying on the
//! diagnostics writer thread, its queue, or SQLite locks would race with the
//! process exit. Reports are therefore plain files under the panic report
//! directory, written best-effort with `fsync`, and never fail the hook.

use std::backtrace::Backtrace;
use std::fs;
use std::io::Write;
use std::panic::PanicHookInfo;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

const MAX_REPORTS: usize = 256;

static REPORTS_WRITTEN: AtomicUsize = AtomicUsize::new(0);

/// Installs a panic hook that chains onto the current hook and, in addition,
/// writes one best-effort panic report per panic into `report_dir`.
///
/// The hook captures the backtrace with `Backtrace::force_capture`, so
/// evidence is collected even when `RUST_BACKTRACE` is not set in the
/// deployment environment.
pub fn install_panic_report_hook(report_dir: impl Into<PathBuf>) {
    let report_dir: PathBuf = report_dir.into();
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // Keep the default stderr behavior and any previously installed hook.
        previous(info);
        write_panic_report(&report_dir, info);
    }));
}

fn write_panic_report(report_dir: &Path, info: &PanicHookInfo<'_>) {
    if REPORTS_WRITTEN.fetch_add(1, Ordering::Relaxed) >= MAX_REPORTS {
        // Panic-storm guard: a wedged component that panics in a loop must
        // not fill the agent home with report files.
        return;
    }
    let report = build_panic_report(info);
    // Everything below is best-effort by design: a panic hook must not panic
    // or propagate I/O errors back into the unwinding thread.
    let _ = fs::create_dir_all(report_dir);
    let Ok(file) = fs::File::options()
        .write(true)
        .create_new(true)
        .open(report_dir.join(&report.file_name))
    else {
        return;
    };
    let mut file = file;
    let _ = file.write_all(report.body.as_bytes());
    let _ = file.sync_all();
}

struct PanicReport {
    file_name: String,
    body: String,
}

fn build_panic_report(info: &PanicHookInfo<'_>) -> PanicReport {
    let now = chrono::Utc::now();
    let thread = std::thread::current();
    let thread_name = thread.name().unwrap_or("<unnamed>").to_owned();
    let payload = panic_payload(info);
    let location = info
        .location()
        .map(|location| format!("{location}"))
        .unwrap_or_else(|| "<unknown>".to_owned());
    let backtrace = Backtrace::force_capture();
    let file_name = format!(
        "panic-{}-{}.log",
        now.format("%Y%m%dT%H%M%S%3f"),
        sanitize_file_component(&thread_name),
    );
    let body = format!(
        "Holon daemon panic report\n\
         version: {}\n\
         captured_at: {}\n\
         thread: {}\n\
         location: {}\n\
         message: {}\n\
         \n\
         backtrace:\n{}\n",
        env!("CARGO_PKG_VERSION"),
        now.to_rfc3339(),
        thread_name,
        location,
        payload,
        backtrace,
    );
    PanicReport { file_name, body }
}

fn panic_payload(info: &PanicHookInfo<'_>) -> String {
    let payload = info.payload();
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_owned()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "<non-string panic payload>".to_owned()
    }
}

fn sanitize_file_component(component: &str) -> String {
    component
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

#[cfg(test)]
mod tests {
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
}
