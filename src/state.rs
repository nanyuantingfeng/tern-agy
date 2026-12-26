use std::borrow::Cow;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use agent_client_protocol::schema::v1::SessionInfo;
use tern_sdk::ui::Hunk;

use crate::acp::{AgentAuthentication, AgentMetadata, ConnectionStage};
use crate::draft::Draft;
use crate::files::{DirectoryPreview, WorkspaceEntry};
use crate::follow_up::FollowUpSessionState;
use crate::prefs::UserPrefs;
use crate::tern_window::{
    ProgramStatusBlockedKind, ProgramStatusReport, ProgramStatusState,
};
use crate::reports::{QuotaRow, parse_quota_report};
use crate::ui_format::CachedToolRender;

#[derive(Debug, Clone)]
pub struct ToastNotice {
    pub text: String,
    pub sub: Option<String>,
}

#[derive(Debug, Clone)]
pub enum InspectTarget {
    Text {
        text: Arc<str>,
        truncated: bool,
        path: Option<String>,
    },
    Diff {
        path: String,
        hunks: Arc<Vec<Hunk>>,
    },
    Dir {
        preview: Arc<DirectoryPreview>,
    },
    ImageBlob {
        blob_id: String,
        mime_type: String,
        name: String,
    },
    Tool {
        render: Arc<CachedToolRender>,
    },
}

#[derive(Debug, Clone)]
pub enum Panel {
    Config { id: String },
    Settings,
    Sessions,
    Usage,
    Account,
    SwitchAccount,
    Permissions,
    Help,
    Keys,
    Find,
    Queue,
    Rename,
    Inspect {
        title: String,
        subtitle: Option<String>,
        target: InspectTarget,
    },
    ElicitationUrl {
        request_id: String,
        title: String,
        message: String,
        url: String,
        elicitation_id: String,
    },
    FollowUp,
}

#[derive(Debug, Clone)]
pub struct UiState {
    // Connection & ACP metadata
    pub phase: String,
    pub connection_stage: Option<ConnectionStage>,
    pub connect_started_at: Option<u64>,
    pub agent_connecting: bool,
    pub disconnected: bool,
    pub metadata: AgentMetadata,
    pub authentication: AgentAuthentication,
    pub authentication_known: bool,

    // Turn & operation locks
    pub busy: bool,
    pub cancelling: bool,
    pub steering: bool,
    pub changing_config: bool,
    pub startup_syncing_config: bool,
    pub session_operation: Option<String>,
    pub auth_busy: bool,
    pub quitting: bool,

    // Streaming HUD telemetry
    pub turn_started_at: Option<u64>,
    pub turn_stream_chars: u64,
    pub turn_first_chunk_at: Option<u64>,

    // Current-workspace session catalog
    pub listed_sessions: Vec<SessionInfo>,
    pub next_sessions_cursor: Option<String>,
    pub sessions_loading: bool,
    pub sessions_loaded_at: u64,

    // Workspace @file index
    pub workspace_entries: Vec<WorkspaceEntry>,

    // Modal / picker / preferences overlay state
    pub panel: Option<Panel>,
    pub panel_draft: Draft,
    pub panel_selection: usize,
    pub prefs_page: String,
    pub prefs_focus: Option<String>,
    pub usage_tab: String,
    pub panel_error: String,
    pub settings_child_panel: bool,

    // Official /usage report
    pub report_loading: bool,
    pub report_text: String,
    report_rows_cache: Option<(u64, usize, Option<Vec<QuotaRow>>)>,

    // Composer popup & approval cursor
    pub autocomplete_dismissed: bool,
    pub command_selection: usize,
    pub file_selection: usize,
    pub approval_choice: usize,

    // Follow-up form & local preferences & toast
    pub follow_up: Option<FollowUpSessionState>,
    pub user_prefs: UserPrefs,
    pub toast: Option<ToastNotice>,
}

impl UiState {
    pub fn new(user_prefs: UserPrefs) -> Self {
        Self {
            phase: "Connecting to Antigravity".to_string(),
            connection_stage: None,
            connect_started_at: None,
            agent_connecting: false,
            disconnected: false,
            metadata: AgentMetadata::default(),
            authentication: AgentAuthentication::default(),
            authentication_known: false,
            busy: false,
            cancelling: false,
            steering: false,
            changing_config: false,
            startup_syncing_config: false,
            session_operation: None,
            auth_busy: false,
            quitting: false,
            turn_started_at: None,
            turn_stream_chars: 0,
            turn_first_chunk_at: None,
            listed_sessions: Vec::new(),
            next_sessions_cursor: None,
            sessions_loading: false,
            sessions_loaded_at: 0,
            workspace_entries: Vec::new(),
            panel: None,
            panel_draft: Draft::default(),
            panel_selection: 0,
            prefs_page: "appearance".to_string(),
            prefs_focus: None,
            usage_tab: "overview".to_string(),
            panel_error: String::new(),
            settings_child_panel: false,
            report_loading: false,
            report_text: String::new(),
            report_rows_cache: None,
            autocomplete_dismissed: false,
            command_selection: 0,
            file_selection: 0,
            approval_choice: 0,
            follow_up: None,
            user_prefs,
            toast: None,
        }
    }

    pub fn set_report_text(&mut self, text: String) {
        let hash = hash_str(&text);
        let len = text.len();
        let parsed = parse_quota_report(&text);
        self.report_text = text;
        self.report_rows_cache = Some((hash, len, parsed));
    }

    pub fn quota_rows(&self) -> Option<Cow<'_, [QuotaRow]>> {
        if let Some((cached_hash, cached_len, cached_rows)) = &self.report_rows_cache
            && *cached_len == self.report_text.len()
            && *cached_hash == hash_str(&self.report_text)
        {
            return cached_rows.as_deref().map(Cow::Borrowed);
        }
        parse_quota_report(&self.report_text).map(Cow::Owned)
    }
}

fn hash_str(s: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    s.hash(&mut hasher);
    hasher.finish()
}

#[derive(Debug, Default)]
pub struct ProgramStatusContext<'a> {
    pub permission_title: Option<&'a str>,
    pub elicitation_message: Option<&'a str>,
    pub unseen_completion: Option<UnseenCompletion>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnseenCompletion {
    Done,
    Error,
}

/// Pure projection from UI state + live prompts into Tern OSC 7501 program status.
pub fn derive_program_status(
    state: &UiState,
    ctx: ProgramStatusContext<'_>,
) -> ProgramStatusReport {
    let app = Some("agyx".to_string());
    if let Some(title) = ctx.permission_title {
        return ProgramStatusReport {
            state: ProgramStatusState::Blocked,
            kind: Some(ProgramStatusBlockedKind::Permission),
            msg: Some(if title.is_empty() {
                "Approval required".to_string()
            } else {
                title.to_string()
            }),
            app,
        };
    }
    if let Some(msg) = ctx.elicitation_message {
        return ProgramStatusReport {
            state: ProgramStatusState::Blocked,
            kind: Some(ProgramStatusBlockedKind::Question),
            msg: Some(if msg.is_empty() {
                "Follow-up question".to_string()
            } else {
                msg.to_string()
            }),
            app,
        };
    }
    if state.auth_busy {
        return ProgramStatusReport {
            state: ProgramStatusState::Blocked,
            kind: Some(ProgramStatusBlockedKind::Auth),
            msg: Some("Sign-in in progress".to_string()),
            app,
        };
    }
    if state.busy {
        return ProgramStatusReport {
            state: ProgramStatusState::Working,
            kind: None,
            msg: Some(if state.cancelling {
                "Stopping".to_string()
            } else {
                "Working".to_string()
            }),
            app,
        };
    }
    if state.agent_connecting || state.startup_syncing_config {
        return ProgramStatusReport {
            state: ProgramStatusState::Working,
            kind: None,
            msg: Some("Connecting to Antigravity".to_string()),
            app,
        };
    }
    if let Some(op) = &state.session_operation {
        return ProgramStatusReport {
            state: ProgramStatusState::Working,
            kind: None,
            msg: Some(op.clone()),
            app,
        };
    }
    if state.changing_config {
        return ProgramStatusReport {
            state: ProgramStatusState::Working,
            kind: None,
            msg: Some("Updating configuration".to_string()),
            app,
        };
    }
    if state.disconnected {
        return ProgramStatusReport {
            state: ProgramStatusState::Error,
            kind: None,
            msg: Some(if state.phase.is_empty() {
                "Disconnected".to_string()
            } else {
                state.phase.clone()
            }),
            app,
        };
    }
    match ctx.unseen_completion {
        Some(UnseenCompletion::Error) => ProgramStatusReport {
            state: ProgramStatusState::Error,
            kind: None,
            msg: Some(if state.phase.is_empty() {
                "Prompt failed".to_string()
            } else {
                state.phase.clone()
            }),
            app,
        },
        Some(UnseenCompletion::Done) => ProgramStatusReport {
            state: ProgramStatusState::Done,
            kind: None,
            msg: Some("Turn complete".to_string()),
            app,
        },
        None => ProgramStatusReport {
            state: ProgramStatusState::Idle,
            kind: None,
            msg: None,
            app,
        },
    }
}

use crate::ui_format::compact_single_line;

/// Inputs for projecting the active session into Tern's OSC 2 tab/pane title.
#[derive(Debug, Default)]
pub struct WindowTitleContext<'a> {
    pub workspace_name: &'a str,
    pub local_name: Option<&'a str>,
    pub session_title: Option<&'a str>,
    pub first_user_prompt: Option<&'a str>,
}

fn first_non_empty_line(raw: &str) -> Option<&str> {
    raw.lines().map(str::trim).find(|line| !line.is_empty())
}

/// Pure projection from active session metadata into a concise OSC 2 pane/tab title.
/// Priority: local `/rename` label > ACP session title > first user prompt > workspace fallback.
pub fn derive_window_title(ctx: WindowTitleContext<'_>) -> String {
    let candidate = ctx
        .local_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| ctx.session_title.map(str::trim).filter(|s| !s.is_empty()))
        .or_else(|| ctx.first_user_prompt.and_then(first_non_empty_line));

    if let Some(title) = candidate {
        let compact = compact_single_line(title, 64);
        if !compact.is_empty() {
            return compact;
        }
    }

    let ws = ctx.workspace_name.trim();
    if ws.is_empty() {
        "Antigravity".to_string()
    } else {
        format!("Antigravity · {ws}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derives_osc_7501_status_priority() {
        let mut st = UiState::new(UserPrefs::default());
        assert_eq!(
            derive_program_status(&st, ProgramStatusContext::default()),
            ProgramStatusReport {
                state: ProgramStatusState::Idle,
                kind: None,
                msg: None,
                app: Some("agyx".into()),
            }
        );

        st.busy = true;
        assert_eq!(
            derive_program_status(&st, ProgramStatusContext::default()),
            ProgramStatusReport {
                state: ProgramStatusState::Working,
                kind: None,
                msg: Some("Working".into()),
                app: Some("agyx".into()),
            }
        );

        assert_eq!(
            derive_program_status(
                &st,
                ProgramStatusContext {
                    permission_title: Some("Run bash"),
                    ..Default::default()
                }
            ),
            ProgramStatusReport {
                state: ProgramStatusState::Blocked,
                kind: Some(ProgramStatusBlockedKind::Permission),
                msg: Some("Run bash".into()),
                app: Some("agyx".into()),
            }
        );
    }

    #[test]
    fn derives_window_title_priority_and_fallbacks() {
        // Idle / empty session falls back to workspace name.
        assert_eq!(
            derive_window_title(WindowTitleContext {
                workspace_name: "agyx",
                ..Default::default()
            }),
            "Antigravity · agyx"
        );

        // First user prompt takes effect immediately when a task starts (first non-empty line).
        assert_eq!(
            derive_window_title(WindowTitleContext {
                workspace_name: "agyx",
                first_user_prompt: Some("\n  Fix tool header rendering\nMore details below"),
                ..Default::default()
            }),
            "Fix tool header rendering"
        );

        // ACP session title upgrades the raw user prompt.
        assert_eq!(
            derive_window_title(WindowTitleContext {
                workspace_name: "agyx",
                session_title: Some("Tool header deduplication"),
                first_user_prompt: Some("Fix tool header rendering"),
                ..Default::default()
            }),
            "Tool header deduplication"
        );

        // Explicit local /rename takes highest priority.
        assert_eq!(
            derive_window_title(WindowTitleContext {
                workspace_name: "agyx",
                local_name: Some("UI Polish"),
                session_title: Some("Tool header deduplication"),
                first_user_prompt: Some("Fix tool header rendering"),
            }),
            "UI Polish"
        );
    }
}
