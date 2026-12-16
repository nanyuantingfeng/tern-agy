use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use base64::Engine as _;
use tokio::process::Command;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgramStatusState {
    Idle,
    Working,
    Blocked,
    Done,
    Error,
}

impl ProgramStatusState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Working => "working",
            Self::Blocked => "blocked",
            Self::Done => "done",
            Self::Error => "error",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgramStatusBlockedKind {
    Permission,
    Question,
    Auth,
}

impl ProgramStatusBlockedKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Permission => "permission",
            Self::Question => "question",
            Self::Auth => "auth",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProgramStatusReport {
    pub state: ProgramStatusState,
    pub kind: Option<ProgramStatusBlockedKind>,
    pub msg: Option<String>,
    pub app: Option<String>,
}

fn sanitize_osc_text(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut prev_space = true;
    for ch in value.chars() {
        let is_bad = ch.is_control() || ch == ';';
        if is_bad || ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out.trim().to_string()
}

fn sanitize_osc_title(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut prev_space = true;
    for ch in value.chars() {
        if ch.is_control() || ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out.trim().to_string()
}

/// Format an OSC 2 terminal/pane title sequence (used by Tern's tab bar).
pub fn build_window_title_sequence(title: &str) -> String {
    let clean: String = sanitize_osc_title(title).chars().take(120).collect();
    if clean.is_empty() {
        return String::new();
    }
    format!("\x1b]2;{clean}\x1b\\")
}

/// Clear the program's OSC 2 pane title on clean exit so the shell restores its own title.
pub const fn build_clear_window_title_sequence() -> &'static str {
    "\x1b]2;\x1b\\"
}

/// Format an OSC 7501 Program Status Protocol (rev 0.4) sequence for Tern tab/session state.
pub fn build_program_status_sequence(report: &ProgramStatusReport) -> String {
    let mut parts = vec![format!("state={}", report.state.as_str())];
    if let Some(ref app) = report.app {
        let clean: String = app
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
            .take(64)
            .collect();
        if !clean.is_empty() {
            parts.push(format!("app={clean}"));
        }
    }
    if report.state == ProgramStatusState::Blocked
        && let Some(kind) = report.kind
    {
        parts.push(format!("kind={}", kind.as_str()));
    }
    if let Some(ref msg) = report.msg {
        let clean: String = sanitize_osc_text(msg).chars().take(240).collect();
        if !clean.is_empty() {
            let encoded = base64::engine::general_purpose::STANDARD.encode(clean.as_bytes());
            parts.push(format!("msg={encoded}"));
        }
    }
    format!("\x1b]7501;{}\x1b\\", parts.join(":"))
}

/// Emit a standard terminal attention notification (OSC 9 + BEL).
pub fn build_attention_sequence(title: &str, body: Option<&str>) -> String {
    let head = sanitize_osc_text(title);
    let detail = body.map(sanitize_osc_text).unwrap_or_default();
    let payload = match (head.is_empty(), detail.is_empty()) {
        (true, true) => return String::new(),
        (false, true) => head,
        (true, false) => detail,
        (false, false) => format!("{head}: {detail}"),
    };
    format!("\x1b]9;{payload}\x07\x07")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TernOpenResult {
    pub ok: bool,
    pub target: Option<String>,
    pub error: Option<String>,
}

pub fn resolve_tern_target(
    cwd: &Path,
    file_path: &str,
    line: Option<u32>,
) -> Result<String, String> {
    let cleaned = file_path.trim();
    if cleaned.is_empty()
        || cleaned.starts_with('-')
        || cleaned.chars().any(|c| c.is_control())
    {
        return Err(format!("Invalid file target: {file_path}"));
    }
    let abs = if Path::new(cleaned).is_absolute() {
        PathBuf::from(cleaned)
    } else {
        cwd.join(cleaned)
    };
    if !abs.exists() {
        return Err(format!("File not found on disk: {file_path}"));
    }
    let abs_str = abs.display().to_string();
    match line {
        Some(l) if l > 0 => Ok(format!("{abs_str}:{l}")),
        _ => Ok(abs_str),
    }
}

pub fn find_in_path(bin: &str) -> Option<PathBuf> {
    let p = Path::new(bin);
    if p.components().count() > 1 {
        return p.is_file().then(|| p.to_path_buf());
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(bin);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

async fn run_tern_subcommand(
    tern_path: &Path,
    args: &[String],
    cwd: &Path,
    timeout_msg: &str,
    target: Option<String>,
) -> TernOpenResult {
    let mut cmd = Command::new(tern_path);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let Ok(child) = cmd.spawn() else {
        return TernOpenResult {
            ok: false,
            target: None,
            error: Some("Failed to spawn `tern`.".into()),
        };
    };
    match tokio::time::timeout(Duration::from_secs(3), child.wait_with_output()).await {
        Ok(Ok(out)) if out.status.success() => TernOpenResult {
            ok: true,
            target,
            error: None,
        },
        Ok(Ok(out)) => {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            TernOpenResult {
                ok: false,
                target: None,
                error: Some(if err.is_empty() {
                    format!("tern exited with code {:?}", out.status.code())
                } else {
                    err
                }),
            }
        }
        Ok(Err(e)) => TernOpenResult {
            ok: false,
            target: None,
            error: Some(e.to_string()),
        },
        Err(_) => TernOpenResult {
            ok: false,
            target: None,
            error: Some(timeout_msg.to_string()),
        },
    }
}

pub async fn open_in_tern_split(
    cwd: &Path,
    file_path: &str,
    line: Option<u32>,
    mode: &str,
) -> TernOpenResult {
    let target = match resolve_tern_target(cwd, file_path, line) {
        Ok(t) => t,
        Err(e) => {
            return TernOpenResult {
                ok: false,
                target: None,
                error: Some(e),
            }
        }
    };
    let Some(tern_bin) = find_in_path("tern") else {
        return TernOpenResult {
            ok: false,
            target: None,
            error: Some("`tern` CLI not found on PATH.".into()),
        };
    };
    let args = match mode {
        "tab" => vec!["open".into(), "--tab".into(), target.clone()],
        "preview" => vec!["open".into(), "--preview".into(), target.clone()],
        other => vec!["open".into(), "--split".into(), other.into(), target.clone()],
    };
    run_tern_subcommand(&tern_bin, &args, cwd, "`tern open` timed out.", Some(target)).await
}

pub fn is_safe_external_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
    {
        return false;
    }
    if trimmed.starts_with("https://") {
        return trimmed.len() > "https://".len();
    }
    if let Some(rest) = trimmed.strip_prefix("http://") {
        let host = rest
            .split('/')
            .next()
            .unwrap_or("")
            .split('@')
            .next_back()
            .unwrap_or("");
        return host == "localhost"
            || host.starts_with("localhost:")
            || host == "127.0.0.1"
            || host.starts_with("127.0.0.1:")
            || host == "[::1]"
            || host.starts_with("[::1]:");
    }
    false
}

pub async fn open_external_url(raw: &str) -> TernOpenResult {
    let url = raw.trim();
    if !is_safe_external_url(url) {
        return TernOpenResult {
            ok: false,
            target: None,
            error: Some("Only https:// or localhost http:// URLs can be opened.".into()),
        };
    }
    let opener = if cfg!(target_os = "macos") {
        find_in_path("open")
    } else {
        find_in_path("xdg-open").or_else(|| find_in_path("gio"))
    };
    let Some(bin) = opener else {
        return TernOpenResult {
            ok: false,
            target: None,
            error: Some("No browser opener found on PATH.".into()),
        };
    };
    let is_gio = bin.file_name().and_then(|n| n.to_str()) == Some("gio");
    let mut cmd = Command::new(bin);
    if is_gio {
        cmd.arg("open");
    }
    cmd.arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    match cmd.spawn() {
        Ok(_) => TernOpenResult {
            ok: true,
            target: Some(url.to_string()),
            error: None,
        },
        Err(e) => TernOpenResult {
            ok: false,
            target: None,
            error: Some(e.to_string()),
        },
    }
}

pub async fn send_desktop_notification(title: &str, body: Option<&str>) {
    let clean_title = sanitize_osc_text(title);
    let title = if clean_title.is_empty() {
        "agyx"
    } else {
        &clean_title
    };
    let clean_body = body.map(sanitize_osc_text).unwrap_or_default();
    let body = if clean_body.is_empty() {
        "Attention requested"
    } else {
        &clean_body
    };
    #[cfg(target_os = "macos")]
    {
        if let Some(bin) = find_in_path("osascript") {
            let mut cmd = Command::new(bin);
            cmd.args([
                "-e",
                r#"on run argv
display notification (item 1 of argv) with title (item 2 of argv)
end run"#,
                body,
                title,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
            let _ = tokio::time::timeout(Duration::from_secs(2), cmd.status()).await;
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        if let Some(bin) = find_in_path("notify-send") {
            let mut cmd = Command::new(bin);
            cmd.args(["-a", "agyx", title, body])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true);
            let _ = tokio::time::timeout(Duration::from_secs(2), cmd.status()).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_osc_7501_and_osc_9_cleanly() {
        let idle = build_program_status_sequence(&ProgramStatusReport {
            state: ProgramStatusState::Idle,
            kind: None,
            msg: None,
            app: Some("agyx".into()),
        });
        assert_eq!(idle, "\x1b]7501;state=idle:app=agyx\x1b\\");

        let blocked = build_program_status_sequence(&ProgramStatusReport {
            state: ProgramStatusState::Blocked,
            kind: Some(ProgramStatusBlockedKind::Permission),
            msg: Some("Approve bash; now".into()),
            app: Some("agyx".into()),
        });
        assert!(blocked.starts_with("\x1b]7501;state=blocked:app=agyx:kind=permission:msg="));
        assert!(blocked.ends_with("\x1b\\"));

        assert_eq!(
            build_attention_sequence("Antigravity", Some("Done")),
            "\x1b]9;Antigravity: Done\x07\x07"
        );
    }

    #[test]
    fn formats_osc_2_window_title_and_strips_controls() {
        assert_eq!(
            build_window_title_sequence("Fix tool; header\nrendering\x1b]0;evil\x07"),
            "\x1b]2;Fix tool; header rendering ]0;evil\x1b\\"
        );
        assert_eq!(build_window_title_sequence("   \n\t  "), "");
        assert_eq!(build_clear_window_title_sequence(), "\x1b]2;\x1b\\");
    }

    #[test]
    fn validates_safe_external_urls() {
        assert!(is_safe_external_url("https://example.com/auth"));
        assert!(is_safe_external_url("http://127.0.0.1:8080/cb"));
        assert!(is_safe_external_url("http://localhost:3000"));
        assert!(!is_safe_external_url("http://evil.com"));
        assert!(!is_safe_external_url("file:///etc/passwd"));
        assert!(!is_safe_external_url("javascript:alert(1)"));
    }
}
