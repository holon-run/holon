use super::*;

#[test]
fn public_foundations_degrade_only_epoch_proof_and_recover_after_read_errors() -> Result<()> {
    let home = tempfile::tempdir()?;
    let db = crate::runtime_db::RuntimeDb::open_and_migrate(
        home.path().join("runtime.sqlite"),
        home.path().join("runtime.lock"),
    )?;
    {
        let connection = db.connection()?;
        connection.execute(
            "UPDATE observer_sync_capability_verifications
             SET verified = CASE WHEN capability IN (?1, ?2, ?3) THEN 1 ELSE 0 END",
            rusqlite::params![
                RUNTIME_IDENTITY_STABLE,
                ROSTER_SNAPSHOT_VERIFIED,
                CONVERSATION_READ_VERIFIED,
            ],
        )?;
        connection.execute(
            "UPDATE observer_sync_capability_verifications
             SET verified = 1, verification_version = ?1,
                 event_log_epoch = (SELECT value FROM runtime_metadata WHERE key = 'event_log_epoch'),
                 event_generation = 0, verified_event_generation = 0
             WHERE capability = ?2",
            rusqlite::params![
                EVENT_PROJECTION_EFFECT_VERIFIER_VERSION,
                EVENT_PROJECTION_EFFECT_COMPLETE,
            ],
        )?;
    }
    let check = |proof| -> Result<()> {
        let actual = db.observer_sync_foundations()?;
        assert_eq!(actual.event_projection_effect_complete, proof);
        assert!(actual.runtime_identity_stable);
        assert!(!actual.agent_identity_reserved);
        assert!(actual.roster_snapshot_verified);
        assert!(!actual.projection_snapshot_verified);
        assert!(!actual.brief_atomic_linkage_verified);
        assert!(actual.conversation_read_verified);
        Ok(())
    };
    check(true)?;
    {
        let connection = db.connection()?;
        connection.execute("ALTER TABLE runtime_metadata RENAME TO saved_metadata", [])?;
    }
    check(false)?;
    {
        let connection = db.connection()?;
        connection.execute("ALTER TABLE saved_metadata RENAME TO runtime_metadata", [])?;
    }
    check(true)?;
    db.connection()?.execute(
        "UPDATE runtime_metadata SET value = X'65706f6368' WHERE key = 'event_log_epoch'",
        [],
    )?;
    check(false)?;
    db.connection()?.execute(
        "DELETE FROM runtime_metadata WHERE key = 'event_log_epoch'",
        [],
    )?;
    check(false)?;
    Ok(())
}
