use std::collections::HashMap;

use agent_client_protocol::schema::v1::{
    AvailableCommand, AvailableCommandInput, SessionConfigKind, SessionConfigOption,
    SessionConfigOptionCategory, SessionConfigSelectOption, SessionConfigSelectOptions,
};

pub const DEFAULT_MODE_ID: &str = "auto";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalCommand {
    Help,
    Keys,
    Model,
    Effort,
    Mode,
    Settings,
    Usage,
    Permissions,
    Sessions,
    Queue,
    New,
    Rename,
    Account,
    SwitchAccount,
    Login,
    PasteImage,
    Find,
    Export,
    Expand,
    Collapse,
    Exit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandCategory {
    Frontend,
    Workflow,
    Skill,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    pub name: String,
    pub description: String,
    pub local: Option<LocalCommand>,
    pub hint: Option<String>,
}

const CORE_WORKFLOWS: &[&str] = &[
    "goal", "compact", "schedule", "browser", "plan", "grill-me", "teamwork", "learn", "boost",
    "review", "init",
];

fn local_commands() -> Vec<Command> {
    vec![
        Command {
            name: "model".into(),
            description: "Choose a model offered by this agy session".into(),
            local: Some(LocalCommand::Model),
            hint: Some("model".into()),
        },
        Command {
            name: "effort".into(),
            description: "Choose reasoning effort level for this session".into(),
            local: Some(LocalCommand::Effort),
            hint: Some("low|medium|high|xhigh|max".into()),
        },
        Command {
            name: "mode".into(),
            description: "Switch execution mode (auto, default, accept-edits, plan)".into(),
            local: Some(LocalCommand::Mode),
            hint: Some("mode".into()),
        },
        Command {
            name: "usage".into(),
            description: "View session context usage and official account quota".into(),
            local: Some(LocalCommand::Usage),
            hint: None,
        },
        Command {
            name: "account".into(),
            description: "Sign in, switch accounts through official login, or check quota".into(),
            local: Some(LocalCommand::Account),
            hint: None,
        },
        Command {
            name: "switch-account".into(),
            description: "Confirm logout and switch account via official login".into(),
            local: Some(LocalCommand::SwitchAccount),
            hint: None,
        },
        Command {
            name: "login".into(),
            description: "Open official sign-in options, including while disconnected".into(),
            local: Some(LocalCommand::Login),
            hint: None,
        },
        Command {
            name: "paste-image".into(),
            description: "Attach a screenshot or image directly from system clipboard".into(),
            local: Some(LocalCommand::PasteImage),
            hint: None,
        },
        Command {
            name: "find".into(),
            description: "Search messages, tools, thoughts, and diffs in this conversation".into(),
            local: Some(LocalCommand::Find),
            hint: Some("query".into()),
        },
        Command {
            name: "queue".into(),
            description: "Inspect, reorder, edit, or drop queued follow-up prompts".into(),
            local: Some(LocalCommand::Queue),
            hint: None,
        },
        Command {
            name: "export".into(),
            description: "Save current conversation transcript to Markdown or JSON in workspace"
                .into(),
            local: Some(LocalCommand::Export),
            hint: Some("file.md|json".into()),
        },
        Command {
            name: "expand".into(),
            description: "Expand all thought and tool cards in the conversation".into(),
            local: Some(LocalCommand::Expand),
            hint: None,
        },
        Command {
            name: "collapse".into(),
            description: "Collapse all thought and tool cards in the conversation".into(),
            local: Some(LocalCommand::Collapse),
            hint: None,
        },
        Command {
            name: "settings".into(),
            description: "Change model, reasoning and other session options".into(),
            local: Some(LocalCommand::Settings),
            hint: None,
        },
        Command {
            name: "permissions".into(),
            description: "Inspect mode, approval policy and sandbox visibility".into(),
            local: Some(LocalCommand::Permissions),
            hint: None,
        },
        Command {
            name: "sessions".into(),
            description: "Browse and resume conversations in this workspace".into(),
            local: Some(LocalCommand::Sessions),
            hint: None,
        },
        Command {
            name: "new".into(),
            description: "Start a separate conversation through official ACP".into(),
            local: Some(LocalCommand::New),
            hint: None,
        },
        Command {
            name: "rename".into(),
            description: "Set a local name for this conversation".into(),
            local: Some(LocalCommand::Rename),
            hint: Some("name".into()),
        },
        Command {
            name: "keys".into(),
            description: "Browse keyboard shortcuts and composer controls".into(),
            local: Some(LocalCommand::Keys),
            hint: None,
        },
        Command {
            name: "help".into(),
            description: "Browse all commands available in this session".into(),
            local: Some(LocalCommand::Help),
            hint: None,
        },
        Command {
            name: "exit".into(),
            description: "Close this frontend and its agy session".into(),
            local: Some(LocalCommand::Exit),
            hint: None,
        },
    ]
}

fn resolve_alias(name: &str) -> &str {
    match name {
        "quota" | "context" | "ctx" | "status" => "usage",
        "config" | "preferences" | "prefs" => "settings",
        "quit" => "exit",
        "commands" | "palette" => "help",
        "shortcuts" | "hotkeys" => "keys",
        "resume" | "conversation" | "switch" => "sessions",
        "reauth" => "switch-account",
        "search" => "find",
        "queued" => "queue",
        "models" => "model",
        "thinking" => "effort",
        "clear" => "new",
        "clip" => "paste-image",
        other => other,
    }
}

pub fn command_category(command: &Command) -> CommandCategory {
    if command.local.is_some() {
        return CommandCategory::Frontend;
    }
    let lower = command.name.to_ascii_lowercase();
    if CORE_WORKFLOWS.contains(&lower.as_str()) {
        CommandCategory::Workflow
    } else {
        CommandCategory::Skill
    }
}

pub fn command_catalog(advertised: &[AvailableCommand]) -> Vec<Command> {
    let mut out = local_commands();
    let mut seen: HashMap<String, ()> = out.iter().map(|c| (c.name.clone(), ())).collect();
    for cmd in advertised {
        let name = cmd.name.trim_start_matches('/').to_string();
        if seen.contains_key(&name) || name.is_empty() {
            continue;
        }
        let hint = cmd.input.as_ref().map(|input| match input {
            AvailableCommandInput::Unstructured(u) => u.hint.clone(),
            _ => String::new(),
        });
        seen.insert(name.clone(), ());
        out.push(Command {
            name,
            description: cmd.description.clone(),
            local: None,
            hint: hint.filter(|h| !h.is_empty()),
        });
    }
    out
}

pub fn command_query(text: &str) -> Option<&str> {
    let rest = text.strip_prefix('/')?;
    if rest.chars().any(char::is_whitespace) {
        None
    } else {
        Some(rest)
    }
}

pub fn complete_command_text(name: &str) -> String {
    let trimmed = name.trim().trim_start_matches('/');
    format!("/{trimmed} ")
}

pub fn filter_commands(commands: &[Command], query: &str) -> Vec<Command> {
    let needle = query.trim_start_matches('/').to_ascii_lowercase();
    if needle.is_empty() {
        return commands.to_vec();
    }
    let mut scored: Vec<(u8, usize, &Command)> = Vec::new();
    for (idx, cmd) in commands.iter().enumerate() {
        let name = cmd.name.to_ascii_lowercase();
        let desc = cmd.description.to_ascii_lowercase();
        let rank = if name == needle {
            0
        } else if name.starts_with(&needle) {
            1
        } else if name.contains(&needle) {
            2
        } else if desc.contains(&needle) {
            3
        } else {
            continue;
        };
        scored.push((rank, idx, cmd));
    }
    scored.sort_by_key(|(rank, idx, _)| (*rank, *idx));
    scored.into_iter().map(|(_, _, c)| c.clone()).collect()
}

pub fn resolve_command(text: &str, commands: &[Command]) -> Option<(Command, String)> {
    let trimmed = text.trim();
    let rest = trimmed.strip_prefix('/')?;
    let split_idx = rest
        .find(|c: char| c.is_whitespace())
        .unwrap_or(rest.len());
    let raw_cmd = &rest[..split_idx];
    let resolved_name = resolve_alias(raw_cmd);
    let rewritten = format!("/{resolved_name}{}", &rest[split_idx..]);

    let mut matched: Option<&Command> = None;
    for cmd in commands {
        let prefix = format!("/{}", cmd.name);
        let matches = rewritten == prefix
            || rewritten.starts_with(&format!("{prefix} "))
            || rewritten.starts_with(&format!("{prefix}\n"));
        if matches && matched.is_none_or(|prev| cmd.name.len() > prev.name.len()) {
            matched = Some(cmd);
        }
    }
    matched.map(|cmd| {
        let args = rewritten[cmd.name.len() + 1..].trim().to_string();
        (cmd.clone(), args)
    })
}

pub fn config_values(option: &SessionConfigOption) -> Vec<SessionConfigSelectOption> {
    match &option.kind {
        SessionConfigKind::Select(sel) => match &sel.options {
            SessionConfigSelectOptions::Ungrouped(items) => items.clone(),
            SessionConfigSelectOptions::Grouped(groups) => groups
                .iter()
                .flat_map(|g| g.options.iter().cloned())
                .collect(),
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

pub fn config_label(option: &SessionConfigOption) -> String {
    match &option.kind {
        SessionConfigKind::Boolean(b) => {
            if b.current_value {
                "On".to_string()
            } else {
                "Off".to_string()
            }
        }
        SessionConfigKind::Select(sel) => {
            let cur = sel.current_value.0.as_ref();
            config_values(option)
                .into_iter()
                .find(|v| v.value.0.as_ref() == cur)
                .map(|v| v.name)
                .unwrap_or_else(|| cur.to_string())
        }
        _ => String::new(),
    }
}

pub fn find_model_option(options: &[SessionConfigOption]) -> Option<&SessionConfigOption> {
    options
        .iter()
        .find(|o| o.category == Some(SessionConfigOptionCategory::Model))
        .or_else(|| options.iter().find(|o| o.id.0.as_ref() == "model"))
}

pub fn find_thinking_option(options: &[SessionConfigOption]) -> Option<&SessionConfigOption> {
    options
        .iter()
        .find(|o| o.category == Some(SessionConfigOptionCategory::ThoughtLevel))
        .or_else(|| {
            options.iter().find(|o| {
                matches!(
                    o.id.0.as_ref(),
                    "thinking" | "thought_level" | "reasoning" | "effort"
                )
            })
        })
}

pub fn find_mode_option(options: &[SessionConfigOption]) -> Option<&SessionConfigOption> {
    options
        .iter()
        .find(|o| o.category == Some(SessionConfigOptionCategory::Mode))
        .or_else(|| options.iter().find(|o| o.id.0.as_ref() == "mode"))
}

pub fn resolve_config_choice(option: &SessionConfigOption, query: &str) -> Option<String> {
    let needle = query.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return None;
    }
    let values = config_values(option);
    if let Some(exact) = values.iter().find(|v| {
        v.value.0.as_ref().eq_ignore_ascii_case(&needle) || v.name.eq_ignore_ascii_case(&needle)
    }) {
        return Some(exact.value.0.to_string());
    }
    values
        .iter()
        .find(|v| {
            v.value.0.to_ascii_lowercase().contains(&needle)
                || v.name.to_ascii_lowercase().contains(&needle)
        })
        .map(|v| v.value.0.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_aliases_and_filters_commands() {
        let catalog = command_catalog(&[]);
        let (cmd, args) = resolve_command("/quota", &catalog).expect("alias");
        assert_eq!(cmd.local, Some(LocalCommand::Usage));
        assert_eq!(args, "");

        let (cmd2, args2) = resolve_command("/thinking high", &catalog).expect("alias");
        assert_eq!(cmd2.local, Some(LocalCommand::Effort));
        assert_eq!(args2, "high");

        assert_eq!(command_query("/mo"), Some("mo"));
        assert_eq!(command_query("/mo foo"), None);

        let completed = complete_command_text("my-skill");
        assert_eq!(completed, "/my-skill ");
        assert_eq!(command_query(&completed), None);
        assert_eq!(complete_command_text("/my-skill"), "/my-skill ");
    }
}
