use super::*;
use std::collections::BTreeMap;
use tempfile::tempdir;

#[cfg(unix)]
use crate::{context::ContextConfig, provider::StubProvider, runtime::RuntimeHandle};
#[cfg(unix)]
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

#[cfg(unix)]
fn synthetic_host_env(host_tmp: &Path) -> BTreeMap<String, String> {
    let mut env = current_process_env();
    let host_tmp_str = host_tmp.to_string_lossy().into_owned();
    env.insert("TMPDIR".into(), host_tmp_str.clone());
    env.insert("TMP".into(), host_tmp_str.clone());
    env.insert("TEMP".into(), host_tmp_str);
    env.insert("NON_ALLOWLIST_MARKER".into(), "host-secret".into());
    env.insert("HOLON_CONTROL_TOKEN".into(), "host-token".into());
    env.insert("GEMINI_API_KEY".into(), "allowlisted-api-key".into());
    env
}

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

#[cfg(unix)]
fn execution(root: &Path) -> EffectiveExecution {
    let view = crate::system::WorkspaceView::new(
        Some("ws-acp-tmp".into()),
        root.to_path_buf(),
        root.to_path_buf(),
        root.to_path_buf(),
        None,
        Some(crate::system::WorkspaceAccessMode::ExclusiveWrite),
        crate::system::WorkspaceProjectionKind::CanonicalRoot,
        None,
    )
    .expect("workspace view");
    EffectiveExecution {
        profile: crate::system::ExecutionProfile::default(),
        workspace: view,
        scope: crate::system::ExecutionScopeKind::AgentTurn,
        attached_workspaces: Vec::new(),
    }
}

#[cfg(unix)]
fn unattended_gate(exec: &EffectiveExecution) -> AcpPermissionGate {
    AcpPermissionGate::new(exec, AcpPermissionMode::Unattended, None)
}

#[cfg(unix)]
fn antigravity_binding() -> AcpDriverBinding {
    AcpDriverBinding {
        profile: holon_acp::antigravity::NAME.to_string(),
        role: None,
    }
}

#[cfg(unix)]
fn runtime_in(agent_id: &str, home: &Path, workspace: &Path) -> RuntimeHandle {
    RuntimeHandle::new(
        agent_id,
        home.to_path_buf(),
        workspace.to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        ContextConfig::default(),
    )
    .unwrap()
}

#[cfg(unix)]
fn write_executable_script(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    fs::write(path, body).expect("write script");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod script");
}

#[cfg(unix)]
async fn wait_for_file(path: &Path) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !path.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {path:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[cfg(unix)]
fn parse_env_file(path: &Path) -> BTreeMap<String, String> {
    fs::read_to_string(path)
        .expect("read env dump")
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

#[cfg(unix)]
fn config_for_script(
    script: &Path,
    profile_env: BTreeMap<String, String>,
) -> crate::config::AcpConfigFile {
    let mut overrides = crate::config::AcpHarnessProfileConfigFile::default();
    overrides.program = Some(script.to_string_lossy().into_owned());
    overrides.env = Some(profile_env);
    let mut config = crate::config::AcpConfigFile::default();
    config
        .profiles
        .insert(holon_acp::antigravity::NAME.to_string(), overrides);
    config
}

#[cfg(unix)]
#[tokio::test]
async fn acp_harness_child_process_rebuild_and_two_agents_isolate_agent_tmp_and_keep_allowlist() {
    use std::os::unix::fs::PermissionsExt;

    let home_a = tempdir().unwrap();
    let ws_a = tempdir().unwrap();
    let runtime_a = runtime_in("acp-agent-a", home_a.path(), ws_a.path());
    let home_b = tempdir().unwrap();
    let ws_b = tempdir().unwrap();
    let runtime_b = runtime_in("acp-agent-b", home_b.path(), ws_b.path());
    let work_a = tempdir().unwrap();
    let work_b = tempdir().unwrap();
    let host_tmp = tempdir().unwrap();
    let host_env = synthetic_host_env(host_tmp.path());
    let host_tmpdir_before = std::env::var_os("TMPDIR");

    let expected_a = std::path::absolute(runtime_a.agent_home())
        .unwrap()
        .join("tmp");
    let expected_b = std::path::absolute(runtime_b.agent_home())
        .unwrap()
        .join("tmp");

    let exec_a = execution(work_a.path());
    let harness_env_out = work_a.path().join("harness-env.txt");
    let child_env_out = work_a.path().join("child-env.txt");
    let created_file_out = work_a.path().join("created-temp.txt");
    let script = work_a.path().join("mock-acp-harness.sh");
    write_executable_script(
        &script,
        "#!/bin/sh\nset -eu\nenv > \"$HARNESS_ENV_OUT\"\nsh -c 'env > \"$CHILD_ENV_OUT\"; python3 -c \"import tempfile; f = tempfile.NamedTemporaryFile(prefix=\\\"acp-probe-\\\", delete=False); f.write(b\\\"ok\\\"); f.close(); print(f.name)\" > \"$CREATED_FILE_OUT\"'\n",
    );

    let mut env_map = BTreeMap::new();
    env_map.insert(
        "HARNESS_ENV_OUT".into(),
        harness_env_out.to_string_lossy().into_owned(),
    );
    env_map.insert(
        "CHILD_ENV_OUT".into(),
        child_env_out.to_string_lossy().into_owned(),
    );
    env_map.insert(
        "CREATED_FILE_OUT".into(),
        created_file_out.to_string_lossy().into_owned(),
    );
    let config_a = config_for_script(&script, env_map);
    let profile_a =
        resolve_profile_with_host_env(&config_a, &antigravity_binding(), &exec_a, &host_env)
            .unwrap();
    let control_a = runtime_a
        .resolve_acp_control_env(
            "acp-agent-a",
            crate::types::AuthorityClass::OperatorInstruction,
        )
        .await
        .unwrap();

    // 1. Initial spawn prepares `<agent_home>/tmp` (0700), injects TMPDIR into harness + child,
    //    creates temp file inside `<agent_home>/tmp`, does not inherit host TMPDIR/TMP/TEMP,
    //    and preserves allowlist filtering.
    let _ = fs::remove_dir_all(&expected_a);
    let spawned = spawn_harness(
        &runtime_a,
        &profile_a,
        &exec_a,
        Arc::new(unattended_gate(&exec_a)),
        &control_a,
    )
    .await
    .unwrap();
    wait_for_file(&created_file_out).await;
    let _ = spawned.process.lock().await.wait().await;

    let seen_harness = parse_env_file(&harness_env_out);
    let seen_child = parse_env_file(&child_env_out);
    assert_eq!(
        seen_harness.get("TMPDIR").map(Path::new),
        Some(expected_a.as_path())
    );
    assert_eq!(
        seen_child.get("TMPDIR").map(Path::new),
        Some(expected_a.as_path())
    );
    assert!(
        !seen_harness.contains_key("TMP"),
        "host TMP must not leak: {seen_harness:?}"
    );
    assert!(
        !seen_harness.contains_key("TEMP"),
        "host TEMP must not leak: {seen_harness:?}"
    );
    assert!(
        seen_harness.contains_key("PATH"),
        "allowlisted PATH must remain"
    );
    assert_eq!(
        seen_harness.get("GEMINI_API_KEY").map(String::as_str),
        Some("allowlisted-api-key")
    );
    assert!(!seen_harness.contains_key("NON_ALLOWLIST_MARKER"));
    assert!(!seen_harness.contains_key("HOLON_CONTROL_TOKEN"));
    assert_eq!(
        fs::symlink_metadata(&expected_a)
            .unwrap()
            .permissions()
            .mode()
            & 0o7777,
        0o700
    );
    let created_a = PathBuf::from(fs::read_to_string(&created_file_out).unwrap().trim());
    assert!(created_a.is_file());
    assert_eq!(
        fs::canonicalize(created_a.parent().unwrap()).unwrap(),
        fs::canonicalize(&expected_a).unwrap()
    );

    // 2. Rebuild / subsequent spawn re-prepares `<agent_home>/tmp` (e.g. if removed or widened to 0755).
    fs::remove_file(&created_file_out).unwrap();
    fs::set_permissions(&expected_a, fs::Permissions::from_mode(0o755)).unwrap();
    let rebuilt = spawn_harness(
        &runtime_a,
        &profile_a,
        &exec_a,
        Arc::new(unattended_gate(&exec_a)),
        &control_a,
    )
    .await
    .unwrap();
    wait_for_file(&created_file_out).await;
    let _ = rebuilt.process.lock().await.wait().await;
    assert_eq!(
        fs::symlink_metadata(&expected_a)
            .unwrap()
            .permissions()
            .mode()
            & 0o7777,
        0o700,
        "rebuilt ACP harness must tighten tmp permissions back to 0700"
    );

    // 3. Second agent (`acp-agent-b`) isolates into its own `<agent_home>/tmp`.
    let exec_b = execution(work_b.path());
    let harness_env_b = work_b.path().join("harness-b-env.txt");
    let child_env_b = work_b.path().join("child-b-env.txt");
    let created_b_out = work_b.path().join("created-b-temp.txt");
    let mut env_b = BTreeMap::new();
    env_b.insert(
        "HARNESS_ENV_OUT".into(),
        harness_env_b.to_string_lossy().into_owned(),
    );
    env_b.insert(
        "CHILD_ENV_OUT".into(),
        child_env_b.to_string_lossy().into_owned(),
    );
    env_b.insert(
        "CREATED_FILE_OUT".into(),
        created_b_out.to_string_lossy().into_owned(),
    );
    let config_b = config_for_script(&script, env_b);
    let profile_b =
        resolve_profile_with_host_env(&config_b, &antigravity_binding(), &exec_b, &host_env)
            .unwrap();
    let control_b = runtime_b
        .resolve_acp_control_env(
            "acp-agent-b",
            crate::types::AuthorityClass::OperatorInstruction,
        )
        .await
        .unwrap();
    let spawned_b = spawn_harness(
        &runtime_b,
        &profile_b,
        &exec_b,
        Arc::new(unattended_gate(&exec_b)),
        &control_b,
    )
    .await
    .unwrap();
    wait_for_file(&created_b_out).await;
    let _ = spawned_b.process.lock().await.wait().await;

    let seen_b = parse_env_file(&harness_env_b);
    assert_eq!(
        seen_b.get("TMPDIR").map(Path::new),
        Some(expected_b.as_path())
    );
    let created_b = PathBuf::from(fs::read_to_string(&created_b_out).unwrap().trim());
    assert_eq!(
        fs::canonicalize(created_b.parent().unwrap()).unwrap(),
        fs::canonicalize(&expected_b).unwrap()
    );
    assert_ne!(
        fs::canonicalize(created_b.parent().unwrap()).unwrap(),
        fs::canonicalize(&expected_a).unwrap()
    );
    assert!(
        fs::read_dir(host_tmp.path()).unwrap().next().is_none(),
        "host temp dir must stay empty"
    );
    assert_eq!(std::env::var_os("TMPDIR"), host_tmpdir_before);
}

#[cfg(unix)]
#[tokio::test]
async fn acp_profile_override_long_path_and_external_dir_untouched() {
    use std::os::unix::fs::PermissionsExt;

    let host_tmp = tempdir().unwrap();
    let host_env = synthetic_host_env(host_tmp.path());

    // Long agent_home (> 110 bytes) injected verbatim when no profile override is set.
    let outer = tempdir().unwrap();
    let long_home = outer
        .path()
        .join("acp-long-home-segment-one-0123456789")
        .join("acp-long-home-segment-two-0123456789")
        .join("acp-long-home-segment-three-0123456789");
    fs::create_dir_all(&long_home).unwrap();
    let ws = tempdir().unwrap();
    let runtime = runtime_in("acp-long", &long_home, ws.path());
    let expected_long = std::path::absolute(runtime.agent_home())
        .unwrap()
        .join("tmp");
    assert!(expected_long.to_string_lossy().len() > 110);

    let work = tempdir().unwrap();
    let exec = execution(work.path());
    let env_out = work.path().join("env.txt");
    let script = work.path().join("dump-env.sh");
    write_executable_script(&script, "#!/bin/sh\nenv > \"$DUMP_OUT\"\n");

    let mut base_env = BTreeMap::new();
    base_env.insert("DUMP_OUT".into(), env_out.to_string_lossy().into_owned());
    let config_default = config_for_script(&script, base_env.clone());
    let profile_default =
        resolve_profile_with_host_env(&config_default, &antigravity_binding(), &exec, &host_env)
            .unwrap();
    let control = runtime
        .resolve_acp_control_env(
            "acp-long",
            crate::types::AuthorityClass::OperatorInstruction,
        )
        .await
        .unwrap();

    let spawned = spawn_harness(
        &runtime,
        &profile_default,
        &exec,
        Arc::new(unattended_gate(&exec)),
        &control,
    )
    .await
    .unwrap();
    wait_for_file(&env_out).await;
    let _ = spawned.process.lock().await.wait().await;
    assert_eq!(
        parse_env_file(&env_out).get("TMPDIR").map(Path::new),
        Some(expected_long.as_path())
    );

    // Explicit short external override in profile env wins and is NOT created/chmodded/cleaned.
    fs::remove_file(&env_out).unwrap();
    let external_parent = tempdir().unwrap();
    let existing_external = external_parent.path().join("short-ext");
    fs::create_dir(&existing_external).unwrap();
    fs::set_permissions(&existing_external, fs::Permissions::from_mode(0o755)).unwrap();
    let sentinel = existing_external.join("keep");
    fs::write(&sentinel, "stay").unwrap();

    let mut override_env = base_env.clone();
    override_env.insert(
        "TMPDIR".into(),
        existing_external.to_string_lossy().into_owned(),
    );
    let config_override = config_for_script(&script, override_env);
    let profile_override =
        resolve_profile_with_host_env(&config_override, &antigravity_binding(), &exec, &host_env)
            .unwrap();
    let spawned2 = spawn_harness(
        &runtime,
        &profile_override,
        &exec,
        Arc::new(unattended_gate(&exec)),
        &control,
    )
    .await
    .unwrap();
    wait_for_file(&env_out).await;
    let _ = spawned2.process.lock().await.wait().await;
    assert_eq!(
        parse_env_file(&env_out).get("TMPDIR").map(Path::new),
        Some(existing_external.as_path())
    );
    assert_eq!(fs::read_to_string(&sentinel).unwrap(), "stay");
    assert_eq!(
        fs::symlink_metadata(&existing_external)
            .unwrap()
            .permissions()
            .mode()
            & 0o7777,
        0o755,
        "explicit external TMPDIR permissions must not be rewritten"
    );

    // Non-existent explicit external TMPDIR is not created by runtime.
    fs::remove_file(&env_out).unwrap();
    let uncreated_external = external_parent.path().join("does-not-exist");
    let mut uncreated_env = base_env;
    uncreated_env.insert(
        "TMPDIR".into(),
        uncreated_external.to_string_lossy().into_owned(),
    );
    let config_uncreated = config_for_script(&script, uncreated_env);
    let profile_uncreated =
        resolve_profile_with_host_env(&config_uncreated, &antigravity_binding(), &exec, &host_env)
            .unwrap();
    let spawned3 = spawn_harness(
        &runtime,
        &profile_uncreated,
        &exec,
        Arc::new(unattended_gate(&exec)),
        &control,
    )
    .await
    .unwrap();
    wait_for_file(&env_out).await;
    let _ = spawned3.process.lock().await.wait().await;
    assert_eq!(
        parse_env_file(&env_out).get("TMPDIR").map(Path::new),
        Some(uncreated_external.as_path())
    );
    assert!(
        !uncreated_external.exists(),
        "runtime must not create an explicit external TMPDIR"
    );
}

#[test]
fn acp_harness_launch_env_windows_mixed_case_and_partial_overrides() {
    let agent_home = tempdir().unwrap();
    let expected = std::path::absolute(agent_home.path())
        .unwrap()
        .join("tmp")
        .to_string_lossy()
        .into_owned();
    let control = AcpControlEnv {
        agent_id: "win-agent".to_string(),
        agent_home: agent_home.path().to_path_buf(),
        authority_class: crate::types::AuthorityClass::OperatorInstruction,
        external_trigger_url: None,
        deployment_env: Vec::new(),
    };

    let mut host_env = BTreeMap::new();
    host_env.insert("PATH".to_string(), r"C:\Windows\System32".to_string());
    host_env.insert("TMPDIR".to_string(), r"C:\HostTmpDir".to_string());
    host_env.insert("TMP".to_string(), r"C:\HostTmp".to_string());
    host_env.insert("TEMP".to_string(), r"C:\HostTemp".to_string());

    // 1. No profile override: host temp vars are dropped and all three Windows keys use `<agent_home>/tmp`.
    let env_default =
        harness_launch_env_for_platform(&host_env, &BTreeMap::new(), &control, true).unwrap();
    let map_default: BTreeMap<String, String> = env_default.into_iter().collect();
    assert_eq!(map_default.get("TMPDIR"), Some(&expected));
    assert_eq!(map_default.get("TMP"), Some(&expected));
    assert_eq!(map_default.get("TEMP"), Some(&expected));
    assert_eq!(
        map_default.get("PATH").map(String::as_str),
        Some(r"C:\Windows\System32")
    );

    // 2. Partial mixed-case override (`Temp`): preserves `Temp`, injects `TMPDIR` and `TMP` with agent default.
    let mut partial_profile = BTreeMap::new();
    partial_profile.insert("Temp".to_string(), r"C:\ShortWin".to_string());
    let env_partial =
        harness_launch_env_for_platform(&host_env, &partial_profile, &control, true).unwrap();
    let map_partial: BTreeMap<String, String> = env_partial.into_iter().collect();
    assert_eq!(
        map_partial.get("Temp").map(String::as_str),
        Some(r"C:\ShortWin")
    );
    assert_eq!(map_partial.get("TMPDIR"), Some(&expected));
    assert_eq!(map_partial.get("TMP"), Some(&expected));
    assert!(!map_partial.contains_key("TEMP"));

    // 3. All three overridden in mixed case: skips agent default preparation completely.
    let untouched_home = tempdir().unwrap();
    let untouched_control = AcpControlEnv {
        agent_home: untouched_home.path().to_path_buf(),
        ..control
    };
    let mut full_profile = BTreeMap::new();
    full_profile.insert("tmpdir".to_string(), r"C:\A".to_string());
    full_profile.insert("Tmp".to_string(), r"C:\B".to_string());
    full_profile.insert("TEMP".to_string(), r"C:\C".to_string());
    let env_full =
        harness_launch_env_for_platform(&host_env, &full_profile, &untouched_control, true)
            .unwrap();
    let map_full: BTreeMap<String, String> = env_full.into_iter().collect();
    assert_eq!(map_full.get("tmpdir").map(String::as_str), Some(r"C:\A"));
    assert_eq!(map_full.get("Tmp").map(String::as_str), Some(r"C:\B"));
    assert_eq!(map_full.get("TEMP").map(String::as_str), Some(r"C:\C"));
    assert!(!map_full.contains_key("TMPDIR"));
    assert!(!map_full.contains_key("TMP"));
    assert!(!untouched_home.path().join("tmp").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn acp_spawn_harness_fails_closed_without_starting_process_when_agent_tmp_is_unsafe() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let host_tmp = tempdir().unwrap();
    let host_env = synthetic_host_env(host_tmp.path());

    let work = tempdir().unwrap();
    let exec = execution(work.path());
    let script = work.path().join("marker-harness.sh");
    write_executable_script(&script, "#!/bin/sh\ntouch \"$START_MARKER\"\n");

    // 1. Non-directory file at `<agent_home>/tmp`.
    {
        let home = tempdir().unwrap();
        let ws = tempdir().unwrap();
        let runtime = runtime_in("acp-file", home.path(), ws.path());
        let tmp = runtime.agent_home().join("tmp");
        let _ = fs::remove_dir_all(&tmp);
        fs::write(&tmp, "not-a-dir").unwrap();

        let marker = work.path().join("acp-started-file.marker");
        let mut env_map = BTreeMap::new();
        env_map.insert("START_MARKER".into(), marker.to_string_lossy().into_owned());
        let config = config_for_script(&script, env_map);
        let profile =
            resolve_profile_with_host_env(&config, &antigravity_binding(), &exec, &host_env)
                .unwrap();
        let control = runtime
            .resolve_acp_control_env(
                "acp-file",
                crate::types::AuthorityClass::OperatorInstruction,
            )
            .await
            .unwrap();

        let err = spawn_harness(
            &runtime,
            &profile,
            &exec,
            Arc::new(unattended_gate(&exec)),
            &control,
        )
        .await
        .err()
        .expect("spawn_harness must fail when tmp is a file");
        assert!(
            format!("{err:#}").contains("not a real directory"),
            "{err:#}"
        );
        assert!(!marker.exists(), "harness process must not start");
    }

    // 2. Symlink at `<agent_home>/tmp`: process never starts, target content & 0755 mode untouched.
    {
        let home = tempdir().unwrap();
        let ws = tempdir().unwrap();
        let runtime = runtime_in("acp-symlink", home.path(), ws.path());
        let tmp = runtime.agent_home().join("tmp");
        let _ = fs::remove_dir_all(&tmp);
        let outside = tempdir().unwrap();
        fs::set_permissions(outside.path(), fs::Permissions::from_mode(0o755)).unwrap();
        let sentinel = outside.path().join("keep");
        fs::write(&sentinel, "untouched").unwrap();
        symlink(outside.path(), &tmp).unwrap();

        let marker = work.path().join("acp-started-symlink.marker");
        let mut env_map = BTreeMap::new();
        env_map.insert("START_MARKER".into(), marker.to_string_lossy().into_owned());
        let config = config_for_script(&script, env_map);
        let profile =
            resolve_profile_with_host_env(&config, &antigravity_binding(), &exec, &host_env)
                .unwrap();
        let control = runtime
            .resolve_acp_control_env(
                "acp-symlink",
                crate::types::AuthorityClass::OperatorInstruction,
            )
            .await
            .unwrap();

        let err = spawn_harness(
            &runtime,
            &profile,
            &exec,
            Arc::new(unattended_gate(&exec)),
            &control,
        )
        .await
        .err()
        .expect("spawn_harness must fail when tmp is a symlink");
        assert!(format!("{err:#}").contains("symlink"), "{err:#}");
        assert!(
            !marker.exists(),
            "harness process must not start on symlink"
        );
        assert_eq!(fs::read_to_string(&sentinel).unwrap(), "untouched");
        assert_eq!(
            fs::symlink_metadata(outside.path())
                .unwrap()
                .permissions()
                .mode()
                & 0o7777,
            0o755
        );
    }

    // 3. Cannot create (read-only agent_home) and cannot tighten (mode 0000 tmp).
    if unsafe { libc::geteuid() } != 0 {
        let home = tempdir().unwrap();
        let ws = tempdir().unwrap();
        let runtime = runtime_in("acp-ro", home.path(), ws.path());
        let tmp = runtime.agent_home().join("tmp");
        let _ = fs::remove_dir_all(&tmp);
        let agent_home = runtime.agent_home();
        fs::set_permissions(&agent_home, fs::Permissions::from_mode(0o500)).unwrap();
        let _restore = RestoreModeGuard {
            path: agent_home.clone(),
            mode: 0o700,
        };
        let marker = work.path().join("acp-started-ro.marker");
        let mut env_map = BTreeMap::new();
        env_map.insert("START_MARKER".into(), marker.to_string_lossy().into_owned());
        let config = config_for_script(&script, env_map);
        let profile =
            resolve_profile_with_host_env(&config, &antigravity_binding(), &exec, &host_env)
                .unwrap();
        let control = runtime
            .resolve_acp_control_env("acp-ro", crate::types::AuthorityClass::OperatorInstruction)
            .await
            .unwrap();
        let err = spawn_harness(
            &runtime,
            &profile,
            &exec,
            Arc::new(unattended_gate(&exec)),
            &control,
        )
        .await
        .err()
        .expect("spawn_harness must fail when tmp cannot be created");
        assert!(
            format!("{err:#}").contains("create agent temp directory"),
            "{err:#}"
        );
        assert!(!marker.exists());

        let home2 = tempdir().unwrap();
        let ws2 = tempdir().unwrap();
        let runtime2 = runtime_in("acp-locked", home2.path(), ws2.path());
        let tmp2 = runtime2.agent_home().join("tmp");
        fs::create_dir_all(&tmp2).unwrap();
        fs::set_permissions(&tmp2, fs::Permissions::from_mode(0o000)).unwrap();
        let _restore2 = RestoreModeGuard {
            path: tmp2.clone(),
            mode: 0o700,
        };
        let marker2 = work.path().join("acp-started-locked.marker");
        let mut env_map2 = BTreeMap::new();
        env_map2.insert(
            "START_MARKER".into(),
            marker2.to_string_lossy().into_owned(),
        );
        let config2 = config_for_script(&script, env_map2);
        let profile2 =
            resolve_profile_with_host_env(&config2, &antigravity_binding(), &exec, &host_env)
                .unwrap();
        let control2 = runtime2
            .resolve_acp_control_env(
                "acp-locked",
                crate::types::AuthorityClass::OperatorInstruction,
            )
            .await
            .unwrap();
        let err2 = spawn_harness(
            &runtime2,
            &profile2,
            &exec,
            Arc::new(unattended_gate(&exec)),
            &control2,
        )
        .await
        .err()
        .expect("spawn_harness must fail when tmp permissions cannot be tightened");
        assert!(
            format!("{err2:#}").contains("open agent temp directory"),
            "{err2:#}"
        );
        assert!(!marker2.exists());
    }
}
