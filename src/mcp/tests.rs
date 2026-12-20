use super::*;

#[test]
fn stdin_preserves_literal_multiline_and_nested_arguments() {
    let input = br#"{"text":"quote: \"\n$VAR","nested":{"items":[1,true]}}"#;
    let arguments = read_stdin_arguments(input.as_slice()).unwrap();
    assert_eq!(arguments["text"], "quote: \"\n$VAR");
    assert_eq!(arguments["nested"], json!({ "items": [1, true] }));
    assert!(read_stdin_arguments(b"{}".as_slice()).unwrap().is_empty());
    for invalid in [b"[]".as_slice(), b"null", b"", b"{}{}"] {
        assert!(read_stdin_arguments(invalid).is_err());
    }
}
