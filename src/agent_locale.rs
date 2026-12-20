//! Locale detection for the control-plane agent creation path.
//!
//! The detected locale only produces a one-time response-language hint for a
//! new agent's first default bootstrap reply. It never changes runtime
//! configuration, and an unmapped locale never fails the command.

use holon_runtime::types::normalize_initial_response_language;

/// Locale environment variables consulted in priority order.
const LOCALE_ENV_VARS: [&str; 3] = ["LC_ALL", "LC_MESSAGES", "LANG"];

/// Detect the creator's locale for a one-time response-language hint.
///
/// The first variable that carries a value wins, matching gettext override
/// semantics: `LC_ALL` overrides `LC_MESSAGES`, which overrides `LANG`. A
/// value that cannot be mapped to a language tag yields no hint instead of
/// failing the command.
pub fn detect_response_language() -> Option<String> {
    let env: Vec<(&str, String)> = LOCALE_ENV_VARS
        .iter()
        .map(|name| (*name, std::env::var(name).unwrap_or_default()))
        .collect();
    detect_response_language_from(&env)
}

fn detect_response_language_from<S: AsRef<str>>(env: &[(&str, S)]) -> Option<String> {
    for name in LOCALE_ENV_VARS {
        let Some(value) = env
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.as_ref())
        else {
            continue;
        };
        if value.trim().is_empty() {
            continue;
        }
        return normalize_initial_response_language(value);
    }
    None
}

#[cfg(test)]
mod tests;
