use super::*;
#[test]
fn distinct_original_registries_do_not_share_an_instance_even_with_same_owner_epoch() -> Result<()>
{
    let scope = InputEvidenceScope {
        agent_id: "registry-instance".into(),
        identity_incarnation: 1,
    };
    let a = ControlCancellationRegistry::default();
    let b = ControlCancellationRegistry::default();
    a.cancel_local_producers();
    b.cancel_local_producers();
    let a = a
        .capture_retiring_producers(&scope, 7)?
        .finish(&a)?
        .expect("empty closed original registry");
    let b = b
        .capture_retiring_producers(&scope, 7)?
        .finish(&b)?
        .expect("empty closed original registry");
    assert_eq!(a.owner_epoch(), b.owner_epoch());
    assert_ne!(a.registry_id(), b.registry_id());
    Ok(())
}
