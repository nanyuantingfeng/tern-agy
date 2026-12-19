use std::path::Path;

use agent_client_protocol::schema::v1::SessionConfigKind;
use tern_sdk::spans;
use tern_sdk::ui::{
    self, Actions, Align, Anchor, AttachmentVariant, Bound, ButtonSize, ButtonVariant,
    ButtonsVariant, ChecklistItem, ChecklistMode, Decor, EffortLevel, Extent, Gap, IconAction,
    InputVariant, ItemStatus, Justify, MeterMark, Node, OverlaySize, Phase, ScrollBar,
    ShimmerMode, SpinnerStyle, Status, TargetKind, Thresholds, Token, Tone, Wrap,
};

use crate::commands::{
    config_label, find_mode_option, find_model_option, find_thinking_option,
};
use crate::context_budget::{DraftBudgetLevel, format_compact_tokens};
use crate::files::{
    INLINE_IMAGE_GLYPH, WorkspaceEntryKind, extract_inline_reference_decor, image_mime_type,
};
use crate::model::{ToolStep, ToolStepCache, TranscriptEntry};
use crate::permissions::{ApprovalAction, build_approval_choices};
use crate::state::{InspectTarget, Panel};
use crate::ui_transcript::{render_cached_tool_body_nodes, startup_stage_label};
use crate::ui::{Msg, RenderCtx};
use crate::ui_format::{
    compact_single_line, format_context_usage, format_plan_summary, summarize_thought_topic,
};

pub const DOCK_DRAFT_ID: &str = "dock.composer-shell.composer.draft";

fn thinking_to_effort(value: &str) -> EffortLevel {
    match value.to_ascii_lowercase().as_str() {
        "off" => EffortLevel::Off,
        "low" => EffortLevel::Low,
        "medium" | "med" => EffortLevel::Medium,
        "high" => EffortLevel::High,
        "xhigh" | "extra" => EffortLevel::Xhigh,
        "max" => EffortLevel::Max,
        _ => EffortLevel::Minimal,
    }
}

fn live_task_label(ctx: &RenderCtx<'_>) -> String {
    if ctx.state.cancelling {
        return "Stopping".to_string();
    }
    if let Some(last) = ctx.entries.last() {
        match last {
            TranscriptEntry::Thought(t) if t.ended_at.is_none() => {
                if let Some(topic) = summarize_thought_topic(&t.text, 52) {
                    return format!("Thinking · {topic}");
                }
                return "Thinking".to_string();
            }
            TranscriptEntry::Tool(step) => {
                let cached = step.cached_render(ctx.cwd);
                let s = &cached.summary;
                return s.title.clone();
            }
            _ => {}
        }
    }
    if ctx.state.phase.is_empty() {
        "Working".to_string()
    } else {
        ctx.state.phase.clone()
    }
}

pub fn render_dock(ctx: &RenderCtx<'_>) -> Node<Msg> {
    let state = ctx.state;
    let st = ctx.session_state;
    let permission = ctx.permissions.first();

    let current_model = find_model_option(&state.metadata.config_options);
    let current_thinking = find_thinking_option(&state.metadata.config_options);
    let current_mode = find_mode_option(&state.metadata.config_options);
    let context_usage = format_context_usage(state.metadata.usage.as_ref());
    let plan_summary = format_plan_summary(ctx.active_plan);

    let has_attachments = !st.attached_files.is_empty()
        || !st.attached_dirs.is_empty()
        || !st.attached_images.is_empty();
    let has_draft_content = !st.draft.text.trim().is_empty() || has_attachments;
    let is_slash_cmd = st.draft.text.trim().starts_with('/');
    let can_send = has_draft_content
        && !state.auth_busy
        && permission.is_none()
        && !state.busy
        && (is_slash_cmd || (ctx.has_agent && !state.disconnected));
    let can_queue = has_draft_content && state.busy && !state.auth_busy && !state.disconnected;
    let can_send_queue_head =
        ctx.has_agent && !state.disconnected && !state.busy && !state.auth_busy && permission.is_none();

    let startup_busy =
        state.agent_connecting || state.startup_syncing_config || state.session_operation.is_some();
    let show_hud =
        state.busy || startup_busy || state.disconnected || ctx.active_plan.is_some();

    let mut root = ui::col::<Msg>().gap(Gap::Xs);

    // 1. Live HUD / Working / Disconnected / Plan strip
    if show_hud {
        let mut left = ui::row::<Msg>().gap(Gap::Sm).align(Align::Center).wrap(true);
        if state.busy {
            let mut working_row = ui::row::<Msg>()
                .key("working-hud")
                .gap(Gap::Sm)
                .align(Align::Center)
                .child(ui::spinner().style(SpinnerStyle::Starburst))
                .child(ui::shimmer(live_task_label(ctx)).mode(ShimmerMode::Kitt))
                .child(ui::elapsed().age(ctx.hud_age_ms));
            if let Some(rate) = ctx.stream_rate {
                working_row = working_row
                    .child(ui::text(spans![ui::span(format!("· {rate} ch/s")).style(Token::Muted)]));
            }
            left = left.child(working_row);
        } else if startup_busy {
            let label = state
                .session_operation
                .clone()
                .unwrap_or_else(|| startup_stage_label(state.connection_stage, &state.phase));
            left = left.child(
                ui::row()
                    .key("startup-hud")
                    .gap(Gap::Sm)
                    .align(Align::Center)
                    .child(ui::spinner().style(SpinnerStyle::Orbit))
                    .child(ui::shimmer(label).mode(ShimmerMode::Classic))
                    .child(ui::elapsed().age(ctx.hud_age_ms)),
            );
        } else if state.disconnected {
            let mut disc = ui::row::<Msg>()
                .key("disconnected-hud")
                .gap(Gap::Sm)
                .align(Align::Center)
                .child(ui::text(spans![ui::span(state.phase.clone()).style(Token::Error)]));
            if !state.auth_busy {
                disc = disc.child(
                    ui::button("Reconnect")
                        .size(ButtonSize::Sm)
                        .variant(ButtonVariant::Quiet)
                        .on_click(Msg::Reconnect),
                );
            }
            left = left.child(disc);
        }

        if let (Some(plan), Some(ps)) = (ctx.active_plan, plan_summary) {
            let items: Vec<ChecklistItem> = plan
                .entries
                .iter()
                .enumerate()
                .map(|(i, item)| ChecklistItem {
                    id: i.to_string(),
                    text: item.content.clone().into(),
                    status: Some(match item.status {
                        agent_client_protocol::schema::v1::PlanEntryStatus::InProgress => {
                            ItemStatus::Active
                        }
                        agent_client_protocol::schema::v1::PlanEntryStatus::Completed => {
                            ItemStatus::Done
                        }
                        _ => ItemStatus::Pending,
                    }),
                    note: None,
                })
                .collect();
            left = left.child(
                ui::checklist()
                    .key("plan-hud")
                    .mode(ChecklistMode::Hud)
                    .note(format!("{}/{}", ps.done, ps.total))
                    .phases(vec![Phase {
                        id: "tasks".to_string(),
                        title: Some("Tasks".into()),
                        items,
                        collapsed: None,
                    }]),
            );
        }

        let is_working = state.busy || startup_busy;
        root = root.child(
            ui::row::<Msg>()
                .key("hud")
                .prop("chatPart", if is_working { "working" } else { "hud" })
                .role(if is_working { "omp.working" } else { "omp.hud" })
                .justify(Justify::Between)
                .align(Align::Center)
                .gap(Gap::Sm)
                .wrap(true)
                .child(left),
        );
    }

    // 2. Permission approval card (server-provided choices, plus session-scoped Always allow
    // backed by the server's allow optionId when the server only offers AllowOnce; Tab selects,
    // Ctrl+Y approves selected, Ctrl+N denies; Enter NEVER approves)
    if let Some(perm) = permission {
        let approval_call = &perm.request.tool_call;
        let choices = build_approval_choices(&perm.request, ctx.cwd);
        let selected_idx = state.approval_choice.min(choices.len().saturating_sub(1));

        let dummy_step = ToolStep {
            id: format!("approval-{}", perm.id),
            call: approval_call.clone(),
            approved: None,
            started_at: None,
            ended_at: None,
            cache: ToolStepCache::default(),
        };
        let cached = dummy_step.cached_render(ctx.cwd);
        let summary = &cached.summary;
        let body_nodes = render_cached_tool_body_nodes(&cached, state.user_prefs.diff_mode);

        let mut btn_group = ui::buttons::<Msg>()
            .variant(ButtonsVariant::Toolbar)
            .label("Permission choices");
        for (idx, choice) in choices.iter().enumerate() {
            let is_sel = idx == selected_idx;
            let click_msg = match &choice.action {
                ApprovalAction::ServerOption { option_id, .. } => Msg::AnswerPermission {
                    request_id: perm.id.clone(),
                    option_id: Some(option_id.clone()),
                    remember_rules: Vec::new(),
                },
                ApprovalAction::AllowAndRemember { option_id, rules } => Msg::AnswerPermission {
                    request_id: perm.id.clone(),
                    option_id: Some(option_id.clone()),
                    remember_rules: rules.clone(),
                },
                ApprovalAction::Cancel => Msg::AnswerPermission {
                    request_id: perm.id.clone(),
                    option_id: None,
                    remember_rules: Vec::new(),
                },
            };
            let mut btn = ui::button(choice.label.clone())
                .key(choice.key.clone())
                .on(is_sel)
                .variant(if is_sel && choice.is_allow {
                    ButtonVariant::Primary
                } else {
                    ButtonVariant::Default
                })
                .on_click(click_msg);
            if is_sel {
                btn = btn.keys(["ctrl", if choice.is_allow { "y" } else { "n" }]);
            }
            btn_group = btn_group.child(btn);
        }

        let mut tool_card = ui::tool::<Msg>(
            summary
                .name
                .clone()
                .unwrap_or_else(|| "tool".to_string()),
        )
            .key(format!("approval-{}", perm.id))
            .title(summary.title.clone())
            .status(Status::Pending)
            .note("Approval required")
            .child(ui::text(
                "Tab selects; Ctrl+Y confirms allow, Ctrl+N denies. Enter never approves.",
            ));
        if !body_nodes.is_empty() {
            let mut body_scroll = ui::scroll::<Msg>()
                .bar(ScrollBar::Always)
                .max(Bound::h(Extent::Lines(ctx.layout.approval_body_max_h as f64)));
            for child in body_nodes {
                body_scroll = body_scroll.child(child);
            }
            tool_card = tool_card.child(body_scroll);
        }
        tool_card = tool_card.child(btn_group);

        if let Some(target) = &summary.target {
            tool_card = tool_card.target(target.clone());
        }
        if let Some(tk) = summary.target_kind {
            tool_card = tool_card.target_kind(match tk {
                "command" => TargetKind::Command,
                "path" => TargetKind::Path,
                "pattern" => TargetKind::Pattern,
                "query" => TargetKind::Query,
                _ => TargetKind::Text,
            });
        }
        if let Some(intent) = &summary.intent {
            tool_card = tool_card.intent(intent.clone());
        }
        if let Some(full_cmd) = &summary.full_command {
            tool_card = tool_card.prop("command", full_cmd.clone());
        }
        if ctx.permissions.len() > 1 {
            let queued_names: Vec<String> = ctx.permissions[1..]
                .iter()
                .map(|p| {
                    p.request
                        .tool_call
                        .fields
                        .title
                        .clone()
                        .unwrap_or_else(|| p.request.tool_call.tool_call_id.0.to_string())
                })
                .collect();
            tool_card = tool_card.child(
                ui::text(spans![
                    ui::span(format!("Queued: {}", queued_names.join("; "))).style(Token::Muted)
                ])
                .wrap(Wrap::Char),
            );
        }
        root = root.child(tool_card);
    }

    // 3. Queued follow-up prompts strip
    if !st.queued_prompts.is_empty() {
        let queue_len = st.queued_prompts.len();
        let can_steer_queue =
            state.busy && !state.steering && ctx.has_agent && !state.disconnected && permission.is_none() && !state.auth_busy;
        let mut qcol = ui::col::<Msg>()
            .key("queue")
            .prop("chatPart", "queue")
            .role("omp.queue")
            .gap(Gap::Xs);
        for (idx, item) in st.queued_prompts.iter().enumerate() {
            let trimmed = compact_single_line(&item.text, 64);
            let preview = if trimmed.is_empty() {
                format!("{} image(s)", item.images.len())
            } else {
                trimmed
            };
            let mut actions = ui::row::<Msg>().gap(Gap::Xs);
            if idx == 0 {
                if can_send_queue_head {
                    if queue_len > 1 {
                        actions = actions
                            .child(
                                ui::button(format!("Send all ({queue_len})"))
                                    .size(ButtonSize::Sm)
                                    .variant(ButtonVariant::Primary)
                                    .title("Combine and send all queued prompts in one turn")
                                    .on_click(Msg::SendAllQueued),
                            )
                            .child(
                                ui::button("Send #1")
                                    .size(ButtonSize::Sm)
                                    .variant(ButtonVariant::Quiet)
                                    .title("Send only the first queued prompt")
                                    .on_click(Msg::SendQueuedHead),
                            );
                    } else {
                        actions = actions.child(
                            ui::button("Send")
                                .size(ButtonSize::Sm)
                                .variant(ButtonVariant::Primary)
                                .on_click(Msg::SendQueuedHead),
                        );
                    }
                } else if can_steer_queue {
                    if queue_len > 1 {
                        actions = actions.child(
                            ui::button(format!("Steer all ({queue_len})"))
                                .size(ButtonSize::Sm)
                                .variant(ButtonVariant::Primary)
                                .icon("send")
                                .title("Interrupt current turn and send all queued prompts together")
                                .on_click(Msg::SteerAllQueued),
                        );
                    } else {
                        actions = actions.child(
                            ui::button("Steer")
                                .size(ButtonSize::Sm)
                                .variant(ButtonVariant::Primary)
                                .icon("send")
                                .title("Interrupt current turn and send this prompt now")
                                .on_click(Msg::SteerQueued(0)),
                        );
                    }
                }
            }
            actions = actions
                .child(
                    ui::button("Edit")
                        .size(ButtonSize::Sm)
                        .variant(ButtonVariant::Quiet)
                        .on_click(Msg::EditQueued(idx)),
                )
                .child(
                    ui::button("Drop")
                        .size(ButtonSize::Sm)
                        .variant(ButtonVariant::Quiet)
                        .on_click(Msg::DropQueued(idx)),
                );
            if idx == 0 && queue_len > 1 {
                actions = actions.child(
                    ui::button("Manage")
                        .size(ButtonSize::Sm)
                        .variant(ButtonVariant::Quiet)
                        .on_click(Msg::OpenPanel(Panel::Queue)),
                );
            }
            qcol = qcol.child(
                ui::row()
                    .key(item.id.clone())
                    .role("agy.queue.item")
                    .justify(Justify::Between)
                    .align(Align::Center)
                    .gap(Gap::Sm)
                    .child(
                        ui::text(spans![
                            ui::span(format!("Queued #{}", idx + 1)).style(Token::Accent),
                            ui::span(format!(": {preview}"))
                        ])
                        .wrap(Wrap::Char),
                    )
                    .child(actions),
            );
        }
        root = root.child(qcol);
    }

    // 4. Native Tern OMP composer-shell -> omp.editor
    let mut composer = ui::col::<Msg>()
        .key("composer")
        .role("omp.editor")
        .gap(Gap::Xs);
    if state.busy {
        composer = composer.tone(Tone::Pending);
    }

    // 4a. Top hairline context meter (`omp.composer.context`)
    if let (Some(cu), Some(raw_usage)) = (&context_usage, &state.metadata.usage) {
        let mut hover = ui::kv::<()>()
            .item("Context used", format!("{} tokens", raw_usage.used))
            .item("Window", format!("{} tokens", raw_usage.size));
        if let Some(cost) = &raw_usage.cost {
            hover = hover.item("Session cost", format!("{:.4} {}", cost.amount, cost.currency));
        }
        if let Some(tier) = &state.metadata.tier {
            hover = hover.item("Subscription tier", tier.name.clone());
        }
        hover = hover.item("Action", "Click to open /usage");

        composer = composer.child(
            ui::meter::<Msg>()
                .key("context")
                .role("omp.composer.context")
                .value(cu.percent as f64 / 100.0)
                .thresholds(Thresholds {
                    warn: Some(0.75),
                    bad: Some(0.90),
                })
                .marks(vec![MeterMark {
                    at: 0.75,
                    tone: None,
                    title: Some("High context usage (75%)".to_string()),
                    icon: None,
                }])
                .label(format!("{}%", cu.percent))
                .total(cu.size_label.clone())
                .title(format!(
                    "Session context: {} / {} tokens (click for /usage)",
                    raw_usage.used, raw_usage.size
                ))
                .hovercard(hover)
                .on_click(Msg::OpenUsage),
        );
    }

    // 4b. Attachments strip (48x48 pasted image preview chips + dirs + files)
    if has_attachments {
        let mut chips = ui::row::<Msg>()
            .key("attachments")
            .prop("composerPart", "attachments")
            .role("agy.composer.chips")
            .gap(Gap::Xs)
            .wrap(true)
            .align(Align::Center);

        for (idx, img) in st.attached_images.iter().enumerate() {
            let img_index = img.index.unwrap_or(idx + 1);
            let dims = match (img.width, img.height) {
                (Some(w), Some(h)) => format!("{w}x{h}"),
                _ => format!("{} KB", (img.size / 1024).max(1)),
            };
            let base = Path::new(&img.path)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(&img.path)
                .to_string();
            let blob_key = format!("att:{}", img.path);
            let blob_id = ctx.image_blobs.get(&blob_key).cloned();

            let mut thumb = ui::col::<Msg>()
                .key("thumb")
                .role("agy.image-chip.thumb")
                .align(Align::Center);
            if let Some(bid) = &blob_id {
                let mut image_node = ui::image::<Msg>()
                    .key("image")
                    .blob(bid.clone())
                    .alt(format!("Image #{img_index}"))
                    .w(48.0)
                    .h(48.0);
                if ctx.can_annotate_images {
                    let path_for_change = img.path.clone();
                    image_node = image_node
                        .title(format!("{base} ({dims}) - click to annotate"))
                        .actions(Actions::new().click("annotate"))
                        .on_change(move |change| Msg::AnnotateImage {
                            path: path_for_change.clone(),
                            value: change.value.clone(),
                        });
                }
                thumb = thumb.child(image_node);
            } else {
                thumb = thumb.child(ui::icon("image").tone(Tone::Muted));
            }

            let mut meta = ui::col::<Msg>()
                .key("meta")
                .role("agy.image-chip.meta")
                .gap(Gap::None)
                .child(
                    ui::text(spans![
                        ui::span(format!("{INLINE_IMAGE_GLYPH} #{img_index}"))
                            .style("strong accent")
                    ])
                    .role("agy.image-chip.title"),
                )
                .child(
                    ui::text(spans![ui::span(dims.clone()).style("muted mono")])
                        .role("agy.image-chip.dims"),
                );

            let mut body = ui::row::<Msg>()
                .key("body")
                .role("agy.image-chip.body")
                .align(Align::Center)
                .gap(Gap::Sm);

            if let Some(bid) = blob_id {
                let inspect_msg = Msg::InspectTarget {
                    title: format!("#{img_index} · {base}"),
                    subtitle: Some(img.path.clone()),
                    target: InspectTarget::ImageBlob {
                        blob_id: bid,
                        mime_type: img.mime_type.clone(),
                        name: base.clone(),
                    },
                };
                if ctx.can_annotate_images {
                    meta = meta
                        .title(format!("{base} ({dims}) - click to preview"))
                        .on_click(inspect_msg);
                } else {
                    body = body
                        .title(format!("{base} ({dims}) - click to preview"))
                        .on_click(inspect_msg);
                }
            }

            body = body.child(thumb).child(meta);

            let chip = ui::row::<Msg>()
                .key(format!("img:{}", img.path))
                .role("agy.image-chip")
                .align(Align::Center)
                .child(body)
                .child(
                    ui::button("")
                        .role("agy.image-chip.remove")
                        .size(ButtonSize::Sm)
                        .variant(ButtonVariant::Quiet)
                        .icon("x")
                        .title(format!("Remove image #{img_index}"))
                        .on_click(Msg::RemoveImage(img.path.clone())),
                );
            chips = chips.child(chip);
        }

        for dir in &st.attached_dirs {
            let clean = dir.trim_end_matches('/');
            let base = Path::new(clean)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(clean);
            let is_ignored = ctx.ignored_paths.contains(dir);
            chips = chips.child(
                ui::attachment(format!("{base}/"))
                    .key(format!("dir:{dir}"))
                    .variant(AttachmentVariant::Chip)
                    .ext("DIR")
                    .mime("inode/directory")
                    .path(dir.clone())
                    .meta(if is_ignored {
                        format!("{dir} · gitignored")
                    } else {
                        format!("{dir} · directory")
                    })
                    .actions(vec![IconAction {
                        act: "preview".to_string(),
                        icon: Some("expand".into()),
                        title: Some("Inspect directory".to_string()),
                    }])
                    .removable(true)
                    .on_action("preview", Msg::InspectDir(dir.clone()))
                    .on_action("remove", Msg::RemoveDir(dir.clone())),
            );
        }

        for file in &st.attached_files {
            let base = Path::new(file)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(file);
            let is_ignored = ctx.ignored_paths.contains(file);
            chips = chips.child(
                ui::attachment(base)
                    .key(file.clone())
                    .variant(AttachmentVariant::Chip)
                    .path(file.clone())
                    .meta(if is_ignored {
                        format!("{file} · gitignored")
                    } else {
                        file.clone()
                    })
                    .actions(vec![IconAction {
                        act: "preview".to_string(),
                        icon: Some("expand".into()),
                        title: Some("Inspect file".to_string()),
                    }])
                    .removable(true)
                    .on_action("preview", Msg::InspectFile(file.clone()))
                    .on_action("remove", Msg::RemoveFile(file.clone())),
            );
        }

        composer = composer.child(chips);
    }

    // 4c. Native Markdown editor (`draft`)
    let decor: Vec<Decor> = extract_inline_reference_decor(
        &st.draft.text,
        &st.attached_files,
        &st.attached_dirs,
        &st.attached_images,
    )
    .into_iter()
    .map(|r| Decor {
        from: r.from,
        to: r.to,
        s: r.style.to_string(),
        fx: None,
    })
    .collect();

    let placeholder = if state.disconnected {
        "Use /account to sign in, or draft a message"
    } else if state.busy {
        "Draft follow-up (Enter queues · Alt+Enter steers)"
    } else {
        "Message Antigravity, / for commands, @ for files & dirs"
    };

    let mut editor = ui::editor::<Msg>()
        .key("draft")
        .prop("markdown", true)
        .aria("Message to Antigravity")
        .text(st.draft.text.clone())
        .cursor(st.draft.cursor)
        .placeholder(placeholder)
        .readonly(state.auth_busy)
        .max_lines(ctx.layout.composer_max_lines)
        .variant(InputVariant::Well)
        .on_focus(Msg::FocusDraft)
        .on_edit(|ed| Msg::EditDraft(ed.clone()))
        .on_undo(Msg::UndoDraft)
        .on_send(|_| Msg::SendDraft)
        .on_action("send", Msg::SendDraft)
        .on_action("stop", Msg::StopTurn);
    if state.busy {
        editor = editor.role("agy.draft.busy");
    }
    if can_send {
        editor = editor.sendable(true);
    }
    if !ctx.suggestions.is_empty() || !ctx.at_matches.is_empty() {
        editor = editor.mode("insert");
    }
    if !decor.is_empty() {
        editor = editor.decor(decor);
    }
    composer = composer.child(editor);

    // 4d. Bottom composer action bar (`omp.composer.bar` + right-aligned `agy.composer.end`)
    let mut left_controls = ui::row::<Msg>().key("left").gap(Gap::Xs).align(Align::Center);
    if let Some(model_opt) = current_model {
        let mut btn = ui::button(config_label(model_opt))
            .prop("composerPart", "model")
            .size(ButtonSize::Sm)
            .variant(ButtonVariant::Quiet)
            .icon("model")
            .title("Change model (/model)")
            .on_click(Msg::OpenPanel(Panel::Config {
                id: model_opt.id.0.to_string(),
            }));
        if !ctx.has_agent || state.disconnected || permission.is_some() {
            btn = btn.disabled("Wait until connected");
        }
        left_controls = left_controls.child(btn);
    }
    if let Some(thinking_opt) = current_thinking {
        let current_val = match &thinking_opt.kind {
            SessionConfigKind::Select(sel) => sel.current_value.0.as_ref(),
            _ => "minimal",
        };
        let mut btn = ui::button(config_label(thinking_opt))
            .size(ButtonSize::Sm)
            .variant(ButtonVariant::Quiet)
            .title("Change thinking effort (/effort)")
            .on_click(Msg::OpenPanel(Panel::Config {
                id: thinking_opt.id.0.to_string(),
            }));
        if !ctx.has_agent || state.disconnected || permission.is_some() {
            btn = btn.disabled("Wait until connected");
        }
        left_controls = left_controls.child(
            ui::row()
                .prop("composerPart", "effort")
                .gap(Gap::Xs)
                .align(Align::Center)
                .child(ui::effort(thinking_to_effort(current_val)))
                .child(btn),
        );
    }
    if let Some(mode_opt) = current_mode {
        let mut btn = ui::button(config_label(mode_opt))
            .size(ButtonSize::Sm)
            .variant(ButtonVariant::Quiet)
            .icon("shield")
            .title("Session mode (/mode)")
            .on_click(Msg::OpenPanel(Panel::Config {
                id: mode_opt.id.0.to_string(),
            }));
        if !ctx.has_agent || permission.is_some() {
            btn = btn.disabled("Wait until connected");
        }
        left_controls = left_controls.child(btn);
    }

    let mut end_controls = ui::row::<Msg>()
        .key("end")
        .role("agy.composer.end")
        .gap(Gap::Xs)
        .align(Align::Center);

    if let Some(budget) = ctx.draft_budget
        && budget.total_estimated_tokens > 0
    {
        let token_style = match budget.level {
            DraftBudgetLevel::Tight => Token::Error,
            DraftBudgetLevel::Warn => Token::Warning,
            DraftBudgetLevel::Ok => Token::Muted,
        };
        let pct_suffix = budget
            .percent_of_remaining
            .map(|p| format!(" ({p}% left)"))
            .unwrap_or_default();
        let label = format!(
            "Est. ~{} tok{pct_suffix}",
            format_compact_tokens(budget.total_estimated_tokens)
        );
        end_controls = end_controls.child(
            ui::text(spans![ui::span(label).style(token_style)]).key("budget"),
        );
    }

    let usage_title = state
        .metadata
        .usage
        .as_ref()
        .and_then(|u| u.cost.as_ref())
        .filter(|c| c.amount > 0.0)
        .map(|c| format!("Quota & usage · {:.4} {} (/usage)", c.amount, c.currency))
        .unwrap_or_else(|| "Check quota & usage (/usage)".to_string());
    let mut usage_btn = ui::button("")
        .key("usage")
        .size(ButtonSize::Sm)
        .variant(ButtonVariant::Quiet)
        .icon("context")
        .title(usage_title)
        .on_click(Msg::OpenUsage);
    if permission.is_some() || state.auth_busy {
        usage_btn = usage_btn.disabled("Finish current prompt");
    }
    end_controls = end_controls.child(
        ui::row()
            .key("usage-group")
            .prop("composerPart", "usage")
            .gap(Gap::Xs)
            .align(Align::Center)
            .child(usage_btn),
    );

    let mut settings_btn = ui::button("")
        .key("settings")
        .size(ButtonSize::Sm)
        .variant(ButtonVariant::Quiet)
        .icon("settings")
        .title("Settings & Preferences (/settings)")
        .on_click(Msg::OpenPanel(Panel::Settings));
    let mut account_btn = ui::button("")
        .key("account")
        .size(ButtonSize::Sm)
        .variant(ButtonVariant::Quiet)
        .icon("user")
        .title(
            state
                .metadata
                .tier
                .as_ref()
                .map(|t| format!("Account · {} (/account)", t.name))
                .unwrap_or_else(|| "Account (/account)".to_string()),
        )
        .on_click(Msg::OpenPanel(Panel::Account));
    if permission.is_some() || state.auth_busy {
        settings_btn = settings_btn.disabled("Finish current prompt");
        account_btn = account_btn.disabled("Finish current prompt");
    }
    end_controls = end_controls.child(
        ui::row()
            .key("bar-actions")
            .prop("composerPart", "extras")
            .gap(Gap::Xs)
            .align(Align::Center)
            .child(settings_btn)
            .child(account_btn),
    );

    if !state.busy && permission.is_none() {
        let mut send_btn = ui::button("↵")
            .key("send")
            .role("agy.composer.send")
            .size(ButtonSize::Sm)
            .variant(if can_send {
                ButtonVariant::Primary
            } else {
                ButtonVariant::Default
            })
            .title("Send (Enter)")
            .on_click(Msg::SendDraft);
        if !can_send {
            send_btn = send_btn.disabled("Type a message");
        }
        end_controls = end_controls.child(send_btn);
    } else if state.busy {
        if has_draft_content {
            let mut steer_btn = ui::button("Steer")
                .key("steer")
                .size(ButtonSize::Sm)
                .variant(ButtonVariant::Primary)
                .icon("send")
                .keys(["alt", "enter"])
                .title("Interrupt current turn and send immediately (Alt+Enter)")
                .on_click(Msg::SteerDraft);
            if !can_queue {
                steer_btn = steer_btn.disabled("Wait until ready");
            }
            let mut q_btn = ui::button("Queue")
                .key("queue-add")
                .size(ButtonSize::Sm)
                .variant(ButtonVariant::Default)
                .icon("plus")
                .title("Add to follow-up queue (Enter)")
                .on_click(Msg::SendDraft);
            if !can_queue {
                q_btn = q_btn.disabled("Wait until ready");
            }
            end_controls = end_controls.child(steer_btn).child(q_btn);
        }
        let mut stop_btn = ui::button(if state.steering {
            "Steering..."
        } else if state.cancelling {
            "Stopping..."
        } else {
            "Stop"
        })
        .size(ButtonSize::Sm)
        .variant(ButtonVariant::Danger)
        .icon("stop")
        .keys(["esc"])
        .on_click(Msg::StopTurn);
        if state.cancelling && !state.steering {
            stop_btn = stop_btn.disabled("Cancellation requested");
        }
        end_controls = end_controls.child(stop_btn);
    }

    let composer_bar = ui::row::<Msg>()
        .key("composer-bar")
        .prop("composerPart", "bar")
        .role("omp.composer.bar")
        .align(Align::Center)
        .gap(Gap::Sm)
        .child(left_controls)
        .child(end_controls);

    composer = composer.child(composer_bar);

    // Outer composer-shell (NO role prop: keeps Spine divider & alignment native!)
    let mut shell = ui::col::<Msg>()
        .key("composer-shell")
        .prop("composerPart", "composer")
        .child(composer);
    if state.busy {
        shell = shell.tone(Tone::Pending);
    }
    root = root.child(shell);

    if permission.is_some() && ctx.layout.show_key_legend {
        root = root.child(
            ui::text(spans![
                ui::span("Tab/Shift+Tab").style(Token::Key),
                ui::span(" choice  ").style(Token::Muted),
                ui::span("Ctrl+Y").style(Token::Key),
                ui::span(" allow  ").style(Token::Muted),
                ui::span("Ctrl+N").style(Token::Key),
                ui::span(" deny").style(Token::Muted),
            ])
            .key("keys")
            .role("agy.dock.keys")
            .wrap(Wrap::Word),
        );
    }

    root.into()
}

pub fn render_autocomplete_overlay(ctx: &RenderCtx<'_>) -> Option<Node<Msg>> {
    if ctx.state.panel.is_some() || (ctx.suggestions.is_empty() && ctx.at_matches.is_empty()) {
        return None;
    }
    let max_lines = ctx.layout.autocomplete_max_lines;
    let mut ov = ui::overlay::<Msg>()
        .key("autocomplete")
        .anchor(Anchor::Caret(DOCK_DRAFT_ID.to_string()))
        .size(OverlaySize::Md);

    if !ctx.suggestions.is_empty() {
        let sel = ctx
            .state
            .command_selection
            .min(ctx.suggestions.len().saturating_sub(1));
        let mut list = ui::list::<Msg>()
            .key("commands")
            .selected(format!("layer.autocomplete.commands.row-{sel}"))
            .max_lines(max_lines);
        for (idx, cmd) in ctx.suggestions.iter().enumerate() {
            let value = if cmd.hint.is_some() {
                "Arguments"
            } else if cmd.local.is_some() {
                "Panel"
            } else {
                "agy"
            };
            list = list.child(
                ui::item(format!("/{}", cmd.name))
                    .key(format!("row-{idx}"))
                    .detail(cmd.description.clone())
                    .value(value)
                    .title(format!("/{}: {}", cmd.name, cmd.description))
                    .on_click(Msg::ChooseCommand(cmd.clone())),
            );
        }
        ov = ov.child(list);
    }

    if !ctx.at_matches.is_empty() {
        let sel = ctx
            .state
            .file_selection
            .min(ctx.at_matches.len().saturating_sub(1));
        let mut list = ui::list::<Msg>()
            .key("files")
            .selected(format!("layer.autocomplete.files.row-{sel}"))
            .max_lines(max_lines);
        for (idx, entry) in ctx.at_matches.iter().enumerate() {
            let is_dir = entry.kind == WorkspaceEntryKind::Dir;
            let clean = entry.path.trim_end_matches('/');
            let base = Path::new(clean)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(clean);
            let is_img = !is_dir && image_mime_type(&entry.path).is_some();
            let icon = if is_dir {
                "folder"
            } else if is_img {
                "file-image"
            } else {
                "file"
            };
            let label = if is_dir {
                format!("{base}/")
            } else {
                base.to_string()
            };
            let detail = if entry.ignored {
                format!("{} [gitignored]", entry.path)
            } else {
                entry.path.clone()
            };
            let value = if is_dir {
                if entry.ignored {
                    "Tab open · Enter attach · gitignored"
                } else {
                    "Tab open · Enter attach"
                }
            } else if is_img {
                if entry.ignored {
                    "Image · gitignored"
                } else {
                    "Image"
                }
            } else if entry.ignored {
                "gitignored"
            } else {
                "Attach"
            };
            list = list.child(
                ui::item(label)
                    .key(format!("row-{idx}"))
                    .icon(icon)
                    .detail(detail)
                    .value(value)
                    .on_click(Msg::AttachEntry(entry.clone())),
            );
        }
        ov = ov.child(list);
    }

    Some(ov.into())
}
