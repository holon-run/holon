use super::*;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn config() -> ConnectorConfigFile {
        let mut config = ConnectorConfigFile::default();
        config.instances.insert(
            "plugin".into(),
            serde_json::from_value(json!({"transport": "stdio", "program": "mock"})).unwrap(),
        );
        config
    }

    fn event(scope: &str, delivery: &str) -> McpEventBindingConfigFile {
        McpEventBindingConfigFile {
            event_name: "event.sample".into(),
            allowed_arguments: BTreeMap::from([("scope".into(), json!(scope))]),
            allowed_delivery: vec![delivery.into()],
        }
    }

    #[test]
    fn upsert_is_incremental_for_tools_and_replaces_only_the_named_event() {
        let mut config = config();
        let mut other = event("other", "stream");
        other.event_name = "event.other".into();
        config
            .upsert_binding(
                "agent",
                "plugin",
                &["first".into()],
                &[event("old", "poll"), other.clone()],
            )
            .unwrap();
        for _ in 0..2 {
            config
                .upsert_binding(
                    "agent",
                    "plugin",
                    &["second".into()],
                    &[event("new", "stream")],
                )
                .unwrap();
        }
        let binding = &config.bindings[0];
        assert_eq!(binding.tools, ["first", "second"]);
        assert_eq!(binding.events, [other, event("new", "stream")]);
    }

    #[test]
    fn overlapping_or_missing_revoke_is_atomic_and_clear_prunes_empty_grants() {
        let mut config = config();
        config
            .upsert_binding("agent", "plugin", &["*".into()], &[event("one", "stream")])
            .unwrap();
        config
            .upsert_binding("*", "plugin", &["second".into()], &[])
            .unwrap();
        let before = config.clone();
        assert!(config
            .remove_binding("agent", "plugin", &["*".into()], &[])
            .is_err());
        assert!(config
            .remove_binding("agent", "plugin", &[], &["event.missing".into()])
            .is_err());
        assert!(config.remove_binding("*", "plugin", &[], &[]).is_err());
        assert_eq!(config, before);

        // The bindings cover each other until the operator narrows one of them
        // in the config. Neither revoke should report a partial success.
        config.bindings[0].tools = vec!["first".into()];
        config.remove_binding("*", "plugin", &[], &[]).unwrap();
        config
            .remove_binding("agent", "plugin", &["*".into()], &[])
            .unwrap();
        assert!(config.bindings[0].tools.is_empty());
        config
            .remove_binding("agent", "plugin", &[], &["event.sample".into()])
            .unwrap();
        assert!(config.bindings.is_empty());
    }

    #[test]
    fn event_remove_honors_wildcard_coverage_regardless_of_advisory_hints() {
        for with_hint in [true, false] {
            let mut config = config();
            config
                .upsert_binding("agent", "plugin", &[], &[event("one", "stream")])
                .unwrap();
            let mut wildcard = event("other", "stream");
            if !with_hint {
                wildcard.allowed_arguments.clear();
            }
            config
                .upsert_binding("*", "plugin", &[], &[wildcard])
                .unwrap();

            let err = config
                .remove_binding("agent", "plugin", &[], &["event.sample".into()])
                .expect_err("wildcard grant still covers the event");
            assert!(err.to_string().contains("remain covered"));
            assert_eq!(config.bindings.len(), 2);

            // Coverage is mode-based: once the wildcard grant no longer
            // allows the stream delivery mode, the revoke can proceed.
            config.bindings[1].events[0].allowed_delivery = vec!["poll".into()];
            config
                .remove_binding("agent", "plugin", &[], &["event.sample".into()])
                .unwrap();
        }
    }
}
use anyhow::bail;

impl ConnectorConfigFile {
    /// Upsert the named rights without changing unrelated rights, even in
    /// configs with historical duplicate exact-agent rows.
    pub fn upsert_binding(
        &mut self,
        agent_id: &str,
        installation_id: &str,
        tools: &[String],
        events: &[McpEventBindingConfigFile],
    ) -> Result<()> {
        self.check_edit_target(agent_id, installation_id)?;
        if tools.is_empty() && events.is_empty() {
            bail!("provide at least one --tool or --event");
        }
        for tool in tools {
            check_name(tool, "tool", true)?;
        }
        for event in events {
            check_name(&event.event_name, "event", false)?;
            if event
                .allowed_delivery
                .iter()
                .any(|mode| McpDeliveryCapability::from_mode(mode).is_none())
            {
                bail!("MCP event delivery must be poll, stream, or push");
            }
        }

        let exact = |binding: &ConnectorBindingConfigFile| {
            binding.agent_id == agent_id && binding.connector_id == installation_id
        };
        let first = self.bindings.iter().position(exact).unwrap_or_else(|| {
            self.bindings.push(ConnectorBindingConfigFile {
                agent_id: agent_id.into(),
                connector_id: installation_id.into(),
                tools: Vec::new(),
                events: Vec::new(),
            });
            self.bindings.len() - 1
        });
        if !tools.is_empty() {
            let mut merged: BTreeSet<String> = tools.iter().cloned().collect();
            for binding in self.bindings.iter_mut().filter(|binding| exact(binding)) {
                merged.extend(std::mem::take(&mut binding.tools));
            }
            self.bindings[first].tools = if merged.contains("*") {
                vec!["*".into()]
            } else {
                merged.into_iter().collect()
            };
        }
        if !events.is_empty() {
            let replacements: BTreeMap<_, _> = events
                .iter()
                .map(|event| (&event.event_name, event))
                .collect();
            for binding in self.bindings.iter_mut().filter(|binding| exact(binding)) {
                binding
                    .events
                    .retain(|event| !replacements.contains_key(&event.event_name));
            }
            self.bindings[first]
                .events
                .extend(replacements.into_values().cloned());
        }
        self.bindings
            .retain(|binding| !exact(binding) || !is_empty(binding));
        Ok(())
    }

    /// Remove rights from all exact-agent rows. Validate the candidate before
    /// publishing it, including any overlapping rights in positive bindings.
    pub fn remove_binding(
        &mut self,
        agent_id: &str,
        installation_id: &str,
        tools: &[String],
        events: &[String],
    ) -> Result<()> {
        self.check_edit_target(agent_id, installation_id)?;
        for tool in tools {
            check_name(tool, "tool", true)?;
        }
        for event in events {
            check_name(event, "event", false)?;
        }
        let exact = |binding: &ConnectorBindingConfigFile| {
            binding.agent_id == agent_id && binding.connector_id == installation_id
        };
        if !self.bindings.iter().any(exact) {
            bail!("no exact MCP binding for agent '{agent_id}' on '{installation_id}'");
        }

        let remove_all = tools.is_empty() && events.is_empty();
        let clear_tools = tools.iter().any(|tool| tool == "*");
        let mut removed_tools = BTreeSet::new();
        let mut removed_events = Vec::new();
        let mut candidate = self.bindings.clone();
        for binding in candidate.iter_mut().filter(|binding| exact(binding)) {
            binding.tools.retain(|tool| {
                let remove = remove_all || clear_tools || tools.contains(tool);
                if remove {
                    removed_tools.insert(tool.clone());
                }
                !remove
            });
            binding.events.retain(|event| {
                let remove = remove_all || events.contains(&event.event_name);
                if remove {
                    removed_events.push(event.clone());
                }
                !remove
            });
        }
        if clear_tools && removed_tools.is_empty() {
            bail!("no tools are granted in the exact MCP binding");
        }
        if !clear_tools {
            for tool in tools {
                if !removed_tools.contains(tool) {
                    if candidate.iter().any(|binding| {
                        exact(binding) && binding.tools.iter().any(|name| name == "*")
                    }) {
                        bail!("tool '{tool}' remains allowed by the exact binding's wildcard tool; use --tool '*' to clear or narrow that binding first");
                    }
                    bail!("tool '{tool}' is not granted in the exact MCP binding");
                }
            }
        }
        for event in events {
            if !removed_events
                .iter()
                .any(|removed| &removed.event_name == event)
            {
                bail!("event '{event}' is not granted in the exact MCP binding");
            }
        }
        candidate.retain(|binding| !exact(binding) || !is_empty(binding));
        for binding in candidate.iter().filter(|binding| {
            binding.connector_id == installation_id
                && (agent_id == "*" || binding.matches_agent(agent_id))
        }) {
            let tool_overlap = removed_tools.iter().any(|removed| {
                binding
                    .tools
                    .iter()
                    .any(|remaining| removed == remaining || removed == "*" || remaining == "*")
            });
            let event_overlap = removed_events.iter().any(|removed| {
                binding
                    .events
                    .iter()
                    .any(|remaining| event_grants_overlap(removed, remaining))
            });
            if tool_overlap || event_overlap {
                bail!(
                    "requested MCP rights remain covered by binding for agent '{}' on '{}'; narrow or remove that covering binding before revoking",
                    binding.agent_id,
                    installation_id
                );
            }
        }
        self.bindings = candidate;
        Ok(())
    }

    fn check_edit_target(&self, agent_id: &str, installation_id: &str) -> Result<()> {
        check_name(agent_id, "agent id", true)?;
        if !self.instances.contains_key(installation_id) {
            bail!("unknown connector '{installation_id}'");
        }
        Ok(())
    }
}

fn check_name(value: &str, kind: &str, allow_wildcard: bool) -> Result<()> {
    if value.is_empty()
        || value
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
        || (!allow_wildcard && value == "*")
    {
        bail!("invalid MCP {kind}");
    }
    Ok(())
}

fn is_empty(binding: &ConnectorBindingConfigFile) -> bool {
    binding.tools.is_empty() && binding.events.is_empty()
}

fn event_grants_overlap(a: &McpEventBindingConfigFile, b: &McpEventBindingConfigFile) -> bool {
    // Argument hints are advisory and do not gate subscription admission, so
    // coverage depends only on the event and its intersecting delivery modes.
    a.event_name == b.event_name
        && ["poll", "stream"]
            .iter()
            .any(|mode| a.allows_delivery(mode) && b.allows_delivery(mode))
}
