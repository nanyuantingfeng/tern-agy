use std::path::Path;
use std::process::Stdio;
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use tokio::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OfficialReport {
    Usage,
}

impl OfficialReport {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Usage => "usage",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuotaRow {
    pub group: String,
    pub limit: String,
    pub remaining: String,
    pub reset: String,
}

static ANSI_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|[@-Z\\-_])").unwrap()
});
static MULTI_SPACE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s{2,}").unwrap());
static QUOTA_FALLBACK_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(.+?)\s{2,}(.+?)\s+(?:remaining:?\s+)?(\d+(?:\.\d+)?%)(?:\s+(.+))?$").unwrap()
});
static REMAINING_PCT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(.+?)\s+remaining:?\s+(\d+(?:\.\d+)?%)(?:\s+(.+))?$").unwrap()
});
static PCT_REMAINING_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(.+?)\s+(\d+(?:\.\d+)?%)\s+remaining(?:\s+(.+))?$").unwrap()
});
static LIMIT_SUFFIX_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^(.+?)\s+((?:(?:one|two|three|four|five|six|seven|eight|nine|ten|twelve|twenty[- ]?four|\d+)\s*[-]?\s*(?:min(?:ute)?|hour|hr|day|week|month)s?|hourly|daily|weekly|monthly|session|rolling|burst|standard|default)\s+limit|limit)$",
    )
    .unwrap()
});
static PCT_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d+(?:\.\d+)?%$").unwrap());

pub fn strip_vt_control_chars(input: &str) -> String {
    ANSI_RE.replace_all(input, "").into_owned()
}

pub async fn read_official_report(
    executable: &str,
    cwd: &Path,
    report: OfficialReport,
) -> Result<String, String> {
    let cmd_name = report.as_str();
    let mut command = Command::new(executable);
    command
        .args([
            "--print",
            &format!("/{cmd_name}"),
            "--output-format",
            "text",
            "--disable-slash-commands=false",
            "--sandbox",
            "--print-timeout",
            "20s",
        ])
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let child = command
        .spawn()
        .map_err(|err| format!("Failed to run official `{executable} /{cmd_name}`: {err}"))?;

    let output = tokio::time::timeout(Duration::from_secs(25), child.wait_with_output())
        .await
        .map_err(|_| format!("Official agy /{cmd_name} timed out after 25 seconds."))?
        .map_err(|err| format!("Official agy /{cmd_name} failed: {err}"))?;

    if !output.status.success() {
        let stderr = strip_vt_control_chars(&String::from_utf8_lossy(&output.stderr))
            .trim()
            .to_string();
        if !stderr.is_empty() {
            return Err(stderr);
        }
        return Err(format!(
            "Official agy /{cmd_name} exited with status {}.",
            output.status
        ));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let text = strip_vt_control_chars(&stdout).trim().to_string();
    if text.is_empty() {
        return Err(format!("Official agy /{cmd_name} returned no report."));
    }
    Ok(text)
}

fn normalize_pct(raw: &str) -> Option<String> {
    let mut s = raw.trim();
    if let Some(rest) = s
        .get(..9)
        .filter(|p| p.eq_ignore_ascii_case("remaining"))
        .map(|_| s[9..].trim_start_matches([':', ' ', '\t']))
    {
        s = rest;
    }
    if s.len() > 9 && s[s.len() - 9..].eq_ignore_ascii_case("remaining") {
        s = s[..s.len() - 9].trim_end();
    }
    if !PCT_RE.is_match(s) {
        return None;
    }
    let num: f64 = s.trim_end_matches('%').parse().ok()?;
    if !num.is_finite() || !(0.0..=100.0).contains(&num) {
        return None;
    }
    Some(s.to_string())
}

fn normalize_limit(raw: &str) -> String {
    let mut s = raw.trim();
    if s.len() > 9 && s[s.len() - 9..].eq_ignore_ascii_case("remaining") {
        let trimmed = s[..s.len() - 9].trim_end_matches([':', ' ', '\t']);
        if !trimmed.is_empty() {
            s = trimmed;
        }
    }
    s.to_string()
}

fn normalize_reset(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || matches!(trimmed, "-" | "—" | "–")
        || trimmed.eq_ignore_ascii_case("none")
        || trimmed.eq_ignore_ascii_case("n/a")
    {
        return String::new();
    }
    trimmed.to_string()
}

fn split_group_and_limit(prefix: &str) -> (String, String) {
    let trimmed = prefix.trim();
    if let Some(m) = MULTI_SPACE_RE.find_iter(trimmed).last() {
        let group = trimmed[..m.start()].trim();
        let limit = trimmed[m.end()..].trim();
        if !group.is_empty() && !limit.is_empty() {
            return (group.to_string(), limit.to_string());
        }
    }
    if let Some(caps) = LIMIT_SUFFIX_RE.captures(trimmed) {
        let group = caps[1].trim();
        let limit = caps[2].trim();
        if !group.is_empty() && !limit.is_empty() {
            return (group.to_string(), limit.to_string());
        }
    }
    (trimmed.to_string(), "—".to_string())
}

fn parse_quota_cells(cells: &[String]) -> Option<QuotaRow> {
    let (pct_idx, remaining) = cells
        .iter()
        .enumerate()
        .find_map(|(i, c)| normalize_pct(c).map(|pct| (i, pct)))?;
    let (group, limit, reset_idx) = match pct_idx {
        1 => {
            let (g, l) = split_group_and_limit(&cells[0]);
            (g, normalize_limit(&l), 2)
        }
        2 => (
            cells[0].trim().to_string(),
            normalize_limit(&cells[1]),
            3,
        ),
        3 if cells[2].trim().eq_ignore_ascii_case("remaining") => (
            cells[0].trim().to_string(),
            normalize_limit(&cells[1]),
            4,
        ),
        _ => return None,
    };
    if group.is_empty() || limit.is_empty() {
        return None;
    }
    let reset = cells
        .get(reset_idx)
        .map(|s| normalize_reset(s))
        .unwrap_or_default();
    Some(QuotaRow {
        group,
        limit,
        remaining,
        reset,
    })
}

fn parse_quota_line(line: &str) -> Option<QuotaRow> {
    let trimmed = line
        .trim()
        .trim_start_matches(['-', '*', '•'])
        .trim();
    if trimmed.is_empty() {
        return None;
    }

    if trimmed.starts_with('|') && trimmed.ends_with('|') {
        let cells: Vec<String> = trimmed
            .trim_matches('|')
            .split('|')
            .map(|c| c.trim().to_string())
            .collect();
        if let Some(row) = parse_quota_cells(&cells) {
            return Some(row);
        }
    }

    if trimmed.contains('\t') {
        let cells: Vec<String> = trimmed.split('\t').map(|c| c.trim().to_string()).collect();
        if let Some(row) = parse_quota_cells(&cells) {
            return Some(row);
        }
    }

    let multi_cols: Vec<String> = MULTI_SPACE_RE
        .split(trimmed)
        .map(|c| c.trim().to_string())
        .collect();
    if multi_cols.len() >= 3
        && let Some(row) = parse_quota_cells(&multi_cols)
    {
        return Some(row);
    }

    if let Some(caps) = REMAINING_PCT_RE
        .captures(trimmed)
        .or_else(|| PCT_REMAINING_RE.captures(trimmed))
    {
        let remaining = normalize_pct(&caps[2])?;
        let (group, limit) = split_group_and_limit(&caps[1]);
        if !group.is_empty() && !limit.is_empty() {
            let reset = caps
                .get(3)
                .map(|m| normalize_reset(m.as_str()))
                .unwrap_or_default();
            return Some(QuotaRow {
                group,
                limit,
                remaining,
                reset,
            });
        }
    }

    let caps = QUOTA_FALLBACK_RE.captures(trimmed)?;
    let remaining = normalize_pct(&caps[3])?;
    let group = caps[1].trim().to_string();
    let limit = caps[2].trim().to_string();
    if group.is_empty() || limit.is_empty() {
        return None;
    }
    let reset = caps
        .get(4)
        .map(|m| normalize_reset(m.as_str()))
        .unwrap_or_default();
    Some(QuotaRow {
        group,
        limit,
        remaining,
        reset,
    })
}

pub fn parse_quota_report(text: &str) -> Option<Vec<QuotaRow>> {
    if text.trim().is_empty() {
        return None;
    }
    let mut rows = Vec::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if let Some(row) = parse_quota_line(line) {
            rows.push(row);
        }
    }
    if rows.is_empty() { None } else { Some(rows) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_official_quota_table() {
        let report = r#"Quota:
Gemini Pro  500 / day  84.5%  Resets in 3h
Claude  200 / day  100%  Resets tomorrow
"#;
        let rows = parse_quota_report(report).expect("quota rows");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].group, "Gemini Pro");
        assert_eq!(rows[0].remaining, "84.5%");
        assert_eq!(rows[1].reset, "Resets tomorrow");
    }

    #[test]
    fn parses_compact_remaining_quota_format_with_optional_reset() {
        let report = "\
Gemini Models Weekly Limit Remaining 78% 2026-12-13T05:43:44Z
Gemini Models Five Hour Limit Remaining 92% 2026-12-09T17:27:37Z
Claude and GPT models Weekly Limit Remaining 100%
Claude and GPT models Five Hour Limit Remaining 100%";

        let rows = parse_quota_report(report).expect("compact quota rows");
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].group, "Gemini Models");
        assert_eq!(rows[0].limit, "Weekly Limit");
        assert_eq!(rows[0].remaining, "78%");
        assert_eq!(rows[0].reset, "2026-12-13T05:43:44Z");

        assert_eq!(rows[1].group, "Gemini Models");
        assert_eq!(rows[1].limit, "Five Hour Limit");
        assert_eq!(rows[1].remaining, "92%");
        assert_eq!(rows[1].reset, "2026-12-09T17:27:37Z");

        assert_eq!(rows[2].group, "Claude and GPT models");
        assert_eq!(rows[2].limit, "Weekly Limit");
        assert_eq!(rows[2].remaining, "100%");
        assert_eq!(rows[2].reset, "");

        assert_eq!(rows[3].group, "Claude and GPT models");
        assert_eq!(rows[3].limit, "Five Hour Limit");
        assert_eq!(rows[3].remaining, "100%");
        assert_eq!(rows[3].reset, "");

        // Exact live tab-separated format from `agy --print /usage` (trailing "Remaining" in limit col + empty 4th col at 100%)
        let live_tabbed = "Gemini Models\tWeekly Limit Remaining\t77%\t2026-12-13T05:43:44Z\n\
Gemini Models\tFive Hour Limit Remaining\t87%\t2026-12-09T17:27:37Z\n\
Claude and GPT models\tWeekly Limit Remaining\t100%\t\n\
Claude and GPT models\tFive Hour Limit Remaining\t100%\t\n";
        let live_rows = parse_quota_report(live_tabbed).expect("live tabbed quota rows");
        assert_eq!(live_rows.len(), 4);
        assert_eq!(live_rows[0].group, "Gemini Models");
        assert_eq!(live_rows[0].limit, "Weekly Limit");
        assert_eq!(live_rows[0].remaining, "77%");
        assert_eq!(live_rows[0].reset, "2026-12-13T05:43:44Z");
        assert_eq!(live_rows[1].limit, "Five Hour Limit");
        assert_eq!(live_rows[1].remaining, "87%");
        assert_eq!(live_rows[2].group, "Claude and GPT models");
        assert_eq!(live_rows[2].limit, "Weekly Limit");
        assert_eq!(live_rows[2].remaining, "100%");
        assert_eq!(live_rows[2].reset, "");

        // Tab-separated variant with "Remaining XX%" in the percentage cell
        let tabbed = "Gemini Models\tWeekly Limit\tRemaining 78%\t2026-12-13T05:43:44Z\nClaude and GPT models\tWeekly Limit\tRemaining 100%\n";
        let t_rows = parse_quota_report(tabbed).expect("tabbed quota rows");
        assert_eq!(t_rows.len(), 2);
        assert_eq!(t_rows[0].remaining, "78%");
        assert_eq!(t_rows[1].remaining, "100%");
        assert_eq!(t_rows[1].reset, "");

        // Error messages must not falsely parse as quota rows
        assert_eq!(parse_quota_report("Not signed in"), None);
        assert_eq!(parse_quota_report("Error: request failed (500)"), None);
    }

    #[test]
    fn strips_ansi_escape_sequences() {
        assert_eq!(strip_vt_control_chars("\x1b[32mOK\x1b[0m"), "OK");
    }
}
