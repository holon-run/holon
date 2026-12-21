use super::*;

fn witness() -> MutationWitness {
    MutationWitness {
        operation_id: "operation-a".into(),
        family: MutationWitnessFamily::EpisodeMemory {
            key: EpisodeMemoryKey {
                agent_id: "agent-a".into(),
                identity_incarnation: 2,
                actual_dispatch_turn_id: "turn-a".into(),
            },
            invocation: EpisodeMemoryInvocation {
                message_id: "message-a".into(),
                turn_index: 1,
            },
            command_digest: "digest-a".into(),
        },
        original_attempt_finished: Arc::new(AtomicBool::new(false)),
        control_cancellation: None,
        control_owner_epoch: None,
        input_attempt: None,
        input_runtime: Vec::new(),
        input_stop_readonly: Vec::new(),
        input_stop_parent: None,
        input_status_parent: None,
        input_command_producer: None,
        input_child_producer: None,
        input_child_observations: Vec::new(),
        input_child_binding: None,
        input_child_running: None,
        input_child_binding_observation: None,
        input_pending_accepted: Arc::new(AtomicBool::new(false)),
        input_storage_replayed: Arc::new(AtomicBool::new(false)),
    }
}

#[test]
fn an_address_alone_does_not_prove_the_original_attempt_finished() {
    let original = witness();
    let saved = original.clone();
    let same_address_new_attempt = witness();
    assert!(!saved.original_attempt_finished());
    assert!(saved.same_attempt(&original));
    assert!(!saved.same_attempt(&same_address_new_attempt));
    original.finish_original_attempt();
    assert!(saved.original_attempt_finished());
    assert!(!same_address_new_attempt.original_attempt_finished());
    assert_eq!(saved.owner(), ("agent-a", 2));
}
