use anyhow::{anyhow, Result};
use serde::{de, Deserialize, Deserializer, Serialize};
use std::fmt;

/// Maximum representable seconds value whose millisecond representation fits in `u64`.
///
/// This guarantees `Duration::from_secs(secs).as_millis()` never overflows `u64`
/// (including JSON serialization in HTTP trace diagnostics) while still
/// permitting over 584 million years.
pub const MAX_PROVIDER_TIMEOUT_SECS: u64 = u64::MAX / 1_000;

/// Maximum representable milliseconds value.
pub const MAX_PROVIDER_TIMEOUT_MS: u64 = u64::MAX;

/// Optional per-phase HTTP timeout overrides declared on a built-in provider
/// definition, a persisted provider entry, or an endpoint entry.
///
/// Omitted fields inherit from the next lower precedence layer. File
/// configuration accepts only representable positive integers; zero, invalid
/// types, unknown fields, and out-of-range values fail with field-identifying
/// errors.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderTimeoutsConfig {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_connect_secs"
    )]
    pub connect_secs: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_request_secs"
    )]
    pub request_secs: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_text_headers_secs"
    )]
    pub text_headers_secs: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_body_secs"
    )]
    pub body_secs: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_idle_ms"
    )]
    pub idle_ms: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_total_secs"
    )]
    pub total_secs: Option<u64>,
}

impl ProviderTimeoutsConfig {
    pub const EMPTY: Self = Self {
        connect_secs: None,
        request_secs: None,
        text_headers_secs: None,
        body_secs: None,
        idle_ms: None,
        total_secs: None,
    };

    pub const fn is_empty(&self) -> bool {
        self.connect_secs.is_none()
            && self.request_secs.is_none()
            && self.text_headers_secs.is_none()
            && self.body_secs.is_none()
            && self.idle_ms.is_none()
            && self.total_secs.is_none()
    }

    /// Merge `overrides` on top of `self`, field by field.
    /// Absent fields in `overrides` inherit `self`.
    pub const fn merged(&self, overrides: &Self) -> Self {
        Self {
            connect_secs: match overrides.connect_secs {
                Some(value) => Some(value),
                None => self.connect_secs,
            },
            request_secs: match overrides.request_secs {
                Some(value) => Some(value),
                None => self.request_secs,
            },
            text_headers_secs: match overrides.text_headers_secs {
                Some(value) => Some(value),
                None => self.text_headers_secs,
            },
            body_secs: match overrides.body_secs {
                Some(value) => Some(value),
                None => self.body_secs,
            },
            idle_ms: match overrides.idle_ms {
                Some(value) => Some(value),
                None => self.idle_ms,
            },
            total_secs: match overrides.total_secs {
                Some(value) => Some(value),
                None => self.total_secs,
            },
        }
    }

    /// Validate all present fields, naming the full dotted path on error.
    pub fn validate(&self, prefix: &str) -> Result<()> {
        validate_positive_field(
            prefix,
            "connect_secs",
            self.connect_secs,
            MAX_PROVIDER_TIMEOUT_SECS,
        )?;
        validate_positive_field(
            prefix,
            "request_secs",
            self.request_secs,
            MAX_PROVIDER_TIMEOUT_SECS,
        )?;
        validate_positive_field(
            prefix,
            "text_headers_secs",
            self.text_headers_secs,
            MAX_PROVIDER_TIMEOUT_SECS,
        )?;
        validate_positive_field(
            prefix,
            "body_secs",
            self.body_secs,
            MAX_PROVIDER_TIMEOUT_SECS,
        )?;
        validate_positive_field(prefix, "idle_ms", self.idle_ms, MAX_PROVIDER_TIMEOUT_MS)?;
        validate_positive_field(
            prefix,
            "total_secs",
            self.total_secs,
            MAX_PROVIDER_TIMEOUT_SECS,
        )?;
        Ok(())
    }
}

fn validate_positive_field(prefix: &str, field: &str, value: Option<u64>, max: u64) -> Result<()> {
    let Some(value) = value else {
        return Ok(());
    };
    if value == 0 {
        return Err(anyhow!(
            "{prefix}.{field} must be a positive integer, got 0"
        ));
    }
    if value > max {
        return Err(anyhow!(
            "{prefix}.{field} overflows maximum representable value ({max}), got {value}"
        ));
    }
    Ok(())
}

struct PositiveTimeoutVisitor {
    field: &'static str,
    max: u64,
}

impl de::Visitor<'_> for PositiveTimeoutVisitor {
    type Value = u64;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "a representable positive integer (1..={}) for {}",
            self.max, self.field
        )
    }

    fn visit_u64<E>(self, value: u64) -> std::result::Result<Self::Value, E>
    where
        E: de::Error,
    {
        if value == 0 {
            return Err(E::custom(format!(
                "{} must be a positive integer, got 0",
                self.field
            )));
        }
        if value > self.max {
            return Err(E::custom(format!(
                "{} overflows maximum representable value ({}), got {}",
                self.field, self.max, value
            )));
        }
        Ok(value)
    }

    fn visit_i64<E>(self, value: i64) -> std::result::Result<Self::Value, E>
    where
        E: de::Error,
    {
        if value <= 0 {
            return Err(E::custom(format!(
                "{} must be a positive integer, got {}",
                self.field, value
            )));
        }
        self.visit_u64(value as u64)
    }

    fn visit_u128<E>(self, value: u128) -> std::result::Result<Self::Value, E>
    where
        E: de::Error,
    {
        if value == 0 {
            return Err(E::custom(format!(
                "{} must be a positive integer, got 0",
                self.field
            )));
        }
        if value > self.max as u128 {
            return Err(E::custom(format!(
                "{} overflows maximum representable value ({}), got {}",
                self.field, self.max, value
            )));
        }
        Ok(value as u64)
    }

    fn visit_i128<E>(self, value: i128) -> std::result::Result<Self::Value, E>
    where
        E: de::Error,
    {
        if value <= 0 {
            return Err(E::custom(format!(
                "{} must be a positive integer, got {}",
                self.field, value
            )));
        }
        if value > self.max as i128 {
            return Err(E::custom(format!(
                "{} overflows maximum representable value ({}), got {}",
                self.field, self.max, value
            )));
        }
        Ok(value as u64)
    }

    fn visit_f64<E>(self, value: f64) -> std::result::Result<Self::Value, E>
    where
        E: de::Error,
    {
        Err(E::custom(format!(
            "{} expects a representable positive integer (1..={}), got {}",
            self.field, self.max, value
        )))
    }

    fn visit_unit<E>(self) -> std::result::Result<Self::Value, E>
    where
        E: de::Error,
    {
        Err(E::custom(format!(
            "{} expects a representable positive integer (1..={}), got null",
            self.field, self.max
        )))
    }
}

fn deserialize_positive_timeout_field<'de, D>(
    deserializer: D,
    field: &'static str,
    max: u64,
) -> std::result::Result<Option<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    deserializer
        .deserialize_any(PositiveTimeoutVisitor { field, max })
        .map(Some)
}

fn deserialize_connect_secs<'de, D>(deserializer: D) -> std::result::Result<Option<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    deserialize_positive_timeout_field(deserializer, "connect_secs", MAX_PROVIDER_TIMEOUT_SECS)
}

fn deserialize_request_secs<'de, D>(deserializer: D) -> std::result::Result<Option<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    deserialize_positive_timeout_field(deserializer, "request_secs", MAX_PROVIDER_TIMEOUT_SECS)
}

fn deserialize_text_headers_secs<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    deserialize_positive_timeout_field(deserializer, "text_headers_secs", MAX_PROVIDER_TIMEOUT_SECS)
}

fn deserialize_body_secs<'de, D>(deserializer: D) -> std::result::Result<Option<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    deserialize_positive_timeout_field(deserializer, "body_secs", MAX_PROVIDER_TIMEOUT_SECS)
}

fn deserialize_idle_ms<'de, D>(deserializer: D) -> std::result::Result<Option<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    deserialize_positive_timeout_field(deserializer, "idle_ms", MAX_PROVIDER_TIMEOUT_MS)
}

fn deserialize_total_secs<'de, D>(deserializer: D) -> std::result::Result<Option<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    deserialize_positive_timeout_field(deserializer, "total_secs", MAX_PROVIDER_TIMEOUT_SECS)
}

#[cfg(test)]
mod tests;
