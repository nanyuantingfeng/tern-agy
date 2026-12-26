use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use agent_client_protocol::schema::MaybeUndefined;
use agent_client_protocol::schema::v1::{
    AuthMethodTerminal, CreateElicitationResponse, ElicitationAction, PermissionOptionKind,
    SessionConfigKind, SessionConfigOptionValue, SessionConfigValueId, SessionUpdate, StopReason,
};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use tern_sdk::keys::Key;
use tern_sdk::wire::{Event, Font, RevealAt, ScrollBy};
use tern_sdk::{Input, Session, Surface, SurfaceOptions};
use tokio::sync::mpsc;

use crate::acp::{
    AcpEvent, AcpHandle, AgentConnectOptions, AgentPromptCapabilities, AgentSessionCapabilities,
    PermissionPromptEvent, spawn_acp_connection,
};
use crate::auth::{TerminalLoginResult, run_terminal_login, terminal_login_problem};
use crate::cli_args::ParsedCliArgs;
use crate::clipboard_5522::{
    DISABLE_PASTE_EVENTS, ENABLE_PASTE_EVENTS, Osc5522Action, Osc5522State,
};
use crate::commands::{
    Command, DEFAULT_MODE_ID, LocalCommand, command_catalog, command_query, complete_command_text,
    config_values, filter_commands, find_mode_option, find_model_option, find_thinking_option,
    resolve_command, resolve_config_choice,
};
use crate::context_budget::{
    AttachmentSizeCache, DEFAULT_EMBEDDED_RESOURCE_BYTES, DraftBudgetInput,
    compute_draft_context_budget,
};
use crate::draft::{
    Draft, draft_key, edit_draft, is_cursor_on_first_row, is_cursor_on_last_row, utf16_len,
};
use crate::files::{
    DirectoryPreview, LoadedImageAttachment, TextPreview, WorkspaceEntry, WorkspaceEntryKind,
    at_mention_query, build_pasted_image_attachment, drill_down_at_mention,
    filter_workspace_entries, format_prompt_with_attachments, image_mime_type,
    inline_attachment_token, insert_inline_token_at_cursor, list_directory_entries_preview,
    list_workspace_entries, load_directory_summary_resources, load_embedded_resource_attachments,
    next_image_attachment_index, read_clipboard_image, read_clipboard_text, read_image_attachment,
    read_workspace_text_preview, remove_inline_token, replace_at_mention_with_inline_token,
    resolve_pasted_image_path, write_transcript_export,
};
use crate::follow_up::{
    FollowUpSessionState, ParsedElicitation, QuestionAnswerValue, QuestionFieldKind,
    parse_elicitation_request,
};
use crate::model::{MessageRole, ToolApproval, TranscriptEntry};
use crate::pane_sessions::{PaneSessionStore, current_tern_pane_id, paths_match};
use crate::permissions::{
    ApprovalAction, SessionAllowRule, build_approval_choices, default_approval_choice_index,
    find_server_allow_option_id, find_server_reject_option_id,
};
use crate::prefs::{
    DEFAULT_MODEL_ID, DEFAULT_THINKING_ID, DiffMode as DiffModePref, MotionPref, PrefsStore,
    QueueDelivery, ToolDisplay as ToolDisplayPref, TranscriptDensity, UserPrefs,
};
use crate::reports::{OfficialReport, read_official_report};
use crate::session_names::SessionNames;
use crate::session_state::{
    DEFAULT_MAX_IN_MEMORY_CONVERSATIONS, QueuedPrompt, SessionStateManager, combine_queued_prompts,
};
use crate::state::{
    InspectTarget, Panel, ProgramStatusContext, ToastNotice, UiState, UnseenCompletion,
    WindowTitleContext, derive_program_status, derive_window_title,
};
use crate::brand_logo::antigravity_logo_png_bytes;
use crate::styles::AGY_SURFACE_CSS;
use crate::tern_window::{
    ProgramStatusReport, ProgramStatusState, build_attention_sequence,
    build_clear_window_title_sequence, build_program_status_sequence, build_window_title_sequence,
    open_external_url, open_in_tern_split, send_desktop_notification,
};
use crate::ui::{Msg, RenderCtx, render_view};
use crate::ui_composer::DOCK_DRAFT_ID;
use crate::ui_panels::{
    PANEL_CONFIG_FILTER_INPUT_ID, PANEL_FIND_INPUT_ID, PANEL_HELP_INPUT_ID, PANEL_RENAME_INPUT_ID,
    PANEL_SESSIONS_INPUT_ID, PREFS_PAGES, account_choices, build_settings_sections,
    follow_up_input_id, is_prefs_page_id, permissions_choices, resolve_prefs_focus_row,
    visible_settings_rows,
};
use crate::ui_format::{
    ResponsiveLayout, export_transcript_json, export_transcript_markdown, search_transcript,
};

enum BgEvent {
    WorkspaceEntries(Vec<WorkspaceEntry>),
    FileSize {
        file_path: String,
        size: u64,
    },
    UsageReport(Result<String, String>),
    FilePreview(Result<TextPreview, String>),
    DirPreview(Result<DirectoryPreview, String>),
    ExportDone(Result<String, String>),
    ToastNotice(String, Option<String>),
    PromptPrepared {
        raw_text: String,
        prompt_text: String,
        images: Vec<LoadedImageAttachment>,
        files: Vec<String>,
        dirs: Vec<String>,
        resources: Vec<crate::files::ResourceAttachment>,
    },
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn clock_time() -> String {
    chrono::Local::now().format("%H:%M").to_string()
}

pub fn run(mut session: Session<Msg>, cli: ParsedCliArgs) -> Result<(), String> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|err| format!("Failed to initialize Tokio runtime: {err}"))?;

    let cwd = std::fs::canonicalize(&cli.cwd).unwrap_or_else(|_| cli.cwd.clone());
    let prefs_store = PrefsStore::new(None);
    let initial_prefs = prefs_store.load();
    let session_names_store = SessionNames::new(&cwd, None);

    let initial_draft = None;

    let ws_name = cwd
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("workspace");
    let surface_title = format!("Antigravity · {ws_name}");

    let sf = session
        .open(
            SurfaceOptions::inline()
                .title(surface_title)
                .role("omp.session")
                .font(Font::Sans),
        )
        .map_err(|err| format!("Failed to open Tern surface: {err}"))?;

    let _ = session.stylesheet(sf, "agy", Some(AGY_SURFACE_CSS));
    let _ = session.write_raw(ENABLE_PASTE_EVENTS);
    let agent_avatar_blob = antigravity_logo_png_bytes()
        .and_then(|bytes| session.blob(bytes, Some("image/png")).ok());

    let mut app = App::new(
        session,
        sf,
        rt,
        cli,
        cwd,
        prefs_store,
        session_names_store,
        initial_prefs,
        initial_draft,
        agent_avatar_blob,
    );

    app.start_workspace_scan();
    app.connect_agent();
    app.render_now(true);

    let res = app.event_loop();
    app.shutdown();
    res
}

struct PendingSteer {
    session_id: String,
    payload: QueuedPrompt,
}

struct App {
    session: Session<Msg>,
    sf: Surface,
    rt: tokio::runtime::Runtime,
    cli: ParsedCliArgs,
    cwd: PathBuf,
    pane_id: Option<String>,
    pane_sessions: PaneSessionStore,
    prefs_store: PrefsStore,
    session_names_store: SessionNames,
    session_names: HashMap<String, String>,
    session_titles: HashMap<String, String>,

    state: UiState,
    sessions: SessionStateManager,
    size_cache: AttachmentSizeCache,
    ignored_paths: HashSet<String>,

    acp: Option<AcpHandle>,
    capabilities: AgentSessionCapabilities,
    prompt_capabilities: AgentPromptCapabilities,
    has_agent: bool,
    acp_tx: mpsc::UnboundedSender<AcpEvent>,
    acp_rx: mpsc::UnboundedReceiver<AcpEvent>,
    bg_tx: mpsc::UnboundedSender<BgEvent>,
    bg_rx: mpsc::UnboundedReceiver<BgEvent>,
    wake: Arc<dyn Fn() + Send + Sync>,
    has_waker: bool,

    permissions: Vec<PermissionPromptEvent>,
    active_elicitation_id: Option<String>,
    pending_steer: Option<PendingSteer>,
    startup_config_queue: VecDeque<(String, SessionConfigOptionValue)>,
    pending_initial_prompt: Option<String>,
    pending_continue_latest: bool,
    startup_initial_session_id: Option<String>,
    preferred_mode: Option<String>,
    reapply_mode_after_resume: bool,
    pending_switch_login: bool,
    user_requested_quit: bool,

    agent_avatar_blob: Option<String>,
    image_blobs: HashMap<String, String>,
    cached_command_catalog: Vec<Command>,
    osc_5522: Osc5522State,

    viewport_cols: u32,
    viewport_rows: u32,
    pane_visible: bool,
    unseen_completion: Option<UnseenCompletion>,
    last_osc_status: Option<ProgramStatusReport>,
    last_window_title: Option<String>,
    last_title_session_id: String,
    last_title_conv_rev: u64,
    title_meta_dirty: bool,
    last_rendered_stream_rate: Option<u64>,
    last_render_at: Instant,
    dirty: bool,
    force_focus_sync: bool,
    min_frame_interval: Duration,
}

impl App {
    #[allow(clippy::too_many_arguments)]
    fn new(
        session: Session<Msg>,
        sf: Surface,
        rt: tokio::runtime::Runtime,
        cli: ParsedCliArgs,
        cwd: PathBuf,
        prefs_store: PrefsStore,
        session_names_store: SessionNames,
        initial_prefs: crate::prefs::UserPrefs,
        initial_draft: Option<Draft>,
        agent_avatar_blob: Option<String>,
    ) -> Self {
        let (acp_tx, acp_rx) = mpsc::unbounded_channel();
        let (bg_tx, bg_rx) = mpsc::unbounded_channel();
        let waker = session.waker();
        let has_waker = waker.is_some();
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            if let Some(w) = &waker {
                w.wake();
            }
        });
        let cols = session.caps().cols.max(80);
        let max_fps = cli.max_fps.unwrap_or(20).clamp(1, 60);
        let min_frame_interval = Duration::from_millis(1000 / max_fps as u64);

        let pane_id = current_tern_pane_id();
        let pane_sessions = PaneSessionStore::new(None);
        let pending_initial_prompt = cli.initial_prompt.clone();
        let preferred_mode = cli.mode.clone();

        let (startup_initial_session_id, pending_continue_latest) = if cli.force_new {
            (None, false)
        } else if let Some(cid) = &cli.conversation_id {
            (Some(cid.clone()), false)
        } else if cli.restore_pane {
            let saved = pane_id
                .as_deref()
                .and_then(|pid| pane_sessions.get(pid))
                .or_else(|| pane_sessions.find_latest_unclean_for_cwd(&cwd));
            match saved {
                Some(rec) => (Some(rec.session_id), false),
                None => (None, true),
            }
        } else if cli.continue_last {
            (None, true)
        } else if cli.initial_prompt.is_none()
            && let Some(pid) = pane_id.as_deref()
            && let Some(rec) = pane_sessions.get(pid)
            && !rec.clean_exit
            && paths_match(std::path::Path::new(&rec.cwd), &cwd)
        {
            (Some(rec.session_id), false)
        } else {
            (None, false)
        };

        Self {
            session,
            sf,
            rt,
            cli,
            cwd,
            pane_id,
            pane_sessions,
            prefs_store,
            session_names_store,
            session_names: HashMap::new(),
            session_titles: HashMap::new(),
            state: UiState::new(initial_prefs),
            sessions: SessionStateManager::new(initial_draft, DEFAULT_MAX_IN_MEMORY_CONVERSATIONS),
            size_cache: AttachmentSizeCache::default(),
            ignored_paths: HashSet::new(),
            acp: None,
            capabilities: AgentSessionCapabilities::default(),
            prompt_capabilities: AgentPromptCapabilities::default(),
            has_agent: false,
            acp_tx,
            acp_rx,
            bg_tx,
            bg_rx,
            wake,
            has_waker,
            permissions: Vec::new(),
            active_elicitation_id: None,
            pending_steer: None,
            startup_config_queue: VecDeque::new(),
            pending_initial_prompt,
            pending_continue_latest,
            startup_initial_session_id,
            preferred_mode,
            reapply_mode_after_resume: false,
            pending_switch_login: false,
            user_requested_quit: false,
            agent_avatar_blob,
            image_blobs: HashMap::new(),
            cached_command_catalog: command_catalog(&[]),
            osc_5522: Osc5522State::new(),
            viewport_cols: cols,
            viewport_rows: 36,
            pane_visible: true,
            unseen_completion: None,
            last_osc_status: None,
            last_window_title: None,
            last_title_session_id: String::new(),
            last_title_conv_rev: u64::MAX,
            title_meta_dirty: true,
            last_rendered_stream_rate: None,
            last_render_at: Instant::now() - Duration::from_secs(1),
            dirty: true,
            force_focus_sync: true,
            min_frame_interval,
        }
    }

    fn effective_sandbox(&self) -> bool {
        self.cli.sandbox.unwrap_or(self.state.user_prefs.sandbox)
    }

    fn persist_active_pane_session(&self, session_id: &str) {
        if let Some(pane_id) = self.pane_id.as_deref() {
            let _ = self.pane_sessions.record_active(
                pane_id,
                session_id,
                &self.cwd,
                &self.cli.restore_args,
                now_ms(),
            );
        }
    }

    fn connect_agent(&mut self) {
        if let Some(old) = self.acp.take() {
            old.shutdown_async();
        }
        self.has_agent = false;
        self.permissions.clear();
        self.active_elicitation_id = None;
        self.state.disconnected = false;
        self.state.agent_connecting = true;
        self.state.connect_started_at = Some(now_ms());
        self.state.connection_stage = Some(crate::acp::ConnectionStage::Spawning);
        self.state.phase = "Connecting to Antigravity".to_string();

        let initial_session_id = self.startup_initial_session_id.take().or_else(|| {
            let active = self.sessions.active_session_id();
            (!active.is_empty() && active != "local").then(|| active.to_string())
        });

        let opts = AgentConnectOptions {
            cwd: self.cwd.clone(),
            executable: self.cli.agy.clone().unwrap_or_else(|| "agy".to_string()),
            additional_directories: self.cli.additional_directories.clone(),
            agent_name: self.cli.agent_name.clone(),
            append_system_prompt: self.cli.append_system_prompt.clone(),
            sandbox: self.effective_sandbox(),
            initial_session_id,
        };
        let handle = spawn_acp_connection(
            self.rt.handle(),
            opts,
            self.acp_tx.clone(),
            Arc::clone(&self.wake),
        );
        self.acp = Some(handle);
        self.prune_unused_image_blobs();
        self.sync_osc_status();
    }

    fn start_workspace_scan(&self) {
        let cwd = self.cwd.clone();
        let extra = self.cli.additional_directories.clone();
        let tx = self.bg_tx.clone();
        let wake = Arc::clone(&self.wake);
        self.rt.spawn(async move {
            let entries = list_workspace_entries(&cwd, 2_400, &extra).await;
            let _ = tx.send(BgEvent::WorkspaceEntries(entries));
            (wake)();
        });
    }

    fn warm_attachment_sizes(&mut self) {
        let missing = self
            .size_cache
            .take_missing(&self.cwd, &self.sessions.active().attached_files);
        for (file_path, abs_path) in missing {
            let tx = self.bg_tx.clone();
            let wake = Arc::clone(&self.wake);
            self.rt.spawn(async move {
                let size = tokio::fs::metadata(&abs_path)
                    .await
                    .ok()
                    .filter(|m| m.is_file())
                    .map(|m| m.len())
                    .unwrap_or(0);
                let _ = tx.send(BgEvent::FileSize { file_path, size });
                (wake)();
            });
        }
    }

    fn prune_unused_image_blobs(&mut self) {
        if self.image_blobs.is_empty() {
            return;
        }
        let mut live = HashSet::new();
        self.sessions.collect_live_image_blob_keys(&mut live);
        self.image_blobs.retain(|k, _| live.contains(k));
    }

    fn ensure_all_image_blobs(&mut self) {
        use std::fmt::Write as _;

        let mut key_buf = String::new();
        let mut missing: Vec<(String, Vec<u8>, String)> = Vec::new();

        for img in &self.sessions.active().attached_images {
            key_buf.clear();
            let _ = write!(&mut key_buf, "att:{}", img.path);
            if !self.image_blobs.contains_key(key_buf.as_str())
                && let Ok(bytes) = BASE64.decode(img.data.as_ref())
            {
                missing.push((key_buf.clone(), bytes, img.mime_type.clone()));
            }
        }
        for (key, bytes, mime) in missing {
            if let Ok(blob_id) = self.session.blob(bytes, Some(&mime)) {
                self.image_blobs.insert(key, blob_id);
            }
        }

        if !self.sessions.conversation().has_pending_image_blobs() {
            return;
        }
        let sid = self.sessions.active_session_id().to_string();
        let mut any_remaining = false;
        for entry in &mut self.sessions.conversation_mut().entries {
            if let TranscriptEntry::Message(m) = entry
                && !m.images.is_empty()
            {
                for (i, img) in m.images.iter_mut().enumerate() {
                    if img.blob_id.is_some() {
                        continue;
                    }
                    key_buf.clear();
                    let _ = write!(&mut key_buf, "{sid}:{}:img:{i}", m.id);
                    if let Some(existing_blob) = self.image_blobs.get(key_buf.as_str()).cloned() {
                        img.blob_id = Some(existing_blob);
                        img.data = String::new();
                        continue;
                    }
                    if !img.data.is_empty()
                        && let Ok(bytes) = BASE64.decode(&img.data)
                    {
                        match self.session.blob(bytes, Some(&img.mime_type)) {
                            Ok(blob_id) => {
                                self.image_blobs.insert(key_buf.clone(), blob_id.clone());
                                img.blob_id = Some(blob_id);
                                // Free the multi-MB base64 payload now that Tern owns the blob.
                                img.data = String::new();
                            }
                            Err(_) => {
                                any_remaining = true;
                            }
                        }
                    }
                }
            }
        }
        self.sessions
            .conversation_mut()
            .set_pending_image_blobs(any_remaining);
    }

    fn set_toast(&mut self, text: impl Into<String>, sub: Option<String>) {
        self.state.toast = Some(ToastNotice {
            text: text.into(),
            sub,
        });
        self.dirty = true;
    }

    fn event_loop(&mut self) -> Result<(), String> {
        while !self.state.quitting && self.session.is_open(self.sf) {
            // Tern clocks `elapsed` and `tool` live timers client-side, so when `!self.dirty`
            // we only schedule a one-shot wakeup if initial streamed chunks arrived <400ms ago
            // and the `ch/s` throughput badge has not unlocked yet.
            let rate_unlock_wait = if !self.dirty
                && self.state.busy
                && self.state.turn_stream_chars > 0
                && self.last_rendered_stream_rate.is_none()
            {
                self.state.turn_first_chunk_at.map(|first_ms| {
                    let elapsed_ms = now_ms().saturating_sub(first_ms);
                    Duration::from_millis(400u64.saturating_sub(elapsed_ms))
                })
            } else {
                None
            };

            let timeout = if self.dirty {
                let elapsed = self.last_render_at.elapsed();
                if elapsed >= self.min_frame_interval {
                    Duration::ZERO
                } else {
                    self.min_frame_interval - elapsed
                }
            } else if let Some(wait) = rate_unlock_wait {
                wait
            } else if self.has_waker {
                Duration::from_secs(2)
            } else {
                Duration::from_millis(250)
            };

            let mut had_user_input = false;
            match self.session.next(Some(timeout)) {
                Ok(Some(input)) => {
                    had_user_input = true;
                    match input {
                        Input::Key(key) => self.handle_key(key),
                        Input::Msg(msg, _ev) => self.handle_msg(msg),
                        Input::Event(ev) => self.handle_unrouted_event(ev),
                        Input::Clipboard(payload) => self.handle_clipboard_packet(&payload),
                    }
                }
                Ok(None) => {}
                Err(tern_sdk::Error::InputClosed) => break,
                Err(err) => return Err(format!("Tern session error: {err}")),
            }

            self.drain_acp_events();
            self.drain_bg_events();

            if self.dirty {
                if had_user_input || self.last_render_at.elapsed() >= self.min_frame_interval {
                    self.render_now(false);
                }
            } else if self.state.busy
                && self.state.turn_stream_chars > 0
                && self.last_rendered_stream_rate.is_none()
                && self
                    .state
                    .turn_first_chunk_at
                    .is_some_and(|first_ms| now_ms().saturating_sub(first_ms) >= 400)
            {
                self.render_now(false);
            }
        }
        Ok(())
    }

    fn shutdown(&mut self) {
        if self.user_requested_quit
            && let Some(pane_id) = self.pane_id.as_deref()
        {
            let _ = self.pane_sessions.mark_clean_exit(pane_id, now_ms());
        }
        let _ = self.session.write_raw(DISABLE_PASTE_EVENTS);
        let idle_seq = build_program_status_sequence(&ProgramStatusReport {
            state: ProgramStatusState::Idle,
            kind: None,
            msg: None,
            app: Some("agyx".to_string()),
        });
        let _ = self.session.write_raw(idle_seq.as_bytes());
        let _ = self
            .session
            .write_raw(build_clear_window_title_sequence().as_bytes());
        if let Some(acp) = self.acp.take() {
            acp.shutdown_blocking(self.rt.handle());
        }
        let _ = self.session.close_surface(self.sf, true);
    }

    fn sync_osc_status(&mut self) {
        let perm_title = self.permissions.first().map(|p| {
            p.request
                .tool_call
                .fields
                .title
                .as_deref()
                .unwrap_or("Approval required")
        });
        let elicit_msg = self
            .state
            .follow_up
            .as_ref()
            .map(|f| f.message.as_str())
            .or(match &self.state.panel {
                Some(Panel::ElicitationUrl { message, .. }) => Some(message.as_str()),
                _ => None,
            });
        let report = derive_program_status(
            &self.state,
            ProgramStatusContext {
                permission_title: perm_title,
                elicitation_message: elicit_msg,
                unseen_completion: self.unseen_completion,
            },
        );
        if self.last_osc_status.as_ref() != Some(&report) {
            let seq = build_program_status_sequence(&report);
            let _ = self.session.write_raw(seq.as_bytes());
            self.last_osc_status = Some(report);
        }
        self.sync_window_title();
    }

    fn sync_window_title(&mut self) {
        let sid = self.sessions.active_session_id();
        let conv_rev = self.sessions.conversation().revision();
        if !self.title_meta_dirty
            && self.last_title_conv_rev == conv_rev
            && self.last_title_session_id == sid
        {
            return;
        }
        self.last_title_session_id.clear();
        self.last_title_session_id.push_str(sid);
        self.last_title_conv_rev = conv_rev;
        self.title_meta_dirty = false;

        let workspace_name = self
            .cwd
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("workspace");
        let local_name = self.session_names.get(sid).map(String::as_str);
        let session_title = self.session_titles.get(sid).map(String::as_str);
        let first_user_prompt = self
            .sessions
            .conversation()
            .entries
            .iter()
            .find_map(|entry| match entry {
                TranscriptEntry::Message(m)
                    if m.role == MessageRole::User && !m.text.trim().is_empty() =>
                {
                    Some(m.text.as_str())
                }
                _ => None,
            });
        let title = derive_window_title(WindowTitleContext {
            workspace_name,
            local_name,
            session_title,
            first_user_prompt,
        });
        if self.last_window_title.as_ref() != Some(&title) {
            let seq = build_window_title_sequence(&title);
            if !seq.is_empty() {
                let _ = self.session.write_raw(seq.as_bytes());
            }
            self.last_window_title = Some(title);
        }
    }

    fn notify_attention(&mut self, title: &str, body: &str) {
        if !self.pane_visible {
            let seq = build_attention_sequence(title, Some(body));
            let _ = self.session.write_raw(seq.as_bytes());
            if self.state.user_prefs.notify_on_turn_complete {
                let title_owned = title.to_string();
                let body_owned = body.to_string();
                self.rt.spawn(async move {
                    send_desktop_notification(&title_owned, Some(&body_owned)).await;
                });
            }
        }
    }

    fn current_autocomplete(&self) -> (Vec<Command>, Vec<WorkspaceEntry>) {
        if self.state.autocomplete_dismissed || self.state.panel.is_some() {
            return (Vec::new(), Vec::new());
        }
        let draft = &self.sessions.active().draft;
        if let Some(query) = command_query(&draft.text) {
            let matches = filter_commands(&self.cached_command_catalog, query);
            return (matches, Vec::new());
        }
        if let Some(mention) = at_mention_query(&draft.text, draft.cursor) {
            let matches = filter_workspace_entries(&self.state.workspace_entries, &mention.query, 16);
            return (Vec::new(), matches);
        }
        (Vec::new(), Vec::new())
    }

    fn render_now(&mut self, force_osc: bool) {
        self.warm_attachment_sizes();
        self.ensure_all_image_blobs();
        let (suggestions, at_matches) = self.current_autocomplete();
        let now = now_ms();
        let hud_age_ms = if self.state.busy {
            self.state
                .turn_started_at
                .map(|s| now.saturating_sub(s) as i64)
                .unwrap_or(0)
        } else {
            self.state
                .connect_started_at
                .map(|s| now.saturating_sub(s) as i64)
                .unwrap_or(0)
        };
        let stream_rate = if self.state.busy && self.state.turn_stream_chars > 0 {
            self.state.turn_first_chunk_at.and_then(|start| {
                let dt_ms = now.saturating_sub(start);
                if dt_ms >= 400 {
                    Some((self.state.turn_stream_chars * 1000) / dt_ms)
                } else {
                    None
                }
            })
        } else {
            None
        };

        let st = self.sessions.active();
        let has_attachments = !st.attached_files.is_empty()
            || !st.attached_dirs.is_empty()
            || !st.attached_images.is_empty();
        let budget = has_attachments.then(|| {
            compute_draft_context_budget(DraftBudgetInput {
                draft_text: &st.draft.text,
                attached_files: &st.attached_files,
                attached_dirs: &st.attached_dirs,
                attached_images: &st.attached_images,
                file_sizes: self.size_cache.snapshot(),
                usage: self.state.metadata.usage.as_ref(),
            })
        });

        let mut layout = ResponsiveLayout::compute(self.viewport_cols, self.viewport_rows);
        layout.composer_max_lines = self.state.user_prefs.composer_lines;
        let exe = self.cli.agy.as_deref().unwrap_or("agy");
        let ctx = RenderCtx {
            state: &self.state,
            cwd: &self.cwd,
            executable: exe,
            sandbox_enabled: self.effective_sandbox(),
            agent_name: self.cli.agent_name.as_deref(),
            additional_dirs: self.cli.additional_directories.len(),
            active_session_id: self.sessions.active_session_id(),
            has_agent: self.has_agent,
            capabilities: self.capabilities,
            prompt_capabilities: self.prompt_capabilities,
            entries: &self.sessions.conversation().entries,
            session_state: st,
            session_names: &self.session_names,
            ignored_paths: &self.ignored_paths,
            permissions: &self.permissions,
            suggestions: &suggestions,
            at_matches: &at_matches,
            active_plan: self.sessions.conversation().current_plan(),
            draft_budget: budget.as_ref().filter(|b| b.total_estimated_tokens > 0),
            agent_avatar_blob: self.agent_avatar_blob.as_deref(),
            image_blobs: &self.image_blobs,
            can_annotate_images: self.session.caps().has_feature("annotate"),
            layout,
            now_ms: now,
            hud_age_ms,
            stream_rate,
        };

        let view = render_view(&ctx);
        let _ = self.session.render(self.sf, view);
        self.sync_focus();
        self.last_rendered_stream_rate = stream_rate;
        self.last_render_at = Instant::now();
        self.dirty = false;
        if force_osc || self.last_osc_status.is_none() {
            self.sync_osc_status();
        } else {
            self.sync_window_title();
        }
    }

    fn desired_focus_target(&self) -> Option<String> {
        match &self.state.panel {
            None => Some(DOCK_DRAFT_ID.to_string()),
            Some(Panel::Rename) => Some(PANEL_RENAME_INPUT_ID.to_string()),
            Some(Panel::Find) => Some(PANEL_FIND_INPUT_ID.to_string()),
            Some(Panel::Sessions) => Some(PANEL_SESSIONS_INPUT_ID.to_string()),
            Some(Panel::Help) => Some(PANEL_HELP_INPUT_ID.to_string()),
            Some(Panel::Config { id }) => {
                let has_filter = self
                    .state
                    .metadata
                    .config_options
                    .iter()
                    .find(|o| o.id.0.as_ref() == id)
                    .is_some_and(|opt| {
                        matches!(opt.kind, SessionConfigKind::Select(_))
                            && config_values(opt).len() > 6
                    });
                has_filter.then(|| PANEL_CONFIG_FILTER_INPUT_ID.to_string())
            }
            Some(Panel::FollowUp) => self.state.follow_up.as_ref().and_then(|fu| {
                let idx = fu.active_field_idx;
                let is_text = fu.fields.get(idx).is_some_and(|f| {
                    matches!(
                        f.kind,
                        QuestionFieldKind::Text { .. }
                            | QuestionFieldKind::Number { .. }
                            | QuestionFieldKind::Integer { .. }
                    )
                });
                is_text.then(|| follow_up_input_id(idx))
            }),
            Some(Panel::Settings)
            | Some(Panel::Usage)
            | Some(Panel::Account)
            | Some(Panel::SwitchAccount)
            | Some(Panel::Permissions)
            | Some(Panel::Keys)
            | Some(Panel::Queue)
            | Some(Panel::Inspect { .. })
            | Some(Panel::ElicitationUrl { .. }) => None,
        }
    }

    fn sync_focus(&mut self) {
        if !self.force_focus_sync {
            return;
        }
        let target = self.desired_focus_target();
        let _ = self.session.focus(self.sf, target.as_deref());
        self.force_focus_sync = false;
    }

    fn drain_acp_events(&mut self) {
        while let Ok(event) = self.acp_rx.try_recv() {
            self.handle_acp_event(event);
            self.dirty = true;
        }
    }

    fn drain_bg_events(&mut self) {
        while let Ok(event) = self.bg_rx.try_recv() {
            match event {
                BgEvent::WorkspaceEntries(entries) => {
                    self.ignored_paths = entries
                        .iter()
                        .filter(|e| e.ignored)
                        .map(|e| e.path.clone())
                        .collect();
                    self.state.workspace_entries = entries;
                }
                BgEvent::FileSize { file_path, size } => {
                    self.size_cache.record(file_path, size);
                }
                BgEvent::UsageReport(res) => {
                    self.state.report_loading = false;
                    match res {
                        Ok(text) => {
                            self.state.set_report_text(text);
                            self.state.panel_error.clear();
                        }
                        Err(err) => {
                            self.state.panel_error = err;
                        }
                    }
                }
                BgEvent::FilePreview(res) => match res {
                    Ok(preview) => {
                        self.open_panel(Panel::Inspect {
                            title: preview.path.clone(),
                            subtitle: Some("Workspace file".to_string()),
                            target: InspectTarget::Text {
                                text: Arc::from(preview.text),
                                truncated: preview.truncated,
                                path: Some(preview.path),
                            },
                        });
                    }
                    Err(err) => self.set_toast(err, None),
                },
                BgEvent::DirPreview(res) => match res {
                    Ok(preview) => {
                        self.open_panel(Panel::Inspect {
                            title: preview.path.clone(),
                            subtitle: Some(format!("{} items", preview.total_count)),
                            target: InspectTarget::Dir {
                                preview: Arc::new(preview),
                            },
                        });
                    }
                    Err(err) => self.set_toast(err, None),
                },
                BgEvent::ExportDone(res) => match res {
                    Ok(rel_path) => self.set_toast(format!("Exported to {rel_path}"), None),
                    Err(err) => self.set_toast(err, None),
                },
                BgEvent::ToastNotice(title, detail) => {
                    self.set_toast(title, detail);
                }
                BgEvent::PromptPrepared {
                    raw_text,
                    prompt_text,
                    images,
                    files,
                    dirs,
                    resources,
                } => {
                    self.dispatch_prepared_prompt(
                        raw_text,
                        prompt_text,
                        images,
                        files,
                        dirs,
                        resources,
                    );
                }
            }
            self.dirty = true;
        }
    }

    fn handle_unrouted_event(&mut self, ev: Event) {
        match ev {
            Event::Resize(r) => {
                if r.cols > 0 {
                    self.viewport_cols = r.cols;
                }
                if let Some(vis) = r.visible {
                    self.pane_visible = vis;
                    if vis {
                        self.unseen_completion = None;
                        self.sync_osc_status();
                    }
                }
                self.dirty = true;
            }
            Event::Visible(v) => {
                self.pane_visible = v.visible;
                if v.visible {
                    self.unseen_completion = None;
                    self.sync_osc_status();
                }
            }
            Event::Theme(_) | Event::Motion(_) => {
                self.dirty = true;
            }
            Event::Error(err) => {
                // Keep diagnostic visible as toast if Tern ever rejects a wire message.
                if !err.msg.is_empty() {
                    self.set_toast("Tern protocol notice", Some(err.msg));
                }
            }
            Event::Gone(_) => {
                // `Event::Gone` also fires when Tern evicts settled child node IDs under its
                // retention budget; only exit when our surface itself is no longer open.
                if !self.session.is_open(self.sf) {
                    self.state.quitting = true;
                }
            }
            _ => {}
        }
    }

    fn handle_acp_event(&mut self, event: AcpEvent) {
        match event {
            AcpEvent::ConnectionStage(stage) => {
                self.state.connection_stage = Some(stage);
            }
            AcpEvent::Authentication(auth) => {
                self.state.authentication = auth;
                self.state.authentication_known = true;
            }
            AcpEvent::Connected {
                session_id,
                restored,
                replayed,
                restore_fallback,
                capabilities,
                prompt_capabilities,
                authentication,
                metadata,
            } => {
                self.has_agent = true;
                self.capabilities = capabilities;
                self.prompt_capabilities = prompt_capabilities;
                self.state.agent_connecting = false;
                self.state.disconnected = false;
                self.state.authentication = authentication;
                self.state.authentication_known = true;
                self.state.metadata = metadata;
                self.cached_command_catalog =
                    command_catalog(&self.state.metadata.available_commands);
                self.state.phase = "Ready".to_string();
                let evicted = self
                    .sessions
                    .switch_session(session_id.clone(), restored && replayed);
                if !evicted.is_empty() {
                    self.prune_unused_image_blobs();
                }
                self.persist_active_pane_session(&session_id);
                if let Ok(Some(name)) = self.session_names_store.get(&session_id) {
                    self.session_names.insert(session_id, name);
                }
                if restored {
                    self.set_toast("Restored previous session", None);
                } else if let Some(reason) = restore_fallback {
                    self.set_toast("Previous session unavailable; started new session", Some(reason));
                }
                self.title_meta_dirty = true;
                self.queue_startup_config(restored);
                self.sync_osc_status();
                self.continue_startup_sequence();
            }
            AcpEvent::SessionChanged(session_id) => {
                if self
                    .pending_steer
                    .as_ref()
                    .is_some_and(|s| s.session_id != session_id)
                {
                    self.pending_steer = None;
                    self.state.steering = false;
                }
                let evicted = self.sessions.switch_session(session_id.clone(), false);
                if !evicted.is_empty() {
                    self.prune_unused_image_blobs();
                }
                self.persist_active_pane_session(&session_id);
                if let Ok(Some(name)) = self.session_names_store.get(&session_id) {
                    self.session_names.insert(session_id, name);
                }
                self.title_meta_dirty = true;
                self.state.phase = "Ready".to_string();
            }
            AcpEvent::Update(notification) => {
                if let SessionUpdate::SessionInfoUpdate(info) = &notification.update {
                    let sid = notification.session_id.0.to_string();
                    match &info.title {
                        MaybeUndefined::Value(raw) => {
                            let trimmed = raw.trim();
                            if trimmed.is_empty() {
                                self.session_titles.remove(&sid);
                            } else {
                                self.session_titles.insert(sid.clone(), trimmed.to_string());
                            }
                            self.title_meta_dirty = true;
                            if let Some(listed) = self
                                .state
                                .listed_sessions
                                .iter_mut()
                                .find(|s| s.session_id.0.as_ref() == sid)
                            {
                                listed.title = (!trimmed.is_empty()).then(|| trimmed.to_string());
                            }
                        }
                        MaybeUndefined::Null => {
                            self.session_titles.remove(&sid);
                            self.title_meta_dirty = true;
                            if let Some(listed) = self
                                .state
                                .listed_sessions
                                .iter_mut()
                                .find(|s| s.session_id.0.as_ref() == sid)
                            {
                                listed.title = None;
                            }
                        }
                        MaybeUndefined::Undefined => {}
                    }
                }
                let now = now_ms();
                let show_timestamps = self.state.user_prefs.show_timestamps;
                let chars = self.sessions.conversation_mut().update_with_lazy_time(
                    &notification.update,
                    now,
                    || show_timestamps.then(clock_time),
                );
                if chars > 0 && self.state.busy {
                    self.state.turn_stream_chars += chars;
                    if self.state.turn_first_chunk_at.is_none() {
                        self.state.turn_first_chunk_at = Some(now);
                    }
                }
            }
            AcpEvent::Metadata(metadata) => {
                self.state.metadata = metadata;
                self.cached_command_catalog =
                    command_catalog(&self.state.metadata.available_commands);
            }
            AcpEvent::Permission(perm) => {
                if self
                    .sessions
                    .active()
                    .session_allow_rules
                    .matches(&perm.request.tool_call, &self.cwd)
                    && let Some(opt_id) = find_server_allow_option_id(&perm.request.options)
                {
                    let call_id = perm.request.tool_call.tool_call_id.0.to_string();
                    if let Some(step) = self.sessions.conversation_mut().get_tool_mut(&call_id) {
                        step.approved = Some(ToolApproval::Always);
                    }
                    if let Some(acp) = &self.acp {
                        acp.answer_permission(&perm.id, Some(&opt_id));
                    }
                    self.sync_osc_status();
                    return;
                }
                let title = perm
                    .request
                    .tool_call
                    .fields
                    .title
                    .clone()
                    .unwrap_or_else(|| "Permission required".to_string());
                let became_front = self.permissions.is_empty();
                self.permissions.push(perm);
                if became_front {
                    self.state.approval_choice = self.default_choice_for_front_permission();
                }
                self.sync_osc_status();
                self.notify_attention("Antigravity approval required", &title);
            }
            AcpEvent::PermissionClosed(id) => {
                let front_changed = self
                    .permissions
                    .first()
                    .is_some_and(|p| p.id == id);
                self.permissions.retain(|p| p.id != id);
                if front_changed || self.permissions.is_empty() {
                    self.state.approval_choice = self.default_choice_for_front_permission();
                }
                self.sync_osc_status();
            }
            AcpEvent::Elicitation(elicit) => {
                self.active_elicitation_id = Some(elicit.id.clone());
                match parse_elicitation_request(&elicit.request) {
                    ParsedElicitation::Url {
                        title,
                        message,
                        elicitation_id,
                        url,
                    } => {
                        self.notify_attention("Antigravity input required", &message);
                        self.open_panel(Panel::ElicitationUrl {
                            request_id: elicit.id,
                            title,
                            message,
                            url,
                            elicitation_id,
                        });
                    }
                    ParsedElicitation::Form {
                        title,
                        message,
                        fields,
                    } => {
                        self.notify_attention("Antigravity question", &message);
                        self.state.follow_up =
                            Some(FollowUpSessionState::new(elicit.id, title, message, fields));
                        self.open_panel(Panel::FollowUp);
                    }
                    ParsedElicitation::Unsupported => {
                        if let Some(acp) = &self.acp {
                            acp.answer_elicitation(
                                &elicit.id,
                                Some(CreateElicitationResponse::new(ElicitationAction::Decline)),
                            );
                        }
                    }
                }
                self.sync_osc_status();
            }
            AcpEvent::ElicitationComplete(done) => {
                if let Some(Panel::ElicitationUrl {
                    request_id,
                    elicitation_id,
                    ..
                }) = &self.state.panel
                    && elicitation_id == done.elicitation_id.0.as_ref()
                {
                    let req_id = request_id.clone();
                    if let Some(acp) = &self.acp {
                        acp.answer_elicitation(
                            &req_id,
                            Some(CreateElicitationResponse::new(
                                agent_client_protocol::schema::v1::ElicitationAcceptAction::new(),
                            )),
                        );
                    }
                    self.close_panel();
                }
            }
            AcpEvent::ElicitationClosed(id) => {
                if self.active_elicitation_id.as_deref() == Some(id.as_str()) {
                    self.active_elicitation_id = None;
                    if matches!(
                        self.state.panel,
                        Some(Panel::FollowUp | Panel::ElicitationUrl { .. })
                    ) {
                        self.state.follow_up = None;
                        self.close_panel();
                    }
                }
                self.sync_osc_status();
            }
            AcpEvent::PromptFinished { result } => {
                let now = now_ms();
                let was_cancelled = self.state.cancelling;
                self.state.busy = false;
                self.state.cancelling = false;
                self.state.steering = false;
                self.state.turn_started_at = None;
                self.state.turn_stream_chars = 0;
                self.state.turn_first_chunk_at = None;

                let steer = self.pending_steer.take().filter(|s| {
                    s.session_id == self.sessions.active_session_id()
                        && self.has_agent
                        && !self.state.disconnected
                });

                match result {
                    Ok(stop_reason) => {
                        let aborted = was_cancelled || stop_reason == StopReason::Cancelled;
                        self.sessions.conversation_mut().finish_turn(now, aborted);
                        self.state.phase = match stop_reason {
                            StopReason::EndTurn => "Ready".to_string(),
                            StopReason::Cancelled => "Cancelled".to_string(),
                            StopReason::MaxTokens => "Stopped: max tokens".to_string(),
                            StopReason::MaxTurnRequests => "Stopped: max turn requests".to_string(),
                            StopReason::Refusal => "Refused".to_string(),
                            _ => "Ready".to_string(),
                        };
                        if let Some(steer) = steer {
                            self.sync_osc_status();
                            self.prepare_and_send_prompt(
                                steer.payload.text,
                                steer.payload.files,
                                steer.payload.dirs,
                                steer.payload.images,
                            );
                            self.prune_unused_image_blobs();
                            return;
                        }
                        if !self.pane_visible {
                            self.unseen_completion = Some(UnseenCompletion::Done);
                            self.notify_attention("Antigravity finished", &self.state.phase.clone());
                        }
                        self.sync_osc_status();
                        // Automatically drain queued prompts if turn completed normally.
                        if !aborted && !self.sessions.active().queued_prompts.is_empty() {
                            match self.state.user_prefs.queue_delivery {
                                QueueDelivery::BatchAll => self.send_all_queued(),
                                QueueDelivery::OneByOne => self.send_queued_head(),
                            }
                        }
                    }
                    Err(err) => {
                        self.sessions.conversation_mut().finish_turn(now, true);
                        self.sessions
                            .conversation_mut()
                            .notice(err.clone(), true, true, now);
                        self.state.phase = "Prompt failed".to_string();
                        if let Some(steer) = steer {
                            self.sync_osc_status();
                            self.prepare_and_send_prompt(
                                steer.payload.text,
                                steer.payload.files,
                                steer.payload.dirs,
                                steer.payload.images,
                            );
                            self.prune_unused_image_blobs();
                            return;
                        }
                        if !self.pane_visible {
                            self.unseen_completion = Some(UnseenCompletion::Error);
                            self.notify_attention("Antigravity error", &err);
                        }
                        self.sync_osc_status();
                    }
                }
            }
            AcpEvent::ConfigOptionFinished { config_id, result } => {
                self.state.changing_config = false;
                if let Err(err) = result {
                    if self.state.startup_syncing_config {
                        self.sessions.conversation_mut().notice(
                            format!("Could not apply startup option `{config_id}`: {err}"),
                            true,
                            false,
                            now_ms(),
                        );
                    } else {
                        self.state.panel_error = err;
                    }
                } else if !self.state.startup_syncing_config
                    && matches!(self.state.panel, Some(Panel::Config { .. }))
                {
                    self.close_panel();
                }
                if self.state.startup_syncing_config {
                    self.drive_next_startup_config();
                }
                self.sync_osc_status();
            }
            AcpEvent::ListSessionsFinished { cursor, result } => {
                self.state.sessions_loading = false;
                match result {
                    Ok(resp) => {
                        let ids: Vec<String> = resp
                            .sessions
                            .iter()
                            .map(|s| s.session_id.0.to_string())
                            .collect();
                        for (k, v) in self.session_names_store.get_many(&ids) {
                            if let Some(name) = v {
                                self.session_names.insert(k, name);
                            }
                        }
                        for s in &resp.sessions {
                            let sid = s.session_id.0.to_string();
                            if let Some(title) = s
                                .title
                                .as_deref()
                                .map(str::trim)
                                .filter(|t| !t.is_empty())
                            {
                                self.session_titles.insert(sid, title.to_string());
                            }
                        }
                        self.title_meta_dirty = true;
                        if cursor.is_some() {
                            self.state.listed_sessions.extend(resp.sessions);
                        } else {
                            self.state.listed_sessions = resp.sessions;
                            self.state.panel_selection = 0;
                            let listed_ids: HashSet<&str> = self
                                .state
                                .listed_sessions
                                .iter()
                                .map(|s| s.session_id.0.as_ref())
                                .collect();
                            let sessions_ref = &self.sessions;
                            self.session_names.retain(|k, _| {
                                listed_ids.contains(k.as_str())
                                    || sessions_ref.is_retained_session(k)
                            });
                            self.session_titles.retain(|k, _| {
                                listed_ids.contains(k.as_str())
                                    || sessions_ref.is_retained_session(k)
                            });
                        }
                        self.state.next_sessions_cursor = resp.next_cursor;
                        self.state.sessions_loaded_at = now_ms();
                        self.state.panel_error.clear();

                        if self.pending_continue_latest {
                            self.pending_continue_latest = false;
                            if let Some(latest) = self.state.listed_sessions.first() {
                                let target = latest.session_id.0.to_string();
                                self.request_resume_or_load(target);
                            } else {
                                self.run_pending_initial_prompt();
                            }
                        }
                    }
                    Err(err) => {
                        self.state.panel_error = err;
                        if self.pending_continue_latest {
                            self.pending_continue_latest = false;
                            self.run_pending_initial_prompt();
                        }
                    }
                }
            }
            AcpEvent::SessionLifecycleFinished { kind, result } => {
                self.state.session_operation = None;
                match result {
                    Ok(()) => {
                        if matches!(self.state.panel, Some(Panel::Sessions)) {
                            self.close_panel();
                        }
                        self.state.phase = "Ready".to_string();
                        if kind == "new" {
                            self.set_toast("Started new session", None);
                            self.queue_session_mode_default();
                            if !self.startup_config_queue.is_empty() {
                                self.continue_startup_sequence();
                                self.sync_osc_status();
                                return;
                            }
                        } else if matches!(kind, "resume" | "load") && self.reapply_mode_after_resume
                        {
                            self.reapply_mode_after_resume = false;
                            self.queue_session_mode_default();
                            if !self.startup_config_queue.is_empty() {
                                self.continue_startup_sequence();
                                self.sync_osc_status();
                                return;
                            }
                        }
                        self.run_pending_initial_prompt();
                    }
                    Err(err) => {
                        self.reapply_mode_after_resume = false;
                        self.state.panel_error = err.clone();
                        self.sessions
                            .conversation_mut()
                            .notice(err, true, false, now_ms());
                    }
                }
                self.sync_osc_status();
            }
            AcpEvent::LogoutFinished { result } => {
                self.state.auth_busy = false;
                match result {
                    Ok(()) => {
                        self.has_agent = false;
                        self.state.disconnected = true;
                        self.state.phase = "Signed out".to_string();
                        if self.pending_switch_login {
                            self.pending_switch_login = false;
                            self.run_official_login(0);
                        } else {
                            self.set_toast("Logged out of Antigravity", None);
                        }
                    }
                    Err(err) => {
                        self.pending_switch_login = false;
                        self.state.panel_error = err;
                    }
                }
                self.sync_osc_status();
            }
            AcpEvent::Disconnected(msg) => {
                self.has_agent = false;
                self.state.agent_connecting = false;
                self.state.startup_syncing_config = false;
                self.state.connection_stage = None;
                self.state.busy = false;
                self.state.cancelling = false;
                self.state.steering = false;
                if let Some(steer) = self.pending_steer.take()
                    && steer.session_id == self.sessions.active_session_id()
                {
                    self.sessions.enqueue_prompt_front(steer.payload);
                }
                self.state.disconnected = true;
                self.state.phase = msg.clone();
                self.sessions
                    .conversation_mut()
                    .notice(msg, true, false, now_ms());
                self.sync_osc_status();
            }
        }
    }

    fn queue_startup_config(&mut self, restored_session: bool) {
        self.startup_config_queue.clear();
        let options = &self.state.metadata.config_options;

        if let Some(model_q) = &self.cli.model
            && let Some(opt) = find_model_option(options)
            && let Some(val) = resolve_config_choice(opt, model_q)
        {
            let cur = match &opt.kind {
                SessionConfigKind::Select(s) => s.current_value.0.as_ref(),
                _ => "",
            };
            if cur != val {
                self.startup_config_queue.push_back((
                    opt.id.0.to_string(),
                    SessionConfigOptionValue::value_id(SessionConfigValueId::new(val)),
                ));
            }
        }

        if let Some(think_q) = &self.cli.thinking
            && let Some(opt) = find_thinking_option(options)
            && let Some(val) = resolve_config_choice(opt, think_q)
        {
            let cur = match &opt.kind {
                SessionConfigKind::Select(s) => s.current_value.0.as_ref(),
                _ => "",
            };
            if cur != val {
                self.startup_config_queue.push_back((
                    opt.id.0.to_string(),
                    SessionConfigOptionValue::value_id(SessionConfigValueId::new(val)),
                ));
            }
        }

        // Apply --mode / preferred mode if explicitly requested, OR default to `auto` on fresh sessions.
        let desired_mode = if restored_session {
            self.cli.mode.as_deref()
        } else {
            Some(self.desired_mode())
        };
        if let Some(desired_mode) = desired_mode
            && let Some(opt) = find_mode_option(options)
            && let Some(val) = resolve_config_choice(opt, desired_mode)
        {
            let cur = match &opt.kind {
                SessionConfigKind::Select(s) => s.current_value.0.as_ref(),
                _ => "",
            };
            if cur != val {
                self.startup_config_queue.push_back((
                    opt.id.0.to_string(),
                    SessionConfigOptionValue::value_id(SessionConfigValueId::new(val)),
                ));
            }
        }
    }

    fn desired_mode(&self) -> &str {
        self.preferred_mode.as_deref().unwrap_or(DEFAULT_MODE_ID)
    }

    fn queue_session_mode_default(&mut self) {
        self.startup_config_queue.clear();
        let desired_mode = self.desired_mode().to_string();
        if let Some(opt) = find_mode_option(&self.state.metadata.config_options)
            && let Some(val) = resolve_config_choice(opt, &desired_mode)
        {
            let cur = match &opt.kind {
                SessionConfigKind::Select(s) => s.current_value.0.as_ref(),
                _ => "",
            };
            if cur != val {
                self.startup_config_queue.push_back((
                    opt.id.0.to_string(),
                    SessionConfigOptionValue::value_id(SessionConfigValueId::new(val)),
                ));
            }
        }
    }

    fn default_choice_for_front_permission(&self) -> usize {
        self.permissions.first().map_or(0, |p| {
            let choices = build_approval_choices(&p.request, &self.cwd);
            default_approval_choice_index(&choices)
        })
    }

    fn continue_startup_sequence(&mut self) {
        if !self.startup_config_queue.is_empty() {
            self.state.startup_syncing_config = true;
            self.state.connection_stage = Some(crate::acp::ConnectionStage::SyncingConfig);
            self.drive_next_startup_config();
            return;
        }
        self.finish_startup_sequence();
    }

    fn drive_next_startup_config(&mut self) {
        if let Some((config_id, value)) = self.startup_config_queue.pop_front()
            && let Some(acp) = &self.acp
        {
            self.state.changing_config = true;
            acp.set_config_option(config_id, value);
            return;
        }
        self.state.startup_syncing_config = false;
        self.state.connection_stage = None;
        self.finish_startup_sequence();
    }

    fn finish_startup_sequence(&mut self) {
        if self.pending_continue_latest
            && self.capabilities.list_sessions
            && let Some(acp) = &self.acp
        {
            self.state.sessions_loading = true;
            acp.list_sessions(None, false);
            return;
        }
        self.pending_continue_latest = false;
        self.run_pending_initial_prompt();
    }

    fn run_pending_initial_prompt(&mut self) {
        if let Some(prompt) = self.pending_initial_prompt.take()
            && !prompt.trim().is_empty()
        {
            self.sessions.active_mut().draft = Draft {
                cursor: utf16_len(&prompt),
                text: prompt,
                anchor: None,
            };
            self.submit_current_draft();
        }
    }

    fn request_resume_or_load(&mut self, session_id: String) {
        let Some(acp) = &self.acp else {
            return;
        };
        if self.capabilities.load_session {
            self.state.session_operation = Some("Loading session".to_string());
            acp.load_session(session_id);
        } else if self.capabilities.resume_session {
            self.state.session_operation = Some("Resuming session".to_string());
            acp.resume_session(session_id);
        }
        self.sync_osc_status();
    }

    fn open_panel(&mut self, panel: Panel) {
        let draft = match &panel {
            Panel::Rename => {
                let existing = self
                    .session_names
                    .get(self.sessions.active_session_id())
                    .cloned()
                    .unwrap_or_default();
                Draft {
                    cursor: utf16_len(&existing),
                    text: existing,
                    anchor: None,
                }
            }
            _ => Draft::default(),
        };
        self.state.panel = Some(panel);
        self.state.panel_draft = draft;
        self.state.panel_selection = 0;
        self.state.panel_error.clear();
        self.state.autocomplete_dismissed = true;
        self.force_focus_sync = true;
        self.dirty = true;
    }

    fn close_panel(&mut self) {
        if self.state.settings_child_panel && !matches!(self.state.panel, Some(Panel::Settings)) {
            self.state.settings_child_panel = false;
            self.open_panel(Panel::Settings);
            return;
        }
        self.state.panel = None;
        self.state.panel_error.clear();
        self.state.settings_child_panel = false;
        self.force_focus_sync = true;
        self.dirty = true;
    }

    fn build_panel_render_ctx(&self) -> RenderCtx<'_> {
        let mut layout = ResponsiveLayout::compute(self.viewport_cols, self.viewport_rows);
        layout.composer_max_lines = self.state.user_prefs.composer_lines;
        RenderCtx {
            state: &self.state,
            cwd: &self.cwd,
            executable: self.cli.agy.as_deref().unwrap_or("agy"),
            sandbox_enabled: self.effective_sandbox(),
            agent_name: self.cli.agent_name.as_deref(),
            additional_dirs: self.cli.additional_directories.len(),
            active_session_id: self.sessions.active_session_id(),
            has_agent: self.has_agent,
            capabilities: self.capabilities,
            prompt_capabilities: self.prompt_capabilities,
            entries: &self.sessions.conversation().entries,
            session_state: self.sessions.active(),
            session_names: &self.session_names,
            ignored_paths: &self.ignored_paths,
            permissions: &self.permissions,
            suggestions: &[],
            at_matches: &[],
            active_plan: self.sessions.conversation().current_plan(),
            draft_budget: None,
            agent_avatar_blob: self.agent_avatar_blob.as_deref(),
            image_blobs: &self.image_blobs,
            can_annotate_images: self.session.caps().has_feature("annotate"),
            layout,
            now_ms: now_ms(),
            hud_age_ms: 0,
            stream_rate: None,
        }
    }

    fn scroll_overlay(&mut self, key: &Key) -> bool {
        let by = match key.name.as_str() {
            "up" => ScrollBy::LineUp,
            "down" => ScrollBy::LineDown,
            "page_up" => ScrollBy::PageUp,
            "page_down" => ScrollBy::PageDown,
            "home" => ScrollBy::Start,
            "end" => ScrollBy::End,
            _ => return false,
        };
        let _ = self
            .session
            .scroll(self.sf, "layer.panel.overlay-scroll", by);
        true
    }

    fn handle_key(&mut self, key: Key) {
        self.state.toast = None;

        // Global Ctrl+Q / Cmd+Q quits cleanly; Ctrl+C cancels active turn or exits.
        if key.is("ctrl+q") || key.is("meta+q") {
            self.user_requested_quit = true;
            self.state.quitting = true;
            self.dirty = true;
            return;
        }
        if key.is("ctrl+c") {
            if self.state.busy {
                self.cancel_active_turn();
            } else {
                self.user_requested_quit = true;
                self.state.quitting = true;
            }
            self.dirty = true;
            return;
        }

        // Active permission prompt takes priority on Tab / Shift+Tab / Ctrl+Y / Ctrl+N.
        // Defaults to Always allow (session) when server only offers AllowOnce.
        // Enter NEVER approves a permission prompt!
        if !self.permissions.is_empty() && self.state.panel.is_none() {
            let choices = build_approval_choices(&self.permissions[0].request, &self.cwd);
            if key.is("tab") && !choices.is_empty() {
                self.state.approval_choice = (self.state.approval_choice + 1) % choices.len();
                self.dirty = true;
                return;
            }
            if key.is("shift+tab") && !choices.is_empty() {
                self.state.approval_choice =
                    (self.state.approval_choice + choices.len() - 1) % choices.len();
                self.dirty = true;
                return;
            }
            if key.is("ctrl+y") {
                let req_id = self.permissions[0].id.clone();
                let selected = choices
                    .get(self.state.approval_choice)
                    .filter(|c| c.is_allow)
                    .or_else(|| {
                        choices
                            .get(default_approval_choice_index(&choices))
                            .filter(|c| c.is_allow)
                    })
                    .or_else(|| choices.iter().find(|c| c.is_allow));
                if let Some(choice) = selected {
                    match &choice.action {
                        ApprovalAction::ServerOption { option_id, .. } => {
                            self.answer_permission(&req_id, Some(option_id.clone()), Vec::new());
                        }
                        ApprovalAction::AllowAndRemember { option_id, rules } => {
                            self.answer_permission(
                                &req_id,
                                Some(option_id.clone()),
                                rules.clone(),
                            );
                        }
                        ApprovalAction::Cancel => {
                            self.answer_permission(&req_id, None, Vec::new());
                        }
                    }
                }
                return;
            }
            if key.is("ctrl+n") {
                let req_id = self.permissions[0].id.clone();
                let deny_opt = choices
                    .get(self.state.approval_choice)
                    .filter(|c| !c.is_allow)
                    .and_then(|c| match &c.action {
                        ApprovalAction::ServerOption { option_id, .. } => Some(option_id.clone()),
                        _ => None,
                    })
                    .or_else(|| find_server_reject_option_id(&self.permissions[0].request.options));
                self.answer_permission(&req_id, deny_opt, Vec::new());
                return;
            }
            if key.is("enter") {
                // Explicitly swallow bare Enter during permission approval.
                return;
            }
        }

        // Panel keyboard routing.
        if self.state.panel.is_some() {
            self.handle_panel_key(key);
            return;
        }

        // Composer autocomplete keyboard routing (`/` or `@`).
        let (suggestions, at_matches) = self.current_autocomplete();
        if !suggestions.is_empty() {
            if key.is("escape") {
                self.state.autocomplete_dismissed = true;
                let _ = self.session.focus(self.sf, Some(DOCK_DRAFT_ID));
                self.dirty = true;
                return;
            }
            if key.is("up") {
                let len = suggestions.len();
                self.state.command_selection = (self.state.command_selection + len - 1) % len;
                self.dirty = true;
                return;
            }
            if key.is("down") {
                self.state.command_selection =
                    (self.state.command_selection + 1) % suggestions.len();
                self.dirty = true;
                return;
            }
            if key.is("tab") {
                let idx = self
                    .state
                    .command_selection
                    .min(suggestions.len().saturating_sub(1));
                let cmd = suggestions[idx].clone();
                self.complete_command(cmd);
                return;
            }
            if key.is("enter") {
                let idx = self
                    .state
                    .command_selection
                    .min(suggestions.len().saturating_sub(1));
                let cmd = suggestions[idx].clone();
                self.choose_command(cmd);
                return;
            }
        } else if !at_matches.is_empty() {
            if key.is("escape") {
                self.state.autocomplete_dismissed = true;
                let _ = self.session.focus(self.sf, Some(DOCK_DRAFT_ID));
                self.dirty = true;
                return;
            }
            if key.is("up") {
                let len = at_matches.len();
                self.state.file_selection = (self.state.file_selection + len - 1) % len;
                self.dirty = true;
                return;
            }
            if key.is("down") {
                self.state.file_selection = (self.state.file_selection + 1) % at_matches.len();
                self.dirty = true;
                return;
            }
            if key.is("tab") {
                let idx = self
                    .state
                    .file_selection
                    .min(at_matches.len().saturating_sub(1));
                let entry = at_matches[idx].clone();
                if entry.kind == WorkspaceEntryKind::Dir {
                    let draft = self.sessions.active().draft.clone();
                    if let Some(mention) = at_mention_query(&draft.text, draft.cursor) {
                        let next = drill_down_at_mention(&draft, &mention, &entry.path);
                        self.sessions.record_undo(draft, &next);
                        self.sessions.active_mut().draft = next;
                        self.state.file_selection = 0;
                        self.dirty = true;
                        return;
                    }
                }
                self.attach_workspace_entry(entry);
                return;
            }
            if key.is("enter") {
                let idx = self
                    .state
                    .file_selection
                    .min(at_matches.len().saturating_sub(1));
                let entry = at_matches[idx].clone();
                self.attach_workspace_entry(entry);
                return;
            }
        }

        // Standard composer shortcuts.
        if key.is("escape") {
            if self.state.busy {
                self.cancel_active_turn();
            } else if !self.sessions.active().draft.text.is_empty() {
                let prev = self.sessions.active().draft.clone();
                let next = Draft::default();
                self.sessions.record_undo(prev, &next);
                self.sessions.active_mut().draft = next;
                self.dirty = true;
            }
            return;
        }
        if key.is("ctrl+f") {
            self.open_panel(Panel::Find);
            return;
        }
        if key.is("ctrl+z") {
            if self.sessions.apply_undo().is_some() {
                self.dirty = true;
            }
            return;
        }
        if key.is("ctrl+v") || key.is("alt+v") {
            self.paste_from_clipboard();
            return;
        }
        if key.name == "paste" {
            if let Some(pasted) = key.text.as_deref() {
                if let Some(img_path) = resolve_pasted_image_path(&self.cwd, pasted) {
                    self.attach_image_path(&img_path);
                    return;
                }
                let prev = self.sessions.active().draft.clone();
                let res = draft_key(&prev, &key, Some(self.viewport_cols as usize));
                if res.draft != prev {
                    self.sessions.record_undo(prev, &res.draft);
                    self.sessions.active_mut().draft = res.draft;
                    self.state.autocomplete_dismissed = false;
                    self.dirty = true;
                }
            }
            return;
        }
        if key.is("alt+enter") || key.is("ctrl+enter") || key.is("meta+enter") {
            self.steer_current_draft();
            return;
        }
        if key.is("enter") {
            self.submit_current_draft();
            return;
        }

        // Prompt history on Up/Down only when cursor is on the first/last visual row.
        if key.is("up") || key.is("down") {
            let draft = &self.sessions.active().draft;
            let wrap = Some(self.viewport_cols as usize);
            let at_edge = if key.is("up") {
                is_cursor_on_first_row(&draft.text, draft.cursor, wrap)
            } else {
                is_cursor_on_last_row(&draft.text, draft.cursor, wrap)
            };
            if at_edge {
                let dir = if key.is("up") { -1 } else { 1 };
                if self.sessions.step_active_prompt_history(dir) {
                    self.dirty = true;
                    return;
                }
            }
        }

        // Fallback editor keystroke processing (Shift+Enter newline, readline shortcuts, typing).
        let prev = self.sessions.active().draft.clone();
        let res = draft_key(&prev, &key, Some(self.viewport_cols as usize));
        if res.send {
            self.submit_current_draft();
        } else if res.draft != prev {
            self.sessions.record_undo(prev, &res.draft);
            self.sessions.active_mut().draft = res.draft;
            self.state.autocomplete_dismissed = false;
            self.state.command_selection = 0;
            self.state.file_selection = 0;
            self.dirty = true;
        }
    }

    fn handle_panel_key(&mut self, key: Key) {
        if key.is("escape") {
            match &self.state.panel {
                Some(Panel::FollowUp) => {
                    self.handle_msg(Msg::FollowUpCancel);
                }
                Some(Panel::ElicitationUrl { request_id, .. }) => {
                    let id = request_id.clone();
                    self.handle_msg(Msg::ElicitationUrlCancel { request_id: id });
                }
                _ => self.close_panel(),
            }
            return;
        }

        let panel = match &self.state.panel {
            Some(p) => p.clone(),
            None => return,
        };

        match panel {
            Panel::Config { id } => {
                let opt = self
                    .state
                    .metadata
                    .config_options
                    .iter()
                    .find(|o| o.id.0.as_ref() == id)
                    .cloned();
                let Some(opt) = opt else {
                    return;
                };
                let values = config_values(&opt);
                let needle = self.state.panel_draft.text.trim().to_ascii_lowercase();
                let filtered: Vec<_> = values
                    .into_iter()
                    .filter(|v| {
                        needle.is_empty()
                            || v.name.to_ascii_lowercase().contains(&needle)
                            || v.value.0.to_ascii_lowercase().contains(&needle)
                    })
                    .collect();
                if key.is("up") && !filtered.is_empty() {
                    let len = filtered.len();
                    self.state.panel_selection = (self.state.panel_selection + len - 1) % len;
                    self.dirty = true;
                } else if key.is("down") && !filtered.is_empty() {
                    self.state.panel_selection = (self.state.panel_selection + 1) % filtered.len();
                    self.dirty = true;
                } else if key.is("enter") && !filtered.is_empty() {
                    let idx = self.state.panel_selection.min(filtered.len() - 1);
                    let val = filtered[idx].value.0.to_string();
                    self.handle_msg(Msg::SelectConfigValue {
                        config_id: id,
                        value: val,
                    });
                } else {
                    let res = draft_key(&self.state.panel_draft, &key, None);
                    if res.draft != self.state.panel_draft {
                        self.state.panel_draft = res.draft;
                        self.state.panel_selection = 0;
                        self.dirty = true;
                    }
                }
            }
            Panel::Sessions => {
                let needle = self.state.panel_draft.text.trim().to_ascii_lowercase();
                let filtered: Vec<String> = self
                    .state
                    .listed_sessions
                    .iter()
                    .filter(|s| {
                        let sid = s.session_id.0.as_ref();
                        let custom = self.session_names.get(sid).map(String::as_str).unwrap_or("");
                        let title = s.title.as_deref().unwrap_or("");
                        needle.is_empty()
                            || sid.to_ascii_lowercase().contains(&needle)
                            || custom.to_ascii_lowercase().contains(&needle)
                            || title.to_ascii_lowercase().contains(&needle)
                    })
                    .map(|s| s.session_id.0.to_string())
                    .collect();
                if key.is("up") && !filtered.is_empty() {
                    let len = filtered.len();
                    self.state.panel_selection = (self.state.panel_selection + len - 1) % len;
                    self.dirty = true;
                } else if key.is("down") && !filtered.is_empty() {
                    self.state.panel_selection = (self.state.panel_selection + 1) % filtered.len();
                    self.dirty = true;
                } else if key.is("enter") && !filtered.is_empty() {
                    let idx = self.state.panel_selection.min(filtered.len() - 1);
                    self.handle_msg(Msg::SelectSession(filtered[idx].clone()));
                } else {
                    let res = draft_key(&self.state.panel_draft, &key, None);
                    if res.draft != self.state.panel_draft {
                        self.state.panel_draft = res.draft;
                        self.state.panel_selection = 0;
                        self.dirty = true;
                    }
                }
            }
            Panel::Help => {
                let filtered =
                    filter_commands(&self.cached_command_catalog, &self.state.panel_draft.text);
                if key.is("up") && !filtered.is_empty() {
                    let len = filtered.len();
                    self.state.panel_selection = (self.state.panel_selection + len - 1) % len;
                    self.dirty = true;
                } else if key.is("down") && !filtered.is_empty() {
                    self.state.panel_selection = (self.state.panel_selection + 1) % filtered.len();
                    self.dirty = true;
                } else if key.is("enter") && !filtered.is_empty() {
                    let idx = self.state.panel_selection.min(filtered.len() - 1);
                    let cmd = filtered[idx].clone();
                    self.close_panel();
                    self.choose_command(cmd);
                } else {
                    let res = draft_key(&self.state.panel_draft, &key, None);
                    if res.draft != self.state.panel_draft {
                        self.state.panel_draft = res.draft;
                        self.state.panel_selection = 0;
                        self.dirty = true;
                    }
                }
            }
            Panel::Find => {
                let matches = search_transcript(
                    &self.sessions.conversation().entries,
                    &self.state.panel_draft.text,
                    40,
                );
                if key.is("up") && !matches.is_empty() {
                    let len = matches.len();
                    self.state.panel_selection = (self.state.panel_selection + len - 1) % len;
                    self.dirty = true;
                } else if key.is("down") && !matches.is_empty() {
                    self.state.panel_selection = (self.state.panel_selection + 1) % matches.len();
                    self.dirty = true;
                } else if key.is("enter") && !matches.is_empty() {
                    let idx = self.state.panel_selection.min(matches.len() - 1);
                    self.handle_msg(Msg::RevealEntry(matches[idx].entry_id.clone()));
                } else {
                    let res = draft_key(&self.state.panel_draft, &key, None);
                    if res.draft != self.state.panel_draft {
                        self.state.panel_draft = res.draft;
                        self.state.panel_selection = 0;
                        self.dirty = true;
                    }
                }
            }
            Panel::Rename => {
                if key.is("enter") {
                    self.handle_msg(Msg::SubmitRename(None));
                } else {
                    let res = draft_key(&self.state.panel_draft, &key, None);
                    if res.draft != self.state.panel_draft {
                        self.state.panel_draft = res.draft;
                        self.dirty = true;
                    }
                }
            }
            Panel::Settings => {
                self.handle_settings_key(key);
            }
            Panel::Usage => {
                if key.is("left") || key.is("right") {
                    let tabs = ["overview", "details", "raw"];
                    let cur = tabs
                        .iter()
                        .position(|t| *t == self.state.usage_tab)
                        .unwrap_or(0);
                    let next = if key.is("left") {
                        (cur + tabs.len() - 1) % tabs.len()
                    } else {
                        (cur + 1) % tabs.len()
                    };
                    self.handle_msg(Msg::SetUsageTab(tabs[next].to_string()));
                } else if !key.ctrl && !key.alt && !key.meta && key.typed() == Some("1") {
                    self.handle_msg(Msg::SetUsageTab("overview".to_string()));
                } else if !key.ctrl && !key.alt && !key.meta && key.typed() == Some("2") {
                    self.handle_msg(Msg::SetUsageTab("details".to_string()));
                } else if !key.ctrl && !key.alt && !key.meta && key.typed() == Some("3") {
                    self.handle_msg(Msg::SetUsageTab("raw".to_string()));
                } else if key.is("tab") || key.is("shift+tab") {
                    self.state.panel_selection = (self.state.panel_selection + 1) % 2;
                    self.dirty = true;
                } else if key.is("enter") {
                    if self.state.panel_selection.is_multiple_of(2) {
                        if !self.state.report_loading {
                            self.handle_msg(Msg::RefreshUsageReport);
                        }
                    } else {
                        self.close_panel();
                    }
                } else {
                    self.scroll_overlay(&key);
                }
            }
            Panel::Account | Panel::SwitchAccount | Panel::Permissions => {
                if matches!(
                    key.name.as_str(),
                    "page_up" | "page_down" | "home" | "end"
                ) {
                    self.scroll_overlay(&key);
                    return;
                }
                let choices = {
                    let ctx = self.build_panel_render_ctx();
                    match panel {
                        Panel::Account => account_choices(&ctx, false),
                        Panel::SwitchAccount => account_choices(&ctx, true),
                        Panel::Permissions => permissions_choices(&ctx),
                        _ => Vec::new(),
                    }
                };
                if choices.is_empty() {
                    return;
                }
                if key.is("up") || key.is("shift+tab") {
                    let len = choices.len();
                    self.state.panel_selection = (self.state.panel_selection + len - 1) % len;
                    self.dirty = true;
                } else if key.is("down") || key.is("tab") {
                    self.state.panel_selection = (self.state.panel_selection + 1) % choices.len();
                    self.dirty = true;
                } else if key.is("enter") {
                    let idx = self.state.panel_selection.min(choices.len() - 1);
                    if !choices[idx].disabled && !self.state.auth_busy {
                        self.handle_msg(choices[idx].msg.clone());
                    }
                }
            }
            _ => {}
        }
    }

    fn handle_settings_key(&mut self, key: Key) {
        let sections = {
            let ctx = self.build_panel_render_ctx();
            build_settings_sections(&ctx)
        };
        let current_page = if is_prefs_page_id(&self.state.prefs_page) {
            self.state.prefs_page.clone()
        } else {
            "appearance".to_string()
        };

        // Page switching via Tab / Shift+Tab or Alt+1..4.
        if (key.is("tab") || key.is("shift+tab")) && !key.ctrl && !key.meta && !key.alt {
            let idx = PREFS_PAGES
                .iter()
                .position(|(id, _, _)| *id == current_page)
                .unwrap_or(0);
            let next_idx = if key.shift {
                (idx + PREFS_PAGES.len() - 1) % PREFS_PAGES.len()
            } else {
                (idx + 1) % PREFS_PAGES.len()
            };
            let next_page = PREFS_PAGES[next_idx].0.to_string();
            self.state.prefs_page = next_page.clone();
            self.state.panel_draft = Draft::default();
            self.state.prefs_focus = resolve_prefs_focus_row(&sections, &next_page, None, "");
            self.dirty = true;
            return;
        }
        if key.alt
            && !key.ctrl
            && !key.meta
            && let Some(t) = key.text.as_deref()
            && let Some(n) = t.parse::<usize>().ok().filter(|n| (1..=PREFS_PAGES.len()).contains(n))
        {
            let next_page = PREFS_PAGES[n - 1].0.to_string();
            self.state.prefs_page = next_page.clone();
            self.state.panel_draft = Draft::default();
            self.state.prefs_focus = resolve_prefs_focus_row(&sections, &next_page, None, "");
            self.dirty = true;
            return;
        }

        let rows = visible_settings_rows(&sections, &current_page, &self.state.panel_draft.text);
        let current_focus = resolve_prefs_focus_row(
            &sections,
            &current_page,
            self.state.prefs_focus.as_deref(),
            &self.state.panel_draft.text,
        );
        let current_idx = current_focus
            .as_deref()
            .and_then(|f| rows.iter().position(|r| r.id == f))
            .unwrap_or(0);

        if !key.ctrl && !key.meta && !key.alt {
            if (key.is("up") || key.is("down")) && !rows.is_empty() {
                let len = rows.len();
                let next_idx = if key.is("up") {
                    (current_idx + len - 1) % len
                } else {
                    (current_idx + 1) % len
                };
                self.state.prefs_focus = Some(rows[next_idx].id.clone());
                self.dirty = true;
                return;
            }
            if (key.is("home") || key.is("end")) && !rows.is_empty() {
                self.state.prefs_focus = Some(
                    if key.is("home") {
                        rows[0].id.clone()
                    } else {
                        rows[rows.len() - 1].id.clone()
                    },
                );
                self.dirty = true;
                return;
            }
            if (key.is("page_up") || key.is("page_down")) && !rows.is_empty() {
                let next_idx = if key.is("page_up") {
                    current_idx.saturating_sub(5)
                } else {
                    (current_idx + 5).min(rows.len() - 1)
                };
                self.state.prefs_focus = Some(rows[next_idx].id.clone());
                self.dirty = true;
                return;
            }
            if key.is("left") || key.is("right") {
                let dir: isize = if key.is("left") { -1 } else { 1 };
                if let Some(row) = rows.get(current_idx)
                    && let Some(ctrl) = &row.control
                {
                    if let Some(reason) = &row.disabled {
                        self.set_toast(reason.clone(), None);
                        return;
                    }
                    match ctrl {
                        tern_sdk::ui::Control::Switch { on } => {
                            let target = dir > 0;
                            if target != *on {
                                let row_id = row.id.clone();
                                self.apply_pref_change(
                                    &row_id,
                                    None,
                                    &serde_json::Value::Bool(target),
                                    Some(target),
                                    None,
                                );
                            }
                            return;
                        }
                        tern_sdk::ui::Control::Choice { value, options, .. }
                            if !options.is_empty() =>
                        {
                            let cur = options.iter().position(|o| &o.value == value).unwrap_or(0);
                            let len = options.len() as isize;
                            let next = ((cur as isize + dir).rem_euclid(len)) as usize;
                            let next_val = options[next].value.clone();
                            let row_id = row.id.clone();
                            self.apply_pref_change(
                                &row_id,
                                None,
                                &serde_json::Value::String(next_val),
                                None,
                                None,
                            );
                            return;
                        }
                        tern_sdk::ui::Control::Action {
                            act: Some(act), ..
                        } if act.starts_with("open-config:") => {
                            let target_id = act.trim_start_matches("open-config:");
                            if let Some(opt) = self
                                .state
                                .metadata
                                .config_options
                                .iter()
                                .find(|o| o.id.0.as_ref() == target_id)
                                .cloned()
                                && let SessionConfigKind::Select(sel) = &opt.kind
                            {
                                let vals = config_values(&opt);
                                if !vals.is_empty() {
                                    let cur = vals
                                        .iter()
                                        .position(|v| v.value.0 == sel.current_value.0)
                                        .unwrap_or(0);
                                    let len = vals.len() as isize;
                                    let next = ((cur as isize + dir).rem_euclid(len)) as usize;
                                    self.handle_msg(Msg::SelectConfigValue {
                                        config_id: target_id.to_string(),
                                        value: vals[next].value.0.to_string(),
                                    });
                                }
                            }
                            return;
                        }
                        _ => {}
                    }
                }
                if self.state.panel_draft.text.is_empty() {
                    let idx = PREFS_PAGES
                        .iter()
                        .position(|(id, _, _)| *id == current_page)
                        .unwrap_or(0);
                    let len = PREFS_PAGES.len() as isize;
                    let next_idx = ((idx as isize + dir).rem_euclid(len)) as usize;
                    let next_page = PREFS_PAGES[next_idx].0.to_string();
                    self.state.prefs_page = next_page.clone();
                    self.state.prefs_focus =
                        resolve_prefs_focus_row(&sections, &next_page, None, "");
                    self.dirty = true;
                }
                return;
            }
            if key.is("enter")
                || ((key.is("space") || key.text.as_deref() == Some(" "))
                    && self.state.panel_draft.text.is_empty())
            {
                if let Some(row) = rows.get(current_idx)
                    && let Some(ctrl) = &row.control
                {
                    if let Some(reason) = &row.disabled {
                        self.set_toast(reason.clone(), None);
                        return;
                    }
                    let row_id = row.id.clone();
                    match ctrl {
                        tern_sdk::ui::Control::Switch { on } => {
                            let target = !*on;
                            self.apply_pref_change(
                                &row_id,
                                None,
                                &serde_json::Value::Bool(target),
                                Some(target),
                                None,
                            );
                        }
                        tern_sdk::ui::Control::Choice { value, options, .. }
                            if !options.is_empty() =>
                        {
                            let cur = options.iter().position(|o| &o.value == value).unwrap_or(0);
                            let next = (cur + 1) % options.len();
                            let next_val = options[next].value.clone();
                            self.apply_pref_change(
                                &row_id,
                                None,
                                &serde_json::Value::String(next_val),
                                None,
                                None,
                            );
                        }
                        tern_sdk::ui::Control::Action { act: Some(act), .. } => {
                            let act = act.clone();
                            self.trigger_prefs_action(&act, None, None);
                        }
                        _ => {}
                    }
                }
                return;
            }
        }

        let res = draft_key(&self.state.panel_draft, &key, None);
        if res.draft != self.state.panel_draft {
            self.state.panel_draft = res.draft;
            self.state.prefs_focus = resolve_prefs_focus_row(
                &sections,
                &current_page,
                self.state.prefs_focus.as_deref(),
                &self.state.panel_draft.text,
            );
            self.dirty = true;
        }
    }

    fn handle_msg(&mut self, msg: Msg) {
        self.dirty = true;
        match msg {
            Msg::FocusDraft => {
                if self.state.panel.is_none() {
                    let _ = self.session.focus(self.sf, Some(DOCK_DRAFT_ID));
                }
            }
            Msg::EditDraft(ed) => {
                if self.state.panel.is_some() {
                    return;
                }
                if !ed.text.is_empty()
                    && let Some(img_path) = resolve_pasted_image_path(&self.cwd, &ed.text)
                {
                    let prev = self.sessions.active().draft.clone();
                    if ed.from != ed.to {
                        let cleared = edit_draft(&prev, ed.from, ed.to, "", ed.from, ed.len);
                        self.sessions.active_mut().draft = cleared;
                    }
                    self.attach_image_path(&img_path);
                    return;
                }
                let prev = self.sessions.active().draft.clone();
                let next = edit_draft(&prev, ed.from, ed.to, &ed.text, ed.cursor, ed.len);
                self.sessions.record_undo(prev, &next);
                self.sessions.active_mut().draft = next;
                self.state.autocomplete_dismissed = false;
                self.state.command_selection = 0;
                self.state.file_selection = 0;
            }
            Msg::UndoDraft => {
                self.sessions.apply_undo();
            }
            Msg::SendDraft => {
                if self.state.panel.is_some() {
                    return;
                }
                let (suggestions, at_matches) = self.current_autocomplete();
                if !suggestions.is_empty() {
                    let idx = self
                        .state
                        .command_selection
                        .min(suggestions.len().saturating_sub(1));
                    self.choose_command(suggestions[idx].clone());
                } else if !at_matches.is_empty() {
                    let idx = self
                        .state
                        .file_selection
                        .min(at_matches.len().saturating_sub(1));
                    self.attach_workspace_entry(at_matches[idx].clone());
                } else {
                    self.submit_current_draft();
                }
            }
            Msg::SteerDraft => {
                if self.state.panel.is_some() {
                    return;
                }
                self.steer_current_draft();
            }
            Msg::StopTurn => {
                self.cancel_active_turn();
            }
            Msg::Reconnect => {
                self.connect_agent();
            }
            Msg::RetryLastPrompt => {
                let retry_payload = {
                    let st = self.sessions.active();
                    if st.last_prompt.is_empty() {
                        None
                    } else {
                        Some((
                            st.last_prompt.clone(),
                            st.last_files.clone(),
                            st.last_dirs.clone(),
                            st.last_images.clone(),
                        ))
                    }
                };
                if let Some((last_prompt, last_files, last_dirs, last_images)) = retry_payload {
                    let active = self.sessions.active_mut();
                    active.draft = Draft {
                        cursor: utf16_len(&last_prompt),
                        text: last_prompt,
                        anchor: None,
                    };
                    active.attached_files = last_files;
                    active.attached_dirs = last_dirs;
                    active.attached_images = last_images;
                    self.submit_current_draft();
                }
            }
            Msg::ChooseCommand(cmd) => {
                self.choose_command(cmd);
            }
            Msg::AttachEntry(entry) => {
                self.attach_workspace_entry(entry);
            }
            Msg::RemoveFile(path) => {
                let token = inline_attachment_token(&path, "file", None);
                let st = self.sessions.active_mut();
                st.attached_files.retain(|p| p != &path);
                st.draft = remove_inline_token(&st.draft, &token);
            }
            Msg::RemoveDir(path) => {
                let token = inline_attachment_token(&path, "dir", None);
                let st = self.sessions.active_mut();
                st.attached_dirs.retain(|p| p != &path);
                st.draft = remove_inline_token(&st.draft, &token);
            }
            Msg::RemoveImage(path) => {
                let st = self.sessions.active_mut();
                let removed_idx = st
                    .attached_images
                    .iter()
                    .enumerate()
                    .find(|(_, img)| img.path == path)
                    .map(|(i, img)| img.index.unwrap_or(i + 1));
                st.attached_images.retain(|img| img.path != path);
                self.image_blobs.remove(&format!("att:{path}"));
                if let Some(idx) = removed_idx {
                    let tok = inline_attachment_token(&path, "image", Some(idx));
                    st.draft = remove_inline_token(&st.draft, &tok);
                }
            }
            Msg::AnnotateImage { path, value } => {
                let updated = self
                    .sessions
                    .active_mut()
                    .attached_images
                    .iter_mut()
                    .find(|img| img.path == path)
                    .and_then(|img| {
                        let bytes = img.apply_annotation(&value)?;
                        Some((bytes, img.mime_type.clone()))
                    });
                if let Some((bytes, mime)) = updated {
                    let key = format!("att:{path}");
                    if let Ok(blob_id) = self.session.blob(bytes, Some(&mime)) {
                        self.image_blobs.insert(key, blob_id);
                    } else {
                        self.image_blobs.remove(&key);
                    }
                }
            }
            Msg::InspectFile(path) => {
                let cwd = self.cwd.clone();
                let tx = self.bg_tx.clone();
                let wake = Arc::clone(&self.wake);
                self.rt.spawn(async move {
                    let res = read_workspace_text_preview(&cwd, &path, 64 * 1024).await;
                    let _ = tx.send(BgEvent::FilePreview(res));
                    (wake)();
                });
            }
            Msg::InspectDir(path) => {
                let cwd = self.cwd.clone();
                let tx = self.bg_tx.clone();
                let wake = Arc::clone(&self.wake);
                self.rt.spawn(async move {
                    let res = list_directory_entries_preview(&cwd, &path, 120).await;
                    let _ = tx.send(BgEvent::DirPreview(res));
                    (wake)();
                });
            }
            Msg::InspectTarget {
                title,
                subtitle,
                target,
            } => {
                self.open_panel(Panel::Inspect {
                    title,
                    subtitle,
                    target,
                });
            }
            Msg::OpenSplit { path, line } => {
                let cwd = self.cwd.clone();
                let tx = self.bg_tx.clone();
                let wake = Arc::clone(&self.wake);
                self.rt.spawn(async move {
                    let res = open_in_tern_split(&cwd, &path, line, "right").await;
                    if !res.ok {
                        let _ = tx.send(BgEvent::ToastNotice(
                            "Could not open split".to_string(),
                            res.error,
                        ));
                        (wake)();
                    }
                });
            }
            Msg::CopyText(text) => {
                let ok = arboard::Clipboard::new()
                    .and_then(|mut cb| cb.set_text(text))
                    .is_ok();
                self.set_toast(
                    if ok { "Copied to clipboard" } else { "Clipboard unavailable" },
                    None,
                );
            }
            Msg::LoadMoreHistory(count) => {
                self.sessions.active_mut().history_visible_count = count;
            }
            Msg::ToggleThought { entry_id, expanded } => {
                self.sessions
                    .active_mut()
                    .thought_fold_overrides
                    .insert(entry_id, expanded);
            }
            Msg::ToggleTool {
                entry_id,
                collapsed,
            } => {
                self.sessions
                    .active_mut()
                    .tool_fold_overrides
                    .insert(entry_id, collapsed);
            }
            Msg::ToggleWorkGroup { group_id, expanded } => {
                self.sessions
                    .active_mut()
                    .work_group_overrides
                    .insert(group_id, expanded);
            }
            Msg::AnswerPermission {
                request_id,
                option_id,
                remember_rules,
            } => {
                self.answer_permission(&request_id, option_id, remember_rules);
            }
            Msg::ClearSessionAllowRules => {
                self.sessions.active_mut().session_allow_rules.clear();
                self.set_toast("Cleared session allow rules", None);
            }
            Msg::SendQueuedHead => {
                self.send_queued_head();
            }
            Msg::SendAllQueued => {
                self.send_all_queued();
                if matches!(self.state.panel, Some(Panel::Queue)) {
                    self.close_panel();
                }
            }
            Msg::SteerQueued(idx) => {
                self.steer_queued(idx);
            }
            Msg::SteerAllQueued => {
                self.steer_all_queued();
            }
            Msg::EditQueued(idx) => {
                self.sessions.pull_queued_at(idx);
                if matches!(self.state.panel, Some(Panel::Queue)) {
                    self.close_panel();
                }
            }
            Msg::DropQueued(idx) => {
                self.sessions.drop_queued_at(idx);
            }
            Msg::MoveQueued { from, to } => {
                self.sessions.move_queued(from, to);
            }
            Msg::OpenPanel(panel) => {
                if matches!(panel, Panel::Sessions) {
                    self.refresh_sessions_list(None);
                }
                self.open_panel(panel);
            }
            Msg::OpenSettingsChild(panel) => {
                self.open_panel(panel);
                self.state.settings_child_panel = true;
            }
            Msg::OpenUsage => {
                self.state.usage_tab = "overview".to_string();
                self.open_panel(Panel::Usage);
                if self.state.report_text.is_empty() && !self.state.report_loading {
                    self.fetch_usage_report();
                }
            }
            Msg::ClosePanel => {
                self.close_panel();
            }
            Msg::FocusPanelInput(id) => {
                let _ = self.session.focus(self.sf, Some(&id));
            }
            Msg::EditPanelDraft(ed) => {
                self.state.panel_draft = edit_draft(
                    &self.state.panel_draft,
                    ed.from,
                    ed.to,
                    &ed.text,
                    ed.cursor,
                    ed.len,
                );
                self.state.panel_selection = 0;
            }
            Msg::SelectConfigValue { config_id, value } => {
                if find_mode_option(&self.state.metadata.config_options)
                    .is_some_and(|m| m.id.0.as_ref() == config_id)
                {
                    self.preferred_mode = Some(value.clone());
                }
                if let Some(acp) = &self.acp {
                    self.state.changing_config = true;
                    self.state.panel_error.clear();
                    acp.set_config_option(
                        config_id,
                        SessionConfigOptionValue::value_id(SessionConfigValueId::new(value)),
                    );
                    self.sync_osc_status();
                }
            }
            Msg::ToggleConfigBool { config_id, value } => {
                if let Some(acp) = &self.acp {
                    self.state.changing_config = true;
                    self.state.panel_error.clear();
                    acp.set_config_option(config_id, SessionConfigOptionValue::boolean(value));
                    self.sync_osc_status();
                }
            }
            Msg::SelectSession(sid) => {
                if sid == self.sessions.active_session_id() {
                    self.close_panel();
                    return;
                }
                self.request_resume_or_load(sid);
            }
            Msg::RefreshSessions => {
                self.refresh_sessions_list(None);
            }
            Msg::LoadMoreSessions => {
                if let Some(cursor) = self.state.next_sessions_cursor.clone() {
                    self.refresh_sessions_list(Some(cursor));
                }
            }
            Msg::StartNewSession => {
                if let Some(acp) = &self.acp {
                    self.state.session_operation = Some("Starting new session".to_string());
                    acp.new_session();
                    self.sync_osc_status();
                }
            }
            Msg::CloseOtherSession(sid) => {
                if let Some(acp) = &self.acp {
                    acp.close_session(sid.clone());
                    self.sessions.delete_session(&sid);
                    self.pane_sessions.remove_session(&sid);
                    self.session_titles.remove(&sid);
                    self.session_names.remove(&sid);
                    self.title_meta_dirty = true;
                    self.prune_unused_image_blobs();
                    self.state
                        .listed_sessions
                        .retain(|s| s.session_id.0.as_ref() != sid);
                }
            }
            Msg::SetUsageTab(tab) => {
                let normalized = match tab.as_str() {
                    "details" => "details",
                    "raw" => "raw",
                    _ => "overview",
                };
                self.state.usage_tab = normalized.to_string();
                if self.state.report_text.is_empty() && !self.state.report_loading {
                    self.fetch_usage_report();
                }
            }
            Msg::RefreshUsageReport => {
                self.fetch_usage_report();
            }
            Msg::SelectPrefsPage(page) => {
                if is_prefs_page_id(&page) {
                    self.state.prefs_page = page;
                    self.state.prefs_focus = None;
                    self.state.panel_draft = Draft::default();
                }
            }
            Msg::ChangePref {
                key,
                name,
                value,
                on,
                checked,
            } => {
                self.apply_pref_change(&key, name.as_deref(), &value, on, checked);
            }
            Msg::PrefsAction { act, item, value } => {
                self.trigger_prefs_action(&act, item.as_deref(), value.as_ref());
            }
            Msg::StartTerminalLogin { method_index } => {
                self.run_official_login(method_index);
            }
            Msg::ConfirmSwitchAccount => {
                self.pending_switch_login = true;
                if let Some(acp) = &self.acp {
                    self.state.auth_busy = true;
                    acp.logout();
                    self.sync_osc_status();
                }
            }
            Msg::SubmitRename(text_override) => {
                let sid = self.sessions.active_session_id().to_string();
                let raw = text_override.unwrap_or_else(|| self.state.panel_draft.text.clone());
                match self.session_names_store.set(&sid, &raw) {
                    Ok(()) => {
                        let trimmed = raw.trim();
                        if !trimmed.is_empty() {
                            self.session_names.insert(sid, trimmed.to_string());
                            self.set_toast("Conversation renamed", None);
                        } else {
                            self.session_names.remove(&sid);
                            self.set_toast("Local name cleared", None);
                        }
                        self.title_meta_dirty = true;
                        self.close_panel();
                    }
                    Err(err) => {
                        self.state.panel_error = err;
                    }
                }
            }
            Msg::RevealEntry(entry_id) => {
                self.close_panel();
                let _ = self
                    .session
                    .reveal(self.sf, &format!("main.{entry_id}"), RevealAt::Nearest);
            }
            Msg::OpenExternalUrl(url) => {
                let tx = self.bg_tx.clone();
                let wake = Arc::clone(&self.wake);
                self.rt.spawn(async move {
                    let res = open_external_url(&url).await;
                    if !res.ok {
                        let _ = tx.send(BgEvent::ToastNotice(
                            "Could not open URL".to_string(),
                            res.error,
                        ));
                        (wake)();
                    }
                });
            }
            Msg::FollowUpSelectField(idx) => {
                if let Some(fu) = &mut self.state.follow_up {
                    fu.active_field_idx = idx;
                    self.force_focus_sync = true;
                }
            }
            Msg::FollowUpChooseOption {
                field,
                value,
                multi,
            } => {
                if let Some(fu) = &mut self.state.follow_up {
                    fu.error = None;
                    if multi {
                        let list = match fu.answers.get_mut(&field) {
                            Some(QuestionAnswerValue::Multi(v)) => v,
                            _ => {
                                fu.answers
                                    .insert(field.clone(), QuestionAnswerValue::Multi(Vec::new()));
                                match fu.answers.get_mut(&field).unwrap() {
                                    QuestionAnswerValue::Multi(v) => v,
                                    _ => unreachable!(),
                                }
                            }
                        };
                        if let Some(pos) = list.iter().position(|v| v == &value) {
                            list.remove(pos);
                        } else {
                            list.push(value);
                        }
                    } else {
                        fu.answers.insert(field, QuestionAnswerValue::Text(value));
                    }
                }
            }
            Msg::FollowUpSetBool { field, value } => {
                if let Some(fu) = &mut self.state.follow_up {
                    fu.error = None;
                    fu.answers.insert(field, QuestionAnswerValue::Bool(value));
                }
            }
            Msg::FollowUpEditText { field, edit } => {
                if let Some(fu) = &mut self.state.follow_up {
                    fu.error = None;
                    let cur_text = match fu.answers.get(&field) {
                        Some(QuestionAnswerValue::Text(s)) => s.clone(),
                        _ => String::new(),
                    };
                    let cur_draft = Draft {
                        cursor: utf16_len(&cur_text),
                        text: cur_text,
                        anchor: None,
                    };
                    let next = edit_draft(
                        &cur_draft,
                        edit.from,
                        edit.to,
                        &edit.text,
                        edit.cursor,
                        edit.len,
                    );
                    fu.answers
                        .insert(field, QuestionAnswerValue::Text(next.text));
                }
            }
            Msg::FollowUpSubmit => {
                if let Some(fu) = self.state.follow_up.clone() {
                    match fu.validate() {
                        Ok(content) => {
                            let req_id = fu.request_id.clone();
                            let summary = fu.summary_items();
                            let title = fu.title.clone();
                            if let Some(acp) = &self.acp {
                                acp.answer_elicitation(
                                    &req_id,
                                    Some(FollowUpSessionState::build_accept_response(content)),
                                );
                            }
                            self.sessions.conversation_mut().record_follow_up_response(
                                title,
                                summary,
                                "Submitted follow-up response".to_string(),
                                now_ms(),
                            );
                            self.state.follow_up = None;
                            self.active_elicitation_id = None;
                            self.close_panel();
                            self.sync_osc_status();
                        }
                        Err((err, idx)) => {
                            if let Some(active_fu) = &mut self.state.follow_up {
                                active_fu.error = Some(err);
                                active_fu.active_field_idx = idx;
                                self.force_focus_sync = true;
                            }
                        }
                    }
                }
            }
            Msg::FollowUpDecline => {
                if let Some(fu) = self.state.follow_up.take() {
                    if let Some(acp) = &self.acp {
                        acp.answer_elicitation(
                            &fu.request_id,
                            Some(CreateElicitationResponse::new(ElicitationAction::Decline)),
                        );
                    }
                    self.active_elicitation_id = None;
                    self.close_panel();
                    self.sync_osc_status();
                }
            }
            Msg::FollowUpCancel => {
                if let Some(fu) = self.state.follow_up.take() {
                    if let Some(acp) = &self.acp {
                        acp.answer_elicitation(&fu.request_id, None);
                    }
                    self.active_elicitation_id = None;
                    self.close_panel();
                    self.sync_osc_status();
                }
            }
            Msg::ElicitationUrlDone { request_id } => {
                if let Some(acp) = &self.acp {
                    acp.answer_elicitation(
                        &request_id,
                        Some(CreateElicitationResponse::new(
                            agent_client_protocol::schema::v1::ElicitationAcceptAction::new(),
                        )),
                    );
                }
                self.active_elicitation_id = None;
                self.close_panel();
                self.sync_osc_status();
            }
            Msg::ElicitationUrlCancel { request_id } => {
                if let Some(acp) = &self.acp {
                    acp.answer_elicitation(&request_id, None);
                }
                self.active_elicitation_id = None;
                self.close_panel();
                self.sync_osc_status();
            }
        }
    }

    fn trigger_prefs_action(
        &mut self,
        act: &str,
        item: Option<&str>,
        value: Option<&serde_json::Value>,
    ) {
        if let Some(config_id) = act.strip_prefix("open-config:") {
            self.handle_msg(Msg::OpenSettingsChild(Panel::Config {
                id: config_id.to_string(),
            }));
            return;
        }
        match act {
            "page" | "nav" | "tab" => {
                let candidate = value
                    .and_then(|v| v.as_str())
                    .or(item);
                if let Some(p) = candidate
                    && is_prefs_page_id(p)
                {
                    self.state.prefs_page = p.to_string();
                    self.state.prefs_focus = None;
                    self.state.panel_draft = Draft::default();
                }
            }
            "open-permissions" => {
                self.handle_msg(Msg::OpenSettingsChild(Panel::Permissions));
            }
            "open-account" => {
                self.handle_msg(Msg::OpenSettingsChild(Panel::Account));
            }
            "reset-prefs" | "reset-all" => {
                let prev_sandbox = self.effective_sandbox();
                self.state.user_prefs = UserPrefs::default();
                self.min_frame_interval =
                    Duration::from_millis(1000 / self.state.user_prefs.max_fps.clamp(5, 60) as u64);
                let _ = self.prefs_store.save(&self.state.user_prefs);
                if prev_sandbox != self.effective_sandbox()
                    && self.cli.sandbox.is_none()
                    && !self.state.busy
                {
                    let sid = self.sessions.active_session_id().to_string();
                    if !sid.is_empty()
                        && (self.capabilities.resume_session || self.capabilities.load_session)
                    {
                        self.startup_initial_session_id = Some(sid);
                        self.reapply_mode_after_resume = true;
                    }
                    self.set_toast(
                        "Local UI preferences restored to defaults; reconnecting...",
                        None,
                    );
                    self.connect_agent();
                } else {
                    self.set_toast("Local UI preferences restored to defaults", None);
                }
            }
            "clear-remembered-model" => {
                self.state.user_prefs.last_model = None;
                self.state.user_prefs.last_thinking = None;
                let _ = self.prefs_store.save(&self.state.user_prefs);
                self.set_toast(
                    "Remembered model cleared",
                    Some(format!(
                        "Default for new sessions: {DEFAULT_MODEL_ID} ({DEFAULT_THINKING_ID})"
                    )),
                );
            }
            "reset" | "reset-row" => {
                let row_id = item.or_else(|| value.and_then(|v| v.as_str()));
                if let Some(id) = row_id {
                    if id == "clearRememberedModel" {
                        self.trigger_prefs_action("clear-remembered-model", None, None);
                        return;
                    }
                    let d = UserPrefs::default();
                    let p = &mut self.state.user_prefs;
                    let matched = match id {
                        "diffMode" => {
                            p.diff_mode = d.diff_mode;
                            true
                        }
                        "toolDisplay" => {
                            p.tool_display = d.tool_display;
                            true
                        }
                        "thoughtExpanded" => {
                            p.thought_expanded = d.thought_expanded;
                            true
                        }
                        "transcriptDensity" => {
                            p.transcript_density = d.transcript_density;
                            true
                        }
                        "showTimestamps" => {
                            p.show_timestamps = d.show_timestamps;
                            true
                        }
                        "autoPreviewMedia" => {
                            p.auto_preview_media = d.auto_preview_media;
                            true
                        }
                        "notifyOnTurnComplete" => {
                            p.notify_on_turn_complete = d.notify_on_turn_complete;
                            true
                        }
                        "composerLines" => {
                            p.composer_lines = d.composer_lines;
                            true
                        }
                        "maxFps" => {
                            p.max_fps = d.max_fps;
                            self.min_frame_interval =
                                Duration::from_millis(1000 / p.max_fps.clamp(5, 60) as u64);
                            true
                        }
                        "motion" => {
                            p.motion = d.motion;
                            true
                        }
                        "showKeyLegend" => {
                            p.show_key_legend = d.show_key_legend;
                            true
                        }
                        "rememberModel" => {
                            p.remember_model = d.remember_model;
                            true
                        }
                        _ => false,
                    };
                    if matched {
                        let _ = self.prefs_store.save(&self.state.user_prefs);
                        self.set_toast("Setting restored to default", None);
                    }
                }
            }
            _ => {}
        }
    }

    fn apply_pref_change(
        &mut self,
        key: &str,
        name: Option<&str>,
        value: &serde_json::Value,
        on: Option<bool>,
        checked: Option<bool>,
    ) {
        let effective_key = if !key.is_empty() {
            key
        } else {
            name.unwrap_or("")
        };
        if (effective_key.is_empty() || effective_key == "page" || name == Some("page"))
            && let Some(p) = value.as_str()
            && is_prefs_page_id(p)
        {
            self.state.prefs_page = p.to_string();
            self.state.prefs_focus = None;
            self.state.panel_draft = Draft::default();
            return;
        }
        if effective_key.is_empty() {
            return;
        }
        self.state.prefs_focus = Some(effective_key.to_string());

        let bool_val = on.or(checked).or_else(|| value.as_bool());

        let config_id = effective_key
            .strip_prefix("cfg-")
            .or_else(|| effective_key.strip_prefix("cfg:"))
            .or_else(|| effective_key.strip_prefix("perm-"))
            .or_else(|| effective_key.strip_prefix("perm:"))
            .or_else(|| effective_key.strip_prefix("acp:"));
        if let Some(config_id) = config_id {
            if let Some(acp) = &self.acp {
                if let Some(s) = value.as_str() {
                    if find_mode_option(&self.state.metadata.config_options)
                        .is_some_and(|m| m.id.0.as_ref() == config_id)
                    {
                        self.preferred_mode = Some(s.to_string());
                    }
                    self.state.changing_config = true;
                    acp.set_config_option(
                        config_id.to_string(),
                        SessionConfigOptionValue::value_id(SessionConfigValueId::new(
                            s.to_string(),
                        )),
                    );
                    self.sync_osc_status();
                } else if let Some(b) = bool_val {
                    self.state.changing_config = true;
                    acp.set_config_option(
                        config_id.to_string(),
                        SessionConfigOptionValue::boolean(b),
                    );
                    self.sync_osc_status();
                }
            }
            return;
        }

        let prefs = &mut self.state.user_prefs;
        match effective_key {
            "diffMode" => {
                if let Some(s) = value.as_str() {
                    prefs.diff_mode = match s {
                        "unified" => DiffModePref::Unified,
                        "split" => DiffModePref::Split,
                        _ => DiffModePref::Auto,
                    };
                }
            }
            "toolDisplay" => {
                if let Some(s) = value.as_str() {
                    prefs.tool_display = match s {
                        "expanded" => ToolDisplayPref::Expanded,
                        _ => ToolDisplayPref::Compact,
                    };
                }
            }
            "thoughtExpanded" => {
                if let Some(b) = bool_val {
                    prefs.thought_expanded = b;
                }
            }
            "transcriptDensity" => {
                if let Some(s) = value.as_str() {
                    prefs.transcript_density = match s {
                        "compact" => TranscriptDensity::Compact,
                        _ => TranscriptDensity::Comfortable,
                    };
                }
            }
            "showTimestamps" => {
                if let Some(b) = bool_val {
                    prefs.show_timestamps = b;
                }
            }
            "autoPreviewMedia" => {
                if let Some(b) = bool_val {
                    prefs.auto_preview_media = b;
                }
            }
            "notifyOnTurnComplete" | "notifyOnComplete" => {
                if let Some(b) = bool_val {
                    prefs.notify_on_turn_complete = b;
                }
            }
            "composerLines" => {
                let parsed = value
                    .as_u64()
                    .or_else(|| value.as_str().and_then(|s| s.parse::<u64>().ok()));
                if let Some(n) = parsed
                    && matches!(n, 4 | 6 | 10)
                {
                    prefs.composer_lines = n as u32;
                }
            }
            "maxFps" => {
                let parsed = value
                    .as_u64()
                    .or_else(|| value.as_str().and_then(|s| s.parse::<u64>().ok()));
                if let Some(fps) = parsed
                    && (5..=60).contains(&fps)
                {
                    prefs.max_fps = fps as u32;
                    self.min_frame_interval = Duration::from_millis(1000 / fps);
                }
            }
            "motion" => {
                if let Some(s) = value.as_str() {
                    prefs.motion = match s {
                        "full" => MotionPref::Full,
                        "reduced" | "reduce" => MotionPref::Reduced,
                        _ => MotionPref::Auto,
                    };
                }
            }
            "queueDelivery" => {
                if let Some(s) = value.as_str() {
                    prefs.queue_delivery = match s {
                        "one-by-one" => QueueDelivery::OneByOne,
                        _ => QueueDelivery::BatchAll,
                    };
                }
            }
            "showKeyLegend" => {
                if let Some(b) = bool_val {
                    prefs.show_key_legend = b;
                }
            }
            "rememberModel" => {
                if let Some(b) = bool_val {
                    prefs.remember_model = b;
                }
            }
            "sandbox" => {
                let next = if value.is_null() {
                    UserPrefs::default().sandbox
                } else if let Some(b) = bool_val {
                    b
                } else {
                    prefs.sandbox
                };
                let changed = prefs.sandbox != next;
                prefs.sandbox = next;
                let _ = self.prefs_store.save(&self.state.user_prefs);
                if changed {
                    if self.cli.sandbox.is_some() {
                        self.set_toast(
                            "Sandbox preference saved",
                            Some("CLI --sandbox/--no-sandbox overrides this session".to_string()),
                        );
                    } else if self.state.busy {
                        self.set_toast(
                            "Sandbox preference saved",
                            Some("Will take effect after reconnecting or restarting".to_string()),
                        );
                    } else {
                        let sid = self.sessions.active_session_id().to_string();
                        if !sid.is_empty()
                            && (self.capabilities.resume_session || self.capabilities.load_session)
                        {
                            self.startup_initial_session_id = Some(sid);
                            self.reapply_mode_after_resume = true;
                        }
                        self.set_toast(
                            if next {
                                "Sandbox enabled (--sandbox); reconnecting..."
                            } else {
                                "Sandbox disabled; reconnecting..."
                            },
                            None,
                        );
                        self.connect_agent();
                    }
                }
                return;
            }
            _ => {}
        }
        let _ = self.prefs_store.save(&self.state.user_prefs);
    }

    fn answer_permission(
        &mut self,
        request_id: &str,
        option_id: Option<String>,
        remember_rules: Vec<SessionAllowRule>,
    ) {
        let remembered = !remember_rules.is_empty();
        if remembered {
            self.sessions
                .active_mut()
                .session_allow_rules
                .add_all(remember_rules);
        }
        if let Some(perm) = self.permissions.iter().find(|p| p.id == request_id) {
            let call_id = perm.request.tool_call.tool_call_id.0.to_string();
            let approved = if remembered {
                Some(ToolApproval::Always)
            } else {
                option_id.as_deref().and_then(|opt| {
                    perm.request
                        .options
                        .iter()
                        .find(|o| o.option_id.0.as_ref() == opt)
                        .map(|o| match o.kind {
                            PermissionOptionKind::AllowAlways => ToolApproval::Always,
                            PermissionOptionKind::AllowOnce => ToolApproval::Once,
                            _ => ToolApproval::Denied,
                        })
                })
            };
            if let Some(step) = self.sessions.conversation_mut().get_tool_mut(&call_id) {
                step.approved = approved.or(Some(ToolApproval::Denied));
            }
        }
        if let Some(acp) = &self.acp {
            acp.answer_permission(request_id, option_id.as_deref());
        }
        self.permissions.retain(|p| p.id != request_id);

        if remembered {
            let mut auto_approved: Vec<(String, String, String)> = Vec::new();
            for perm in &self.permissions {
                if self
                    .sessions
                    .active()
                    .session_allow_rules
                    .matches(&perm.request.tool_call, &self.cwd)
                    && let Some(opt_id) = find_server_allow_option_id(&perm.request.options)
                {
                    auto_approved.push((
                        perm.id.clone(),
                        perm.request.tool_call.tool_call_id.0.to_string(),
                        opt_id,
                    ));
                }
            }
            for (pid, call_id, opt_id) in auto_approved {
                if let Some(step) = self.sessions.conversation_mut().get_tool_mut(&call_id) {
                    step.approved = Some(ToolApproval::Always);
                }
                if let Some(acp) = &self.acp {
                    acp.answer_permission(&pid, Some(&opt_id));
                }
                self.permissions.retain(|p| p.id != pid);
            }
            let summary = self.sessions.active().session_allow_rules.summary_label();
            self.set_toast(
                "Session allow rule active",
                Some(format!("{summary} (/permissions to clear)")),
            );
        }

        self.state.approval_choice = self.default_choice_for_front_permission();
        self.sync_osc_status();
        self.dirty = true;
    }

    fn cancel_active_turn(&mut self) {
        if let Some(steer) = self.pending_steer.take() {
            self.state.steering = false;
            if steer.session_id == self.sessions.active_session_id() {
                self.sessions.enqueue_prompt_front(steer.payload);
            }
            self.set_toast("Cancelled steer; prompt kept in queue", None);
        }
        self.request_acp_cancel("Stopping");
    }

    fn request_acp_cancel(&mut self, phase: &str) {
        if !self.state.busy {
            return;
        }
        self.state.phase = phase.to_string();
        if !self.state.cancelling {
            self.state.cancelling = true;
            if let Some(acp) = &self.acp {
                acp.cancel();
            }
        }
        self.sync_osc_status();
        self.dirty = true;
    }

    fn complete_command(&mut self, cmd: Command) {
        let prev = self.sessions.active().draft.clone();
        let text = complete_command_text(&cmd.name);
        let next = Draft {
            cursor: utf16_len(&text),
            text,
            anchor: None,
        };
        self.sessions.record_undo(prev, &next);
        self.sessions.active_mut().draft = next;
        self.state.autocomplete_dismissed = true;
        self.state.command_selection = 0;
        let _ = self.session.focus(self.sf, Some(DOCK_DRAFT_ID));
        self.dirty = true;
    }

    fn choose_command(&mut self, cmd: Command) {
        if cmd.hint.is_some() && cmd.local.is_none() {
            self.complete_command(cmd);
            return;
        }
        if let Some(local) = cmd.local {
            self.sessions.active_mut().draft = Draft::default();
            self.state.autocomplete_dismissed = true;
            self.execute_local_command(local, "");
            return;
        }
        let text = format!("/{}", cmd.name);
        self.sessions.active_mut().draft = Draft {
            cursor: utf16_len(&text),
            text,
            anchor: None,
        };
        self.state.autocomplete_dismissed = true;
        self.submit_current_draft();
    }

    fn execute_local_command(&mut self, cmd: LocalCommand, args: &str) {
        match cmd {
            LocalCommand::Model => {
                if let Some(opt) = find_model_option(&self.state.metadata.config_options).cloned() {
                    if !args.is_empty()
                        && let Some(val) = resolve_config_choice(&opt, args)
                    {
                        self.handle_msg(Msg::SelectConfigValue {
                            config_id: opt.id.0.to_string(),
                            value: val,
                        });
                        return;
                    }
                    self.open_panel(Panel::Config {
                        id: opt.id.0.to_string(),
                    });
                } else {
                    self.set_toast("No model option advertised by ACP", None);
                }
            }
            LocalCommand::Effort => {
                if let Some(opt) =
                    find_thinking_option(&self.state.metadata.config_options).cloned()
                {
                    if !args.is_empty()
                        && let Some(val) = resolve_config_choice(&opt, args)
                    {
                        self.handle_msg(Msg::SelectConfigValue {
                            config_id: opt.id.0.to_string(),
                            value: val,
                        });
                        return;
                    }
                    self.open_panel(Panel::Config {
                        id: opt.id.0.to_string(),
                    });
                } else {
                    self.set_toast("No effort option advertised by ACP", None);
                }
            }
            LocalCommand::Mode => {
                if let Some(opt) = find_mode_option(&self.state.metadata.config_options).cloned() {
                    if !args.is_empty()
                        && let Some(val) = resolve_config_choice(&opt, args)
                    {
                        self.handle_msg(Msg::SelectConfigValue {
                            config_id: opt.id.0.to_string(),
                            value: val,
                        });
                        return;
                    }
                    self.open_panel(Panel::Config {
                        id: opt.id.0.to_string(),
                    });
                } else {
                    self.set_toast("No mode option advertised by ACP", None);
                }
            }
            LocalCommand::Usage => self.handle_msg(Msg::OpenUsage),
            LocalCommand::Account | LocalCommand::Login => self.open_panel(Panel::Account),
            LocalCommand::SwitchAccount => self.open_panel(Panel::SwitchAccount),
            LocalCommand::Settings => self.open_panel(Panel::Settings),
            LocalCommand::Permissions => self.open_panel(Panel::Permissions),
            LocalCommand::Sessions => {
                self.refresh_sessions_list(None);
                self.open_panel(Panel::Sessions);
            }
            LocalCommand::New => self.handle_msg(Msg::StartNewSession),
            LocalCommand::Rename => {
                if !args.is_empty() {
                    self.state.panel_draft = Draft {
                        cursor: utf16_len(args),
                        text: args.to_string(),
                        anchor: None,
                    };
                    self.handle_msg(Msg::SubmitRename(None));
                } else {
                    self.open_panel(Panel::Rename);
                }
            }
            LocalCommand::Find => {
                self.open_panel(Panel::Find);
                if !args.is_empty() {
                    self.state.panel_draft = Draft {
                        cursor: utf16_len(args),
                        text: args.to_string(),
                        anchor: None,
                    };
                }
            }
            LocalCommand::Queue => self.open_panel(Panel::Queue),
            LocalCommand::PasteImage => self.paste_from_clipboard(),
            LocalCommand::Export => {
                self.export_transcript((!args.is_empty()).then_some(args));
            }
            LocalCommand::Expand => {
                let ids: Vec<(String, bool)> = self
                    .sessions
                    .conversation()
                    .entries
                    .iter()
                    .filter_map(|e| match e {
                        TranscriptEntry::Thought(t) => Some((t.id.clone(), true)),
                        TranscriptEntry::Tool(t) => Some((t.id.clone(), false)),
                        _ => None,
                    })
                    .collect();
                let st = self.sessions.active_mut();
                for (id, is_thought) in ids {
                    if is_thought {
                        st.thought_fold_overrides.insert(id, true);
                    } else {
                        st.tool_fold_overrides.insert(id, false);
                    }
                }
                self.set_toast("Expanded all thoughts & tools", None);
            }
            LocalCommand::Collapse => {
                let ids: Vec<(String, bool)> = self
                    .sessions
                    .conversation()
                    .entries
                    .iter()
                    .filter_map(|e| match e {
                        TranscriptEntry::Thought(t) => Some((t.id.clone(), true)),
                        TranscriptEntry::Tool(t) => Some((t.id.clone(), false)),
                        _ => None,
                    })
                    .collect();
                let st = self.sessions.active_mut();
                for (id, is_thought) in ids {
                    if is_thought {
                        st.thought_fold_overrides.insert(id, false);
                    } else {
                        st.tool_fold_overrides.insert(id, true);
                    }
                }
                self.set_toast("Collapsed all thoughts & tools", None);
            }
            LocalCommand::Help => self.open_panel(Panel::Help),
            LocalCommand::Keys => self.open_panel(Panel::Keys),
            LocalCommand::Exit => {
                self.user_requested_quit = true;
                self.state.quitting = true;
            }
        }
        self.dirty = true;
    }

    fn attach_workspace_entry(&mut self, entry: WorkspaceEntry) {
        let draft = self.sessions.active().draft.clone();
        let mention = at_mention_query(&draft.text, draft.cursor);

        if entry.kind == WorkspaceEntryKind::Dir {
            let token = inline_attachment_token(&entry.path, "dir", None);
            let next_draft = match mention {
                Some(m) => replace_at_mention_with_inline_token(&draft, &m, &token),
                None => insert_inline_token_at_cursor(&draft, &token),
            };
            self.sessions.record_undo(draft, &next_draft);
            let st = self.sessions.active_mut();
            st.draft = next_draft;
            if !st.attached_dirs.contains(&entry.path) {
                st.attached_dirs.push(entry.path);
            }
            self.state.autocomplete_dismissed = true;
            self.dirty = true;
            return;
        }

        if image_mime_type(&entry.path).is_some() {
            match read_image_attachment(&self.cwd, &entry.path) {
                Ok(mut loaded) => {
                    let st = self.sessions.active_mut();
                    let idx = next_image_attachment_index(&st.attached_images);
                    loaded.index = Some(idx);
                    let token = inline_attachment_token(&loaded.path, "image", Some(idx));
                    let next_draft = match mention {
                        Some(m) => replace_at_mention_with_inline_token(&draft, &m, &token),
                        None => insert_inline_token_at_cursor(&draft, &token),
                    };
                    let prev = st.draft.clone();
                    st.draft = next_draft.clone();
                    if !st.attached_images.iter().any(|i| i.path == loaded.path) {
                        st.attached_images.push(loaded);
                    }
                    self.sessions.record_undo(prev, &next_draft);
                    self.state.autocomplete_dismissed = true;
                    self.dirty = true;
                }
                Err(err) => self.set_toast(err, None),
            }
            return;
        }

        let token = inline_attachment_token(&entry.path, "file", None);
        let next_draft = match mention {
            Some(m) => replace_at_mention_with_inline_token(&draft, &m, &token),
            None => insert_inline_token_at_cursor(&draft, &token),
        };
        self.sessions.record_undo(draft, &next_draft);
        let st = self.sessions.active_mut();
        st.draft = next_draft;
        if !st.attached_files.contains(&entry.path) {
            st.attached_files.push(entry.path);
        }
        self.state.autocomplete_dismissed = true;
        self.dirty = true;
    }

    fn attach_loaded_image(&mut self, mut loaded: LoadedImageAttachment, toast_prefix: Option<&str>) {
        let draft = self.sessions.active().draft.clone();
        let idx = next_image_attachment_index(&self.sessions.active().attached_images);
        loaded.index = Some(idx);
        let token = inline_attachment_token(&loaded.path, "image", Some(idx));
        let next_draft = insert_inline_token_at_cursor(&draft, &token);
        self.sessions.record_undo(draft, &next_draft);
        let st = self.sessions.active_mut();
        st.draft = next_draft;
        st.attached_images.push(loaded);
        self.state.autocomplete_dismissed = true;
        if let Some(prefix) = toast_prefix {
            self.set_toast(format!("{prefix} #{idx}"), None);
        } else {
            self.dirty = true;
        }
    }

    fn attach_image_path(&mut self, img_path: &str) {
        match read_image_attachment(&self.cwd, img_path) {
            Ok(loaded) => self.attach_loaded_image(loaded, None),
            Err(err) => self.set_toast(err, None),
        }
    }

    fn insert_pasted_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if let Some(panel) = &self.state.panel {
            match panel {
                Panel::Settings
                | Panel::Config { .. }
                | Panel::Sessions
                | Panel::Find
                | Panel::Rename => {
                    let prev = &self.state.panel_draft;
                    let next = edit_draft(
                        prev,
                        prev.cursor,
                        prev.cursor,
                        text,
                        prev.cursor + utf16_len(text),
                        utf16_len(&prev.text),
                    );
                    self.state.panel_draft = next;
                    self.state.panel_selection = 0;
                    self.dirty = true;
                }
                Panel::FollowUp => {
                    if let Some(fu) = &mut self.state.follow_up
                        && let Some(field) = fu.fields.get(fu.active_field_idx)
                    {
                        let name = field.name.clone();
                        let entry = fu
                            .answers
                            .entry(name)
                            .or_insert_with(|| QuestionAnswerValue::Text(String::new()));
                        if let QuestionAnswerValue::Text(cur) = entry {
                            cur.push_str(text);
                            self.dirty = true;
                        }
                    }
                }
                _ => {}
            }
            return;
        }
        let prev = self.sessions.active().draft.clone();
        let next = edit_draft(
            &prev,
            prev.cursor,
            prev.cursor,
            text,
            prev.cursor + utf16_len(text),
            utf16_len(&prev.text),
        );
        self.sessions.record_undo(prev, &next);
        self.sessions.active_mut().draft = next;
        self.state.autocomplete_dismissed = false;
        self.dirty = true;
    }

    fn handle_clipboard_packet(&mut self, payload: &[u8]) {
        let accept_images = self.state.panel.is_none();
        let Some(action) = self.osc_5522.handle_packet(payload, accept_images) else {
            return;
        };
        match action {
            Osc5522Action::WriteRequest(bytes) => {
                let _ = self.session.write_raw(&bytes);
            }
            Osc5522Action::PasteImage { mime, bytes } => {
                match build_pasted_image_attachment(&mime, &bytes) {
                    Ok(loaded) => self.attach_loaded_image(loaded, Some("Attached clipboard image")),
                    Err(err) => self.set_toast(err, None),
                }
            }
            Osc5522Action::PasteUriList(uri_list) => {
                let lines: Vec<&str> = uri_list
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty() && !l.starts_with('#'))
                    .collect();
                let mut attached = false;
                if self.state.panel.is_none() {
                    for line in &lines {
                        if let Some(img_path) = resolve_pasted_image_path(&self.cwd, line) {
                            self.attach_image_path(&img_path);
                            attached = true;
                        }
                    }
                }
                if !attached {
                    self.insert_pasted_text(&lines.join("\n"));
                }
            }
            Osc5522Action::PasteText(text) => {
                if self.state.panel.is_none()
                    && let Some(img_path) = resolve_pasted_image_path(&self.cwd, &text)
                {
                    self.attach_image_path(&img_path);
                    return;
                }
                self.insert_pasted_text(&text);
            }
            Osc5522Action::FallbackLocalClipboard => {
                self.paste_from_clipboard();
            }
            Osc5522Action::PasteError(err) => {
                self.set_toast(err, None);
            }
        }
    }

    fn paste_from_clipboard(&mut self) {
        match read_clipboard_image(&self.cwd) {
            Ok(loaded) => self.attach_loaded_image(loaded, Some("Attached clipboard image")),
            Err(_) => {
                if let Some(text) = read_clipboard_text() {
                    self.insert_pasted_text(&text);
                } else {
                    self.set_toast("Clipboard has no image or text", None);
                }
            }
        }
    }

    fn submit_current_draft(&mut self) {
        let (is_empty, local_cmd) = {
            let st = self.sessions.active();
            let trimmed = st.draft.text.trim();
            let has_attachments = !st.attached_files.is_empty()
                || !st.attached_dirs.is_empty()
                || !st.attached_images.is_empty();
            if trimmed.is_empty() && !has_attachments {
                (true, None)
            } else if trimmed.starts_with('/') && !has_attachments {
                let matched = resolve_command(trimmed, &self.cached_command_catalog)
                    .and_then(|(cmd, args)| cmd.local.map(|local| (local, args)));
                (false, matched)
            } else {
                (false, None)
            }
        };
        if is_empty {
            return;
        }

        // Check local slash commands first.
        if let Some((local, args)) = local_cmd {
            self.sessions.clear_pending_draft_inputs();
            self.prune_unused_image_blobs();
            self.execute_local_command(local, &args);
            return;
        }

        if !self.has_agent || self.state.disconnected {
            self.set_toast("Antigravity is not connected", None);
            return;
        }

        let (text, attached_files, attached_dirs, attached_images) =
            self.sessions.take_pending_draft_inputs();

        // Queue while busy.
        if self.state.busy {
            self.sessions
                .enqueue_prompt(text, attached_files, attached_dirs, attached_images);
            self.set_toast("Queued follow-up prompt", None);
            return;
        }

        self.prepare_and_send_prompt(text, attached_files, attached_dirs, attached_images);
        self.prune_unused_image_blobs();
    }

    fn steer_current_draft(&mut self) {
        if !self.state.busy {
            self.submit_current_draft();
            return;
        }
        let (is_empty, local_cmd) = {
            let st = self.sessions.active();
            let trimmed = st.draft.text.trim();
            let has_attachments = !st.attached_files.is_empty()
                || !st.attached_dirs.is_empty()
                || !st.attached_images.is_empty();
            if trimmed.is_empty() && !has_attachments {
                (true, None)
            } else if trimmed.starts_with('/') && !has_attachments {
                let matched = resolve_command(trimmed, &self.cached_command_catalog)
                    .and_then(|(cmd, args)| cmd.local.map(|local| (local, args)));
                (false, matched)
            } else {
                (false, None)
            }
        };
        if is_empty {
            // If composer is empty while busy and follow-ups are already queued, steer with queue.
            if !self.sessions.active().queued_prompts.is_empty() {
                match self.state.user_prefs.queue_delivery {
                    QueueDelivery::BatchAll => self.steer_all_queued(),
                    QueueDelivery::OneByOne => self.steer_queued(0),
                }
            }
            return;
        }
        if let Some((local, args)) = local_cmd {
            self.sessions.clear_pending_draft_inputs();
            self.prune_unused_image_blobs();
            self.execute_local_command(local, &args);
            return;
        }
        if !self.has_agent || self.state.disconnected {
            self.set_toast("Antigravity is not connected", None);
            return;
        }
        let (text, files, dirs, images) = self.sessions.take_pending_draft_inputs();
        self.trigger_steer(QueuedPrompt {
            id: "steer".to_string(),
            text,
            files,
            dirs,
            images,
        });
    }

    fn trigger_steer(&mut self, payload: QueuedPrompt) {
        if !self.has_agent || self.state.disconnected {
            self.sessions.enqueue_prompt_front(payload);
            self.set_toast("Antigravity is not connected", None);
            return;
        }
        if !self.state.busy {
            self.prepare_and_send_prompt(payload.text, payload.files, payload.dirs, payload.images);
            self.prune_unused_image_blobs();
            return;
        }
        let sid = self.sessions.active_session_id().to_string();
        let merged = match self.pending_steer.take() {
            Some(prev) if prev.session_id == sid => {
                combine_queued_prompts(vec![prev.payload, payload]).unwrap_or_else(|| QueuedPrompt {
                    id: "steer".to_string(),
                    text: String::new(),
                    files: Vec::new(),
                    dirs: Vec::new(),
                    images: Vec::new(),
                })
            }
            _ => payload,
        };
        self.pending_steer = Some(PendingSteer {
            session_id: sid,
            payload: merged,
        });
        self.state.steering = true;
        self.set_toast("Steering — interrupting current turn...", None);
        self.request_acp_cancel("Steering");
    }

    fn send_queued_head(&mut self) {
        if self.state.busy || !self.has_agent || self.state.disconnected {
            return;
        }
        if let Some(item) = self.sessions.drain_next_queued() {
            self.prepare_and_send_prompt(item.text, item.files, item.dirs, item.images);
            self.prune_unused_image_blobs();
        }
    }

    fn send_all_queued(&mut self) {
        if self.state.busy || !self.has_agent || self.state.disconnected {
            return;
        }
        if let Some(item) = self.sessions.drain_all_queued() {
            self.prepare_and_send_prompt(item.text, item.files, item.dirs, item.images);
            self.prune_unused_image_blobs();
        }
    }

    fn steer_queued(&mut self, idx: usize) {
        let Some(item) = self.sessions.drop_queued_at(idx) else {
            return;
        };
        if matches!(self.state.panel, Some(Panel::Queue)) {
            self.close_panel();
        }
        self.trigger_steer(item);
    }

    fn steer_all_queued(&mut self) {
        let Some(item) = self.sessions.drain_all_queued() else {
            return;
        };
        if matches!(self.state.panel, Some(Panel::Queue)) {
            self.close_panel();
        }
        self.trigger_steer(item);
    }

    fn prepare_and_send_prompt(
        &mut self,
        raw_text: String,
        files: Vec<String>,
        dirs: Vec<String>,
        images: Vec<LoadedImageAttachment>,
    ) {
        let prompt_text = format_prompt_with_attachments(&raw_text, &files, &dirs);
        if files.is_empty() && dirs.is_empty() {
            self.dispatch_prepared_prompt(raw_text, prompt_text, images, files, dirs, Vec::new());
            return;
        }
        let cwd = self.cwd.clone();
        let tx = self.bg_tx.clone();
        let wake = Arc::clone(&self.wake);
        self.rt.spawn(async move {
            let (mut resources, _overflow) = load_embedded_resource_attachments(
                &cwd,
                &files,
                DEFAULT_EMBEDDED_RESOURCE_BYTES as usize,
            )
            .await;
            let dir_resources = load_directory_summary_resources(&cwd, &dirs, 80).await;
            resources.extend(dir_resources);
            let _ = tx.send(BgEvent::PromptPrepared {
                raw_text,
                prompt_text,
                images,
                files,
                dirs,
                resources,
            });
            (wake)();
        });
    }

    fn dispatch_prepared_prompt(
        &mut self,
        raw_text: String,
        prompt_text: String,
        images: Vec<LoadedImageAttachment>,
        files: Vec<String>,
        dirs: Vec<String>,
        resources: Vec<crate::files::ResourceAttachment>,
    ) {
        let Some(acp) = &self.acp else {
            return;
        };
        let now = now_ms();
        let time = self.state.user_prefs.show_timestamps.then(clock_time);
        self.sessions
            .conversation_mut()
            .start_prompt(prompt_text.clone(), time, now);
        self.sessions
            .set_retry_payload(raw_text, images.clone(), files, dirs);

        self.state.busy = true;
        self.state.cancelling = false;
        self.state.autocomplete_dismissed = true;
        self.state.phase = "Working".to_string();
        self.state.turn_started_at = Some(now);
        self.state.turn_stream_chars = 0;
        self.state.turn_first_chunk_at = None;
        self.unseen_completion = None;

        let acp_images = if self.prompt_capabilities.image {
            images.iter().map(|i| i.as_acp_image()).collect()
        } else {
            Vec::new()
        };
        let acp_resources = if self.prompt_capabilities.embedded_context {
            resources
        } else {
            Vec::new()
        };
        acp.prompt(prompt_text, acp_images, acp_resources);
        self.sync_osc_status();
        self.dirty = true;
    }

    fn refresh_sessions_list(&mut self, cursor: Option<String>) {
        if let Some(acp) = &self.acp {
            self.state.sessions_loading = true;
            self.state.panel_error.clear();
            acp.list_sessions(cursor, false);
        }
    }

    fn fetch_usage_report(&mut self) {
        self.state.report_loading = true;
        self.state.panel_error.clear();
        let exe = self.cli.agy.clone().unwrap_or_else(|| "agy".to_string());
        let cwd = self.cwd.clone();
        let tx = self.bg_tx.clone();
        let wake = Arc::clone(&self.wake);
        self.rt.spawn(async move {
            let res = read_official_report(&exe, &cwd, OfficialReport::Usage).await;
            let _ = tx.send(BgEvent::UsageReport(res));
            (wake)();
        });
    }

    fn export_transcript(&mut self, requested_name: Option<&str>) {
        let sid = self.sessions.active_session_id();
        let entries = &self.sessions.conversation().entries;
        let is_json = requested_name.is_some_and(|n| n.ends_with(".json"));
        let contents = if is_json {
            export_transcript_json(entries, sid)
        } else {
            export_transcript_markdown(entries, sid)
        };
        let cwd = self.cwd.clone();
        let req = requested_name.map(ToOwned::to_owned);
        let tx = self.bg_tx.clone();
        let wake = Arc::clone(&self.wake);
        self.rt.spawn(async move {
            let res = write_transcript_export(&cwd, &contents, req.as_deref()).await;
            let _ = tx.send(BgEvent::ExportDone(res));
            (wake)();
        });
    }

    fn run_official_login(&mut self, method_index: usize) {
        let method = self
            .state
            .authentication
            .terminal_methods
            .get(method_index)
            .cloned()
            .unwrap_or_else(|| {
                AuthMethodTerminal::new("login", "Official terminal login")
                    .args(vec!["--login".into()])
            });
        if let Some(problem) = terminal_login_problem(&method) {
            self.state.panel_error = problem.to_string();
            return;
        }
        self.state.auth_busy = true;
        self.sync_osc_status();
        self.render_now(true);

        // Suspend Tern surface so official `agy acp --sandbox --login` owns the interactive TTY cleanly.
        let _ = self.session.write_raw(DISABLE_PASTE_EVENTS);
        let _ = self.session.suspend(self.sf);
        let exe = self.cli.agy.as_deref().unwrap_or("agy");
        let result = run_terminal_login(exe, &self.cwd, &method);
        let _ = self.session.resume(self.sf);
        let _ = self.session.write_raw(ENABLE_PASTE_EVENTS);
        self.last_window_title = None;

        self.state.auth_busy = false;
        match result {
            TerminalLoginResult::Success => {
                self.close_panel();
                self.set_toast("Signed in via official agy login; reconnecting...", None);
                self.connect_agent();
            }
            TerminalLoginResult::Cancelled => {
                self.state.panel_error = "Sign-in cancelled.".to_string();
            }
            TerminalLoginResult::Failed(err) => {
                self.state.panel_error = err;
            }
        }
        self.sync_osc_status();
        self.dirty = true;
    }
}
