use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::borrow::Cow;

/// A timer delay whose value or resulting deadline leaves the supported range.
/// Carries static text only so callers can classify it without parsing errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimerRangeError(pub &'static str);

impl std::fmt::Display for TimerRangeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for TimerRangeError {}

/// The only editable fields of a timer. Title is never used to build a wake.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TimerContent {
    pub title: Option<String>,
    pub instruction: Option<String>,
}

#[derive(Serialize, JsonSchema)]
struct TimerContentWire<'a> {
    title: &'a Option<String>,
    instruction: &'a Option<String>,
    /// Legacy alias for `instruction`.
    summary: &'a Option<String>,
}

impl JsonSchema for TimerContent {
    fn schema_name() -> Cow<'static, str> {
        "TimerContent".into()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        TimerContentWire::json_schema(generator)
    }
}

impl Serialize for TimerContent {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        TimerContentWire {
            title: &self.title,
            instruction: &self.instruction,
            summary: &self.instruction,
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for TimerContent {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Fields {
            title: Option<String>,
            #[serde(default, deserialize_with = "present")]
            instruction: Option<Option<String>>,
            summary: Option<String>,
        }

        let fields = Fields::deserialize(deserializer)?;
        Ok(Self {
            title: fields.title,
            instruction: fields.instruction.unwrap_or(fields.summary),
        })
    }
}

/// Omitted fields are unchanged; an explicit null clears the value.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = patch_alias_schema)]
pub struct TimerContentPatch {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub title: Option<Option<String>>,
    #[serde(
        default,
        alias = "summary",
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub instruction: Option<Option<String>>,
}

fn patch_alias_schema(schema: &mut Schema) {
    let Some(mut properties) = schema.get("properties").cloned() else {
        return;
    };
    let mut alias = properties["instruction"].clone();
    alias["description"] = serde_json::json!("Legacy alias for instruction; do not send both.");
    properties["summary"] = alias;
    schema.insert("properties".into(), properties);
    schema.insert(
        "not".into(),
        serde_json::json!({"required": ["instruction", "summary"]}),
    );
}

fn present<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(deserializer).map(Some)
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum TimerContentError {
    #[error("provide either timer instruction or its legacy summary alias, not both")]
    ConflictingInstruction,
    #[error("timer title must not be blank")]
    BlankTitle,
    #[error("timer instruction must not be blank")]
    BlankInstruction,
}

impl TimerContentPatch {
    pub fn apply(self, content: &mut TimerContent) -> Result<(), TimerContentError> {
        // Validate before mutating either field; do not revalidate untouched legacy text.
        if self.title.as_ref().is_some_and(is_blank) {
            return Err(TimerContentError::BlankTitle);
        }
        if self.instruction.as_ref().is_some_and(is_blank) {
            return Err(TimerContentError::BlankInstruction);
        }
        if let Some(title) = self.title {
            content.title = title;
        }
        if let Some(instruction) = self.instruction {
            content.instruction = instruction;
        }
        Ok(())
    }
}

impl TimerContent {
    pub fn for_create(
        title: Option<String>,
        instruction: Option<String>,
        summary: Option<String>,
    ) -> Result<Self, TimerContentError> {
        if instruction.is_some() && summary.is_some() {
            return Err(TimerContentError::ConflictingInstruction);
        }
        let mut content = Self::from_legacy_summary(summary);
        TimerContentPatch {
            title: title.map(Some),
            instruction: instruction.map(Some),
        }
        .apply(&mut content)?;
        Ok(content)
    }

    /// Legacy creation accepts the original `summary` unchanged.
    pub fn from_legacy_summary(summary: Option<String>) -> Self {
        Self {
            title: None,
            instruction: summary,
        }
    }
}

fn is_blank(value: &Option<String>) -> bool {
    value.as_deref().is_some_and(|text| text.trim().is_empty())
}

#[cfg(test)]
mod tests;
