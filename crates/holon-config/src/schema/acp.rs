use super::*;
use anyhow::bail;
use holon_acp::harness::AcpHarnessRegistry;

const SANDBOX_MODES: &[&str] = &["read_only", "workspace_write", "full_access"];
const PERMISSION_MODES: &[&str] = &["unattended", "interactive"];
const THINKING_LEVELS: &[&str] = &["low", "medium", "high", "extra", "max"];

macro_rules! profile_fields {
    ($($field:ident => ($kind:literal, $description:literal, $allowed:expr)),+ $(,)?) => {
        #[derive(Clone, Copy)]
        #[allow(non_camel_case_types)]
        pub(super) enum ProfileField {
            $($field),+
        }

        impl ProfileField {
            fn parse(name: &str) -> Option<Self> {
                match name {
                    $(stringify!($field) => Some(Self::$field),)+
                    _ => None,
                }
            }

            fn get(self, profile: &AcpHarnessProfileConfigFile) -> Value {
                match self {
                    $(Self::$field => json!(profile.$field),)+
                }
            }

            fn unset(self, profile: &mut AcpHarnessProfileConfigFile) {
                match self {
                    $(Self::$field => profile.$field = None,)+
                }
            }
        }

        fn profile_schema_entries() -> impl Iterator<Item = ConfigSchemaEntry> {
            [$(
                ConfigSchemaEntry {
                    key: concat!("runtime.acp.profiles.<name>.", stringify!($field)),
                    kind: $kind,
                    description: $description,
                    default: Value::Null,
                    allowed_values: $allowed.to_vec(),
                },
            )+].into_iter()
        }
    };
}

profile_fields! {
    program => ("string", "Harness executable override.", []),
    args => ("json_array", "Replace the argument overrides with an array of strings.", []),
    sandbox => ("string", "Harness sandbox mode override.", SANDBOX_MODES),
    env => ("json_object", "Replace the environment overrides with an object of string values.", []),
    role => ("string", "Harness session role override.", []),
    model => ("string", "Harness model ID for new and continued ACP sessions.", []),
    thinking_level => ("string", "Harness thinking level for new and continued ACP sessions.", THINKING_LEVELS),
    mode => ("string", "Harness execution mode for new and continued ACP sessions.", []),
    log_file => ("string", "Optional harness log file path for diagnostics.", []),
    permission_mode => ("string", "How the driver handles permission and elicitation prompts.", PERMISSION_MODES),
    disable_telemetry => ("boolean", "Suppress upstream harness telemetry.", []),
    dangerously_skip_permissions => ("boolean", "Override the harness permission bypass flag.", []),
}

#[cfg(test)]
#[test]
fn profile_model_is_an_optional_schema_leaf() {
    let leaf = "runtime.acp.profiles.antigravity.model";
    let schema = super::config_schema();
    let entry = schema
        .iter()
        .find(|entry| entry.key == "runtime.acp.profiles.<name>.model")
        .unwrap();
    assert_eq!(entry.kind, "string");
    assert!(entry.default.is_null());

    let mut config = HolonConfigFile::default();
    assert_eq!(super::get_config_key(&config, leaf).unwrap(), Value::Null);
    super::set_config_key(&mut config, leaf, "selected-model").unwrap();
    assert_eq!(
        super::get_config_key(&config, leaf).unwrap(),
        "selected-model"
    );
    assert!(super::set_config_key(&mut config, leaf, " ").is_err());
    super::unset_config_key(&mut config, leaf).unwrap();
    assert_eq!(super::get_config_key(&config, leaf).unwrap(), Value::Null);
}

#[cfg(test)]
#[test]
fn profile_thinking_level_and_mode_are_validated_optional_leaves() {
    let schema = super::config_schema();
    let thinking_entry = schema
        .iter()
        .find(|entry| entry.key == "runtime.acp.profiles.<name>.thinking_level")
        .unwrap();
    assert_eq!(thinking_entry.kind, "string");
    assert!(thinking_entry.default.is_null());
    assert_eq!(thinking_entry.allowed_values, THINKING_LEVELS);

    let mode_entry = schema
        .iter()
        .find(|entry| entry.key == "runtime.acp.profiles.<name>.mode")
        .unwrap();
    assert_eq!(mode_entry.kind, "string");
    assert!(mode_entry.default.is_null());

    let thinking_leaf = "runtime.acp.profiles.antigravity.thinking_level";
    let mode_leaf = "runtime.acp.profiles.antigravity.mode";
    let mut config = HolonConfigFile::default();
    assert_eq!(
        super::get_config_key(&config, thinking_leaf).unwrap(),
        Value::Null
    );
    assert_eq!(
        super::get_config_key(&config, mode_leaf).unwrap(),
        Value::Null
    );

    super::set_config_key(&mut config, thinking_leaf, "high").unwrap();
    assert_eq!(
        super::get_config_key(&config, thinking_leaf).unwrap(),
        "high"
    );
    assert!(super::set_config_key(&mut config, thinking_leaf, "ultra").is_err());
    assert_eq!(
        super::get_config_key(&config, thinking_leaf).unwrap(),
        "high"
    );

    super::set_config_key(&mut config, mode_leaf, "plan").unwrap();
    assert_eq!(super::get_config_key(&config, mode_leaf).unwrap(), "plan");
    assert!(super::set_config_key(&mut config, mode_leaf, "   ").is_err());
    assert_eq!(super::get_config_key(&config, mode_leaf).unwrap(), "plan");

    super::unset_config_key(&mut config, thinking_leaf).unwrap();
    super::unset_config_key(&mut config, mode_leaf).unwrap();
    assert_eq!(
        super::get_config_key(&config, thinking_leaf).unwrap(),
        Value::Null
    );
    assert_eq!(
        super::get_config_key(&config, mode_leaf).unwrap(),
        Value::Null
    );
    assert!(config.runtime.acp.profiles.is_empty());
}

#[cfg(test)]
#[test]
fn idle_retirement_ms_and_profile_log_file_are_validated_optional_leaves() {
    let schema = super::config_schema();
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

    assert_eq!(
        super::get_config_key(&config, idle_leaf).unwrap(),
        Value::Null
    );
    assert_eq!(config.runtime.acp.idle_retirement().as_millis(), 60_000);
    super::set_config_key(&mut config, idle_leaf, "180000").unwrap();
    assert_eq!(
        super::get_config_key(&config, idle_leaf).unwrap(),
        json!(180_000)
    );
    assert_eq!(config.runtime.acp.idle_retirement().as_millis(), 180_000);
    assert!(super::set_config_key(&mut config, idle_leaf, "0").is_err());
    assert!(super::set_config_key(&mut config, idle_leaf, "-5").is_err());
    assert!(super::set_config_key(&mut config, idle_leaf, "abc").is_err());
    assert!(super::set_config_key(
        &mut config,
        idle_leaf,
        &(crate::MAX_ACP_IDLE_RETIREMENT_MS + 1).to_string()
    )
    .is_err());
    assert!(super::set_config_key(&mut config, idle_leaf, &u64::MAX.to_string()).is_err());
    assert_eq!(
        super::get_config_key(&config, idle_leaf).unwrap(),
        json!(180_000)
    );
    super::set_config_key(
        &mut config,
        idle_leaf,
        &crate::MAX_ACP_IDLE_RETIREMENT_MS.to_string(),
    )
    .unwrap();
    assert_eq!(
        config.runtime.acp.idle_retirement().as_millis(),
        u128::from(crate::MAX_ACP_IDLE_RETIREMENT_MS)
    );
    super::unset_config_key(&mut config, idle_leaf).unwrap();
    assert_eq!(
        super::get_config_key(&config, idle_leaf).unwrap(),
        Value::Null
    );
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

    assert_eq!(
        super::get_config_key(&config, log_leaf).unwrap(),
        Value::Null
    );
    super::set_config_key(&mut config, log_leaf, "/tmp/agy.log").unwrap();
    assert_eq!(
        super::get_config_key(&config, log_leaf).unwrap(),
        "/tmp/agy.log"
    );
    assert!(super::set_config_key(&mut config, log_leaf, "   ").is_err());
    super::unset_config_key(&mut config, log_leaf).unwrap();
    assert_eq!(
        super::get_config_key(&config, log_leaf).unwrap(),
        Value::Null
    );
    assert!(config.runtime.acp.is_empty());
}

pub(super) fn schema_entries() -> impl Iterator<Item = ConfigSchemaEntry> {
    [
        ConfigSchemaEntry {
            key: "runtime.acp",
            kind: "read_only_object",
            description: "Persisted ACP overrides. Set or unset individual leaves.",
            default: json!({}),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "runtime.acp.profiles.<name>",
            kind: "read_only_object",
            description: "Persisted overrides for a built-in harness profile.",
            default: json!({}),
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "runtime.acp.default_harness_profile",
            kind: "string",
            description: "Default built-in harness profile override.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "runtime.acp.interaction_timeout_ms",
            kind: "positive_integer",
            description: "Override for the ACP operator interaction timeout in milliseconds.",
            default: Value::Null,
            allowed_values: vec![],
        },
        ConfigSchemaEntry {
            key: "runtime.acp.idle_retirement_ms",
            kind: "positive_integer",
            description:
                "Override for the ACP resident session idle retirement timeout in milliseconds.",
            default: Value::Null,
            allowed_values: vec![],
        },
    ]
    .into_iter()
    .chain(profile_schema_entries())
}

#[derive(Clone, Copy)]
pub(super) enum Key<'a> {
    Root,
    Profile(&'a str),
    DefaultHarnessProfile,
    InteractionTimeout,
    IdleRetirement,
    ProfileField(&'a str, ProfileField),
}

pub(super) fn parse_key(key: &str) -> Result<Option<Key<'_>>> {
    if key == "acp" || key.starts_with("acp.") {
        bail!("ACP config key `{key}` is not supported; use `runtime.{key}`");
    }
    if key == "runtime.acp" {
        return Ok(Some(Key::Root));
    }
    let Some(suffix) = key.strip_prefix("runtime.acp.") else {
        return Ok(None);
    };
    match suffix {
        "default_harness_profile" => return Ok(Some(Key::DefaultHarnessProfile)),
        "interaction_timeout_ms" => return Ok(Some(Key::InteractionTimeout)),
        "idle_retirement_ms" => return Ok(Some(Key::IdleRetirement)),
        _ => {}
    }
    if let Some(profile) = suffix.strip_prefix("profiles.") {
        let mut path = profile.split('.');
        let name = path.next().unwrap_or_default();
        let field = path.next();
        if path.next().is_none() {
            require_builtin_profile(name, "runtime.acp.profiles.<name>")?;
            if field.is_none() {
                return Ok(Some(Key::Profile(name)));
            }
            if let Some(field) = field.and_then(ProfileField::parse) {
                return Ok(Some(Key::ProfileField(name, field)));
            }
        }
    }
    bail!("unknown ACP config key `{key}`; see `holon config schema` for supported `runtime.acp` paths");
}

fn require_builtin_profile(value: &str, key: &str) -> Result<()> {
    let registry = AcpHarnessRegistry::with_builtin_profiles();
    if registry.get(value).is_none() {
        let names = registry.names().collect::<Vec<_>>().join(", ");
        bail!("{key} requires a built-in ACP harness profile; choose from: {names}");
    }
    Ok(())
}

/// Check the ACP portion of the runtime-mutable key registry, including
/// corrective errors for malformed and read-only ACP keys.
pub fn runtime_acp_write_key(key: &str) -> Option<Result<()>> {
    parse_key(key)
        .transpose()
        .map(|parsed| parsed.and_then(|parsed| parsed.require_leaf(key)))
}

/// HTTP supplies typed JSON, or a CLI literal carried as a JSON string.
pub fn set_runtime_acp_json_key(
    config: &mut HolonConfigFile,
    key: &str,
    value: Value,
) -> Result<()> {
    parse_key(key)?
        .ok_or_else(|| anyhow!("not an ACP config key"))?
        .set(&mut config.runtime.acp, key, value)
}

impl Key<'_> {
    fn require_leaf(self, key: &str) -> Result<()> {
        if matches!(self, Self::Root | Self::Profile(_)) {
            bail!("ACP config key `{key}` is read-only; set or unset an individual leaf");
        }
        Ok(())
    }

    pub(super) fn get(self, config: &AcpConfigFile) -> Result<Value> {
        match self {
            Self::Root => Ok(serde_json::to_value(config)?),
            Self::Profile(name) => Ok(match config.profile(name) {
                Some(profile) => serde_json::to_value(profile)?,
                None => json!({}),
            }),
            Self::DefaultHarnessProfile => Ok(json!(config.default_harness_profile)),
            Self::InteractionTimeout => Ok(json!(config.interaction_timeout_ms)),
            Self::IdleRetirement => Ok(json!(config.idle_retirement_ms)),
            Self::ProfileField(name, field) => Ok(config
                .profile(name)
                .map_or(Value::Null, |profile| field.get(profile))),
        }
    }

    pub(super) fn set(self, config: &mut AcpConfigFile, key: &str, value: Value) -> Result<()> {
        self.require_leaf(key)?;
        match self {
            Self::Root | Self::Profile(_) => unreachable!("checked above"),
            Self::DefaultHarnessProfile => {
                let value = string(value, key)?;
                require_builtin_profile(&value, key)?;
                config.default_harness_profile = Some(value);
            }
            Self::InteractionTimeout => {
                config.interaction_timeout_ms = Some(
                    match value {
                        Value::String(value) => value.parse::<u64>().ok(),
                        value => value.as_u64(),
                    }
                    .filter(|value| *value > 0)
                    .ok_or_else(|| anyhow!("{key} requires a positive integer"))?,
                );
            }
            Self::IdleRetirement => {
                config.idle_retirement_ms = Some(
                    match value {
                        Value::String(value) => value.parse::<u64>().ok(),
                        value => value.as_u64(),
                    }
                    .filter(|value| *value > 0 && *value <= crate::MAX_ACP_IDLE_RETIREMENT_MS)
                    .ok_or_else(|| {
                        anyhow!(
                            "{key} requires a positive integer between 1 and {}",
                            crate::MAX_ACP_IDLE_RETIREMENT_MS
                        )
                    })?,
                );
            }
            Self::ProfileField(name, field) => {
                // Do not create a profile or alter an existing override on a validation error.
                let mut candidate = config.profile(name).cloned().unwrap_or_default();
                match field {
                    ProfileField::program => {
                        let value = string(value, key)?;
                        if value.trim().is_empty() {
                            bail!("{key} requires a non-empty executable name or path");
                        }
                        candidate.program = Some(value);
                    }
                    ProfileField::args => {
                        candidate.args = Some(structured(value, key, "a JSON array of strings")?);
                    }
                    ProfileField::sandbox => {
                        candidate.sandbox = Some(enum_string(value, key, SANDBOX_MODES)?);
                    }
                    ProfileField::env => {
                        candidate.env =
                            Some(structured(value, key, "a JSON object of string values")?);
                    }
                    ProfileField::role => candidate.role = Some(string(value, key)?),
                    ProfileField::model => {
                        let value = string(value, key)?;
                        if value.trim().is_empty() {
                            bail!("{key} requires a non-empty harness model ID");
                        }
                        candidate.model = Some(value);
                    }
                    ProfileField::thinking_level => {
                        candidate.thinking_level = Some(enum_string(value, key, THINKING_LEVELS)?);
                    }
                    ProfileField::mode => {
                        let value = string(value, key)?;
                        if value.trim().is_empty() {
                            bail!("{key} requires a non-empty harness mode");
                        }
                        candidate.mode = Some(value);
                    }
                    ProfileField::log_file => {
                        let value = string(value, key)?;
                        if value.trim().is_empty() {
                            bail!("{key} requires a non-empty log file path");
                        }
                        candidate.log_file = Some(value);
                    }
                    ProfileField::permission_mode => {
                        candidate.permission_mode =
                            Some(enum_string(value, key, PERMISSION_MODES)?);
                    }
                    ProfileField::disable_telemetry => {
                        candidate.disable_telemetry =
                            Some(structured(value, key, "a boolean (true or false)")?);
                    }
                    ProfileField::dangerously_skip_permissions => {
                        candidate.dangerously_skip_permissions =
                            Some(structured(value, key, "a boolean (true or false)")?);
                    }
                }
                config.profiles.insert(name.into(), candidate);
            }
        }
        Ok(())
    }

    pub(super) fn unset(self, config: &mut AcpConfigFile, key: &str) -> Result<()> {
        self.require_leaf(key)?;
        match self {
            Self::Root | Self::Profile(_) => unreachable!("checked above"),
            Self::DefaultHarnessProfile => config.default_harness_profile = None,
            Self::InteractionTimeout => config.interaction_timeout_ms = None,
            Self::IdleRetirement => config.idle_retirement_ms = None,
            Self::ProfileField(name, field) => {
                if let Some(profile) = config.profiles.get_mut(name) {
                    field.unset(profile);
                    if profile.is_empty() {
                        config.profiles.remove(name);
                    }
                }
            }
        }
        Ok(())
    }
}

fn string(value: Value, key: &str) -> Result<String> {
    match value {
        Value::String(value) => Ok(value),
        _ => bail!("{key} requires a string"),
    }
}

fn enum_string(value: Value, key: &str, allowed: &[&str]) -> Result<String> {
    let value = string(value, key)?;
    if !allowed.contains(&value.as_str()) {
        bail!("{key} must be one of: {}", allowed.join(", "));
    }
    Ok(value)
}

fn structured<T: serde::de::DeserializeOwned>(
    value: Value,
    key: &str,
    expected: &str,
) -> Result<T> {
    // Serde errors may quote submitted strings (notably env values).
    match value {
        Value::String(value) => serde_json::from_str(&value),
        value => serde_json::from_value(value),
    }
    .map_err(|_| anyhow!("{key} requires {expected}"))
}
