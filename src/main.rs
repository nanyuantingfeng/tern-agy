mod acp;
mod app;
mod auth;
mod brand_logo;
mod cli_args;
mod clipboard_5522;
mod commands;
mod context_budget;
mod draft;
mod files;
mod follow_up;
mod model;
mod pane_sessions;
mod permissions;
mod prefs;
mod reports;
mod session_names;
mod session_state;
mod state;
mod styles;
mod tern_window;
mod ui;
mod ui_composer;
mod ui_format;
mod ui_panels;
mod ui_transcript;

use std::process::{Command, ExitCode, Stdio};

use tern_sdk::wire::feature;
use tern_sdk::{Options, Session};

use crate::cli_args::{CLI_HELP, ParsedCliArgs, build_fallback_agy_args, parse_cli_args};

fn main() -> ExitCode {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));

    let cli = match parse_cli_args(&raw_args, &cwd) {
        Ok(args) => args,
        Err(err) => {
            eprintln!("agyx: {err}");
            return ExitCode::from(2);
        }
    };

    if cli.help {
        print!("{CLI_HELP}");
        return ExitCode::SUCCESS;
    }
    if cli.version {
        println!("agyx {} (Rust)", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    if cli.doctor {
        return run_doctor(&cli);
    }

    // Attempt Tern Surface Protocol handshake. Outside Tern, delegate directly to official `agy`.
    let options = Options::new()
        .app("agyx")
        .version(env!("CARGO_PKG_VERSION"))
        .feature(feature::EDIT)
        .feature(feature::UNDO)
        .feature(feature::SEND);

    match Session::<ui::Msg>::connect(options) {
        Ok(Some(session)) => match app::run(session, cli) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("agyx: {err}");
                ExitCode::FAILURE
            }
        },
        Ok(None) => delegate_to_official_agy(&cli),
        Err(err) => {
            eprintln!("agyx: could not initialize terminal session: {err}");
            ExitCode::FAILURE
        }
    }
}

fn delegate_to_official_agy(cli: &ParsedCliArgs) -> ExitCode {
    let executable = cli.agy.as_deref().unwrap_or("agy");
    let prefs_sandbox = prefs::PrefsStore::new(None).load().sandbox;
    let effective_sandbox = cli.sandbox.unwrap_or(prefs_sandbox);
    let args = build_fallback_agy_args(cli, effective_sandbox);
    let status = Command::new(executable)
        .args(&args)
        .current_dir(&cli.cwd)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status();

    match status {
        Ok(st) => {
            if st.success() {
                ExitCode::SUCCESS
            } else {
                let code = st.code().unwrap_or(1).clamp(1, 255) as u8;
                ExitCode::from(code)
            }
        }
        Err(err) => {
            eprintln!("agyx: failed to launch official CLI `{executable}`: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run_doctor(cli: &ParsedCliArgs) -> ExitCode {
    let executable = cli.agy.as_deref().unwrap_or("agy");
    let agy_ver = Command::new(executable)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());

    let in_tern_env = std::env::var("TERM_PROGRAM")
        .map(|v| v.to_ascii_lowercase().contains("tern"))
        .unwrap_or(false)
        || std::env::var_os("TERN_SESSION_ID").is_some();

    let payload = serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "runtime": "rust",
        "cwd": cli.cwd.display().to_string(),
        "executable": executable,
        "agyVersion": agy_ver,
        "inTernEnv": in_tern_env,
        "sandboxFlag": "--sandbox",
    });

    if cli.doctor_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_string())
        );
    } else {
        println!("agyx {} (Rust)", env!("CARGO_PKG_VERSION"));
        println!("  cwd:        {}", cli.cwd.display());
        println!("  executable: {executable}");
        println!(
            "  agy cli:    {}",
            agy_ver.as_deref().unwrap_or("not found in PATH")
        );
        println!(
            "  tern env:   {}",
            if in_tern_env {
                "detected"
            } else {
                "not detected (will delegate to official agy)"
            }
        );
    }

    if agy_ver.is_some() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
