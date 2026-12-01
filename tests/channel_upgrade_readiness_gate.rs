#![cfg(target_os = "linux")]

//! Hermetic script gate for `scripts/channel-upgrade.sh` (#4714).
//!
//! The upgrader's post-restart success gate must require real readiness, not
//! process liveness: `healthy == true` from the structured daemon status, a
//! `quarantined_agent_count == 0` assertion, and failure reporting that names
//! the phase and the `holon.prev` recovery path. This gate mocks `curl`,
//! `holon`, `systemctl`, and `pgrep` on a private PATH and serves a fake
//! GitHub release, so the whole script runs without network, systemd, or a
//! real daemon:
//!
//! 1. `starting` -> `healthy` with `quarantined_agent_count == 0` passes;
//! 2. timing out while still `starting` fails with the phase and recovery
//!    hint in the failure message;
//! 3. `healthy == true` with `quarantined_agent_count > 0` fails instead of
//!    announcing a healthy upgrade;
//! 4. unavailable activity and invalid counts fail closed with distinct errors;
//! 5. a missing network or service mock aborts before the upgrader starts.
//!
//! Linux-only: the default restart path under test is `systemctl --user`.

use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};

use sha2::{Digest, Sha256};

const SCRIPT: &str = "scripts/channel-upgrade.sh";
const ASSET: &str = "holon-linux-amd64.tar.gz";
// Captured from `holon daemon status --json` against an isolated daemon,
// with process identity, endpoints and version normalized for these tests.
const STARTING_STATUS: &str = include_str!("fixtures/channel-upgrade/daemon-status-starting.json");
const HEALTHY_STATUS: &str = include_str!("fixtures/channel-upgrade/daemon-status-healthy.json");

// Check the actual child environment before handing control to the upgrader.
// The wrapper accepts no fallback PATH and does not execute the resolved mocks.
const CHECK_ISOLATION_AND_RUN: &str = r#"
set -euo pipefail
fixture_dir="$1"
mock_dir="$fixture_dir/mockbin"
if [[ "$PATH" != "$mock_dir" ]]; then
  echo "upgrade fixture isolation: PATH must contain only the mock directory" >&2
  exit 1
fi
if [[ "${HOME:-}" != "$fixture_dir" || "${TMPDIR:-}" != "$fixture_dir" ||
      "${HOLON_HOME:-}" != "$fixture_dir/holon-home" ||
      "${HOLON_INSTALL_DIR:-}" != "$fixture_dir/bin" ||
      "${HOLON_REPO:-}" != fixture/channel-upgrade ]]; then
  echo "upgrade fixture isolation: paths and release repository must name fixture targets" >&2
  exit 1
fi
if [[ "${HOLON_STATE_UNIT:-}" != holon-channel-upgrade-fixture.service ]]; then
  echo "upgrade fixture isolation: HOLON_STATE_UNIT must name the fixture unit" >&2
  exit 1
fi
if [[ -n "${HOLON_RESTART_CMD:-}" || -n "${HOLON_HEARTBEAT_ISSUE:-}" ]]; then
  echo "upgrade fixture isolation: restart and heartbeat overrides are forbidden" >&2
  exit 1
fi
while IFS= read -r name; do
  if [[ "${!name}" == *holon.service* ]]; then
    echo "upgrade fixture isolation: production unit must not appear in the child environment" >&2
    exit 1
  fi
done < <(compgen -e)
for mock in systemctl curl pgrep; do
  resolved="$(command -v "$mock" || true)"
  if [[ "$resolved" != "$mock_dir/$mock" || ! -f "$resolved" || -L "$resolved" || ! -x "$resolved" ]]; then
    printf 'upgrade fixture isolation: %s must resolve to an executable mock\n' "$mock" >&2
    exit 1
  fi
done
exec "$BASH" --noprofile --norc -p "$2"
"#;

const OLD_HOLON_STUB: &str = r#"#!/usr/bin/env bash
echo "holon 0.0.1 (oldmock)"
"#;

const NEW_HOLON_STUB: &str = r#"#!/usr/bin/env bash
set -euo pipefail
if [ "${1:-}" = "--version" ]; then
  echo "holon 9.9.9 (newmock)"
  exit 0
fi
if [ "${1:-}" = "daemon" ] && [ "${2:-}" = "status" ]; then
  state_dir="${HOLON_MOCK_STATE_DIR:?}"
  n="$(cat "$state_dir/status_calls" 2>/dev/null || echo 0)"
  n=$((n + 1))
  printf '%s\n' "$n" > "$state_dir/status_calls"
  if [ -f "$state_dir/status/$n.json" ]; then
    cat "$state_dir/status/$n.json"
  else
    cat "$state_dir/steady.json"
  fi
  exit 0
fi
exit 1
"#;

const CURL_STUB: &str = r#"#!/usr/bin/env bash
set -euo pipefail
url=""
out=""
while [ $# -gt 0 ]; do
  case "$1" in
    -o) out="$2"; shift ;;
    -*) ;;
    *) url="$1" ;;
  esac
  shift
done
payload_dir="${HOLON_MOCK_PAYLOAD_DIR:?}"
case "$url" in
  *"/releases?per_page=30") cat "$payload_dir/releases.json" ;;
  *"checksums.txt") cat "$payload_dir/checksums.txt" > "${out:?}" ;;
  *".tar.gz")
    [ -n "$out" ] || exit 1
    cat "$payload_dir/holon-linux-amd64.tar.gz" > "$out"
    ;;
  *) echo "mock curl: unexpected url $url" >&2; exit 1 ;;
esac
"#;

const SYSTEMCTL_STUB: &str = r#"#!/usr/bin/env bash
set -euo pipefail
state_dir="${HOLON_MOCK_STATE_DIR:?}"
[[ $# = 3 && $1 = --user && $3 = "$HOLON_STATE_UNIT" ]] || exit 1
case "${2:-}" in
  restart) touch "$state_dir/restarted"; exit 0 ;;
  is-active) echo "${HOLON_MOCK_UNIT_STATE:-active}"; exit 0 ;;
  *) echo "mock systemctl: unexpected args $*" >&2; exit 1 ;;
esac
"#;

const PGREP_STUB: &str = r#"#!/usr/bin/env bash
set -euo pipefail
[ -f "${HOLON_MOCK_STATE_DIR:?}/daemon-exited" ] && exit 1
exit 0
"#;

const UNAME_STUB: &str = r#"#!/usr/bin/env bash
case "$1" in
  -s) echo Linux ;;
  -m) echo x86_64 ;;
  *) exit 1 ;;
esac
"#;

fn script_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(SCRIPT)
}

fn write_executable(path: &Path, contents: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, contents).unwrap();
    make_executable(path);
}

#[cfg(unix)]
fn make_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let mut permissions = fs::metadata(path).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(path, permissions).unwrap();
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) {}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn link_fixture_utilities(bin: &Path) {
    // Missing mocks must fail closed, not fall back to the host's network
    // clients or service manager. Only link the utilities the fixture needs.
    let path = env::var_os("PATH").expect("PATH for test utilities");
    for name in [
        "awk",
        "bash",
        "cat",
        "cp",
        "find",
        "grep",
        "gzip",
        "head",
        "install",
        "jq",
        "mkdir",
        "mktemp",
        "mv",
        "rm",
        "sed",
        "sha256sum",
        "sleep",
        "sort",
        "tar",
        "touch",
    ] {
        let utility = env::split_paths(&path)
            .map(|dir| dir.join(name))
            .find(|candidate| candidate.is_file())
            .unwrap_or_else(|| panic!("missing test utility: {name}"));
        let utility = utility.canonicalize().unwrap();
        std::os::unix::fs::symlink(utility, bin.join(name)).unwrap();
    }
}

/// One hermetic upgrader run: a fake GitHub release payload, a private
/// install dir whose `holon` gets upgraded from 0.0.1 to 9.9.9, mocked
/// `systemctl`/`pgrep`, and a scripted `holon daemon status` sequence.
struct UpgraderRun {
    home: tempfile::TempDir,
    bin_dir: PathBuf,
    mock_dir: PathBuf,
    state_dir: PathBuf,
    status_calls: PathBuf,
}

impl UpgraderRun {
    fn new() -> Self {
        let home = tempfile::tempdir().expect("isolated upgrade home");
        let payload_dir = home.path().join("payload");
        let bin_dir = home.path().join("bin");
        let mock_dir = home.path().join("mockbin");
        let state_dir = home.path().join("state");
        fs::create_dir_all(&state_dir).unwrap();
        let status_dir = state_dir.join("status");
        fs::create_dir_all(&status_dir).unwrap();
        let status_calls = state_dir.join("status_calls");

        build_release_payload(&payload_dir);
        write_executable(&bin_dir.join("holon"), OLD_HOLON_STUB);
        write_executable(&mock_dir.join("curl"), CURL_STUB);
        write_executable(&mock_dir.join("systemctl"), SYSTEMCTL_STUB);
        write_executable(&mock_dir.join("pgrep"), PGREP_STUB);
        write_executable(&mock_dir.join("uname"), UNAME_STUB);
        link_fixture_utilities(&mock_dir);

        Self {
            home,
            bin_dir,
            mock_dir,
            state_dir,
            status_calls,
        }
    }

    fn run(&self, smoke_timeout_secs: u32) -> (i32, String, String) {
        let output = Command::new(self.mock_dir.join("bash"))
            .args(["--noprofile", "--norc", "-p", "-c", CHECK_ISOLATION_AND_RUN])
            .arg("upgrade-fixture")
            .arg(self.home.path())
            .arg(script_path())
            .env_clear()
            .env("PATH", &self.mock_dir)
            .env("HOME", self.home.path())
            .env("TMPDIR", self.home.path())
            .env("HOLON_CHANNEL", "stable")
            .env("HOLON_REPO", "fixture/channel-upgrade")
            .env("HOLON_INSTALL_DIR", &self.bin_dir)
            .env("HOLON_STATE_UNIT", "holon-channel-upgrade-fixture.service")
            .env("HOLON_HOME", self.home.path().join("holon-home"))
            .env("HOLON_MOCK_STATE_DIR", &self.state_dir)
            .env("HOLON_MOCK_PAYLOAD_DIR", self.home.path().join("payload"))
            .env("SMOKE_TIMEOUT_SECS", smoke_timeout_secs.to_string())
            .output()
            .expect("run channel-upgrade.sh with mocks");
        (
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    }

    fn status_calls(&self) -> usize {
        self.status_calls
            .exists()
            .then(|| fs::read_to_string(&self.status_calls).unwrap())
            .and_then(|text| text.trim().parse().ok())
            .unwrap_or(0)
    }

    fn restarted(&self) -> bool {
        self.state_dir.join("restarted").exists()
    }
}

fn build_release_payload(payload_dir: &Path) {
    let staging = payload_dir.parent().unwrap().join("tarball-stage");
    fs::create_dir_all(&staging).unwrap();
    fs::create_dir_all(payload_dir).unwrap();
    write_executable(&staging.join("holon"), NEW_HOLON_STUB);

    let tar_path = payload_dir.join(ASSET);
    let file = fs::File::create(&tar_path).unwrap();
    let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::default());
    let mut archive = tar::Builder::new(encoder);
    archive
        .append_path_with_name(staging.join("holon"), "holon")
        .unwrap();
    archive.into_inner().unwrap().finish().unwrap();

    let digest = hex(&Sha256::digest(&fs::read(&tar_path).unwrap()));
    fs::write(
        payload_dir.join("checksums.txt"),
        format!("{digest}  ./{ASSET}\n"),
    )
    .unwrap();
    fs::write(
        payload_dir.join("releases.json"),
        r#"[{"draft": false, "prerelease": false, "tag_name": "v9.9.9", "body": ""}]"#,
    )
    .unwrap();
}

fn write_status_response(run: &UpgraderRun, seq: Option<u32>, body: &str) {
    let path = match seq {
        Some(n) => run.state_dir.join("status").join(format!("{n}.json")),
        None => run.state_dir.join("steady.json"),
    };
    let mut file = fs::File::create(path).unwrap();
    file.write_all(body.as_bytes()).unwrap();
}

fn healthy_status_variant(change: impl FnOnce(&mut serde_json::Value)) -> String {
    let mut status: serde_json::Value = serde_json::from_str(HEALTHY_STATUS).unwrap();
    change(&mut status["data"]);
    serde_json::to_string(&status).unwrap()
}

#[test]
fn missing_mock_fails_before_the_upgrader_runs() {
    for mock in ["systemctl", "curl", "pgrep"] {
        let run = UpgraderRun::new();
        fs::remove_file(run.mock_dir.join(mock)).unwrap();

        let (code, stdout, stderr) = run.run(2);

        assert_ne!(
            code, 0,
            "missing {mock}: stdout:\n{stdout}\nstderr:\n{stderr}"
        );
        assert!(
            stderr.contains(&format!("upgrade fixture isolation: {mock} must resolve")),
            "{stderr}"
        );
        assert!(stdout.is_empty(), "{stdout}");
        assert!(!run.restarted());
        assert_eq!(run.status_calls(), 0);
        assert_eq!(
            fs::read_to_string(run.bin_dir.join("holon")).unwrap(),
            OLD_HOLON_STUB
        );
        assert!(!run.bin_dir.join("holon.prev").exists());
    }
}

#[test]
fn starting_then_healthy_with_zero_quarantine_passes() {
    let run = UpgraderRun::new();
    write_status_response(&run, Some(1), STARTING_STATUS);
    write_status_response(&run, Some(2), STARTING_STATUS);
    write_status_response(&run, None, HEALTHY_STATUS);

    let (code, stdout, stderr) = run.run(15);

    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert!(stdout.contains("installed 9.9.9 into"), "{stdout}");
    assert!(stdout.contains("daemon healthy on 9.9.9"), "{stdout}");
    assert!(run.restarted(), "the restart step must have run");
    assert!(
        run.status_calls() >= 3,
        "readiness must be polled until healthy, saw {} calls",
        run.status_calls()
    );
    assert!(
        run.bin_dir.join("holon.prev").is_file(),
        "the previous binary must be kept as holon.prev"
    );
}

#[test]
fn timing_out_in_starting_fails_with_phase_and_recovery_hint() {
    let run = UpgraderRun::new();
    write_status_response(&run, None, STARTING_STATUS);
    let status: serde_json::Value = serde_json::from_str(STARTING_STATUS).unwrap();
    let phase = status["data"]["startup"]["phase"].as_str().unwrap();
    assert_ne!(phase, "ready");

    let (code, stdout, stderr) = run.run(2);

    assert_ne!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert!(stdout.contains("installed 9.9.9 into"), "{stdout}");
    assert!(
        stderr.contains("readiness timed out after 2s"),
        "stderr must name the timeout:\n{stderr}"
    );
    assert!(
        stderr.contains(&format!("phase={phase}")),
        "stderr must name the stuck phase:\n{stderr}"
    );
    assert!(
        stderr.contains("holon.prev"),
        "stderr must point at the recovery path:\n{stderr}"
    );
    assert!(
        !stdout.contains("daemon healthy"),
        "a stuck startup must not be announced healthy:\n{stdout}"
    );
    assert!(run.restarted(), "the mock restart must precede the timeout");
}

#[test]
fn healthy_with_quarantined_agents_fails() {
    let run = UpgraderRun::new();
    let payload = healthy_status_variant(|data| {
        data["activity"]["quarantined_agent_count"] = 2.into();
    });
    write_status_response(&run, None, &payload);

    let (code, stdout, stderr) = run.run(15);

    assert_ne!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert!(
        stdout.contains("installed 9.9.9 into"),
        "the failure must come from the post-restart gate, not an earlier step:\n{stdout}"
    );
    assert!(
        stderr.contains("quarantined_agent_count=2"),
        "stderr must name the quarantine count:\n{stderr}"
    );
    assert!(
        !stdout.contains("daemon healthy"),
        "a quarantined daemon must not be announced healthy:\n{stdout}"
    );
    assert!(
        run.restarted(),
        "the mock restart must precede the quarantine failure"
    );
    assert_eq!(
        run.status_calls(),
        1,
        "the quarantine assertion must fail on the first healthy status"
    );
}

#[test]
fn healthy_with_unavailable_activity_fails() {
    let payload = healthy_status_variant(|data| {
        data.as_object_mut().unwrap().remove("activity");
    });
    assert_healthy_gate_rejects(&payload, "healthy status did not include runtime activity");
}

#[test]
fn healthy_with_invalid_quarantine_count_fails() {
    for count in [
        None,
        Some(serde_json::json!("0")),
        Some(serde_json::json!(-1)),
        Some(serde_json::json!(0.5)),
    ] {
        let payload = healthy_status_variant(|data| {
            let activity = data["activity"].as_object_mut().unwrap();
            if let Some(count) = count {
                activity.insert("quarantined_agent_count".into(), count);
            } else {
                activity.remove("quarantined_agent_count");
            }
        });
        assert_healthy_gate_rejects(
            &payload,
            "healthy status did not include a valid quarantined_agent_count",
        );
    }
}

fn assert_healthy_gate_rejects(payload: &str, reason: &str) {
    let run = UpgraderRun::new();
    write_status_response(&run, None, payload);
    let (code, stdout, stderr) = run.run(15);
    assert_ne!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert!(!stdout.contains("daemon healthy"), "{stdout}");
    assert!(stderr.contains(reason), "{stderr}");
    assert!(run.restarted());
    assert_eq!(run.status_calls(), 1);
}
