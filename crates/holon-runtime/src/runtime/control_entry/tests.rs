use super::*;
use crate::runtime::tests::support::{context_config, tempdir, StubProvider};

#[test]
fn direct_controls_are_new_intents_and_message_controls_keep_canonical_identity() {
    let home = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "control-identity",
        home.path().to_path_buf(),
        InitialWorkspaceBinding::Detached,
        String::new(),
        Arc::new(StubProvider::new("unused")),
        "control-identity".into(),
        context_config(),
    )
    .unwrap();
    let (first, first_invocation) =
        runtime.freeze_direct_control(ControlAction::Stop, AuthorityClass::RuntimeInstruction);
    let (second, _) =
        runtime.freeze_direct_control(ControlAction::Stop, AuthorityClass::RuntimeInstruction);
    assert_ne!(first.command_id, second.command_id);
    assert_eq!(
        first_invocation.authority_class,
        AuthorityClass::RuntimeInstruction
    );
    let message = MessageEnvelope::new(
        "control-identity",
        MessageKind::Control,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "stop".into(),
        },
    );
    let (key, invocation) = runtime
        .freeze_message_control(&message, ControlAction::Stop)
        .unwrap();
    let replay = runtime
        .freeze_message_control(&message, ControlAction::Stop)
        .unwrap();
    assert_eq!(key, replay.0);
    assert_eq!(invocation, replay.1);
    assert_eq!(invocation.authority_class, message.authority_class);
    let mut foreign = message;
    foreign.agent_id = "other-agent".into();
    assert!(runtime
        .freeze_message_control(&foreign, ControlAction::Stop)
        .is_err());
}
