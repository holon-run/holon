use crate::{InboxError, IncomingEvent, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Independent exact filters on the normalized metadata of one binding.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct BindingFilters {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receive: Option<EventFilter>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wake: Option<EventFilter>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct EventFilter {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub include: Option<EventMatch>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exclude: Option<EventMatch>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct EventMatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_key: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event_name: Option<Vec<String>>,
}

impl BindingFilters {
    pub(crate) fn from_config(config: &Value) -> Result<Self> {
        match config.get("filters") {
            None | Some(Value::Null) => Ok(Self::default()),
            Some(filters) => Self::deserialize(filters)
                .map_err(|_| InboxError::Invalid("invalid inbox binding filters")),
        }
    }

    pub(crate) fn receives(&self, event: IncomingEvent<'_>) -> bool {
        self.receive.as_ref().is_none_or(|rule| rule.allows(event))
    }

    pub(crate) fn wakes(&self, event: IncomingEvent<'_>) -> bool {
        self.wake.as_ref().is_none_or(|rule| rule.allows(event))
    }
}

impl EventFilter {
    fn allows(&self, event: IncomingEvent<'_>) -> bool {
        !self
            .exclude
            .as_ref()
            .is_some_and(|rule| rule.matches(event))
            && self.include.as_ref().is_none_or(|rule| rule.matches(event))
    }
}

impl EventMatch {
    fn matches(&self, event: IncomingEvent<'_>) -> bool {
        fn matches_field(allowed: &Option<Vec<String>>, value: Option<&str>) -> bool {
            allowed.as_ref().is_none_or(|allowed| {
                value.is_some_and(|value| !value.is_empty() && allowed.iter().any(|v| v == value))
            })
        }
        matches_field(&self.group_key, event.group_key)
            && matches_field(&self.event_name, Some(event.event_name))
    }
}
