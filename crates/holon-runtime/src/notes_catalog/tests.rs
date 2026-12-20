use super::*;

fn tempdir_in_target() -> tempfile::TempDir {
    tempfile::tempdir().expect("tempdir")
}

#[test]
fn parse_frontmatter_extracts_title_summary_and_tags() {
    let entry = parse_note_entry(
            "notes/release.md",
            "---\ntitle: Release workflow debugging\nsummary: Things to check when GitHub release assets are missing.\ntags: [release, github-actions]\n---\n\nSome body.",
        );
    assert_eq!(entry.title, "Release workflow debugging");
    assert_eq!(
        entry.summary.as_deref(),
        Some("Things to check when GitHub release assets are missing.")
    );
    assert_eq!(entry.tags, vec!["release", "github-actions"]);
}

#[test]
fn parse_frontmatter_falls_back_to_heading_and_paragraph() {
    let entry = parse_note_entry(
        "notes/agent-memory.md",
        "# Agent memory usage\n\nNotes on when to use AGENTS.md vs memory/operator.md vs notes.",
    );
    assert_eq!(entry.title, "Agent memory usage");
    assert_eq!(
        entry.summary.as_deref(),
        Some("Notes on when to use AGENTS.md vs memory/operator.md vs notes.")
    );
    assert!(entry.tags.is_empty());
}

#[test]
fn parse_frontmatter_without_fence_falls_back_to_filename() {
    let entry = parse_note_entry(
        "notes/release_checklist.md",
        "Body without any frontmatter markers at all.",
    );
    assert_eq!(entry.title, "release checklist");
    assert_eq!(
        entry.summary.as_deref(),
        Some("Body without any frontmatter markers at all.")
    );
}

#[test]
fn parse_frontmatter_handles_unterminated_fence_as_no_frontmatter() {
    let entry = parse_note_entry(
        "notes/orphan.md",
        "---\ntitle: never closed\nbody: still body",
    );
    // Unterminated fence means no frontmatter is recognized; the
    // title comes from the first heading (none here) and falls
    // back to the filename stem.
    assert_eq!(entry.title, "orphan");
}

#[test]
fn render_section_returns_none_when_no_notes_directory() {
    let dir = tempdir_in_target();
    let rendered = render_agent_home_notes_catalog_section(dir.path());
    assert!(rendered.is_none());
}

#[test]
fn render_section_projects_metadata_only_and_includes_precedence_notice() {
    let dir = tempdir_in_target();
    let notes = dir.path().join("notes");
    std::fs::create_dir_all(&notes).unwrap();
    std::fs::write(
            notes.join("release.md"),
            "---\ntitle: Release workflow\nsummary: Debugging release assets.\ntags: [release, github]\n---\n\nThis is the body that must NOT be projected into the prompt.",
        )
        .unwrap();
    let rendered = render_agent_home_notes_catalog_section(dir.path()).unwrap();
    assert!(rendered.contains("notes/release.md"));
    assert!(rendered.contains("title: Release workflow"));
    assert!(rendered.contains("summary: Debugging release assets."));
    assert!(rendered.contains("tags: release, github"));
    assert!(!rendered.contains("must NOT be projected"));
    assert!(rendered.contains("low-priority reference index"));
    assert!(rendered.contains("Precedence"));
}

#[test]
fn render_section_truncates_when_there_are_too_many_notes() {
    let dir = tempdir_in_target();
    let notes = dir.path().join("notes");
    std::fs::create_dir_all(&notes).unwrap();
    for idx in 0..(MAX_NOTES_IN_CATALOG + 5) {
        std::fs::write(
            notes.join(format!("note-{idx:02}.md")),
            format!("---\ntitle: Note {idx}\nsummary: summary {idx}\ntags: [t]\n---\n"),
        )
        .unwrap();
    }
    let rendered = render_agent_home_notes_catalog_section(dir.path()).unwrap();
    let entry_lines = rendered
        .lines()
        .filter(|line| line.starts_with("- notes/"))
        .count();
    assert_eq!(entry_lines, MAX_NOTES_IN_CATALOG);
}

#[test]
fn render_section_caps_total_characters() {
    let dir = tempdir_in_target();
    let notes = dir.path().join("notes");
    std::fs::create_dir_all(&notes).unwrap();
    for idx in 0..(MAX_NOTES_IN_CATALOG) {
        std::fs::write(
            notes.join(format!("note-{idx:02}.md")),
            format!(
                "---\ntitle: Note {idx}\nsummary: {}\ntags: [t]\n---\n",
                "x".repeat(400)
            ),
        )
        .unwrap();
    }
    let rendered = render_agent_home_notes_catalog_section(dir.path()).unwrap();
    assert!(rendered.chars().count() <= MAX_NOTES_CATALOG_CHARS);
}

#[test]
fn render_section_omitted_when_notes_directory_is_empty() {
    let dir = tempdir_in_target();
    std::fs::create_dir_all(dir.path().join("notes")).unwrap();
    let rendered = render_agent_home_notes_catalog_section(dir.path());
    assert!(rendered.is_none());
}
