use std::path::Path;

use agent_client_protocol::schema::v1::{
    PermissionOption, PermissionOptionKind, RequestPermissionRequest, ToolCallUpdate,
};

use crate::ui_format::{compact_single_line, summarize_tool_call};

const MULTI_SUBCMD_BINS: &[&str] = &[
    "agy",
    "agyx",
    "brew",
    "bun",
    "cargo",
    "docker",
    "gh",
    "git",
    "go",
    "jj",
    "kubectl",
    "launchctl",
    "npm",
    "pip",
    "pip3",
    "pnpm",
    "rustup",
    "systemctl",
    "tern",
    "tmux",
    "uv",
    "yarn",
];

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SessionAllowRule {
    /// Approve all future permission prompts in this session using the server-provided allow optionId.
    AllSession,
    /// Approve shell commands whose top-level segments all match allowed command prefixes.
    CommandPrefix(String),
    /// Approve tool calls matching a normalized tool name (e.g. "edit", "write", "web").
    Tool(String),
}

impl SessionAllowRule {
    pub fn display_label(&self) -> String {
        match self {
            Self::AllSession => "All tools (this session)".to_string(),
            Self::CommandPrefix(prefix) => prefix.clone(),
            Self::Tool(name) => format!("tool:{name}"),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionAllowRules {
    rules: Vec<SessionAllowRule>,
}

impl SessionAllowRules {
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    pub fn len(&self) -> usize {
        self.rules.len()
    }

    pub fn has_all_session(&self) -> bool {
        self.rules.contains(&SessionAllowRule::AllSession)
    }

    pub fn add(&mut self, rule: SessionAllowRule) {
        if rule == SessionAllowRule::AllSession {
            if !self.has_all_session() {
                self.rules.insert(0, SessionAllowRule::AllSession);
            }
            return;
        }
        if !self.rules.contains(&rule) {
            self.rules.push(rule);
        }
    }

    pub fn add_all(&mut self, rules: impl IntoIterator<Item = SessionAllowRule>) {
        for rule in rules {
            self.add(rule);
        }
    }

    pub fn clear(&mut self) {
        self.rules.clear();
    }

    pub fn matches(&self, call: &ToolCallUpdate, cwd: &Path) -> bool {
        if self.rules.is_empty() {
            return false;
        }
        if self.has_all_session() {
            return true;
        }
        let summary = summarize_tool_call(call, cwd);
        if let Some(cmd) = summary.full_command.as_deref() {
            if self
                .rules
                .iter()
                .any(|r| matches!(r, SessionAllowRule::Tool(t) if t == "bash"))
            {
                return true;
            }
            let Some(segments) = extract_command_prefixes(cmd) else {
                return false;
            };
            if segments.is_empty() {
                return false;
            }
            return segments.iter().all(|seg| {
                self.rules.iter().any(|rule| match rule {
                    SessionAllowRule::CommandPrefix(allowed) => command_prefix_matches(allowed, seg),
                    _ => false,
                })
            });
        }
        let Some(tool_key) = derive_tool_key(call, cwd) else {
            return false;
        };
        self.rules
            .iter()
            .any(|rule| matches!(rule, SessionAllowRule::Tool(name) if name == &tool_key))
    }

    pub fn summary_label(&self) -> String {
        if self.rules.is_empty() {
            return "None".to_string();
        }
        if self.has_all_session() {
            return "All tools (this session)".to_string();
        }
        let labels: Vec<String> = self
            .rules
            .iter()
            .take(4)
            .map(SessionAllowRule::display_label)
            .collect();
        if self.rules.len() > 4 {
            format!("{} (+{} more)", labels.join(", "), self.rules.len() - 4)
        } else {
            labels.join(", ")
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalAction {
    /// Respond directly with a server-provided optionId.
    ServerOption {
        option_id: String,
        kind: PermissionOptionKind,
    },
    /// Respond with a server-provided allow optionId and remember these rules for the active session.
    AllowAndRemember {
        option_id: String,
        rules: Vec<SessionAllowRule>,
    },
    /// Cancel the permission request when the server provides no reject option.
    Cancel,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalChoice {
    pub key: String,
    pub label: String,
    pub is_allow: bool,
    pub action: ApprovalAction,
}

pub fn is_allow_permission_kind(kind: PermissionOptionKind) -> bool {
    matches!(
        kind,
        PermissionOptionKind::AllowAlways | PermissionOptionKind::AllowOnce
    )
}

pub fn is_reject_permission_kind(kind: PermissionOptionKind) -> bool {
    matches!(
        kind,
        PermissionOptionKind::RejectOnce | PermissionOptionKind::RejectAlways
    )
}

pub fn find_server_allow_option_id(options: &[PermissionOption]) -> Option<String> {
    options
        .iter()
        .find(|o| o.kind == PermissionOptionKind::AllowAlways)
        .or_else(|| {
            options
                .iter()
                .find(|o| o.kind == PermissionOptionKind::AllowOnce)
        })
        .map(|o| o.option_id.0.to_string())
}

pub fn find_server_reject_option_id(options: &[PermissionOption]) -> Option<String> {
    options
        .iter()
        .find(|o| o.kind == PermissionOptionKind::RejectOnce)
        .or_else(|| {
            options
                .iter()
                .find(|o| o.kind == PermissionOptionKind::RejectAlways)
        })
        .map(|o| o.option_id.0.to_string())
}

/// Build the user-facing permission choices for a request.
///
/// When the ACP server already offers `AllowAlways`, render server options directly.
/// When the server only offers `AllowOnce` + reject (as `agy acp` 1.5.x does), synthesize
/// session-scoped "Always allow" choices backed by the server's real `allow` optionId.
pub fn build_approval_choices(request: &RequestPermissionRequest, cwd: &Path) -> Vec<ApprovalChoice> {
    let offered = &request.options;
    let server_has_always = offered
        .iter()
        .any(|o| o.kind == PermissionOptionKind::AllowAlways);
    let has_deny = offered.iter().any(|o| is_reject_permission_kind(o.kind));

    let mut choices = Vec::new();
    if server_has_always {
        for opt in offered {
            choices.push(ApprovalChoice {
                key: opt.option_id.0.to_string(),
                label: opt.name.clone(),
                is_allow: is_allow_permission_kind(opt.kind),
                action: ApprovalAction::ServerOption {
                    option_id: opt.option_id.0.to_string(),
                    kind: opt.kind,
                },
            });
        }
    } else {
        if let Some(allow_id) = find_server_allow_option_id(offered) {
            choices.push(ApprovalChoice {
                key: "always-session".to_string(),
                label: "Always allow (session)".to_string(),
                is_allow: true,
                action: ApprovalAction::AllowAndRemember {
                    option_id: allow_id.clone(),
                    rules: vec![SessionAllowRule::AllSession],
                },
            });
            if let Some((scope_label, rules)) = derive_scoped_allow_rules(&request.tool_call, cwd) {
                choices.push(ApprovalChoice {
                    key: "always-scope".to_string(),
                    label: format!("Always allow {scope_label}"),
                    is_allow: true,
                    action: ApprovalAction::AllowAndRemember {
                        option_id: allow_id,
                        rules,
                    },
                });
            }
        }
        for opt in offered {
            let label = if opt.kind == PermissionOptionKind::AllowOnce
                && opt.name.trim().eq_ignore_ascii_case("allow")
            {
                "Allow once".to_string()
            } else {
                opt.name.clone()
            };
            choices.push(ApprovalChoice {
                key: opt.option_id.0.to_string(),
                label,
                is_allow: is_allow_permission_kind(opt.kind),
                action: ApprovalAction::ServerOption {
                    option_id: opt.option_id.0.to_string(),
                    kind: opt.kind,
                },
            });
        }
    }

    if !has_deny {
        choices.push(ApprovalChoice {
            key: "cancel-request".to_string(),
            label: "Cancel request".to_string(),
            is_allow: false,
            action: ApprovalAction::Cancel,
        });
    }

    choices
}

/// Default choice index: prefers server `AllowAlways`, else frontend `AllowAndRemember`,
/// else first allow choice, else 0.
pub fn default_approval_choice_index(choices: &[ApprovalChoice]) -> usize {
    choices
        .iter()
        .position(|c| {
            matches!(
                c.action,
                ApprovalAction::ServerOption {
                    kind: PermissionOptionKind::AllowAlways,
                    ..
                }
            )
        })
        .or_else(|| {
            choices
                .iter()
                .position(|c| matches!(c.action, ApprovalAction::AllowAndRemember { .. }))
        })
        .or_else(|| choices.iter().position(|c| c.is_allow))
        .unwrap_or(0)
}

fn command_prefix_matches(allowed: &str, candidate: &str) -> bool {
    if candidate == allowed {
        return true;
    }
    candidate
        .strip_prefix(allowed)
        .is_some_and(|rest| rest.starts_with(' '))
}

fn derive_tool_key(call: &ToolCallUpdate, cwd: &Path) -> Option<String> {
    let summary = summarize_tool_call(call, cwd);
    summary
        .name
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
}

pub fn derive_scoped_allow_rules(
    call: &ToolCallUpdate,
    cwd: &Path,
) -> Option<(String, Vec<SessionAllowRule>)> {
    let summary = summarize_tool_call(call, cwd);
    if let Some(cmd) = summary.full_command.as_deref() {
        let prefixes = extract_command_prefixes(cmd)?;
        if prefixes.is_empty() {
            return None;
        }
        let mut unique: Vec<String> = Vec::new();
        for p in prefixes {
            if !unique.iter().any(|existing| command_prefix_matches(existing, &p)) {
                unique.push(p);
            }
        }
        if unique.len() <= 2 {
            let label = compact_single_line(&unique.join(", "), 28);
            let rules = unique
                .into_iter()
                .map(SessionAllowRule::CommandPrefix)
                .collect();
            return Some((label, rules));
        }
        let roots: Vec<&str> = unique
            .iter()
            .filter_map(|p| p.split_whitespace().next())
            .collect();
        if let Some(&first_root) = roots.first()
            && roots.iter().all(|&r| r == first_root)
        {
            return Some((
                compact_single_line(first_root, 24),
                vec![SessionAllowRule::CommandPrefix(first_root.to_string())],
            ));
        }
        return None;
    }

    let tool_key = derive_tool_key(call, cwd)?;
    Some((
        compact_single_line(&tool_key, 24),
        vec![SessionAllowRule::Tool(tool_key)],
    ))
}

/// Split a shell command into top-level command segments and extract a safe prefix per segment.
/// Returns `None` if the command uses subshell/command substitution (`` ` ``, `$(`, `<(`, `>(`).
pub fn extract_command_prefixes(command: &str) -> Option<Vec<String>> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return None;
    }

    let mut segments: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut chars = trimmed.chars().peekable();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;

    while let Some(ch) = chars.next() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            }
            current.push(ch);
            continue;
        }
        if ch == '\\' {
            escaped = true;
            current.push(ch);
            continue;
        }
        if ch == '`' {
            return None;
        }
        if ch == '$' && chars.peek() == Some(&'(') {
            return None;
        }
        if in_double {
            if ch == '"' {
                in_double = false;
            }
            current.push(ch);
            continue;
        }
        match ch {
            '\'' => {
                in_single = true;
                current.push(ch);
            }
            '"' => {
                in_double = true;
                current.push(ch);
            }
            '<' | '>' if chars.peek() == Some(&'(') => {
                return None;
            }
            ';' | '\n' => {
                if !current.trim().is_empty() {
                    segments.push(std::mem::take(&mut current));
                }
            }
            '|' => {
                if chars.peek() == Some(&'|') {
                    chars.next();
                }
                if !current.trim().is_empty() {
                    segments.push(std::mem::take(&mut current));
                }
            }
            '&' => {
                if chars.peek() == Some(&'&') {
                    chars.next();
                    if !current.trim().is_empty() {
                        segments.push(std::mem::take(&mut current));
                    }
                } else {
                    current.push(ch);
                }
            }
            _ => current.push(ch),
        }
    }
    if in_single || in_double {
        return None;
    }
    if !current.trim().is_empty() {
        segments.push(current);
    }

    let mut prefixes = Vec::new();
    for seg in segments {
        let prefix = extract_segment_prefix(&seg)?;
        prefixes.push(prefix);
    }
    (!prefixes.is_empty()).then_some(prefixes)
}

fn is_env_assignment(tok: &str) -> bool {
    let Some((name, _)) = tok.split_once('=') else {
        return false;
    };
    !name.is_empty()
        && name
            .chars()
            .enumerate()
            .all(|(i, c)| (i > 0 && c.is_ascii_digit()) || c.is_ascii_alphabetic() || c == '_')
}

fn is_clean_subcommand(tok: &str) -> bool {
    !tok.is_empty()
        && !tok.starts_with('-')
        && !tok.contains('/')
        && !tok.contains('.')
        && !tok.contains('=')
        && tok
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':'))
}

fn extract_segment_prefix(segment: &str) -> Option<String> {
    let mut tokens = segment.split_whitespace().peekable();
    while let Some(&tok) = tokens.peek() {
        if is_env_assignment(tok) {
            tokens.next();
        } else {
            break;
        }
    }
    let raw_bin = tokens.next()?;
    let bin = raw_bin.trim_matches(|c| matches!(c, '\'' | '"'));
    if bin.is_empty() || bin.starts_with('(') || bin.starts_with('{') {
        return None;
    }
    let bin_name = Path::new(bin)
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(bin);

    if MULTI_SUBCMD_BINS.contains(&bin_name)
        && let Some(sub) = tokens.next()
    {
        let sub_clean = sub.trim_matches(|c| matches!(c, '\'' | '"'));
        if is_clean_subcommand(sub_clean) {
            return Some(format!("{bin_name} {sub_clean}"));
        }
    }
    Some(bin_name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol::schema::v1::{
        PermissionOptionId, ToolCallId, ToolCallUpdateFields,
    };

    fn make_cmd_call(cmd: &str) -> ToolCallUpdate {
        ToolCallUpdate::new(
            ToolCallId::new("tc-1"),
            ToolCallUpdateFields::new()
                .title(cmd)
                .raw_input(serde_json::json!({ "CommandLine": cmd })),
        )
    }

    #[test]
    fn extracts_command_prefixes_and_blocks_unsafe_chaining() {
        assert_eq!(
            extract_command_prefixes("git status -sb && git log -1 --oneline"),
            Some(vec!["git status".into(), "git log".into()])
        );
        assert_eq!(
            extract_command_prefixes("RUST_LOG=debug cargo test --offline"),
            Some(vec!["cargo test".into()])
        );
        assert_eq!(
            extract_command_prefixes("rg 'a && b' src/"),
            Some(vec!["rg".into()])
        );
        assert_eq!(extract_command_prefixes("echo $(whoami)"), None);
        assert_eq!(extract_command_prefixes("echo `whoami`"), None);

        let cwd = Path::new("/tmp/repo");
        let mut rules = SessionAllowRules::default();
        rules.add(SessionAllowRule::CommandPrefix("git status".into()));
        rules.add(SessionAllowRule::CommandPrefix("git log".into()));

        assert!(rules.matches(&make_cmd_call("git status -sb && git log -1 --oneline"), cwd));
        assert!(rules.matches(&make_cmd_call("git status"), cwd));
        assert!(!rules.matches(&make_cmd_call("git status && rm -rf /tmp/x"), cwd));
        assert!(!rules.matches(&make_cmd_call("git push origin main"), cwd));
    }

    #[test]
    fn synthesizes_always_allow_choices_when_server_only_sends_allow_once() {
        let cwd = Path::new("/tmp/repo");
        let call = make_cmd_call("git status -sb && git log -1 --oneline");
        let req = RequestPermissionRequest::new(
            "sess-1",
            call,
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

        let choices = build_approval_choices(&req, cwd);
        assert_eq!(choices.len(), 4);
        assert_eq!(choices[0].label, "Always allow (session)");
        assert_eq!(choices[1].label, "Always allow git status, git log");
        assert_eq!(choices[2].label, "Allow once");
        assert_eq!(choices[3].label, "Deny");
        assert_eq!(default_approval_choice_index(&choices), 0);
        // Synthetic rules still use server-provided "allow" optionId.
        assert_eq!(
            choices[0].action,
            ApprovalAction::AllowAndRemember {
                option_id: "allow".to_string(),
                rules: vec![SessionAllowRule::AllSession],
            }
        );
    }

    #[test]
    fn preserves_server_options_when_server_already_offers_allow_always() {
        let cwd = Path::new("/tmp/repo");
        let call = make_cmd_call("git status");
        let req = RequestPermissionRequest::new(
            "sess-1",
            call,
            vec![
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
            ],
        );

        let choices = build_approval_choices(&req, cwd);
        assert_eq!(choices.len(), 3);
        assert_eq!(default_approval_choice_index(&choices), 1);
    }
}
