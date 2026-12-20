//! Best-effort loading of the optional Claude-compatible settings env file.
//!
//! `~/.claude/settings.json` is not Holon persisted configuration or provider
//! schema: it is only one optional source of Claude-compatible environment
//! values. A missing, unreadable, malformed, or partially incompatible file
//! must never block provider resolution, runtime config validation, or
//! onboarding, so loading never fails. Recoverable problems become one
//! aggregated diagnostic per high-level load, and diagnostics never carry env
//! values or the settings file content.

use std::{
    collections::HashMap,
    env, fmt, fs, io,
    path::{Path, PathBuf},
};

use serde_json::Value;

/// Stable, privacy-preserving label for the optional settings file.
pub const CLAUDE_SETTINGS_SOURCE: &str = "~/.claude/settings.json";

/// Environment values recovered from the Claude-compatible settings file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClaudeSettingsEnv {
    /// Recovered env values. Empty when nothing could be recovered.
    pub env: HashMap<String, String>,
    /// Single aggregated diagnostic for this load, if the file had problems.
    pub diagnostic: Option<ClaudeSettingsDiagnostic>,
}

impl ClaudeSettingsEnv {
    /// Borrow the aggregated diagnostic for this load, if any.
    pub fn diagnostic(&self) -> Option<&ClaudeSettingsDiagnostic> {
        self.diagnostic.as_ref()
    }

    /// Consume the load result and take the recovered env values.
    pub fn into_env(self) -> HashMap<String, String> {
        self.env
    }

    fn damaged(category: ClaudeSettingsIssue, detail: impl Into<String>) -> Self {
        Self {
            env: HashMap::new(),
            diagnostic: Some(ClaudeSettingsDiagnostic {
                category,
                detail: detail.into(),
            }),
        }
    }
}

/// One aggregated, value-free diagnostic for a settings load.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeSettingsDiagnostic {
    pub category: ClaudeSettingsIssue,
    pub detail: String,
}

impl fmt::Display for ClaudeSettingsDiagnostic {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "ignoring {CLAUDE_SETTINGS_SOURCE} ({}): {}",
            self.category.as_str(),
            self.detail
        )
    }
}

/// Recoverable problem categories reported for the optional settings file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaudeSettingsIssue {
    Unreadable,
    InvalidJson,
    IncompatibleRoot,
    IncompatibleEnv,
    UnsupportedEnvValues,
}

impl ClaudeSettingsIssue {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unreadable => "unreadable",
            Self::InvalidJson => "invalid json",
            Self::IncompatibleRoot => "incompatible root",
            Self::IncompatibleEnv => "incompatible env",
            Self::UnsupportedEnvValues => "unsupported env values",
        }
    }
}

/// Load the optional Claude-compatible env values. Never fails.
pub fn load_settings_env() -> ClaudeSettingsEnv {
    load_settings_env_at(&settings_path())
}

pub(crate) fn settings_path() -> PathBuf {
    let home = env::var("HOME").unwrap_or_else(|_| ".".into());
    Path::new(&home).join(".claude/settings.json")
}

pub(crate) fn load_settings_env_at(path: &Path) -> ClaudeSettingsEnv {
    match fs::read_to_string(path) {
        Ok(content) => parse_settings_env(&content),
        // A missing optional file is the normal case and is not a problem.
        Err(error) if error.kind() == io::ErrorKind::NotFound => ClaudeSettingsEnv::default(),
        Err(error) => {
            ClaudeSettingsEnv::damaged(ClaudeSettingsIssue::Unreadable, error.to_string())
        }
    }
}

fn parse_settings_env(content: &str) -> ClaudeSettingsEnv {
    let document: Value = match serde_json::from_str(content) {
        // serde_json keeps the line/column position in its message.
        Ok(document) => document,
        Err(error) => {
            return ClaudeSettingsEnv::damaged(ClaudeSettingsIssue::InvalidJson, error.to_string())
        }
    };
    let Some(root) = document.as_object() else {
        return ClaudeSettingsEnv::damaged(
            ClaudeSettingsIssue::IncompatibleRoot,
            format!(
                "expected a JSON object at the document root, found {}",
                json_kind(&document)
            ),
        );
    };
    let Some(env_value) = root.get("env") else {
        return ClaudeSettingsEnv::default();
    };
    let Value::Object(env_object) = env_value else {
        return ClaudeSettingsEnv::damaged(
            ClaudeSettingsIssue::IncompatibleEnv,
            format!(
                "expected /env to be a JSON object, found {}",
                json_kind(env_value)
            ),
        );
    };

    let mut env = HashMap::new();
    let mut unsupported = Vec::new();
    for (key, value) in env_object {
        match value {
            Value::String(text) => {
                env.insert(key.clone(), text.clone());
            }
            // Claude Code exports every scalar as a string; use the JSON
            // canonical text so `1` becomes "1" and `true` becomes "true".
            Value::Number(number) => {
                env.insert(key.clone(), number.to_string());
            }
            Value::Bool(flag) => {
                env.insert(key.clone(), flag.to_string());
            }
            // A JSON null means "unset"; it must not become the string "null".
            Value::Null => {}
            Value::Array(_) | Value::Object(_) => {
                unsupported.push(format!("{} ({})", env_pointer(key), json_kind(value)));
            }
        }
    }

    if unsupported.is_empty() {
        ClaudeSettingsEnv {
            env,
            diagnostic: None,
        }
    } else {
        ClaudeSettingsEnv {
            env,
            diagnostic: Some(ClaudeSettingsDiagnostic {
                category: ClaudeSettingsIssue::UnsupportedEnvValues,
                detail: format!(
                    "skipped unsupported env values at {}",
                    unsupported.join(", ")
                ),
            }),
        }
    }
}

fn env_pointer(key: &str) -> String {
    format!("/env/{}", key.replace('~', "~0").replace('/', "~1"))
}

fn json_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

#[cfg(test)]
mod tests;
