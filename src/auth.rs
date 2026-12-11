use std::path::Path;
use std::process::{Command, Stdio};

use agent_client_protocol::schema::v1::AuthMethodTerminal;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalLoginResult {
    Success,
    Cancelled,
    Failed(String),
}

/// Validates that an ACP terminal auth method only runs the official `agy --login` flow
/// with no environment overrides.
pub fn terminal_login_problem(method: &AuthMethodTerminal) -> Option<&'static str> {
    if method.args.len() != 1 || method.args[0] != "--login" {
        return Some(
            "Unsupported terminal login arguments. Only the official agy --login flow is supported.",
        );
    }
    if !method.env.is_empty() {
        return Some(
            "Terminal login environment overrides are not supported. Use the official agy login without overrides.",
        );
    }
    None
}

/// Runs the official interactive terminal login (`agy acp --sandbox --login`) while Tern's
/// surface is suspended and raw TTY mode is temporarily restored.
pub fn run_terminal_login(
    executable: &str,
    cwd: &Path,
    method: &AuthMethodTerminal,
) -> TerminalLoginResult {
    if let Some(problem) = terminal_login_problem(method) {
        return TerminalLoginResult::Failed(problem.to_string());
    }

    let mut command = Command::new(executable);
    command
        .arg("acp")
        .arg("--sandbox")
        .args(&method.args)
        .current_dir(cwd)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());

    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(err) => {
            return TerminalLoginResult::Failed(format!(
                "Could not start official terminal login: {err}"
            ));
        }
    };

    match child.wait() {
        Ok(status) => {
            if status.success() {
                return TerminalLoginResult::Success;
            }
            #[cfg(unix)]
            {
                use std::os::unix::process::ExitStatusExt;
                if let Some(sig) = status.signal() {
                    if sig == libc::SIGINT {
                        return TerminalLoginResult::Cancelled;
                    }
                    return TerminalLoginResult::Failed(format!(
                        "Official terminal login ended with signal {sig}."
                    ));
                }
            }
            let code = status
                .code()
                .map(|c| c.to_string())
                .unwrap_or_else(|| "unknown".to_string());
            TerminalLoginResult::Failed(format!(
                "Official terminal login exited with code {code}."
            ))
        }
        Err(err) => {
            TerminalLoginResult::Failed(format!("Could not run official terminal login: {err}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn rejects_non_login_args_or_env_overrides() {
        let ok = AuthMethodTerminal::new("login", "Log in").args(vec!["--login".into()]);
        assert!(terminal_login_problem(&ok).is_none());

        let bad_args = AuthMethodTerminal::new("login", "Log in").args(vec!["--evil".into()]);
        assert!(terminal_login_problem(&bad_args).is_some());

        let mut env = HashMap::new();
        env.insert("LD_PRELOAD".to_string(), "evil.so".to_string());
        let bad_env = AuthMethodTerminal::new("login", "Log in")
            .args(vec!["--login".into()])
            .env(env);
        assert!(terminal_login_problem(&bad_env).is_some());
    }
}
