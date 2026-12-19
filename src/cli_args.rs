use std::path::{Path, PathBuf};

use crate::prefs::MotionPref;

pub const CLI_HELP: &str = r#"agyx: native Tern frontend for the official Antigravity CLI (Rust)

Usage: agyx [--cwd DIRECTORY] [--add-dir DIRECTORY]... [--agy EXECUTABLE]
                [--agent NAME] [--model MODEL] [--mode MODE] [--thinking LEVEL]
                [--append-system-prompt TEXT] [--sandbox | --no-sandbox]
                [--max-fps N] [--motion MODE]
                [-c | --continue | -r ID | --resume ID | --conversation ID | --restore [ID] | --new]
                [-i PROMPT | PROMPT]
       agyx --doctor [--json]
       agyx --version

  --cwd DIRECTORY          Agent workspace (defaults to current directory)
  --add-dir DIRECTORY      Add an extra workspace root (repeatable)
  --agy EXECUTABLE         Official agy executable (defaults to agy on PATH)
  --agent NAME             Agent profile name passed to agy acp
  --model MODEL            Apply an initial ACP model ID or label after connecting
  --mode MODE              Apply an initial ACP session mode ID or label (default: auto)
  --thinking LEVEL         Apply an initial ACP thinking level ID or label (alias: --effort)
  --append-system-prompt TEXT Append instructions via ACP session metadata when supported
  --sandbox                Run agy acp with --sandbox terminal restrictions (default unless disabled in /settings)
  --no-sandbox             Run agy acp without --sandbox terminal restrictions
  --max-fps N              Cap native streaming render rate (5-60, default 25)
  --motion MODE            Motion preference: auto, full, or reduced (alias: reduce)
  -c, --continue           Resume/load the most recent conversation in this workspace
  -r, --resume ID          Resume/load a specific conversation ID on startup (alias: --conversation)
  --conversation ID        Resume/load a specific conversation ID on startup
  --restore [ID]           Restore a specific conversation ID or this Tern pane's last session
  --new                    Always start a fresh conversation (skip Tern pane auto-restore)
  -i, --prompt-interactive Submit an initial prompt automatically once ready (or pass [PROMPT])
  --doctor                 Check local prerequisites without login or model requests
  --json                   Output --doctor diagnostics as JSON
  -V, --version            Show agyx version
  --help                   Show usage

In Tern: native chat over ACP. Other terminals: original agy UI.
In native chat: /account or /login opens official terminal login.
Official login outside native chat: agy acp --login
"#;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedCliArgs {
    pub help: bool,
    pub version: bool,
    pub doctor: bool,
    pub doctor_json: bool,
    pub cwd: PathBuf,
    pub additional_directories: Vec<PathBuf>,
    pub agy: Option<String>,
    pub agent_name: Option<String>,
    pub model: Option<String>,
    pub mode: Option<String>,
    pub thinking: Option<String>,
    pub append_system_prompt: Option<String>,
    pub sandbox: Option<bool>,
    pub max_fps: Option<u32>,
    pub motion: Option<MotionPref>,
    pub continue_last: bool,
    pub conversation_id: Option<String>,
    pub restore_pane: bool,
    pub force_new: bool,
    pub restore_args: Vec<String>,
    pub initial_prompt: Option<String>,
}

fn parse_max_fps(raw: &str) -> Result<u32, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!(
            "Invalid --max-fps value \"{raw}\": expected an integer between 5 and 60."
        ));
    }
    let val: u32 = trimmed
        .parse()
        .map_err(|_| format!("Invalid --max-fps value \"{raw}\": must be between 5 and 60."))?;
    if !(5..=60).contains(&val) {
        return Err(format!(
            "Invalid --max-fps value {val}: must be between 5 and 60."
        ));
    }
    Ok(val)
}

fn parse_motion_pref(raw: &str) -> Result<MotionPref, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "auto" => Ok(MotionPref::Auto),
        "full" => Ok(MotionPref::Full),
        "reduced" | "reduce" => Ok(MotionPref::Reduced),
        _ => Err(format!(
            "Invalid --motion value \"{raw}\": expected auto, full, or reduced."
        )),
    }
}

fn resolve_dir(base: &Path, raw: &str) -> PathBuf {
    let p = Path::new(raw);
    let joined = if p.is_absolute() {
        p.to_path_buf()
    } else {
        base.join(p)
    };
    normalize_path(&joined)
}

pub fn normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

pub fn parse_cli_args(argv: &[String], base_cwd: &Path) -> Result<ParsedCliArgs, String> {
    let mut help = false;
    let mut version = false;
    let mut doctor = false;
    let mut doctor_json = false;
    let mut cwd_opt: Option<String> = None;
    let mut add_dirs: Vec<String> = Vec::new();
    let mut agy: Option<String> = None;
    let mut agent_name: Option<String> = None;
    let mut model: Option<String> = None;
    let mut mode: Option<String> = None;
    let mut thinking: Option<String> = None;
    let mut effort: Option<String> = None;
    let mut append_system_prompt: Option<String> = None;
    let mut sandbox_on = false;
    let mut sandbox_off = false;
    let mut max_fps_raw: Option<String> = None;
    let mut motion_raw: Option<String> = None;
    let mut continue_last = false;
    let mut conversation_id: Option<String> = None;
    let mut restore_pane = false;
    let mut force_new = false;
    let mut prompt_interactive: Option<String> = None;
    let mut positionals: Vec<String> = Vec::new();

    let mut i = 0;
    let mut end_of_opts = false;
    while i < argv.len() {
        let arg = &argv[i];
        if !end_of_opts && arg == "--" {
            end_of_opts = true;
            i += 1;
            continue;
        }
        if !end_of_opts && arg.starts_with('-') && arg.len() > 1 {
            let (flag, inline_val) = match arg.split_once('=') {
                Some((f, v)) => (f, Some(v.to_string())),
                None => (arg.as_str(), None),
            };
            let take_val = |flag: &str, inline: Option<String>, idx: &mut usize| -> Result<String, String> {
                if let Some(v) = inline {
                    return Ok(v);
                }
                *idx += 1;
                argv.get(*idx)
                    .cloned()
                    .ok_or_else(|| format!("Option {flag} requires a value."))
            };
            match flag {
                "-h" | "--help" => help = true,
                "-V" | "--version" => version = true,
                "--doctor" => doctor = true,
                "--json" => doctor_json = true,
                "-c" | "--continue" => continue_last = true,
                "--new" => force_new = true,
                "--cwd" => cwd_opt = Some(take_val(flag, inline_val, &mut i)?),
                "--add-dir" => add_dirs.push(take_val(flag, inline_val, &mut i)?),
                "--agy" => agy = Some(take_val(flag, inline_val, &mut i)?),
                "--agent" => agent_name = Some(take_val(flag, inline_val, &mut i)?),
                "--model" => model = Some(take_val(flag, inline_val, &mut i)?),
                "--mode" => mode = Some(take_val(flag, inline_val, &mut i)?),
                "--thinking" => thinking = Some(take_val(flag, inline_val, &mut i)?),
                "--effort" => effort = Some(take_val(flag, inline_val, &mut i)?),
                "--append-system-prompt" => {
                    append_system_prompt = Some(take_val(flag, inline_val, &mut i)?)
                }
                "--sandbox" => sandbox_on = true,
                "--no-sandbox" => sandbox_off = true,
                "--max-fps" => max_fps_raw = Some(take_val(flag, inline_val, &mut i)?),
                "--motion" => motion_raw = Some(take_val(flag, inline_val, &mut i)?),
                "-r" | "--resume" | "--conversation" => {
                    let val = take_val(flag, inline_val, &mut i)?;
                    if val.trim().is_empty() {
                        return Err(format!("Option {flag} requires a non-empty session ID."));
                    }
                    conversation_id = Some(val.trim().to_string());
                }
                "--restore" => {
                    if let Some(v) = inline_val {
                        let trimmed = v.trim();
                        if trimmed.is_empty() {
                            restore_pane = true;
                        } else {
                            conversation_id = Some(trimmed.to_string());
                        }
                    } else if let Some(next) = argv.get(i + 1)
                        && !next.starts_with('-')
                        && !next.chars().any(char::is_whitespace)
                    {
                        i += 1;
                        conversation_id = Some(next.clone());
                    } else {
                        restore_pane = true;
                    }
                }
                "-i" | "--prompt-interactive" => {
                    prompt_interactive = Some(take_val(flag, inline_val, &mut i)?)
                }
                _ => return Err(format!("Unknown option: {flag}")),
            }
        } else {
            positionals.push(arg.clone());
        }
        i += 1;
    }

    if help {
        return Ok(ParsedCliArgs {
            help: true,
            version: false,
            doctor: false,
            doctor_json: false,
            cwd: normalize_path(base_cwd),
            additional_directories: Vec::new(),
            agy: None,
            agent_name: None,
            model: None,
            mode: None,
            thinking: None,
            append_system_prompt: None,
            sandbox: None,
            max_fps: None,
            motion: None,
            continue_last: false,
            conversation_id: None,
            restore_pane: false,
            force_new: false,
            restore_args: Vec::new(),
            initial_prompt: None,
        });
    }
    if version {
        return Ok(ParsedCliArgs {
            help: false,
            version: true,
            doctor: false,
            doctor_json: false,
            cwd: normalize_path(base_cwd),
            additional_directories: Vec::new(),
            agy: None,
            agent_name: None,
            model: None,
            mode: None,
            thinking: None,
            append_system_prompt: None,
            sandbox: None,
            max_fps: None,
            motion: None,
            continue_last: false,
            conversation_id: None,
            restore_pane: false,
            force_new: false,
            restore_args: Vec::new(),
            initial_prompt: None,
        });
    }

    if doctor_json && !doctor {
        return Err("--json is supported only with --doctor.".into());
    }
    let session_modes = usize::from(continue_last)
        + usize::from(conversation_id.is_some())
        + usize::from(restore_pane)
        + usize::from(force_new);
    if session_modes > 1 {
        return Err(
            "Choose only one of --continue, --resume/--conversation, --restore, or --new.".into(),
        );
    }
    if sandbox_on && sandbox_off {
        return Err("Choose either --sandbox or --no-sandbox, not both.".into());
    }
    if positionals.len() > 1 {
        return Err(format!(
            "Unexpected extra arguments: {}",
            positionals[1..].join(" ")
        ));
    }
    if positionals.len() == 1 && prompt_interactive.is_some() {
        return Err("Pass either -i/--prompt-interactive or a positional prompt, not both.".into());
    }
    if let Some(ref sp) = append_system_prompt
        && sp.trim().is_empty()
    {
        return Err("--append-system-prompt must not be empty.".into());
    }

    let max_fps = match max_fps_raw {
        Some(ref raw) => Some(parse_max_fps(raw)?),
        None => None,
    };
    let motion = match motion_raw {
        Some(ref raw) => Some(parse_motion_pref(raw)?),
        None => None,
    };

    let cwd = resolve_dir(base_cwd, cwd_opt.as_deref().unwrap_or("."));
    if !cwd.is_dir() {
        return Err(format!("Not a workspace directory: {}", cwd.display()));
    }
    let mut additional_directories = Vec::with_capacity(add_dirs.len());
    for dir in add_dirs {
        let resolved = resolve_dir(&cwd, &dir);
        if !resolved.is_dir() {
            return Err(format!("Not an additional workspace directory: {dir}"));
        }
        additional_directories.push(resolved);
    }

    let resolved_thinking = thinking.or(effort);
    let resolved_sandbox = if sandbox_on {
        Some(true)
    } else if sandbox_off {
        Some(false)
    } else {
        None
    };
    let restore_args = build_restore_args(
        cwd_opt.is_some().then_some(&cwd),
        &additional_directories,
        agy.as_deref(),
        agent_name.as_deref(),
        model.as_deref(),
        mode.as_deref(),
        resolved_thinking.as_deref(),
        append_system_prompt.as_deref(),
        resolved_sandbox,
        max_fps,
        motion,
    );

    Ok(ParsedCliArgs {
        help: false,
        version: false,
        doctor,
        doctor_json,
        cwd,
        additional_directories,
        agy,
        agent_name,
        model,
        mode,
        thinking: resolved_thinking,
        append_system_prompt,
        sandbox: resolved_sandbox,
        max_fps,
        motion,
        continue_last,
        conversation_id,
        restore_pane,
        force_new,
        restore_args,
        initial_prompt: prompt_interactive.or_else(|| positionals.into_iter().next()),
    })
}

#[allow(clippy::too_many_arguments)]
fn build_restore_args(
    explicit_cwd: Option<&Path>,
    additional_directories: &[PathBuf],
    agy: Option<&str>,
    agent_name: Option<&str>,
    model: Option<&str>,
    mode: Option<&str>,
    thinking: Option<&str>,
    append_system_prompt: Option<&str>,
    sandbox: Option<bool>,
    max_fps: Option<u32>,
    motion: Option<MotionPref>,
) -> Vec<String> {
    let mut args = Vec::new();
    if let Some(dir) = explicit_cwd {
        args.push("--cwd".to_string());
        args.push(dir.display().to_string());
    }
    for dir in additional_directories {
        args.push("--add-dir".to_string());
        args.push(dir.display().to_string());
    }
    if let Some(v) = agy {
        args.push("--agy".to_string());
        args.push(v.to_string());
    }
    if let Some(v) = agent_name {
        args.push("--agent".to_string());
        args.push(v.to_string());
    }
    if let Some(v) = model {
        args.push("--model".to_string());
        args.push(v.to_string());
    }
    if let Some(v) = mode {
        args.push("--mode".to_string());
        args.push(v.to_string());
    }
    if let Some(v) = thinking {
        args.push("--thinking".to_string());
        args.push(v.to_string());
    }
    if let Some(v) = append_system_prompt {
        args.push("--append-system-prompt".to_string());
        args.push(v.to_string());
    }
    match sandbox {
        Some(true) => args.push("--sandbox".to_string()),
        Some(false) => args.push("--no-sandbox".to_string()),
        None => {}
    }
    if let Some(fps) = max_fps {
        args.push("--max-fps".to_string());
        args.push(fps.to_string());
    }
    if let Some(m) = motion {
        let label = match m {
            MotionPref::Auto => "auto",
            MotionPref::Full => "full",
            MotionPref::Reduced => "reduced",
        };
        args.push("--motion".to_string());
        args.push(label.to_string());
    }
    args
}

pub fn build_fallback_agy_args(parsed: &ParsedCliArgs, sandbox_enabled: bool) -> Vec<String> {
    let mut args = Vec::new();
    if sandbox_enabled {
        args.push("--sandbox".to_string());
    }
    for dir in &parsed.additional_directories {
        args.push("--add-dir".to_string());
        args.push(dir.display().to_string());
    }
    if let Some(ref name) = parsed.agent_name {
        args.push("--agent".to_string());
        args.push(name.clone());
    }
    if let Some(ref m) = parsed.model {
        args.push("--model".to_string());
        args.push(m.clone());
    }
    if let Some(ref m) = parsed.mode {
        args.push("--mode".to_string());
        args.push(m.clone());
    }
    if let Some(ref t) = parsed.thinking {
        args.push("--effort".to_string());
        args.push(t.clone());
    }
    if parsed.continue_last {
        args.push("--continue".to_string());
    }
    if let Some(ref id) = parsed.conversation_id {
        args.push("--conversation".to_string());
        args.push(id.clone());
    }
    if let Some(ref prompt) = parsed.initial_prompt {
        args.push("--prompt-interactive".to_string());
        args.push(prompt.clone());
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_core_flags_and_validates_conflicts() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("extra");
        std::fs::create_dir(&sub).unwrap();
        let args: Vec<String> = [
            "--cwd",
            dir.path().to_str().unwrap(),
            "--add-dir",
            "extra",
            "--model",
            "gemini",
            "--mode",
            "auto",
            "--effort",
            "high",
            "--max-fps",
            "30",
            "--motion",
            "reduce",
            "hello world",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let parsed = parse_cli_args(&args, dir.path()).unwrap();
        assert_eq!(parsed.model.as_deref(), Some("gemini"));
        assert_eq!(parsed.mode.as_deref(), Some("auto"));
        assert_eq!(parsed.thinking.as_deref(), Some("high"));
        assert_eq!(parsed.max_fps, Some(30));
        assert_eq!(parsed.motion, Some(MotionPref::Reduced));
        assert_eq!(parsed.initial_prompt.as_deref(), Some("hello world"));
        assert_eq!(parsed.additional_directories, vec![sub]);

        let conflict: Vec<String> = ["--continue", "--conversation", "abc"]
            .into_iter()
            .map(String::from)
            .collect();
        assert!(parse_cli_args(&conflict, dir.path()).is_err());

        let bad_fps: Vec<String> = ["--max-fps", "99"]
            .into_iter()
            .map(String::from)
            .collect();
        assert!(parse_cli_args(&bad_fps, dir.path()).is_err());

        let no_sandbox: Vec<String> = ["--no-sandbox"].into_iter().map(String::from).collect();
        let parsed_no_sb = parse_cli_args(&no_sandbox, dir.path()).unwrap();
        assert_eq!(parsed_no_sb.sandbox, Some(false));
        assert!(!build_fallback_agy_args(&parsed_no_sb, false).contains(&"--sandbox".to_string()));
        assert!(build_fallback_agy_args(&parsed_no_sb, true).contains(&"--sandbox".to_string()));

        let sandbox_conflict: Vec<String> = ["--sandbox", "--no-sandbox"]
            .into_iter()
            .map(String::from)
            .collect();
        assert!(parse_cli_args(&sandbox_conflict, dir.path()).is_err());

        // --resume / -r / --restore / --new
        let resume_args: Vec<String> = ["-r", "sess-123", "--no-sandbox"]
            .into_iter()
            .map(String::from)
            .collect();
        let parsed_resume = parse_cli_args(&resume_args, dir.path()).unwrap();
        assert_eq!(parsed_resume.conversation_id.as_deref(), Some("sess-123"));
        assert!(!parsed_resume.restore_pane);
        assert_eq!(parsed_resume.restore_args, vec!["--no-sandbox"]);

        let bare_restore: Vec<String> = ["--restore", "--model", "gemini"]
            .into_iter()
            .map(String::from)
            .collect();
        let parsed_bare = parse_cli_args(&bare_restore, dir.path()).unwrap();
        assert!(parsed_bare.restore_pane);
        assert_eq!(parsed_bare.conversation_id, None);
        assert_eq!(parsed_bare.restore_args, vec!["--model", "gemini"]);

        let id_restore: Vec<String> = ["--restore", "sess-456"]
            .into_iter()
            .map(String::from)
            .collect();
        let parsed_id_restore = parse_cli_args(&id_restore, dir.path()).unwrap();
        assert!(!parsed_id_restore.restore_pane);
        assert_eq!(parsed_id_restore.conversation_id.as_deref(), Some("sess-456"));

        let new_conflict: Vec<String> = ["--new", "--restore"]
            .into_iter()
            .map(String::from)
            .collect();
        assert!(parse_cli_args(&new_conflict, dir.path()).is_err());
    }
}
