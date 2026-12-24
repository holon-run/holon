use super::chat::{CachedChatText, LocalCommandOutput};
use super::state::{tui_state_path, TuiClientState};
use super::*;
use std::path::PathBuf;
use tokio::{
    sync::mpsc::{self, UnboundedReceiver, UnboundedSender},
    task::JoinHandle,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ComposerEditMode {
    Default,
    VimInsert,
    VimNormal,
}

pub(super) struct TuiApp {
    pub(super) client: LocalClient,
    pub(super) agents: Vec<AgentSummary>,
    pub(super) model_availability: Vec<ResolvedModelAvailability>,
    pub(super) local_command_outputs: Vec<LocalCommandOutput>,
    pub(super) optimistic_operator_messages: Vec<OperatorMessageRecord>,
    pub(super) tasks: Vec<TaskRecord>,
    pub(super) projection: Option<TuiProjection>,
    pub(super) conversation: Option<super::conversation::ConversationModel>,
    pub(super) conversation_task: Option<JoinHandle<()>>,
    pub(super) conversation_generation: u64,
    pub(super) conversation_history_tx:
        Option<mpsc::Sender<super::conversation::ConversationRequest>>,
    pub(super) connection_state: TuiConnectionState,
    /// Set when authentication expires, is revoked, or the local profile session is logged out.
    /// Halts all background polling and stream reconnects until the user exits and re-authenticates.
    pub(super) auth_halted: bool,
    pub(super) runtime_tx: UnboundedSender<TuiRuntimeMessage>,
    pub(super) runtime_messages: UnboundedReceiver<TuiRuntimeMessage>,
    pub(super) stream_task: Option<JoinHandle<()>>,
    pub(super) agent_list_refresh_deadline: Option<Instant>,
    pub(super) reconnect_deadline: Option<Instant>,
    pub(super) agent_list_refresh_in_flight: bool,
    pub(super) model_availability_load_in_flight: bool,
    pub(super) snapshot_refresh_in_flight: bool,
    pub(super) snapshot_refresh_agent_id: Option<String>,
    pub(super) state_refresh: super::state_refresh::StateRefreshScheduler,
    pub(super) stream_connect_in_flight: bool,
    pub(super) snapshot_refresh_request_id: u64,
    pub(super) stream_connect_request_id: u64,
    pub(super) agent_list_refresh_failures: u32,
    pub(super) reconnect_attempt: u32,
    pub(super) selected_agent: usize,
    pub(super) preferred_agent_id: Option<String>,
    // Consumed only after the first successful bootstrap, unlike a remembered preference.
    pub(super) initial_agent_id: Option<String>,
    pub(super) persist_selection: bool,
    pub(super) state_path: PathBuf,
    pub(super) chat_scroll: ChatScrollState,
    pub(super) chat_max_scroll: u16,
    pub(super) composer: ComposerState,
    pub(super) composer_key_burst_started_at: Option<Instant>,
    pub(super) composer_key_burst_last_at: Option<Instant>,
    pub(super) composer_key_burst_len: usize,
    pub(super) composer_edit_mode: ComposerEditMode,
    pub(super) vim_undo_snapshot: Option<ComposerState>,
    pub(super) vim_pending_command: Option<char>,
    pub(super) overlay_shortcut_pending: bool,
    pub(super) slash_menu_selected: usize,
    pub(super) slash_menu_dismissed_for: Option<String>,
    pub(super) onboarding_model_picker: bool,
    pub(super) overlay: OverlayState,
    pub(super) last_refresh_at: Option<DateTime<Local>>,
    pub(super) last_event_at: Option<DateTime<Local>>,
    pub(crate) status_line: String,
    pub(super) should_quit: bool,
    pub(super) chat_text_cache: std::cell::RefCell<Option<CachedChatText>>,
    pub(super) input_history: Vec<String>,
    pub(super) history_index: Option<usize>,
    pub(super) log_writer: TuiLogWriter,
}

impl TuiApp {
    pub(crate) fn new(client: LocalClient, log_writer: TuiLogWriter) -> Self {
        let connection_summary = client.connection_summary();
        let state_path = tui_state_path(&client);
        let tui_state = TuiClientState::load(&state_path).ok();
        let preferred_agent_id = tui_state
            .as_ref()
            .map(|state| state.last_selected_agent_id.clone());
        let (runtime_tx, runtime_messages) = mpsc::unbounded_channel();
        Self {
            client,
            agents: Vec::new(),
            model_availability: Vec::new(),
            local_command_outputs: Vec::new(),
            optimistic_operator_messages: Vec::new(),
            tasks: Vec::new(),
            projection: None,
            connection_state: TuiConnectionState::Bootstrapping,
            auth_halted: false,
            runtime_tx,
            runtime_messages,
            stream_task: None,
            agent_list_refresh_deadline: None,
            reconnect_deadline: None,
            agent_list_refresh_in_flight: false,
            model_availability_load_in_flight: false,
            snapshot_refresh_in_flight: false,
            snapshot_refresh_agent_id: None,
            state_refresh: Default::default(),
            stream_connect_in_flight: false,
            snapshot_refresh_request_id: 0,
            stream_connect_request_id: 0,
            agent_list_refresh_failures: 0,
            reconnect_attempt: 0,
            selected_agent: 0,
            preferred_agent_id,
            initial_agent_id: None,
            persist_selection: true,
            state_path,
            chat_scroll: ChatScrollState::new(),
            chat_max_scroll: 0,
            composer: ComposerState::new(),
            composer_key_burst_started_at: None,
            composer_key_burst_last_at: None,
            composer_key_burst_len: 0,
            composer_edit_mode: ComposerEditMode::Default,
            vim_undo_snapshot: None,
            vim_pending_command: None,
            overlay_shortcut_pending: false,
            slash_menu_selected: 0,
            slash_menu_dismissed_for: None,
            onboarding_model_picker: false,
            overlay: OverlayState::None,
            last_refresh_at: None,
            last_event_at: None,
            conversation: None,
            conversation_task: None,
            conversation_generation: 0,
            conversation_history_tx: None,
            status_line: format!("Connecting to {connection_summary}..."),
            should_quit: false,
            chat_text_cache: std::cell::RefCell::new(None),
            input_history: Vec::new(),
            history_index: None,
            log_writer,
        }
    }
}
