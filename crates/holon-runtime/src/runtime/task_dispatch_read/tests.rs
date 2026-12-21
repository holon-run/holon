    use super::*;

    #[test]
    fn scheduler_recovery_sources_omit_only_operator_prompts() {
        let mut source = MessageEnvelope::new(
            "default",
            MessageKind::OperatorPrompt,
            MessageOrigin::System {
                subsystem: "task_result_recovery".into(),
            },
            AuthorityClass::RuntimeInstruction,
            Priority::Background,
            MessageBody::Text {
                text: "p".repeat(16 * 1024),
            },
        );
        source.delivery_surface = Some(MessageDeliverySurface::RuntimeSystem);
        source.admission_context = Some(AdmissionContext::RuntimeOwned);
        source
            .source_refs
            .insert("task_result_message_id".into(), "result".into());
        source
            .source_refs
            .insert("task_result_owner_key".into(), "owner".into());
        assert!(!scheduler_recovery_source_required(&source));
        assert!(!recovery_source_shape(&source));
        assert!(!super::super::super::scheduler::runtime_owned_internal_followup(&source));
        for kind in [
            MessageKind::ChannelEvent,
            MessageKind::WebhookEvent,
            MessageKind::CallbackEvent,
            MessageKind::TimerTick,
            MessageKind::SystemTick,
            MessageKind::TaskResult,
            MessageKind::TaskStatus,
            MessageKind::Control,
            MessageKind::BriefAck,
            MessageKind::BriefResult,
            MessageKind::InternalFollowup,
        ] {
            source.kind = kind;
            assert!(scheduler_recovery_source_required(&source));
        }
        assert!(recovery_source_shape(&source));
    }

    #[test]
    fn scheduler_task_request_keeps_recovery_subset_and_strict_default() -> Result<()> {
        let mut work = WorkCaptureRequest::current();
        work.required_trigger_message_ids = (0..100).map(|n| format!("operator-{n}")).collect();
        let recovery = BTreeSet::from(["recovery".into(), "result".into()]);
        work.required_trigger_message_ids.extend(recovery.clone());
        work.required_task_ids.insert("task".into());
        let original_triggers = work.required_trigger_message_ids.clone();
        let selected = scheduler_task_request(&work, None, Some(&recovery))?;
        assert_eq!(selected.recovery_source_ids, recovery);
        assert_eq!(
            selected.required_keys,
            BTreeSet::from([TaskKey::new(TaskFamily::Task, "task")])
        );
        assert_eq!(work.required_trigger_message_ids, original_triggers);
        let ordinary = scheduler_task_request(&work, None, None)?;
        assert_eq!(ordinary.recovery_source_ids, original_triggers);
        let foreign = BTreeSet::from(["unselected".into()]);
        assert!(scheduler_task_request(&work, None, Some(&foreign)).is_err());
        Ok(())
    }

    #[test]
    fn exact_recovery_digest_preserves_independent_creation_source() -> Result<()> {
        let mut source = MessageEnvelope::new(
            "default",
            MessageKind::InternalFollowup,
            MessageOrigin::System {
                subsystem: "task_result_recovery".into(),
            },
            AuthorityClass::RuntimeInstruction,
            Priority::Background,
            MessageBody::Text {
                text: "recovery".into(),
            },
        );
        source.source_refs.insert(
            "task_result_command_creation_id".into(),
            "task-original".into(),
        );
        let original = exact_recovery_source_digest(&source)?;
        source.source_refs.insert(
            "task_result_command_creation_id".into(),
            "task-foreign".into(),
        );
        assert_ne!(original, exact_recovery_source_digest(&source)?);
        source.source_refs.insert(
            "task_result_command_creation_id".into(),
            "task-original".into(),
        );
        source
            .source_refs
            .insert("task_result_parent_turn_id".into(), "turn-foreign".into());
        assert_ne!(original, exact_recovery_source_digest(&source)?);
        Ok(())
    }

    #[test]
    fn recovery_observation_requires_both_digests_even_for_negative_predicates() {
        let mut observed = TaskRecoverySourceObservation {
            time_independent: true,
            exact_source_digest: Some("exact".into()),
            durable_source_digest: Some("durable".into()),
            candidate: None,
            exact_wait_id: None,
            wait_has_successor: false,
            queue_interrupted: false,
            agent_not_stopped: false,
            settled: false,
            paused_replays: BTreeMap::new(),
        };
        assert!(observed.ensure_prepared().is_ok());
        let exact = observed.exact_source_digest.take();
        assert!(observed.ensure_prepared().is_err());
        observed.exact_source_digest = exact;
        observed.durable_source_digest = None;
        assert!(observed.ensure_prepared().is_err());
    }

    #[test]
    fn stable_replay_checks_the_capture_clock_each_time_and_fails_closed() {
        let at = Utc::now();
        let mut replay = TaskRecoveryReplayObservation {
            recovery_epoch: 3,
            root_is_charged: true,
            interrupted_anchor: Some("anchor".into()),
            interrupted_anchor_not_before: Some(at),
        };
        for now in [
            at - chrono::Duration::nanoseconds(1),
            at,
            at + chrono::Duration::days(1),
            at - chrono::Duration::days(1),
        ] {
            assert_eq!(
                replay.permits_anchor_at("anchor", Some(now), true),
                now >= at
            );
        }
        assert!(!replay.permits_anchor_at("other", Some(at), true));
        assert!(!replay.permits_anchor_at("anchor", None, true));
        replay.root_is_charged = false;
        assert!(!replay.permits_anchor_at("anchor", Some(at), true));
        replay.root_is_charged = true;
        replay.interrupted_anchor_not_before = None;
        assert!(!replay.permits_anchor_at("anchor", Some(at), true));
        // Only the coverage gate may authorize a same-clock legacy observation.
        assert!(replay.permits_anchor_at("anchor", Some(at), false));
        replay.interrupted_anchor = None;
        assert!(!replay.permits_anchor_at("anchor", Some(at), false));
    }

