use super::*;

#[test]
fn segment_rejects_traversal_and_separators() {
    assert!(validate_segment("agent_id", "default").is_ok());
    assert!(validate_segment("app_id", "hello-world_1.0").is_ok());
    assert!(validate_segment("agent_id", "").is_err());
    assert!(validate_segment("agent_id", ".").is_err());
    assert!(validate_segment("agent_id", "..").is_err());
    assert!(validate_segment("agent_id", "a/b").is_err());
    assert!(validate_segment("agent_id", "a b").is_err());
    assert!(validate_segment("agent_id", "a\\b").is_err());
}

#[test]
fn relative_path_rejects_parent_and_absolute_components() {
    assert_eq!(
        sanitized_relative("assets/app.js").unwrap(),
        PathBuf::from("assets/app.js")
    );
    assert_eq!(
        sanitized_relative("/index.html").unwrap(),
        PathBuf::from("index.html")
    );
    assert!(sanitized_relative("../secret").is_err());
    assert!(sanitized_relative("a/../../b").is_err());
    assert!(sanitized_relative("a\\..\\b").is_err());
    assert!(sanitized_relative(".env").is_err());
    assert!(sanitized_relative("assets/.git/config").is_err());
    // Interior `.` segments are normalized away by `Path::components`.
    assert_eq!(sanitized_relative("a/./b").unwrap(), PathBuf::from("a/b"));
}
