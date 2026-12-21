use super::*;

#[cfg(test)]
mod tests;
use anyhow::bail;

impl ConnectorConfigFile {
    /// Grant canonical connector-wide access for `(agent_id, installation_id)`.
    ///
    /// Legacy `tools` and `events` parameters are validated for compatibility
    /// when supplied, but do not form a runtime admission ceiling. Materializes
    /// canonical `connectors.access` without deleting legacy `bindings`.
    pub fn upsert_binding(
        &mut self,
        agent_id: &str,
        installation_id: &str,
        tools: &[String],
        events: &[McpEventBindingConfigFile],
    ) -> Result<()> {
        self.check_edit_target(agent_id, installation_id)?;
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

        self.materialize_access();
        let access = self
            .access
            .as_mut()
            .expect("materialize_access initializes canonical access");
        let entry = ConnectorAccessConfigFile {
            agent_id: agent_id.into(),
            connector_id: installation_id.into(),
        };
        if !access.contains(&entry) {
            access.push(entry);
            access.sort();
            access.dedup();
        }
        Ok(())
    }

    /// Revoke canonical connector-wide access for `(agent_id, installation_id)`.
    ///
    /// Partial revocation with `--tool` or `--event` is rejected because access
    /// is connector-wide. Fails without changing configuration if wildcard
    /// access (`agent_id == "*"`) still covers the target agent.
    pub fn remove_binding(
        &mut self,
        agent_id: &str,
        installation_id: &str,
        tools: &[String],
        events: &[String],
    ) -> Result<()> {
        self.check_edit_target(agent_id, installation_id)?;
        if !tools.is_empty() || !events.is_empty() {
            bail!(
                "connector access is connector-wide and cannot be partially revoked by --tool or --event; omit --tool and --event to revoke access for agent '{agent_id}' on '{installation_id}'"
            );
        }

        let mut candidate = self.clone();
        candidate.materialize_access();
        let access = candidate
            .access
            .as_mut()
            .expect("materialize_access initializes canonical access");
        let exact = |entry: &ConnectorAccessConfigFile| {
            entry.agent_id == agent_id && entry.connector_id == installation_id
        };
        if !access.iter().any(exact) {
            bail!("no exact connector access for agent '{agent_id}' on '{installation_id}'");
        }
        if agent_id != "*"
            && access
                .iter()
                .any(|entry| entry.connector_id == installation_id && entry.agent_id == "*")
        {
            bail!(
                "connector access for agent '{agent_id}' on '{installation_id}' remains covered by wildcard access for agent '*'; remove wildcard access before revoking"
            );
        }
        access.retain(|entry| !exact(entry));
        self.access = candidate.access;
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
