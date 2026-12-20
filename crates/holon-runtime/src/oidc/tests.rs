use super::*;

#[test]
fn native_callback_interception_cannot_redeem_or_burn_code() -> Result<()> {
    use crate::authentication::BootstrapCredentialRecord;
    let temp = tempfile::tempdir()?;
    let db = RuntimeDb::open_and_migrate(
        temp.path().join("runtime.sqlite"),
        temp.path().join("runtime.lock"),
    )?;
    let now = Utc::now();
    db.authentication().upsert_user(&AuthUserRecord {
        user_id: "native-user".into(),
        issuer: "https://issuer.example".into(),
        subject: "native-user".into(),
        display_name: None,
        email: None,
        created_at: now,
        updated_at: now,
        disabled_at: None,
    })?;
    let verifier = random_secret();
    let code = random_secret();
    db.authentication()
        .insert_bootstrap_credential(&BootstrapCredentialRecord {
            credential_digest: digest_secret(&code),
            user_id: Some("native-user".into()),
            scope: format!("native-session:{}", pkce_challenge(&verifier)),
            created_at: now,
            expires_at: now + chrono::Duration::minutes(2),
            consumed_at: None,
            revoked_at: None,
        })?;
    let config = AuthConfig::default();
    // A same-scheme attacker sees the code but not the app's verifier.
    assert!(exchange_bootstrap(&db, &config, &code, now).is_err());
    for proof in [
        None,
        Some("short"),
        Some("!"),
        Some("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"),
    ] {
        assert!(exchange_bootstrap_with_native_verifier(&db, &config, &code, proof, now).is_err());
    }
    assert!(exchange_bootstrap_with_native_verifier(
        &db,
        &config,
        &code,
        Some(&verifier),
        now + chrono::Duration::minutes(2)
    )
    .is_err());
    assert!(
        exchange_bootstrap_with_native_verifier(&db, &config, &code, Some(&verifier), now).is_ok()
    );
    assert!(
        exchange_bootstrap_with_native_verifier(&db, &config, &code, Some(&verifier), now).is_err()
    );
    Ok(())
}

#[cfg(any(holon_lib_test_shard = "c", holon_lib_test_shard = "core-a"))]
#[tokio::test]
async fn complete_login_classifies_client_caused_failures() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let db = RuntimeDb::open_and_migrate(
        temp.path().join("runtime.sqlite"),
        temp.path().join("runtime.lock"),
    )?;
    let client = OidcClient::new(AuthConfig::default())?;
    let now = Utc::now();

    // Missing callback parameters and unknown states are deterministic
    // client errors; they must not surface as server faults.
    for (state, code) in [("", "code"), ("state", "")] {
        let error = client
            .complete_login(&db, state, code, now)
            .await
            .unwrap_err();
        let invalid = error
            .downcast_ref::<InvalidOidcCallback>()
            .expect("missing callback parameters must be a client rejection");
        assert!(invalid.reason.contains("missing required parameters"));
    }
    let error = client
        .complete_login(&db, "forged-state", "forged-code", now)
        .await
        .unwrap_err();
    let invalid = error
        .downcast_ref::<InvalidOidcCallback>()
        .expect("unknown state must be a client rejection");
    assert!(invalid.reason.contains("invalid or expired"));
    Ok(())
}

#[test]
fn pkce_matches_rfc7636_s256_vector() {
    assert_eq!(
        pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
        "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
    );
}

#[test]
fn pkce_uses_base64url_without_padding() {
    let challenge = pkce_challenge("test-verifier");
    assert!(!challenge.contains('='));
    assert!(!challenge.contains('+'));
    assert!(!challenge.contains('/'));
}

#[test]
fn audience_supports_single_and_multiple_values() {
    assert!(Audience::One("client".into()).contains("client"));
    assert!(Audience::Many(vec!["other".into(), "client".into()]).contains("client"));
    assert!(!Audience::One("client".into()).requires_authorized_party());
    assert!(!Audience::Many(vec!["client".into()]).requires_authorized_party());
    assert!(Audience::Many(vec!["client".into(), "other".into()]).requires_authorized_party());
}

#[test]
fn validates_a_real_rs256_id_token_signature() {
    let token = "eyJhbGciOiJSUzI1NiIsImtpZCI6InRlc3Qta2V5IiwidHlwIjoiSldUIn0.eyJpc3MiOiJodHRwczovL2lzc3Vlci5leGFtcGxlIiwic3ViIjoidXNlci0xIiwiYXVkIjoiY2xpZW50LWlkIiwiZXhwIjo0MTAyNDQ0ODAwLCJpYXQiOjE3MDAwMDAwMDB9.DInTkMDwCEWkq8ur4VROtKtjoAoVgdA3FoFxcANuUNTYeCL_vFok_ygkAy8uXXQvhg5FucM8bNil2XHoAgSQH4xfP2vDI-S0ZkcKWv-15vYjp_oQZ9wEJiwqGp-yBiJ9UdvZeS5MLVFDt8MWxlznm8UUlAvteOyDf8Hv7YmIHkYTQoYEmTSMi2jK5zFryLn_vjeW9r2sIWjj5OTzxF-Tvx1dgv7sLOzYl90dIL3Fg7_ZuWqgsDVPrfLFx_ygH9QBKB5LjLXmUkqgasQiF52fwdDhPXDS3z9oi40yPvsTovGF1Z0DgGY9NBteHgGVn6fqOfMpC3blDRfeIArzdGxjNg";
    let key = DecodingKey::from_rsa_components(
            "tB64pcpgi1oFG8JlacqqFcXtG2YYzAQxhRJbTwOZhf101qwsyjt89NE_u2RV8jKp9jjpsKizK-FMKEEZ5EPpGHEF4Y63djA1MJ3pNp3dY9tzK3ZvfEUSApDEgVvok_zXqiRok_CntIpcCJDaPF2GOULOHrBEeEZq4h0P7uQqxrgOaCv-R_jW1ycRynYmneLhCHlOEKYzOn6wOzQZ2qRNmcl5c_wBtwtpBLFLh4WwmjvYQKamJDqEowlirjYKjzrSuTWcDJG2Lbs7F0sVZzTdIdoao2q32C3y1GlVgPQCPcCOflt3YG73KNFLIa08B77nzajZJEAdUT6xQ09W0WzCbw",
            "AQAB",
        )
        .expect("valid RSA JWK components");
    let mut validation = Validation::new(Algorithm::RS256);
    validation.set_issuer(&["https://issuer.example"]);
    validation.set_audience(&["client-id"]);

    let claims = decode::<IdTokenClaims>(token, &key, &validation)
        .expect("RSA ID Token signature should validate")
        .claims;

    assert_eq!(claims.iss, "https://issuer.example");
    assert_eq!(claims.sub, "user-1");
    assert!(claims.aud.contains("client-id"));
}
