//! Manual end-to-end probe. No credentials, peer IDs, or harness output are printed.

use std::io::ErrorKind;
use std::path::Path;

use chrono::Utc;
use serde::Serialize;
use tokio::time::{timeout_at, Instant as Deadline};

use super::*;
use crate::config::AppConfig;
use crate::host::{AgentBootstrapExecution, RuntimeHost};
use crate::provider::test_support::ScriptedAgentProvider;
use crate::run_once::{run_once_with_host, RunFinalStatus, RunOnceRequest, RunOnceResponse};
use crate::runtime::RuntimeHandle;
use crate::system::{WorkspaceAccessMode, WorkspaceProjectionKind};
use crate::types::{AgentExecutionDriver, AgentExecutionDriverKind, AuthorityClass};

const AGENT: &str = "real-agy-smoke";
const FILE: &str = "acp-smoke.txt";
const CONTENT: &str = "holon acp smoke\n";
const TOTAL: Duration = Duration::from_secs(300);
const CLEANUP: Duration = Duration::from_secs(30);

#[derive(Clone)]
struct ObservedPeer {
    process: Arc<tokio::sync::Mutex<Box<dyn RunningProcess>>>,
    group: Option<Arc<dyn RegisteredProcessGroupProbe>>,
    handshake: Option<ObservedHandshake>,
    resumed: bool,
}

#[derive(Clone, Copy, Serialize)]
struct ObservedHandshake {
    protocol: u32,
    session_resume: bool,
    load_session: bool,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum SessionPath {
    ReuseResident,
    NewNoPersistedSession,
    NewBindingMismatch,
    NewNoContinuationCapability,
    ResumeRequested,
    ResumeSucceeded,
    NewAfterResumeNotFound,
    ResumeUnsupportedUseLoad,
    ResumeFailed,
    LoadRequested,
    LoadSucceeded,
    NewAfterLoadNotFound,
    LoadFailed,
}

pub(crate) struct Observation {
    peers: Vec<ObservedPeer>,
    second_turn_session_paths: Option<Vec<SessionPath>>,
    marker: String,
    second_prompt_excludes_marker: Option<bool>,
}

fn observe(runtime: &RuntimeHandle, f: impl FnOnce(&mut Observation)) {
    if let Some(bridge) = &runtime.inner.host_bridge {
        bridge.observe_acp(f);
    }
}

pub(super) fn observe_spawn(
    runtime: &RuntimeHandle,
    process: &Arc<tokio::sync::Mutex<Box<dyn RunningProcess>>>,
    group: Option<&Arc<dyn RegisteredProcessGroupProbe>>,
) {
    observe(runtime, |observation| {
        observation.peers.push(ObservedPeer {
            process: Arc::clone(process),
            group: group.cloned(),
            handshake: None,
            resumed: false,
        });
    });
}

pub(super) fn observe_initialize(runtime: &RuntimeHandle, handshake: &holon_acp::Handshake) {
    observe(runtime, |observation| {
        if let Some(peer) = observation.peers.last_mut() {
            peer.handshake = Some(ObservedHandshake {
                protocol: handshake.protocol_version,
                session_resume: handshake.supports_resume(),
                load_session: handshake.supports_load(),
            });
        }
    });
}

pub(super) fn observe_session_path(runtime: &RuntimeHandle, path: SessionPath) {
    observe(runtime, |observation| {
        if matches!(path, SessionPath::ResumeSucceeded) {
            if let Some(peer) = observation.peers.last_mut() {
                peer.resumed = true;
            }
        }
        if let Some(paths) = observation.second_turn_session_paths.as_mut() {
            paths.push(path);
        }
    });
}

pub(super) fn observe_prompt(runtime: &RuntimeHandle, prompt: &str) {
    observe(runtime, |observation| {
        if observation.second_turn_session_paths.is_some() {
            let excludes_marker = !prompt.contains(&observation.marker);
            observation.second_prompt_excludes_marker =
                Some(observation.second_prompt_excludes_marker.unwrap_or(true) && excludes_marker);
        }
    });
}

fn peers(host: &RuntimeHost) -> Vec<ObservedPeer> {
    host.inner
        .acp_smoke
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .peers
        .clone()
}

fn initialized(peer: &ObservedPeer) -> bool {
    peer.handshake
        .is_some_and(|handshake| handshake.protocol == holon_acp::ACP_PROTOCOL_VERSION)
}

async fn exited(peer: &ObservedPeer) -> bool {
    matches!(peer.process.lock().await.try_status().await, Ok(Some(_)))
        && process_group_is_empty(peer.group.as_ref())
}

#[derive(Default, Serialize)]
struct Evidence {
    utc: String,
    holon_sha: Option<String>,
    agy_version: Option<String>,
    elapsed_ms: u128,
    verdict: &'static str,
    stage: &'static str,
    reason: &'static str,
    handshakes: Vec<Option<ObservedHandshake>>,
    second_turn_session_paths: Option<Vec<SessionPath>>,
    file: &'static str,
    expected_content: &'static str,
    disk_match: Option<bool>,
    changed_files: Option<Vec<String>>,
    old_peer_exited: Option<bool>,
    resume_ok: Option<bool>,
    second_prompt_excludes_marker: Option<bool>,
    context_match: Option<bool>,
    cleanup_ok: Option<bool>,
}

type Check = std::result::Result<(), (&'static str, &'static str)>;

async fn version(program: &str, args: &[&str]) -> std::io::Result<String> {
    let output = tokio::process::Command::new(program)
        .args(args)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .kill_on_drop(true)
        .output()
        .await?;
    let value = String::from_utf8_lossy(&output.stdout);
    let value = value.trim().strip_prefix("agy ").unwrap_or(value.trim());
    let safe_version = if program == "git" {
        matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
    } else {
        value.len() <= 64
            && value.as_bytes().first().is_some_and(u8::is_ascii_digit)
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-+".contains(&b))
    };
    if !output.status.success() || !safe_version {
        return Err(std::io::Error::other("unexpected version output"));
    }
    Ok(value.to_string())
}

fn check_turn(response: &RunOnceResponse) -> Check {
    if response.final_status == RunFinalStatus::Completed {
        Ok(())
    } else if response
        .failure_artifact
        .as_ref()
        .is_some_and(|failure| failure.kind == "auth_error")
    {
        Err(("BLOCKED", "ACP explicitly requires authentication"))
    } else {
        Err(("FAIL", "Holon did not complete the ACP turn"))
    }
}

async fn two_turns(
    host: &RuntimeHost,
    runtime: &RuntimeHandle,
    workspace: &Path,
    marker: &str,
    evidence: &mut Evidence,
) -> Check {
    let request = |text| RunOnceRequest {
        text,
        authority_class: AuthorityClass::OperatorInstruction,
        agent_id: Some(AGENT.into()),
        create_agent: false,
        template: None,
        max_turns: Some(1),
        timeout_seconds: None,
        wait_for_tasks: false,
        // Keep the exclusive temporary workspace binding set by the fixture.
        workspace_root: None,
        cwd: None,
    };

    evidence.stage = "first_turn";
    let first = run_once_with_host(
        host.clone(),
        request(format!(
            "In the current workspace, create only {FILE} containing exactly `holon acp smoke` \
             followed by one LF. Remember this conversation marker for my next message: {marker}. \
             Do not write the marker to any file. Reply with only OK when done."
        )),
    )
    .await
    .map_err(|_| ("FAIL", "run_once failed"))?;
    evidence.changed_files = Some(first.changed_files.clone());
    check_turn(&first)?;

    evidence.stage = "first_turn_assertions";
    let disk_match =
        std::fs::read(workspace.join(FILE)).is_ok_and(|bytes| bytes == CONTENT.as_bytes());
    evidence.disk_match = Some(disk_match);
    let first_peers = peers(host);
    let [old] = first_peers.as_slice() else {
        return Err(("FAIL", "first turn did not spawn exactly one peer"));
    };
    if !initialized(old) || !disk_match {
        return Err(("FAIL", "first handshake or file bytes did not match"));
    }

    evidence.stage = "retire_first_peer";
    runtime.retire_acp_session("real-agy-smoke").await;
    let old_exited = exited(old).await;
    evidence.old_peer_exited = Some(old_exited);
    if !old_exited {
        return Err(("FAIL", "first peer exit could not be verified"));
    }

    evidence.stage = "second_turn";
    host.inner
        .acp_smoke
        .lock()
        .unwrap()
        .as_mut()
        .unwrap()
        .second_turn_session_paths = Some(Vec::new());
    let second = run_once_with_host(
        host.clone(),
        request("Without using tools, reply with only the exact conversation marker I asked you to remember.".into()),
    )
    .await
    .map_err(|_| ("FAIL", "run_once failed"))?;
    let observed = peers(host);
    let resumed = matches!(observed.as_slice(), [_, new] if initialized(new) && new.resumed);
    evidence.resume_ok = Some(resumed);
    check_turn(&second)?;
    evidence.stage = "resume_assertions";
    let context_matches = second.final_text.trim() == marker;
    evidence.context_match = Some(context_matches);
    let prompt_excludes_marker = host
        .inner
        .acp_smoke
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .second_prompt_excludes_marker;
    if !resumed || !context_matches || prompt_excludes_marker != Some(true) {
        return Err((
            "FAIL",
            "new peer did not prove both session/resume and context continuity",
        ));
    }
    Ok(())
}

#[tokio::test]
async fn real_agy_acp_smoke() {
    if std::env::var("HOLON_ACP_REAL_AGY").as_deref() != Ok("1") {
        println!("SKIPPED: HOLON_ACP_REAL_AGY is not 1");
        return;
    }

    let started = Deadline::now();
    let deadline = started + TOTAL;
    let mut evidence = Evidence {
        utc: Utc::now().to_rfc3339(),
        stage: "preflight",
        file: FILE,
        expected_content: CONTENT,
        ..Evidence::default()
    };
    let mut home = None;
    let mut workspace = None;
    let mut host = None;
    let mut runtime = None;
    let checks = timeout_at(deadline - CLEANUP, async {
        evidence.holon_sha = Some(
            version("git", &["rev-parse", "HEAD"])
                .await
                .map_err(|_| ("FAIL", "could not identify Holon checkout"))?,
        );
        evidence.agy_version = Some(match version("agy", &["--version"]).await {
            Ok(version) => version,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Err(("BLOCKED", "agy is not on PATH"));
            }
            Err(_) => return Err(("FAIL", "agy --version failed")),
        });

        evidence.stage = "setup";
        let home_path = home
            .insert(tempfile::tempdir().map_err(|_| ("FAIL", "temp home"))?)
            .path();
        let workspace_path = workspace
            .insert(tempfile::tempdir().map_err(|_| ("FAIL", "temp workspace"))?)
            .path();
        let setup_error = ("FAIL", "could not initialize temporary Holon runtime");
        let mut config =
            AppConfig::load_with_home_for_config_inspection(Some(home_path.to_path_buf()))
                .map_err(|_| setup_error)?;
        config.workspace_dir = workspace_path.to_path_buf();
        config.socket_path = home_path.join("run/holon.sock");
        // The native provider is not used by an ACP driver. Do not require
        // native credentials or let a fixture mistake call a second provider.
        let host = host.insert(
            RuntimeHost::new_with_provider(
                config,
                Arc::new(ScriptedAgentProvider::new(Vec::new())),
            )
            .map_err(|_| setup_error)?,
        );
        host.create_public_named_agent_with_name(
            AGENT,
            None,
            None,
            None,
            None,
            AgentBootstrapExecution::Inline,
            false,
        )
        .await
        .map_err(|_| setup_error)?;
        let runtime = runtime.insert(
            host.get_public_agent_for_external_ingress(AGENT)
                .await
                .map_err(|_| setup_error)?,
        );
        let binding = host
            .ensure_workspace_entry(workspace_path.to_path_buf())
            .map_err(|_| setup_error)?;
        runtime
            .attach_workspace(&binding)
            .await
            .map_err(|_| setup_error)?;
        runtime
            .enter_workspace(
                &binding,
                WorkspaceProjectionKind::CanonicalRoot,
                WorkspaceAccessMode::ExclusiveWrite,
                Some(workspace_path.to_path_buf()),
                None,
            )
            .await
            .map_err(|_| setup_error)?;
        runtime
            .apply_execution_driver(AgentExecutionDriver {
                kind: AgentExecutionDriverKind::Acp,
                harness_profile: Some(holon_acp::antigravity::NAME.into()),
                role: None,
            })
            .await
            .map_err(|_| setup_error)?;
        let marker = format!("ACPSMOKE-{}", uuid::Uuid::new_v4().simple());
        *host.inner.acp_smoke.lock().unwrap() = Some(Observation {
            marker: marker.clone(),
            peers: Vec::new(),
            second_turn_session_paths: None,
            second_prompt_excludes_marker: None,
        });
        two_turns(host, runtime, workspace_path, &marker, &mut evidence).await
    })
    .await
    .unwrap_or(Err((
        "FAIL",
        "execution deadline exceeded; reserved time for cleanup",
    )));

    // Shutdown first to stop turn execution. Still attempt to reap every observed
    // process if shutdown fails or times out.
    let host_stopped = if let Some(host) = &host {
        matches!(
            timeout_at(deadline - Duration::from_secs(12), host.shutdown()).await,
            Ok(Ok(()))
        )
    } else {
        true
    };
    let observed = host
        .as_ref()
        .and_then(|host| host.inner.acp_smoke.lock().unwrap().take());
    let observed_peers = if let Some(observed) = observed {
        evidence.handshakes = observed.peers.iter().map(|peer| peer.handshake).collect();
        evidence.second_turn_session_paths = observed.second_turn_session_paths;
        evidence.second_prompt_excludes_marker = observed.second_prompt_excludes_marker;
        observed.peers
    } else {
        Vec::new()
    };
    let processes_stopped = matches!(
        timeout_at(deadline, async {
            let mut stopped = true;
            for peer in &observed_peers {
                if !exited(peer).await {
                    reap_process(&peer.process, peer.group.as_ref()).await;
                }
                stopped &= exited(peer).await;
            }
            stopped
        })
        .await,
        Ok(true)
    );
    drop(runtime);
    drop(host);
    let workspace_removed = workspace.is_none_or(|directory| directory.close().is_ok());
    let home_removed = home.is_none_or(|directory| directory.close().is_ok());
    let cleanup_ok = host_stopped && processes_stopped && workspace_removed && home_removed;
    evidence.cleanup_ok = Some(cleanup_ok);
    evidence.elapsed_ms = started.elapsed().as_millis();
    (evidence.verdict, evidence.reason) = if !cleanup_ok || Deadline::now() >= deadline {
        evidence.stage = "cleanup";
        (
            "FAIL",
            "cleanup or five-minute deadline could not be verified",
        )
    } else {
        checks.err().unwrap_or(("PASS", "both ACP turns verified"))
    };
    println!("{}", serde_json::to_string(&evidence).unwrap());
    assert_eq!(evidence.verdict, "PASS", "see sanitized ACP smoke evidence");
}
