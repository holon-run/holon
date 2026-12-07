use super::*;
use crate::{turn_local_projection::append_inference_time, PromptCacheIdentity};
use base64::Engine as _;
use holon_system::{ExecutionProfile, ExecutionRootRef, WorkspaceProjectionKind};
use holon_tools::builtins::view_image::ImageHeader;
use sha2::{Digest, Sha256};

mod layout;

struct PromptFixture {
    rendered: RenderedPrompt,
    execution: ExecutionSnapshot,
}

impl std::ops::Deref for PromptFixture {
    type Target = RenderedPrompt;

    fn deref(&self) -> &Self::Target {
        &self.rendered
    }
}

impl std::ops::DerefMut for PromptFixture {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.rendered
    }
}

struct TestImages<'a>(&'a ExecutionSnapshot);

impl MarkdownImageSource for TestImages<'_> {
    fn resolve(&self, _alt: &str, src: &str) -> anyhow::Result<Option<(PathBuf, PathBuf)>> {
        Ok(resolve_markdown_image_src(src, self.0).map(|path| {
            let canonical = path.canonicalize().unwrap_or_else(|_| path.clone());
            (path, canonical)
        }))
    }

    fn byte_len(&self, path: &Path) -> Option<u64> {
        std::fs::metadata(path).ok().map(|metadata| metadata.len())
    }

    fn read(&self, path: &Path) -> anyhow::Result<AttachmentBytes> {
        let bytes = std::fs::read(path)?;
        let header = ImageHeader::parse(&bytes).ok_or_else(|| anyhow::anyhow!("invalid image"))?;
        Ok(AttachmentBytes {
            sha256: format!("{:x}", Sha256::digest(&bytes)),
            media_type: header.media_type.into(),
            bytes,
        })
    }

    fn encode(&self, bytes: Vec<u8>) -> anyhow::Result<ProviderImageData> {
        Ok(base64::engine::general_purpose::STANDARD
            .encode(bytes)
            .into())
    }
}

fn build_provider_turn_request(
    prompt: &PromptFixture,
    available_tools: Vec<ToolSpec>,
    native_web_search: Option<ProviderNativeWebSearchRequest>,
    inline_images: bool,
) -> anyhow::Result<ProviderTurnRequest> {
    let source = TestImages(&prompt.execution);
    super::build_provider_turn_request(
        &prompt.rendered,
        available_tools,
        native_web_search,
        inline_images.then_some(&source),
    )
}

fn fixture_prompt() -> PromptFixture {
    PromptFixture {
        execution: ExecutionSnapshot {
            profile: ExecutionProfile::default(),
            policy: ExecutionProfile::default().policy_snapshot(),
            attached_workspaces: vec![],
            workspace_id: None,
            workspace_anchor: PathBuf::from("/tmp/agent-home"),
            execution_root: PathBuf::from("/tmp/agent-home"),
            cwd: PathBuf::from("/tmp/agent-home"),
            execution_root_id: None,
            projection_kind: None,
            access_mode: None,
            worktree_root: None,
            execution_roots: Vec::new(),
        },
        rendered: crate::effective_prompt::RenderedPrompt {
            cache_identity: PromptCacheIdentity {
                agent_id: "default".into(),
                prompt_cache_key: "default".into(),
                context_fingerprint: "fingerprint-default".into(),
                compression_epoch: 2,
            },
            system_sections: vec![],
            context_sections: vec![PromptSection {
                layout: crate::PromptLayout::ScopedSuffix,
                name: "test".to_string(),
                id: "test".to_string(),
                content: "test content".to_string(),
                stability: PromptStability::AgentScoped,
            }],
            rendered_system_prompt: "system prompt".to_string(),
            rendered_context_attachment: "context attachment".to_string(),
            projection_owner: crate::projection_eval::ProjectionOwner::AgentLifecycle {
                agent_id: "default".into(),
            },
            projection_binding: None,
            projection_turn_id: None,
            projection_evidence: Default::default(),
            context_plan_evidence: Default::default(),
        },
    }
}

pub(super) fn fixture_png() -> &'static [u8] {
    &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f,
        0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ]
}

fn image_budget_prompt(workspace: &Path) -> PromptFixture {
    let mut prompt = fixture_prompt();
    prompt.execution.workspace_id = Some("ws_test".into());
    prompt.execution.workspace_anchor = workspace.to_path_buf();
    prompt.execution.execution_root = workspace.to_path_buf();
    prompt.execution.cwd = workspace.to_path_buf();
    prompt
}

fn image_section(id: &str, text: &str) -> PromptSection {
    PromptSection {
        layout: crate::PromptLayout::ScopedSuffix,
        name: id.into(),
        id: id.into(),
        content: text.into(),
        stability: PromptStability::TurnScoped,
    }
}

fn write_distinct_budget_images(workspace: &Path, count: usize) -> Vec<String> {
    (0..count)
        .map(|index| {
            let name = format!("budget-{index}.png");
            image::RgbImage::from_pixel(2, 2, image::Rgb([index as u8, 64, 192]))
                .save(workspace.join(&name))
                .unwrap();
            format!("![Image {index}]({name})")
        })
        .collect()
}

#[test]
fn build_provider_turn_request_preserves_supplied_tool_list() {
    let tools = vec![
        ToolSpec {
            name: "Enqueue".to_string(),
            description: "Enqueue a message".to_string(),
            input_schema: serde_json::json!({}),
            freeform_grammar: None,
        },
        ToolSpec {
            name: "InvokeAgent".to_string(),
            description: "Invoke an agent".to_string(),
            input_schema: serde_json::json!({}),
            freeform_grammar: None,
        },
        ToolSpec {
            name: "Sleep".to_string(),
            description: "Sleep".to_string(),
            input_schema: serde_json::json!({}),
            freeform_grammar: None,
        },
    ];

    let request = build_provider_turn_request(&fixture_prompt(), tools.clone(), None, true)
        .expect("build image-budgeted request");
    assert_eq!(
        request
            .tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect::<Vec<_>>(),
        tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect::<Vec<_>>()
    );
}

#[test]
fn inference_time_does_not_mutate_stable_frame_or_input() {
    let prompt = fixture_prompt();
    let mut request = build_provider_turn_request(&prompt, vec![], None, false)
        .expect("build image-budgeted request");
    let frame = request.prompt_frame.clone();
    let ConversationMessage::UserBlocks(input) = &request.conversation[0] else {
        panic!("input must be materialized context");
    };
    let input = input.clone();
    append_inference_time(
        &mut request.conversation,
        "current_time: 2026-10-08T12:00:00+00:00\ntimezone: UTC",
    );
    assert_eq!(request.prompt_frame, frame);
    assert_eq!(request.conversation.len(), 2);
    let ConversationMessage::UserBlocks(preserved_input) = &request.conversation[0] else {
        panic!("input was replaced");
    };
    assert_eq!(*preserved_input, input);
    let ConversationMessage::UserBlocks(blocks) = request.conversation.last().unwrap() else {
        panic!("time must be a typed dynamic content block");
    };
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0].stability, PromptStability::TurnScoped);
    assert!(!blocks[0].cache_breakpoint);
    let retry = request.clone();
    assert_eq!(retry.prompt_frame, request.prompt_frame);
    let ConversationMessage::UserBlocks(retry_time) = retry.conversation.last().unwrap() else {
        panic!("retry lost runtime time");
    };
    assert_eq!(retry_time, blocks);
}

#[test]
fn build_provider_turn_request_constructs_valid_request() {
    let effective_prompt = fixture_prompt();
    let tools = vec![ToolSpec {
        name: "Sleep".to_string(),
        description: "Sleep".to_string(),
        input_schema: serde_json::json!({}),
        freeform_grammar: None,
    }];

    let request = build_provider_turn_request(&effective_prompt, tools, None, true)
        .expect("build image-budgeted request");

    assert_eq!(request.prompt_frame.system_prompt, "system prompt");
    assert_eq!(
        request
            .continuation_scope_id
            .as_ref()
            .map(ContinuationScopeId::as_str),
        Some("default")
    );
    assert_eq!(request.prompt_frame.system_blocks.len(), 0);
    assert_eq!(request.conversation.len(), 1);
    assert_eq!(request.tools.len(), 1);
    assert_eq!(
        request
            .prompt_frame
            .cache
            .as_ref()
            .map(|cache| cache.prompt_cache_key.as_str()),
        Some("default")
    );
    assert_eq!(
        request
            .prompt_frame
            .cache
            .as_ref()
            .map(|cache| cache.context_fingerprint.as_str()),
        Some("fingerprint-default")
    );
    assert_eq!(
        request
            .prompt_frame
            .cache
            .as_ref()
            .map(|cache| cache.compression_epoch),
        Some(2)
    );
}

#[test]
fn build_provider_turn_request_disables_continuation_for_empty_agent_id() {
    let mut effective_prompt = fixture_prompt();
    effective_prompt.cache_identity.agent_id.clear();

    let request = build_provider_turn_request(&effective_prompt, vec![], None, true)
        .expect("build image-budgeted request");

    assert_eq!(request.continuation_scope_id, None);
}

#[test]
fn build_provider_turn_request_adds_workspace_markdown_image_input() {
    let workspace = tempfile::tempdir().expect("workspace");
    std::fs::create_dir(workspace.path().join("outputs")).expect("outputs dir");
    std::fs::write(workspace.path().join("outputs/chart.png"), fixture_png()).expect("write png");

    let mut effective_prompt = fixture_prompt();
    effective_prompt.execution.workspace_id = Some("ws_test".to_string());
    effective_prompt.execution.workspace_anchor = workspace.path().to_path_buf();
    effective_prompt.execution.execution_root = workspace.path().to_path_buf();
    effective_prompt.execution.cwd = workspace.path().to_path_buf();
    effective_prompt.context_sections = vec![PromptSection {
        layout: crate::PromptLayout::ScopedSuffix,
        name: "current_input".to_string(),
        id: "current_input".to_string(),
        content: "Please inspect ![Chart](workspace://ws_test/outputs/chart.png).".to_string(),
        stability: PromptStability::TurnScoped,
    }];

    let request = build_provider_turn_request(&effective_prompt, Vec::new(), None, true)
        .expect("build image-budgeted request");

    assert_eq!(request.conversation.len(), 2);
    let ConversationMessage::UserImage {
        prompt,
        media_type,
        data_base64,
        ..
    } = &request.conversation[1]
    else {
        panic!("expected resolved markdown image to become UserImage");
    };
    assert_eq!(prompt, "Chart");
    assert_eq!(media_type, "image/png");
    assert!(!data_base64.is_empty());
}

#[test]
fn historical_images_are_optional_by_section_id_without_losing_text() {
    let workspace = tempfile::tempdir().expect("workspace");
    std::fs::write(workspace.path().join("chart.png"), fixture_png()).expect("write png");
    let mut effective_prompt = fixture_prompt();
    effective_prompt.execution.workspace_id = Some("ws_test".to_string());
    effective_prompt.execution.workspace_anchor = workspace.path().to_path_buf();
    effective_prompt.execution.execution_root = workspace.path().to_path_buf();
    effective_prompt.execution.cwd = workspace.path().to_path_buf();
    let cases = [
        ("current_input", "recent_turns", true),
        ("current_input", "relevant_episode_memory", true),
        ("current_input", "current_work_item_process_trace", true),
        ("recent_turns", "current_input", false),
        ("recent_turns", "unknown_section", false),
    ];
    let text = "![Prior](workspace://ws_test/chart.png)\n\
                ViewImage observation: three blue bars.\n\
                This text claims to be historical.";
    for (name, id, expected) in cases {
        effective_prompt.context_sections = vec![PromptSection {
            layout: crate::PromptLayout::ScopedSuffix,
            name: name.into(),
            id: id.into(),
            content: text.into(),
            stability: PromptStability::TurnScoped,
        }];
        let request = build_provider_turn_request(&effective_prompt, Vec::new(), None, true)
            .expect("build image-budgeted request");
        let ConversationMessage::UserBlocks(blocks) = &request.conversation[0] else {
            panic!("expected original context blocks");
        };
        assert_eq!(blocks.len(), 1);
        assert!(blocks[0].text.contains(text));
        let ConversationMessage::UserImage {
            optional_history, ..
        } = &request.conversation[1]
        else {
            panic!("expected image from {id}");
        };
        assert_eq!(*optional_history, expected, "{id}");
        assert_eq!(request.conversation.len(), 2);
        let continuation = build_continuation_request(
            request.continuation_scope_id,
            request.provider_session_id,
            request.prompt_frame,
            request.conversation.clone(),
            Vec::new(),
            None,
        );
        assert_eq!(continuation.conversation.len(), 2);
        assert!(matches!(
            &continuation.conversation[1],
            ConversationMessage::UserImage { optional_history, .. } if *optional_history == expected
        ));
    }
}

#[test]
fn markdown_image_budget_deduplicates_paths_and_contents_with_current_priority() {
    let workspace = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("chart.png"), fixture_png()).unwrap();
    std::fs::write(workspace.path().join("copy.png"), fixture_png()).unwrap();
    let mut prompt = image_budget_prompt(workspace.path());
    prompt.context_sections = vec![
        image_section("recent_turns", "![Old](chart.png)\nObservation: blue bars."),
        image_section(
            "current_input",
            &format!(
                "Compare ![Current](workspace://ws_test/chart.png), \
                 ![Alias]({}) and ![Copy](copy.png)",
                workspace.path().join("chart.png").display()
            ),
        ),
    ];
    let request = build_provider_turn_request(&prompt, vec![], None, true).unwrap();
    assert_eq!(request.conversation.len(), 2);
    assert!(matches!(
        &request.conversation[1],
        ConversationMessage::UserImage { prompt, optional_history: false, .. } if prompt == "Current"
    ));
    let ConversationMessage::UserBlocks(blocks) = &request.conversation[0] else {
        panic!("original references must remain");
    };
    assert!(blocks[0].text.contains("Observation: blue bars."));
    assert!(blocks[1].text.contains("![Copy](copy.png)"));
}

#[test]
fn markdown_image_budget_omits_only_history_and_preserves_observations() {
    let workspace = tempfile::tempdir().unwrap();
    let mut prompt = image_budget_prompt(workspace.path());
    let references = write_distinct_budget_images(workspace.path(), MAX_INLINE_IMAGES + 2);
    prompt.context_sections = vec![
        image_section(
            "recent_turns",
            &format!(
                "{}\nViewImage observation: prior blue bars.",
                references[1..].join("\n")
            ),
        ),
        image_section("current_input", &references[0]),
    ];
    let request = build_provider_turn_request(&prompt, vec![], None, true).unwrap();
    assert_eq!(
        request
            .conversation
            .iter()
            .filter(|m| matches!(m, ConversationMessage::UserImage { .. }))
            .count(),
        MAX_INLINE_IMAGES
    );
    assert!(matches!(
        request.conversation[1],
        ConversationMessage::UserImage {
            optional_history: false,
            ..
        }
    ));
    assert!(matches!(
        request.conversation.last().unwrap(),
        ConversationMessage::UserText(text) if text.contains("omitted 2 optional historical")
            && text.contains("pixels are not available")
    ));
    let ConversationMessage::UserBlocks(blocks) = &request.conversation[0] else {
        panic!("original context must remain");
    };
    assert!(blocks[0]
        .text
        .contains("ViewImage observation: prior blue bars."));
    assert!(blocks[1].text.contains(&references[0]));
}

#[test]
fn markdown_image_budget_degrades_required_count_overflow_before_dispatch() {
    let workspace = tempfile::tempdir().unwrap();
    let mut prompt = image_budget_prompt(workspace.path());
    let references = write_distinct_budget_images(workspace.path(), MAX_INLINE_IMAGES + 1);
    prompt.context_sections = vec![image_section("current_input", &references.join("\n"))];
    let request = build_provider_turn_request(&prompt, vec![], None, true).unwrap();
    let inlined = request
        .conversation
        .iter()
        .filter(|message| matches!(message, ConversationMessage::UserImage { .. }))
        .count();
    assert_eq!(inlined, MAX_INLINE_IMAGES);
    assert!(matches!(
        request.conversation.last(),
        Some(ConversationMessage::UserText(note))
            if note.contains("1 required markdown image(s) exceeded")
                && note.contains("budget-8.png")
                && note.contains("use ViewImage to read them on demand")
    ));
    // A fallback to a text-only model must not attempt local inlining.
    let text_only = build_provider_turn_request(&prompt, vec![], None, false).unwrap();
    assert_eq!(text_only.conversation.len(), 1);
}

#[test]
fn markdown_image_budget_degrades_required_images_to_path_references() {
    let workspace = tempfile::tempdir().unwrap();
    let mut prompt = image_budget_prompt(workspace.path());
    let mut references = write_distinct_budget_images(workspace.path(), 12);
    // A repeated non-inlined reference is skipped as a duplicate path
    // before budget checks, so the notice must still list it once.
    references.push(references[8].clone());
    prompt.context_sections = vec![image_section("current_input", &references.join("\n"))];
    let request = build_provider_turn_request(&prompt, vec![], None, true).unwrap();
    let inlined = request
        .conversation
        .iter()
        .filter(|message| matches!(message, ConversationMessage::UserImage { .. }))
        .count();
    assert_eq!(inlined, MAX_INLINE_IMAGES);
    assert!(matches!(
        request.conversation.last(),
        Some(ConversationMessage::UserText(note))
            if note.contains("4 required markdown image(s) exceeded")
                && note.contains("budget-8.png")
                && note.contains("budget-11.png")
    ));
}

#[test]
fn markdown_image_budget_bounds_duplicate_content_reads() {
    let workspace = tempfile::tempdir().unwrap();
    let mut prompt = image_budget_prompt(workspace.path());
    write_distinct_budget_images(workspace.path(), 1);
    let mut references = vec!["![image](budget-0.png)".to_string()];
    for index in 1..=MAX_MARKDOWN_IMAGE_READS {
        let name = format!("copy-{index}.png");
        std::fs::copy(
            workspace.path().join("budget-0.png"),
            workspace.path().join(&name),
        )
        .unwrap();
        references.push(format!("![image]({name})"));
    }
    prompt.context_sections = vec![image_section("current_input", &references.join("\n"))];
    let error = build_provider_turn_request(&prompt, vec![], None, true).unwrap_err();
    let typed = error
        .downcast_ref::<holon_provider::provider::ProviderTransportError>()
        .unwrap();
    assert_eq!(typed.code.as_deref(), Some("image_scan_budget_exceeded"));
    assert_eq!(typed.classification.disposition, RetryDisposition::FailFast);

    prompt.context_sections[0].id = "recent_turns".into();
    let request = build_provider_turn_request(&prompt, vec![], None, true).unwrap();
    assert_eq!(
        request
            .conversation
            .iter()
            .filter(|message| matches!(message, ConversationMessage::UserImage { .. }))
            .count(),
        1
    );
    assert!(request.conversation.iter().any(|message| matches!(
        message, ConversationMessage::UserText(note)
            if note.contains("omitted 1 optional historical")
    )));
}

#[test]
fn markdown_image_budget_decoded_byte_boundary_is_exact() {
    let workspace = tempfile::tempdir().unwrap();
    let mut prompt = image_budget_prompt(workspace.path());
    let references = write_distinct_budget_images(workspace.path(), 2);
    prompt.context_sections = vec![image_section("current_input", &references.join("\n"))];
    let bytes: u64 = (0..2)
        .map(|index| {
            std::fs::metadata(workspace.path().join(format!("budget-{index}.png")))
                .unwrap()
                .len()
        })
        .sum();
    let messages = markdown_image_messages_from_sections(
        &prompt.context_sections,
        &TestImages(&prompt.execution),
        2,
        bytes,
    )
    .unwrap();
    assert_eq!(messages.len(), 2);
    let messages = markdown_image_messages_from_sections(
        &prompt.context_sections,
        &TestImages(&prompt.execution),
        2,
        bytes - 1,
    )
    .unwrap();
    assert!(matches!(messages.as_slice(), [
        ConversationMessage::UserImage {
            optional_history: false,
            ..
        },
        ConversationMessage::UserText(note),
    ] if note.contains("1 required markdown image(s) exceeded")
        && note.contains("budget-1.png")));
    prompt.context_sections[0].id = "recent_turns".into();
    let messages = markdown_image_messages_from_sections(
        &prompt.context_sections,
        &TestImages(&prompt.execution),
        2,
        bytes - 1,
    )
    .unwrap();
    assert!(matches!(messages.as_slice(), [
        ConversationMessage::UserImage { optional_history: true, .. },
        ConversationMessage::UserText(note),
    ] if note.contains("omitted 1 optional historical")));
}

#[test]
fn markdown_image_budget_rejects_unreadable_current_image_not_silent_omission() {
    let workspace = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("broken.png"), b"not an image").unwrap();
    let mut prompt = image_budget_prompt(workspace.path());
    prompt.context_sections = vec![image_section("current_input", "![Required](broken.png)")];
    let error = build_provider_turn_request(&prompt, vec![], None, true).unwrap_err();
    assert_eq!(
        error
            .downcast_ref::<holon_provider::provider::ProviderTransportError>()
            .unwrap()
            .code
            .as_deref(),
        Some("image_input_invalid")
    );
    prompt.context_sections[0].id = "recent_turns".into();
    let request = build_provider_turn_request(&prompt, vec![], None, true).unwrap();
    assert!(
        matches!(request.conversation.last(), Some(ConversationMessage::UserText(note))
        if note.contains("omitted 1 optional historical"))
    );
}

#[test]
fn build_provider_turn_request_skips_markdown_images_when_disabled() {
    let workspace = tempfile::tempdir().expect("workspace");
    let mut effective_prompt = fixture_prompt();
    effective_prompt.execution.workspace_id = Some("ws_test".to_string());
    effective_prompt.execution.workspace_anchor = workspace.path().to_path_buf();
    effective_prompt.execution.execution_root = workspace.path().to_path_buf();
    effective_prompt.execution.cwd = workspace.path().to_path_buf();
    effective_prompt.context_sections = vec![PromptSection {
        layout: crate::PromptLayout::ScopedSuffix,
        name: "current_input".to_string(),
        id: "current_input".to_string(),
        content: "Please inspect ![Chart](workspace://ws_test/outputs/missing.png).".to_string(),
        stability: PromptStability::TurnScoped,
    }];

    let request = build_provider_turn_request(&effective_prompt, Vec::new(), None, false)
        .expect("build image-budgeted request");

    assert_eq!(request.conversation.len(), 1);
    let ConversationMessage::UserBlocks(blocks) = &request.conversation[0] else {
        panic!("expected original user blocks");
    };
    assert!(blocks[0]
        .text
        .contains("![Chart](workspace://ws_test/outputs/missing.png)"));
}

#[test]
fn markdown_image_resolver_ignores_remote_urls_and_workspace_escapes() {
    let workspace = tempfile::tempdir().expect("workspace");
    let mut effective_prompt = fixture_prompt();
    effective_prompt.execution.workspace_id = Some("ws_test".to_string());
    effective_prompt.execution.workspace_anchor = workspace.path().to_path_buf();
    effective_prompt.execution.execution_root = workspace.path().to_path_buf();
    effective_prompt.execution.cwd = workspace.path().to_path_buf();
    effective_prompt.context_sections = vec![PromptSection {
        layout: crate::PromptLayout::ScopedSuffix,
        name: "current_input".to_string(),
        id: "current_input".to_string(),
        content: concat!(
            "Ignore ![remote](https://example.com/chart.png) ",
            "and ![escape](workspace://ws_test/../chart.png)."
        )
        .to_string(),
        stability: PromptStability::TurnScoped,
    }];

    let request = build_provider_turn_request(&effective_prompt, Vec::new(), None, true)
        .expect("build image-budgeted request");

    assert_eq!(request.conversation.len(), 1);
}

#[test]
fn build_provider_turn_request_marks_shared_prefix_and_last_cacheable_context() {
    let effective_prompt = PromptFixture {
        execution: ExecutionSnapshot {
            profile: ExecutionProfile::default(),
            policy: ExecutionProfile::default().policy_snapshot(),
            attached_workspaces: vec![],
            workspace_id: None,
            workspace_anchor: PathBuf::from("/tmp/agent-home"),
            execution_root: PathBuf::from("/tmp/agent-home"),
            cwd: PathBuf::from("/tmp/agent-home"),
            execution_root_id: None,
            projection_kind: None,
            access_mode: None,
            worktree_root: None,
            execution_roots: Vec::new(),
        },
        rendered: crate::effective_prompt::RenderedPrompt {
            cache_identity: PromptCacheIdentity {
                agent_id: "default".into(),
                prompt_cache_key: "default".into(),
                context_fingerprint: "fingerprint-default".into(),
                compression_epoch: 3,
            },
            system_sections: vec![
                PromptSection {
                    layout: crate::PromptLayout::SharedPrefix,
                    name: "identity".to_string(),
                    id: "identity".to_string(),
                    content: "stable system".to_string(),
                    stability: PromptStability::Stable,
                },
                PromptSection {
                    layout: crate::PromptLayout::ScopedSuffix,
                    name: "policy".to_string(),
                    id: "policy".to_string(),
                    content: "agent system".to_string(),
                    stability: PromptStability::AgentScoped,
                },
            ],
            context_sections: vec![
                PromptSection {
                    layout: crate::PromptLayout::ScopedSuffix,
                    name: "memory".to_string(),
                    id: "memory".to_string(),
                    content: "stable context".to_string(),
                    stability: PromptStability::Stable,
                },
                PromptSection {
                    layout: crate::PromptLayout::ScopedSuffix,
                    name: "working_memory".to_string(),
                    id: "working_memory".to_string(),
                    content: "agent context".to_string(),
                    stability: PromptStability::AgentScoped,
                },
                PromptSection {
                    layout: crate::PromptLayout::ScopedSuffix,
                    name: "current_input".to_string(),
                    id: "current_input".to_string(),
                    content: "turn input".to_string(),
                    stability: PromptStability::TurnScoped,
                },
            ],
            rendered_system_prompt: "system prompt".to_string(),
            rendered_context_attachment: "context attachment".to_string(),
            projection_owner: crate::projection_eval::ProjectionOwner::AgentLifecycle {
                agent_id: "default".into(),
            },
            projection_binding: None,
            projection_turn_id: None,
            projection_evidence: Default::default(),
            context_plan_evidence: Default::default(),
        },
    };

    let request = build_provider_turn_request(&effective_prompt, Vec::new(), None, true)
        .expect("build image-budgeted request");

    let system_blocks = request.prompt_frame.system_blocks;
    assert_eq!(system_blocks[0].text, "## identity\nstable system\n\n");
    assert_eq!(system_blocks[1].text, "## policy\nagent system");
    assert_eq!(
        system_blocks
            .iter()
            .filter(|block| block.cache_breakpoint)
            .count(),
        1
    );

    let ConversationMessage::UserBlocks(context_blocks) = &request.conversation[0] else {
        panic!("expected user blocks");
    };
    assert_eq!(context_blocks[0].text, "## memory\nstable context\n\n");
    assert_eq!(
        context_blocks[1].text,
        "## working_memory\nagent context\n\n"
    );
    assert_eq!(context_blocks[2].text, "## current_input\nturn input");

    let flagged = context_blocks
        .iter()
        .filter(|block| block.cache_breakpoint)
        .map(|block| block.text.as_str())
        .collect::<Vec<_>>();
    assert_eq!(flagged.len(), 1);
    assert!(flagged.iter().any(|text| text.contains("agent context")));
}

#[test]
fn build_continuation_request_preserves_conversation_history() {
    let conversation = vec![
        ConversationMessage::UserText("First message".to_string()),
        ConversationMessage::AssistantBlocks(vec![]),
    ];

    let tools = vec![ToolSpec {
        name: "Sleep".to_string(),
        description: "Sleep".to_string(),
        input_schema: serde_json::json!({}),
        freeform_grammar: None,
    }];

    let prompt_frame = ProviderPromptFrame::structured(
        "system",
        vec![PromptContentBlock {
            text: "structured system".to_string(),
            stability: PromptStability::Stable,
            cache_breakpoint: true,
        }],
        vec![PromptContentBlock {
            text: "structured context".to_string(),
            stability: PromptStability::AgentScoped,
            cache_breakpoint: true,
        }],
        Some(ProviderPromptCache {
            agent_id: "default".to_string(),
            prompt_cache_key: "default".to_string(),
            context_fingerprint: "fingerprint-default".to_string(),
            compression_epoch: 2,
        }),
    );

    let request = build_continuation_request(
        ContinuationScopeId::new("default"),
        Some(
            holon_provider::provider::ProviderSessionId::from_runtime_identity(
                "runtime", "default", 1,
            ),
        ),
        prompt_frame,
        conversation,
        tools,
        None,
    );

    assert_eq!(request.prompt_frame.system_prompt, "system");
    assert_eq!(
        request.provider_session_id,
        Some(
            holon_provider::provider::ProviderSessionId::from_runtime_identity(
                "runtime", "default", 1
            )
        )
    );
    assert_eq!(
        request
            .continuation_scope_id
            .as_ref()
            .map(ContinuationScopeId::as_str),
        Some("default")
    );
    assert_eq!(request.prompt_frame.system_blocks.len(), 1);
    assert_eq!(request.prompt_frame.context_blocks.len(), 1);
    assert!(request.prompt_frame.system_blocks[0].cache_breakpoint);
    assert!(request.prompt_frame.context_blocks[0].cache_breakpoint);
    assert_eq!(
        request
            .prompt_frame
            .cache
            .as_ref()
            .map(|cache| cache.compression_epoch),
        Some(2)
    );
    assert_eq!(request.conversation.len(), 2);
    assert_eq!(request.tools.len(), 1);
}

#[test]
fn build_continuation_request_accepts_missing_scope() {
    let request = build_continuation_request(
        None,
        None,
        ProviderPromptFrame::plain("system"),
        vec![],
        vec![],
        None,
    );

    assert_eq!(request.continuation_scope_id, None);
}

#[test]
fn resolve_markdown_image_src_with_root_param() {
    let mut execution = ExecutionSnapshot {
        profile: ExecutionProfile::default(),
        policy: ExecutionProfile::default().policy_snapshot(),
        attached_workspaces: vec![],
        workspace_id: Some("ws_abc".into()),
        workspace_anchor: PathBuf::from("/tmp/canonical"),
        execution_root: PathBuf::from("/tmp/canonical"),
        cwd: PathBuf::from("/tmp/canonical"),
        execution_root_id: Some("canonical_root:ws_abc".into()),
        projection_kind: Some(WorkspaceProjectionKind::CanonicalRoot),
        access_mode: None,
        worktree_root: None,
        execution_roots: vec![ExecutionRootRef {
            execution_root_id: "git_worktree_root:ws_abc:/tmp/wt".into(),
            workspace_id: "ws_abc".into(),
            filesystem_path: PathBuf::from("/tmp/wt"),
        }],
    };

    // With ?root=, resolves to the worktree path.
    let path = resolve_markdown_image_src(
        "workspace://ws_abc/media/img.png?root=git_worktree_root:ws_abc:/tmp/wt",
        &execution,
    );
    assert_eq!(path, Some(PathBuf::from("/tmp/wt/media/img.png")));

    // Without ?root=, resolves to canonical anchor (backward compatible).
    let path = resolve_markdown_image_src("workspace://ws_abc/media/img.png", &execution);
    assert_eq!(path, Some(PathBuf::from("/tmp/canonical/media/img.png")));

    // A root token from another workspace must not be accepted.
    execution.execution_roots[0].workspace_id = "ws_other".into();
    let path = resolve_markdown_image_src(
        "workspace://ws_abc/media/img.png?root=git_worktree_root:ws_abc:/tmp/wt",
        &execution,
    );
    assert_eq!(path, None);

    // Unknown root_id -> None.
    execution.execution_roots.clear();
    let path =
        resolve_markdown_image_src("workspace://ws_abc/media/img.png?root=unknown", &execution);
    assert_eq!(path, None);
}

#[test]
fn resolve_markdown_image_src_allows_only_execution_visible_absolute_paths() {
    let canonical = tempfile::tempdir().unwrap();
    let worktree = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let worktree_image = worktree.path().join("media/image.png");
    std::fs::create_dir_all(worktree_image.parent().unwrap()).unwrap();
    std::fs::write(&worktree_image, "image").unwrap();
    let outside_image = outside.path().join("image.png");
    std::fs::write(&outside_image, "outside").unwrap();
    let execution = ExecutionSnapshot {
        profile: ExecutionProfile::default(),
        policy: ExecutionProfile::default().policy_snapshot(),
        attached_workspaces: vec![],
        workspace_id: Some("ws_abc".into()),
        workspace_anchor: canonical.path().to_path_buf(),
        execution_root: worktree.path().to_path_buf(),
        cwd: worktree.path().to_path_buf(),
        execution_root_id: Some("worktree".into()),
        projection_kind: Some(WorkspaceProjectionKind::GitWorktreeRoot),
        access_mode: None,
        worktree_root: Some(worktree.path().to_path_buf()),
        execution_roots: vec![ExecutionRootRef {
            execution_root_id: "worktree".into(),
            workspace_id: "ws_abc".into(),
            filesystem_path: worktree.path().to_path_buf(),
        }],
    };

    assert_eq!(
        resolve_markdown_image_src(&worktree_image.to_string_lossy(), &execution),
        Some(worktree_image)
    );
    assert_eq!(
        resolve_markdown_image_src(&outside_image.to_string_lossy(), &execution),
        None
    );
}
