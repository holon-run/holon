use anyhow::Result;
use chrono::{TimeZone, Utc};
use holon_domain::*;

use super::{name_key, registry_connection, RELATIONS};
use crate::agent_registry::{relations::LegacySupervisionTaskEvidence, upsert_agent_identity_tx};

fn identity(
    agent_id: &str,
    kind: AgentKind,
    visibility: AgentVisibility,
    ownership: AgentOwnership,
    preset: AgentProfilePreset,
    parent_agent_id: Option<&str>,
    task_id: Option<&str>,
) -> AgentIdentityRecord {
    let created_at = Utc.with_ymd_and_hms(2026, 9, 6, 0, 0, 0).unwrap();
    let mut identity = AgentIdentityRecord::new(
        agent_id,
        kind,
        visibility,
        ownership,
        preset,
        parent_agent_id.map(str::to_string),
        task_id.map(str::to_string),
    );
    identity.created_at = created_at;
    identity.updated_at = created_at;
    identity
}

fn task_evidence(
    task_id: &str,
    owner_agent_id: &str,
    child_agent_id: &str,
) -> LegacySupervisionTaskEvidence {
    LegacySupervisionTaskEvidence {
        task_id: task_id.into(),
        owner_agent_id: owner_agent_id.into(),
        child_agent_id: Some(child_agent_id.into()),
        is_child_agent_task: true,
        delegated_from_work_item_id: Some("work-parent".into()),
    }
}

#[test]
fn project_agent_canonical_relations_covers_legacy_evidence_conflicts_and_precedence() {
    let public_named = identity(
        "worker",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    let private_child = |parent: &str, task: &str| {
        identity(
            "child",
            AgentKind::Child,
            AgentVisibility::Private,
            AgentOwnership::ParentSupervised,
            AgentProfilePreset::PrivateChild,
            Some(parent),
            Some(task),
        )
    };
    let mut conflicting_child = private_child("parent-a", "task-child");
    conflicting_child.lineage_parent_agent_id = Some("parent-b".into());

    let mut canonical_override = public_named.clone();
    canonical_override.durability = Some(holon_domain::AgentDurability::Persistent);
    let canonical_durability = AgentDurabilityRecord {
        agent_id: "worker".into(),
        durability: AgentCanonicalDurability::Ephemeral,
        revision: 4,
        created_at: canonical_override.created_at,
    };

    let cases = [
        (
            "public_named_legacy",
            public_named,
            AgentCanonicalRecordSet::default(),
            None,
            AgentCanonicalResolution::Resolved,
            None,
            None,
            Some(AgentCanonicalDurability::Persistent),
            Some(AgentLifecycleAttachment::Independent),
            Some(AgentCanonicalValueSource::Legacy),
            None,
        ),
        (
            "private_child_with_task_evidence",
            private_child("parent", "task-child"),
            AgentCanonicalRecordSet::default(),
            Some(task_evidence("task-child", "parent", "child")),
            AgentCanonicalResolution::Resolved,
            Some("parent"),
            Some(("parent", Some("work-parent"))),
            Some(AgentCanonicalDurability::Ephemeral),
            Some(AgentLifecycleAttachment::SupervisionAttached),
            Some(AgentCanonicalValueSource::Legacy),
            None,
        ),
        (
            "parent_supervised_without_task_not_guessed",
            private_child("parent", "missing-task"),
            AgentCanonicalRecordSet::default(),
            None,
            AgentCanonicalResolution::MissingEvidence,
            Some("parent"),
            None,
            None,
            None,
            None,
            None,
        ),
        (
            "conflicting_legacy_parent_fields",
            conflicting_child,
            AgentCanonicalRecordSet::default(),
            Some(task_evidence("task-child", "parent-a", "child")),
            AgentCanonicalResolution::Contradictory,
            None,
            None,
            None,
            None,
            None,
            Some(AgentCanonicalRelationAxis::Lineage),
        ),
        (
            "canonical_durability_wins_over_legacy",
            canonical_override,
            AgentCanonicalRecordSet {
                durability: Some(canonical_durability.clone()),
                ..Default::default()
            },
            None,
            AgentCanonicalResolution::Contradictory,
            None,
            None,
            Some(AgentCanonicalDurability::Ephemeral),
            Some(AgentLifecycleAttachment::Independent),
            Some(AgentCanonicalValueSource::Canonical),
            Some(AgentCanonicalRelationAxis::Durability),
        ),
    ];

    for (
        case,
        record,
        canonical,
        task,
        resolution,
        parent,
        supervision,
        durability,
        attachment,
        durability_source,
        contradictory_axis,
    ) in cases
    {
        let projection = RELATIONS
            .project_agent_canonical_relations(&record, canonical, task.as_ref())
            .unwrap();
        assert_eq!(projection.resolution, resolution, "case={case}");
        assert_eq!(
            projection
                .lineage
                .as_ref()
                .map(|r| r.parent_agent_id.as_str()),
            parent,
            "case={case}"
        );
        assert_eq!(
            projection.supervision.as_ref().map(|r| (
                r.supervisor_agent_id.as_str(),
                r.delegated_from_work_item_id.as_deref()
            )),
            supervision,
            "case={case}"
        );
        assert_eq!(
            projection.durability.as_ref().map(|r| r.durability),
            durability,
            "case={case}"
        );
        assert_eq!(
            projection
                .lifecycle_attachment
                .as_ref()
                .map(|r| r.attachment),
            attachment,
            "case={case}"
        );
        assert_eq!(
            projection.sources.durability, durability_source,
            "case={case}"
        );
        assert_eq!(
            projection.sources.capability_policy,
            Some(AgentCanonicalValueSource::Legacy),
            "case={case}"
        );
        assert_eq!(
            projection.message_policy.as_ref().unwrap().default_effect,
            AgentPolicyEffect::Deny,
            "case={case}"
        );
        if case == "canonical_durability_wins_over_legacy" {
            assert_eq!(projection.durability, Some(canonical_durability.clone()));
        }
        if let Some(axis) = contradictory_axis {
            assert!(
                projection.issues.iter().any(|issue| {
                    issue.axis == axis
                        && issue.resolution == AgentCanonicalResolution::Contradictory
                }),
                "case={case}: expected contradictory issue for {axis:?}"
            );
        }
    }
}

#[test]
fn canonical_projection_round_trips_and_has_json_schema() {
    let identity = identity(
        "worker",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    let projection = RELATIONS
        .project_agent_canonical_relations(&identity, AgentCanonicalRecordSet::default(), None)
        .unwrap();
    let json = serde_json::to_value(&projection).unwrap();
    assert_eq!(
        serde_json::from_value::<AgentCanonicalRelationsProjection>(json).unwrap(),
        projection
    );
    let schema =
        serde_json::to_value(schemars::schema_for!(AgentCanonicalRelationsProjection)).unwrap();
    assert!(schema.get("$defs").is_some() || schema.get("definitions").is_some());
}

#[test]
fn repository_round_trips_mixed_canonical_and_legacy_axes() -> Result<()> {
    let mut connection = registry_connection()?;
    let tx = connection.transaction()?;
    let parent = identity(
        "parent",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    let child = identity(
        "child",
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some("parent"),
        Some("task-child"),
    );
    assert!(upsert_agent_identity_tx(&tx, &parent, name_key)?);
    assert!(!upsert_agent_identity_tx(&tx, &parent, name_key)?);
    upsert_agent_identity_tx(&tx, &child, name_key)?;

    RELATIONS.upsert_lineage_tx(
        &tx,
        &AgentLineageRecord {
            child_agent_id: "child".into(),
            parent_agent_id: "parent".into(),
            creation_cause: AgentLineageCreationCause::Migration,
            revision: 1,
            created_at: child.created_at,
        },
    )?;
    RELATIONS.upsert_supervision_tx(
        &tx,
        &AgentSupervisionRecord {
            supervision_id: "supervision-child".into(),
            supervisor_agent_id: "parent".into(),
            child_agent_id: "child".into(),
            delegated_from_work_item_id: Some("work-parent".into()),
            delegated_from_task_id: Some("task-child".into()),
            state: AgentSupervisionState::Active,
            revision: 1,
            created_at: child.created_at,
            updated_at: child.updated_at,
            supervisor_incarnation: None,
            child_incarnation: None,
            closed_at: None,
            close_reason: None,
        },
    )?;
    RELATIONS.upsert_durability(
        &tx,
        &AgentDurabilityRecord {
            agent_id: "child".into(),
            durability: AgentCanonicalDurability::Ephemeral,
            revision: 1,
            created_at: child.created_at,
        },
    )?;
    RELATIONS.upsert_lifecycle_attachment(
        &tx,
        &AgentLifecycleAttachmentRecord {
            agent_id: "child".into(),
            attachment: AgentLifecycleAttachment::SupervisionAttached,
            revision: 1,
            created_at: child.created_at,
        },
    )?;
    RELATIONS.upsert_capability_policy_tx(
        &tx,
        &AgentCapabilityPolicyRecord {
            agent_id: "child".into(),
            revision: 1,
            rules: vec![AgentCapabilityPolicyRule {
                family: AgentCapabilityFamily::CoreAgent,
                effect: AgentPolicyEffect::Allow,
            }],
            created_at: child.created_at,
        },
    )?;
    RELATIONS.upsert_message_policy_tx(
        &tx,
        &AgentMessagePolicyRecord {
            agent_id: "child".into(),
            revision: 1,
            default_effect: AgentPolicyEffect::Deny,
            rules: vec![AgentMessagePolicyRule {
                principal_kind: AgentMessagePrincipalKind::SupervisingParent,
                principal_id: Some("parent".into()),
                route: Some("supervision_follow_up".into()),
                effect: AgentPolicyEffect::Allow,
            }],
            created_at: child.created_at,
        },
    )?;

    tx.commit()?;
    let projection = RELATIONS
        .canonical_relations_from_connection(&connection, "child")?
        .unwrap();
    assert_eq!(projection.resolution, AgentCanonicalResolution::Resolved);
    assert_eq!(
        projection.sources.lineage,
        Some(AgentCanonicalValueSource::Canonical)
    );
    assert_eq!(
        projection.sources.supervision,
        Some(AgentCanonicalValueSource::Canonical)
    );
    assert_eq!(
        projection.sources.capability_policy,
        Some(AgentCanonicalValueSource::Canonical)
    );
    assert_eq!(
        projection.sources.message_policy,
        Some(AgentCanonicalValueSource::Canonical)
    );
    assert_eq!(
        projection.lineage.unwrap().creation_cause,
        AgentLineageCreationCause::Migration
    );
    Ok(())
}

#[test]
fn lineage_children_merges_canonical_and_legacy_records() -> Result<()> {
    let mut connection = registry_connection()?;
    let tx = connection.transaction()?;
    let parent = identity(
        "parent",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    let canonical_child = identity(
        "canonical-child",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    let legacy_child = identity(
        "legacy-child",
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some("parent"),
        Some("task-legacy"),
    );
    for record in [&parent, &canonical_child, &legacy_child] {
        upsert_agent_identity_tx(&tx, record, name_key)?;
    }
    RELATIONS.upsert_lineage_tx(
        &tx,
        &AgentLineageRecord {
            child_agent_id: "canonical-child".into(),
            parent_agent_id: "parent".into(),
            creation_cause: AgentLineageCreationCause::Migration,
            revision: 1,
            created_at: canonical_child.created_at,
        },
    )?;

    tx.commit()?;
    let children = RELATIONS.lineage_children(&connection, "parent")?;
    assert_eq!(
        children
            .iter()
            .map(|record| record.child_agent_id.as_str())
            .collect::<Vec<_>>(),
        vec!["canonical-child", "legacy-child"],
        "canonical rows win over the legacy identity fallback and results stay sorted"
    );
    assert_eq!(children[1].parent_agent_id, "parent");
    assert_eq!(
        children[1].creation_cause,
        AgentLineageCreationCause::LegacySpawn
    );
    assert!(
        RELATIONS.lineage_children(&connection, "other")?.is_empty(),
        "children of an unrelated parent must not be returned"
    );
    Ok(())
}

#[test]
fn repository_rejects_two_active_supervisors_for_one_child() -> Result<()> {
    let mut connection = registry_connection()?;
    let tx = connection.transaction()?;
    for identity in [
        identity(
            "parent-a",
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        ),
        identity(
            "parent-b",
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        ),
        identity(
            "child",
            AgentKind::Child,
            AgentVisibility::Private,
            AgentOwnership::ParentSupervised,
            AgentProfilePreset::PrivateChild,
            Some("parent-a"),
            Some("task-child"),
        ),
    ] {
        upsert_agent_identity_tx(&tx, &identity, name_key)?;
    }
    let created_at = Utc.with_ymd_and_hms(2026, 9, 6, 0, 0, 0).unwrap();
    RELATIONS.upsert_supervision_tx(
        &tx,
        &AgentSupervisionRecord {
            supervision_id: "supervision-a".into(),
            supervisor_agent_id: "parent-a".into(),
            child_agent_id: "child".into(),
            delegated_from_work_item_id: None,
            delegated_from_task_id: Some("task-child".into()),
            state: AgentSupervisionState::Active,
            revision: 1,
            created_at,
            updated_at: created_at,
            supervisor_incarnation: None,
            child_incarnation: None,
            closed_at: None,
            close_reason: None,
        },
    )?;
    let error = RELATIONS
        .upsert_supervision_tx(
            &tx,
            &AgentSupervisionRecord {
                supervision_id: "supervision-b".into(),
                supervisor_agent_id: "parent-b".into(),
                child_agent_id: "child".into(),
                delegated_from_work_item_id: None,
                delegated_from_task_id: Some("task-child".into()),
                state: AgentSupervisionState::Active,
                revision: 1,
                created_at,
                updated_at: created_at,
                supervisor_incarnation: None,
                child_incarnation: None,
                closed_at: None,
                close_reason: None,
            },
        )
        .unwrap_err();
    assert!(error.to_string().contains("UNIQUE constraint failed"));
    Ok(())
}
