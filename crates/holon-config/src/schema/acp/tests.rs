use super::*;

#[test]
fn profile_model_is_an_optional_schema_leaf() {
    let leaf = "runtime.acp.profiles.antigravity.model";
    let schema = config_schema();
    let entry = schema
        .iter()
        .find(|entry| entry.key == "runtime.acp.profiles.<name>.model")
        .unwrap();
    assert_eq!(entry.kind, "string");
    assert!(entry.default.is_null());

    let mut config = HolonConfigFile::default();
    assert_eq!(get_config_key(&config, leaf).unwrap(), Value::Null);
    set_config_key(&mut config, leaf, "selected-model").unwrap();
    assert_eq!(get_config_key(&config, leaf).unwrap(), "selected-model");
    assert!(set_config_key(&mut config, leaf, " ").is_err());
    unset_config_key(&mut config, leaf).unwrap();
    assert_eq!(get_config_key(&config, leaf).unwrap(), Value::Null);
}

#[test]
fn profile_thinking_level_and_mode_are_validated_optional_leaves() {
    let schema = config_schema();
    let thinking_entry = schema
        .iter()
        .find(|entry| entry.key == "runtime.acp.profiles.<name>.thinking_level")
        .unwrap();
    assert_eq!(thinking_entry.kind, "string");
    assert!(thinking_entry.default.is_null());
    assert!(thinking_entry.allowed_values.is_empty());

    let mode_entry = schema
        .iter()
        .find(|entry| entry.key == "runtime.acp.profiles.<name>.mode")
        .unwrap();
    assert_eq!(mode_entry.kind, "string");
    assert!(mode_entry.default.is_null());

    let thinking_leaf = "runtime.acp.profiles.antigravity.thinking_level";
    let mode_leaf = "runtime.acp.profiles.antigravity.mode";
    let mut config = HolonConfigFile::default();
    assert_eq!(get_config_key(&config, thinking_leaf).unwrap(), Value::Null);
    assert_eq!(get_config_key(&config, mode_leaf).unwrap(), Value::Null);

    set_config_key(&mut config, thinking_leaf, "high").unwrap();
    assert_eq!(get_config_key(&config, thinking_leaf).unwrap(), "high");
    assert!(set_config_key(&mut config, thinking_leaf, "ultra").is_err());
    for profile in ["codex", "claude-code", "dsh"] {
        let key = format!("runtime.acp.profiles.{profile}.thinking_level");
        set_config_key(&mut config, &key, "xhigh").unwrap();
        assert!(set_config_key(&mut config, &key, " ").is_err());
        assert_eq!(get_config_key(&config, &key).unwrap(), "xhigh");
        unset_config_key(&mut config, &key).unwrap();
    }
    assert_eq!(get_config_key(&config, thinking_leaf).unwrap(), "high");

    set_config_key(&mut config, mode_leaf, "plan").unwrap();
    assert_eq!(get_config_key(&config, mode_leaf).unwrap(), "plan");
    assert!(set_config_key(&mut config, mode_leaf, "   ").is_err());
    assert_eq!(get_config_key(&config, mode_leaf).unwrap(), "plan");

    unset_config_key(&mut config, thinking_leaf).unwrap();
    unset_config_key(&mut config, mode_leaf).unwrap();
    assert_eq!(get_config_key(&config, thinking_leaf).unwrap(), Value::Null);
    assert_eq!(get_config_key(&config, mode_leaf).unwrap(), Value::Null);
    assert!(config.runtime.acp.profiles.is_empty());
}

#[test]
fn idle_retirement_ms_and_profile_log_file_are_validated_optional_leaves() {
    let schema = config_schema();
    let idle_entry = schema
        .iter()
        .find(|entry| entry.key == "runtime.acp.idle_retirement_ms")
        .unwrap();
    assert_eq!(idle_entry.kind, "positive_integer");
    assert!(idle_entry.default.is_null());

    let log_entry = schema
        .iter()
        .find(|entry| entry.key == "runtime.acp.profiles.<name>.log_file")
        .unwrap();
    assert_eq!(log_entry.kind, "string");
    assert!(log_entry.default.is_null());

    let idle_leaf = "runtime.acp.idle_retirement_ms";
    let log_leaf = "runtime.acp.profiles.antigravity.log_file";
    let mut config = HolonConfigFile::default();

    assert_eq!(get_config_key(&config, idle_leaf).unwrap(), Value::Null);
    assert_eq!(config.runtime.acp.idle_retirement().as_millis(), 60_000);
    set_config_key(&mut config, idle_leaf, "180000").unwrap();
    assert_eq!(get_config_key(&config, idle_leaf).unwrap(), json!(180_000));
    assert_eq!(config.runtime.acp.idle_retirement().as_millis(), 180_000);
    assert!(set_config_key(&mut config, idle_leaf, "0").is_err());
    assert!(set_config_key(&mut config, idle_leaf, "-5").is_err());
    assert!(set_config_key(&mut config, idle_leaf, "abc").is_err());
    assert!(set_config_key(
        &mut config,
        idle_leaf,
        &(crate::MAX_ACP_IDLE_RETIREMENT_MS + 1).to_string()
    )
    .is_err());
    assert!(set_config_key(&mut config, idle_leaf, &u64::MAX.to_string()).is_err());
    assert_eq!(get_config_key(&config, idle_leaf).unwrap(), json!(180_000));
    set_config_key(
        &mut config,
        idle_leaf,
        &crate::MAX_ACP_IDLE_RETIREMENT_MS.to_string(),
    )
    .unwrap();
    assert_eq!(
        config.runtime.acp.idle_retirement().as_millis(),
        u128::from(crate::MAX_ACP_IDLE_RETIREMENT_MS)
    );
    unset_config_key(&mut config, idle_leaf).unwrap();
    assert_eq!(get_config_key(&config, idle_leaf).unwrap(), Value::Null);
    assert_eq!(config.runtime.acp.idle_retirement().as_millis(), 60_000);

    // Hand-edited config.json must enforce the exact same 1..=MAX_ACP_IDLE_RETIREMENT_MS bounds on load.
    assert!(serde_json::from_str::<HolonConfigFile>(
        r#"{"runtime":{"acp":{"idle_retirement_ms":0}}}"#
    )
    .is_err());
    assert!(serde_json::from_str::<HolonConfigFile>(&format!(
        r#"{{"runtime":{{"acp":{{"idle_retirement_ms":{}}}}}}}"#,
        crate::MAX_ACP_IDLE_RETIREMENT_MS + 1
    ))
    .is_err());

    assert_eq!(get_config_key(&config, log_leaf).unwrap(), Value::Null);
    set_config_key(&mut config, log_leaf, "/tmp/agy.log").unwrap();
    assert_eq!(get_config_key(&config, log_leaf).unwrap(), "/tmp/agy.log");
    assert!(set_config_key(&mut config, log_leaf, "   ").is_err());
    unset_config_key(&mut config, log_leaf).unwrap();
    assert_eq!(get_config_key(&config, log_leaf).unwrap(), Value::Null);
    assert!(config.runtime.acp.is_empty());
}
