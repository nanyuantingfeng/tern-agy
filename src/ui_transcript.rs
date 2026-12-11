use agent_client_protocol::schema::v1::{
    CompactionStatus, PlanEntryStatus, ToolCallContent, ToolCallStatus,
};
use tern_sdk::spans;
use tern_sdk::ui::{
    self, Align, Approved, AvatarSize, AvatarVariant, ButtonSize, ButtonVariant, ChecklistItem,
    ChecklistMode, DiffMode, Fx, Gap, ItemStatus, Justify, Node, Phase, ShimmerMode, SpinnerStyle,
    Status, TargetKind, Token, Tone, ToolFrame, Wrap,
};

use crate::acp::ConnectionStage;
use crate::model::{MessageRole, ToolApproval, ToolStep, TranscriptEntry};
use crate::prefs::{DiffMode as DiffModePref, ToolDisplay as ToolDisplayPref};
use crate::state::InspectTarget;
use crate::ui::{Msg, RenderCtx};
use crate::ui_format::{
    TranscriptDisplayItem, build_unified_diff_hunks, format_duration_ms, format_path_label,
    format_tool_body_text, partition_transcript_display_items, summarize_thought_topic,
    summarize_tool_call,
};

pub fn startup_stage_label(stage: Option<ConnectionStage>, fallback_phase: &str) -> String {
    match stage {
        Some(ConnectionStage::Spawning) => "Starting agy process (1/4)".to_string(),
        Some(ConnectionStage::Initializing) => "Checking ACP & account auth (2/4)".to_string(),
        Some(ConnectionStage::OpeningSession) => "Opening workspace session (3/4)".to_string(),
        Some(ConnectionStage::SyncingConfig) => "Syncing model & mode (4/4)".to_string(),
        None => {
            if fallback_phase.is_empty() {
                "Connecting to Antigravity".to_string()
            } else {
                fallback_phase.to_string()
            }
        }
    }
}

pub fn render_main(ctx: &RenderCtx<'_>) -> Node<Msg> {
    let state = ctx.state;
    let st = ctx.session_state;
    let total = ctx.entries.len();
    let visible_start = total.saturating_sub(st.history_visible_count);
    let hidden_count = visible_start;
    let visible_entries = &ctx.entries[visible_start..];

    let mut root = ui::col::<Msg>();

    if hidden_count > 0 {
        let label = if hidden_count == 1 {
            "1 earlier entry hidden for speed".to_string()
        } else {
            format!("{hidden_count} earlier entries hidden for speed")
        };
        let older_bar = ui::row::<Msg>()
            .key("older-history")
            .prop("chatPart", "notice")
            .justify(Justify::Between)
            .align(Align::Center)
            .gap(Gap::Sm)
            .wrap(true)
            .child(ui::text(spans![ui::span(label).style(Token::Muted)]))
            .child(
                ui::row()
                    .gap(Gap::Xs)
                    .child(
                        ui::button("Load 50 more")
                            .size(ButtonSize::Sm)
                            .variant(ButtonVariant::Quiet)
                            .on_click(Msg::LoadMoreHistory(st.history_visible_count + 50)),
                    )
                    .child(
                        ui::button(format!("Show all ({total})"))
                            .size(ButtonSize::Sm)
                            .variant(ButtonVariant::Quiet)
                            .on_click(Msg::LoadMoreHistory(total)),
                    ),
            );
        root = root.child(older_bar);
    }

    if visible_entries.is_empty() {
        root = root.child(render_welcome(ctx));
        return root.into();
    }

    let items =
        partition_transcript_display_items(visible_entries, state.busy, &st.work_group_overrides);

    for item in items {
        match item {
            TranscriptDisplayItem::WorkGroup {
                group_id,
                summary,
                expanded,
                member_indices,
            } => {
                let label = if expanded {
                    format!("Hide {summary}")
                } else {
                    format!("+ {summary}")
                };
                let row = ui::row::<Msg>()
                    .key(group_id.clone())
                    .prop("chatPart", "note")
                    .role("agy.work-group")
                    .align(Align::Center)
                    .gap(Gap::Xs)
                    .title(if expanded {
                        format!("Collapse {summary}")
                    } else {
                        format!("Show {summary}")
                    })
                    .on_click(Msg::ToggleWorkGroup {
                        group_id: group_id.clone(),
                        expanded: !expanded,
                    })
                    .child(ui::icon("tools"))
                    .child(ui::text(spans![ui::span(label).style(Token::Muted)]));
                root = root.child(row);
                if expanded {
                    for vis_idx in member_indices {
                        let global_idx = visible_start + vis_idx;
                        root = root.child(render_entry(
                            ctx,
                            &visible_entries[vis_idx],
                            global_idx,
                            total,
                        ));
                    }
                }
            }
            TranscriptDisplayItem::Entry { visible_index } => {
                let global_idx = visible_start + visible_index;
                root = root.child(render_entry(
                    ctx,
                    &visible_entries[visible_index],
                    global_idx,
                    total,
                ));
            }
        }
    }

    root.into()
}

fn render_welcome(ctx: &RenderCtx<'_>) -> Node<Msg> {
    let state = ctx.state;
    let stage_label = startup_stage_label(state.connection_stage, &state.phase);
    let welcome_title = if ctx.has_agent {
        "Ask Antigravity about this project"
    } else if state.disconnected {
        "Antigravity is unavailable"
    } else {
        "Connecting to Antigravity"
    };
    let welcome_subtitle = if ctx.has_agent {
        "Type / for commands or @ to attach files, directories, and images."
    } else if state.disconnected {
        "Open /account to sign in, or press Ctrl+C to return to your shell."
    } else {
        "Initializing ACP subprocess, verifying shared agy authentication, and opening session..."
    };

    let mut inner = ui::col::<Msg>()
        .gap(if ctx.layout.compact_empty {
            Gap::Xs
        } else {
            Gap::Sm
        })
        .align(Align::Center);

    if !ctx.has_agent && !state.disconnected {
        inner = inner.child(
            ui::row()
                .key("startup-progress")
                .gap(Gap::Sm)
                .align(Align::Center)
                .child(ui::spinner().style(SpinnerStyle::Orbit))
                .child(ui::shimmer(stage_label.clone()).mode(ShimmerMode::Classic))
                .child(ui::elapsed().age(ctx.hud_age_ms)),
        );
    }

    if !ctx.layout.compact_empty
        && let Some(blob_id) = ctx.agent_avatar_blob
    {
        inner = inner.child(
            ui::avatar("AG")
                .key("agy-brand")
                .role("agy.brand.avatar")
                .variant(AvatarVariant::Square)
                .size(AvatarSize::Lg)
                .blob(blob_id)
                .seed("antigravity")
                .title("Antigravity (agy acp)"),
        );
    }

    inner = inner
        .child(ui::text(spans![ui::span(welcome_title).style(Token::Strong)]))
        .child(
            ui::text(spans![ui::span(if ctx.layout.compact_empty {
                if ctx.has_agent {
                    "Use / for commands or @ for files & dirs."
                } else {
                    stage_label.as_str()
                }
            } else {
                welcome_subtitle
            })
            .style(Token::Muted)])
            .wrap(Wrap::Word),
        );

    ui::card::<Msg>()
        .key("welcome")
        .prop("chatPart", "welcome")
        .role("omp.welcome")
        .child(inner)
        .into()
}

fn render_entry(
    ctx: &RenderCtx<'_>,
    entry: &TranscriptEntry,
    global_idx: usize,
    total_entries: usize,
) -> Node<Msg> {
    let state = ctx.state;
    let st = ctx.session_state;
    let recent = global_idx + 2 >= total_entries;

    match entry {
        TranscriptEntry::Message(msg) => {
            if msg.role == MessageRole::User {
                let mut card = ui::card::<Msg>()
                    .key(msg.id.clone())
                    .prop("chatPart", "prompt")
                    .role("omp.user")
                    .tone(Tone::User);

                for (idx, img) in msg.images.iter().enumerate() {
                    let key = format!("{}:img:{idx}", msg.id);
                    if let Some(blob_id) = ctx.image_blobs.get(&key) {
                        card = card.child(
                            ui::image()
                                .key(format!("img-{idx}"))
                                .blob(blob_id.clone())
                                .alt(img.mime_type.clone())
                                .on_click(Msg::InspectTarget {
                                    title: "Message image".to_string(),
                                    subtitle: Some(img.mime_type.clone()),
                                    target: InspectTarget::ImageBlob {
                                        blob_id: blob_id.clone(),
                                        mime_type: img.mime_type.clone(),
                                        name: "image".to_string(),
                                    },
                                }),
                        );
                    }
                }
                if !msg.text.is_empty() {
                    card = card.child(ui::text(msg.text.clone()).wrap(Wrap::Char));
                }
                card.into()
            } else {
                let streaming = state.busy && global_idx + 1 == total_entries;
                let mut col = ui::col::<Msg>()
                    .key(msg.id.clone())
                    .prop("chatPart", "reply")
                    .role("omp.assistant")
                    .gap(Gap::Xs);

                for (idx, img) in msg.images.iter().enumerate() {
                    let key = format!("{}:img:{idx}", msg.id);
                    if let Some(blob_id) = ctx.image_blobs.get(&key) {
                        col = col.child(
                            ui::image()
                                .key(format!("img-{idx}"))
                                .blob(blob_id.clone())
                                .alt(img.mime_type.clone())
                                .on_click(Msg::InspectTarget {
                                    title: "Message image".to_string(),
                                    subtitle: Some(img.mime_type.clone()),
                                    target: InspectTarget::ImageBlob {
                                        blob_id: blob_id.clone(),
                                        mime_type: img.mime_type.clone(),
                                        name: "image".to_string(),
                                    },
                                }),
                        );
                    }
                }
                if !msg.text.is_empty() {
                    col = col.child(ui::md(msg.text.clone()).stream(streaming));
                }
                col.into()
            }
        }
        TranscriptEntry::Thought(thought) => {
            let running = thought.ended_at.is_none() && state.busy;
            let open = st
                .thought_fold_overrides
                .get(&thought.id)
                .copied()
                .unwrap_or(running || state.user_prefs.thought_expanded);
            let elapsed = thought
                .ended_at
                .unwrap_or(ctx.now_ms)
                .saturating_sub(thought.started_at);
            let topic = summarize_thought_topic(&thought.text, 68);
            let elapsed_text = format_duration_ms(elapsed);
            let head_spans = if running {
                match topic {
                    Some(t) => spans![
                        ui::span("Thinking").fx(Fx::Shimmer),
                        ui::span(format!(" · {t}")).style(Token::Muted)
                    ],
                    None => spans![ui::span("Thinking").fx(Fx::Shimmer)],
                }
            } else {
                match topic {
                    Some(t) => spans![
                        ui::span(format!("Thought for {elapsed_text}")).style(Token::Muted),
                        ui::span(format!(" · {t}")).style(Token::Dim)
                    ],
                    None => spans![
                        ui::span(format!("Thought for {elapsed_text}")).style(Token::Muted)
                    ],
                }
            };
            let entry_id = thought.id.clone();
            let mut sec = ui::section::<Msg>()
                .key("thought")
                .prop("chatPart", "thought")
                .head(head_spans)
                .collapsible(true)
                .collapsed(!open)
                .on_toggle(move |collapsed| Msg::ToggleThought {
                    entry_id: entry_id.clone(),
                    expanded: !collapsed,
                })
                .child(ui::md(thought.text.clone()).key("reasoning").stream(running));
            if running {
                sec = sec.prop("live", true);
            } else {
                sec = sec.prop("took", elapsed);
            }
            ui::col::<Msg>()
                .key(thought.id.clone())
                .prop("chatPart", "reply")
                .child(sec)
                .into()
        }
        TranscriptEntry::Tool(step) => render_tool_step(ctx, step, recent),
        TranscriptEntry::Plan(plan) => {
            let items: Vec<ChecklistItem> = plan
                .entries
                .iter()
                .enumerate()
                .map(|(i, item)| ChecklistItem {
                    id: i.to_string(),
                    text: item.content.clone().into(),
                    status: Some(match item.status {
                        PlanEntryStatus::InProgress => ItemStatus::Active,
                        PlanEntryStatus::Completed => ItemStatus::Done,
                        _ => ItemStatus::Pending,
                    }),
                    note: None,
                })
                .collect();
            let done = plan
                .entries
                .iter()
                .filter(|e| e.status == PlanEntryStatus::Completed)
                .count();
            ui::checklist::<Msg>()
                .key(plan.id.clone())
                .prop("chatPart", "plan")
                .mode(ChecklistMode::Full)
                .note(format!("{done}/{}", plan.entries.len()))
                .phases(vec![Phase {
                    id: "tasks".to_string(),
                    title: Some("Plan".into()),
                    items,
                    collapsed: None,
                }])
                .into()
        }
        TranscriptEntry::Notice(notice) => {
            let mut col = ui::col::<Msg>()
                .key(notice.id.clone())
                .prop("chatPart", "notice")
                .gap(Gap::Xs);
            if let Some(title) = &notice.title {
                let mut kv = ui::kv::<Msg>();
                for (k, v) in &notice.items {
                    kv = kv.item(k.clone(), v.clone());
                }
                col = col.child(
                    ui::card::<Msg>()
                        .head(title.clone())
                        .child(kv),
                );
            } else {
                let style = if notice.error {
                    Token::Error
                } else {
                    Token::Muted
                };
                col = col.child(
                    ui::text(spans![ui::span(notice.text.clone()).style(style)]).wrap(Wrap::Word),
                );
                if notice.error && (notice.retryable || state.disconnected) {
                    let mut actions = ui::row::<Msg>().gap(Gap::Xs);
                    if notice.retryable && ctx.has_agent && !state.busy {
                        actions = actions.child(
                            ui::button("Retry")
                                .size(ButtonSize::Sm)
                                .variant(ButtonVariant::Default)
                                .on_click(Msg::RetryLastPrompt),
                        );
                    }
                    if state.disconnected && !state.auth_busy {
                        actions = actions.child(
                            ui::button("Reconnect")
                                .size(ButtonSize::Sm)
                                .variant(ButtonVariant::Default)
                                .on_click(Msg::Reconnect),
                        );
                    }
                    col = col.child(actions);
                }
            }
            col.into()
        }
        TranscriptEntry::Compaction(comp) => {
            let label = match comp.status {
                CompactionStatus::InProgress => "Compacting conversation context...",
                CompactionStatus::Completed => "Conversation context compacted",
                CompactionStatus::Failed => "Context compaction failed",
                CompactionStatus::Cancelled => "Context compaction cancelled",
                _ => "Context compaction",
            };
            let entry_id = comp.id.clone();
            let open = st
                .thought_fold_overrides
                .get(&comp.id)
                .copied()
                .unwrap_or(false);
            let mut sec = ui::section::<Msg>()
                .key(comp.id.clone())
                .prop("chatPart", "notice")
                .head(spans![ui::span(label).style(Token::Muted)])
                .collapsible(true)
                .collapsed(!open)
                .on_toggle(move |collapsed| Msg::ToggleThought {
                    entry_id: entry_id.clone(),
                    expanded: !collapsed,
                });
            if !comp.text.is_empty() {
                sec = sec.child(ui::md(comp.text.clone()));
            }
            if let Some(err) = &comp.error {
                sec = sec.child(ui::text(spans![ui::span(err.clone()).style(Token::Error)]));
            }
            sec.into()
        }
    }
}

fn render_tool_step(ctx: &RenderCtx<'_>, step: &ToolStep, recent: bool) -> Node<Msg> {
    let summary = summarize_tool_call(&step.call, ctx.cwd);
    let status = match step.call.fields.status {
        Some(ToolCallStatus::InProgress) => Status::Running,
        Some(ToolCallStatus::Completed) => Status::Done,
        Some(ToolCallStatus::Failed) => Status::Error,
        _ => Status::Pending,
    };
    let running = matches!(status, Status::Running | Status::Pending);
    let default_collapsed = match ctx.state.user_prefs.tool_display {
        ToolDisplayPref::Expanded => !recent && !running && status != Status::Error,
        ToolDisplayPref::Compact => !running && status != Status::Error,
    };
    let collapsed = ctx
        .session_state
        .tool_fold_overrides
        .get(&step.id)
        .copied()
        .unwrap_or(default_collapsed);

    let tool_name = summary.name.clone().unwrap_or_else(|| "tool".to_string());
    let entry_id = step.id.clone();
    let mut node = ui::tool::<Msg>(tool_name)
        .key(step.id.clone())
        .title(summary.title.clone())
        .status(status)
        .frame(ToolFrame::Inline)
        .collapsible(true)
        .collapsed(collapsed)
        .on_toggle(move |is_collapsed| Msg::ToggleTool {
            entry_id: entry_id.clone(),
            collapsed: is_collapsed,
        });

    if let Some(target) = &summary.target {
        node = node.target(target.clone());
    }
    if let Some(tk) = summary.target_kind {
        let kind = match tk {
            "command" => TargetKind::Command,
            "path" => TargetKind::Path,
            "pattern" => TargetKind::Pattern,
            "query" => TargetKind::Query,
            _ => TargetKind::Text,
        };
        node = node.target_kind(kind);
    }
    if let Some(intent) = &summary.intent {
        node = node.intent(intent.clone());
    }
    if let Some(full_cmd) = &summary.full_command {
        node = node.prop("command", full_cmd.clone());
    }
    if let Some(diff_meta) = &summary.diff_meta {
        node = node.meta(vec![diff_meta.clone().into()]);
    }
    if let Some(exit) = summary.exit_code
        && exit != 0
    {
        node = node.exit(exit);
    }
    if let Some(started) = step.started_at {
        if let Some(ended) = step.ended_at {
            node = node.took(ended.saturating_sub(started));
        } else if running {
            node = node.age(ctx.now_ms.saturating_sub(started) as i64);
        }
    }
    if let Some(approved) = step.approved {
        node = node.approved(match approved {
            ToolApproval::Once => Approved::Once,
            ToolApproval::Always => Approved::Always,
            ToolApproval::Denied => Approved::Denied,
        });
    }

    for child in render_tool_body_nodes(step, ctx.cwd, ctx.state.user_prefs.diff_mode) {
        node = node.child(child);
    }

    node.into()
}

pub fn render_tool_body_nodes(
    step: &ToolStep,
    cwd: &std::path::Path,
    diff_mode_pref: DiffModePref,
) -> Vec<Node<Msg>> {
    let mut children: Vec<Node<Msg>> = Vec::new();
    let summary = summarize_tool_call(&step.call, cwd);

    let command_shown_in_header = summary
        .full_command
        .as_deref()
        .is_some_and(|cmd| !cmd.contains('\n') && summary.target.as_deref() == Some(cmd.trim()));

    if let Some(cmd) = &summary.full_command
        && !command_shown_in_header
    {
        children.push(
            ui::code(cmd.clone())
                .lang("sh")
                .wrap(true)
                .into(),
        );
    }

    let diff_mode = match diff_mode_pref {
        DiffModePref::Auto => DiffMode::Auto,
        DiffModePref::Unified => DiffMode::Unified,
        DiffModePref::Split => DiffMode::Split,
    };

    if let Some(contents) = &step.call.fields.content {
        for (idx, item) in contents.iter().enumerate() {
            if let ToolCallContent::Diff(d) = item {
                let rel_path = format_path_label(&d.path.to_string_lossy(), cwd);
                let result = build_unified_diff_hunks(
                    d.old_text.as_deref().unwrap_or(""),
                    &d.new_text,
                    3,
                );
                if !result.hunks.is_empty() {
                    let hunks_for_inspect = result.hunks.clone();
                    children.push(
                        ui::diff()
                            .key(format!("diff-{idx}"))
                            .path(rel_path.clone())
                            .mode(diff_mode.clone())
                            .hunks(result.hunks)
                            .on_click(Msg::InspectTarget {
                                title: rel_path.clone(),
                                subtitle: Some(format!(
                                    "+{} \u{2212}{}",
                                    result.added, result.removed
                                )),
                                target: InspectTarget::Diff {
                                    path: rel_path,
                                    hunks: hunks_for_inspect,
                                },
                            })
                            .into(),
                    );
                }
            }
        }
    }

    for (idx, text) in format_tool_body_text(step).into_iter().enumerate() {
        let lines: Vec<&str> = text.lines().collect();
        let preview = if lines.len() > 16 {
            format!(
                "{}\n... ({} more lines)",
                lines[..16].join("\n"),
                lines.len() - 16
            )
        } else {
            text.clone()
        };
        children.push(
            ui::code(preview)
                .key(format!("out-{idx}"))
                .wrap(true)
                .into(),
        );
    }

    if children.is_empty()
        && !command_shown_in_header
        && let Some(raw_in) = &step.call.fields.raw_input
        && let Ok(pretty) = serde_json::to_string_pretty(raw_in)
    {
        children.push(ui::code(pretty).lang("json").wrap(true).into());
    }

    // Action row for inspecting or opening in split pane.
    let mut bar = ui::row::<Msg>().gap(Gap::Xs);
    let mut has_bar = false;
    if summary.target_kind == Some("path")
        && let Some(target) = &summary.target
    {
        bar = bar.child(
            ui::button("Open in split")
                .size(ButtonSize::Sm)
                .variant(ButtonVariant::Quiet)
                .icon("external-link")
                .on_click(Msg::OpenSplit {
                    path: target.clone(),
                    line: None,
                }),
        );
        has_bar = true;
    }
    bar = bar.child(
        ui::button("Inspect")
            .size(ButtonSize::Sm)
            .variant(ButtonVariant::Quiet)
            .icon("expand")
            .on_click(Msg::InspectTarget {
                title: summary.title.clone(),
                subtitle: summary.target.clone(),
                target: InspectTarget::Tool {
                    call: Box::new(step.call.clone()),
                },
            }),
    );
    if has_bar || !children.is_empty() || command_shown_in_header {
        children.push(bar.into());
    }

    children
}
