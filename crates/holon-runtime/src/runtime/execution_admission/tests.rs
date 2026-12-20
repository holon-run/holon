use super::*;
#[test]
fn process_exit_cap_requires_closed_admission_with_no_original_lease() {
    let gate = ExecutionAdmission::default();
    assert!(!gate.is_closed_and_quiescent());
    let lease = gate.lease().unwrap();
    gate.force_close();
    assert!(!gate.is_closed_and_quiescent());
    drop(lease);
    assert!(gate.is_closed_and_quiescent());
}
#[test]
fn forced_close_preserves_in_flight_leases_and_cannot_be_rolled_back() {
    let gate = ExecutionAdmission::default();
    let lease = gate.lease().unwrap();
    gate.force_close();
    assert!(gate.lease().is_err());
    drop(lease);
    assert!(!gate.is_open());
    assert!(gate.lease().is_err());

    let gate = ExecutionAdmission::default();
    let provisional_close = gate.try_close().unwrap();
    gate.force_close();
    drop(provisional_close);
    assert!(!gate.is_open());
    assert!(gate.lease().is_err());
}

#[test]
fn work_and_closure_have_one_winner() {
    let gate = ExecutionAdmission::default();
    let lease = gate.lease().unwrap();
    assert!(gate.try_close().is_err());
    drop(lease);
    let closing = gate.try_close().unwrap();
    assert!(gate.lease().is_err());
    drop(closing); // failed admission reopens the instance.
    assert!(gate.lease().is_ok());
    gate.try_close().unwrap().commit();
    assert!(gate.lease().is_err());
}
