use super::*;

#[test]
fn repeated_context_layers_collapse_to_one_message() {
    let root = anyhow::anyhow!("message wait child lineage differs from the original scope group");
    let error = root
        .context("shared command history requires explicit ownership resolution")
        .context("shared command history requires explicit ownership resolution")
        .context("shared command history requires explicit ownership resolution");

    let message = deletion_failure_message(&error);

    assert_eq!(
        message
            .matches("shared command history requires explicit ownership resolution")
            .count(),
        1,
        "{message}"
    );
    assert!(
        message.ends_with("message wait child lineage differs from the original scope group"),
        "{message}"
    );
}

#[test]
fn distinct_context_layers_are_preserved_once_each() {
    let error = anyhow::anyhow!("lock held")
        .context("clearing deletion-private table queue_entries")
        .context("deletion phase Index failed");

    assert_eq!(
        deletion_failure_message(&error),
        "deletion phase Index failed: clearing deletion-private table queue_entries: lock held"
    );
}

#[test]
fn ownership_marker_drives_classification() {
    let transient = anyhow::anyhow!("database is locked");
    assert_eq!(
        classify_deletion_failure(&transient),
        DeletionFailureClass::Retryable
    );

    let unresolved = anyhow::Error::new(DeletionOwnershipUnresolved::new(
        "shared history requires explicit ownership resolution",
    ))
    .context("deletion phase Index failed");
    assert_eq!(
        classify_deletion_failure(&unresolved),
        DeletionFailureClass::NeedsOwnershipResolution
    );
}
