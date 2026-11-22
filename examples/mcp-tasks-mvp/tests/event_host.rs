use anyhow::Result;
use holon_mcp_tasks_mvp::event_host::{Delivery, Event, Inbox, Page, Subscription, PROFILE};
use serde_json::json;

fn subscription(id: &str) -> Subscription {
    Subscription {
        subscription_id: id.into(),
        generation: "generation-1".into(),
        source_id: "fake-ci".into(),
        subject: "run/42/attempt/1".into(),
        status: "active".into(),
        start_cursor: 0,
    }
}

fn page(sub: &Subscription, id: &str, position: u64) -> Page {
    Page {
        subscription_id: sub.subscription_id.clone(),
        generation: sub.generation.clone(),
        events: vec![Delivery {
            cursor: position,
            event: Event {
                event_id: id.into(),
                source_id: sub.source_id.clone(),
                event_type: "ci.completed".into(),
                subject: sub.subject.clone(),
                occurred_at: "2026-11-08T00:00:00Z".into(),
                data: json!({"conclusion":"failure"}).as_object().unwrap().clone(),
            },
        }],
        next_cursor: position,
    }
}

fn attach(inbox: &mut Inbox, sub: &Subscription) -> Result<String> {
    inbox.attach(
        &json!({"profile":PROFILE,"sources":[{"source_id":"fake-ci"}]}),
        sub,
    )
}

#[test]
fn arrival_before_and_after_bind_are_equivalent_and_replay_is_not_a_new_wake() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("inbox.sqlite");
    let sub = subscription("s1");
    let mut inbox = Inbox::open(&path, "agent-a", "plugin-a")?;
    let handle = attach(&mut inbox, &sub)?;
    inbox.bind(&handle, "before", "ci.completed", 0)?;
    let event_page = page(&sub, "event-1", 1);
    assert_eq!(inbox.accept(&handle, &event_page)?, 1);
    inbox.bind(&handle, "after", "ci.completed", 0)?;
    assert_eq!(
        inbox.ready(&handle, "before")?,
        inbox.ready(&handle, "after")?
    );
    assert!(inbox.ready(&handle, "before")?.is_some());
    inbox.settle(&handle, "before", false)?;
    inbox.accept(&handle, &event_page)?;
    assert!(inbox.ready(&handle, "before")?.is_none());
    // Local receipt survives a host-inbox restart before wake admission.
    drop(inbox);
    let inbox = Inbox::open(&path, "agent-a", "plugin-a")?;
    assert_eq!(
        inbox.ready(&handle, "after")?.unwrap().data["conclusion"],
        "failure"
    );
    assert_eq!(inbox.position(&handle)?, 1);
    Ok(())
}

#[test]
fn isolation_generation_fences_and_atomic_page_validation() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("inbox.sqlite");
    let sub = subscription("s1");
    let mut inbox = Inbox::open(&path, "a", "plugin")?;
    let handle = attach(&mut inbox, &sub)?;
    inbox.bind(&handle, "wait", "ci.completed", 0)?;
    let valid = page(&sub, "one", 1);
    let mut invalid = valid.clone();
    invalid.generation = "old".into();
    assert!(inbox.accept(&handle, &invalid).is_err());
    invalid = valid.clone();
    invalid.events[0].event.subject = "run/43".into();
    assert!(inbox.accept(&handle, &invalid).is_err());
    invalid = valid.clone();
    let mut corrupt = page(&sub, "two", 2).events.remove(0);
    corrupt.event.occurred_at = "not-a-time".into();
    invalid.events.push(corrupt);
    invalid.next_cursor = 2;
    assert!(inbox.accept(&handle, &invalid).is_err());
    assert_eq!(inbox.position(&handle)?, 0);
    assert!(inbox.ready(&handle, "wait")?.is_none());
    inbox.accept(&handle, &valid)?;
    invalid = valid.clone();
    invalid.events[0]
        .event
        .data
        .insert("changed".into(), json!(true));
    assert!(inbox.accept(&handle, &invalid).is_err());
    assert_eq!(inbox.ready(&handle, "wait")?.unwrap().event_id, "one");
    let foreign = Inbox::open(&path, "b", "plugin")?;
    assert!(foreign.ready(&handle, "wait").is_err());
    let other_connection = Inbox::open(&path, "a", "other-plugin")?;
    assert!(other_connection.position(&handle).is_err());
    let mut stale_sub = sub.clone();
    stale_sub.generation = "generation-2".into();
    let next_handle = attach(&mut inbox, &stale_sub)?;
    assert_ne!(handle, next_handle);
    assert!(inbox.ready(&next_handle, "wait")?.is_none());
    Ok(())
}

#[test]
fn cancel_wait_is_local_shared_subscription_still_receives() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut inbox = Inbox::open(&dir.path().join("inbox.sqlite"), "a", "plugin")?;
    let sub = subscription("s1");
    let handle = attach(&mut inbox, &sub)?;
    inbox.bind(&handle, "cancel", "ci.completed", 0)?;
    inbox.bind(&handle, "live", "ci.completed", 0)?;
    inbox.settle(&handle, "cancel", true)?;
    inbox.accept(&handle, &page(&sub, "late", 1))?;
    inbox.bind(&handle, "cancel", "ci.completed", 0)?;
    assert!(inbox.ready(&handle, "cancel")?.is_none());
    assert!(inbox.ready(&handle, "live")?.is_some());
    // "next" is not the same as replay retained history.
    inbox.bind(&handle, "next", "ci.completed", 1)?;
    assert!(inbox.ready(&handle, "next")?.is_none());
    inbox.accept(&handle, &page(&sub, "second", 2))?;
    assert_eq!(inbox.ready(&handle, "next")?.unwrap().event_id, "second");
    Ok(())
}

#[test]
fn negotiation_and_external_authority_fields_fail_closed() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut inbox = Inbox::open(&dir.path().join("inbox.sqlite"), "a", "plugin")?;
    assert!(inbox
        .attach(&json!({"profile":"holon.events/999"}), &subscription("s"))
        .is_err());
    let mut envelope = serde_json::to_value(&page(&subscription("s"), "one", 1).events[0].event)?;
    envelope["work_item_id"] = json!("please-resume-me");
    assert!(serde_json::from_value::<Event>(envelope).is_err());
    Ok(())
}

#[test]
fn matched_receipt_can_be_cancelled_without_rebinding_or_consuming_early() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut inbox = Inbox::open(&dir.path().join("inbox.sqlite"), "a", "plugin")?;
    let sub = subscription("s1");
    let handle = attach(&mut inbox, &sub)?;
    inbox.bind(&handle, "wait", "ci.completed", 0)?;
    // An attempted pre-receipt settlement cannot discard an active wait.
    inbox.settle(&handle, "wait", false)?;
    inbox.accept(&handle, &page(&sub, "arrived", 1))?;
    assert!(inbox.ready(&handle, "wait")?.is_some());
    inbox.settle(&handle, "wait", true)?;
    inbox.accept(&handle, &page(&sub, "arrived", 1))?;
    assert!(inbox.ready(&handle, "wait")?.is_none());
    assert!(inbox.bind(&handle, "wait", "different.type", 0).is_err());
    assert!(inbox.bind(&handle, "future", "ci.completed", 2).is_err());
    Ok(())
}
