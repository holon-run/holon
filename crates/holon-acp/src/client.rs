//! ACP wire v1 client: handshake, authentication, session lifecycle, prompt
//! streaming, cancel.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, Mutex, RwLock};

use crate::connection::AcpConnection;
use crate::error::AcpError;
use crate::handler::{AcpClientHandler, DenyAllHandler};
use crate::harness::KnownAuthMethod;
use crate::protocol::{
    AgentCapabilities, AuthMethod, AuthenticateRequest, AuthenticateResponse, InitializeParams,
    InitializeResult, PromptParams, PromptResult, SessionInfo, SessionLoadParams,
    SessionModelChoice, SessionNewParams, SessionNotification, SessionResumeParams,
    SessionThinkingChoice, SessionUpdate, ACP_PROTOCOL_VERSION,
};

/// How long a cancelled turn may take to settle in-flight peer updates.
pub const DEFAULT_CANCEL_SETTLE_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_MODEL_SELECTION_TIMEOUT: Duration = Duration::from_secs(30);

/// Cached handshake result.
#[derive(Clone, Debug, Default)]
pub struct Handshake {
    pub protocol_version: u32,
    pub agent_capabilities: AgentCapabilities,
    pub auth_methods: Vec<AuthMethod>,
}

impl Handshake {
    /// Whether the peer declared `session/resume` support.
    pub fn supports_resume(&self) -> bool {
        self.agent_capabilities
            .session_capabilities
            .supports_resume()
    }

    /// Whether the peer declared `session/load` support.
    pub fn supports_load(&self) -> bool {
        self.agent_capabilities.load_session
    }

    pub fn auth_method_ids(&self) -> Vec<String> {
        self.auth_methods
            .iter()
            .map(|method| method.id.clone())
            .collect()
    }
}

impl From<InitializeResult> for Handshake {
    fn from(result: InitializeResult) -> Self {
        Self {
            protocol_version: result.protocol_version,
            agent_capabilities: result.agent_capabilities,
            auth_methods: result.auth_methods,
        }
    }
}

/// ACP client bound to one harness process connection.
///
/// At most one `prompt` runs at a time per connection; that matches the ACP
/// model of one session and one in-flight prompt per harness process.
pub struct AcpClient {
    connection: Arc<AcpConnection>,
    handshake: RwLock<Option<Handshake>>,
    updates: Mutex<mpsc::UnboundedReceiver<SessionNotification>>,
    cancel_settle_timeout: Duration,
    request_timeout: Option<Duration>,
    harness_env: HarnessEnv,
    env_auth_attempted: AtomicBool,
}

impl AcpClient {
    /// Build a client from any bidirectional stream.
    pub fn new<S>(stream: S, handler: Arc<dyn AcpClientHandler>) -> Self
    where
        S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    {
        let (connection, updates) = AcpConnection::spawn(stream, handler);
        Self {
            connection,
            handshake: RwLock::new(None),
            updates: Mutex::new(updates),
            cancel_settle_timeout: DEFAULT_CANCEL_SETTLE_TIMEOUT,
            request_timeout: None,
            harness_env: HarnessEnv::default(),
            env_auth_attempted: AtomicBool::new(false),
        }
    }

    /// Build a client from a separate reader and writer.
    ///
    /// Managed harness processes expose stdin and stdout as two distinct
    /// handles, so callers that supervise a child process cannot always
    /// provide one duplex stream.
    pub fn from_split<R, W>(reader: R, writer: W, handler: Arc<dyn AcpClientHandler>) -> Self
    where
        R: AsyncRead + Send + Unpin + 'static,
        W: AsyncWrite + Send + Unpin + 'static,
    {
        let (connection, updates) = AcpConnection::spawn_split(reader, writer, handler);
        Self {
            connection,
            handshake: RwLock::new(None),
            updates: Mutex::new(updates),
            cancel_settle_timeout: DEFAULT_CANCEL_SETTLE_TIMEOUT,
            request_timeout: None,
            harness_env: HarnessEnv::default(),
            env_auth_attempted: AtomicBool::new(false),
        }
    }

    /// Build a client that cancels every permission request.
    pub fn with_deny_all<S>(stream: S) -> Self
    where
        S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    {
        Self::new(stream, Arc::new(DenyAllHandler))
    }

    pub fn with_cancel_settle_timeout(mut self, timeout: Duration) -> Self {
        self.cancel_settle_timeout = timeout;
        self
    }

    /// Apply a deadline to handshake and session lifecycle calls.
    ///
    /// The bound covers `initialize`, `authenticate`, `session/new`,
    /// `session/resume`, and `session/load`. It deliberately does not cover
    /// `prompt`, because a turn may legitimately outlive any fixed bound;
    /// cancelled turns are bounded by [`AcpClient::with_cancel_settle_timeout`]
    /// instead.
    ///
    /// Defaults to no deadline, so callers that need fail-fast handshakes opt in.
    pub fn with_request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = Some(timeout);
        self
    }

    /// Record the environment variables forwarded to the harness process.
    ///
    /// This opts the session methods into one automatic
    /// [`authenticate`](Self::authenticate) call when the peer rejects them
    /// with `-32000` and advertised a method that a recorded credential can
    /// satisfy. Only variable names are kept; the values are dropped.
    pub fn with_harness_env(mut self, env: impl IntoIterator<Item = (String, String)>) -> Self {
        self.harness_env = HarnessEnv::from_launch_env(env);
        self
    }

    pub fn connection(&self) -> &Arc<AcpConnection> {
        &self.connection
    }

    /// Cached handshake, available after a successful `initialize`.
    pub async fn handshake(&self) -> Option<Handshake> {
        self.handshake.read().await.clone()
    }

    /// Negotiate wire version 1 and cache the peer capability declarations.
    pub async fn initialize(&self, params: InitializeParams) -> Result<Handshake, AcpError> {
        if params.protocol_version != ACP_PROTOCOL_VERSION {
            return Err(AcpError::protocol(format!(
                "unsupported ACP protocol version {} (client implements {ACP_PROTOCOL_VERSION})",
                params.protocol_version
            )));
        }
        let value =
            serde_json::to_value(&params).map_err(|error| AcpError::protocol(error.to_string()))?;
        let result = self
            .connection
            .request_with_timeout("initialize", value, None, self.request_timeout)
            .await?;
        let result: InitializeResult = serde_json::from_value(result)
            .map_err(|error| AcpError::protocol(format!("invalid initialize result: {error}")))?;
        if result.protocol_version != ACP_PROTOCOL_VERSION {
            return Err(AcpError::protocol(format!(
                "peer selected unsupported ACP protocol version {}",
                result.protocol_version
            )));
        }
        let handshake = Handshake::from(result);
        *self.handshake.write().await = Some(handshake.clone());
        Ok(handshake)
    }

    /// Ask the peer to activate one method it advertised in `initialize`.
    ///
    /// The harness supplies the credential itself, for example an API key in
    /// the environment it was launched with. Nothing is sent over the
    /// connection and no interactive login flow is started.
    pub async fn authenticate(&self, method_id: &str) -> Result<(), AcpError> {
        self.require_handshake().await?;
        let request = AuthenticateRequest::new(method_id);
        let value = serde_json::to_value(&request)
            .map_err(|error| AcpError::protocol(error.to_string()))?;
        let result = self
            .connection
            .request_with_timeout("authenticate", value, None, self.request_timeout)
            .await?;
        parse_authenticate_result(result)
    }

    /// Create a new logical session on the harness.
    pub async fn new_session(&self, params: SessionNewParams) -> Result<SessionInfo, AcpError> {
        self.require_handshake().await?;
        let value =
            serde_json::to_value(&params).map_err(|error| AcpError::protocol(error.to_string()))?;
        let result = self.session_request("session/new", value, None).await?;
        parse_session_info(result)
    }

    /// Resume an existing session. Preflights the peer's declared capability.
    pub async fn resume_session(
        &self,
        params: SessionResumeParams,
    ) -> Result<SessionInfo, AcpError> {
        let handshake = self.require_handshake().await?;
        if !handshake.supports_resume() {
            return Err(AcpError::UnsupportedByPeer {
                operation: "session/resume",
            });
        }
        let value =
            serde_json::to_value(&params).map_err(|error| AcpError::protocol(error.to_string()))?;
        let result = self
            .session_request("session/resume", value, Some(&params.session_id))
            .await?;
        parse_continued_session_info(result, params.session_id)
    }

    /// Load an existing session. Preflights the peer's declared capability.
    pub async fn load_session(&self, params: SessionLoadParams) -> Result<SessionInfo, AcpError> {
        let handshake = self.require_handshake().await?;
        if !handshake.supports_load() {
            return Err(AcpError::UnsupportedByPeer {
                operation: "session/load",
            });
        }
        let value =
            serde_json::to_value(&params).map_err(|error| AcpError::protocol(error.to_string()))?;
        let result = self
            .session_request("session/load", value, Some(&params.session_id))
            .await?;
        parse_continued_session_info(result, params.session_id)
    }

    /// Require a standard select option and a positive echo. In particular,
    /// an inherited mode on a restored thread is not permission to keep it.
    pub async fn select_permission_mode(
        &self,
        session: &mut SessionInfo,
        requested: &str,
    ) -> Result<(), AcpError> {
        use serde_json::Value;
        self.require_handshake().await?;
        let choices = session
            .extra
            .get("configOptions")
            .and_then(Value::as_array)
            .and_then(|options| options.iter().find(|item| item["id"] == "mode"))
            .and_then(|mode| mode["options"].as_array())
            .into_iter()
            .flatten()
            .flat_map(|group| {
                group["options"]
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or_else(|| std::slice::from_ref(group))
            })
            .filter_map(|item| item["value"].as_str())
            .collect::<Vec<_>>();
        if !choices.contains(&requested) {
            return Err(AcpError::protocol(format!(
                "required permission mode `{requested}` unavailable; advertised modes: {choices:?}; check adapter version and managed policy"
            )));
        }
        self.connection
            .require_permission_mode(&session.session_id, requested);
        let result = self.connection.request_with_timeout(
            "session/set_config_option",
            serde_json::json!({"sessionId":session.session_id,"configId":"mode","value":requested}),
            Some(&session.session_id),
            Some(self.request_timeout.unwrap_or(DEFAULT_MODEL_SELECTION_TIMEOUT)),
        ).await?;
        let options = result["configOptions"]
            .as_array()
            .filter(|options| {
                options
                    .iter()
                    .any(|option| option["id"] == "mode" && option["currentValue"] == requested)
            })
            .ok_or_else(|| {
                AcpError::protocol(format!(
                    "harness did not confirm required permission mode `{requested}`"
                ))
            })?;
        session.apply_config_options(options.clone());
        Ok(())
    }

    /// Confirm a requested model from the session advertisement, or select it
    /// explicitly before sending a prompt. A legacy acknowledgement is not an echo.
    pub async fn select_session_model(
        &self,
        session: &mut SessionInfo,
        requested: &str,
    ) -> Result<SessionModelSelection, AcpError> {
        // A verbatim choice is a real model ID, even if the response later
        // omits the choices. Otherwise a legacy tier may be a separate option.
        let mut wire_model = requested;
        let mut echo_base = None;
        if let Some((base, "low" | "medium" | "high" | "xhigh")) = requested.rsplit_once('-') {
            let choices = session.model_choices();
            if !base.is_empty() && !choices.iter().any(|choice| choice.id == requested) {
                if choices.iter().any(|choice| choice.id == base)
                    || (session.current_model_id() == Some(base)
                        && session.thought_level_config_id().is_some())
                {
                    wire_model = base;
                } else {
                    echo_base = Some(base);
                }
            }
        }
        if session.current_model_id() == Some(wire_model) {
            return Ok(SessionModelSelection::Confirmed);
        }
        let confirm = |session: &SessionInfo, current: Option<&str>| {
            let choices = session.model_choices();
            // Some peers only reveal the normalized ID and thought_level
            // after selection. Never accept an arbitrary changed echo.
            let expected = echo_base
                .filter(|base| {
                    current == Some(*base)
                        && session.thought_level_config_id().is_some()
                        && !choices.iter().any(|choice| choice.id == requested)
                })
                .unwrap_or(wire_model);
            confirm_model(expected, current, &choices)
        };
        self.require_handshake().await?;
        let session_id = session.session_id.clone();
        let config_id = session.model_config_id().map(str::to_owned);
        let timeout = Some(
            self.request_timeout
                .unwrap_or(DEFAULT_MODEL_SELECTION_TIMEOUT),
        );
        // A timeout or missing echo is not evidence that the peer kept the old selection.
        session.forget_current_model();
        if let Some(config_id) = config_id {
            let result = self
                .connection
                .request_with_timeout(
                    "session/set_config_option",
                    serde_json::json!({"sessionId": session_id, "configId": config_id, "value": wire_model}),
                    Some(&session_id),
                    timeout,
                )
                .await?;
            let current = result
                .get("configOptions")
                .and_then(serde_json::Value::as_array)
                .and_then(|options| {
                    options.iter().find(|option| {
                        option.get("id").and_then(serde_json::Value::as_str)
                            == Some(config_id.as_str())
                    })
                })
                .and_then(|option| option.get("currentValue")?.as_str());
            if let Some(options) = result
                .get("configOptions")
                .and_then(serde_json::Value::as_array)
            {
                let mut options = options.clone();
                for option in &mut options {
                    if let Some(fields) = option.as_object_mut() {
                        if fields.get("id").and_then(serde_json::Value::as_str)
                            == Some(config_id.as_str())
                        {
                            fields
                                .entry("category")
                                .or_insert_with(|| serde_json::Value::String("model".into()));
                        }
                    }
                }
                session.apply_config_options(options);
            }
            return confirm(session, current);
        }

        // Legacy peers (including agy) acknowledge `session/set_model` with an
        // empty result. If they do echo state, require it to agree.
        let result = self
            .connection
            .request_with_timeout(
                "session/set_model",
                serde_json::json!({"sessionId": session_id, "modelId": wire_model}),
                Some(&session_id),
                timeout,
            )
            .await?;
        if result.is_null() || result.as_object().is_some_and(|object| object.is_empty()) {
            return Ok(SessionModelSelection::Accepted);
        }
        session.apply_legacy_model_state(&result);
        confirm(
            session,
            result
                .get("models")
                .and_then(|models| models.get("currentModelId"))
                .or_else(|| result.get("currentModelId"))
                .and_then(serde_json::Value::as_str),
        )
    }

    /// Confirm a requested thinking level from the session's `configOptions`
    /// advertisement, or select it in-place via `session/set_config_option`.
    ///
    /// Maps profile config value `"extra"` to ACP wire `"xhigh"` (and vice
    /// versa if a harness advertises `"extra"`). Only applies when the session
    /// advertises a `category == "thought_level"` config option; legacy
    /// harnesses without `configOptions` continue to use `session/new` `_meta`.
    pub async fn select_session_thinking_level(
        &self,
        session: &mut SessionInfo,
        requested: &str,
    ) -> Result<SessionModelSelection, AcpError> {
        let Some(config_id) = session.thought_level_config_id().map(str::to_owned) else {
            return Err(AcpError::protocol(
                if session.has_thinking_level_advertisement() {
                    format!(
                        "harness does not expose a `thought_level` config option for the current model (requested `{requested}`)"
                    )
                } else {
                    format!(
                        "harness does not advertise `configOptions` for thinking level selection (requested `{requested}`)"
                    )
                },
            ));
        };
        let advertised_before = session.thinking_level_choices();
        let wire_value = resolve_thinking_level_wire_value(requested, &advertised_before);
        if session.current_thinking_level() == Some(wire_value.as_str()) {
            return Ok(SessionModelSelection::Confirmed);
        }
        self.require_handshake().await?;
        let session_id = session.session_id.clone();
        let timeout = Some(
            self.request_timeout
                .unwrap_or(DEFAULT_MODEL_SELECTION_TIMEOUT),
        );
        // A timeout or missing echo is not evidence that the peer kept the old selection.
        session.forget_current_thinking_level();
        let result = self
            .connection
            .request_with_timeout(
                "session/set_config_option",
                serde_json::json!({
                    "sessionId": session_id,
                    "configId": config_id,
                    "value": wire_value,
                }),
                Some(&session_id),
                timeout,
            )
            .await?;
        let current = result
            .get("configOptions")
            .and_then(serde_json::Value::as_array)
            .and_then(|options| {
                options.iter().find(|option| {
                    option.get("id").and_then(serde_json::Value::as_str) == Some(config_id.as_str())
                })
            })
            .and_then(|option| option.get("currentValue")?.as_str())
            .map(str::to_owned);
        let previous_model_option = crate::protocol::model_config_option(&session.extra).cloned();
        if let Some(options) = result
            .get("configOptions")
            .and_then(serde_json::Value::as_array)
        {
            let mut options = options.clone();
            for option in &mut options {
                if let Some(fields) = option.as_object_mut() {
                    if fields.get("id").and_then(serde_json::Value::as_str)
                        == Some(config_id.as_str())
                    {
                        fields
                            .entry("category")
                            .or_insert_with(|| serde_json::Value::String("thought_level".into()));
                        fields
                            .entry("type")
                            .or_insert_with(|| serde_json::Value::String("select".into()));
                    }
                }
            }
            // If a peer echoed only the updated `thought_level` option without
            // re-sending the `model` option, preserve the existing model option.
            let has_model_option = options.iter().any(|option| {
                option.get("category").and_then(serde_json::Value::as_str) == Some("model")
                    && option.get("type").and_then(serde_json::Value::as_str) == Some("select")
            });
            if !has_model_option {
                if let Some(model_option) = previous_model_option {
                    options.insert(0, model_option);
                }
            }
            session.apply_config_options(options);
        }
        let choices = session.thinking_level_choices();
        confirm_thinking_level(requested, &wire_value, current.as_deref(), &choices)
    }

    /// Drain replayed `session/update` notifications produced by
    /// `session/load` before the next live prompt begins.
    pub async fn drain_session_updates(&self, session_id: &str) -> usize {
        self.take_session_updates(session_id, |_| {}).await
    }

    pub async fn take_session_updates(
        &self,
        session_id: &str,
        mut observe: impl FnMut(SessionUpdate),
    ) -> usize {
        let mut updates = self.updates.lock().await;
        let mut drained = 0;
        while let Ok(notification) = updates.try_recv() {
            if notification.session_id == session_id {
                observe(notification.update);
                drained += 1;
            }
        }
        drained
    }

    /// Send one prompt and stream `session/update` notifications until the peer
    /// answers with a `stopReason`.
    ///
    /// A cancelled turn that the peer does not settle within the cancel-settle
    /// timeout fails with [`AcpError::Cancelled`] and closes the connection,
    /// because ACP allows only one in-flight prompt per session; rebuild the
    /// client before prompting again.
    pub async fn prompt<F>(
        &self,
        params: PromptParams,
        mut on_update: F,
    ) -> Result<PromptResult, AcpError>
    where
        F: FnMut(&SessionUpdate),
    {
        self.require_handshake().await?;
        let session_id = params.session_id.clone();
        let value =
            serde_json::to_value(&params).map_err(|error| AcpError::protocol(error.to_string()))?;
        let mut cancel_rx = self.connection.subscribe_cancel();
        let mut updates = self.updates.lock().await;

        let request = self
            .connection
            .request_scoped("session/prompt", value, Some(&session_id));
        tokio::pin!(request);

        let mut cancelled = false;
        let mut deadline: Option<Instant> = None;
        loop {
            let deadline_fut = async {
                match deadline {
                    Some(at) => tokio::time::sleep_until(tokio::time::Instant::from_std(at)).await,
                    None => std::future::pending::<()>().await,
                }
            };
            tokio::select! {
                result = &mut request => {
                    while let Ok(notification) = updates.try_recv() {
                        if notification.session_id == session_id {
                            on_update(&notification.update);
                        }
                    }
                    let value = result?;
                    return parse_prompt_result(value);
                }
                maybe = updates.recv() => {
                    if let Some(notification) = maybe {
                        if notification.session_id == session_id {
                            on_update(&notification.update);
                        }
                    }
                }
                changed = cancel_rx.changed(), if !cancelled => {
                    if changed.is_ok() {
                        cancelled = true;
                        deadline = Some(Instant::now() + self.cancel_settle_timeout);
                    }
                }
                _ = deadline_fut, if cancelled => {
                    // The peer never settled the cancelled turn. Leaving the
                    // request in flight would allow a second prompt on the same
                    // session and let the old turn's updates leak into the next
                    // callback, so tear the connection down instead.
                    self.connection.close().await;
                    return Err(AcpError::Cancelled);
                }
            }
        }
    }

    /// Cancellation handle for a session; safe to call while `prompt` is running.
    pub fn cancel_handle(&self, session_id: impl Into<String>) -> CancelHandle {
        CancelHandle {
            connection: Arc::clone(&self.connection),
            session_id: session_id.into(),
        }
    }

    /// Send one session lifecycle request, recovering once from `-32000`.
    ///
    /// A peer that rejects the request as unauthenticated gets one
    /// [`authenticate`](Self::authenticate) call when a credential recorded by
    /// [`with_harness_env`](Self::with_harness_env) satisfies a method it
    /// advertised, and the request is then repeated once. There is no loop: the
    /// attempt happens at most once per connection and any failure of it stays
    /// an authentication failure, so a rejected harness is never mistaken for
    /// a working one.
    async fn session_request(
        &self,
        method: &str,
        params: serde_json::Value,
        session_id: Option<&str>,
    ) -> Result<serde_json::Value, AcpError> {
        let rejected = match self
            .connection
            .request_with_timeout(method, params.clone(), session_id, self.request_timeout)
            .await
        {
            Ok(result) => return Ok(result),
            Err(error) if error.is_authentication_required() => error,
            Err(error) => return Err(error),
        };
        self.authenticate_then_retry(method, params, session_id, rejected)
            .await
    }

    async fn authenticate_then_retry(
        &self,
        method: &str,
        params: serde_json::Value,
        session_id: Option<&str>,
        rejected: AcpError,
    ) -> Result<serde_json::Value, AcpError> {
        // The handshake advertised the methods first; a peer may repeat or
        // narrow them inside the rejection.
        let mut advertised = self
            .handshake
            .read()
            .await
            .as_ref()
            .map(Handshake::auth_method_ids)
            .unwrap_or_default();
        if let AcpError::AuthenticationRequired { auth_methods, .. } = &rejected {
            let repeated: Vec<String> = auth_methods
                .iter()
                .filter(|id| !advertised.contains(id))
                .cloned()
                .collect();
            advertised.extend(repeated);
        }
        let Some(method_id) = select_env_auth_method(&advertised, &self.harness_env) else {
            return Err(rejected);
        };
        if self.env_auth_attempted.swap(true, Ordering::SeqCst) {
            return Err(rejected);
        }
        if let Err(error) = self.authenticate(method_id).await {
            return Err(authentication_attempt_failure(
                method_id,
                &advertised,
                error,
            ));
        }
        match self
            .connection
            .request_with_timeout(method, params, session_id, self.request_timeout)
            .await
        {
            Ok(result) => Ok(result),
            Err(AcpError::AuthenticationRequired {
                message,
                auth_methods,
            }) => Err(AcpError::AuthenticationRequired {
                message: format!(
                    "still required after `authenticate` with `{method_id}`: {message}"
                ),
                auth_methods,
            }),
            Err(error) => Err(error),
        }
    }

    async fn require_handshake(&self) -> Result<Handshake, AcpError> {
        self.handshake
            .read()
            .await
            .clone()
            .ok_or_else(|| AcpError::protocol("initialize must complete before session methods"))
    }
}

/// Handle that requests `session/cancel` without borrowing the client mutably.
#[derive(Clone)]
pub struct CancelHandle {
    connection: Arc<AcpConnection>,
    session_id: String,
}

impl CancelHandle {
    /// Send `session/cancel` and resolve pending reverse requests as cancelled.
    ///
    /// Reverse permission/elicitation requests are answered immediately so the
    /// harness is not left waiting on this client while this client waits for
    /// the harness.
    pub async fn cancel(&self) -> Result<(), AcpError> {
        let result = self
            .connection
            .notify(
                "session/cancel",
                serde_json::json!({ "sessionId": self.session_id }),
            )
            .await;
        self.connection.cancel_pending_reverse_requests();
        result
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionModelSelection {
    Confirmed,
    Accepted,
}

/// Resolve the harness echo after a model selection. `choices` are the models
/// the harness advertised in this session, reported on failure so the caller
/// can pick a valid ID instead of guessing.
pub(crate) fn confirm_model(
    requested: &str,
    current: Option<&str>,
    choices: &[SessionModelChoice],
) -> Result<SessionModelSelection, AcpError> {
    let advertised = if choices.is_empty() {
        "The harness advertised no model choices: omit `model` to use the harness default, \
         or read the `acp_model` view in the agent overview."
            .to_owned()
    } else {
        format!(
            "Harness-advertised models: {}.",
            choices
                .iter()
                .map(|choice| format!("`{}`", choice.id))
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    let outcome = match current {
        Some(current) if current == requested => return Ok(SessionModelSelection::Confirmed),
        Some(current) => {
            format!(
                "harness still reports model `{current}` after selection (requested \
                 `{requested}`; the harness may normalize model IDs)"
            )
        }
        None => format!("harness did not confirm the selected model `{requested}`"),
    };
    Err(AcpError::protocol(format!("{outcome}. {advertised}")))
}

/// Map a requested thinking level (from profile config or operator override)
/// to the wire value expected by the harness's `thought_level` config option.
///
/// Adapts between Holon profile config's `"extra"` and ACP wire's `"xhigh"`.
pub fn resolve_thinking_level_wire_value(
    requested: &str,
    choices: &[SessionThinkingChoice],
) -> String {
    if let Some(exact) = choices.iter().find(|choice| choice.value == requested) {
        return exact.value.clone();
    }
    if requested.eq_ignore_ascii_case("extra") {
        if let Some(xhigh) = choices
            .iter()
            .find(|choice| choice.value.eq_ignore_ascii_case("xhigh"))
        {
            return xhigh.value.clone();
        }
    }
    if requested.eq_ignore_ascii_case("xhigh") {
        if let Some(extra) = choices
            .iter()
            .find(|choice| choice.value.eq_ignore_ascii_case("extra"))
        {
            return extra.value.clone();
        }
    }
    if let Some(ci) = choices
        .iter()
        .find(|choice| choice.value.eq_ignore_ascii_case(requested))
    {
        return ci.value.clone();
    }
    if requested.eq_ignore_ascii_case("extra") {
        return "xhigh".to_owned();
    }
    requested.to_owned()
}

/// Resolve the harness echo after a thinking-level selection.
pub(crate) fn confirm_thinking_level(
    requested: &str,
    wire_value: &str,
    current: Option<&str>,
    choices: &[SessionThinkingChoice],
) -> Result<SessionModelSelection, AcpError> {
    let advertised = if choices.is_empty() {
        "The harness advertised no thinking level choices for the current model.".to_owned()
    } else {
        format!(
            "Harness-advertised thinking levels: {}.",
            choices
                .iter()
                .map(|choice| format!("`{}`", choice.value))
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    let requested_label = if requested == wire_value {
        format!("`{requested}`")
    } else {
        format!("`{requested}` (wire `{wire_value}`)")
    };
    let outcome = match current {
        Some(current) if current == wire_value => return Ok(SessionModelSelection::Confirmed),
        Some(current) => format!(
            "harness still reports thinking level `{current}` after selection (requested {requested_label})"
        ),
        None => format!("harness did not confirm the selected thinking level {requested_label}"),
    };
    Err(AcpError::protocol(format!("{outcome}. {advertised}")))
}

/// Names of the environment variables a harness process received.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct HarnessEnv(BTreeSet<String>);

impl HarnessEnv {
    /// Keep the names of the variables that carry a non-empty value.
    fn from_launch_env(env: impl IntoIterator<Item = (String, String)>) -> Self {
        Self(
            env.into_iter()
                .filter(|(_, value)| !value.is_empty())
                .map(|(name, _)| env_key(&name))
                .collect(),
        )
    }

    fn contains(&self, name: &str) -> bool {
        self.0.contains(&env_key(name))
    }
}

/// Environment variable names are case-insensitive on Windows, as they are
/// inside the harness process there.
fn env_key(name: &str) -> String {
    if cfg!(windows) {
        name.to_ascii_uppercase()
    } else {
        name.to_string()
    }
}

/// First advertised auth method, in the peer's order, that a credential in the
/// harness environment can satisfy without an interactive login.
fn select_env_auth_method<'a>(advertised: &'a [String], env: &HarnessEnv) -> Option<&'a str> {
    advertised
        .iter()
        .find(|id| {
            KnownAuthMethod::from_id(id).is_some_and(|method| {
                method
                    .env_credentials()
                    .iter()
                    .any(|name| env.contains(name))
            })
        })
        .map(String::as_str)
}

fn parse_authenticate_result(value: serde_json::Value) -> Result<(), AcpError> {
    // A bare acknowledgement counts as success: the request repeated by the
    // caller is what proves that the peer activated the method.
    let response: AuthenticateResponse = if value.is_null() {
        AuthenticateResponse::default()
    } else {
        serde_json::from_value(value)
            .map_err(|error| AcpError::protocol(format!("invalid authenticate result: {error}")))?
    };
    match response.authenticated {
        Some(false) => Err(AcpError::AuthenticationRequired {
            message: "peer did not authenticate the method".to_string(),
            auth_methods: response
                .methods
                .iter()
                .map(|method| method.id.clone())
                .collect(),
        }),
        _ => Ok(()),
    }
}

/// Report a failed `authenticate` exchange as the `-32000` failure the caller
/// already had, naming the method that was tried.
fn authentication_attempt_failure(
    method_id: &str,
    advertised: &[String],
    error: AcpError,
) -> AcpError {
    match error {
        AcpError::AuthenticationRequired {
            message,
            auth_methods,
        } => AcpError::AuthenticationRequired {
            message: format!("`authenticate` with `{method_id}` was rejected: {message}"),
            auth_methods: if auth_methods.is_empty() {
                advertised.to_vec()
            } else {
                auth_methods
            },
        },
        error @ AcpError::Rpc { .. } => AcpError::AuthenticationRequired {
            message: format!("`authenticate` with `{method_id}` failed: {error}"),
            auth_methods: advertised.to_vec(),
        },
        // A closed connection or an expired deadline is not an authentication verdict.
        other => other,
    }
}

fn parse_session_info(value: serde_json::Value) -> Result<SessionInfo, AcpError> {
    let session: SessionInfo = serde_json::from_value(value)
        .map_err(|error| AcpError::protocol(format!("invalid session result: {error}")))?;
    if session.session_id.is_empty() {
        return Err(AcpError::protocol("session result is missing sessionId"));
    }
    Ok(session)
}

fn parse_continued_session_info(
    value: serde_json::Value,
    session_id: String,
) -> Result<SessionInfo, AcpError> {
    // Load/resume already identify the session in the request. A peer can
    // acknowledge with null or an object containing only session options.
    match value {
        serde_json::Value::Null => Ok(SessionInfo {
            session_id,
            ..Default::default()
        }),
        serde_json::Value::Object(mut object) => {
            object
                .entry("sessionId")
                .or_insert(serde_json::Value::String(session_id));
            parse_session_info(serde_json::Value::Object(object))
        }
        value => parse_session_info(value),
    }
}

fn parse_prompt_result(value: serde_json::Value) -> Result<PromptResult, AcpError> {
    serde_json::from_value(value)
        .map_err(|error| AcpError::protocol(format!("invalid prompt result: {error}")))
}

#[cfg(test)]
mod tests;
