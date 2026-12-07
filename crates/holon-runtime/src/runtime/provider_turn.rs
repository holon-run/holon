//! Runtime material acquisition for provider turn requests.

use std::path::{Path, PathBuf};

use base64::Engine as _;
use holon_context::provider_request::{self, AttachmentBytes, MarkdownImageSource};

use crate::{
    diagnostics::resource_io::{self, ResourceReadMaterial},
    prompt::EffectivePrompt,
    provider::{
        AgentProvider, ConversationMessage, ProviderImageData, ProviderNativeWebSearchRequest,
        ProviderPromptFrame, ProviderRequestMaterial, ProviderSessionId, ProviderTurnRequest,
    },
    system::ExecutionSnapshot,
    tool::ToolSpec,
};

pub(super) use holon_context::provider_request::build_continuation_request;

pub(super) fn build_provider_prompt_frame(prompt: &EffectivePrompt) -> ProviderPromptFrame {
    provider_request::build_provider_prompt_frame(&prompt.rendered)
}

struct RuntimeMarkdownImages<'a> {
    execution: &'a ExecutionSnapshot,
    material: Option<&'a ResourceReadMaterial>,
}

impl MarkdownImageSource for RuntimeMarkdownImages<'_> {
    fn resolve(&self, alt: &str, src: &str) -> anyhow::Result<Option<(PathBuf, PathBuf)>> {
        resource_io::admit_cloned_value(&(alt, src))?;
        resource_io::charge_owned_metadata(1024, 12)?;
        Ok(
            provider_request::resolve_markdown_image_src(src, self.execution).map(|path| {
                let canonical = path.canonicalize().unwrap_or_else(|_| path.clone());
                (path, canonical)
            }),
        )
    }

    fn byte_len(&self, path: &Path) -> Option<u64> {
        std::fs::metadata(path).ok().map(|metadata| metadata.len())
    }

    fn read(&self, path: &Path) -> anyhow::Result<AttachmentBytes> {
        let image = crate::tool::tools::view_image::read_visual_reference(path)?;
        Ok(AttachmentBytes {
            bytes: image.bytes,
            sha256: image.visual_reference.sha256,
            media_type: image.visual_reference.mime,
        })
    }

    fn encode(&self, bytes: Vec<u8>) -> anyhow::Result<ProviderImageData> {
        resource_io::charge_owned_metadata(
            u64::try_from(std::mem::size_of::<ConversationMessage>())?,
            1,
        )?;
        match self.material {
            Some(material) => crate::provider::encode_image(&bytes, material),
            None => Ok(base64::engine::general_purpose::STANDARD
                .encode(bytes)
                .into()),
        }
    }
}

/// Runtime entry: the explicit acquisition survives in each encoded image.
pub(crate) fn build_initial_provider_turn_request_with_material(
    provider: &dyn AgentProvider,
    effective_prompt: &EffectivePrompt,
    available_tools: Vec<ToolSpec>,
    native_web_search: Option<ProviderNativeWebSearchRequest>,
    material: &ResourceReadMaterial,
    provider_session_id: Option<ProviderSessionId>,
) -> anyhow::Result<ProviderTurnRequest> {
    anyhow::ensure!(
        material.matches_identity(
            &effective_prompt.identity.agent_id,
            effective_prompt.identity.incarnation,
        ),
        "provider image material differs from the prompt identity"
    );
    material.read(|| {
        let source = RuntimeMarkdownImages {
            execution: &effective_prompt.execution,
            material: Some(material),
        };
        let images = provider
            .resolved_image_input_support()
            .unwrap_or(true)
            .then_some(&source as &dyn MarkdownImageSource);
        let mut request = provider_request::build_provider_turn_request(
            &effective_prompt.rendered,
            available_tools,
            native_web_search,
            images,
        )?;
        request.material = ProviderRequestMaterial::from_images(&request.conversation)?;
        request.provider_session_id = provider_session_id;
        Ok(request)
    })
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
#[path = "provider_image_material_tests.rs"]
mod image_material_tests;

#[cfg(all(test, holon_lib_test_shard = "a"))]
mod tests {
    use super::*;
    use crate::{
        config::{AppConfig, ModelRouteRef},
        provider::build_provider_from_model_chain,
        system::ExecutionProfile,
        types::{
            AgentIdentityView, AgentKind, AgentOwnership, AgentProfilePreset, AgentRegistryStatus,
            AgentVisibility, LoadedAgentMemory, LoadedAgentsMd,
        },
    };
    use holon_context::{
        provider_request::MAX_INLINE_IMAGES, PromptCacheIdentity, PromptSection, PromptStability,
    };

    #[cfg(holon_lib_test_shard = "a")]
    fn build_initial_provider_turn_request(
        provider: &dyn AgentProvider,
        effective_prompt: &EffectivePrompt,
        available_tools: Vec<ToolSpec>,
        native_web_search: Option<ProviderNativeWebSearchRequest>,
    ) -> anyhow::Result<ProviderTurnRequest> {
        let source = RuntimeMarkdownImages {
            execution: &effective_prompt.execution,
            material: None,
        };
        provider_request::build_provider_turn_request(
            &effective_prompt.rendered,
            available_tools,
            native_web_search,
            provider
                .resolved_image_input_support()
                .unwrap_or(true)
                .then_some(&source),
        )
    }

    #[cfg(holon_lib_test_shard = "a")]
    #[test]
    fn initial_material_request_preserves_markdown_image_limits() {
        let workspace = tempfile::tempdir().unwrap();
        let mut prompt = image_budget_prompt(workspace.path());
        let references = write_distinct_budget_images(workspace.path(), MAX_INLINE_IMAGES + 1);
        for optional_history in [false, true] {
            prompt.context_sections = vec![image_section(
                if optional_history {
                    "recent_turns"
                } else {
                    "current_input"
                },
                &references.join("\n"),
            )];
            let ledger = crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger::new(
                crate::config::StateMemoryLimits::default(),
            )
            .unwrap();
            let scope = crate::runtime::resident_input_evidence::InputEvidenceScope {
                agent_id: prompt.identity.agent_id.clone(),
                identity_incarnation: prompt.identity.incarnation,
            };
            let material = ResourceReadMaterial::new(&ledger, &scope).unwrap();
            let result = build_initial_provider_turn_request_with_material(
                &crate::runtime::tests::support::StubProvider::new("unused"),
                &prompt,
                vec![],
                None,
                &material,
                None,
            );
            if optional_history {
                let request = result.unwrap();
                let images = request
                    .conversation
                    .iter()
                    .filter_map(|message| match message {
                        ConversationMessage::UserImage {
                            data_base64,
                            optional_history: true,
                            ..
                        } => Some(data_base64),
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                assert_eq!(images.len(), MAX_INLINE_IMAGES);
                assert!(images.iter().all(|image| image.material().is_some()));
                assert!(matches!(
                    request.conversation.last(),
                    Some(ConversationMessage::UserText(note))
                        if note.contains("omitted 1 optional historical")
                ));
            } else {
                let request = result.unwrap();
                let images = request
                    .conversation
                    .iter()
                    .filter_map(|message| match message {
                        ConversationMessage::UserImage {
                            data_base64,
                            optional_history: false,
                            ..
                        } => Some(data_base64),
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                assert_eq!(images.len(), MAX_INLINE_IMAGES);
                assert!(images.iter().all(|image| image.material().is_some()));
                assert!(matches!(
                    request.conversation.last(),
                    Some(ConversationMessage::UserText(note))
                        if note.contains("1 required markdown image(s) exceeded")
                ));
            }
            assert!(material.finish().is_ok());
        }
    }

    #[cfg(holon_lib_test_shard = "a")]
    #[test]
    fn initial_request_recomputes_markdown_image_gate_after_fallback_promotion() {
        let workspace = tempfile::tempdir().expect("workspace");
        std::fs::create_dir(workspace.path().join("outputs")).expect("outputs dir");
        std::fs::write(workspace.path().join("outputs/chart.png"), fixture_png())
            .expect("write png");

        let mut effective_prompt = fixture_prompt();
        effective_prompt.execution.workspace_id = Some("ws_test".to_string());
        effective_prompt.execution.workspace_anchor = workspace.path().to_path_buf();
        effective_prompt.execution.execution_root = workspace.path().to_path_buf();
        effective_prompt.execution.cwd = workspace.path().to_path_buf();
        effective_prompt.context_sections = vec![PromptSection {
            layout: holon_context::PromptLayout::ScopedSuffix,
            name: "current_input".to_string(),
            id: "current_input".to_string(),
            content: "Please inspect ![Chart](workspace://ws_test/outputs/chart.png).".to_string(),
            stability: PromptStability::TurnScoped,
        }];

        let config = codex_image_fallback_config();
        let chain = config.provider_chain();
        let text_only_provider =
            build_provider_from_model_chain(&config, &chain).expect("text-only provider chain");
        let text_only_request = build_initial_provider_turn_request(
            text_only_provider.as_ref(),
            &effective_prompt,
            Vec::new(),
            None,
        )
        .expect("build image-budgeted request");
        assert_eq!(text_only_request.conversation.len(), 1);
        let ConversationMessage::UserBlocks(blocks) = &text_only_request.conversation[0] else {
            panic!("expected original user blocks");
        };
        assert!(blocks[0]
            .text
            .contains("![Chart](workspace://ws_test/outputs/chart.png)"));

        let image_provider = build_provider_from_model_chain(&config, &chain[1..])
            .expect("promoted image-capable provider chain");
        let image_request = build_initial_provider_turn_request(
            image_provider.as_ref(),
            &effective_prompt,
            Vec::new(),
            None,
        )
        .expect("build image-budgeted request");
        assert!(matches!(
            image_request.conversation.as_slice(),
            [
                ConversationMessage::UserBlocks(_),
                ConversationMessage::UserImage { .. }
            ]
        ));
    }

    fn image_budget_prompt(workspace: &Path) -> EffectivePrompt {
        let mut prompt = fixture_prompt();
        prompt.execution.workspace_id = Some("ws_test".into());
        prompt.execution.workspace_anchor = workspace.to_path_buf();
        prompt.execution.execution_root = workspace.to_path_buf();
        prompt.execution.cwd = workspace.to_path_buf();
        prompt
    }

    fn image_section(id: &str, text: &str) -> PromptSection {
        PromptSection {
            layout: holon_context::PromptLayout::ScopedSuffix,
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

    pub(super) fn fixture_png() -> &'static [u8] {
        &[
            0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1f, 0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9c, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
        ]
    }

    fn codex_image_fallback_config() -> AppConfig {
        let home = tempfile::tempdir().expect("home").keep();
        std::fs::write(
            home.join("config.json"),
            r#"{
                "model":{"default":"openai-codex/test-text-only","fallbacks":["openai-codex/gpt-6-sol"]},
                "models":{"catalog":{"openai-codex/test-text-only":{"capabilities":{"image_input":false}}}}
            }"#,
        )
        .expect("write config");
        let mut config =
            AppConfig::load_with_home(Some(home)).expect("load fallback provider config");
        let provider = config
            .providers
            .get_mut(&crate::config::ProviderId::openai_codex())
            .expect("openai-codex provider");
        provider.credential = Some(
            r#"{"tokens":{"access_token":"test-token","refresh_token":"test-refresh","account_id":"test-account"}}"#
                .to_string(),
        );
        assert_eq!(
            config.provider_chain(),
            vec![
                ModelRouteRef::parse_compatible("openai-codex/test-text-only")
                    .expect("text-only route"),
                ModelRouteRef::parse_compatible("openai-codex/gpt-6-sol").expect("image route"),
            ]
        );
        config
    }

    pub(super) fn fixture_prompt() -> EffectivePrompt {
        EffectivePrompt {
            identity: AgentIdentityView {
                agent_id: "default".into(),
                name: None,
                kind: AgentKind::Default,
                visibility: AgentVisibility::Public,
                ownership: AgentOwnership::SelfOwned,
                profile_preset: AgentProfilePreset::PublicNamed,
                can_rename: false,
                status: AgentRegistryStatus::Active,
                is_default_agent: true,
                incarnation: 1,
                parent_agent_id: None,
                lineage_parent_agent_id: None,
                delegated_from_task_id: None,
            },
            agent_home: PathBuf::from("/tmp/agent-home"),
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
            loaded_agents_md: LoadedAgentsMd::default().into(),
            loaded_agent_memory: LoadedAgentMemory::default().into(),
            recent_turns_reprojection: None,
            frozen_history_policy: crate::context::ContextHistoryPreparation::default(),
            frozen_projection_budget: None,
            frozen_recent_message_limit: None,
            _resource_read_material: None,
            rendered: holon_context::effective_prompt::RenderedPrompt {
                cache_identity: PromptCacheIdentity {
                    agent_id: "default".into(),
                    prompt_cache_key: "default".into(),
                    context_fingerprint: "fingerprint-default".into(),
                    compression_epoch: 2,
                },
                system_sections: vec![],
                context_sections: vec![PromptSection {
                    layout: holon_context::PromptLayout::ScopedSuffix,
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
}
