use super::*;
use crate::ids::{visibility_scope_id, visibility_scope_id_bytes};
use sha2::{Digest, Sha256};

fn legacy_scope(runtime: &str, principal: &str, entitlement: &str, generation: u64) -> String {
    // Independent pre-change algorithm, including decimal formatting and hex.
    let mut hash = Sha256::new();
    let decimal = generation.to_string();
    for bytes in [
        b"holon.visibility-scope.v1\x00".as_slice(),
        runtime.as_bytes(),
        b"\x00",
        principal.as_bytes(),
        b"\x00",
        entitlement.as_bytes(),
        b"\x00",
        decimal.as_bytes(),
    ] {
        hash.update(bytes);
    }
    let digest = hash.finalize();
    let hex: String = digest[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("vscope1_{hex}")
}

fn fixture() -> Result<(tempfile::TempDir, crate::runtime_db::RuntimeDb)> {
    let home = tempfile::tempdir()?;
    let db = crate::runtime_db::RuntimeDb::open_and_migrate(
        home.path().join("runtime.sqlite"),
        home.path().join("runtime.lock"),
    )?;
    Ok((home, db))
}

fn assert_no_probe(connection: &Connection) -> Result<()> {
    assert!(connection.is_autocommit());
    for table in ["agent_identity_reservations", "agent_identities"] {
        let count: u64 = connection.query_row(
            &format!("SELECT COUNT(*) FROM {table} WHERE agent_id = ?1"),
            ["__observer_sync_reservation_probe__"],
            |row| row.get(0),
        )?;
        assert_eq!(count, 0, "{table}");
    }
    Ok(())
}

#[test]
fn fixed_scope_matches_legacy_bytes_at_every_decimal_width() {
    let mut generations = vec![0, 1, u64::MAX - 1, u64::MAX];
    for exponent in 1..=19 {
        let boundary = 10u64.pow(exponent);
        generations.extend([boundary - 1, boundary, boundary + 1]);
    }
    for (runtime, principal, entitlement) in [
        ("runtime_fixture", "public", "public"),
        ("", "", ""),
        ("runtime_汉字_\"\\\n", "principal\0one", "\0entitlement"),
        ("a\0b", "c", "d"),
        ("a", "b\0c", "d"),
    ] {
        for &generation in &generations {
            let expected = legacy_scope(runtime, principal, entitlement, generation);
            let actual = visibility_scope_id_bytes(runtime, principal, entitlement, generation);
            assert_eq!(actual.len(), 40);
            assert!(actual.is_ascii());
            assert_eq!(actual.as_slice(), expected.as_bytes());
            assert_eq!(
                visibility_scope_id(runtime, principal, entitlement, generation),
                expected,
            );
            assert_eq!(&actual[..16], expected[..16].as_bytes());
        }
    }
}

#[test]
fn real_verifier_preserves_scope_fingerprint_and_empty_identity_verdict() -> Result<()> {
    let (_home, db) = fixture()?;
    let mut connection = db.connection()?;
    for (runtime, generation, verified) in [
        ("runtime_汉字_\"\\\n", 0, true),
        ("runtime_汉字_\"\\\n", u64::MAX, true),
        ("", 10, false),
    ] {
        connection.execute(
            "UPDATE runtime_metadata SET value = ?1 WHERE key = 'runtime_id'",
            [runtime],
        )?;
        connection.execute(
            "UPDATE runtime_metadata SET value = ?1 WHERE key = 'visibility_policy_generation'",
            [generation.to_string()],
        )?;
        verify_observer_sync_foundations(&mut connection)?;
        let (actual, detail): (bool, String) = connection.query_row(
            "SELECT verified, detail FROM observer_sync_capability_verifications
             WHERE capability = ?1",
            [RUNTIME_IDENTITY_STABLE],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let detail: serde_json::Value = serde_json::from_str(&detail)?;
        let expected = legacy_scope(
            runtime,
            PUBLIC_SCOPE_PRINCIPAL,
            PUBLIC_SCOPE_ENTITLEMENT,
            generation,
        );
        assert_eq!(actual, verified);
        assert_eq!(detail["public_scope_id_fingerprint"], expected[..16]);
        assert_eq!(detail["runtime_id"], runtime);
        assert_eq!(detail["visibility_policy_generation"], generation);
        assert_no_probe(&connection)?;
    }
    Ok(())
}

#[test]
fn real_scope_chain_preserves_sql_error_rollback() -> Result<()> {
    let (_home, db) = fixture()?;
    let mut connection = db.connection()?;
    connection.execute_batch(
        "CREATE TEMP TRIGGER reject_scope_verification
         BEFORE INSERT ON observer_sync_capability_verifications
         BEGIN SELECT RAISE(ABORT, 'scope-verification-fixture'); END;",
    )?;
    let error = verify_observer_sync_foundations(&mut connection).unwrap_err();
    assert!(format!("{error:#}").contains("scope-verification-fixture"));
    assert_no_probe(&connection)?;
    Ok(())
}
