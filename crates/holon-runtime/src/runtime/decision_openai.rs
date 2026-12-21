#[cfg(test)]
use super::scheduler::SemanticCandidateSelectionHook;
use super::scheduler::{
    AsyncSemanticCandidateSelectionHook, AutonomousContinuationCandidate,
    AutonomousContinuationProposal, AutonomousContinuationSelectionContext,
    SemanticCandidateSelectionHookError, SemanticCandidateSelectionHookErrorKind,
    SemanticCandidateSelectionHookResult,
};
use async_trait::async_trait;
use decision_clef::{ClefConfig, ClefProvider};
use decision_core::{
    DecisionContext, DecisionError, DecisionOutcome, DecisionProvider, DecisionRequest,
    DecisionResponse,
};
use decision_jev::{JevConfig, JevProvider};
#[cfg(feature = "local-onnx")]
use decision_local_onnx::{LocalOnnxConfig, LocalOnnxProvider};
use decision_openai::{OpenAiConfig, OpenAiProvider};
use decision_openai_decisions::{OpenAiDecisionsConfig, OpenAiDecisionsProvider};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::sync::Semaphore;

#[cfg(feature = "local-onnx")]
use super::decision_models::{managed_local_onnx_dir, preset_manifest, DEFAULT_LOCAL_ONNX_PRESET};

const SCHEMA: &str = "holon.scheduler.semantic_candidate_selection";
const SCHEMA_VERSION: &str = "1";
const DEFAULT_DECISION_TIMEOUT: Duration = Duration::from_millis(1500);
const DEFAULT_DECISION_CONCURRENCY: usize = 4;
const DEFAULT_DECISION_QUEUE_CAPACITY: usize = 32;

pub(crate) struct OpenAiSemanticCandidateSelectionHook {
    executor: DecisionExecutor,
}

pub(crate) struct AdvisoryDecisionExecutor {
    executor: DecisionExecutor,
    provider: String,
    model: String,
}

pub(crate) struct ResolvedDecisionRoute {
    provider: DecisionProviderKind,
    timeout: Duration,
    concurrency: usize,
    queue_capacity: usize,
}

enum DecisionProviderKind {
    OpenAi(OpenAiConfig),
    OpenAiDecisions(OpenAiDecisionsConfig),
    CloudflareClef(ClefConfig),
    Jev(JevConfig),
    #[cfg(feature = "local-onnx")]
    LocalOnnx(LocalOnnxConfig),
}

type DecisionProviderObject =
    dyn DecisionProvider<Value, Value, Output = Value> + Send + Sync + 'static;

fn build_provider(
    provider: DecisionProviderKind,
) -> Result<Box<DecisionProviderObject>, DecisionError> {
    match provider {
        DecisionProviderKind::OpenAi(config) => Ok(Box::new(OpenAiProvider::new(config)?)),
        DecisionProviderKind::OpenAiDecisions(config) => {
            Ok(Box::new(OpenAiDecisionsProvider::new(config)?))
        }
        DecisionProviderKind::CloudflareClef(config) => Ok(Box::new(ClefProvider::new(config)?)),
        DecisionProviderKind::Jev(config) => Ok(Box::new(JevProvider::new(config)?)),
        #[cfg(feature = "local-onnx")]
        DecisionProviderKind::LocalOnnx(config) => LocalOnnxProvider::new(config)
            .map(|provider| Box::new(provider) as Box<DecisionProviderObject>)
            .map_err(|error| DecisionError::Provider(error.to_string())),
    }
}

/// Resolve Decision from the shared model/provider catalog.
///
/// The Decision section only stores a `provider@endpoint/model` reference.
/// Endpoint, transport, and credentials come from the existing provider
/// configuration and are never duplicated here.
pub(crate) fn resolve_shared_decision_route(
    configured: &crate::config::DecisionConfigFile,
    app_config: &crate::config::AppConfig,
) -> anyhow::Result<Option<ResolvedDecisionRoute>> {
    if !configured.enabled.unwrap_or(false) {
        return Ok(None);
    }
    let timeout = Duration::from_millis(
        configured
            .timeout_ms
            .unwrap_or(DEFAULT_DECISION_TIMEOUT.as_millis() as u64)
            .max(1),
    );
    let concurrency = configured
        .concurrency
        .unwrap_or(DEFAULT_DECISION_CONCURRENCY)
        .max(1);
    let queue_capacity = configured
        .queue_capacity
        .unwrap_or(DEFAULT_DECISION_QUEUE_CAPACITY);
    if configured
        .local_onnx
        .as_ref()
        .and_then(|local| local.enabled)
        .unwrap_or(false)
    {
        anyhow::ensure!(
            configured.model.as_deref().unwrap_or("").trim().is_empty(),
            "decision.model and decision.local_onnx.enabled cannot be used together"
        );
        #[cfg(not(feature = "local-onnx"))]
        anyhow::bail!(
            "local-onnx provider is unavailable in this build; enable the local-onnx feature"
        );
        #[cfg(feature = "local-onnx")]
        {
            let local = configured
                .local_onnx
                .as_ref()
                .expect("enabled local config");
            let preset = local
                .preset
                .as_deref()
                .unwrap_or(DEFAULT_LOCAL_ONNX_PRESET)
                .trim();
            anyhow::ensure!(
                !preset.is_empty(),
                "decision.local_onnx.preset must not be empty"
            );
            let model_dir = local
                .model_dir
                .as_deref()
                .filter(|value| !value.trim().is_empty())
                .map(std::path::PathBuf::from)
                .map_or_else(|| managed_local_onnx_dir(&app_config.home_dir, preset), Ok)?;
            return Ok(Some(ResolvedDecisionRoute {
                provider: DecisionProviderKind::LocalOnnx(LocalOnnxConfig {
                    model_dir,
                    variant: local.variant.clone().unwrap_or_else(|| "q4f16".into()),
                    num_threads: local.num_threads.unwrap_or(1),
                    checksum: local.checksum.clone().or_else(|| {
                        preset_manifest(preset).ok().and_then(|manifest| {
                            manifest
                                .files
                                .iter()
                                .find(|file| file.name == "model")
                                .map(|file| file.sha256.to_owned())
                        })
                    }),
                }),
                timeout,
                concurrency,
                queue_capacity,
            }));
        }
    }
    let model = configured
        .model
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("decision.enabled requires decision.model"))?;
    let route_ref = crate::config::ModelRouteRef::parse_compatible(model)?;
    let catalog = crate::config::RuntimeModelCatalog::from_config(app_config);
    let context_config = crate::context::ContextConfig::default();
    let route = catalog
        .resolve_explicit_model_route(
            &context_config,
            &route_ref,
            crate::config::ModelRouteCapability::Decision,
        )
        .ok_or_else(|| {
            anyhow::anyhow!(
                "decision.model does not resolve to a configured decision-capable model"
            )
        })?;
    let provider_config = route.provider_config();
    let endpoint = provider_config.base_url.clone();
    let model = route.route_ref.model.clone();
    let credential = provider_config.credential.clone();
    let provider = match route.policy.decision_protocol {
        Some(crate::model_catalog::DecisionProtocol::OpenAiDecisions) => {
            anyhow::ensure!(
                matches!(
                    provider_config.transport,
                    crate::config::ProviderTransportKind::OpenAiResponses
                ),
                "OpenAI Decisions requires the OpenAI Responses provider transport"
            );
            let mut provider = OpenAiDecisionsConfig::new(endpoint, model).with_timeout(timeout);
            if let Some(credential) = credential {
                provider = provider.with_api_key(credential);
            }
            DecisionProviderKind::OpenAiDecisions(provider)
        }
        Some(crate::model_catalog::DecisionProtocol::CloudflareClef) => {
            let mut provider = ClefConfig::new(endpoint, model).with_timeout(timeout);
            if let Some(credential) = credential {
                provider = provider.with_api_key(credential);
            }
            DecisionProviderKind::CloudflareClef(provider)
        }
        Some(crate::model_catalog::DecisionProtocol::Jev) => {
            let mut provider = JevConfig::new(endpoint)
                .with_model(model)
                .with_timeout(timeout);
            if let Some(credential) = credential {
                provider = provider.with_api_key(credential);
            }
            DecisionProviderKind::Jev(provider)
        }
        Some(crate::model_catalog::DecisionProtocol::OpenAiCompatible) | None => {
            anyhow::ensure!(
                matches!(
                    provider_config.transport,
                    crate::config::ProviderTransportKind::OpenAiResponses
                        | crate::config::ProviderTransportKind::OpenAiCodexResponses
                        | crate::config::ProviderTransportKind::OpenAiChatCompletions
                ),
                "decision model requires an OpenAI-compatible transport or explicit Jev protocol"
            );
            let mut provider = OpenAiConfig::new(endpoint, model).with_timeout(timeout);
            if let Some(credential) = credential {
                provider = provider.with_api_key(credential);
            }
            DecisionProviderKind::OpenAi(provider)
        }
    };
    Ok(Some(ResolvedDecisionRoute {
        provider,
        timeout,
        concurrency,
        queue_capacity,
    }))
}

pub fn validate_shared_decision_config(
    configured: &crate::config::DecisionConfigFile,
    app_config: &crate::config::AppConfig,
) -> anyhow::Result<()> {
    if let Some(route) = resolve_shared_decision_route(configured, app_config)? {
        build_provider(route.provider)?;
    }
    Ok(())
}

impl OpenAiSemanticCandidateSelectionHook {
    #[cfg(test)]
    pub(crate) fn new(config: OpenAiConfig) -> Result<Self, DecisionError> {
        Ok(Self {
            executor: DecisionExecutor::new(
                build_provider(DecisionProviderKind::OpenAi(config))?,
                DEFAULT_DECISION_TIMEOUT,
                DEFAULT_DECISION_CONCURRENCY,
                DEFAULT_DECISION_QUEUE_CAPACITY,
            ),
        })
    }

    pub(crate) fn from_app_config(
        config: &crate::config::AppConfig,
    ) -> anyhow::Result<Option<Self>> {
        let Some(route) = resolve_shared_decision_route(&config.stored_config.decision, config)?
        else {
            return Ok(None);
        };
        Ok(Some(Self {
            executor: DecisionExecutor::new(
                build_provider(route.provider)?,
                route.timeout,
                route.concurrency,
                route.queue_capacity,
            ),
        }))
    }
}

impl AdvisoryDecisionExecutor {
    pub(crate) fn from_app_config(
        config: &crate::config::AppConfig,
    ) -> anyhow::Result<Option<Self>> {
        let Some(route) = resolve_shared_decision_route(&config.stored_config.decision, config)?
        else {
            return Ok(None);
        };
        let route_ref = config
            .stored_config
            .decision
            .model
            .as_deref()
            .and_then(|model| crate::config::ModelRouteRef::parse_compatible(model).ok());
        let provider = route_ref
            .as_ref()
            .map(|route| route.provider.as_str().to_owned())
            .unwrap_or_else(|| "unknown".into());
        let model = route_ref.map(|route| route.model).unwrap_or_default();
        Ok(Some(Self {
            executor: DecisionExecutor::new(
                build_provider(route.provider)?,
                route.timeout,
                route.concurrency,
                route.queue_capacity,
            ),
            provider,
            model,
        }))
    }

    pub(crate) async fn decide(
        &self,
        request: DecisionRequest<Value, Value>,
    ) -> Result<DecisionResponse<Value>, DecisionError> {
        self.executor.decide(request).await
    }

    pub(crate) fn provider(&self) -> &str {
        &self.provider
    }

    pub(crate) fn model(&self) -> &str {
        &self.model
    }
}

impl OpenAiSemanticCandidateSelectionHook {
    fn request(
        &self,
        context: &AutonomousContinuationSelectionContext,
    ) -> Result<DecisionRequest<Value, Value>, SemanticCandidateSelectionHookError> {
        let input = json!({
            "snapshot": {
                "agent_id": context.snapshot_identity.agent_id,
                "status": context.snapshot_identity.status,
                "queue_len": context.snapshot_identity.queue_len,
                "active_run_id": context.snapshot_identity.active_run_id,
            },
            "baseline": context.baseline,
        });
        let candidates = context
            .candidates
            .iter()
            .map(serde_json::to_value)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| SemanticCandidateSelectionHookError::unknown())?;
        let mut metadata = BTreeMap::new();
        metadata.insert("integration".into(), "holon-runtime".into());
        metadata.insert("selection_policy".into(), "bounded_candidate_only".into());

        Ok(DecisionRequest {
            request_id: format!(
                "holon-scheduler:{}:{}",
                context.snapshot_identity.agent_id,
                context
                    .snapshot_identity
                    .active_run_id
                    .as_deref()
                    .unwrap_or("idle")
            ),
            input,
            candidates,
            schema: SCHEMA.into(),
            schema_version: SCHEMA_VERSION.into(),
            metadata,
            deadline_ms: Some(self.executor.timeout.as_millis() as u64),
        })
    }
}

fn response_to_hook_result(
    response: DecisionResponse<Value>,
    context: &AutonomousContinuationSelectionContext,
) -> Result<SemanticCandidateSelectionHookResult, SemanticCandidateSelectionHookError> {
    response
        .validate(SCHEMA_VERSION)
        .map_err(|_| SemanticCandidateSelectionHookError {
            kind: SemanticCandidateSelectionHookErrorKind::MalformedResponse,
        })?;
    let value = match response.outcome {
        DecisionOutcome::Select { value } => value,
        DecisionOutcome::Fallback { .. }
        | DecisionOutcome::Abstain { .. }
        | DecisionOutcome::Rank { .. } => return Ok(SemanticCandidateSelectionHookResult::Abstain),
    };
    let candidate: AutonomousContinuationCandidate =
        serde_json::from_value(value).map_err(|_| SemanticCandidateSelectionHookError {
            kind: SemanticCandidateSelectionHookErrorKind::MalformedResponse,
        })?;
    Ok(SemanticCandidateSelectionHookResult::Propose(
        AutonomousContinuationProposal {
            snapshot_identity: context.snapshot_identity.clone(),
            candidate,
        },
    ))
}

fn map_decision_error(error: DecisionError) -> SemanticCandidateSelectionHookError {
    let kind = match error {
        DecisionError::Cancelled => SemanticCandidateSelectionHookErrorKind::Cancelled,
        DecisionError::DeadlineExceeded => SemanticCandidateSelectionHookErrorKind::Timeout,
        DecisionError::ResourceExhausted(_) => {
            SemanticCandidateSelectionHookErrorKind::ResourceExhausted
        }
        DecisionError::InvalidResponse(_) | DecisionError::Serialization(_) => {
            SemanticCandidateSelectionHookErrorKind::MalformedResponse
        }
        DecisionError::InvalidRequest(_) => SemanticCandidateSelectionHookErrorKind::Unknown,
        DecisionError::Provider(_) | DecisionError::Transport(_) => {
            SemanticCandidateSelectionHookErrorKind::ProviderError
        }
    };
    SemanticCandidateSelectionHookError { kind }
}

#[async_trait]
impl AsyncSemanticCandidateSelectionHook for OpenAiSemanticCandidateSelectionHook {
    async fn select_autonomous_continuation(
        &self,
        context: &AutonomousContinuationSelectionContext,
    ) -> Result<SemanticCandidateSelectionHookResult, SemanticCandidateSelectionHookError> {
        let response = self
            .executor
            .decide(self.request(context)?)
            .await
            .map_err(map_decision_error)?;
        response_to_hook_result(response, context)
    }
}

#[derive(Clone)]
struct DecisionExecutor {
    provider: Arc<DecisionProviderObject>,
    timeout: Duration,
    concurrency: Arc<Semaphore>,
    pending: Arc<AtomicUsize>,
    queue_capacity: usize,
}

impl DecisionExecutor {
    fn new(
        provider: Box<DecisionProviderObject>,
        timeout: Duration,
        concurrency: usize,
        queue_capacity: usize,
    ) -> Self {
        Self {
            provider: Arc::from(provider),
            timeout,
            concurrency: Arc::new(Semaphore::new(concurrency)),
            pending: Arc::new(AtomicUsize::new(0)),
            queue_capacity,
        }
    }

    async fn decide(
        &self,
        request: DecisionRequest<Value, Value>,
    ) -> Result<DecisionResponse<Value>, DecisionError> {
        let pending = self.pending.fetch_add(1, Ordering::AcqRel);
        if pending >= self.queue_capacity {
            self.pending.fetch_sub(1, Ordering::AcqRel);
            return Err(DecisionError::ResourceExhausted(
                "decision executor queue is full".into(),
            ));
        }
        let _pending_guard = PendingGuard(Arc::clone(&self.pending));
        let context = DecisionContext::with_timeout(self.timeout);
        let remaining = context.remaining().ok_or(DecisionError::DeadlineExceeded)?;
        let permit = tokio::time::timeout(remaining, self.concurrency.acquire())
            .await
            .map_err(|_| DecisionError::DeadlineExceeded)?
            .map_err(|_| DecisionError::Cancelled)?;
        let cancellation = context.cancellation_token();
        let remaining = context.remaining().ok_or(DecisionError::DeadlineExceeded)?;
        let result = tokio::time::timeout(remaining, self.provider.decide(request, context)).await;
        drop(permit);
        match result {
            Ok(result) => result,
            Err(_) => {
                cancellation.cancel();
                Err(DecisionError::DeadlineExceeded)
            }
        }
    }
}

struct PendingGuard(Arc<AtomicUsize>);

impl Drop for PendingGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

#[cfg(test)]
impl SemanticCandidateSelectionHook for OpenAiSemanticCandidateSelectionHook {
    fn select_autonomous_continuation(
        &self,
        context: &AutonomousContinuationSelectionContext,
    ) -> Result<SemanticCandidateSelectionHookResult, SemanticCandidateSelectionHookError> {
        let request = self.request(context)?;
        let executor = self.executor.clone();
        let context = context.clone();
        std::thread::Builder::new()
            .name("holon-decision-openai-test".into())
            .spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|_| SemanticCandidateSelectionHookError::unknown())?
                    .block_on(async {
                        let response =
                            executor.decide(request).await.map_err(map_decision_error)?;
                        response_to_hook_result(response, &context)
                    })
            })
            .map_err(|_| SemanticCandidateSelectionHookError::unknown())?
            .join()
            .map_err(|_| SemanticCandidateSelectionHookError::unknown())?
    }
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod tests;
