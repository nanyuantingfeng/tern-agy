use std::collections::{HashMap, HashSet};
use std::path::Path;

use tern_sdk::ui::{self, Node, View};
use tern_sdk::wire::Edit;

use crate::acp::{AgentPromptCapabilities, AgentSessionCapabilities, PermissionPromptEvent};
use crate::commands::Command;
use crate::context_budget::DraftContextBudget;
use crate::files::WorkspaceEntry;
use crate::model::{AgentPlan, TranscriptEntry};
use crate::permissions::SessionAllowRule;
use crate::session_state::SessionUiState;
use crate::state::{InspectTarget, Panel, UiState};
use crate::ui_format::ResponsiveLayout;

#[derive(Debug, Clone)]
pub enum Msg {
    // Composer & draft
    FocusDraft,
    EditDraft(Edit),
    UndoDraft,
    SendDraft,
    SteerDraft,
    StopTurn,
    Reconnect,
    RetryLastPrompt,

    // Autocomplete & attachments
    ChooseCommand(Command),
    AttachEntry(WorkspaceEntry),
    RemoveFile(String),
    RemoveDir(String),
    RemoveImage(String),
    AnnotateImage {
        path: String,
        value: serde_json::Value,
    },
    InspectFile(String),
    InspectDir(String),
    InspectTarget {
        title: String,
        subtitle: Option<String>,
        target: InspectTarget,
    },
    OpenSplit {
        path: String,
        line: Option<u32>,
    },
    CopyText(String),

    // Transcript folds & history
    LoadMoreHistory(usize),
    ToggleThought {
        entry_id: String,
        expanded: bool,
    },
    ToggleTool {
        entry_id: String,
        collapsed: bool,
    },
    ToggleWorkGroup {
        group_id: String,
        expanded: bool,
    },

    // Permissions
    AnswerPermission {
        request_id: String,
        option_id: Option<String>,
        remember_rules: Vec<SessionAllowRule>,
    },
    ClearSessionAllowRules,

    // Queue
    SendQueuedHead,
    SendAllQueued,
    SteerQueued(usize),
    SteerAllQueued,
    EditQueued(usize),
    DropQueued(usize),
    MoveQueued {
        from: usize,
        to: usize,
    },

    // Panels & pickers
    OpenPanel(Panel),
    OpenSettingsChild(Panel),
    OpenUsage,
    ClosePanel,
    FocusPanelInput(String),
    EditPanelDraft(Edit),
    SelectConfigValue {
        config_id: String,
        value: String,
    },
    ToggleConfigBool {
        config_id: String,
        value: bool,
    },
    SelectSession(String),
    RefreshSessions,
    LoadMoreSessions,
    StartNewSession,
    CloseOtherSession(String),
    SetUsageTab(String),
    RefreshUsageReport,
    SelectPrefsPage(String),
    ChangePref {
        key: String,
        name: Option<String>,
        value: serde_json::Value,
        on: Option<bool>,
        checked: Option<bool>,
    },
    PrefsAction {
        act: String,
        item: Option<String>,
        value: Option<serde_json::Value>,
    },
    StartTerminalLogin {
        method_index: usize,
    },
    ConfirmSwitchAccount,
    SubmitRename(Option<String>),
    RevealEntry(String),
    OpenExternalUrl(String),

    // Follow-up / elicitation modal
    FollowUpSelectField(usize),
    FollowUpChooseOption {
        field: String,
        value: String,
        multi: bool,
    },
    FollowUpSetBool {
        field: String,
        value: bool,
    },
    FollowUpEditText {
        field: String,
        edit: Edit,
    },
    FollowUpSubmit,
    FollowUpDecline,
    FollowUpCancel,
    ElicitationUrlDone {
        request_id: String,
    },
    ElicitationUrlCancel {
        request_id: String,
    },
}

pub struct RenderCtx<'a> {
    pub state: &'a UiState,
    pub cwd: &'a Path,
    pub executable: &'a str,
    pub sandbox_enabled: bool,
    pub agent_name: Option<&'a str>,
    pub additional_dirs: usize,
    pub active_session_id: &'a str,
    pub has_agent: bool,
    pub capabilities: AgentSessionCapabilities,
    pub prompt_capabilities: AgentPromptCapabilities,
    pub entries: &'a [TranscriptEntry],
    pub session_state: &'a SessionUiState,
    pub session_names: &'a HashMap<String, String>,
    pub ignored_paths: &'a HashSet<String>,
    pub permissions: &'a [PermissionPromptEvent],
    pub suggestions: &'a [Command],
    pub at_matches: &'a [WorkspaceEntry],
    pub active_plan: Option<&'a AgentPlan>,
    pub draft_budget: Option<&'a DraftContextBudget>,
    pub agent_avatar_blob: Option<&'a str>,
    pub image_blobs: &'a HashMap<String, String>,
    pub can_annotate_images: bool,
    pub layout: ResponsiveLayout,
    pub now_ms: u64,
    pub hud_age_ms: i64,
    pub stream_rate: Option<u64>,
}

pub fn render_view(ctx: &RenderCtx<'_>) -> View<Msg> {
    let main_node = crate::ui_transcript::render_main(ctx);
    let dock_node = crate::ui_composer::render_dock(ctx);

    let mut layer_children: Vec<Node<Msg>> = Vec::new();
    if let Some(panel_node) = crate::ui_panels::render_panel(ctx) {
        layer_children.push(panel_node);
    } else if let Some(ac_node) = crate::ui_composer::render_autocomplete_overlay(ctx) {
        layer_children.push(ac_node);
    }
    if let Some(toast) = &ctx.state.toast {
        let mut t = ui::toast(&toast.text).key("toast").ttl(3500u64);
        if let Some(sub) = &toast.sub {
            t = t.sub(sub);
        }
        layer_children.push(t.into());
    }

    let mut view = View::new().main(main_node).dock(dock_node);
    if !layer_children.is_empty() {
        view = view.layer(layer_children);
    }
    view
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Conversation;
    use crate::prefs::UserPrefs;
    use crate::ui_composer::DOCK_DRAFT_ID;
    use agent_client_protocol::schema::v1::{
        ContentBlock, ContentChunk, SessionConfigOption, SessionConfigSelectOption,
        SessionConfigSelectOptions, SessionUpdate, TextContent, UsageUpdate,
    };
    use tern_sdk::reconcile::{Doc, Tree};

    fn find_node<'a>(node: &'a Tree, id: &str) -> Option<&'a Tree> {
        if node.id() == id {
            return Some(node);
        }
        for child in node.children() {
            if let Some(found) = find_node(child, id) {
                return Some(found);
            }
        }
        None
    }

    #[test]
    fn renders_omp_session_tree_with_matching_ids_and_roles() {
        let mut state = UiState::new(UserPrefs::default());
        state.phase = "Ready".to_string();
        state.metadata.usage = Some(UsageUpdate::new(10_000, 1_000_000));
        state.metadata.config_options = vec![
            SessionConfigOption::select(
                "model",
                "Model",
                "gemini-4-neon",
                SessionConfigSelectOptions::Ungrouped(vec![SessionConfigSelectOption::new(
                    "gemini-4-neon",
                    "Gemini 4 Neon",
                )]),
            ),
            SessionConfigOption::select(
                "mode",
                "Mode",
                "auto",
                SessionConfigSelectOptions::Ungrouped(vec![SessionConfigSelectOption::new(
                    "auto", "Auto",
                )]),
            ),
        ];

        let mut conv = Conversation::new();
        conv.start_prompt("你好，帮我检查代码".into(), Some("21:00".into()), 1_000);
        conv.update(
            &SessionUpdate::AgentThoughtChunk(ContentChunk::new(ContentBlock::Text(
                TextContent::new("Checking Rust modules"),
            ))),
            1_050,
            None,
        );
        conv.update(
            &SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(
                TextContent::new(
                    r#"# 检查完成

所有测试均已通过。"#,
                ),
            ))),
            1_100,
            Some("21:00".into()),
        );
        conv.finish_turn(1_200, false);

        let session_state = SessionUiState::new("sess-1", None);
        let session_names = HashMap::new();
        let ignored_paths = HashSet::new();
        let image_blobs = HashMap::new();
        let cwd = Path::new("/tmp");

        let ctx = RenderCtx {
            state: &state,
            cwd,
            executable: "agy",
            sandbox_enabled: true,
            agent_name: None,
            additional_dirs: 0,
            active_session_id: "sess-1",
            has_agent: true,
            capabilities: AgentSessionCapabilities::default(),
            prompt_capabilities: AgentPromptCapabilities::default(),
            entries: &conv.entries,
            session_state: &session_state,
            session_names: &session_names,
            ignored_paths: &ignored_paths,
            permissions: &[],
            suggestions: &[],
            at_matches: &[],
            active_plan: None,
            draft_budget: None,
            agent_avatar_blob: None,
            image_blobs: &image_blobs,
            can_annotate_images: false,
            layout: ResponsiveLayout::compute(120, 40),
            now_ms: 1_200,
            hud_age_ms: 0,
            stream_rate: None,
        };

        let view = render_view(&ctx);
        let doc = Doc::from_view(view).expect("render_view must reconcile cleanly");
        let ops = Doc::new().ops(&doc, "s0");
        let json = serde_json::to_string(&ops).expect("ops serialize");

        // Verify OMP composer structure & exact draft focus/caret anchor ID.
        let draft_node = doc
            .regions()
            .iter()
            .flatten()
            .find_map(|c| find_node(c, DOCK_DRAFT_ID))
            .expect("DOCK_DRAFT_ID must exist in reconciled tree");
        assert_eq!(draft_node.kind(), "editor");

        assert!(json.contains("\"role\":\"omp.editor\""));
        assert!(json.contains("\"role\":\"omp.composer.context\""));
        assert!(json.contains("\"role\":\"omp.composer.bar\""));
        assert!(json.contains("\"role\":\"agy.composer.send\""));
        assert!(json.contains("\"composerPart\":\"composer\""));
        assert!(json.contains("\"chatPart\":\"prompt\""));
        assert!(json.contains("\"chatPart\":\"thought\""));
        assert!(json.contains("\"chatPart\":\"reply\""));
        assert!(json.contains("检查完成"));
        assert!(!json.contains("\"menu\":"));
    }

    #[test]
    fn renders_settings_usage_and_account_panels_matching_ts_parity() {
        let mut state = UiState::new(UserPrefs::default());
        state.phase = "Ready".to_string();
        state.metadata.usage = Some(UsageUpdate::new(120_000, 1_048_576));
        state.metadata.tier = Some(crate::acp::AccountTier {
            name: "Google AI Ultra".to_string(),
            id: Some("ultra".to_string()),
            upgrade_uri: None,
        });
        state.report_text = r#"Quota:
Gemini 3 / 4       High     85%         2099-01-01 00:00 UTC
Claude Sonnet      Medium   40%         2099-01-01 02:00 UTC
"#
        .to_string();

        let session_state = SessionUiState::new("sess-1", None);
        let session_names = HashMap::new();
        let ignored_paths = HashSet::new();
        let image_blobs = HashMap::new();
        let cwd = Path::new("/tmp/agyx");

        let render_json = |st: &UiState| {
            let ctx = RenderCtx {
                state: st,
                cwd,
                executable: "agy",
                sandbox_enabled: true,
                agent_name: None,
                additional_dirs: 0,
                active_session_id: "sess-1",
                has_agent: true,
                capabilities: AgentSessionCapabilities::default(),
                prompt_capabilities: AgentPromptCapabilities::default(),
                entries: &[],
                session_state: &session_state,
                session_names: &session_names,
                ignored_paths: &ignored_paths,
                permissions: &[],
                suggestions: &[],
                at_matches: &[],
                active_plan: None,
                draft_budget: None,
                agent_avatar_blob: None,
                image_blobs: &image_blobs,
                can_annotate_images: false,
                layout: ResponsiveLayout::compute(120, 40),
                now_ms: 1_700_000_000_000,
                hud_age_ms: 0,
                stream_rate: None,
            };
            let doc = Doc::from_view(render_view(&ctx)).expect("panel reconciles");
            serde_json::to_string(&Doc::new().ops(&doc, "s0")).unwrap()
        };

        // 1. Settings: 4 pages, leads, per-page section filtering + sandbox switch
        state.panel = Some(Panel::Settings);
        state.prefs_page = "appearance".to_string();
        let s_json = render_json(&state);
        assert!(s_json.contains("Appearance & UI"));
        assert!(s_json.contains("Session & Model"));
        assert!(s_json.contains("Permissions & Sandbox"));
        assert!(s_json.contains("Keybindings"));
        assert!(s_json.contains("Composer & Dock"));
        assert!(!s_json.contains("Model Defaults & Memory"));

        state.prefs_page = "session".to_string();
        let ss_json = render_json(&state);
        assert!(ss_json.contains("Model Defaults & Memory"));
        assert!(!ss_json.contains("Composer & Dock"));

        state.prefs_page = "permissions".to_string();
        let sp_json = render_json(&state);
        assert!(sp_json.contains("Sandbox mode (--sandbox)"));
        assert!(!sp_json.contains("Model Defaults & Memory"));

        // 2. Usage: 3 tabs, ring meters, stats, quota bar table
        state.panel = Some(Panel::Usage);
        state.usage_tab = "overview".to_string();
        let u_json = render_json(&state);
        assert!(u_json.contains("\"Overview\""));
        assert!(u_json.contains("\"Details\""));
        assert!(u_json.contains("\"Raw report\""));
        assert!(u_json.contains("\"ring\""));
        assert!(u_json.contains("Tightest quota"));
        assert!(u_json.contains("Quota bar"));

        state.usage_tab = "details".to_string();
        let ud_json = render_json(&state);
        assert!(ud_json.contains("Account & connection"));
        assert!(ud_json.contains("Active session & runtime"));
        assert!(ud_json.contains("1,048,576"));

        // 3. Account: structured kv + choices list
        state.panel = Some(Panel::Account);
        let a_json = render_json(&state);
        assert!(a_json.contains("Account & sign-in"));
        assert!(a_json.contains("Cached snapshot"));
        assert!(a_json.contains("Quota and usage"));
        assert!(a_json.contains("Back to conversation"));
    }

    #[test]
    fn permission_card_offers_allow_always_by_default_and_deduplicates_command_title() {
        use crate::permissions::{build_approval_choices, default_approval_choice_index};
        use agent_client_protocol::schema::v1::{
            PermissionOption, PermissionOptionId, PermissionOptionKind, RequestPermissionRequest,
            ToolCallId, ToolCallUpdate, ToolCallUpdateFields,
        };

        let cwd = Path::new("/tmp/agyx");

        // Case 1: Server already offers AllowAlways.
        let cmd = "agy --help && echo \"--- ACP ---\" && agy acp --help";
        let options = vec![
            PermissionOption::new(
                PermissionOptionId::new("allow_once"),
                "Allow once",
                PermissionOptionKind::AllowOnce,
            ),
            PermissionOption::new(
                PermissionOptionId::new("allow_always"),
                "Always allow",
                PermissionOptionKind::AllowAlways,
            ),
            PermissionOption::new(
                PermissionOptionId::new("reject_once"),
                "Deny",
                PermissionOptionKind::RejectOnce,
            ),
        ];

        let tool_call = ToolCallUpdate::new(
            ToolCallId::new("tc-1"),
            ToolCallUpdateFields::new()
                .title(cmd)
                .raw_input(serde_json::json!({ "CommandLine": cmd })),
        );
        let req = RequestPermissionRequest::new("sess-1", tool_call, options);
        let choices = build_approval_choices(&req, cwd);
        assert_eq!(default_approval_choice_index(&choices), 1);
        let perm = PermissionPromptEvent {
            id: "perm-1".to_string(),
            request: req,
            render_cache: Default::default(),
        };

        let mut state = UiState::new(UserPrefs::default());
        state.phase = "Working".to_string();
        state.approval_choice = default_approval_choice_index(&choices);

        let session_state = SessionUiState::new("sess-1", None);
        let session_names = HashMap::new();
        let ignored_paths = HashSet::new();
        let image_blobs = HashMap::new();
        let perms = [perm];

        let ctx = RenderCtx {
            state: &state,
            cwd,
            executable: "agy",
            sandbox_enabled: false,
            agent_name: None,
            additional_dirs: 0,
            active_session_id: "sess-1",
            has_agent: true,
            capabilities: AgentSessionCapabilities::default(),
            prompt_capabilities: AgentPromptCapabilities::default(),
            entries: &[],
            session_state: &session_state,
            session_names: &session_names,
            ignored_paths: &ignored_paths,
            permissions: &perms,
            suggestions: &[],
            at_matches: &[],
            active_plan: None,
            draft_budget: None,
            agent_avatar_blob: None,
            image_blobs: &image_blobs,
            can_annotate_images: false,
            layout: ResponsiveLayout::compute(120, 40),
            now_ms: 1_200,
            hud_age_ms: 0,
            stream_rate: None,
        };

        let doc = Doc::from_view(render_view(&ctx)).expect("approval card reconciles");
        let ops = Doc::new().ops(&doc, "s0");
        let json = serde_json::to_string(&ops).unwrap();

        assert!(json.contains("Allow once"));
        assert!(json.contains("Always allow"));
        assert!(json.contains("Deny"));
        assert!(json.contains("\"title\":\"Run\""));
        assert!(json.contains("\"target\":\"agy --help && echo"));
        let allow_always_idx = json.find("allow_always").expect("allow_always node");
        let slice = &json[allow_always_idx..allow_always_idx.saturating_add(260).min(json.len())];
        assert!(slice.contains("\"on\":true"));
        assert!(slice.contains("\"variant\":\"primary\""));

        // Case 2: Actual `agy acp` 1.5.x server offering only Allow (allow_once) + Deny (reject_once).
        let git_cmd = "git status -sb && git log -1 --oneline";
        let git_call = ToolCallUpdate::new(
            ToolCallId::new("tc-2"),
            ToolCallUpdateFields::new()
                .title(git_cmd)
                .raw_input(serde_json::json!({ "CommandLine": git_cmd })),
        );
        let git_req = RequestPermissionRequest::new(
            "sess-1",
            git_call,
            vec![
                PermissionOption::new(
                    PermissionOptionId::new("allow"),
                    "Allow",
                    PermissionOptionKind::AllowOnce,
                ),
                PermissionOption::new(
                    PermissionOptionId::new("deny"),
                    "Deny",
                    PermissionOptionKind::RejectOnce,
                ),
            ],
        );
        let git_choices = build_approval_choices(&git_req, cwd);
        assert_eq!(default_approval_choice_index(&git_choices), 0);
        let mut git_state = state.clone();
        git_state.approval_choice = default_approval_choice_index(&git_choices);
        let git_perms = [PermissionPromptEvent {
            id: "perm-2".to_string(),
            request: git_req,
            render_cache: Default::default(),
        }];
        let git_ctx = RenderCtx {
            permissions: &git_perms,
            state: &git_state,
            ..ctx
        };
        let git_doc = Doc::from_view(render_view(&git_ctx)).expect("2-option approval card reconciles");
        let git_json = serde_json::to_string(&Doc::new().ops(&git_doc, "s0")).unwrap();

        assert!(git_json.contains("Always allow (session)"));
        assert!(git_json.contains("Always allow git status, git log"));
        assert!(git_json.contains("Allow once"));
        assert!(git_json.contains("Deny"));
        // Short single-line command appears in header target, NOT duplicated as a code block or raw JSON.
        assert!(git_json.contains("\"target\":\"git status -sb && git log -1 --oneline\""));
        assert!(!git_json.contains("\"lang\":\"sh\""));
        assert!(!git_json.contains("\"lang\":\"json\""));
    }

    #[test]
    fn long_command_tool_step_deduplicates_title_and_sets_raw_command_prop() {
        use crate::model::ToolStep;
        use agent_client_protocol::schema::v1::{
            ToolCallId, ToolCallStatus, ToolCallUpdate, ToolCallUpdateFields,
        };

        let cwd = Path::new("/Users/gongyanyu/Repositories/my/agyx");
        let long_cmd = "wechatide -c agy automation_runtime_info --project /Users/gongyanyu/Repositories/work/miniprogram-app --verbose";
        let step = ToolStep {
            id: "tool-long".to_string(),
            call: std::sync::Arc::new(ToolCallUpdate::new(
                ToolCallId::new("tc-long"),
                ToolCallUpdateFields::new()
                    .name("run_command")
                    .title(long_cmd)
                    .status(ToolCallStatus::Completed)
                    .raw_input(serde_json::json!({ "CommandLine": long_cmd })),
            )),
            approved: None,
            started_at: Some(1_000),
            ended_at: Some(12_700),
            cache: Default::default(),
        };
        let entries = [TranscriptEntry::Tool(Box::new(step))];
        let state = UiState::new(UserPrefs::default());
        let session_state = SessionUiState::new("sess-1", None);
        let session_names = HashMap::new();
        let ignored_paths = HashSet::new();
        let image_blobs = HashMap::new();
        let ctx = RenderCtx {
            state: &state,
            cwd,
            executable: "agy",
            sandbox_enabled: true,
            agent_name: None,
            additional_dirs: 0,
            active_session_id: "sess-1",
            has_agent: true,
            capabilities: AgentSessionCapabilities::default(),
            prompt_capabilities: AgentPromptCapabilities::default(),
            entries: &entries,
            session_state: &session_state,
            session_names: &session_names,
            ignored_paths: &ignored_paths,
            permissions: &[],
            suggestions: &[],
            at_matches: &[],
            active_plan: None,
            draft_budget: None,
            agent_avatar_blob: None,
            image_blobs: &image_blobs,
            can_annotate_images: false,
            layout: ResponsiveLayout::compute(120, 40),
            now_ms: 13_000,
            hud_age_ms: 0,
            stream_rate: None,
        };
        let doc = Doc::from_view(render_view(&ctx)).expect("tool step reconciles");
        let json = serde_json::to_string(&Doc::new().ops(&doc, "s0")).unwrap();

        assert!(json.contains("\"title\":\"Run\""));
        assert!(json.contains("\"targetKind\":\"command\""));
        assert!(json.contains(&format!("\"command\":\"{long_cmd}\"")));
        assert!(!json.contains("\"title\":\"wechatide"));
    }

    #[test]
    fn panel_input_focus_ids_match_reconciled_tree_nodes() {
        use crate::draft::Draft;
        use crate::follow_up::{FollowUpSessionState, QuestionField, QuestionFieldKind};
        use crate::ui_panels::{
            PANEL_CONFIG_FILTER_INPUT_ID, PANEL_FIND_INPUT_ID, PANEL_HELP_INPUT_ID, PANEL_PREFS_ID,
            PANEL_RENAME_INPUT_ID, PANEL_SESSIONS_INPUT_ID, follow_up_input_id,
        };

        let mut state = UiState::new(UserPrefs::default());
        state.panel_draft = Draft {
            text: "hello".to_string(),
            cursor: 5,
            anchor: None,
        };
        let many_opts: Vec<_> = (0..8)
            .map(|i| SessionConfigSelectOption::new(format!("opt-{i}"), format!("Option {i}")))
            .collect();
        state.metadata.config_options = vec![SessionConfigOption::select(
            "model",
            "Model",
            "opt-0",
            SessionConfigSelectOptions::Ungrouped(many_opts),
        )];
        state.follow_up = Some(FollowUpSessionState::new(
            "elicit-1".to_string(),
            "Questions".to_string(),
            "Please answer".to_string(),
            vec![QuestionField {
                name: "title".to_string(),
                label: "Title".to_string(),
                description: None,
                required: true,
                kind: QuestionFieldKind::Text {
                    default_value: None,
                    min_length: None,
                    max_length: None,
                },
            }],
        ));

        let session_state = SessionUiState::new("sess-1", None);
        let session_names = HashMap::new();
        let ignored_paths = HashSet::new();
        let image_blobs = HashMap::new();
        let cwd = Path::new("/tmp/agyx");

        let assert_focus_node = |st: &UiState, expected_id: &str, expected_kind: &str| {
            let ctx = RenderCtx {
                state: st,
                cwd,
                executable: "agy",
                sandbox_enabled: true,
                agent_name: None,
                additional_dirs: 0,
                active_session_id: "sess-1",
                has_agent: true,
                capabilities: AgentSessionCapabilities::default(),
                prompt_capabilities: AgentPromptCapabilities::default(),
                entries: &[],
                session_state: &session_state,
                session_names: &session_names,
                ignored_paths: &ignored_paths,
                permissions: &[],
                suggestions: &[],
                at_matches: &[],
                active_plan: None,
                draft_budget: None,
                agent_avatar_blob: None,
                image_blobs: &image_blobs,
                can_annotate_images: false,
                layout: ResponsiveLayout::compute(120, 40),
                now_ms: 1_200,
                hud_age_ms: 0,
                stream_rate: None,
            };
            let doc = Doc::from_view(render_view(&ctx)).expect("panel view reconciles");
            let found = doc
                .regions()
                .iter()
                .flatten()
                .find_map(|c| find_node(c, expected_id))
                .unwrap_or_else(|| panic!("expected node id `{expected_id}` in reconciled tree"));
            assert_eq!(found.kind(), expected_kind);
        };

        state.panel = Some(Panel::Rename);
        assert_focus_node(&state, PANEL_RENAME_INPUT_ID, "input");

        state.panel = Some(Panel::Find);
        assert_focus_node(&state, PANEL_FIND_INPUT_ID, "input");

        state.panel = Some(Panel::Sessions);
        assert_focus_node(&state, PANEL_SESSIONS_INPUT_ID, "input");

        state.panel = Some(Panel::Help);
        assert_focus_node(&state, PANEL_HELP_INPUT_ID, "input");

        state.panel = Some(Panel::Config {
            id: "model".to_string(),
        });
        assert_focus_node(&state, PANEL_CONFIG_FILTER_INPUT_ID, "input");

        state.panel = Some(Panel::Settings);
        assert_focus_node(&state, PANEL_PREFS_ID, "prefs");

        state.panel = Some(Panel::FollowUp);
        assert_focus_node(&state, &follow_up_input_id(0), "input");
    }

    #[test]
    fn follow_up_select_options_render_as_vertical_wrapping_option_buttons() {
        use crate::follow_up::{
            FollowUpSessionState, QuestionField, QuestionFieldKind, QuestionOption,
        };

        let mut state = UiState::new(UserPrefs::default());
        state.panel = Some(Panel::FollowUp);
        let long_label = "(Recommended) 渐进式纯 Rust 原生架构（新增独立 Cargo Workspace 实现原生应用与核心引擎，暂保留现有 TS packages）";
        state.follow_up = Some(FollowUpSessionState::new(
            "elicit-wrap".to_string(),
            "Follow-up input requested".to_string(),
            "The agent has 1 question.".to_string(),
            vec![
                QuestionField {
                    name: "arch".to_string(),
                    label: "Choose architecture".to_string(),
                    description: None,
                    required: true,
                    kind: QuestionFieldKind::SingleSelect {
                        options: vec![QuestionOption {
                            value: "gradual".to_string(),
                            label: long_label.to_string(),
                            description: None,
                        }],
                        default_value: None,
                    },
                },
                QuestionField {
                    name: "extras".to_string(),
                    label: "Choose extras".to_string(),
                    description: None,
                    required: false,
                    kind: QuestionFieldKind::MultiSelect {
                        options: vec![QuestionOption {
                            value: "a".to_string(),
                            label: long_label.to_string(),
                            description: None,
                        }],
                        default_value: vec![],
                        min_items: None,
                        max_items: None,
                    },
                },
            ],
        ));

        let session_state = SessionUiState::new("sess-1", None);
        let session_names = HashMap::new();
        let ignored_paths = HashSet::new();
        let image_blobs = HashMap::new();
        let ctx = RenderCtx {
            state: &state,
            cwd: Path::new("/tmp/agyx"),
            executable: "agy",
            sandbox_enabled: true,
            agent_name: None,
            additional_dirs: 0,
            active_session_id: "sess-1",
            has_agent: true,
            capabilities: AgentSessionCapabilities::default(),
            prompt_capabilities: AgentPromptCapabilities::default(),
            entries: &[],
            session_state: &session_state,
            session_names: &session_names,
            ignored_paths: &ignored_paths,
            permissions: &[],
            suggestions: &[],
            at_matches: &[],
            active_plan: None,
            draft_budget: None,
            agent_avatar_blob: None,
            image_blobs: &image_blobs,
            can_annotate_images: false,
            layout: ResponsiveLayout::compute(120, 40),
            now_ms: 1_200,
            hud_age_ms: 0,
            stream_rate: None,
        };

        let doc = Doc::from_view(render_view(&ctx)).expect("follow-up view reconciles");
        let serialized = serde_json::to_string(&Doc::new().ops(&doc, "s0")).unwrap();
        assert!(serialized.contains("\"agy.followup.form\""));
        assert!(serialized.contains("\"agy.followup.options\""));
        assert!(serialized.contains("\"agy.followup.option\""));
        assert!(serialized.contains(long_label));
    }

    #[test]
    fn usage_panel_renders_compact_remaining_report_with_stats_and_table() {
        let mut state = UiState::new(UserPrefs::default());
        state.panel = Some(Panel::Usage);
        state.usage_tab = "overview".to_string();
        state.metadata.usage = Some(UsageUpdate::new(415_000, 1_000_000));
        state.metadata.tier = Some(crate::acp::AccountTier {
            name: "Google AI Ultra".to_string(),
            id: Some("ultra".to_string()),
            upgrade_uri: None,
        });
        state.report_text = "\
Gemini Models Weekly Limit Remaining 78% 2026-12-13T05:43:44Z
Gemini Models Five Hour Limit Remaining 92% 2026-12-09T17:27:37Z
Claude and GPT models Weekly Limit Remaining 100%
Claude and GPT models Five Hour Limit Remaining 100%"
            .to_string();

        let session_state = SessionUiState::new("sess-1", None);
        let session_names = HashMap::new();
        let ignored_paths = HashSet::new();
        let image_blobs = HashMap::new();
        let cwd = Path::new("/tmp/agyx");

        // 2026-12-09T15:58:56Z in epoch ms
        let now_ms = chrono::DateTime::parse_from_rfc3339("2026-12-09T15:58:56Z")
            .unwrap()
            .timestamp_millis() as u64;
        let ctx = RenderCtx {
            state: &state,
            cwd,
            executable: "agy",
            sandbox_enabled: true,
            agent_name: None,
            additional_dirs: 0,
            active_session_id: "sess-1",
            has_agent: true,
            capabilities: AgentSessionCapabilities::default(),
            prompt_capabilities: AgentPromptCapabilities::default(),
            entries: &[],
            session_state: &session_state,
            session_names: &session_names,
            ignored_paths: &ignored_paths,
            permissions: &[],
            suggestions: &[],
            at_matches: &[],
            active_plan: None,
            draft_budget: None,
            agent_avatar_blob: None,
            image_blobs: &image_blobs,
            can_annotate_images: false,
            layout: ResponsiveLayout::compute(120, 40),
            now_ms,
            hud_age_ms: 0,
            stream_rate: None,
        };

        let doc = Doc::from_view(render_view(&ctx)).expect("usage panel reconciles");
        let json = serde_json::to_string(&Doc::new().ops(&doc, "s0")).unwrap();

        assert!(json.contains("\"78%\""));
        assert!(json.contains("in 1h 29m"));
        assert!(json.contains("Quota bar"));
        assert!(json.contains("Five Hour Limit"));
        assert!(json.contains("Claude and GPT models"));
        assert!(json.contains("\"—\""));
        assert!(!json.contains("Unavailable"));
    }

    #[test]
    fn composer_image_chip_enables_tern_annotate_when_supported() {
        use crate::files::LoadedImageAttachment;

        let state = UiState::new(UserPrefs::default());
        let mut session_state = SessionUiState::new("sess-1", None);
        session_state.attached_images.push(LoadedImageAttachment {
            path: "clipboard-1.png".to_string(),
            mime_type: "image/png".to_string(),
            data: std::sync::Arc::from("AAAA"),
            size: 1024,
            width: Some(596),
            height: Some(396),
            index: Some(1),
        });
        let session_names = HashMap::new();
        let ignored_paths = HashSet::new();
        let mut image_blobs = HashMap::new();
        image_blobs.insert("att:clipboard-1.png".to_string(), "blob-sha256".to_string());
        let cwd = Path::new("/tmp/agyx");

        let make_ctx = |can_annotate: bool| RenderCtx {
            state: &state,
            cwd,
            executable: "agy",
            sandbox_enabled: true,
            agent_name: None,
            additional_dirs: 0,
            active_session_id: "sess-1",
            has_agent: true,
            capabilities: AgentSessionCapabilities::default(),
            prompt_capabilities: AgentPromptCapabilities::default(),
            entries: &[],
            session_state: &session_state,
            session_names: &session_names,
            ignored_paths: &ignored_paths,
            permissions: &[],
            suggestions: &[],
            at_matches: &[],
            active_plan: None,
            draft_budget: None,
            agent_avatar_blob: None,
            image_blobs: &image_blobs,
            can_annotate_images: can_annotate,
            layout: ResponsiveLayout::compute(120, 40),
            now_ms: 1_200,
            hud_age_ms: 0,
            stream_rate: None,
        };

        let doc_on = Doc::from_view(render_view(&make_ctx(true))).expect("reconciles");
        let json_on = serde_json::to_string(&Doc::new().ops(&doc_on, "s0")).unwrap();
        assert!(json_on.contains("\"click\":\"annotate\""));
        assert!(json_on.contains("\"blob\":\"blob-sha256\""));

        let doc_off = Doc::from_view(render_view(&make_ctx(false))).expect("reconciles");
        let json_off = serde_json::to_string(&Doc::new().ops(&doc_off, "s0")).unwrap();
        assert!(!json_off.contains("\"click\":\"annotate\""));
    }

    #[test]
    fn busy_composer_and_queue_render_steer_and_batch_actions() {
        use crate::draft::Draft;
        use crate::session_state::QueuedPrompt;

        let mut state = UiState::new(UserPrefs::default());
        state.busy = true;
        let mut session_state = SessionUiState::new(
            "sess-1",
            Some(Draft {
                text: "Wait, keep main.rs unchanged".into(),
                cursor: 28,
                anchor: None,
            }),
        );
        session_state.queued_prompts.push(QueuedPrompt {
            id: "q-1".into(),
            text: "Add unit tests".into(),
            files: Vec::new(),
            dirs: Vec::new(),
            images: Vec::new(),
        });
        session_state.queued_prompts.push(QueuedPrompt {
            id: "q-2".into(),
            text: "Update README".into(),
            files: Vec::new(),
            dirs: Vec::new(),
            images: Vec::new(),
        });
        let session_names = HashMap::new();
        let ignored_paths = HashSet::new();
        let image_blobs = HashMap::new();
        let cwd = Path::new("/tmp/agyx");

        let render_json = |st: &UiState| -> String {
            let ctx = RenderCtx {
                state: st,
                cwd,
                executable: "agy",
                sandbox_enabled: true,
                agent_name: None,
                additional_dirs: 0,
                active_session_id: "sess-1",
                has_agent: true,
                capabilities: AgentSessionCapabilities::default(),
                prompt_capabilities: AgentPromptCapabilities::default(),
                entries: &[],
                session_state: &session_state,
                session_names: &session_names,
                ignored_paths: &ignored_paths,
                permissions: &[],
                suggestions: &[],
                at_matches: &[],
                active_plan: None,
                draft_budget: None,
                agent_avatar_blob: None,
                image_blobs: &image_blobs,
                can_annotate_images: false,
                layout: ResponsiveLayout::compute(120, 40),
                now_ms: 1_200,
                hud_age_ms: 0,
                stream_rate: None,
            };
            let doc = Doc::from_view(render_view(&ctx)).expect("reconciles");
            serde_json::to_string(&Doc::new().ops(&doc, "s0")).unwrap()
        };

        // Busy state shows Steer + Queue in composer bar and Steer all (2) on queue strip.
        let json_busy = render_json(&state);
        assert!(json_busy.contains("\"Steer\""));
        assert!(json_busy.contains("\"Queue\""));
        assert!(json_busy.contains("\"Steer all (2)\""));

        // Idle state shows Send all (2) + Send #1 on queue strip.
        state.busy = false;
        let json_idle = render_json(&state);
        assert!(json_idle.contains("\"Send all (2)\""));
        assert!(json_idle.contains("\"Send #1\""));

        // Settings panel exposes queueDelivery control defaulting to batch-all.
        state.panel = Some(Panel::Settings);
        let json_settings = render_json(&state);
        assert!(json_settings.contains("\"queueDelivery\""));
        assert!(json_settings.contains("\"batch-all\""));
    }
}
