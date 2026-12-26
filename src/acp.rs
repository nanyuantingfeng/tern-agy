use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::schema::v1::{
    AuthCapabilities, AuthMethod, AuthMethodTerminal, AvailableCommand,
    BooleanConfigOptionCapabilities, CancelNotification, ClientCapabilities,
    ClientSessionCapabilities, CloseSessionRequest, CompactionCapabilities,
    CompleteElicitationNotification, ContentBlock, CreateElicitationRequest,
    CreateElicitationResponse, ElicitationAction, ElicitationCapabilities,
    ElicitationFormCapabilities, ElicitationScope, ElicitationUrlCapabilities, EmbeddedResource,
    EmbeddedResourceResource, FileSystemCapabilities, ImageContent, Implementation,
    InitializeRequest, ListSessionsRequest, ListSessionsResponse, LoadSessionRequest,
    LogoutRequest, Meta, NewSessionRequest, NoticeCapabilities, PermissionOptionId, PromptRequest,
    RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse,
    ResumeSessionRequest, SelectedPermissionOutcome, SessionConfigId, SessionConfigKind,
    SessionConfigOption, SessionConfigOptionCategory, SessionConfigOptionValue,
    SessionConfigOptionsCapabilities, SessionConfigSelectOptions, SessionConfigValueId, SessionId,
    SessionNotification,
    SessionUpdate, SetSessionConfigOptionRequest, StopReason, TextContent, TextResourceContents,
    UsageUpdate,
};
use agent_client_protocol::{Agent, ByteStreams, Client, ConnectionTo, Responder};
use regex::Regex;
use std::sync::LazyLock;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

use crate::files::{ImageAttachment, ResourceAttachment};
use crate::reports::strip_vt_control_chars;

const STARTUP_TIMEOUT: Duration = Duration::from_secs(30);
const SESSION_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const CANCEL_TIMEOUT: Duration = Duration::from_secs(1);
const SHUTDOWN_GRACE: Duration = Duration::from_millis(500);
const TERMINATE_TIMEOUT: Duration = Duration::from_secs(1);
const AUTH_HELP: &str =
    "Authenticate with the official CLI using `agy acp --login` or interactive `agy`, then try again.";

static AUTH_ERROR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)auth(?:entication)?|not (?:logged|signed) in|log[ -]?in|unauthori[sz]ed|invalid_grant|expired.*token")
        .unwrap()
});
static NEXT_PROMPT_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountTier {
    pub name: String,
    pub id: Option<String>,
    pub upgrade_uri: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct AgentMetadata {
    pub config_options: Vec<SessionConfigOption>,
    pub available_commands: Vec<AvailableCommand>,
    pub usage: Option<UsageUpdate>,
    pub tier: Option<AccountTier>,
}

#[derive(Debug, Clone, Default)]
pub struct AgentAuthentication {
    pub terminal_methods: Vec<AuthMethodTerminal>,
    pub logout: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AgentSessionCapabilities {
    pub list_sessions: bool,
    pub load_session: bool,
    pub resume_session: bool,
    pub close_session: bool,
    pub additional_directories: bool,
    pub append_system_prompt: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AgentPromptCapabilities {
    pub image: bool,
    pub embedded_context: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionStage {
    Spawning,
    Initializing,
    OpeningSession,
    SyncingConfig,
}

#[derive(Debug, Clone)]
pub struct AgentConnectOptions {
    pub cwd: PathBuf,
    pub executable: String,
    pub additional_directories: Vec<PathBuf>,
    pub agent_name: Option<String>,
    pub append_system_prompt: Option<String>,
    pub sandbox: bool,
    pub initial_session_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PermissionPromptEvent {
    pub id: String,
    pub request: RequestPermissionRequest,
    pub render_cache: crate::model::ToolStepCache,
}

impl PermissionPromptEvent {
    pub fn cached_render(&self, cwd: &Path) -> Arc<crate::ui_format::CachedToolRender> {
        self.render_cache
            .get_or_build(cwd, || &self.request.tool_call)
    }
}

#[derive(Debug, Clone)]
pub struct ElicitationPromptEvent {
    pub id: String,
    pub request: CreateElicitationRequest,
}

#[derive(Debug)]
pub enum AcpEvent {
    ConnectionStage(ConnectionStage),
    Connected {
        session_id: String,
        restored: bool,
        replayed: bool,
        restore_fallback: Option<String>,
        capabilities: AgentSessionCapabilities,
        prompt_capabilities: AgentPromptCapabilities,
        authentication: AgentAuthentication,
        metadata: AgentMetadata,
    },
    SessionChanged(String),
    Update(SessionNotification),
    Metadata(AgentMetadata),
    Authentication(AgentAuthentication),
    Permission(PermissionPromptEvent),
    PermissionClosed(String),
    Elicitation(ElicitationPromptEvent),
    ElicitationComplete(CompleteElicitationNotification),
    ElicitationClosed(String),
    PromptFinished {
        result: Result<StopReason, String>,
    },
    ConfigOptionFinished {
        config_id: String,
        result: Result<(), String>,
    },
    ListSessionsFinished {
        cursor: Option<String>,
        result: Result<ListSessionsResponse, String>,
    },
    SessionLifecycleFinished {
        kind: &'static str,
        result: Result<(), String>,
    },
    LogoutFinished {
        result: Result<(), String>,
    },
    Disconnected(String),
}

enum AcpCommand {
    Prompt {
        text: String,
        images: Vec<ImageAttachment>,
        resources: Vec<ResourceAttachment>,
    },
    Cancel,
    SetConfigOption {
        config_id: String,
        value: SessionConfigOptionValue,
    },
    ListSessions {
        cursor: Option<String>,
        all_workspaces: bool,
    },
    NewSession,
    LoadSession {
        session_id: String,
    },
    ResumeSession {
        session_id: String,
    },
    CloseSession {
        session_id: String,
    },
    Logout,
    Shutdown {
        done: Option<oneshot::Sender<()>>,
    },
}

/// RAII guard that aborts a spawned cancellation-watcher task when the pending request
/// is answered, cancelled, or dropped, preventing leaked Tokio tasks.
struct CancelWatcher(Option<tokio::task::AbortHandle>);

impl CancelWatcher {
    fn new(handle: tokio::task::AbortHandle) -> Self {
        Self(Some(handle))
    }

    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for CancelWatcher {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

struct PendingPermission {
    allowed: HashSet<String>,
    responder: Responder<RequestPermissionResponse>,
    cancel_watcher: Option<CancelWatcher>,
}

struct PendingElicitation {
    responder: Responder<CreateElicitationResponse>,
    cancel_watcher: Option<CancelWatcher>,
}

struct PendingSession {
    target_id: Option<String>,
    updates: Vec<SessionNotification>,
}

struct SharedClientState {
    session_id: String,
    metadata: AgentMetadata,
    capabilities: AgentSessionCapabilities,
    prompt_capabilities: AgentPromptCapabilities,
    authentication: AgentAuthentication,
    pending_session: Option<PendingSession>,
    permissions: HashMap<String, PendingPermission>,
    elicitations: HashMap<String, PendingElicitation>,
    active_prompt: bool,
    lifecycle_mutation: bool,
    config_mutation: bool,
    turn_cancelled: bool,
    closing: bool,
    logged_out: bool,
    failed: Option<String>,
    stderr_tail: String,
}

impl SharedClientState {
    fn new() -> Self {
        Self {
            session_id: String::new(),
            metadata: AgentMetadata::default(),
            capabilities: AgentSessionCapabilities::default(),
            prompt_capabilities: AgentPromptCapabilities::default(),
            authentication: AgentAuthentication::default(),
            pending_session: Some(PendingSession {
                target_id: None,
                updates: Vec::new(),
            }),
            permissions: HashMap::new(),
            elicitations: HashMap::new(),
            active_prompt: false,
            lifecycle_mutation: false,
            config_mutation: false,
            turn_cancelled: false,
            closing: false,
            logged_out: false,
            failed: None,
            stderr_tail: String::new(),
        }
    }

    fn cancel_all_permissions(&mut self) -> Vec<String> {
        let mut closed = Vec::new();
        for (id, pending) in self.permissions.drain() {
            let _ = pending
                .responder
                .respond(RequestPermissionResponse::new(
                    RequestPermissionOutcome::Cancelled,
                ));
            closed.push(id);
        }
        closed
    }

    fn cancel_all_elicitations(&mut self) -> Vec<String> {
        let mut closed = Vec::new();
        for (id, pending) in self.elicitations.drain() {
            let _ = pending
                .responder
                .respond(CreateElicitationResponse::new(ElicitationAction::Cancel));
            closed.push(id);
        }
        closed
    }
}

/// Cloneable handle to an active background ACP connection.
#[derive(Clone)]
pub struct AcpHandle {
    cmd_tx: mpsc::UnboundedSender<AcpCommand>,
    shared: Arc<Mutex<SharedClientState>>,
    event_tx: mpsc::UnboundedSender<AcpEvent>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl AcpHandle {
    fn emit(&self, event: AcpEvent) {
        let _ = self.event_tx.send(event);
        (self.wake)();
    }

    pub fn prompt(
        &self,
        text: String,
        images: Vec<ImageAttachment>,
        resources: Vec<ResourceAttachment>,
    ) {
        let _ = self.cmd_tx.send(AcpCommand::Prompt {
            text,
            images,
            resources,
        });
    }

    pub fn cancel(&self) {
        let (closed_p, closed_e) = {
            let mut st = self.shared.lock().unwrap();
            st.turn_cancelled = true;
            (st.cancel_all_permissions(), st.cancel_all_elicitations())
        };
        for id in closed_p {
            self.emit(AcpEvent::PermissionClosed(id));
        }
        for id in closed_e {
            self.emit(AcpEvent::ElicitationClosed(id));
        }
        let _ = self.cmd_tx.send(AcpCommand::Cancel);
    }

    pub fn set_config_option(&self, config_id: String, value: SessionConfigOptionValue) {
        let _ = self
            .cmd_tx
            .send(AcpCommand::SetConfigOption { config_id, value });
    }

    pub fn list_sessions(&self, cursor: Option<String>, all_workspaces: bool) {
        let _ = self.cmd_tx.send(AcpCommand::ListSessions {
            cursor,
            all_workspaces,
        });
    }

    pub fn new_session(&self) {
        let _ = self.cmd_tx.send(AcpCommand::NewSession);
    }

    pub fn load_session(&self, session_id: String) {
        let _ = self.cmd_tx.send(AcpCommand::LoadSession { session_id });
    }

    pub fn resume_session(&self, session_id: String) {
        let _ = self.cmd_tx.send(AcpCommand::ResumeSession { session_id });
    }

    pub fn close_session(&self, session_id: String) {
        let _ = self.cmd_tx.send(AcpCommand::CloseSession { session_id });
    }

    pub fn logout(&self) {
        let _ = self.cmd_tx.send(AcpCommand::Logout);
    }

    /// Answer a pending permission prompt using ONLY a server-provided `option_id`.
    /// Passing `None` or an unrecognized ID resolves the request as `Cancelled`.
    pub fn answer_permission(&self, request_id: &str, option_id: Option<&str>) {
        let pending = {
            let mut st = self.shared.lock().unwrap();
            st.permissions.remove(request_id)
        };
        if let Some(pending) = pending {
            let outcome = match option_id {
                Some(opt) if pending.allowed.contains(opt) => {
                    RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
                        PermissionOptionId::new(opt.to_string()),
                    ))
                }
                _ => RequestPermissionOutcome::Cancelled,
            };
            let _ = pending
                .responder
                .respond(RequestPermissionResponse::new(outcome));
            self.emit(AcpEvent::PermissionClosed(request_id.to_string()));
        }
    }

    /// Answer a pending elicitation request; `None` resolves as `Cancel`.
    pub fn answer_elicitation(
        &self,
        request_id: &str,
        response: Option<CreateElicitationResponse>,
    ) {
        let pending = {
            let mut st = self.shared.lock().unwrap();
            st.elicitations.remove(request_id)
        };
        if let Some(pending) = pending {
            let _ = pending.responder.respond(
                response
                    .unwrap_or_else(|| CreateElicitationResponse::new(ElicitationAction::Cancel)),
            );
            self.emit(AcpEvent::ElicitationClosed(request_id.to_string()));
        }
    }

    pub fn shutdown_async(&self) {
        let (closed_p, closed_e) = {
            let mut st = self.shared.lock().unwrap();
            st.closing = true;
            st.turn_cancelled = true;
            (st.cancel_all_permissions(), st.cancel_all_elicitations())
        };
        for id in closed_p {
            self.emit(AcpEvent::PermissionClosed(id));
        }
        for id in closed_e {
            self.emit(AcpEvent::ElicitationClosed(id));
        }
        let _ = self.cmd_tx.send(AcpCommand::Shutdown { done: None });
    }

    pub fn shutdown_blocking(&self, rt: &tokio::runtime::Handle) {
        let (done_tx, done_rx) = oneshot::channel();
        {
            let mut st = self.shared.lock().unwrap();
            st.closing = true;
            st.turn_cancelled = true;
            st.cancel_all_permissions();
            st.cancel_all_elicitations();
        }
        let _ = self
            .cmd_tx
            .send(AcpCommand::Shutdown { done: Some(done_tx) });
        rt.block_on(async {
            let _ = tokio::time::timeout(Duration::from_secs(3), done_rx).await;
        });
    }
}

pub fn canonical_path(target: &Path) -> PathBuf {
    std::fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf())
}

fn explain_error(message: &str, code: Option<i32>, stderr: &str) -> String {
    if message.contains(AUTH_HELP) {
        return message.to_string();
    }
    let combined = format!("{message}\n{stderr}");
    if code == Some(-32000) || AUTH_ERROR_RE.is_match(&combined) {
        format!("{message}\n{AUTH_HELP}")
    } else {
        message.to_string()
    }
}

fn supports_system_prompt_append(meta: Option<&Meta>) -> bool {
    meta.and_then(|m| m.get("antigravity"))
        .and_then(|v| v.get("systemPrompt"))
        .and_then(|v| v.get("append"))
        .and_then(|v| v.as_bool())
        == Some(true)
}

fn parse_tier(meta: Option<&Meta>) -> Option<AccountTier> {
    let tier = meta?.get("antigravity")?.get("tier")?.as_object()?;
    let name = tier.get("name")?.as_str()?.to_string();
    let id = tier.get("id").and_then(|v| v.as_str()).map(ToOwned::to_owned);
    let upgrade_uri = tier
        .get("upgradeUri")
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned);
    Some(AccountTier {
        name,
        id,
        upgrade_uri,
    })
}

fn apply_metadata_update(
    metadata: &mut AgentMetadata,
    update: &SessionUpdate,
) -> bool {
    match update {
        SessionUpdate::AvailableCommandsUpdate(u) => {
            metadata.available_commands = u.available_commands.clone();
            true
        }
        SessionUpdate::ConfigOptionUpdate(u) => {
            metadata.config_options = u.config_options.clone();
            true
        }
        SessionUpdate::CurrentModeUpdate(u) => {
            if let Some(opt) = metadata.config_options.iter_mut().find(|opt| {
                matches!(opt.kind, SessionConfigKind::Select(_))
                    && (opt.category == Some(SessionConfigOptionCategory::Mode)
                        || opt.id.0.as_ref() == "mode")
            }) && let SessionConfigKind::Select(sel) = &mut opt.kind
            {
                sel.current_value = SessionConfigValueId::new(u.current_mode_id.0.clone());
                return true;
            }
            false
        }
        SessionUpdate::UsageUpdate(u) => {
            metadata.usage = Some(u.clone());
            true
        }
        _ => false,
    }
}

fn build_system_prompt_meta(append: Option<&str>, supported: bool) -> Option<Meta> {
    if !supported {
        return None;
    }
    let text = append?;
    if text.is_empty() {
        return None;
    }
    let mut map = serde_json::Map::new();
    map.insert(
        "antigravity".to_string(),
        serde_json::json!({ "systemPrompt": { "append": text } }),
    );
    Some(map)
}

fn validate_config_option_value(
    options: &[SessionConfigOption],
    config_id: &str,
    value: &SessionConfigOptionValue,
) -> Result<(), String> {
    let opt = options
        .iter()
        .find(|o| o.id.0.as_ref() == config_id)
        .ok_or_else(|| format!("Unknown Antigravity configuration option: {config_id}."))?;
    let valid = match (&opt.kind, value) {
        (SessionConfigKind::Boolean(_), SessionConfigOptionValue::Boolean { .. }) => true,
        (SessionConfigKind::Select(sel), SessionConfigOptionValue::ValueId { value: target }) => {
            match &sel.options {
                SessionConfigSelectOptions::Ungrouped(items) => {
                    items.iter().any(|item| item.value == *target)
                }
                SessionConfigSelectOptions::Grouped(groups) => groups
                    .iter()
                    .any(|g| g.options.iter().any(|item| item.value == *target)),
                _ => false,
            }
        }
        _ => false,
    };
    if !valid {
        return Err(format!(
            "Invalid value for Antigravity configuration option: {config_id}."
        ));
    }
    Ok(())
}

/// Spawn the official `agy acp --sandbox` subprocess and drive ACP v1 over Tokio.
pub fn spawn_acp_connection(
    rt: &tokio::runtime::Handle,
    options: AgentConnectOptions,
    event_tx: mpsc::UnboundedSender<AcpEvent>,
    wake: Arc<dyn Fn() + Send + Sync>,
) -> AcpHandle {
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let shared = Arc::new(Mutex::new(SharedClientState::new()));
    let handle = AcpHandle {
        cmd_tx,
        shared: Arc::clone(&shared),
        event_tx: event_tx.clone(),
        wake: Arc::clone(&wake),
    };

    rt.spawn(async move {
        run_connection_task(options, cmd_rx, shared, event_tx, wake).await;
    });

    handle
}

async fn run_connection_task(
    options: AgentConnectOptions,
    mut cmd_rx: mpsc::UnboundedReceiver<AcpCommand>,
    shared: Arc<Mutex<SharedClientState>>,
    event_tx: mpsc::UnboundedSender<AcpEvent>,
    wake: Arc<dyn Fn() + Send + Sync>,
) {
    let emit = |ev: AcpEvent| {
        let _ = event_tx.send(ev);
        (wake)();
    };

    let cwd = canonical_path(&options.cwd);
    let extra_dirs: Vec<PathBuf> = options
        .additional_directories
        .iter()
        .map(|d| {
            if d.is_absolute() {
                d.clone()
            } else {
                cwd.join(d)
            }
        })
        .collect();

    emit(AcpEvent::ConnectionStage(ConnectionStage::Spawning));

    let mut cmd = Command::new(&options.executable);
    cmd.arg("acp");
    if options.sandbox {
        cmd.arg("--sandbox");
    }
    for dir in &extra_dirs {
        cmd.arg("--add-dir").arg(dir);
    }
    if let Some(agent_name) = &options.agent_name {
        cmd.arg("--agent").arg(agent_name);
    }
    cmd.current_dir(&cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    #[cfg(unix)]
    cmd.process_group(0);

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            let msg = if err.kind() == std::io::ErrorKind::NotFound {
                format!(
                    "Could not launch \"{}\": executable or working directory was not found ({}). Install the official Antigravity CLI or provide its executable path.",
                    options.executable,
                    cwd.display()
                )
            } else {
                format!(
                    "Could not run Antigravity ACP (\"{}\"): {err}",
                    options.executable
                )
            };
            {
                let mut st = shared.lock().unwrap();
                st.failed = Some(msg.clone());
            }
            emit(AcpEvent::Disconnected(msg));
            return;
        }
    };

    let child_pid = child.id();
    let child_stdin = child.stdin.take().expect("piped stdin");
    let child_stdout = child.stdout.take().expect("piped stdout");
    let mut child_stderr = child.stderr.take().expect("piped stderr");

    // Pump stderr diagnostics continuously.
    let stderr_shared = Arc::clone(&shared);
    tokio::spawn(async move {
        let mut buf = [0u8; 4096];
        while let Ok(n) = child_stderr.read(&mut buf).await {
            if n == 0 {
                break;
            }
            let raw = String::from_utf8_lossy(&buf[..n]);
            let clean: String = strip_vt_control_chars(&raw)
                .chars()
                .filter(|&c| {
                    !matches!(c, '\u{0000}'..='\u{0008}' | '\u{000b}'..='\u{001f}' | '\u{007f}')
                })
                .collect();
            if clean.is_empty() {
                continue;
            }
            {
                let mut st = stderr_shared.lock().unwrap();
                st.stderr_tail.push_str(&clean);
                if st.stderr_tail.len() > 4096 {
                    let drop_at = st.stderr_tail.len() - 4096;
                    let boundary = st
                        .stderr_tail
                        .char_indices()
                        .find(|(idx, _)| *idx >= drop_at)
                        .map(|(idx, _)| idx)
                        .unwrap_or(st.stderr_tail.len());
                    st.stderr_tail.drain(..boundary);
                }
            }
        }
    });

    let transport = ByteStreams::new(child_stdin.compat_write(), child_stdout.compat());

    // Clone handles for inbound ACP notification/request closures.
    let notif_shared = Arc::clone(&shared);
    let notif_tx = event_tx.clone();
    let notif_wake = Arc::clone(&wake);

    let elicit_complete_tx = event_tx.clone();
    let elicit_complete_wake = Arc::clone(&wake);

    let perm_shared = Arc::clone(&shared);
    let perm_tx = event_tx.clone();
    let perm_wake = Arc::clone(&wake);

    let elicit_shared = Arc::clone(&shared);
    let elicit_tx = event_tx.clone();
    let elicit_wake = Arc::clone(&wake);

    let append_system_prompt = options.append_system_prompt.clone();
    let initial_session_id = options.initial_session_id.clone();
    let cwd_for_conn = cwd.clone();
    let extra_dirs_for_conn = extra_dirs.clone();
    let conn_shared = Arc::clone(&shared);
    let conn_tx = event_tx.clone();
    let conn_wake = Arc::clone(&wake);
    let shutdown_done_holder: Arc<Mutex<Option<oneshot::Sender<()>>>> = Arc::new(Mutex::new(None));
    let shutdown_done_conn = Arc::clone(&shutdown_done_holder);

    let conn_result = Client
        .builder()
        .name("agyx")
        .on_receive_notification(
            async move |notification: SessionNotification, _cx| {
                let emit_update;
                let mut emit_meta = None;
                {
                    let mut st = notif_shared.lock().unwrap();
                    if st.closing || st.failed.is_some() || st.logged_out {
                        return Ok(());
                    }
                    if let Some(pending) = &mut st.pending_session {
                        let matches_target = pending
                            .target_id
                            .as_deref()
                            .is_none_or(|t| t == notification.session_id.0.as_ref());
                        if matches_target {
                            pending.updates.push(notification);
                        }
                        return Ok(());
                    }
                    if notification.session_id.0.as_ref() != st.session_id {
                        return Ok(());
                    }
                    if apply_metadata_update(&mut st.metadata, &notification.update) {
                        emit_meta = Some(st.metadata.clone());
                    }
                    emit_update = Some(notification);
                }
                if let Some(u) = emit_update {
                    let _ = notif_tx.send(AcpEvent::Update(u));
                }
                if let Some(m) = emit_meta {
                    let _ = notif_tx.send(AcpEvent::Metadata(m));
                }
                (notif_wake)();
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_notification(
            async move |notification: CompleteElicitationNotification, _cx| {
                let _ = elicit_complete_tx.send(AcpEvent::ElicitationComplete(notification));
                (elicit_complete_wake)();
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_request(
            async move |request: RequestPermissionRequest,
                        responder: Responder<RequestPermissionResponse>,
                        _cx| {
                let cancellation = responder.cancellation();
                let should_cancel = {
                    let st = perm_shared.lock().unwrap();
                    st.closing
                        || st.failed.is_some()
                        || st.logged_out
                        || st.lifecycle_mutation
                        || st.pending_session.is_some()
                        || st.turn_cancelled
                        || request.session_id.0.as_ref() != st.session_id
                        || cancellation.is_cancelled()
                };
                if should_cancel {
                    let _ = responder.respond(RequestPermissionResponse::new(
                        RequestPermissionOutcome::Cancelled,
                    ));
                    return Ok(());
                }
                let id = format!("perm-{}", NEXT_PROMPT_ID.fetch_add(1, Ordering::Relaxed));
                let allowed: HashSet<String> = request
                    .options
                    .iter()
                    .map(|opt| opt.option_id.0.to_string())
                    .collect();
                {
                    let mut st = perm_shared.lock().unwrap();
                    st.permissions.insert(
                        id.clone(),
                        PendingPermission {
                            allowed,
                            responder,
                            cancel_watcher: None,
                        },
                    );
                }
                let _ = perm_tx.send(AcpEvent::Permission(PermissionPromptEvent {
                    id: id.clone(),
                    request,
                    render_cache: crate::model::ToolStepCache::default(),
                }));
                (perm_wake)();

                // Watch for peer-initiated JSON-RPC cancellation (`$/cancel_request`).
                let cancel_shared = Arc::clone(&perm_shared);
                let cancel_tx = perm_tx.clone();
                let cancel_wake = Arc::clone(&perm_wake);
                let watch_id = id.clone();
                let watcher = tokio::spawn(async move {
                    cancellation.cancelled().await;
                    let removed = {
                        let mut st = cancel_shared.lock().unwrap();
                        st.permissions.remove(&watch_id)
                    };
                    if let Some(mut pending) = removed {
                        if let Some(w) = pending.cancel_watcher.as_mut() {
                            w.disarm();
                        }
                        let _ = pending
                            .responder
                            .respond(RequestPermissionResponse::new(
                                RequestPermissionOutcome::Cancelled,
                            ));
                        let _ = cancel_tx.send(AcpEvent::PermissionClosed(watch_id));
                        (cancel_wake)();
                    }
                });
                {
                    let mut st = perm_shared.lock().unwrap();
                    if let Some(entry) = st.permissions.get_mut(&id) {
                        entry.cancel_watcher = Some(CancelWatcher::new(watcher.abort_handle()));
                    } else {
                        watcher.abort();
                    }
                }
                Ok(())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: CreateElicitationRequest,
                        responder: Responder<CreateElicitationResponse>,
                        _cx| {
                let cancellation = responder.cancellation();
                let scoped_session = match request.scope() {
                    ElicitationScope::Session(s) => Some(s.session_id.0.as_ref()),
                    ElicitationScope::Request(_) => None,
                    _ => None,
                };
                let should_cancel = {
                    let st = elicit_shared.lock().unwrap();
                    st.closing
                        || st.failed.is_some()
                        || st.logged_out
                        || st.lifecycle_mutation
                        || st.pending_session.is_some()
                        || st.turn_cancelled
                        || scoped_session.is_some_and(|sid| sid != st.session_id)
                        || cancellation.is_cancelled()
                };
                if should_cancel {
                    let _ = responder.respond(CreateElicitationResponse::new(
                        ElicitationAction::Cancel,
                    ));
                    return Ok(());
                }
                let id = format!("elicit-{}", NEXT_PROMPT_ID.fetch_add(1, Ordering::Relaxed));
                {
                    let mut st = elicit_shared.lock().unwrap();
                    st.elicitations.insert(
                        id.clone(),
                        PendingElicitation {
                            responder,
                            cancel_watcher: None,
                        },
                    );
                }
                let _ = elicit_tx.send(AcpEvent::Elicitation(ElicitationPromptEvent {
                    id: id.clone(),
                    request,
                }));
                (elicit_wake)();

                let cancel_shared = Arc::clone(&elicit_shared);
                let cancel_tx = elicit_tx.clone();
                let cancel_wake = Arc::clone(&elicit_wake);
                let watch_id = id.clone();
                let watcher = tokio::spawn(async move {
                    cancellation.cancelled().await;
                    let removed = {
                        let mut st = cancel_shared.lock().unwrap();
                        st.elicitations.remove(&watch_id)
                    };
                    if let Some(mut pending) = removed {
                        if let Some(w) = pending.cancel_watcher.as_mut() {
                            w.disarm();
                        }
                        let _ = pending
                            .responder
                            .respond(CreateElicitationResponse::new(ElicitationAction::Cancel));
                        let _ = cancel_tx.send(AcpEvent::ElicitationClosed(watch_id));
                        (cancel_wake)();
                    }
                });
                {
                    let mut st = elicit_shared.lock().unwrap();
                    if let Some(entry) = st.elicitations.get_mut(&id) {
                        entry.cancel_watcher = Some(CancelWatcher::new(watcher.abort_handle()));
                    } else {
                        watcher.abort();
                    }
                }
                Ok(())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_with(transport, async move |cx: ConnectionTo<Agent>| {
            let emit_inner = |ev: AcpEvent| {
                let _ = conn_tx.send(ev);
                (conn_wake)();
            };

            // Step 1: Initialize + open first session within startup timeout.
            let startup_res: Result<(), String> = tokio::time::timeout(STARTUP_TIMEOUT, async {
                emit_inner(AcpEvent::ConnectionStage(ConnectionStage::Initializing));

                let client_caps = ClientCapabilities::new()
                    .auth(AuthCapabilities::new().terminal(true))
                    .elicitation(
                        ElicitationCapabilities::new()
                            .form(ElicitationFormCapabilities::new())
                            .url(ElicitationUrlCapabilities::new()),
                    )
                    .fs(FileSystemCapabilities::new()
                        .read_text_file(false)
                        .write_text_file(false))
                    .terminal(false)
                    .session(
                        ClientSessionCapabilities::new()
                            .compaction(CompactionCapabilities::new())
                            .config_options(
                                SessionConfigOptionsCapabilities::new()
                                    .boolean(BooleanConfigOptionCapabilities::new()),
                            )
                            .notices(NoticeCapabilities::new()),
                    );

                let init_req = InitializeRequest::new(ProtocolVersion::V1)
                    .client_info(Implementation::new("agyx", env!("CARGO_PKG_VERSION")))
                    .client_capabilities(client_caps);

                let initialized = cx.send_request(init_req).block_task().await.map_err(|err| {
                    let stderr = conn_shared.lock().unwrap().stderr_tail.clone();
                    explain_error(&err.message, Some(err.code.into()), &stderr)
                })?;

                if initialized.protocol_version != ProtocolVersion::V1 {
                    return Err(format!(
                        "Unsupported Antigravity ACP protocol version: {:?}; expected V1.",
                        initialized.protocol_version
                    ));
                }

                let caps = AgentSessionCapabilities {
                    list_sessions: initialized.agent_capabilities.session_capabilities.list.is_some(),
                    load_session: initialized.agent_capabilities.load_session,
                    resume_session: initialized
                        .agent_capabilities
                        .session_capabilities
                        .resume
                        .is_some(),
                    close_session: initialized
                        .agent_capabilities
                        .session_capabilities
                        .close
                        .is_some(),
                    additional_directories: initialized
                        .agent_capabilities
                        .session_capabilities
                        .additional_directories
                        .is_some(),
                    append_system_prompt: supports_system_prompt_append(
                        initialized.agent_capabilities.meta.as_ref(),
                    ),
                };
                let prompt_caps = AgentPromptCapabilities {
                    image: initialized.agent_capabilities.prompt_capabilities.image,
                    embedded_context: initialized
                        .agent_capabilities
                        .prompt_capabilities
                        .embedded_context,
                };
                let auth = AgentAuthentication {
                    terminal_methods: initialized
                        .auth_methods
                        .into_iter()
                        .filter_map(|m| match m {
                            AuthMethod::Terminal(t) => Some(t),
                            _ => None,
                        })
                        .collect(),
                    logout: initialized.agent_capabilities.auth.logout.is_some(),
                };
                {
                    let mut st = conn_shared.lock().unwrap();
                    st.capabilities = caps;
                    st.prompt_capabilities = prompt_caps;
                    st.authentication = auth.clone();
                }
                emit_inner(AcpEvent::Authentication(auth.clone()));

                emit_inner(AcpEvent::ConnectionStage(ConnectionStage::OpeningSession));
                let meta_param = build_system_prompt_meta(
                    append_system_prompt.as_deref(),
                    caps.append_system_prompt,
                );

                // If an initial session ID was requested (via --restore/--resume/--conversation
                // or automatic Tern pane restore), load/resume it directly without creating a
                // throwaway empty session first, falling back cleanly to session/new if missing.
                let mut opened: Option<(String, Vec<SessionConfigOption>, Option<AccountTier>, bool)> =
                    None;
                let mut restore_fallback: Option<String> = None;

                if let Some(target_sid) = initial_session_id.as_deref().filter(|s| !s.is_empty()) {
                    if caps.load_session {
                        {
                            let mut st = conn_shared.lock().unwrap();
                            st.pending_session = Some(PendingSession {
                                target_id: Some(target_sid.to_string()),
                                updates: Vec::new(),
                            });
                        }
                        let mut load_req =
                            LoadSessionRequest::new(target_sid.to_string(), cwd_for_conn.clone());
                        if caps.additional_directories && !extra_dirs_for_conn.is_empty() {
                            load_req =
                                load_req.additional_directories(extra_dirs_for_conn.clone());
                        }
                        if let Some(meta) = meta_param.clone() {
                            load_req = load_req.meta(meta);
                        }
                        match cx.send_request(load_req).block_task().await {
                            Ok(resp) => {
                                opened = Some((
                                    target_sid.to_string(),
                                    resp.config_options.unwrap_or_default(),
                                    parse_tier(resp.meta.as_ref()),
                                    true,
                                ));
                            }
                            Err(err) => {
                                restore_fallback = Some(err.message);
                            }
                        }
                    } else if caps.resume_session {
                        {
                            let mut st = conn_shared.lock().unwrap();
                            st.pending_session = Some(PendingSession {
                                target_id: Some(target_sid.to_string()),
                                updates: Vec::new(),
                            });
                        }
                        let mut resume_req = ResumeSessionRequest::new(
                            target_sid.to_string(),
                            cwd_for_conn.clone(),
                        );
                        if caps.additional_directories && !extra_dirs_for_conn.is_empty() {
                            resume_req =
                                resume_req.additional_directories(extra_dirs_for_conn.clone());
                        }
                        if let Some(meta) = meta_param.clone() {
                            resume_req = resume_req.meta(meta);
                        }
                        match cx.send_request(resume_req).block_task().await {
                            Ok(resp) => {
                                opened = Some((
                                    target_sid.to_string(),
                                    resp.config_options.unwrap_or_default(),
                                    parse_tier(resp.meta.as_ref()),
                                    true,
                                ));
                            }
                            Err(err) => {
                                restore_fallback = Some(err.message);
                            }
                        }
                    }
                }

                let (session_id, config_options, tier, restored) = match opened {
                    Some(res) => res,
                    None => {
                        {
                            let mut st = conn_shared.lock().unwrap();
                            st.pending_session = Some(PendingSession {
                                target_id: None,
                                updates: Vec::new(),
                            });
                        }
                        let mut new_req = NewSessionRequest::new(cwd_for_conn.clone());
                        if caps.additional_directories && !extra_dirs_for_conn.is_empty() {
                            new_req = new_req.additional_directories(extra_dirs_for_conn.clone());
                        }
                        if let Some(meta) = meta_param {
                            new_req = new_req.meta(meta);
                        }
                        let session = cx.send_request(new_req).block_task().await.map_err(|err| {
                            let stderr = conn_shared.lock().unwrap().stderr_tail.clone();
                            explain_error(&err.message, Some(err.code.into()), &stderr)
                        })?;
                        let sid = session.session_id.0.to_string();
                        if sid.is_empty() {
                            return Err(
                                "Invalid Antigravity ACP session/new response: missing sessionId."
                                    .to_string(),
                            );
                        }
                        (
                            sid,
                            session.config_options.unwrap_or_default(),
                            parse_tier(session.meta.as_ref()),
                            false,
                        )
                    }
                };

                let (committed_meta, staged_updates) = commit_session_state(
                    &conn_shared,
                    session_id.clone(),
                    config_options,
                    tier,
                );
                let replayed = !staged_updates.is_empty();
                emit_inner(AcpEvent::Connected {
                    session_id,
                    restored,
                    replayed,
                    restore_fallback,
                    capabilities: caps,
                    prompt_capabilities: prompt_caps,
                    authentication: auth,
                    metadata: committed_meta.clone(),
                });
                for u in staged_updates {
                    emit_inner(AcpEvent::Update(u));
                }
                emit_inner(AcpEvent::Metadata(committed_meta));
                Ok(())
            })
            .await
            .unwrap_or_else(|_| {
                Err(
                    "Antigravity ACP startup timed out after 30 seconds during initialize/session/new."
                        .to_string(),
                )
            });

            if let Err(err_msg) = startup_res {
                conn_shared.lock().unwrap().pending_session = None;
                return Err(agent_client_protocol::Error::internal_error().data(err_msg));
            }

            // Step 2: Command loop while connection is active.
            let mut active_prompt_handle: Option<tokio::task::JoinHandle<()>> = None;

            while let Some(cmd) = cmd_rx.recv().await {
                match cmd {
                    AcpCommand::Shutdown { done } => {
                        *shutdown_done_conn.lock().unwrap() = done;
                        let sid = conn_shared.lock().unwrap().session_id.clone();
                        if !sid.is_empty() {
                            let _ = tokio::time::timeout(
                                CANCEL_TIMEOUT,
                                async { cx.send_notification(CancelNotification::new(sid)) },
                            )
                            .await;
                        }
                        if let Some(prompt_task) = active_prompt_handle.take() {
                            let abort = prompt_task.abort_handle();
                            if tokio::time::timeout(SHUTDOWN_GRACE, prompt_task)
                                .await
                                .is_err()
                            {
                                abort.abort();
                            }
                        }
                        break;
                    }
                    AcpCommand::Cancel => {
                        let sid = {
                            let mut st = conn_shared.lock().unwrap();
                            st.turn_cancelled = true;
                            st.session_id.clone()
                        };
                        if !sid.is_empty() {
                            let _ = cx.send_notification(CancelNotification::new(sid));
                        }
                    }
                    AcpCommand::Prompt {
                        text,
                        images,
                        resources,
                    } => {
                        let check: Result<String, String> = (|| {
                            let mut st = conn_shared.lock().unwrap();
                            if st.logged_out {
                                return Err("Antigravity ACP is logged out. Log in and open a fresh connection.".into());
                            }
                            if st.active_prompt {
                                return Err("An Antigravity prompt is already running. Cancel it or wait to finish.".into());
                            }
                            if st.config_mutation {
                                return Err("Antigravity configuration is still being changed.".into());
                            }
                            if st.lifecycle_mutation {
                                return Err("An Antigravity session lifecycle operation is already running.".into());
                            }
                            if !images.is_empty() && !st.prompt_capabilities.image {
                                return Err("This ACP agent does not advertise image prompt support.".into());
                            }
                            if !resources.is_empty() && !st.prompt_capabilities.embedded_context {
                                return Err("This ACP agent does not advertise embedded context support.".into());
                            }
                            st.active_prompt = true;
                            st.turn_cancelled = false;
                            Ok(st.session_id.clone())
                        })();
                        let sid = match check {
                            Ok(sid) => sid,
                            Err(err) => {
                                emit_inner(AcpEvent::PromptFinished { result: Err(err) });
                                continue;
                            }
                        };

                        let mut blocks: Vec<ContentBlock> = Vec::new();
                        if !text.is_empty() {
                            blocks.push(ContentBlock::Text(TextContent::new(text.clone())));
                        }
                        for res in resources {
                            let mut tr = TextResourceContents::new(res.text, res.uri);
                            if let Some(mt) = res.mime_type {
                                tr = tr.mime_type(mt);
                            }
                            blocks.push(ContentBlock::Resource(EmbeddedResource::new(
                                EmbeddedResourceResource::TextResourceContents(tr),
                            )));
                        }
                        for img in images {
                            blocks.push(ContentBlock::Image(ImageContent::new(
                                String::from(&*img.data),
                                img.mime_type,
                            )));
                        }
                        if blocks.is_empty() {
                            blocks.push(ContentBlock::Text(TextContent::new(text)));
                        }

                        let cx_prompt = cx.clone();
                        let shared_prompt = Arc::clone(&conn_shared);
                        let tx_prompt = conn_tx.clone();
                        let wake_prompt = Arc::clone(&conn_wake);
                        active_prompt_handle = Some(tokio::spawn(async move {
                            let req = PromptRequest::new(SessionId::new(sid), blocks);
                            let res = cx_prompt.send_request(req).block_task().await;
                            let (closed_p, closed_e, stderr_tail) = {
                                let mut st = shared_prompt.lock().unwrap();
                                st.active_prompt = false;
                                (
                                    st.cancel_all_permissions(),
                                    st.cancel_all_elicitations(),
                                    st.stderr_tail.clone(),
                                )
                            };
                            for id in closed_p {
                                let _ = tx_prompt.send(AcpEvent::PermissionClosed(id));
                            }
                            for id in closed_e {
                                let _ = tx_prompt.send(AcpEvent::ElicitationClosed(id));
                            }
                            let mapped = match res {
                                Ok(resp) => Ok(resp.stop_reason),
                                Err(err) => Err(explain_error(
                                    &err.message,
                                    Some(err.code.into()),
                                    &stderr_tail,
                                )),
                            };
                            let _ = tx_prompt.send(AcpEvent::PromptFinished { result: mapped });
                            (wake_prompt)();
                        }));
                    }
                    AcpCommand::SetConfigOption { config_id, value } => {
                        let check: Result<String, String> = (|| {
                            let mut st = conn_shared.lock().unwrap();
                            if st.logged_out {
                                return Err("Antigravity ACP is logged out. Log in and open a fresh connection.".into());
                            }
                            if st.active_prompt {
                                return Err("An Antigravity prompt is already running. Cancel it or wait before changing configuration.".into());
                            }
                            if st.config_mutation {
                                return Err("Antigravity configuration is still being changed.".into());
                            }
                            if st.lifecycle_mutation {
                                return Err("An Antigravity session lifecycle operation is already running.".into());
                            }
                            validate_config_option_value(
                                &st.metadata.config_options,
                                &config_id,
                                &value,
                            )?;
                            st.config_mutation = true;
                            Ok(st.session_id.clone())
                        })();
                        let sid = match check {
                            Ok(sid) => sid,
                            Err(err) => {
                                emit_inner(AcpEvent::ConfigOptionFinished {
                                    config_id,
                                    result: Err(err),
                                });
                                continue;
                            }
                        };
                        let req = SetSessionConfigOptionRequest::new(
                            SessionId::new(sid),
                            SessionConfigId::new(config_id.clone()),
                            value,
                        );
                        let res = tokio::time::timeout(
                            SESSION_REQUEST_TIMEOUT,
                            cx.send_request(req).block_task(),
                        )
                        .await;
                        let mapped = match res {
                            Ok(Ok(resp)) => {
                                let meta = {
                                    let mut st = conn_shared.lock().unwrap();
                                    st.config_mutation = false;
                                    st.metadata.config_options = resp.config_options;
                                    st.metadata.clone()
                                };
                                emit_inner(AcpEvent::Metadata(meta));
                                Ok(())
                            }
                            Ok(Err(err)) => {
                                let stderr = {
                                    let mut st = conn_shared.lock().unwrap();
                                    st.config_mutation = false;
                                    st.stderr_tail.clone()
                                };
                                Err(explain_error(&err.message, Some(err.code.into()), &stderr))
                            }
                            Err(_) => {
                                conn_shared.lock().unwrap().config_mutation = false;
                                Err("Antigravity ACP set_config_option timed out after 30 seconds."
                                    .to_string())
                            }
                        };
                        emit_inner(AcpEvent::ConfigOptionFinished {
                            config_id,
                            result: mapped,
                        });
                    }
                    AcpCommand::ListSessions {
                        cursor,
                        all_workspaces,
                    } => {
                        let can_list = {
                            let st = conn_shared.lock().unwrap();
                            if st.logged_out {
                                Err("Antigravity ACP is logged out. Log in and open a fresh connection.".to_string())
                            } else if !st.capabilities.list_sessions {
                                Err("Antigravity ACP does not support listing sessions.".to_string())
                            } else {
                                Ok(())
                            }
                        };
                        if let Err(err) = can_list {
                            emit_inner(AcpEvent::ListSessionsFinished {
                                cursor,
                                result: Err(err),
                            });
                            continue;
                        }
                        let mut req = ListSessionsRequest::new();
                        if !all_workspaces {
                            req = req.cwd(cwd_for_conn.clone());
                        }
                        if let Some(c) = cursor.clone() {
                            req = req.cursor(c);
                        }
                        let res = tokio::time::timeout(
                            SESSION_REQUEST_TIMEOUT,
                            cx.send_request(req).block_task(),
                        )
                        .await;
                        let mapped = match res {
                            Ok(Ok(mut resp)) => {
                                resp.sessions.retain(|s| {
                                    if !s.cwd.is_absolute() {
                                        return false;
                                    }
                                    all_workspaces || canonical_path(&s.cwd) == cwd_for_conn
                                });
                                Ok(resp)
                            }
                            Ok(Err(err)) => {
                                let stderr = conn_shared.lock().unwrap().stderr_tail.clone();
                                Err(explain_error(&err.message, Some(err.code.into()), &stderr))
                            }
                            Err(_) => Err(
                                "Antigravity ACP session/list timed out after 30 seconds."
                                    .to_string(),
                            ),
                        };
                        emit_inner(AcpEvent::ListSessionsFinished {
                            cursor,
                            result: mapped,
                        });
                    }
                    AcpCommand::NewSession => {
                        let res = handle_session_change(
                            &cx,
                            &conn_shared,
                            &cwd_for_conn,
                            &extra_dirs_for_conn,
                            append_system_prompt.as_deref(),
                            SessionChangeMode::New,
                            &emit_inner,
                        )
                        .await;
                        emit_inner(AcpEvent::SessionLifecycleFinished {
                            kind: "new",
                            result: res,
                        });
                    }
                    AcpCommand::LoadSession { session_id } => {
                        let res = handle_session_change(
                            &cx,
                            &conn_shared,
                            &cwd_for_conn,
                            &extra_dirs_for_conn,
                            append_system_prompt.as_deref(),
                            SessionChangeMode::Load(session_id),
                            &emit_inner,
                        )
                        .await;
                        emit_inner(AcpEvent::SessionLifecycleFinished {
                            kind: "load",
                            result: res,
                        });
                    }
                    AcpCommand::ResumeSession { session_id } => {
                        let res = handle_session_change(
                            &cx,
                            &conn_shared,
                            &cwd_for_conn,
                            &extra_dirs_for_conn,
                            append_system_prompt.as_deref(),
                            SessionChangeMode::Resume(session_id),
                            &emit_inner,
                        )
                        .await;
                        emit_inner(AcpEvent::SessionLifecycleFinished {
                            kind: "resume",
                            result: res,
                        });
                    }
                    AcpCommand::CloseSession { session_id } => {
                        let check: Result<(), String> = (|| {
                            let mut st = conn_shared.lock().unwrap();
                            if !st.capabilities.close_session {
                                return Err("Antigravity ACP does not support closing sessions.".into());
                            }
                            if session_id == st.session_id {
                                return Err("Switch to another session before closing the active session.".into());
                            }
                            if st.lifecycle_mutation {
                                return Err("An Antigravity session lifecycle operation is already running.".into());
                            }
                            st.lifecycle_mutation = true;
                            Ok(())
                        })();
                        let res = match check {
                            Err(err) => Err(err),
                            Ok(()) => {
                                let req = CloseSessionRequest::new(SessionId::new(session_id));
                                let out = tokio::time::timeout(
                                    SESSION_REQUEST_TIMEOUT,
                                    cx.send_request(req).block_task(),
                                )
                                .await;
                                let stderr = {
                                    let mut st = conn_shared.lock().unwrap();
                                    st.lifecycle_mutation = false;
                                    st.stderr_tail.clone()
                                };
                                match out {
                                    Ok(Ok(_)) => Ok(()),
                                    Ok(Err(err)) => Err(explain_error(
                                        &err.message,
                                        Some(err.code.into()),
                                        &stderr,
                                    )),
                                    Err(_) => Err(
                                        "Antigravity ACP session/close timed out after 30 seconds."
                                            .to_string(),
                                    ),
                                }
                            }
                        };
                        emit_inner(AcpEvent::SessionLifecycleFinished {
                            kind: "close",
                            result: res,
                        });
                    }
                    AcpCommand::Logout => {
                        let check: Result<(), String> = (|| {
                            let mut st = conn_shared.lock().unwrap();
                            if !st.authentication.logout {
                                return Err("Antigravity ACP does not support logout.".into());
                            }
                            if st.active_prompt || st.config_mutation || st.lifecycle_mutation {
                                return Err("Wait for the current operation to finish before logging out.".into());
                            }
                            st.lifecycle_mutation = true;
                            Ok(())
                        })();
                        let res = match check {
                            Err(err) => Err(err),
                            Ok(()) => {
                                let out = tokio::time::timeout(
                                    SESSION_REQUEST_TIMEOUT,
                                    cx.send_request(LogoutRequest::new()).block_task(),
                                )
                                .await;
                                let mut st = conn_shared.lock().unwrap();
                                st.lifecycle_mutation = false;
                                match out {
                                    Ok(Ok(_)) => {
                                        st.logged_out = true;
                                        st.turn_cancelled = true;
                                        st.cancel_all_permissions();
                                        st.cancel_all_elicitations();
                                        st.session_id.clear();
                                        st.metadata = AgentMetadata::default();
                                        let meta = st.metadata.clone();
                                        drop(st);
                                        emit_inner(AcpEvent::Metadata(meta));
                                        Ok(())
                                    }
                                    Ok(Err(err)) => Err(explain_error(
                                        &err.message,
                                        Some(err.code.into()),
                                        &st.stderr_tail,
                                    )),
                                    Err(_) => Err(
                                        "Antigravity ACP logout timed out after 30 seconds."
                                            .to_string(),
                                    ),
                                }
                            }
                        };
                        emit_inner(AcpEvent::LogoutFinished { result: res });
                    }
                }
            }

            if let Some(prompt_task) = active_prompt_handle.take() {
                prompt_task.abort();
            }

            Ok(())
        })
        .await;

    // Reap subprocess cleanly with process group termination.
    reap_child(&mut child, child_pid).await;

    let (was_closing, stderr_tail, closed_p, closed_e) = {
        let mut st = shared.lock().unwrap();
        (
            st.closing,
            st.stderr_tail.clone(),
            st.cancel_all_permissions(),
            st.cancel_all_elicitations(),
        )
    };
    for id in closed_p {
        emit(AcpEvent::PermissionClosed(id));
    }
    for id in closed_e {
        emit(AcpEvent::ElicitationClosed(id));
    }

    if let Some(done) = shutdown_done_holder.lock().unwrap().take() {
        let _ = done.send(());
    }

    if !was_closing {
        let msg = match conn_result {
            Ok(()) => "Antigravity ACP disconnected.".to_string(),
            Err(err) => {
                let raw = err
                    .data
                    .as_ref()
                    .and_then(|v| v.as_str())
                    .map(ToOwned::to_owned)
                    .unwrap_or(err.message);
                explain_error(&raw, Some(err.code.into()), &stderr_tail)
            }
        };
        shared.lock().unwrap().failed = Some(msg.clone());
        emit(AcpEvent::Disconnected(msg));
    }
}

enum SessionChangeMode {
    New,
    Load(String),
    Resume(String),
}

fn commit_session_state(
    shared: &Arc<Mutex<SharedClientState>>,
    target_id: String,
    config_options: Vec<SessionConfigOption>,
    tier: Option<AccountTier>,
) -> (AgentMetadata, Vec<SessionNotification>) {
    let mut st = shared.lock().unwrap();
    let staged_updates: Vec<SessionNotification> = st
        .pending_session
        .take()
        .map(|p| {
            p.updates
                .into_iter()
                .filter(|n| n.session_id.0.as_ref() == target_id)
                .collect()
        })
        .unwrap_or_default();
    let mut next_meta = AgentMetadata {
        config_options,
        available_commands: Vec::new(),
        usage: None,
        tier,
    };
    for n in &staged_updates {
        apply_metadata_update(&mut next_meta, &n.update);
    }
    st.session_id = target_id;
    st.metadata = next_meta.clone();
    st.turn_cancelled = false;
    (next_meta, staged_updates)
}

async fn handle_session_change<F>(
    cx: &ConnectionTo<Agent>,
    shared: &Arc<Mutex<SharedClientState>>,
    cwd: &Path,
    extra_dirs: &[PathBuf],
    append_system_prompt: Option<&str>,
    mode: SessionChangeMode,
    emit: &F,
) -> Result<(), String>
where
    F: Fn(AcpEvent),
{
    let caps = {
        let mut st = shared.lock().unwrap();
        if st.logged_out {
            return Err(
                "Antigravity ACP is logged out. Log in and open a fresh connection.".into(),
            );
        }
        if st.active_prompt {
            return Err(
                "An Antigravity prompt is already running. Cancel it or wait before switching sessions."
                    .into(),
            );
        }
        if st.config_mutation {
            return Err("Antigravity configuration is still being changed.".into());
        }
        if st.lifecycle_mutation {
            return Err("An Antigravity session lifecycle operation is already running.".into());
        }
        if !st.permissions.is_empty() {
            return Err("An Antigravity permission request is still awaiting an answer.".into());
        }
        if !st.elicitations.is_empty() {
            return Err("An Antigravity follow-up question is still awaiting an answer.".into());
        }
        match &mode {
            SessionChangeMode::Load(_) if !st.capabilities.load_session => {
                return Err("Antigravity ACP does not support loading sessions.".into());
            }
            SessionChangeMode::Resume(_) if !st.capabilities.resume_session => {
                return Err("Antigravity ACP does not support resuming sessions.".into());
            }
            _ => {}
        }
        st.lifecycle_mutation = true;
        st.pending_session = Some(PendingSession {
            target_id: match &mode {
                SessionChangeMode::New => None,
                SessionChangeMode::Load(id) | SessionChangeMode::Resume(id) => Some(id.clone()),
            },
            updates: Vec::new(),
        });
        st.capabilities
    };

    let meta_param = build_system_prompt_meta(append_system_prompt, caps.append_system_prompt);

    let outcome: Result<(String, Vec<SessionConfigOption>, Option<AccountTier>), String> =
        match mode {
            SessionChangeMode::New => {
                let mut req = NewSessionRequest::new(cwd.to_path_buf());
                if caps.additional_directories && !extra_dirs.is_empty() {
                    req = req.additional_directories(extra_dirs.to_vec());
                }
                if let Some(m) = meta_param {
                    req = req.meta(m);
                }
                match tokio::time::timeout(
                    SESSION_REQUEST_TIMEOUT,
                    cx.send_request(req).block_task(),
                )
                .await
                {
                    Ok(Ok(resp)) => Ok((
                        resp.session_id.0.to_string(),
                        resp.config_options.unwrap_or_default(),
                        parse_tier(resp.meta.as_ref()),
                    )),
                    Ok(Err(err)) => {
                        let stderr = shared.lock().unwrap().stderr_tail.clone();
                        Err(explain_error(&err.message, Some(err.code.into()), &stderr))
                    }
                    Err(_) => Err(
                        "Antigravity ACP session/new timed out after 30 seconds.".to_string(),
                    ),
                }
            }
            SessionChangeMode::Load(target_id) => {
                let mut req = LoadSessionRequest::new(target_id.clone(), cwd.to_path_buf());
                if caps.additional_directories && !extra_dirs.is_empty() {
                    req = req.additional_directories(extra_dirs.to_vec());
                }
                if let Some(m) = meta_param {
                    req = req.meta(m);
                }
                match tokio::time::timeout(
                    SESSION_REQUEST_TIMEOUT,
                    cx.send_request(req).block_task(),
                )
                .await
                {
                    Ok(Ok(resp)) => Ok((
                        target_id,
                        resp.config_options.unwrap_or_default(),
                        parse_tier(resp.meta.as_ref()),
                    )),
                    Ok(Err(err)) => {
                        let stderr = shared.lock().unwrap().stderr_tail.clone();
                        Err(explain_error(&err.message, Some(err.code.into()), &stderr))
                    }
                    Err(_) => Err(
                        "Antigravity ACP session/load timed out after 30 seconds.".to_string(),
                    ),
                }
            }
            SessionChangeMode::Resume(target_id) => {
                let mut req = ResumeSessionRequest::new(target_id.clone(), cwd.to_path_buf());
                if caps.additional_directories && !extra_dirs.is_empty() {
                    req = req.additional_directories(extra_dirs.to_vec());
                }
                if let Some(m) = meta_param {
                    req = req.meta(m);
                }
                match tokio::time::timeout(
                    SESSION_REQUEST_TIMEOUT,
                    cx.send_request(req).block_task(),
                )
                .await
                {
                    Ok(Ok(resp)) => Ok((
                        target_id,
                        resp.config_options.unwrap_or_default(),
                        parse_tier(resp.meta.as_ref()),
                    )),
                    Ok(Err(err)) => {
                        let stderr = shared.lock().unwrap().stderr_tail.clone();
                        Err(explain_error(&err.message, Some(err.code.into()), &stderr))
                    }
                    Err(_) => Err(
                        "Antigravity ACP session/resume timed out after 30 seconds.".to_string(),
                    ),
                }
            }
        };

    match outcome {
        Ok((sid, config_options, tier)) => {
            let (meta, updates) = commit_session_state(shared, sid.clone(), config_options, tier);
            shared.lock().unwrap().lifecycle_mutation = false;
            emit(AcpEvent::SessionChanged(sid));
            for u in updates {
                emit(AcpEvent::Update(u));
            }
            emit(AcpEvent::Metadata(meta));
            Ok(())
        }
        Err(err) => {
            let mut st = shared.lock().unwrap();
            st.pending_session = None;
            st.lifecycle_mutation = false;
            Err(err)
        }
    }
}

async fn reap_child(child: &mut tokio::process::Child, pid: Option<u32>) {
    if tokio::time::timeout(SHUTDOWN_GRACE, child.wait())
        .await
        .is_ok()
    {
        kill_process_group(pid, libc::SIGKILL);
        return;
    }
    kill_process_group(pid, libc::SIGTERM);
    if tokio::time::timeout(TERMINATE_TIMEOUT, child.wait())
        .await
        .is_ok()
    {
        kill_process_group(pid, libc::SIGKILL);
        return;
    }
    kill_process_group(pid, libc::SIGKILL);
    let _ = child.kill().await;
    let _ = tokio::time::timeout(TERMINATE_TIMEOUT, child.wait()).await;
}

#[cfg(unix)]
fn kill_process_group(pid: Option<u32>, signal: libc::c_int) {
    if let Some(pid) = pid
        && pid > 0
    {
        // SAFETY: sending a signal to our own spawned process group (`process_group(0)`).
        unsafe {
            libc::kill(-(pid as libc::pid_t), signal);
        }
    }
}

#[cfg(not(unix))]
fn kill_process_group(_pid: Option<u32>, _signal: i32) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cancel_watcher_aborts_spawned_task_on_drop() {
        let (_tx, rx) = oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            let _ = rx.await;
        });
        let guard = CancelWatcher::new(task.abort_handle());
        drop(guard);
        let res = task.await;
        assert!(res.is_err() && res.unwrap_err().is_cancelled());
    }

    #[test]
    fn permission_prompt_event_reuses_cached_render_across_frames() {
        use agent_client_protocol::schema::v1::{
            ToolCallId, ToolCallUpdate, ToolCallUpdateFields,
        };

        let call = ToolCallUpdate::new(
            ToolCallId::new("tc-perm"),
            ToolCallUpdateFields::new()
                .name("run_command")
                .title("cargo test"),
        );
        let perm = PermissionPromptEvent {
            id: "perm-1".into(),
            request: RequestPermissionRequest::new("sess-1", call, Vec::new()),
            render_cache: crate::model::ToolStepCache::default(),
        };
        let cwd = Path::new("/tmp/workspace");
        let r1 = perm.cached_render(cwd);
        let r2 = perm.cached_render(cwd);
        assert!(Arc::ptr_eq(&r1, &r2));
    }
}
