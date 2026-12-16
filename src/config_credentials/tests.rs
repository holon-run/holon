use super::*;

#[test]
fn package_values_use_only_the_installed_mapping_and_require_confirmation() -> Result<()> {
    let lock = serde_json::from_value(json!({
        "schema":1,"id":"example","version":"1.0.0","source":"official",
        "origin":"https://catalog.example.test","name":"Example","summary":"Example",
        "protocol":"openapi3","base_url":"https://api.example.test/v1",
        "auth_type":"headers","auth":{"type":"headers",
            "fields":[{"name":"clientId","sensitive":true},{"name":"clientSecret","sensitive":true}],
            "headers":[{"name":"X-Client-Id","template":"{{clientId}}"},
                {"name":"X-Client-Secret","template":"{{clientSecret}}"}]},
        "files":[],"capabilities":[],"installed_at":"2026-01-01T00:00:00Z"
    }))?;
    let build = |payload: Value| {
        build_package_profile(
            CredentialKind::ApiKey,
            read_profile_json(payload.to_string().as_bytes())?,
            &lock,
        )
    };
    let values = json!({"fields":{"clientId":"fixture-id","clientSecret":"fixture-private"}});
    let entry = build(values.clone())?;
    let binding = entry.http_binding.as_ref().unwrap();
    let mut output = vec![];
    assert!(prompt_binding("test", binding, &b"no\n"[..], &mut output).is_err());
    prompt_binding("test", binding, &b"yes\n"[..], &mut output)?;
    let output = String::from_utf8(output)?;
    for expected in [
        "https://api.example.test/v1",
        "X-Client-Id",
        "X-Client-Secret",
    ] {
        assert!(output.contains(expected));
    }
    assert!(!output.contains("fixture-"));
    let mut override_mapping = values;
    override_mapping["http_binding"] = serde_json::to_value(binding)?;
    for invalid in [
        override_mapping,
        json!({"fields":{"clientId":"fixture-private"}}),
    ] {
        let error = build(invalid).err().unwrap();
        assert!(!format!("{error:#}").contains("fixture-"));
    }
    Ok(())
}

#[test]
fn http_confirmation_uses_only_validated_metadata() -> Result<()> {
    let payload = json!({
        "fields":{"appKey":"fixture-private"},
        "http_binding":{"target":"https://api.example.test/v1","auth":{
            "type":"headers","fields":[{"name":"appKey","sensitive":true}],
            "headers":[{"name":"X-App-Key","template":"{{appKey}}"}]
        }}
    })
    .to_string();
    let entry = build_profile(
        CredentialKind::ApiKey,
        read_profile_json(payload.as_bytes())?,
    )?;
    assert_eq!(entry.headers["x-app-key"], "{{appKey}}");
    let binding = entry.http_binding.unwrap();
    for answer in ["no", "yes"] {
        let mut output = vec![];
        let result = prompt_binding("fixture", &binding, answer.as_bytes(), &mut output);
        assert_eq!(result.is_ok(), answer == "yes");
        let prompt = String::from_utf8(output)?;
        assert!(prompt.contains("https://api.example.test/v1"));
        assert!(prompt.contains("X-App-Key: {{appKey}}"));
        assert!(!prompt.contains("fixture-private"));
    }
    let changed = payload.replace("{{appKey}}", "{{refresh_token}}");
    assert!(build_profile(
        CredentialKind::ApiKey,
        read_profile_json(changed.as_bytes())?
    )
    .is_err());
    Ok(())
}
