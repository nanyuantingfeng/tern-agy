use std::collections::HashMap;

use agent_client_protocol::schema::v1::{SessionConfigKind, SessionConfigOption};
use tern_sdk::spans;
use tern_sdk::ui::{
    self, Align, Anchor, Bound, ButtonSize, ButtonVariant, ChoiceOption, ChoiceStyle, Column,
    Control, DiffMode, Extent, Gap, InputVariant, Justify, MeterCell, MeterStyle, Node,
    OverlaySize, PrefsPage, PrefsRow, PrefsSection, ScrollBar, Size, SpinnerStyle, StatItem,
    TableRow, TabsVariant, TextAlign, Thresholds, Token, Tone, Wrap,
};

use crate::auth::terminal_login_problem;
use crate::commands::{
    CommandCategory, command_catalog, command_category, config_label, config_values,
    filter_commands, find_mode_option, find_model_option, find_thinking_option,
};
use crate::follow_up::{QuestionAnswerValue, QuestionFieldKind};
use crate::model::{ToolStep, ToolStepCache};
use crate::prefs::{
    DEFAULT_MODE_ID, DEFAULT_MODEL_ID, DEFAULT_THINKING_ID, DiffMode as DiffModePref, MotionPref,
    QueueDelivery, ToolDisplay as ToolDisplayPref, TranscriptDensity, UserPrefs,
};
use crate::state::{InspectTarget, Panel};
use crate::ui_composer::DOCK_DRAFT_ID;
use crate::ui_transcript::render_tool_body_nodes;
use crate::ui::{Msg, RenderCtx};
use crate::ui_format::{
    ContextUsageSummary, QuotaSummary, compact_single_line, format_commas,
    format_compact_workspace_path, format_context_usage, format_quota_reset_countdown,
    format_quota_reset_display, search_transcript, select_soonest_quota_reset,
    summarize_quota_rows,
};

pub const PANEL_CONFIG_FILTER_INPUT_ID: &str = "layer.panel-config.filter";
pub const PANEL_PREFS_ID: &str = "layer.prefs";
pub const PANEL_SESSIONS_INPUT_ID: &str = "layer.panel-sessions.search";
pub const PANEL_HELP_INPUT_ID: &str = "layer.panel-help.search";
pub const PANEL_FIND_INPUT_ID: &str = "layer.panel-find.search";
pub const PANEL_RENAME_INPUT_ID: &str = "layer.panel-rename.name";

pub fn follow_up_input_id(idx: usize) -> String {
    format!("layer.panel-followup.scroll.form.field-{idx}.fu-field-{idx}")
}

fn panel_draft_input(
    key: &'static str,
    focus_id: &'static str,
    draft: &crate::draft::Draft,
    placeholder: impl Into<String>,
) -> ui::Input<Msg> {
    let mut inp = ui::input()
        .key(key)
        .text(draft.text.clone())
        .cursor(draft.cursor)
        .placeholder(placeholder.into())
        .variant(InputVariant::Field)
        .on_focus(Msg::FocusPanelInput(focus_id.to_string()))
        .on_edit(|ed| Msg::EditPanelDraft(ed.clone()));
    if let Some(anchor) = draft.anchor {
        inp = inp.anchor(anchor);
    }
    inp
}

pub fn render_panel(ctx: &RenderCtx<'_>) -> Option<Node<Msg>> {
    let panel = ctx.state.panel.as_ref()?;
    Some(match panel {
        Panel::Config { id } => render_config_panel(ctx, id),
        Panel::Settings => render_settings_panel(ctx),
        Panel::Sessions => render_sessions_panel(ctx),
        Panel::Usage => render_usage_panel(ctx),
        Panel::Account => render_account_panel(ctx, false),
        Panel::SwitchAccount => render_account_panel(ctx, true),
        Panel::Permissions => render_permissions_panel(ctx),
        Panel::Help => render_help_panel(ctx),
        Panel::Keys => render_keys_panel(ctx),
        Panel::Find => render_find_panel(ctx),
        Panel::Queue => render_queue_panel(ctx),
        Panel::Rename => render_rename_panel(ctx),
        Panel::Inspect {
            title,
            subtitle,
            target,
        } => render_inspect_panel(ctx, title, subtitle.as_deref(), target),
        Panel::ElicitationUrl {
            request_id,
            title,
            message,
            url,
            ..
        } => render_elicitation_url_panel(request_id, title, message, url),
        Panel::FollowUp => render_follow_up_panel(ctx),
    })
}

fn close_button() -> ui::Button<Msg> {
    ui::button("Close")
        .size(ButtonSize::Sm)
        .variant(ButtonVariant::Quiet)
        .keys(["esc"])
        .on_click(Msg::ClosePanel)
}

fn render_config_panel(ctx: &RenderCtx<'_>, config_id: &str) -> Node<Msg> {
    let state = ctx.state;
    let opt = state
        .metadata
        .config_options
        .iter()
        .find(|o| o.id.0.as_ref() == config_id);

    let Some(opt) = opt else {
        return ui::overlay::<Msg>()
            .key("panel-config")
            .anchor(Anchor::Center)
            .size(OverlaySize::Md)
            .modal(true)
            .head("Configuration")
            .end(close_button())
            .child(ui::text("Option is not advertised by this session."))
            .into();
    };

    match &opt.kind {
        SessionConfigKind::Boolean(b) => {
            let cur = b.current_value;
            let mut ov = ui::overlay::<Msg>()
                .key("panel-config")
                .anchor(Anchor::Center)
                .size(OverlaySize::Sm)
                .modal(true)
                .head(opt.name.clone())
                .end(close_button());
            if let Some(desc) = &opt.description {
                ov = ov.child(ui::text(spans![ui::span(desc.clone()).style(Token::Muted)]));
            }
            ov = ov.child(
                ui::row()
                    .gap(Gap::Sm)
                    .child(
                        ui::button(if cur { "Turn Off" } else { "Turn On" })
                            .variant(ButtonVariant::Primary)
                            .on_click(Msg::ToggleConfigBool {
                                config_id: config_id.to_string(),
                                value: !cur,
                            }),
                    )
                    .child(close_button()),
            );
            ov.into()
        }
        SessionConfigKind::Select(sel) => {
            let current_val = sel.current_value.0.as_ref();
            let values = config_values(opt);
            let needle = state.panel_draft.text.trim().to_ascii_lowercase();
            let filtered: Vec<_> = values
                .iter()
                .filter(|v| {
                    needle.is_empty()
                        || v.name.to_ascii_lowercase().contains(&needle)
                        || v.value.0.to_ascii_lowercase().contains(&needle)
                        || v.description
                            .as_deref()
                            .is_some_and(|d| d.to_ascii_lowercase().contains(&needle))
                })
                .collect();
            let sel_idx = state
                .panel_selection
                .min(filtered.len().saturating_sub(1));

            let mut list = ui::list::<Msg>()
                .key("choices")
                .selected(format!("layer.panel-config.choices.opt-{sel_idx}"))
                .max_lines(ctx.layout.picker_max_lines)
                .empty("No matching options");
            for (idx, choice) in filtered.iter().enumerate() {
                let is_cur = choice.value.0.as_ref() == current_val;
                let mut row = ui::item(choice.name.clone())
                    .key(format!("opt-{idx}"))
                    .on_click(Msg::SelectConfigValue {
                        config_id: config_id.to_string(),
                        value: choice.value.0.to_string(),
                    });
                if let Some(desc) = &choice.description {
                    row = row.detail(desc.clone());
                }
                if is_cur {
                    row = row.value("Current").icon("check");
                }
                list = list.child(row);
            }

            let mut ov = ui::overlay::<Msg>()
                .key("panel-config")
                .anchor(Anchor::Caret(DOCK_DRAFT_ID.to_string()))
                .size(OverlaySize::Md)
                .head(opt.name.clone())
                .end(close_button());
            if values.len() > 6 {
                ov = ov.child(panel_draft_input(
                    "filter",
                    PANEL_CONFIG_FILTER_INPUT_ID,
                    &state.panel_draft,
                    format!("Filter {}...", opt.name),
                ));
            }
            if !state.panel_error.is_empty() {
                ov = ov.child(ui::text(spans![
                    ui::span(state.panel_error.clone()).style(Token::Error)
                ]));
            }
            ov = ov.child(list);
            ov.into()
        }
        _ => ui::overlay::<Msg>()
            .key("panel-config")
            .anchor(Anchor::Center)
            .size(OverlaySize::Sm)
            .modal(true)
            .head(opt.name.clone())
            .end(close_button())
            .into(),
    }
}

pub const PREFS_PAGES: &[(&str, &str, &str)] = &[
    ("appearance", "Appearance & UI", "appearance"),
    ("session", "Session & Model", "model"),
    ("permissions", "Permissions & Sandbox", "shield"),
    ("keys", "Keybindings", "keyboard"),
];

pub fn is_prefs_page_id(value: &str) -> bool {
    PREFS_PAGES.iter().any(|(id, _, _)| *id == value)
}

fn prefs_lead_for_page(page: &str) -> &'static str {
    match page {
        "session" => "Dynamic session options supplied by agy over ACP and remembered model defaults.",
        "permissions" => "Session mode reported by agy, sandbox launch flags, and account access.",
        "keys" => "Keyboard shortcuts for the native composer, transcript navigation, and modals.",
        _ => "Transcript rendering, diff layout, and composer settings saved locally for agyx.",
    }
}

pub fn settings_config_lock_reason(ctx: &RenderCtx<'_>) -> Option<String> {
    let s = ctx.state;
    if s.auth_busy {
        return Some("Finish the active sign-in flow first".to_string());
    }
    if !ctx.permissions.is_empty() {
        return Some("Resolve the pending tool approval first".to_string());
    }
    if s.disconnected {
        return Some("Session disconnected; reconnect to Antigravity first".to_string());
    }
    if !ctx.has_agent {
        return Some(if s.agent_connecting {
            "Waiting for Antigravity connection...".to_string()
        } else {
            "Antigravity session is not ready yet".to_string()
        });
    }
    if s.busy {
        return Some("Wait for the active turn to finish".to_string());
    }
    if let Some(op) = &s.session_operation {
        return Some(format!("Wait until \"{op}\" finishes"));
    }
    if s.changing_config {
        return Some("Applying previous session option change...".to_string());
    }
    if s.startup_syncing_config {
        return Some("Syncing startup session defaults...".to_string());
    }
    None
}

fn key_chords(chords: &[&[&str]]) -> Control {
    Control::Keys {
        keys: chords
            .iter()
            .map(|c| c.iter().map(|s| (*s).to_string()).collect())
            .collect(),
    }
}

fn seg_choice(value: impl Into<String>, options: &[(&str, &str)]) -> Control {
    Control::Choice {
        value: value.into(),
        options: options
            .iter()
            .map(|(v, l)| ChoiceOption {
                value: (*v).to_string(),
                label: Some((*l).to_string()),
                detail: None,
            })
            .collect(),
        style: Some(ChoiceStyle::Segmented),
        mono: None,
    }
}

pub fn build_settings_sections(ctx: &RenderCtx<'_>) -> Vec<PrefsSection> {
    let prefs = &ctx.state.user_prefs;
    let defaults = UserPrefs::default();
    let lock_reason = settings_config_lock_reason(ctx);
    let workspace_name = ctx
        .cwd
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("workspace");

    let mut session_rows: Vec<PrefsRow> = Vec::new();
    for opt in &ctx.state.metadata.config_options {
        let opt_id = opt.id.0.as_ref();
        let current_text = config_label(opt);
        match &opt.kind {
            SessionConfigKind::Boolean(b) => {
                let base_hint = opt.description.clone().unwrap_or_else(|| opt_id.to_string());
                let hint = match &lock_reason {
                    Some(reason) => format!("{base_hint} ({reason})"),
                    None => base_hint,
                };
                session_rows.push(PrefsRow {
                    id: format!("cfg-{opt_id}"),
                    label: Some(opt.name.clone()),
                    hint: Some(hint),
                    disabled: lock_reason.clone(),
                    control: Some(Control::Switch {
                        on: b.current_value,
                    }),
                    ..PrefsRow::default()
                });
            }
            SessionConfigKind::Select(sel) => {
                let values = config_values(opt);
                let is_model = matches!(
                    opt.category,
                    Some(agent_client_protocol::schema::v1::SessionConfigOptionCategory::Model)
                ) || opt_id == "model";
                let use_picker = values.len() > 3 || is_model;
                let base_hint = opt.description.clone().unwrap_or_else(|| {
                    if use_picker {
                        format!(
                            "Current: {current_text} · Click or Enter to choose from {} options",
                            values.len()
                        )
                    } else {
                        opt_id.to_string()
                    }
                });
                let hint = match &lock_reason {
                    Some(reason) => format!("{base_hint} ({reason})"),
                    None => base_hint,
                };
                let control = if use_picker {
                    Control::Action {
                        act: Some(format!("open-config:{opt_id}")),
                        label: Some(if current_text.is_empty() {
                            "Choose...".to_string()
                        } else {
                            current_text
                        }),
                    }
                } else {
                    Control::Choice {
                        value: sel.current_value.0.to_string(),
                        options: values
                            .into_iter()
                            .map(|v| ChoiceOption {
                                value: v.value.0.to_string(),
                                label: Some(v.name),
                                detail: v.description,
                            })
                            .collect(),
                        style: Some(ChoiceStyle::Segmented),
                        mono: None,
                    }
                };
                session_rows.push(PrefsRow {
                    id: format!("cfg-{opt_id}"),
                    label: Some(opt.name.clone()),
                    hint: Some(hint),
                    disabled: if use_picker { None } else { lock_reason.clone() },
                    control: Some(control),
                    ..PrefsRow::default()
                });
            }
            _ => {}
        }
    }

    let empty_session_hint = if ctx.state.agent_connecting {
        "Waiting for agy ACP session initialization..."
    } else if ctx.state.disconnected {
        "Session is disconnected; reconnect to configure live ACP options."
    } else {
        "Connected agy agent did not expose runtime configOptions."
    };
    let acp_section_title = if session_rows.is_empty() {
        "No ACP Options Reported"
    } else {
        "Server Session Options"
    };
    if session_rows.is_empty() {
        session_rows.push(PrefsRow {
            id: "no-acp-options".to_string(),
            label: Some("No session settings supplied by agy".to_string()),
            hint: Some(empty_session_hint.to_string()),
            ..PrefsRow::default()
        });
    }

    let has_saved_model = prefs.last_model.is_some() || prefs.last_thinking.is_some();
    let saved_model_hint = if has_saved_model {
        format!(
            "Saved: {} · {}",
            prefs.last_model.as_deref().unwrap_or(DEFAULT_MODEL_ID),
            prefs.last_thinking.as_deref().unwrap_or(DEFAULT_THINKING_ID),
        )
    } else {
        format!("Using built-in default ({DEFAULT_MODEL_ID} · {DEFAULT_THINKING_ID})")
    };

    let mode_opt = find_mode_option(&ctx.state.metadata.config_options);
    let mut perms_rows = Vec::new();
    if let Some(mode) = mode_opt
        && let SessionConfigKind::Select(sel) = &mode.kind
    {
        perms_rows.push(PrefsRow {
            id: format!("perm-{}", mode.id.0),
            label: Some(mode.name.clone()),
            hint: Some(format!(
                "Defaults to {DEFAULT_MODE_ID} when advertised by agy; Plan mode does not verify read-only OS enforcement"
            )),
            disabled: lock_reason.clone(),
            control: Some(Control::Choice {
                value: sel.current_value.0.to_string(),
                options: config_values(mode)
                    .into_iter()
                    .map(|e| ChoiceOption {
                        value: e.value.0.to_string(),
                        label: Some(e.name),
                        detail: None,
                    })
                    .collect(),
                style: Some(ChoiceStyle::Segmented),
                mono: None,
            }),
            ..PrefsRow::default()
        });
    } else {
        perms_rows.push(PrefsRow {
            id: "perm-mode-status".to_string(),
            label: Some("Session mode".to_string()),
            hint: Some(if ctx.state.agent_connecting {
                "Waiting for agy ACP session mode metadata...".to_string()
            } else {
                "Current agy session did not advertise a selectable mode option".to_string()
            }),
            ..PrefsRow::default()
        });
    }
    perms_rows.push(PrefsRow {
        id: "sandbox".to_string(),
        label: Some("Sandbox mode (--sandbox)".to_string()),
        hint: Some(if ctx.sandbox_enabled {
            format!(
                "Running {} acp --sandbox in {workspace_name} (used by Auto mode to run safe workspace commands without prompting)",
                ctx.executable
            )
        } else {
            format!(
                "Running {} acp without --sandbox in {workspace_name}; toggle on to re-enable agy terminal sandbox",
                ctx.executable
            )
        }),
        changed: Some(prefs.sandbox != defaults.sandbox),
        default_label: Some("On".to_string()),
        control: Some(Control::Switch {
            on: ctx.sandbox_enabled,
        }),
        ..PrefsRow::default()
    });
    perms_rows.push(PrefsRow {
        id: "permissions-details".to_string(),
        label: Some("Permissions & runtime details".to_string()),
        hint: Some(
            "Inspect active ACP capabilities, workspace roots, and approval defaults".to_string(),
        ),
        control: Some(Control::Action {
            act: Some("open-permissions".to_string()),
            label: Some("View details".to_string()),
        }),
        ..PrefsRow::default()
    });
    perms_rows.push(PrefsRow {
        id: "account-shortcut".to_string(),
        label: Some("Account & official login".to_string()),
        hint: Some("Manage shared agy CLI authentication or check quota".to_string()),
        control: Some(Control::Action {
            act: Some("open-account".to_string()),
            label: Some("Open Account".to_string()),
        }),
        ..PrefsRow::default()
    });

    let diff_val = match prefs.diff_mode {
        DiffModePref::Auto => "auto",
        DiffModePref::Unified => "unified",
        DiffModePref::Split => "split",
    };
    let tool_val = match prefs.tool_display {
        ToolDisplayPref::Compact => "compact",
        ToolDisplayPref::Expanded => "expanded",
    };
    let density_val = match prefs.transcript_density {
        TranscriptDensity::Comfortable => "comfortable",
        TranscriptDensity::Compact => "compact",
    };
    let motion_val = match prefs.motion {
        MotionPref::Auto => "auto",
        MotionPref::Full => "full",
        MotionPref::Reduced => "reduced",
    };
    let queue_delivery_val = match prefs.queue_delivery {
        QueueDelivery::BatchAll => "batch-all",
        QueueDelivery::OneByOne => "one-by-one",
    };

    vec![
        PrefsSection {
            id: Some("transcript".to_string()),
            title: Some("Transcript & Diffs".to_string()),
            page: Some("appearance".to_string()),
            rows: vec![
                PrefsRow {
                    id: "diffMode".to_string(),
                    label: Some("Diff layout".to_string()),
                    hint: Some("How file edit diffs render inside tool cards".to_string()),
                    changed: Some(prefs.diff_mode != defaults.diff_mode),
                    default_label: Some("auto".to_string()),
                    control: Some(seg_choice(
                        diff_val,
                        &[("auto", "Auto"), ("unified", "Unified"), ("split", "Split")],
                    )),
                    ..PrefsRow::default()
                },
                PrefsRow {
                    id: "toolDisplay".to_string(),
                    label: Some("Tool activity default".to_string()),
                    hint: Some(
                        "Compact collapses read/search/command bodies until clicked; Expanded opens all tools"
                            .to_string(),
                    ),
                    changed: Some(prefs.tool_display != defaults.tool_display),
                    default_label: Some("compact".to_string()),
                    control: Some(seg_choice(
                        tool_val,
                        &[("compact", "Compact"), ("expanded", "Expanded")],
                    )),
                    ..PrefsRow::default()
                },
                PrefsRow {
                    id: "thoughtExpanded".to_string(),
                    label: Some("Expand Thought blocks by default".to_string()),
                    hint: Some(
                        "Keep reasoning expanded after turns finish (live thinking expands while running)"
                            .to_string(),
                    ),
                    changed: Some(prefs.thought_expanded != defaults.thought_expanded),
                    default_label: Some("Off".to_string()),
                    control: Some(Control::Switch {
                        on: prefs.thought_expanded,
                    }),
                    ..PrefsRow::default()
                },
                PrefsRow {
                    id: "transcriptDensity".to_string(),
                    label: Some("Transcript density".to_string()),
                    hint: Some(
                        "Comfortable adds turn dividers and avatars; Compact tightens spacing"
                            .to_string(),
                    ),
                    changed: Some(prefs.transcript_density != defaults.transcript_density),
                    default_label: Some("comfortable".to_string()),
                    control: Some(seg_choice(
                        density_val,
                        &[("comfortable", "Comfortable"), ("compact", "Compact")],
                    )),
                    ..PrefsRow::default()
                },
                PrefsRow {
                    id: "showTimestamps".to_string(),
                    label: Some("Show turn timestamps".to_string()),
                    hint: Some("Display HH:MM timestamps on messages and turn dividers".to_string()),
                    changed: Some(prefs.show_timestamps != defaults.show_timestamps),
                    default_label: Some("On".to_string()),
                    control: Some(Control::Switch {
                        on: prefs.show_timestamps,
                    }),
                    ..PrefsRow::default()
                },
                PrefsRow {
                    id: "autoPreviewMedia".to_string(),
                    label: Some("Auto-open modal popup for images during turns".to_string()),
                    hint: Some(
                        "Default off: screenshots and images display inline; click any image to open its modal preview"
                            .to_string(),
                    ),
                    changed: Some(prefs.auto_preview_media != defaults.auto_preview_media),
                    default_label: Some("Off".to_string()),
                    control: Some(Control::Switch {
                        on: prefs.auto_preview_media,
                    }),
                    ..PrefsRow::default()
                },
                PrefsRow {
                    id: "notifyOnTurnComplete".to_string(),
                    label: Some("Terminal attention notifications".to_string()),
                    hint: Some(
                        "Notify terminal when long turns (>= 8s) finish or approvals await"
                            .to_string(),
                    ),
                    changed: Some(
                        prefs.notify_on_turn_complete != defaults.notify_on_turn_complete,
                    ),
                    default_label: Some("On".to_string()),
                    control: Some(Control::Switch {
                        on: prefs.notify_on_turn_complete,
                    }),
                    ..PrefsRow::default()
                },
            ],
        },
        PrefsSection {
            id: Some("composer".to_string()),
            title: Some("Composer & Dock".to_string()),
            page: Some("appearance".to_string()),
            rows: vec![
                PrefsRow {
                    id: "composerLines".to_string(),
                    label: Some("Composer max lines".to_string()),
                    hint: Some("Maximum visible lines before the input box scrolls".to_string()),
                    changed: Some(prefs.composer_lines != defaults.composer_lines),
                    default_label: Some(format!("{} lines", defaults.composer_lines)),
                    control: Some(seg_choice(
                        prefs.composer_lines.to_string(),
                        &[("4", "4 lines"), ("6", "6 lines"), ("10", "10 lines")],
                    )),
                    ..PrefsRow::default()
                },
                PrefsRow {
                    id: "maxFps".to_string(),
                    label: Some("Streaming frame cap".to_string()),
                    hint: Some(
                        "Lower FPS saves CPU and battery on mid-low laptops during long agent streams"
                            .to_string(),
                    ),
                    changed: Some(prefs.max_fps != defaults.max_fps),
                    default_label: Some(format!("{} FPS", defaults.max_fps)),
                    control: Some(seg_choice(
                        prefs.max_fps.to_string(),
                        &[
                            ("15", "15 FPS"),
                            ("25", "25 FPS"),
                            ("40", "40 FPS"),
                            ("60", "60 FPS"),
                        ],
                    )),
                    ..PrefsRow::default()
                },
                PrefsRow {
                    id: "motion".to_string(),
                    label: Some("Animation & shimmer motion".to_string()),
                    hint: Some(
                        "Auto follows terminal reduced-motion signals; Reduced freezes shimmer/spinner cadence"
                            .to_string(),
                    ),
                    changed: Some(prefs.motion != defaults.motion),
                    default_label: Some("auto".to_string()),
                    control: Some(seg_choice(
                        motion_val,
                        &[("auto", "Auto"), ("full", "Full"), ("reduced", "Reduced")],
                    )),
                    ..PrefsRow::default()
                },
                PrefsRow {
                    id: "queueDelivery".to_string(),
                    label: Some("Queued follow-up delivery".to_string()),
                    hint: Some(
                        "Batch all combines queued prompts into a single turn when the current turn finishes; One-by-one sends them separately"
                            .to_string(),
                    ),
                    changed: Some(prefs.queue_delivery != defaults.queue_delivery),
                    default_label: Some("Batch all".to_string()),
                    control: Some(seg_choice(
                        queue_delivery_val,
                        &[("batch-all", "Batch all"), ("one-by-one", "One-by-one")],
                    )),
                    ..PrefsRow::default()
                },
                PrefsRow {
                    id: "showKeyLegend".to_string(),
                    label: Some("Show shortcut legend below dock".to_string()),
                    hint: Some(
                        "Approval shortcuts still appear automatically while a permission prompt is active"
                            .to_string(),
                    ),
                    changed: Some(prefs.show_key_legend != defaults.show_key_legend),
                    default_label: Some("On".to_string()),
                    control: Some(Control::Switch {
                        on: prefs.show_key_legend,
                    }),
                    ..PrefsRow::default()
                },
                PrefsRow {
                    id: "resetPrefs".to_string(),
                    label: Some("Reset local UI preferences".to_string()),
                    hint: Some(
                        "Restore default transcript and composer settings without touching agy session config"
                            .to_string(),
                    ),
                    control: Some(Control::Action {
                        act: Some("reset-prefs".to_string()),
                        label: Some("Reset defaults".to_string()),
                    }),
                    ..PrefsRow::default()
                },
            ],
        },
        PrefsSection {
            id: Some("acp-session".to_string()),
            title: Some(acp_section_title.to_string()),
            page: Some("session".to_string()),
            rows: session_rows,
        },
        PrefsSection {
            id: Some("model-memory".to_string()),
            title: Some("Model Defaults & Memory".to_string()),
            page: Some("session".to_string()),
            rows: vec![
                PrefsRow {
                    id: "rememberModel".to_string(),
                    label: Some("Remember last selected model & thinking level".to_string()),
                    hint: Some(format!(
                        "Falls back to {DEFAULT_MODEL_ID} ({DEFAULT_THINKING_ID}) for new sessions until changed"
                    )),
                    changed: Some(prefs.remember_model != defaults.remember_model),
                    default_label: Some("On".to_string()),
                    control: Some(Control::Switch {
                        on: prefs.remember_model,
                    }),
                    ..PrefsRow::default()
                },
                PrefsRow {
                    id: "clearRememberedModel".to_string(),
                    label: Some("Reset remembered model choice".to_string()),
                    hint: Some(saved_model_hint),
                    changed: Some(has_saved_model),
                    disabled: (!has_saved_model)
                        .then(|| "Already using built-in default".to_string()),
                    control: Some(Control::Action {
                        act: Some("clear-remembered-model".to_string()),
                        label: Some("Use default".to_string()),
                    }),
                    ..PrefsRow::default()
                },
            ],
        },
        PrefsSection {
            id: Some("frontend-updates".to_string()),
            title: Some("Frontend & Runtime".to_string()),
            page: Some("session".to_string()),
            rows: vec![PrefsRow {
                id: "frontendRuntime".to_string(),
                label: Some(format!("agyx v{} (Rust)", env!("CARGO_PKG_VERSION"))),
                hint: Some(
                    "Native Rust frontend over official tern-sdk & agent-client-protocol v1"
                        .to_string(),
                ),
                ..PrefsRow::default()
            }],
        },
        PrefsSection {
            id: Some("perms-summary".to_string()),
            title: Some("Sandbox & Mode".to_string()),
            page: Some("permissions".to_string()),
            rows: perms_rows,
        },
        PrefsSection {
            id: Some("keys-list".to_string()),
            title: Some("Shortcuts".to_string()),
            page: Some("keys".to_string()),
            rows: vec![
                PrefsRow {
                    id: "k-send".to_string(),
                    label: Some("Send message".to_string()),
                    control: Some(key_chords(&[&["enter"]])),
                    ..PrefsRow::default()
                },
                PrefsRow {
                    id: "k-newline".to_string(),
                    label: Some("Insert newline".to_string()),
                    control: Some(key_chords(&[&["shift", "enter"]])),
                    ..PrefsRow::default()
                },
                PrefsRow {
                    id: "k-line-edges".to_string(),
                    label: Some("Line start / end (shell style)".to_string()),
                    control: Some(key_chords(&[&["ctrl", "a"], &["ctrl", "e"]])),
                    ..PrefsRow::default()
                },
                PrefsRow {
                    id: "k-words".to_string(),
                    label: Some("Jump by word".to_string()),
                    control: Some(key_chords(&[&["ctrl", "left"], &["ctrl", "right"]])),
                    ..PrefsRow::default()
                },
                PrefsRow {
                    id: "k-lines-hist".to_string(),
                    label: Some("Move line / prompt history (when empty)".to_string()),
                    control: Some(key_chords(&[&["up"], &["down"]])),
                    ..PrefsRow::default()
                },
                PrefsRow {
                    id: "k-turns".to_string(),
                    label: Some("Jump between user turns in transcript".to_string()),
                    control: Some(key_chords(&[&["ctrl", "up"], &["ctrl", "down"]])),
                    ..PrefsRow::default()
                },
                PrefsRow {
                    id: "k-kill".to_string(),
                    label: Some("Delete word / line start / line end".to_string()),
                    control: Some(key_chords(&[&["ctrl", "w"], &["ctrl", "u"], &["ctrl", "k"]])),
                    ..PrefsRow::default()
                },
                PrefsRow {
                    id: "k-undo".to_string(),
                    label: Some("Undo composer edit".to_string()),
                    control: Some(key_chords(&[&["ctrl", "z"]])),
                    ..PrefsRow::default()
                },
                PrefsRow {
                    id: "k-slash".to_string(),
                    label: Some("Slash commands".to_string()),
                    control: Some(key_chords(&[&["/"]])),
                    ..PrefsRow::default()
                },
                PrefsRow {
                    id: "k-at".to_string(),
                    label: Some("Attach file/dir/image (or paste image path)".to_string()),
                    control: Some(key_chords(&[&["@"]])),
                    ..PrefsRow::default()
                },
                PrefsRow {
                    id: "k-paste-img".to_string(),
                    label: Some("Paste screenshot/image (or text) from system clipboard".to_string()),
                    control: Some(key_chords(&[&["cmd", "v"], &["ctrl", "v"], &["alt", "v"]])),
                    ..PrefsRow::default()
                },
                PrefsRow {
                    id: "k-settings-nav".to_string(),
                    label: Some("Settings navigation (pages / rows / values / apply)".to_string()),
                    control: Some(key_chords(&[
                        &["tab"],
                        &["up"],
                        &["down"],
                        &["left"],
                        &["right"],
                        &["enter"],
                    ])),
                    ..PrefsRow::default()
                },
                PrefsRow {
                    id: "k-stop".to_string(),
                    label: Some("Stop turn / Close modal".to_string()),
                    control: Some(key_chords(&[&["esc"]])),
                    ..PrefsRow::default()
                },
                PrefsRow {
                    id: "k-scroll".to_string(),
                    label: Some("Scroll conversation".to_string()),
                    control: Some(key_chords(&[&["page_up"], &["page_down"]])),
                    ..PrefsRow::default()
                },
                PrefsRow {
                    id: "k-inspect".to_string(),
                    label: Some("Inspect modal scroll & actions".to_string()),
                    control: Some(key_chords(&[
                        &["page_up"],
                        &["page_down"],
                        &["c"],
                        &["s"],
                        &["a"],
                    ])),
                    ..PrefsRow::default()
                },
                PrefsRow {
                    id: "k-allow".to_string(),
                    label: Some("Allow / Deny tool once".to_string()),
                    control: Some(key_chords(&[&["ctrl", "y"], &["ctrl", "n"]])),
                    ..PrefsRow::default()
                },
                PrefsRow {
                    id: "k-quit".to_string(),
                    label: Some("Quit frontend".to_string()),
                    control: Some(key_chords(&[&["ctrl", "q"]])),
                    ..PrefsRow::default()
                },
            ],
        },
    ]
}

pub fn visible_settings_rows<'a>(
    sections: &'a [PrefsSection],
    active_page: &str,
    query: &str,
) -> Vec<&'a PrefsRow> {
    let needle = query.trim().to_ascii_lowercase();
    let mut out = Vec::new();
    for section in sections {
        let sec_page = section.page.as_deref().unwrap_or("appearance");
        if needle.is_empty() && sec_page != active_page {
            continue;
        }
        let sec_title = section.title.as_deref().unwrap_or("");
        for row in &section.rows {
            if !needle.is_empty() {
                let hay = format!(
                    "{} {} {} {}",
                    row.label.as_deref().unwrap_or(""),
                    row.hint.as_deref().unwrap_or(""),
                    sec_title,
                    row.id
                )
                .to_ascii_lowercase();
                if !hay.contains(&needle) {
                    continue;
                }
            }
            out.push(row);
        }
    }
    out
}

pub fn resolve_prefs_focus_row(
    sections: &[PrefsSection],
    active_page: &str,
    current_focus: Option<&str>,
    query: &str,
) -> Option<String> {
    let rows = visible_settings_rows(sections, active_page, query);
    if rows.is_empty() {
        return None;
    }
    if let Some(cur) = current_focus
        && rows.iter().any(|r| r.id == cur)
    {
        return Some(cur.to_string());
    }
    Some(rows[0].id.clone())
}

fn render_settings_panel(ctx: &RenderCtx<'_>) -> Node<Msg> {
    let state = ctx.state;
    let active_page = if is_prefs_page_id(&state.prefs_page) {
        state.prefs_page.as_str()
    } else {
        "appearance"
    };
    let sections = build_settings_sections(ctx);

    let mut changed_by_page: HashMap<&str, u32> = HashMap::new();
    for sec in &sections {
        if let Some(p) = sec.page.as_deref() {
            let count = sec.rows.iter().filter(|r| r.changed == Some(true)).count() as u32;
            if count > 0 {
                *changed_by_page.entry(p).or_insert(0) += count;
            }
        }
    }
    let pages: Vec<PrefsPage> = PREFS_PAGES
        .iter()
        .map(|(id, label, icon)| PrefsPage {
            id: (*id).to_string(),
            label: Some((*label).to_string()),
            icon: Some((*icon).into()),
            changed: changed_by_page.get(id).copied(),
            ..PrefsPage::default()
        })
        .collect();

    let focused_row = resolve_prefs_focus_row(
        &sections,
        active_page,
        state.prefs_focus.as_deref(),
        &state.panel_draft.text,
    );

    let needle = state.panel_draft.text.trim().to_ascii_lowercase();
    let visible_sections: Vec<PrefsSection> = if needle.is_empty() {
        sections
            .into_iter()
            .filter(|sec| sec.page.as_deref().unwrap_or("appearance") == active_page)
            .collect()
    } else {
        sections
            .into_iter()
            .filter_map(|mut sec| {
                let sec_title = sec.title.as_deref().unwrap_or("").to_ascii_lowercase();
                sec.rows.retain(|row| {
                    let hay = format!(
                        "{} {} {} {}",
                        row.label.as_deref().unwrap_or(""),
                        row.hint.as_deref().unwrap_or(""),
                        sec_title,
                        row.id
                    )
                    .to_ascii_lowercase();
                    hay.contains(&needle)
                });
                (!sec.rows.is_empty()).then_some(sec)
            })
            .collect()
    };

    let mut prefs_node = ui::prefs::<Msg>()
        .key("prefs")
        .title("agyx settings")
        .page(active_page)
        .lead(prefs_lead_for_page(active_page))
        .query(state.panel_draft.text.clone())
        .cursor(state.panel_draft.cursor)
        .pages(pages)
        .sections(visible_sections)
        .on_focus(Msg::FocusPanelInput(PANEL_PREFS_ID.to_string()))
        .on_edit(|ed| Msg::EditPanelDraft(ed.clone()))
        .on_select(|page| Msg::SelectPrefsPage(page.to_string()))
        .on_change(|change| Msg::ChangePref {
            key: change.item.clone().unwrap_or_default(),
            name: change.name.clone(),
            value: change.value.clone(),
            on: change.on,
            checked: change.checked,
        })
        .on_action("close", Msg::ClosePanel)
        .on_action_with("page", |a| Msg::PrefsAction {
            act: "page".to_string(),
            item: a.item.clone(),
            value: a.value.clone(),
        })
        .on_action_with("nav", |a| Msg::PrefsAction {
            act: "nav".to_string(),
            item: a.item.clone(),
            value: a.value.clone(),
        })
        .on_action_with("tab", |a| Msg::PrefsAction {
            act: "tab".to_string(),
            item: a.item.clone(),
            value: a.value.clone(),
        })
        .on_action_with("reset", |a| Msg::PrefsAction {
            act: "reset".to_string(),
            item: a.item.clone(),
            value: a.value.clone(),
        })
        .on_action_with("reset-row", |a| Msg::PrefsAction {
            act: "reset-row".to_string(),
            item: a.item.clone(),
            value: a.value.clone(),
        })
        .on_action(
            "reset-all",
            Msg::PrefsAction {
                act: "reset-prefs".to_string(),
                item: None,
                value: None,
            },
        )
        .on_action(
            "reset-prefs",
            Msg::PrefsAction {
                act: "reset-prefs".to_string(),
                item: None,
                value: None,
            },
        )
        .on_action(
            "clear-remembered-model",
            Msg::PrefsAction {
                act: "clear-remembered-model".to_string(),
                item: None,
                value: None,
            },
        )
        .on_action(
            "open-permissions",
            Msg::OpenSettingsChild(Panel::Permissions),
        )
        .on_action("open-account", Msg::OpenSettingsChild(Panel::Account));

    for opt in &state.metadata.config_options {
        let opt_id = opt.id.0.to_string();
        prefs_node = prefs_node.on_action(
            format!("open-config:{opt_id}"),
            Msg::OpenSettingsChild(Panel::Config { id: opt_id }),
        );
    }
    if let Some(f) = focused_row {
        prefs_node = prefs_node.focus(f);
    }

    prefs_node.into()
}

fn render_sessions_panel(ctx: &RenderCtx<'_>) -> Node<Msg> {
    let state = ctx.state;
    let needle = state.panel_draft.text.trim().to_ascii_lowercase();
    let filtered: Vec<_> = state
        .listed_sessions
        .iter()
        .filter(|s| {
            let sid = s.session_id.0.as_ref();
            let custom = ctx.session_names.get(sid).map(String::as_str).unwrap_or("");
            let title = s.title.as_deref().unwrap_or("");
            needle.is_empty()
                || sid.to_ascii_lowercase().contains(&needle)
                || custom.to_ascii_lowercase().contains(&needle)
                || title.to_ascii_lowercase().contains(&needle)
        })
        .collect();
    let sel = state
        .panel_selection
        .min(filtered.len().saturating_sub(1));

    let mut list = ui::list::<Msg>()
        .key("sessions-list")
        .selected(format!("layer.panel-sessions.sessions-list.s-{sel}"))
        .max_lines(ctx.layout.picker_max_lines)
        .empty(if state.sessions_loading {
            "Loading workspace sessions..."
        } else {
            "No saved sessions in this workspace"
        });

    for (idx, s) in filtered.iter().enumerate() {
        let sid = s.session_id.0.as_ref();
        let label = ctx
            .session_names
            .get(sid)
            .cloned()
            .or_else(|| s.title.clone())
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| compact_single_line(sid, 48));
        let is_current = sid == ctx.active_session_id;
        let detail = s
            .updated_at
            .as_deref()
            .map(|u| format!("{sid} · {u}"))
            .unwrap_or_else(|| sid.to_string());
        let mut item = ui::item(label)
            .key(format!("s-{idx}"))
            .detail(detail)
            .on_click(Msg::SelectSession(sid.to_string()));
        if is_current {
            item = item.value("Active").icon("check");
        } else {
            item = item.value("Resume").icon("chat");
        }
        list = list.child(item);
    }

    let mut footer = ui::row::<Msg>().gap(Gap::Sm).justify(Justify::Between);
    let mut left_btns = ui::row::<Msg>().gap(Gap::Xs).child(
        ui::button("New session")
            .size(ButtonSize::Sm)
            .variant(ButtonVariant::Primary)
            .on_click(Msg::StartNewSession),
    );
    left_btns = left_btns.child(
        ui::button("Refresh")
            .size(ButtonSize::Sm)
            .variant(ButtonVariant::Quiet)
            .on_click(Msg::RefreshSessions),
    );
    if state.next_sessions_cursor.is_some() {
        left_btns = left_btns.child(
            ui::button("Load more")
                .size(ButtonSize::Sm)
                .variant(ButtonVariant::Quiet)
                .on_click(Msg::LoadMoreSessions),
        );
    }
    if ctx.capabilities.close_session
        && let Some(selected) = filtered.get(sel)
        && selected.session_id.0.as_ref() != ctx.active_session_id
    {
        left_btns = left_btns.child(
            ui::button("Close session")
                .size(ButtonSize::Sm)
                .variant(ButtonVariant::Quiet)
                .on_click(Msg::CloseOtherSession(selected.session_id.0.to_string())),
        );
    }
    footer = footer.child(left_btns).child(close_button());

    let mut ov = ui::overlay::<Msg>()
        .key("panel-sessions")
        .anchor(Anchor::Center)
        .size(OverlaySize::Lg)
        .modal(true)
        .head(format!(
            "Sessions · {}",
            format_compact_workspace_path(ctx.cwd, 36)
        ))
        .end(close_button())
        .foot(footer)
        .child(panel_draft_input(
            "search",
            PANEL_SESSIONS_INPUT_ID,
            &state.panel_draft,
            "Search sessions by title or ID...",
        ));
    if !state.panel_error.is_empty() {
        ov = ov.child(ui::text(spans![
            ui::span(state.panel_error.clone()).style(Token::Error)
        ]));
    }
    if state.sessions_loading {
        ov = ov.child(
            ui::row()
                .gap(Gap::Sm)
                .align(Align::Center)
                .child(ui::spinner().style(SpinnerStyle::Dots))
                .child(ui::text(spans![
                    ui::span("Fetching sessions...").style(Token::Muted)
                ])),
        );
    }
    ov = ov.child(list);
    ov.into()
}

fn format_config_detail(option: Option<&SessionConfigOption>, fallback: &str) -> String {
    let Some(opt) = option else {
        return fallback.to_string();
    };
    let label = config_label(opt);
    let raw = match &opt.kind {
        SessionConfigKind::Select(s) => s.current_value.0.to_string(),
        SessionConfigKind::Boolean(b) => b.current_value.to_string(),
        _ => String::new(),
    };
    if !raw.is_empty() && raw != label {
        format!("{label} ({raw})")
    } else {
        label
    }
}

fn format_capability_list(ctx: &RenderCtx<'_>) -> Vec<&'static str> {
    if !ctx.has_agent {
        return Vec::new();
    }
    let mut caps = Vec::new();
    if ctx.prompt_capabilities.image {
        caps.push("image");
    }
    if ctx.prompt_capabilities.embedded_context {
        caps.push("embeddedContext");
    }
    if ctx.capabilities.list_sessions {
        caps.push("sessions");
    }
    if ctx.capabilities.load_session {
        caps.push("load");
    }
    if ctx.capabilities.resume_session {
        caps.push("resume");
    }
    if ctx.capabilities.close_session {
        caps.push("close");
    }
    if ctx.capabilities.additional_directories {
        caps.push("add-dir");
    }
    if ctx.capabilities.append_system_prompt {
        caps.push("systemPrompt");
    }
    caps
}

fn render_quota_table(summary: &QuotaSummary, row_prefix: &str, now_ms: i64) -> Node<Msg> {
    let table_rows: Vec<TableRow> = summary
        .rows
        .iter()
        .enumerate()
        .map(|(index, row)| {
            let tone = if row.fraction <= 0.15 {
                Tone::Error
            } else if row.fraction <= 0.35 {
                Tone::Warning
            } else {
                Tone::Success
            };
            let reset_display = format_quota_reset_display(&row.reset, now_ms);
            let tooltip = if row.reset.trim().is_empty() {
                format!("{}: {}, {} remaining", row.group, row.limit, row.remaining)
            } else {
                format!(
                    "{}: {}, {} remaining, resets {} ({})",
                    row.group, row.limit, row.remaining, row.reset, reset_display
                )
            };
            TableRow::new(format!("{row_prefix}-{index}"))
                .cell("group", row.group.clone())
                .cell("limit", row.limit.clone())
                .cell(
                    "meter",
                    MeterCell {
                        value: Some(row.fraction),
                        tone: Some(tone),
                        ..MeterCell::default()
                    },
                )
                .cell("remaining", row.remaining.clone())
                .cell("reset", reset_display)
                .title(tooltip)
        })
        .collect();

    ui::table::<Msg>()
        .cols(vec![
            Column::new("group", "Model group").grow(1.0).priority(5.0),
            Column::new("limit", "Limit").priority(4.0),
            Column::new("meter", "Quota bar").priority(3.0),
            Column::new("remaining", "Left")
                .align(TextAlign::End)
                .mono(true)
                .priority(4.0),
            Column::new("reset", "Reset").mono(true).priority(3.5),
        ])
        .rows(table_rows)
        .into()
}

fn render_usage_details(
    ctx: &RenderCtx<'_>,
    quota_summary: Option<&QuotaSummary>,
    context_usage: Option<&ContextUsageSummary>,
    now_ms: i64,
) -> Node<Msg> {
    let state = ctx.state;
    let tier_label = match &state.metadata.tier {
        Some(t) => match &t.id {
            Some(id) if id != &t.name => format!("{} ({id})", t.name),
            _ => t.name.clone(),
        },
        None => "Not reported by ACP".to_string(),
    };
    let connection_state = if state.disconnected {
        "Disconnected"
    } else if ctx.has_agent {
        "Connected"
    } else if state.agent_connecting {
        "Connecting"
    } else {
        "Idle"
    };
    let method = state.authentication.terminal_methods.first();
    let auth_method_label = match method {
        Some(m) => format!("{} ({})", m.name, m.id),
        None if state.authentication_known => "Terminal sign-in not advertised".to_string(),
        None => "Waiting for ACP auth metadata".to_string(),
    };

    let mut acct_kv = ui::kv::<Msg>().item("Subscription tier", tier_label);
    if let Some(uri) = state
        .metadata
        .tier
        .as_ref()
        .and_then(|t| t.upgrade_uri.as_ref())
    {
        acct_kv = acct_kv.item("Upgrade URL", uri.clone());
    }
    acct_kv = acct_kv
        .item(
            "Account identity",
            "Official agy shared auth (email not exposed by ACP)",
        )
        .item("Sign-in method", auth_method_label)
        .item(
            "ACP runtime",
            if ctx.sandbox_enabled {
                format!("{} acp --sandbox ({connection_state})", ctx.executable)
            } else {
                format!("{} acp ({connection_state})", ctx.executable)
            },
        );

    let session_title = if ctx.active_session_id.is_empty() {
        "No active session".to_string()
    } else {
        let label = ctx
            .session_names
            .get(ctx.active_session_id)
            .cloned()
            .unwrap_or_else(|| compact_single_line(ctx.active_session_id, 36));
        format!("{label} ({})", ctx.active_session_id)
    };
    let model_opt = find_model_option(&state.metadata.config_options);
    let thinking_opt = find_thinking_option(&state.metadata.config_options);
    let mode_opt = find_mode_option(&state.metadata.config_options);
    let workspace_label = if ctx.additional_dirs > 0 {
        format!("{} (+{} --add-dir)", ctx.cwd.display(), ctx.additional_dirs)
    } else {
        ctx.cwd.display().to_string()
    };
    let caps = format_capability_list(ctx);
    let caps_label = if !caps.is_empty() {
        caps.join(", ")
    } else if ctx.has_agent {
        "Minimal ACP profile".to_string()
    } else {
        "Unavailable".to_string()
    };

    let runtime_kv = ui::kv::<Msg>()
        .item("Conversation", session_title)
        .item("Model", format_config_detail(model_opt, "Not reported"))
        .item(
            "Thinking effort",
            format_config_detail(thinking_opt, "Default"),
        )
        .item("Session mode", format_config_detail(mode_opt, "Default"))
        .item("Workspace", workspace_label)
        .item("Capabilities", caps_label);

    let mut ctx_col = ui::col::<Msg>().gap(Gap::Sm);
    if let (Some(usage), Some(cu)) = (&state.metadata.usage, context_usage) {
        let remaining_tokens = usage.size.saturating_sub(usage.used);
        ctx_col = ctx_col.child(
            ui::meter::<Msg>()
                .style(MeterStyle::Bar)
                .size(Size::Sm)
                .value(cu.percent as f64 / 100.0)
                .thresholds(Thresholds {
                    warn: Some(0.75),
                    bad: Some(0.9),
                })
                .label(format!("Session context: {}", cu.summary)),
        );
        let mut usage_kv = ui::kv::<Msg>()
            .item("Used tokens", format_commas(usage.used))
            .item("Remaining tokens", format_commas(remaining_tokens))
            .item("Context window", format_commas(usage.size));
        if let Some(cost) = &usage.cost {
            usage_kv = usage_kv.item("Session cost", format!("{} {}", cost.amount, cost.currency));
        }
        ctx_col = ctx_col.child(usage_kv);
    } else {
        ctx_col = ctx_col.child(ui::text(spans![
            ui::span("No session-context token usage has been reported by ACP yet.")
                .style(Token::Muted)
        ]));
    }
    if let Some(q) = quota_summary {
        ctx_col = ctx_col.child(render_quota_table(q, "detail", now_ms));
    } else if !state.report_text.is_empty() {
        ctx_col = ctx_col.child(ui::md(state.report_text.clone()));
    }

    ui::col::<Msg>()
        .gap(Gap::Md)
        .child(ui::section().head("Account & connection").child(acct_kv))
        .child(ui::section().head("Active session & runtime").child(runtime_kv))
        .child(ui::section().head("Context & quota breakdown").child(ctx_col))
        .into()
}

fn render_usage_panel(ctx: &RenderCtx<'_>) -> Node<Msg> {
    let state = ctx.state;
    let now_ms = ctx.now_ms as i64;
    let active_tab = match state.usage_tab.as_str() {
        "details" | "raw" => state.usage_tab.as_str(),
        _ => "overview",
    };

    let parsed_rows = state.quota_rows();
    let quota_summary = summarize_quota_rows(parsed_rows.as_deref());
    let context_usage = format_context_usage(state.metadata.usage.as_ref());

    let tabs = ui::tabs::<Msg>()
        .key("usage-tabs")
        .variant(TabsVariant::Segmented)
        .active(active_tab)
        .tab("overview", "Overview")
        .tab("details", "Details")
        .tab("raw", "Raw report")
        .on_select(|id| Msg::SetUsageTab(id.to_string()))
        .on_activate(|id| Msg::SetUsageTab(id.to_string()))
        .on_change(|c| {
            let next = c
                .value
                .as_str()
                .map(ToOwned::to_owned)
                .or_else(|| c.item.clone())
                .unwrap_or_else(|| "overview".to_string());
            Msg::SetUsageTab(next)
        });

    let mut body = ui::col::<Msg>().gap(Gap::Md).child(tabs);
    if state.report_loading {
        body = body.child(
            ui::spinner()
                .style(SpinnerStyle::Dots)
                .label("Reading official /usage report"),
        );
    }

    match active_tab {
        "details" => {
            body = body.child(render_usage_details(
                ctx,
                quota_summary.as_ref(),
                context_usage.as_ref(),
                now_ms,
            ));
        }
        "raw" => {
            if !state.report_text.is_empty() {
                body = body.child(ui::code(state.report_text.clone()).wrap(true));
            } else {
                body = body.child(ui::text(spans![
                    ui::span("No raw report output captured yet.").style(Token::Muted)
                ]));
            }
        }
        _ => {
            if context_usage.is_some() || quota_summary.is_some() {
                let mut rings = ui::row::<Msg>()
                    .gap(Gap::Lg)
                    .align(Align::Center)
                    .wrap(true);
                if let Some(cu) = &context_usage {
                    rings = rings.child(
                        ui::meter::<Msg>()
                            .style(MeterStyle::Ring)
                            .size(Size::Md)
                            .value(cu.percent as f64 / 100.0)
                            .thresholds(Thresholds {
                                warn: Some(0.75),
                                bad: Some(0.9),
                            })
                            .label(format!("{}%", cu.percent))
                            .total("Context"),
                    );
                }
                if let Some(q) = &quota_summary {
                    rings = rings.child(
                        ui::meter::<Msg>()
                            .style(MeterStyle::Ring)
                            .size(Size::Md)
                            .value(q.tightest.fraction)
                            .label(q.tightest.remaining.clone())
                            .total(q.tightest.group.clone()),
                    );
                }
                body = body.child(rings);
            }

            let soonest = quota_summary
                .as_ref()
                .and_then(|q| select_soonest_quota_reset(q, now_ms));
            let tightest_stat = match &quota_summary {
                Some(q) => {
                    let sub = if !q.tightest.limit.trim().is_empty()
                        && q.tightest.limit.trim() != "—"
                    {
                        format!("{} · {}", q.tightest.group, q.tightest.limit)
                    } else if let Some(cd) = format_quota_reset_countdown(&q.tightest.reset, now_ms)
                    {
                        format!("{} · resets {cd}", q.tightest.group)
                    } else if let Some(tier) = &state.metadata.tier {
                        format!("{} · {}", q.tightest.group, tier.name)
                    } else {
                        q.tightest.group.clone()
                    };
                    let tone = if q.tightest.fraction <= 0.15 {
                        Tone::Error
                    } else if q.tightest.fraction <= 0.35 {
                        Tone::Warning
                    } else {
                        Tone::Success
                    };
                    StatItem::new("Tightest quota", q.tightest.remaining.clone())
                        .sub(sub)
                        .tone(tone)
                }
                None => {
                    let sub = state
                        .metadata
                        .tier
                        .as_ref()
                        .map(|t| format!("{} · Official CLI /usage", t.name))
                        .unwrap_or_else(|| "From official CLI /usage".to_string());
                    StatItem::new(
                        "Tightest quota",
                        if state.report_loading {
                            "Loading"
                        } else {
                            "Unavailable"
                        },
                    )
                    .sub(sub)
                    .tone(Tone::Muted)
                }
            };
            let reset_stat = match &soonest {
                Some(s) => {
                    let sub = if !s.row.limit.trim().is_empty() && s.row.limit.trim() != "—" {
                        format!("{} · {}", s.row.group, s.row.limit)
                    } else {
                        format!("{} · {}", s.row.reset, s.row.group)
                    };
                    StatItem::new(
                        "Next reset",
                        s.countdown.clone().unwrap_or_else(|| s.row.reset.clone()),
                    )
                    .sub(sub)
                    .tone(Tone::Info)
                }
                None if quota_summary.is_some() => StatItem::new("Next reset", "None")
                    .sub("All quotas at 100%")
                    .tone(Tone::Success),
                None => StatItem::new(
                    "Next reset",
                    if state.report_loading {
                        "Loading"
                    } else {
                        "Unavailable"
                    },
                )
                .sub("Parsed from /usage")
                .tone(Tone::Muted),
            };
            let ctx_stat = match &context_usage {
                Some(cu) => StatItem::new("Session context", format!("{}%", cu.percent))
                    .sub(format!("{} / {} tokens", cu.used_label, cu.size_label))
                    .tone(Tone::Info),
                None => StatItem::new("Session context", "Not reported")
                    .sub("Waiting for ACP usage_update")
                    .tone(Tone::Muted),
            };
            body = body.child(ui::stats::<Msg>([tightest_stat, reset_stat, ctx_stat]));

            if let Some(q) = &quota_summary {
                body = body.child(render_quota_table(q, "quota", now_ms));
            } else if !state.report_text.is_empty() {
                body = body.child(ui::md(state.report_text.clone()));
            }
        }
    }

    let scroll = ui::scroll::<Msg>()
        .key("overlay-scroll")
        .bar(ScrollBar::Always)
        .max(Bound {
            h: Some(Extent::Lines(22.0)),
            ..Bound::default()
        })
        .child(body);

    let mut refresh_btn = ui::button("Refresh report")
        .keys(["enter"])
        .on(state.panel_selection.is_multiple_of(2))
        .on_click(Msg::RefreshUsageReport);
    if state.report_loading {
        refresh_btn = refresh_btn.disabled("Report is loading");
    }

    let mut ov = ui::overlay::<Msg>()
        .key("panel")
        .anchor(Anchor::Center)
        .size(OverlaySize::Lg)
        .modal(true)
        .head("Usage & Quota")
        .icon("context")
        .end(close_button())
        .child(scroll);
    if !state.panel_error.is_empty() {
        ov = ov.child(
            ui::text(spans![ui::span(state.panel_error.clone()).style(Token::Error)])
                .wrap(Wrap::Word),
        );
    }
    ov.child(refresh_btn)
        .child(
            ui::text(
                "Up/Down/PgUp/PgDn scroll. Tab selects Refresh or Close. Enter activates; Esc returns to the conversation.",
            )
            .wrap(Wrap::Word),
        )
        .into()
}

#[derive(Debug, Clone)]
pub struct PanelChoice {
    pub label: String,
    pub detail: String,
    pub value: Option<String>,
    pub disabled: bool,
    pub msg: Msg,
}

fn format_account_snapshot(ctx: &RenderCtx<'_>) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(tier) = &ctx.state.metadata.tier {
        parts.push(format!("Tier: {}", tier.name));
    }
    let rows = ctx.state.quota_rows();
    if let Some(summary) = summarize_quota_rows(rows.as_deref()) {
        parts.push(format!(
            "Tightest quota: {} ({})",
            summary.tightest.remaining, summary.tightest.group
        ));
    }
    (!parts.is_empty()).then(|| parts.join(" | "))
}

pub fn account_choices(ctx: &RenderCtx<'_>, confirm_switch: bool) -> Vec<PanelChoice> {
    let state = ctx.state;
    let method = state.authentication.terminal_methods.first();
    let login_problem = method.and_then(terminal_login_problem);
    let busy_lock = state.auth_busy
        || state.busy
        || state.changing_config
        || state.session_operation.is_some();
    let login_disabled = busy_lock || login_problem.is_some();

    if confirm_switch {
        vec![
            PanelChoice {
                label: "Sign out and switch account".to_string(),
                detail: "Calls agy logout first (affects shared CLI/App/IDE login), then launches official login.".to_string(),
                value: None,
                disabled: login_disabled || !ctx.has_agent || state.disconnected || !state.authentication.logout,
                msg: Msg::ConfirmSwitchAccount,
            },
            PanelChoice {
                label: "Cancel".to_string(),
                detail: "Keep the current login and return to Account & sign-in.".to_string(),
                value: None,
                disabled: state.auth_busy,
                msg: Msg::OpenPanel(Panel::Account),
            },
        ]
    } else {
        vec![
            PanelChoice {
                label: "Sign in".to_string(),
                detail: "Open official terminal login. A cached account may be reused.".to_string(),
                value: None,
                disabled: login_disabled,
                msg: Msg::StartTerminalLogin { method_index: 0 },
            },
            PanelChoice {
                label: "Change account".to_string(),
                detail: "Review the shared-login warning before signing out and choosing another account.".to_string(),
                value: None,
                disabled: login_disabled || !ctx.has_agent || state.disconnected || !state.authentication.logout,
                msg: Msg::OpenPanel(Panel::SwitchAccount),
            },
            PanelChoice {
                label: "Quota and usage".to_string(),
                detail: "Read the active account’s official CLI quota report.".to_string(),
                value: None,
                disabled: !ctx.has_agent || state.disconnected,
                msg: Msg::OpenUsage,
            },
            PanelChoice {
                label: "Back to conversation".to_string(),
                detail: "Keep the current login and conversation.".to_string(),
                value: None,
                disabled: state.auth_busy,
                msg: Msg::ClosePanel,
            },
        ]
    }
}

pub fn permissions_choices(ctx: &RenderCtx<'_>) -> Vec<PanelChoice> {
    let mut choices = Vec::new();
    if let Some(mode) = find_mode_option(&ctx.state.metadata.config_options) {
        choices.push(PanelChoice {
            label: "Change session mode".to_string(),
            detail: "Choose a mode supplied by agy; not an OS sandbox guarantee.".to_string(),
            value: Some(config_label(mode)),
            disabled: !ctx.has_agent || ctx.state.disconnected || ctx.state.busy,
            msg: Msg::OpenPanel(Panel::Config {
                id: mode.id.0.to_string(),
            }),
        });
    }
    if !ctx.session_state.session_allow_rules.is_empty() {
        choices.push(PanelChoice {
            label: "Clear session allow rules".to_string(),
            detail: "Require confirmation again for future tool prompts in this session."
                .to_string(),
            value: Some(format!(
                "{} active",
                ctx.session_state.session_allow_rules.len()
            )),
            disabled: false,
            msg: Msg::ClearSessionAllowRules,
        });
    }
    choices.push(PanelChoice {
        label: "Back to conversation".to_string(),
        detail: "Leave permission and sandbox information.".to_string(),
        value: None,
        disabled: false,
        msg: Msg::ClosePanel,
    });
    choices
}

fn render_choices_list(ctx: &RenderCtx<'_>, choices: &[PanelChoice]) -> Node<Msg> {
    let state = ctx.state;
    let selected = state
        .panel_selection
        .min(choices.len().saturating_sub(1));
    let mut list = ui::list::<Msg>()
        .key("choices")
        .selected(format!("layer.panel.choices.row-{selected}"))
        .max_lines(ctx.layout.picker_max_lines)
        .empty("No matching choices.");
    for (idx, ch) in choices.iter().enumerate() {
        let mut row = ui::item(ch.label.clone())
            .key(format!("row-{idx}"))
            .detail(ch.detail.clone())
            .title(format!("{}: {}", ch.label, ch.detail))
            .on_click(ch.msg.clone());
        if let Some(val) = &ch.value {
            row = row.value(val.clone());
        }
        let disabled = ch.disabled
            || state.auth_busy
            || state.changing_config
            || state.session_operation.is_some();
        if disabled {
            row = row.disabled(true);
        }
        list = list.child(row);
    }
    list.into()
}

fn render_account_panel(ctx: &RenderCtx<'_>, confirm_switch: bool) -> Node<Msg> {
    let state = ctx.state;
    let method = state.authentication.terminal_methods.first();
    let login_problem = method.and_then(terminal_login_problem);
    let cmd_preview = method.map(|m| {
        let mut argv: Vec<&str> = vec![ctx.executable, "acp", "--sandbox"];
        for a in &m.args {
            argv.push(a.as_str());
        }
        serde_json::to_string(&argv).unwrap_or_default()
    });

    let mut top = ui::col::<Msg>().gap(Gap::Xs);
    if confirm_switch {
        top = top
            .child(
                ui::text(
                    "This signs out first. Antigravity shares credentials across CLI, App and IDE extensions, so they may also lose their login. If login is cancelled, the old credentials are not restored.",
                )
                .wrap(Wrap::Word),
            )
            .child(
                ui::text(
                    "Choose your other account in the official login flow. Afterwards this frontend starts a fresh session and keeps only your unsent draft. It does not replay the failed prompt or automatically transfer the old conversation.",
                )
                .wrap(Wrap::Word),
            );
        if let Some(cmd) = &cmd_preview {
            top = top.child(ui::code(cmd.clone()).wrap(true));
        }
    } else {
        let mut kv = ui::kv::<Msg>()
            .item(
                "ACP connection",
                if state.disconnected {
                    "Disconnected"
                } else if ctx.has_agent {
                    "Connected; model access not guaranteed"
                } else {
                    "Connecting"
                },
            )
            .item(
                "Subscription tier",
                state
                    .metadata
                    .tier
                    .as_ref()
                    .map(|t| t.name.clone())
                    .unwrap_or_else(|| "Not reported by ACP".to_string()),
            );
        if let Some(snapshot) = format_account_snapshot(ctx) {
            kv = kv.item("Cached snapshot", snapshot);
        }
        kv = kv
            .item("Account identity", "Not exposed by this ACP connection")
            .item("Credential owner", "Official agy shared authentication");

        top = top.child(kv).child(
            ui::text(
                "Sign in through agy’s interactive flow. This frontend stores no accounts or tokens. Switching requires signing in again, not selecting a saved-account pool. Login reconnects a fresh session and keeps your unsent draft.",
            )
            .wrap(Wrap::Word),
        );
        if !state.authentication_known {
            top = top.child(
                ui::text(if state.disconnected {
                    "No login descriptor received. Use the official CLI terminal login from your shell."
                } else {
                    "Waiting for agy to advertise sign-in options."
                })
                .wrap(Wrap::Word),
            );
        } else if method.is_none() {
            top = top.child(ui::text("agy did not advertise terminal sign-in support."));
        }
        if let Some(problem) = login_problem {
            top = top.child(ui::text(spans![ui::span(problem).style(Token::Error)]).wrap(Wrap::Word));
        } else if let Some(cmd) = &cmd_preview {
            top = top.child(ui::code(cmd.clone()).wrap(true));
        }
        if state.busy || state.changing_config || state.session_operation.is_some() {
            top = top.child(ui::text(
                "Wait for the active operation before signing in or changing accounts.",
            ));
        }
    }

    let scroll = ui::scroll::<Msg>()
        .key("overlay-scroll")
        .bar(ScrollBar::Always)
        .max(Bound {
            h: Some(Extent::Lines(18.0)),
            ..Bound::default()
        })
        .child(top);

    let choices = account_choices(ctx, confirm_switch);
    let mut end_btn = close_button();
    if state.auth_busy {
        end_btn = end_btn.disabled("Sign-in in progress");
    }

    let mut ov = ui::overlay::<Msg>()
        .key("panel")
        .anchor(Anchor::Center)
        .size(OverlaySize::Lg)
        .modal(true)
        .head(if confirm_switch {
            "Change shared account?"
        } else {
            "Account & sign-in"
        })
        .icon("user")
        .end(end_btn)
        .child(scroll);
    if !state.panel_error.is_empty() {
        ov = ov.child(
            ui::text(spans![ui::span(state.panel_error.clone()).style(Token::Error)])
                .wrap(Wrap::Word),
        );
    }
    ov = ov.child(render_choices_list(ctx, &choices));
    if state.auth_busy {
        ov = ov.child(
            ui::spinner()
                .style(SpinnerStyle::Dots)
                .label("Preparing official login; signing out if confirmed"),
        );
    }
    ov.child(
        ui::text("Up/Down or Tab selects; Enter chooses; Esc closes. Hover a row for its full description.")
            .wrap(Wrap::Word),
    )
    .into()
}

fn render_permissions_panel(ctx: &RenderCtx<'_>) -> Node<Msg> {
    let mode = find_mode_option(&ctx.state.metadata.config_options);
    let ws_roots = if ctx.additional_dirs > 0 {
        format!("{} (+{} --add-dir)", ctx.cwd.display(), ctx.additional_dirs)
    } else {
        ctx.cwd.display().to_string()
    };
    let caps = format_capability_list(ctx);
    let caps_label = if !caps.is_empty() {
        caps.join(", ")
    } else {
        "Connecting...".to_string()
    };

    let kv = ui::kv::<Msg>()
        .item(
            "Session mode",
            mode.map(config_label)
                .unwrap_or_else(|| "Not reported by agy".to_string()),
        )
        .item("Agent profile", ctx.agent_name.unwrap_or("Default"))
        .item("Workspace roots", ws_roots)
        .item(
            "Sandbox flag",
            if ctx.sandbox_enabled {
                "--sandbox enabled"
            } else {
                "Disabled (--no-sandbox)"
            },
        )
        .item("OS containment", "Not reported through ACP; not verified")
        .item("ACP capabilities", caps_label)
        .item(
            "Session allow rules",
            ctx.session_state.session_allow_rules.summary_label(),
        )
        .item(
            "Effective allow/deny rules",
            "Owned by agy; not reported through ACP",
        )
        .item(
            "Frontend approvals",
            "Always allow (session or command prefix), Allow once, or Deny; always sends server optionId; Enter never approves",
        );

    let scroll = ui::scroll::<Msg>()
        .key("overlay-scroll")
        .bar(ScrollBar::Always)
        .max(Bound {
            h: Some(Extent::Lines(18.0)),
            ..Bound::default()
        })
        .child(
            ui::col::<Msg>()
                .gap(Gap::Xs)
                .child(kv)
                .child(
                    ui::text(
                        "Existing agy rules can run tools without another prompt. Plan mode does not prove read-only access.",
                    )
                    .wrap(Wrap::Word),
                )
                .child(
                    ui::text(
                        "No permission bypass flag is enabled. This frontend does not provide filesystem or terminal RPC.",
                    )
                    .wrap(Wrap::Word),
                ),
        );

    let choices = permissions_choices(ctx);

    ui::overlay::<Msg>()
        .key("panel")
        .anchor(Anchor::Center)
        .size(OverlaySize::Lg)
        .modal(true)
        .head("Permissions & sandbox")
        .icon("shield")
        .end(close_button())
        .child(scroll)
        .child(render_choices_list(ctx, &choices))
        .child(
            ui::text("Up/Down or Tab selects; Enter chooses; Esc closes. Hover a row for its full description.")
                .wrap(Wrap::Word),
        )
        .into()
}

fn render_help_panel(ctx: &RenderCtx<'_>) -> Node<Msg> {
    let state = ctx.state;
    let catalog = command_catalog(&state.metadata.available_commands);
    let filtered = filter_commands(&catalog, &state.panel_draft.text);
    let sel = state
        .panel_selection
        .min(filtered.len().saturating_sub(1));

    let mut list = ui::list::<Msg>()
        .key("help-list")
        .selected(format!("layer.panel-help.help-list.c-{sel}"))
        .max_lines(ctx.layout.picker_max_lines)
        .empty("No matching commands");
    for (idx, cmd) in filtered.iter().enumerate() {
        let cat = match command_category(cmd) {
            CommandCategory::Frontend => "local",
            CommandCategory::Workflow => "workflow",
            CommandCategory::Skill => "skill",
        };
        list = list.child(
            ui::item(format!("/{}", cmd.name))
                .key(format!("c-{idx}"))
                .detail(cmd.description.clone())
                .value(cat)
                .on_click(Msg::ChooseCommand(cmd.clone())),
        );
    }

    ui::overlay::<Msg>()
        .key("panel-help")
        .anchor(Anchor::Center)
        .size(OverlaySize::Lg)
        .modal(true)
        .head("Commands")
        .end(close_button())
        .child(panel_draft_input(
            "search",
            PANEL_HELP_INPUT_ID,
            &state.panel_draft,
            "Filter commands...",
        ))
        .child(list)
        .into()
}

fn render_keys_panel(_ctx: &RenderCtx<'_>) -> Node<Msg> {
    let kv = ui::kv::<Msg>()
        .item("Enter", "Send prompt (while busy: queue; or select / or @ completion)")
        .item("Alt+Enter", "Steer: interrupt active turn and send immediately")
        .item("Shift+Enter", "Insert newline in composer")
        .item("Esc", "Close overlay, cancel active turn, or clear prompt")
        .item("Tab / Shift+Tab", "Complete /cmd, drill into @dir/, or cycle permission choices")
        .item("Ctrl+Y / Ctrl+N", "Allow once / Deny active permission request")
        .item("Ctrl+V", "Paste clipboard image or text into composer")
        .item("Ctrl+Z", "Undo composer edit")
        .item("Up / Down", "Navigate draft lines, autocomplete, or prompt history")
        .item("Ctrl+F", "Search current conversation (/find)")
        .item("Ctrl+C", "Cancel turn or exit cleanly");

    ui::overlay::<Msg>()
        .key("panel-keys")
        .anchor(Anchor::Center)
        .size(OverlaySize::Md)
        .modal(true)
        .head("Keyboard Shortcuts")
        .end(close_button())
        .child(kv)
        .into()
}

fn render_find_panel(ctx: &RenderCtx<'_>) -> Node<Msg> {
    let state = ctx.state;
    let matches = search_transcript(ctx.entries, &state.panel_draft.text, 40);
    let sel = state
        .panel_selection
        .min(matches.len().saturating_sub(1));

    let mut list = ui::list::<Msg>()
        .key("find-list")
        .selected(format!("layer.panel-find.find-list.m-{sel}"))
        .max_lines(ctx.layout.picker_max_lines)
        .empty(if state.panel_draft.text.trim().is_empty() {
            "Type to search messages, thoughts, tools, and diffs"
        } else {
            "No matches in current conversation"
        });
    for (idx, m) in matches.iter().enumerate() {
        list = list.child(
            ui::item(m.snippet.clone())
                .key(format!("m-{idx}"))
                .value(m.kind_label)
                .on_click(Msg::RevealEntry(m.entry_id.clone())),
        );
    }

    ui::overlay::<Msg>()
        .key("panel-find")
        .anchor(Anchor::Top)
        .size(OverlaySize::Lg)
        .modal(true)
        .head("Find in Conversation")
        .end(close_button())
        .child(panel_draft_input(
            "search",
            PANEL_FIND_INPUT_ID,
            &state.panel_draft,
            "Search transcript...",
        ))
        .child(list)
        .into()
}

fn render_queue_panel(ctx: &RenderCtx<'_>) -> Node<Msg> {
    let state = ctx.state;
    let queue = &ctx.session_state.queued_prompts;
    let can_send = !state.busy
        && ctx.has_agent
        && !state.disconnected
        && ctx.permissions.is_empty()
        && !state.auth_busy;
    let can_steer = state.busy
        && !state.steering
        && ctx.has_agent
        && !state.disconnected
        && ctx.permissions.is_empty()
        && !state.auth_busy;

    let mut body = ui::col::<Msg>().gap(Gap::Xs);
    if queue.is_empty() {
        body = body.child(ui::text(spans![
            ui::span("No queued prompts.").style(Token::Muted)
        ]));
    } else {
        for (idx, item) in queue.iter().enumerate() {
            let trimmed = compact_single_line(&item.text, 64);
            let preview = if trimmed.is_empty() {
                format!("{} image(s)", item.images.len())
            } else {
                trimmed
            };
            let mut btns = ui::row::<Msg>().gap(Gap::Xs);
            if can_steer {
                btns = btns.child(
                    ui::button("Steer")
                        .size(ButtonSize::Sm)
                        .variant(ButtonVariant::Default)
                        .icon("send")
                        .title("Interrupt active turn and send this item now")
                        .on_click(Msg::SteerQueued(idx)),
                );
            } else if idx == 0 && can_send {
                btns = btns.child(
                    ui::button("Send")
                        .size(ButtonSize::Sm)
                        .variant(ButtonVariant::Default)
                        .on_click(Msg::SendQueuedHead),
                );
            }
            if idx > 0 {
                btns = btns.child(
                    ui::button("Up")
                        .size(ButtonSize::Sm)
                        .variant(ButtonVariant::Quiet)
                        .on_click(Msg::MoveQueued {
                            from: idx,
                            to: idx - 1,
                        }),
                );
            }
            if idx + 1 < queue.len() {
                btns = btns.child(
                    ui::button("Down")
                        .size(ButtonSize::Sm)
                        .variant(ButtonVariant::Quiet)
                        .on_click(Msg::MoveQueued {
                            from: idx,
                            to: idx + 1,
                        }),
                );
            }
            btns = btns
                .child(
                    ui::button("Edit")
                        .size(ButtonSize::Sm)
                        .variant(ButtonVariant::Quiet)
                        .on_click(Msg::EditQueued(idx)),
                )
                .child(
                    ui::button("Drop")
                        .size(ButtonSize::Sm)
                        .variant(ButtonVariant::Danger)
                        .on_click(Msg::DropQueued(idx)),
                );
            body = body.child(
                ui::row()
                    .key(item.id.clone())
                    .justify(Justify::Between)
                    .align(Align::Center)
                    .child(ui::text(format!("#{}: {preview}", idx + 1)))
                    .child(btns),
            );
        }
    }

    let mut ov = ui::overlay::<Msg>()
        .key("panel-queue")
        .anchor(Anchor::Center)
        .size(OverlaySize::Lg)
        .modal(true)
        .head("Queued Prompts")
        .end(close_button())
        .child(body);

    if !queue.is_empty() {
        let mode_label = match state.user_prefs.queue_delivery {
            QueueDelivery::BatchAll => "Auto-delivery: Batch all",
            QueueDelivery::OneByOne => "Auto-delivery: One-by-one",
        };
        let mut foot = ui::row::<Msg>()
            .justify(Justify::Between)
            .align(Align::Center)
            .gap(Gap::Sm)
            .child(ui::text(spans![ui::span(mode_label).style(Token::Muted)]));
        let mut actions = ui::row::<Msg>().gap(Gap::Xs);
        if can_steer {
            actions = actions.child(
                ui::button(format!("Steer all ({})", queue.len()))
                    .size(ButtonSize::Sm)
                    .variant(ButtonVariant::Primary)
                    .icon("send")
                    .on_click(Msg::SteerAllQueued),
            );
        } else if can_send {
            actions = actions.child(
                ui::button(format!("Send all ({})", queue.len()))
                    .size(ButtonSize::Sm)
                    .variant(ButtonVariant::Primary)
                    .on_click(Msg::SendAllQueued),
            );
        }
        foot = foot.child(actions);
        ov = ov.foot(foot);
    }

    ov.into()
}

fn render_rename_panel(ctx: &RenderCtx<'_>) -> Node<Msg> {
    let state = ctx.state;
    let mut ov = ui::overlay::<Msg>()
        .key("panel-rename")
        .anchor(Anchor::Center)
        .size(OverlaySize::Md)
        .modal(true)
        .head("Rename Conversation")
        .end(close_button())
        .child(
            panel_draft_input(
                "name",
                PANEL_RENAME_INPUT_ID,
                &state.panel_draft,
                "Enter local session name (empty to clear)",
            )
            .on_send(|text| Msg::SubmitRename(Some(text.to_string()))),
        )
        .foot(
            ui::row()
                .gap(Gap::Sm)
                .justify(Justify::End)
                .child(close_button())
                .child(
                    ui::button("Save")
                        .variant(ButtonVariant::Primary)
                        .on_click(Msg::SubmitRename(None)),
                ),
        );
    if !state.panel_error.is_empty() {
        ov = ov.child(ui::text(spans![
            ui::span(state.panel_error.clone()).style(Token::Error)
        ]));
    }
    ov.into()
}

fn render_inspect_panel(
    ctx: &RenderCtx<'_>,
    title: &str,
    subtitle: Option<&str>,
    target: &InspectTarget,
) -> Node<Msg> {
    let mut scroll = ui::scroll::<Msg>()
        .bar(ScrollBar::Always)
        .max(Bound::h(Extent::Lines(28.0)));

    match target {
        InspectTarget::Text {
            text,
            truncated,
            path,
        } => {
            let mut code = ui::code(text.clone()).numbers(true).wrap(true);
            if let Some(p) = path {
                code = code.path(p.clone());
            }
            scroll = scroll.child(code);
            if *truncated {
                scroll = scroll.child(ui::text(spans![
                    ui::span("Preview truncated at 64 KiB.").style(Token::Muted)
                ]));
            }
        }
        InspectTarget::Diff { path, hunks } => {
            let mode = match ctx.state.user_prefs.diff_mode {
                DiffModePref::Auto => DiffMode::Auto,
                DiffModePref::Unified => DiffMode::Unified,
                DiffModePref::Split => DiffMode::Split,
            };
            scroll = scroll.child(ui::diff().path(path.clone()).mode(mode).hunks((**hunks).clone()));
        }
        InspectTarget::Dir { preview } => {
            let mut list = ui::list::<Msg>().max_lines(20);
            for (idx, item) in preview.entries.iter().enumerate() {
                list = list.child(
                    ui::item(item.name.clone())
                        .key(format!("d-{idx}"))
                        .icon(if item.kind == crate::files::WorkspaceEntryKind::Dir {
                            "folder"
                        } else {
                            "file"
                        })
                        .detail(item.path.clone()),
                );
            }
            scroll = scroll.child(list);
        }
        InspectTarget::ImageBlob {
            blob_id,
            mime_type,
            name,
        } => {
            scroll = scroll.child(
                ui::image()
                    .blob(blob_id.clone())
                    .alt(format!("{name} ({mime_type})")),
            );
        }
        InspectTarget::Tool { call } => {
            let step = ToolStep {
                id: "inspect-tool".to_string(),
                call: (**call).clone(),
                approved: None,
                started_at: None,
                ended_at: None,
                cache: ToolStepCache::default(),
            };
            for child in render_tool_body_nodes(&step, ctx.cwd, ctx.state.user_prefs.diff_mode) {
                scroll = scroll.child(child);
            }
        }
    }

    let mut ov = ui::overlay::<Msg>()
        .key("panel-inspect")
        .anchor(Anchor::Center)
        .size(OverlaySize::Lg)
        .modal(true)
        .head(title.to_string())
        .end(close_button());
    if let Some(sub) = subtitle {
        ov = ov.meta(sub.to_string());
    }
    ov.child(scroll).into()
}

fn render_elicitation_url_panel(
    request_id: &str,
    title: &str,
    message: &str,
    url: &str,
) -> Node<Msg> {
    ui::overlay::<Msg>()
        .key("panel-elicit-url")
        .anchor(Anchor::Center)
        .size(OverlaySize::Md)
        .modal(true)
        .head(title.to_string())
        .child(ui::text(message.to_string()).wrap(Wrap::Word))
        .child(ui::code(url.to_string()).wrap(true))
        .foot(
            ui::row()
                .gap(Gap::Sm)
                .child(
                    ui::button("Open in browser")
                        .variant(ButtonVariant::Primary)
                        .icon("external-link")
                        .on_click(Msg::OpenExternalUrl(url.to_string())),
                )
                .child(
                    ui::button("Copy URL")
                        .variant(ButtonVariant::Default)
                        .icon("copy")
                        .on_click(Msg::CopyText(url.to_string())),
                )
                .child(
                    ui::button("Done")
                        .variant(ButtonVariant::Default)
                        .on_click(Msg::ElicitationUrlDone {
                            request_id: request_id.to_string(),
                        }),
                )
                .child(
                    ui::button("Cancel")
                        .variant(ButtonVariant::Quiet)
                        .on_click(Msg::ElicitationUrlCancel {
                            request_id: request_id.to_string(),
                        }),
                ),
        )
        .into()
}

fn render_follow_up_panel(ctx: &RenderCtx<'_>) -> Node<Msg> {
    let Some(fu) = &ctx.state.follow_up else {
        return ui::overlay::<Msg>()
            .key("panel-followup")
            .anchor(Anchor::Center)
            .size(OverlaySize::Md)
            .modal(true)
            .head("Follow-up")
            .end(close_button())
            .into();
    };

    let mut form_col = ui::col::<Msg>()
        .key("form")
        .role("agy.followup.form")
        .gap(Gap::Md);
    if !fu.message.is_empty() {
        form_col = form_col.child(ui::text(fu.message.clone()).wrap(Wrap::Word));
    }

    for (idx, field) in fu.fields.iter().enumerate() {
        let mut fld = ui::field::<Msg>(field.label.clone())
            .key(format!("field-{idx}"))
            .required(field.required);
        if let Some(desc) = &field.description {
            fld = fld.hint(desc.clone());
        }
        let ans = fu.answers.get(&field.name);
        match &field.kind {
            QuestionFieldKind::Boolean { .. } => {
                let current = match ans {
                    Some(QuestionAnswerValue::Bool(b)) => Some(*b),
                    _ => None,
                };
                fld = fld.child(
                    ui::row()
                        .gap(Gap::Xs)
                        .child(
                            ui::button("Yes")
                                .size(ButtonSize::Sm)
                                .variant(if current == Some(true) {
                                    ButtonVariant::Primary
                                } else {
                                    ButtonVariant::Default
                                })
                                .on_click(Msg::FollowUpSetBool {
                                    field: field.name.clone(),
                                    value: true,
                                }),
                        )
                        .child(
                            ui::button("No")
                                .size(ButtonSize::Sm)
                                .variant(if current == Some(false) {
                                    ButtonVariant::Primary
                                } else {
                                    ButtonVariant::Default
                                })
                                .on_click(Msg::FollowUpSetBool {
                                    field: field.name.clone(),
                                    value: false,
                                }),
                        ),
                );
            }
            QuestionFieldKind::SingleSelect { options, .. } => {
                let current = match ans {
                    Some(QuestionAnswerValue::Text(s)) => s.as_str(),
                    _ => "",
                };
                let mut list = ui::col::<Msg>()
                    .role("agy.followup.options")
                    .gap(Gap::Xs);
                for opt in options {
                    list = list.child(
                        ui::button(opt.label.clone())
                            .role("agy.followup.option")
                            .title(opt.label.clone())
                            .size(ButtonSize::Sm)
                            .variant(if current == opt.value {
                                ButtonVariant::Primary
                            } else {
                                ButtonVariant::Default
                            })
                            .on_click(Msg::FollowUpChooseOption {
                                field: field.name.clone(),
                                value: opt.value.clone(),
                                multi: false,
                            }),
                    );
                }
                fld = fld.child(list);
            }
            QuestionFieldKind::MultiSelect { options, .. } => {
                let selected = match ans {
                    Some(QuestionAnswerValue::Multi(list)) => list.as_slice(),
                    _ => &[],
                };
                let mut list = ui::col::<Msg>()
                    .role("agy.followup.options")
                    .gap(Gap::Xs);
                for opt in options {
                    let is_on = selected.iter().any(|s| s == &opt.value);
                    list = list.child(
                        ui::button(opt.label.clone())
                            .role("agy.followup.option")
                            .title(opt.label.clone())
                            .size(ButtonSize::Sm)
                            .on(is_on)
                            .variant(if is_on {
                                ButtonVariant::Primary
                            } else {
                                ButtonVariant::Default
                            })
                            .on_click(Msg::FollowUpChooseOption {
                                field: field.name.clone(),
                                value: opt.value.clone(),
                                multi: true,
                            }),
                    );
                }
                fld = fld.child(list);
            }
            QuestionFieldKind::Text { .. }
            | QuestionFieldKind::Number { .. }
            | QuestionFieldKind::Integer { .. } => {
                let text = match ans {
                    Some(QuestionAnswerValue::Text(s)) => s.clone(),
                    _ => String::new(),
                };
                let field_name = field.name.clone();
                let cursor = text.encode_utf16().count();
                fld = fld.child(
                    ui::input()
                        .key(format!("fu-field-{idx}"))
                        .text(text)
                        .cursor(cursor)
                        .variant(InputVariant::Field)
                        .on_focus(Msg::FollowUpSelectField(idx))
                        .on_edit(move |ed| Msg::FollowUpEditText {
                            field: field_name.clone(),
                            edit: ed.clone(),
                        }),
                );
            }
        }
        form_col = form_col.child(fld);
    }

    if let Some(err) = &fu.error {
        form_col = form_col.child(ui::text(spans![ui::span(err.clone()).style(Token::Error)]));
    }

    ui::overlay::<Msg>()
        .key("panel-followup")
        .anchor(Anchor::Center)
        .size(OverlaySize::Lg)
        .modal(true)
        .head(fu.title.clone())
        .child(
            ui::scroll()
                .key("scroll")
                .bar(ScrollBar::Always)
                .max(Bound::h(Extent::Lines(22.0)))
                .child(form_col),
        )
        .foot(
            ui::row()
                .gap(Gap::Sm)
                .justify(Justify::End)
                .child(
                    ui::button("Cancel")
                        .variant(ButtonVariant::Quiet)
                        .on_click(Msg::FollowUpCancel),
                )
                .child(
                    ui::button("Decline")
                        .variant(ButtonVariant::Default)
                        .on_click(Msg::FollowUpDecline),
                )
                .child(
                    ui::button("Submit")
                        .variant(ButtonVariant::Primary)
                        .on_click(Msg::FollowUpSubmit),
                ),
        )
        .into()
}
