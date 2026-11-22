//! End-to-end test through a separate MCP stdio plugin; no upstream network.
use std::{path::Path, time::Duration};

use anyhow::{Context, Result};
use holon::event_inbox::{mcp::Plugin, Binding, Inbox};
use serde_json::{json, Value};
use tokio::process::Command;

const OWNER: &str = "agent-a/incarnation-1";
const INSTALLATION: &str = "local-issues";
const HANDLE: &str = "event-inbox:issues";

fn command(source: &Path, mode: &str) -> Command {
    let mut cmd = Command::new("python3");
    cmd.env_clear()
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/mcp_events/poll_plugin.py"
        ))
        .arg(source)
        .arg(mode);
    cmd
}

fn event(id: &str, name: &str, repo: &str) -> Value {
    json!({
        "eventId": id,
        "name": name,
        "timestamp": "2026-11-22T16:00:00Z",
        "data": {"repo": repo, "number": 42},
    })
}

fn write(path: &Path, events: &[Value]) -> Result<()> {
    std::fs::write(path, serde_json::to_vec(events)?)?;
    Ok(())
}

#[tokio::test]
async fn standard_poll_to_host_inbox_survives_restart_and_ack_is_local() -> Result<()> {
    tokio::time::timeout(Duration::from_secs(20), async {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("source.json");
        let db = dir.path().join("inbox.sqlite");
        let old = event("old", "issue.opened", "example/project");
        let fresh = event("issue-42", "issue.opened", "example/project");
        let other = event("other-repo", "issue.opened", "other/project");
        let invalid = event("invalid", "issue.closed", "example/project");
        let retry = event("issue-43", "issue.opened", "example/project");
        write(&source, std::slice::from_ref(&old))?;

        let binding = Binding {
            owner: OWNER.into(),
            installation: INSTALLATION.into(),
            name: "issue.opened".into(),
            arguments: serde_json::from_value(json!({"repo":"example/project"}))?,
        };
        let mut inbox = Inbox::open(&db)?;
        inbox.bind(HANDLE, &binding)?;
        inbox.bind(HANDLE, &binding)?;
        let mut other_installation = binding.clone();
        other_installation.installation = "also-offers-issue.opened".into();
        assert!(inbox.bind(HANDLE, &other_installation).is_err());
        inbox.bind("other-binding", &other_installation)?;

        let mut plugin = Plugin::connect(INSTALLATION.into(), command(&source, "normal")).await?;
        assert_eq!(plugin.catalog().len(), 1);
        assert!(plugin
            .poll(&mut inbox, OWNER, "other-binding")
            .await
            .is_err());
        assert_eq!(plugin.poll(&mut inbox, OWNER, HANDLE).await?.inserted, 0);
        write(&source, &[old.clone(), fresh.clone(), other.clone()])?;
        assert_eq!(plugin.poll(&mut inbox, OWNER, HANDLE).await?.inserted, 1);
        drop(inbox);
        drop(plugin);

        let mut inbox = Inbox::open(&db)?;
        let pending = inbox.pending_notifications(OWNER, HANDLE)?;
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].event.event_id, "issue-42");
        let position = pending[0].position;
        assert!(inbox.ack("agent-b", HANDLE, position).is_err());
        inbox.mark_notified(OWNER, HANDLE, position)?;
        assert!(inbox.pending_notifications(OWNER, HANDLE)?.is_empty());
        assert!(!inbox.list(OWNER, HANDLE, 0)?[0].consumed);
        inbox.ack(OWNER, HANDLE, position)?;
        inbox.ack(OWNER, HANDLE, position)?;

        // Replay a duplicate, then a valid event followed by an invalid one.
        // Rejection must roll back both the inserted event and the opaque cursor.
        let mut plugin = Plugin::connect(INSTALLATION.into(), command(&source, "normal")).await?;
        let mut upstream = vec![old, fresh.clone(), other, fresh, retry.clone(), invalid];
        write(&source, &upstream)?;
        assert!(plugin.poll(&mut inbox, OWNER, HANDLE).await.is_err());
        assert!(inbox.list(OWNER, HANDLE, position)?.is_empty());
        upstream.pop();
        write(&source, &upstream)?;
        let receipt = plugin.poll(&mut inbox, OWNER, HANDLE).await?;
        assert_eq!(receipt.inserted, 1);
        assert_eq!(receipt.next_poll_ms, Some(1_000));
        assert_eq!(
            inbox.pending_notifications(OWNER, HANDLE)?[0]
                .event
                .event_id,
            "issue-43"
        );
        assert!(inbox.list(OWNER, HANDLE, 0)?[0].consumed);

        let mut plugin = Plugin::connect(INSTALLATION.into(), command(&source, "gap")).await?;
        assert!(plugin.poll(&mut inbox, OWNER, HANDLE).await?.gap_detected);
        let mut plugin = Plugin::connect(INSTALLATION.into(), command(&source, "normal")).await?;
        assert!(plugin.poll(&mut inbox, OWNER, HANDLE).await?.gap_detected);
        Ok(())
    })
    .await
    .context("MCP poll–inbox scenario timed out")?
}

#[tokio::test]
async fn plugin_without_events_extension_is_not_accepted() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let result = Plugin::connect(
        INSTALLATION.into(),
        command(&dir.path().join("unused.json"), "no-events"),
    )
    .await;
    assert!(matches!(result, Err(error) if error.to_string().contains("did not advertise Events")));
    Ok(())
}
