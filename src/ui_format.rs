use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use agent_client_protocol::schema::v1::{
    PlanEntryStatus, ToolCallContent, ToolCallStatus, ToolCallUpdate, ToolKind, UsageUpdate,
};
use tern_sdk::ui::Hunk;

use chrono::{DateTime, FixedOffset, NaiveDateTime, TimeZone, Utc};
use regex::Regex;

use crate::context_budget::format_compact_tokens;
use crate::model::{
    AgentPlan, MessageRole, ToolStep, TranscriptEntry, content_text, content_text_cow,
};
use crate::reports::QuotaRow;

const MAX_LCS_CELLS: usize = 250_000;

#[derive(Debug, Clone)]
pub struct DiffResult {
    pub hunks: Vec<Hunk>,
    pub added: usize,
    pub removed: usize,
}

#[derive(Debug)]
pub struct CachedToolDiff {
    pub content_idx: usize,
    pub rel_path: String,
    pub added: usize,
    pub removed: usize,
    pub hunks: Arc<Vec<Hunk>>,
}

#[derive(Debug)]
pub struct CachedToolRender {
    pub cwd: PathBuf,
    pub summary: ToolSummary,
    pub diffs: Vec<CachedToolDiff>,
    pub body_previews: Vec<String>,
    pub fallback_raw_input_json: Option<String>,
    pub call: Arc<ToolCallUpdate>,
}

#[derive(Debug, Clone)]
pub struct ToolSummary {
    pub name: Option<String>,
    pub title: String,
    pub intent: Option<String>,
    pub target: Option<String>,
    pub target_kind: Option<&'static str>,
    pub full_command: Option<String>,
    pub diff_meta: Option<String>,
    pub exit_code: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct ContextUsageSummary {
    pub percent: u64,
    pub used_label: String,
    pub size_label: String,
    pub summary: String,
}

#[derive(Debug, Clone)]
pub struct QuotaMeterRow {
    pub group: String,
    pub limit: String,
    pub remaining: String,
    pub reset: String,
    pub fraction: f64,
}

#[derive(Debug, Clone)]
pub struct QuotaSummary {
    pub rows: Vec<QuotaMeterRow>,
    pub tightest: QuotaMeterRow,
}

#[derive(Debug, Clone)]
pub struct SoonestQuotaReset {
    pub row: QuotaMeterRow,
    pub countdown: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PlanSummary {
    pub done: usize,
    pub total: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct ResponsiveLayout {
    pub compact_empty: bool,
    pub show_key_legend: bool,
    pub composer_max_lines: u32,
    pub approval_body_max_h: u32,
    pub autocomplete_max_lines: u32,
    pub picker_max_lines: u32,
}

impl ResponsiveLayout {
    pub fn compute(cols: u32, rows: u32) -> Self {
        Self {
            compact_empty: rows < 18 || cols < 64,
            show_key_legend: rows >= 14,
            composer_max_lines: if rows < 18 { 4 } else { 8 },
            approval_body_max_h: if rows < 24 { 10 } else { 18 },
            autocomplete_max_lines: if rows < 22 { 6 } else { 10 },
            picker_max_lines: if rows < 24 { 8 } else { 14 },
        }
    }
}

fn split_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut lines: Vec<&str> = text.split('\n').collect();
    if lines.len() > 1 && lines.last() == Some(&"") {
        lines.pop();
    }
    lines
}

#[derive(Clone, Copy)]
enum DiffOpKind {
    Context,
    Remove,
    Add,
}

struct DiffOp<'a> {
    kind: DiffOpKind,
    line: &'a str,
    old_line: usize,
    new_line: usize,
}

fn lcs_ops<'a>(
    old_body: &[&'a str],
    new_body: &[&'a str],
    old_offset: usize,
    new_offset: usize,
) -> Vec<DiffOp<'a>> {
    let m = old_body.len();
    let n = new_body.len();
    if m == 0 && n == 0 {
        return Vec::new();
    }
    if m.saturating_mul(n) > MAX_LCS_CELLS {
        let mut ops = Vec::with_capacity(m + n);
        for (i, line) in old_body.iter().enumerate() {
            ops.push(DiffOp {
                kind: DiffOpKind::Remove,
                line,
                old_line: old_offset + i + 1,
                new_line: new_offset + 1,
            });
        }
        for (j, line) in new_body.iter().enumerate() {
            ops.push(DiffOp {
                kind: DiffOpKind::Add,
                line,
                old_line: old_offset + m + 1,
                new_line: new_offset + j + 1,
            });
        }
        return ops;
    }

    let width = n + 1;
    let mut dp = vec![0u32; (m + 1) * width];
    for i in (0..m).rev() {
        for j in (0..n).rev() {
            dp[i * width + j] = if old_body[i] == new_body[j] {
                dp[(i + 1) * width + (j + 1)] + 1
            } else {
                dp[(i + 1) * width + j].max(dp[i * width + (j + 1)])
            };
        }
    }

    let mut ops = Vec::with_capacity(m + n);
    let (mut i, mut j) = (0, 0);
    while i < m && j < n {
        if old_body[i] == new_body[j] {
            ops.push(DiffOp {
                kind: DiffOpKind::Context,
                line: old_body[i],
                old_line: old_offset + i + 1,
                new_line: new_offset + j + 1,
            });
            i += 1;
            j += 1;
        } else if dp[(i + 1) * width + j] >= dp[i * width + (j + 1)] {
            ops.push(DiffOp {
                kind: DiffOpKind::Remove,
                line: old_body[i],
                old_line: old_offset + i + 1,
                new_line: new_offset + j + 1,
            });
            i += 1;
        } else {
            ops.push(DiffOp {
                kind: DiffOpKind::Add,
                line: new_body[j],
                old_line: old_offset + i + 1,
                new_line: new_offset + j + 1,
            });
            j += 1;
        }
    }
    while i < m {
        ops.push(DiffOp {
            kind: DiffOpKind::Remove,
            line: old_body[i],
            old_line: old_offset + i + 1,
            new_line: new_offset + j + 1,
        });
        i += 1;
    }
    while j < n {
        ops.push(DiffOp {
            kind: DiffOpKind::Add,
            line: new_body[j],
            old_line: old_offset + i + 1,
            new_line: new_offset + j + 1,
        });
        j += 1;
    }
    ops
}

pub fn count_diff_lines(old_text: &str, new_text: &str) -> (usize, usize) {
    if old_text == new_text {
        return (0, 0);
    }
    if old_text.is_empty() {
        return (split_lines(new_text).len(), 0);
    }
    if new_text.is_empty() {
        return (0, split_lines(old_text).len());
    }
    let old_lines = split_lines(old_text);
    let new_lines = split_lines(new_text);
    let mut prefix = 0;
    while prefix < old_lines.len()
        && prefix < new_lines.len()
        && old_lines[prefix] == new_lines[prefix]
    {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < old_lines.len() - prefix
        && suffix < new_lines.len() - prefix
        && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let m = old_lines.len() - prefix - suffix;
    let n = new_lines.len() - prefix - suffix;
    if m == 0 || n == 0 || m.saturating_mul(n) > MAX_LCS_CELLS {
        return (n, m);
    }
    let old_body = &old_lines[prefix..old_lines.len() - suffix];
    let new_body = &new_lines[prefix..new_lines.len() - suffix];
    let (short_body, long_body) = if m <= n {
        (old_body, new_body)
    } else {
        (new_body, old_body)
    };
    let mut dp = vec![0usize; short_body.len() + 1];
    for &long_line in long_body {
        let mut prev_diag = 0;
        for (j, &short_line) in short_body.iter().enumerate() {
            let idx = j + 1;
            let saved = dp[idx];
            if long_line == short_line {
                dp[idx] = prev_diag + 1;
            } else if dp[idx - 1] > dp[idx] {
                dp[idx] = dp[idx - 1];
            }
            prev_diag = saved;
        }
    }
    let lcs = dp[short_body.len()];
    (n - lcs, m - lcs)
}

pub fn build_unified_diff_hunks(old_text: &str, new_text: &str, context_lines: usize) -> DiffResult {
    let old_lines = split_lines(old_text);
    let new_lines = split_lines(new_text);
    let mut prefix = 0;
    while prefix < old_lines.len()
        && prefix < new_lines.len()
        && old_lines[prefix] == new_lines[prefix]
    {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < old_lines.len() - prefix
        && suffix < new_lines.len() - prefix
        && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let old_body = &old_lines[prefix..old_lines.len() - suffix];
    let new_body = &new_lines[prefix..new_lines.len() - suffix];
    let body_ops = lcs_ops(old_body, new_body, prefix, prefix);

    let mut added = 0;
    let mut removed = 0;
    let mut all_ops = Vec::with_capacity(prefix + body_ops.len() + suffix);
    for (i, line) in old_lines[..prefix].iter().enumerate() {
        all_ops.push(DiffOp {
            kind: DiffOpKind::Context,
            line,
            old_line: i + 1,
            new_line: i + 1,
        });
    }
    for op in body_ops {
        match op.kind {
            DiffOpKind::Add => added += 1,
            DiffOpKind::Remove => removed += 1,
            DiffOpKind::Context => {}
        }
        all_ops.push(op);
    }
    for s in 0..suffix {
        let old_idx = old_lines.len() - suffix + s;
        let new_idx = new_lines.len() - suffix + s;
        all_ops.push(DiffOp {
            kind: DiffOpKind::Context,
            line: old_lines[old_idx],
            old_line: old_idx + 1,
            new_line: new_idx + 1,
        });
    }

    let changed: Vec<usize> = all_ops
        .iter()
        .enumerate()
        .filter_map(|(i, op)| (!matches!(op.kind, DiffOpKind::Context)).then_some(i))
        .collect();
    if changed.is_empty() {
        return DiffResult {
            hunks: Vec::new(),
            added: 0,
            removed: 0,
        };
    }

    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for idx in changed {
        let start = idx.saturating_sub(context_lines);
        let end = (idx + context_lines).min(all_ops.len() - 1);
        if let Some(last) = ranges.last_mut()
            && start <= last.1 + 1
        {
            last.1 = last.1.max(end);
        } else {
            ranges.push((start, end));
        }
    }

    let hunks = ranges
        .into_iter()
        .map(|(start, end)| {
            let slice = &all_ops[start..=end];
            let first = &slice[0];
            let lines = slice
                .iter()
                .map(|op| {
                    let prefix_ch = match op.kind {
                        DiffOpKind::Add => '+',
                        DiffOpKind::Remove => '-',
                        DiffOpKind::Context => ' ',
                    };
                    format!("{prefix_ch}{}", op.line)
                })
                .collect();
            Hunk {
                old_start: Some(first.old_line as u64),
                new_start: Some(first.new_line as u64),
                lines,
            }
        })
        .collect();

    DiffResult {
        hunks,
        added,
        removed,
    }
}

pub fn format_path_label(file_path: &str, cwd: &Path) -> String {
    let p = Path::new(file_path);
    if !p.is_absolute() {
        return file_path.to_string();
    }
    match p.strip_prefix(cwd) {
        Ok(rel) if rel.as_os_str().is_empty() => ".".to_string(),
        Ok(rel) => rel.to_string_lossy().replace('\\', "/"),
        Err(_) => file_path.to_string(),
    }
}

pub fn format_compact_workspace_path(cwd: &Path, max_chars: usize) -> String {
    let raw = cwd.to_string_lossy().into_owned();
    let with_tilde = if let Some(home) = dirs::home_dir() {
        let home_str = home.to_string_lossy().trim_end_matches('/').to_string();
        if raw == home_str {
            "~".to_string()
        } else if let Some(rest) = raw.strip_prefix(&format!("{home_str}/")) {
            format!("~/{rest}")
        } else {
            raw
        }
    } else {
        raw
    };
    if with_tilde.chars().count() <= max_chars {
        return with_tilde;
    }
    let parts: Vec<&str> = with_tilde.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() <= 2 {
        return truncate_chars(&with_tilde, max_chars);
    }
    let prefix = if parts[0] == "~" { "~/" } else { "/" };
    let tail = parts[parts.len() - 2..].join("/");
    let compact = format!("{prefix}.../{tail}");
    if compact.chars().count() <= max_chars {
        return compact;
    }
    let leaf = parts.last().copied().unwrap_or(&tail);
    let shorter = format!("{prefix}.../{leaf}");
    if shorter.chars().count() <= max_chars {
        shorter
    } else {
        truncate_chars(leaf, max_chars)
    }
}

pub fn truncate_chars(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    let keep = max_chars.saturating_sub(3).max(1);
    let prefix: String = text.chars().take(keep).collect();
    format!("{}...", prefix.trim_end())
}

fn collapse_whitespace(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn compact_single_line(raw: &str, max_chars: usize) -> String {
    let single = collapse_whitespace(raw);
    truncate_chars(&single, max_chars)
}

pub fn summarize_thought_topic(raw: &str, max_chars: usize) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut latest_heading: Option<String> = None;
    for line in trimmed.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("**").and_then(|s| s.strip_suffix("**"))
            && rest.len() >= 2
            && !rest.contains('*')
        {
            latest_heading = Some(rest.trim().to_string());
        } else if t.starts_with('#') {
            let clean = t.trim_start_matches('#').trim();
            if clean.len() >= 2 {
                latest_heading = Some(clean.to_string());
            }
        }
    }
    let fallback = latest_heading.or_else(|| {
        trimmed.lines().find_map(|line| {
            let cleaned = line
                .trim()
                .trim_start_matches(['-', '*', '+', '>'])
                .trim();
            (!cleaned.is_empty()).then(|| cleaned.to_string())
        })
    })?;
    let clean: String = fallback
        .chars()
        .filter(|c| !matches!(c, '*' | '_' | '`' | '~' | '#'))
        .collect();
    let compact = compact_single_line(&clean, max_chars);
    (!compact.is_empty()).then_some(compact)
}

pub fn format_context_usage(usage: Option<&UsageUpdate>) -> Option<ContextUsageSummary> {
    let u = usage?;
    if u.size == 0 {
        return None;
    }
    let percent = (((u.used as f64 / u.size as f64) * 100.0).round() as u64).min(100);
    let used_label = format_compact_tokens(u.used);
    let size_label = format_compact_tokens(u.size);
    let summary = format!("{percent}% · {used_label}/{size_label}");
    Some(ContextUsageSummary {
        percent,
        used_label,
        size_label,
        summary,
    })
}

pub fn format_commas(n: u64) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

pub fn summarize_quota_rows(rows: Option<&[QuotaRow]>) -> Option<QuotaSummary> {
    let rows = rows?;
    if rows.is_empty() {
        return None;
    }
    let meter_rows: Vec<QuotaMeterRow> = rows
        .iter()
        .map(|row| {
            let pct_str = row.remaining.trim().trim_end_matches('%');
            let pct = pct_str.parse::<f64>().unwrap_or(0.0);
            let fraction = if pct.is_finite() {
                (pct / 100.0).clamp(0.0, 1.0)
            } else {
                0.0
            };
            QuotaMeterRow {
                group: row.group.clone(),
                limit: row.limit.clone(),
                remaining: row.remaining.clone(),
                reset: row.reset.clone(),
                fraction,
            }
        })
        .collect();
    let mut tightest = meter_rows[0].clone();
    for row in &meter_rows[1..] {
        if row.fraction < tightest.fraction {
            tightest = row.clone();
        }
    }
    Some(QuotaSummary {
        rows: meter_rows,
        tightest,
    })
}

static RESET_TS_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(\d{4}-\d{2}-\d{2})[ T](\d{2}:\d{2}(?::\d{2})?)(?:\s+([A-Za-z]+|[+-]\d{2}:?\d{2}))?$")
        .unwrap()
});

fn tz_offset_seconds(tz: &str) -> Option<i32> {
    match tz.to_ascii_uppercase().as_str() {
        "UTC" | "GMT" | "Z" => Some(0),
        "WIB" => Some(7 * 3600),
        "WITA" | "SGT" | "CST" | "HKT" | "AWST" => Some(8 * 3600),
        "WIT" | "JST" | "KST" => Some(9 * 3600),
        "PST" => Some(-8 * 3600),
        "PDT" => Some(-7 * 3600),
        "EST" => Some(-5 * 3600),
        "EDT" => Some(-4 * 3600),
        _ => {
            let clean = tz.replace(':', "");
            if clean.len() == 5 && (clean.starts_with('+') || clean.starts_with('-')) {
                let sign = if clean.starts_with('-') { -1 } else { 1 };
                let h: i32 = clean[1..3].parse().ok()?;
                let m: i32 = clean[3..5].parse().ok()?;
                Some(sign * (h * 3600 + m * 60))
            } else {
                None
            }
        }
    }
}

pub fn parse_quota_reset_timestamp(reset: &str) -> Option<i64> {
    let mut trimmed = reset.trim();
    for prefix in [
        "resets at ",
        "reset at ",
        "resets: ",
        "reset: ",
        "resets ",
        "reset ",
    ] {
        if trimmed.len() > prefix.len() && trimmed[..prefix.len()].eq_ignore_ascii_case(prefix) {
            trimmed = trimmed[prefix.len()..].trim();
            break;
        }
    }
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Some(dt.timestamp_millis());
    }
    let caps = RESET_TS_RE.captures(trimmed)?;
    let date = caps.get(1)?.as_str();
    let time_raw = caps.get(2)?.as_str();
    let time = if time_raw.len() == 5 {
        format!("{time_raw}:00")
    } else {
        time_raw.to_string()
    };
    let naive = NaiveDateTime::parse_from_str(&format!("{date} {time}"), "%Y-%m-%d %H:%M:%S").ok()?;
    if let Some(tz_m) = caps.get(3) {
        let secs = tz_offset_seconds(tz_m.as_str())?;
        let offset = FixedOffset::east_opt(secs)?;
        offset
            .from_local_datetime(&naive)
            .single()
            .map(|dt| dt.timestamp_millis())
    } else {
        Some(Utc.from_utc_datetime(&naive).timestamp_millis())
    }
}

pub fn format_quota_reset_countdown(reset: &str, now_ms: i64) -> Option<String> {
    let target_ms = parse_quota_reset_timestamp(reset)?;
    let diff_ms = target_ms - now_ms;
    if diff_ms <= 0 {
        return Some("now".to_string());
    }
    let total_minutes = ((diff_ms as f64 / 60_000.0).round() as i64).max(1);
    let days = total_minutes / (24 * 60);
    let hours = (total_minutes % (24 * 60)) / 60;
    let mins = total_minutes % 60;
    if days > 0 {
        Some(if hours > 0 {
            format!("in {days}d {hours}h")
        } else {
            format!("in {days}d")
        })
    } else if hours > 0 {
        Some(if mins > 0 {
            format!("in {hours}h {mins}m")
        } else {
            format!("in {hours}h")
        })
    } else {
        Some(format!("in {mins}m"))
    }
}

pub fn format_quota_reset_display(reset: &str, now_ms: i64) -> String {
    let trimmed = reset.trim();
    if trimmed.is_empty() {
        return "—".to_string();
    }
    if let Some(target_ms) = parse_quota_reset_timestamp(trimmed) {
        let cd = format_quota_reset_countdown(trimmed, now_ms).unwrap_or_default();
        let short_local = chrono::DateTime::from_timestamp_millis(target_ms)
            .map(|dt| dt.with_timezone(&chrono::Local).format("%m-%d %H:%M").to_string());
        return match (cd.is_empty(), short_local) {
            (false, Some(local)) => format!("{cd} ({local})"),
            (false, None) => cd,
            (true, Some(local)) => local,
            (true, None) => trimmed.to_string(),
        };
    }
    trimmed.to_string()
}

pub fn select_soonest_quota_reset(
    summary: &QuotaSummary,
    now_ms: i64,
) -> Option<SoonestQuotaReset> {
    let depleted_with_reset: Vec<&QuotaMeterRow> = summary
        .rows
        .iter()
        .filter(|r| r.fraction < 1.0 && !r.reset.trim().is_empty())
        .collect();
    let pool: Vec<&QuotaMeterRow> = if !depleted_with_reset.is_empty() {
        depleted_with_reset
    } else {
        summary
            .rows
            .iter()
            .filter(|r| !r.reset.trim().is_empty())
            .collect()
    };
    let mut best = *pool.first()?;
    let mut best_ms = parse_quota_reset_timestamp(&best.reset);
    for &cand in &pool[1..] {
        if let Some(ms) = parse_quota_reset_timestamp(&cand.reset)
            && best_ms.is_none_or(|b| ms < b)
        {
            best = cand;
            best_ms = Some(ms);
        }
    }
    Some(SoonestQuotaReset {
        row: best.clone(),
        countdown: format_quota_reset_countdown(&best.reset, now_ms),
    })
}

pub fn format_plan_summary(plan: Option<&AgentPlan>) -> Option<PlanSummary> {
    let p = plan?;
    if p.entries.is_empty() {
        return None;
    }
    let done = p
        .entries
        .iter()
        .filter(|e| e.status == PlanEntryStatus::Completed)
        .count();
    Some(PlanSummary {
        done,
        total: p.entries.len(),
    })
}

fn normalize_tool_name(call: &ToolCallUpdate) -> Option<String> {
    let raw = call
        .fields
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(name) = raw {
        let lower = name.to_ascii_lowercase();
        let mapped = match lower.as_str() {
            "execute" | "run_command" | "command_status" | "bash" | "shell" => "bash",
            "read" | "read_file" | "view_file" | "view_file_outline" | "view_code_item" => "read",
            "edit" | "edit_file" | "replace_file_content" | "multi_replace_file_content"
            | "apply_patch" => "edit",
            "write" | "write_file" | "write_to_file" => "write",
            "search" | "grep" | "grep_search" | "glob" | "find_by_name" | "codebase_search" => {
                "search"
            }
            "ls" | "list_dir" | "list_directory" => "ls",
            "fetch" | "web" | "search_web" | "web_search" | "read_url_content" | "fetch_url" => {
                "web"
            }
            "todo" | "task_boundary" => "todo",
            "task" | "invoke_subagent" => "task",
            _ => return Some(name.to_string()),
        };
        return Some(mapped.to_string());
    }
    match call.fields.kind {
        Some(ToolKind::Read) => Some("read".to_string()),
        Some(ToolKind::Edit) => Some("edit".to_string()),
        Some(ToolKind::Execute) => Some("bash".to_string()),
        Some(ToolKind::Search) => Some("search".to_string()),
        Some(ToolKind::Fetch) => Some("web".to_string()),
        Some(ToolKind::Delete) => Some("delete".to_string()),
        Some(ToolKind::Move) => Some("move".to_string()),
        _ => None,
    }
}

fn first_string_field<'a>(
    obj: Option<&'a serde_json::Map<String, serde_json::Value>>,
    keys: &[&str],
) -> Option<&'a str> {
    let obj = obj?;
    for key in keys {
        if let Some(s) = obj.get(*key).and_then(|v| v.as_str())
            && !s.trim().is_empty()
        {
            return Some(s.trim());
        }
    }
    None
}

fn default_tool_title(name: Option<&str>, target_kind: Option<&str>) -> String {
    match name {
        Some("bash") => "Run".to_string(),
        Some("read") => "Read".to_string(),
        Some("edit") => "Edit".to_string(),
        Some("write") => "Write".to_string(),
        Some("search") => "Search".to_string(),
        Some("ls") => "List".to_string(),
        Some("web") => "Fetch".to_string(),
        Some("delete") => "Delete".to_string(),
        Some("move") => "Move".to_string(),
        Some("todo") => "Plan".to_string(),
        Some("task") => "Task".to_string(),
        Some(other) if !other.trim().is_empty() => other.to_string(),
        _ => match target_kind {
            Some("command") => "Run".to_string(),
            Some("path") => "Read".to_string(),
            Some("query") => "Search".to_string(),
            _ => "Tool".to_string(),
        },
    }
}

fn strip_trailing_ellipsis(s: &str) -> Option<&str> {
    s.strip_suffix("...")
        .or_else(|| s.strip_suffix('…'))
        .map(str::trim_end)
}

fn strip_target_wrappers(s: &str) -> &str {
    let mut t = s.trim();
    if let Some(inner) = t.strip_prefix('`').and_then(|v| v.strip_suffix('`')) {
        t = inner.trim();
    }
    if let Some(rest) = t.strip_prefix("$ ") {
        t = rest.trim();
    }
    t
}

fn matches_target_text(candidate: &str, targets: &[String]) -> bool {
    let clean = strip_target_wrappers(candidate);
    if clean.is_empty() {
        return false;
    }
    let clean_prefix = strip_trailing_ellipsis(clean).filter(|p| p.chars().count() >= 8);
    for tgt in targets {
        if clean == tgt {
            return true;
        }
        if let Some(prefix) = clean_prefix
            && tgt.starts_with(prefix)
        {
            return true;
        }
        if let Some(tgt_prefix) = strip_trailing_ellipsis(tgt).filter(|p| p.chars().count() >= 8)
            && clean.starts_with(tgt_prefix)
        {
            return true;
        }
    }
    false
}

fn extract_verb_before_target(raw_title: &str, targets: &[String]) -> Option<String> {
    let mut words = 0usize;
    for (idx, ch) in raw_title.char_indices() {
        if !ch.is_whitespace() {
            continue;
        }
        words += 1;
        if words > 3 {
            break;
        }
        let prefix = raw_title[..idx].trim().trim_end_matches(':').trim();
        let rest = raw_title[idx..].trim();
        if !prefix.is_empty()
            && prefix.chars().count() <= 24
            && matches_target_text(rest, targets)
        {
            return Some(prefix.to_string());
        }
    }
    None
}

fn resolve_tool_title_and_intent(
    raw_title: Option<&str>,
    name: Option<&str>,
    target_kind: Option<&str>,
    raw_target: Option<&str>,
    formatted_target: Option<&str>,
) -> (String, Option<String>) {
    let fallback = default_tool_title(name, target_kind);
    let Some(raw) = raw_title
        .map(collapse_whitespace)
        .filter(|s| !s.is_empty())
    else {
        return (fallback, None);
    };

    let mut targets: Vec<String> = Vec::new();
    for candidate in [raw_target, formatted_target].into_iter().flatten() {
        let normalized = collapse_whitespace(candidate);
        if !normalized.is_empty() && !targets.contains(&normalized) {
            targets.push(normalized);
        }
    }

    if !targets.is_empty() {
        if matches_target_text(&raw, &targets) {
            return (fallback, None);
        }
        if let Some(verb) = extract_verb_before_target(&raw, &targets) {
            return (verb, None);
        }
    }

    let intent = (!raw.eq_ignore_ascii_case(&fallback)).then(|| raw.clone());
    (truncate_chars(&raw, 88), intent)
}

pub fn summarize_tool_call(call: &ToolCallUpdate, cwd: &Path) -> ToolSummary {
    let mut added = 0usize;
    let mut removed = 0usize;
    let mut has_diff = false;
    if let Some(contents) = &call.fields.content {
        for item in contents {
            if let ToolCallContent::Diff(diff) = item {
                has_diff = true;
                let (a, r) = count_diff_lines(
                    diff.old_text.as_deref().unwrap_or(""),
                    &diff.new_text,
                );
                added += a;
                removed += r;
            }
        }
    }
    summarize_tool_call_with_diff(call, cwd, has_diff, added, removed)
}

fn summarize_tool_call_with_diff(
    call: &ToolCallUpdate,
    cwd: &Path,
    has_diff: bool,
    added: usize,
    removed: usize,
) -> ToolSummary {
    let name = normalize_tool_name(call);
    let raw_input_obj = call.fields.raw_input.as_ref().and_then(|v| v.as_object());
    let raw_output_obj = call.fields.raw_output.as_ref().and_then(|v| v.as_object());

    let command_str = first_string_field(raw_input_obj, &["CommandLine", "command", "cmd"]);
    let path_str = first_string_field(
        raw_input_obj,
        &[
            "Path",
            "path",
            "TargetFile",
            "file_path",
            "AbsolutePath",
            "SearchPath",
            "DirectoryPath",
        ],
    )
    .or_else(|| {
        call.fields
            .locations
            .as_ref()
            .and_then(|locs| locs.first())
            .and_then(|l| l.path.to_str())
    });
    let query_str = first_string_field(raw_input_obj, &["Query", "query", "Pattern", "pattern"]);

    let (target, target_kind, raw_target, full_command) = if let Some(cmd) = command_str {
        (
            Some(compact_single_line(cmd, 84)),
            Some("command"),
            Some(cmd),
            Some(cmd.to_string()),
        )
    } else if let Some(p) = path_str {
        (Some(format_path_label(p, cwd)), Some("path"), Some(p), None)
    } else if let Some(q) = query_str {
        (
            Some(compact_single_line(q, 72)),
            Some("query"),
            Some(q),
            None,
        )
    } else {
        (None, None, None, None)
    };

    let diff_meta = if has_diff && (added > 0 || removed > 0) {
        Some(format!("+{added} \u{2212}{removed}"))
    } else {
        None
    };

    let exit_code = raw_output_obj
        .and_then(|o| o.get("exitCode").or_else(|| o.get("exit_code")).or_else(|| o.get("code")))
        .and_then(|v| v.as_i64());

    let (title, intent) = resolve_tool_title_and_intent(
        call.fields.title.as_deref(),
        name.as_deref(),
        target_kind,
        raw_target,
        target.as_deref(),
    );

    ToolSummary {
        name,
        title,
        intent,
        target,
        target_kind,
        full_command,
        diff_meta,
        exit_code,
    }
}

pub fn build_cached_tool_render(step: &ToolStep, cwd: &Path) -> CachedToolRender {
    let mut diffs = Vec::new();
    let mut total_added = 0usize;
    let mut total_removed = 0usize;
    let mut has_diff = false;

    if let Some(contents) = &step.call.fields.content {
        for (idx, item) in contents.iter().enumerate() {
            if let ToolCallContent::Diff(d) = item {
                has_diff = true;
                let rel_path = format_path_label(&d.path.to_string_lossy(), cwd);
                let result = build_unified_diff_hunks(
                    d.old_text.as_deref().unwrap_or(""),
                    &d.new_text,
                    3,
                );
                total_added += result.added;
                total_removed += result.removed;
                if !result.hunks.is_empty() {
                    diffs.push(CachedToolDiff {
                        content_idx: idx,
                        rel_path,
                        added: result.added,
                        removed: result.removed,
                        hunks: Arc::new(result.hunks),
                    });
                }
            }
        }
    }

    let summary = summarize_tool_call_with_diff(
        &step.call,
        cwd,
        has_diff,
        total_added,
        total_removed,
    );

    let body_previews: Vec<String> = format_tool_body_text(step)
        .into_iter()
        .map(|text| {
            let mut lines = text.lines();
            let first_16: Vec<&str> = lines.by_ref().take(16).collect();
            let extra = lines.count();
            if extra > 0 {
                format!("{}\n... ({extra} more lines)", first_16.join("\n"))
            } else {
                text
            }
        })
        .collect();

    let command_shown_in_header = summary
        .full_command
        .as_deref()
        .is_some_and(|cmd| !cmd.contains('\n') && summary.target.as_deref() == Some(cmd.trim()));
    let has_command_body = summary.full_command.is_some() && !command_shown_in_header;

    let fallback_raw_input_json = if !has_command_body
        && diffs.is_empty()
        && body_previews.is_empty()
        && !command_shown_in_header
    {
        step.call
            .fields
            .raw_input
            .as_ref()
            .and_then(|raw_in| serde_json::to_string_pretty(raw_in).ok())
    } else {
        None
    };

    CachedToolRender {
        cwd: cwd.to_path_buf(),
        summary,
        diffs,
        body_previews,
        fallback_raw_input_json,
        call: Arc::new(step.call.clone()),
    }
}

pub fn format_duration_ms(ms: u64) -> String {
    if ms < 1_000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1_000.0)
    } else {
        let secs = ms / 1_000;
        format!("{}m{}s", secs / 60, secs % 60)
    }
}

/// Transcript display partitioning: collapses settled consecutive work runs (thoughts + settled
/// non-diff tools) between messages into compact collapsible OMP `WorkGroup` rows.
#[derive(Debug)]
pub enum TranscriptDisplayItem {
    Entry {
        visible_index: usize,
    },
    WorkGroup {
        group_id: String,
        summary: String,
        expanded: bool,
        member_indices: Vec<usize>,
    },
}

fn is_settled_work_entry(entry: &TranscriptEntry, working: bool, is_tail: bool) -> bool {
    match entry {
        TranscriptEntry::Thought(t) => !(working && is_tail && t.ended_at.is_none()),
        TranscriptEntry::Tool(step) => {
            let status = step.call.fields.status;
            if !matches!(
                status,
                Some(ToolCallStatus::Completed) | Some(ToolCallStatus::Failed)
            ) {
                return false;
            }
            if status == Some(ToolCallStatus::Failed) {
                return false;
            }
            // Keep diff-producing edits visible directly in the transcript.
            let has_diff = step
                .call
                .fields
                .content
                .as_ref()
                .is_some_and(|items| items.iter().any(|c| matches!(c, ToolCallContent::Diff(_))));
            !has_diff
        }
        _ => false,
    }
}

fn format_work_group_summary(entries: &[TranscriptEntry], indices: &[usize]) -> String {
    let mut thoughts = 0usize;
    let mut tools = 0usize;
    for &idx in indices {
        match &entries[idx] {
            TranscriptEntry::Thought(_) => thoughts += 1,
            TranscriptEntry::Tool(_) => tools += 1,
            _ => {}
        }
    }
    let mut parts = Vec::new();
    if thoughts > 0 {
        parts.push(if thoughts == 1 {
            "1 thought".to_string()
        } else {
            format!("{thoughts} thoughts")
        });
    }
    if tools > 0 {
        parts.push(if tools == 1 {
            "1 tool call".to_string()
        } else {
            format!("{tools} tool calls")
        });
    }
    parts.join(" · ")
}

pub fn partition_transcript_display_items(
    visible_entries: &[TranscriptEntry],
    working: bool,
    work_group_overrides: &HashMap<String, bool>,
) -> Vec<TranscriptDisplayItem> {
    let len = visible_entries.len();
    let mut out = Vec::new();
    let mut i = 0;

    while i < len {
        // Only fold work entries that are NOT still at the trailing live frontier while working.
        let mut run = Vec::new();
        while i < len {
            let is_tail = i + 1 == len;
            let followed_by_reply = i + 1 < len
                && matches!(
                    visible_entries[i + 1],
                    TranscriptEntry::Message(_) | TranscriptEntry::Notice(_)
                );
            if is_settled_work_entry(&visible_entries[i], working, is_tail)
                && (!working || !is_tail || followed_by_reply)
            {
                run.push(i);
                i += 1;
            } else {
                break;
            }
        }

        if run.len() >= 2 && (!working || i < len) {
            let group_id = format!("wg-{}", visible_entries[run[0]].id());
            let expanded = work_group_overrides.get(&group_id).copied().unwrap_or(false);
            let summary = format_work_group_summary(visible_entries, &run);
            out.push(TranscriptDisplayItem::WorkGroup {
                group_id,
                summary,
                expanded,
                member_indices: run,
            });
            continue;
        }

        for idx in run {
            out.push(TranscriptDisplayItem::Entry { visible_index: idx });
        }
        if i < len {
            out.push(TranscriptDisplayItem::Entry { visible_index: i });
            i += 1;
        }
    }
    out
}

#[derive(Debug, Clone)]
pub struct TranscriptFindMatch {
    pub entry_id: String,
    pub kind_label: &'static str,
    pub snippet: String,
}

fn find_ascii_case_insensitive(haystack: &str, lower_needle: &str) -> Option<usize> {
    let n = lower_needle.as_bytes();
    let h = haystack.as_bytes();
    if n.is_empty() {
        return Some(0);
    }
    if n.len() > h.len() {
        return None;
    }
    let first_lower = n[0];
    let first_upper = first_lower.to_ascii_uppercase();
    let last_start = h.len() - n.len();
    let mut i = 0;
    while i <= last_start {
        let b = h[i];
        if (b == first_lower || b == first_upper)
            && h[i + 1..i + n.len()]
                .iter()
                .zip(&n[1..])
                .all(|(&hb, &nb)| hb.to_ascii_lowercase() == nb)
            && haystack.is_char_boundary(i)
        {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn build_find_snippet(haystack: &str, pos: usize) -> String {
    let start = haystack[..pos]
        .char_indices()
        .rev()
        .nth(24)
        .map(|(i, _)| i)
        .unwrap_or(0);
    compact_single_line(&haystack[start..], 96)
}

pub fn search_transcript(
    entries: &[TranscriptEntry],
    query: &str,
    limit: usize,
) -> Vec<TranscriptFindMatch> {
    let needle = query.trim().to_ascii_lowercase();
    if needle.is_empty() || limit == 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for entry in entries {
        let matched: Option<(&'static str, String)> = match entry {
            TranscriptEntry::Message(m) => {
                find_ascii_case_insensitive(&m.text, &needle).map(|pos| {
                    let kind = if m.role == MessageRole::User {
                        "You"
                    } else {
                        "Antigravity"
                    };
                    (kind, build_find_snippet(&m.text, pos))
                })
            }
            TranscriptEntry::Thought(t) => find_ascii_case_insensitive(&t.text, &needle)
                .map(|pos| ("Thought", build_find_snippet(&t.text, pos))),
            TranscriptEntry::Notice(n) => find_ascii_case_insensitive(&n.text, &needle)
                .map(|pos| ("Notice", build_find_snippet(&n.text, pos))),
            TranscriptEntry::Compaction(c) => find_ascii_case_insensitive(&c.text, &needle)
                .map(|pos| ("Compaction", build_find_snippet(&c.text, pos))),
            TranscriptEntry::Plan(p) => {
                let mut found = None;
                for item in &p.entries {
                    if let Some(pos) = find_ascii_case_insensitive(&item.content, &needle) {
                        found = Some(("Plan", build_find_snippet(&item.content, pos)));
                        break;
                    }
                }
                if found.is_none() && p.entries.len() > 1 {
                    let joined = p
                        .entries
                        .iter()
                        .map(|e| e.content.as_str())
                        .collect::<Vec<_>>()
                        .join(" · ");
                    found = find_ascii_case_insensitive(&joined, &needle)
                        .map(|pos| ("Plan", build_find_snippet(&joined, pos)));
                }
                found
            }
            TranscriptEntry::Tool(step) => {
                let mut found: Option<String> = None;
                if let Some(title) = step.call.fields.title.as_deref()
                    && let Some(pos) = find_ascii_case_insensitive(title, &needle)
                {
                    found = Some(build_find_snippet(title, pos));
                }
                if found.is_none()
                    && let Some(contents) = &step.call.fields.content
                {
                    for c in contents {
                        match c {
                            ToolCallContent::Content(block) => {
                                let text: Cow<'_, str> = content_text_cow(&block.content);
                                if let Some(pos) = find_ascii_case_insensitive(&text, &needle) {
                                    found = Some(build_find_snippet(&text, pos));
                                    break;
                                }
                            }
                            ToolCallContent::Diff(d) => {
                                let path_str = d.path.to_string_lossy();
                                if let Some(pos) = find_ascii_case_insensitive(&path_str, &needle) {
                                    found = Some(build_find_snippet(&path_str, pos));
                                    break;
                                }
                                if let Some(pos) =
                                    find_ascii_case_insensitive(&d.new_text, &needle)
                                {
                                    found = Some(build_find_snippet(&d.new_text, pos));
                                    break;
                                }
                            }
                            _ => {}
                        }
                    }
                }
                found.map(|snippet| ("Tool", snippet))
            }
        };
        if let Some((kind_label, snippet)) = matched {
            out.push(TranscriptFindMatch {
                entry_id: entry.id().to_string(),
                kind_label,
                snippet,
            });
            if out.len() >= limit {
                break;
            }
        }
    }
    out
}

pub fn export_transcript_markdown(entries: &[TranscriptEntry], session_id: &str) -> String {
    let mut out = format!("# Antigravity Session `{session_id}`\n\n");
    for entry in entries {
        match entry {
            TranscriptEntry::Message(m) => {
                let heading = if m.role == MessageRole::User {
                    "## You"
                } else {
                    "## Antigravity"
                };
                out.push_str(heading);
                out.push_str("\n\n");
                out.push_str(&m.text);
                out.push_str("\n\n");
            }
            TranscriptEntry::Thought(t) => {
                out.push_str("<details><summary>Thought</summary>\n\n");
                out.push_str(&t.text);
                out.push_str("\n\n</details>\n\n");
            }
            TranscriptEntry::Tool(step) => {
                let title = step.call.fields.title.as_deref().unwrap_or("Tool");
                out.push_str(&format!("- **Tool**: `{title}`\n"));
            }
            TranscriptEntry::Notice(n) => {
                out.push_str(&format!("> {}\n\n", n.text));
            }
            TranscriptEntry::Plan(p) => {
                out.push_str("### Plan\n");
                for item in &p.entries {
                    let mark = match item.status {
                        PlanEntryStatus::Completed => "x",
                        PlanEntryStatus::InProgress => "~",
                        _ => " ",
                    };
                    out.push_str(&format!("- [{mark}] {}\n", item.content));
                }
                out.push('\n');
            }
            TranscriptEntry::Compaction(c) => {
                out.push_str(&format!("> Context compacted: {}\n\n", c.text));
            }
        }
    }
    out
}

pub fn export_transcript_json(entries: &[TranscriptEntry], session_id: &str) -> String {
    let items: Vec<serde_json::Value> = entries
        .iter()
        .map(|entry| match entry {
            TranscriptEntry::Message(m) => serde_json::json!({
                "type": "message",
                "id": m.id,
                "role": if m.role == MessageRole::User { "user" } else { "agent" },
                "text": m.text,
                "time": m.time,
            }),
            TranscriptEntry::Thought(t) => serde_json::json!({
                "type": "thought",
                "id": t.id,
                "text": t.text,
            }),
            TranscriptEntry::Tool(s) => serde_json::json!({
                "type": "tool",
                "id": s.id,
                "toolCallId": s.call.tool_call_id,
                "title": s.call.fields.title,
                "status": s.call.fields.status,
            }),
            TranscriptEntry::Notice(n) => serde_json::json!({
                "type": "notice",
                "id": n.id,
                "text": n.text,
                "error": n.error,
            }),
            TranscriptEntry::Plan(p) => serde_json::json!({
                "type": "plan",
                "id": p.id,
                "entries": p.entries,
            }),
            TranscriptEntry::Compaction(c) => serde_json::json!({
                "type": "compaction",
                "id": c.id,
                "text": c.text,
            }),
        })
        .collect();
    serde_json::to_string_pretty(&serde_json::json!({
        "sessionId": session_id,
        "entries": items,
    }))
    .unwrap_or_else(|_| "{}".to_string())
}

pub fn format_tool_body_text(step: &ToolStep) -> Vec<String> {
    let mut blocks = Vec::new();
    if let Some(contents) = &step.call.fields.content {
        for item in contents {
            match item {
                ToolCallContent::Content(c) => {
                    let text = content_text(&c.content);
                    if !text.trim().is_empty() {
                        blocks.push(text);
                    }
                }
                ToolCallContent::Terminal(t) => {
                    blocks.push(format!("Terminal: {}", t.terminal_id));
                }
                ToolCallContent::Diff(_) => {}
                _ => {}
            }
        }
    }
    if blocks.is_empty()
        && let Some(raw_output) = &step.call.fields.raw_output
    {
        if let Some(s) = raw_output.as_str() {
            if !s.trim().is_empty() {
                blocks.push(s.to_string());
            }
        } else if let Some(obj) = raw_output.as_object() {
            for key in ["stdout", "output", "text", "content", "stderr", "error"] {
                if let Some(s) = obj.get(key).and_then(|v| v.as_str())
                    && !s.trim().is_empty()
                {
                    blocks.push(s.to_string());
                }
            }
        }
    }
    blocks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_unified_diff_hunks_and_counts() {
        let old = "a\nb\nc\nd\n";
        let new = "a\nB\nc\nd\ne\n";
        let res = build_unified_diff_hunks(old, new, 1);
        assert_eq!(res.added, 2);
        assert_eq!(res.removed, 1);
        assert!(!res.hunks.is_empty());
        assert_eq!(count_diff_lines(old, new), (2, 1));
    }

    #[test]
    fn formats_context_usage() {
        let u = UsageUpdate::new(120_000, 1_000_000);
        let summary = format_context_usage(Some(&u)).expect("summary");
        assert_eq!(summary.percent, 12);
        assert_eq!(summary.size_label, "1.0M");
        assert_eq!(summary.summary, "12% · 120K/1.0M");
    }

    #[test]
    fn deduplicates_long_command_and_path_titles() {
        use agent_client_protocol::schema::v1::{ToolCallId, ToolCallUpdateFields};

        let cwd = Path::new("/Users/gongyanyu/Repositories/my/agyx");

        // Long command (> 84 chars) where title equals the full command.
        let long_cmd = "wechatide -c agy automation_runtime_info --project /Users/gongyanyu/Repositories/work/miniprogram-app --verbose";
        let cmd_call = ToolCallUpdate::new(
            ToolCallId::new("tc-long"),
            ToolCallUpdateFields::new()
                .name("run_command")
                .title(long_cmd)
                .raw_input(serde_json::json!({ "CommandLine": long_cmd })),
        );
        let s = summarize_tool_call(&cmd_call, cwd);
        assert_eq!(s.title, "Run");
        assert_eq!(s.intent, None);
        assert_eq!(s.target_kind, Some("command"));
        assert_eq!(s.full_command.as_deref(), Some(long_cmd));
        assert!(s.target.as_deref().unwrap().starts_with("wechatide -c agy"));

        // Backend-truncated title with ellipsis still deduplicates against full CommandLine.
        let trunc_call = ToolCallUpdate::new(
            ToolCallId::new("tc-trunc"),
            ToolCallUpdateFields::new()
                .name("run_command")
                .title("wechatide -c agy automation_runtime_info --project /Users/gongyanyu/Repositories/work...")
                .raw_input(serde_json::json!({ "CommandLine": long_cmd })),
        );
        let s_trunc = summarize_tool_call(&trunc_call, cwd);
        assert_eq!(s_trunc.title, "Run");
        assert_eq!(s_trunc.intent, None);

        // Multi-line command with extra whitespace matches collapsed title.
        let multiline_cmd = "git status\n  --short\n  --branch";
        let ml_call = ToolCallUpdate::new(
            ToolCallId::new("tc-ml"),
            ToolCallUpdateFields::new()
                .name("run_command")
                .title("$ git status --short --branch")
                .raw_input(serde_json::json!({ "CommandLine": multiline_cmd })),
        );
        assert_eq!(summarize_tool_call(&ml_call, cwd).title, "Run");

        // Verb-prefixed path title extracts the verb without duplicating the path.
        let abs_path = "/Users/gongyanyu/Repositories/my/agyx/src/ui_format.rs";
        let path_call = ToolCallUpdate::new(
            ToolCallId::new("tc-read"),
            ToolCallUpdateFields::new()
                .name("read_file")
                .title(format!("Read {abs_path}"))
                .raw_input(serde_json::json!({ "Path": abs_path })),
        );
        let s_read = summarize_tool_call(&path_call, cwd);
        assert_eq!(s_read.title, "Read");
        assert_eq!(s_read.target.as_deref(), Some("src/ui_format.rs"));
        assert_eq!(s_read.intent, None);

        // Long query (> 72 chars) duplicating title collapses to Search.
        let long_query = "summarize_tool_call resolve_tool_title_and_intent deduplicates_long_command_and_path_titles extra terms";
        let query_call = ToolCallUpdate::new(
            ToolCallId::new("tc-query"),
            ToolCallUpdateFields::new()
                .name("grep_search")
                .title(long_query)
                .raw_input(serde_json::json!({ "Query": long_query })),
        );
        let s_query = summarize_tool_call(&query_call, cwd);
        assert_eq!(s_query.title, "Search");
        assert_eq!(s_query.intent, None);

        // Genuine descriptive title is preserved and exposed as intent for tooltips.
        let desc_call = ToolCallUpdate::new(
            ToolCallId::new("tc-desc"),
            ToolCallUpdateFields::new()
                .name("run_command")
                .title("Check automation runtime info")
                .raw_input(serde_json::json!({ "CommandLine": long_cmd })),
        );
        let s_desc = summarize_tool_call(&desc_call, cwd);
        assert_eq!(s_desc.title, "Check automation runtime info");
        assert_eq!(s_desc.intent.as_deref(), Some("Check automation runtime info"));
    }

    #[test]
    fn search_transcript_matches_case_insensitively_across_unicode_and_tools() {
        use crate::model::{ChatMessage, ToolStepCache};
        use agent_client_protocol::schema::v1::{
            Diff, ToolCallId, ToolCallUpdateFields,
        };

        let entries = vec![
            TranscriptEntry::Message(ChatMessage {
                id: "m1".into(),
                role: MessageRole::User,
                message_id: None,
                text: "你好 MemoryLeakDetector in Rust".into(),
                time: None,
                images: Vec::new(),
            }),
            TranscriptEntry::Tool(Box::new(ToolStep {
                id: "t1".into(),
                call: ToolCallUpdate::new(
                    ToolCallId::new("tc-1"),
                    ToolCallUpdateFields::new()
                        .title("Edit file")
                        .content(vec![ToolCallContent::Diff(
                            Diff::new("src/App.rs", "fn FixMemoryLeak() {}\n")
                                .old_text("fn old() {}\n"),
                        )]),
                ),
                approved: None,
                started_at: None,
                ended_at: None,
                cache: ToolStepCache::default(),
            })),
        ];

        let hits = search_transcript(&entries, "memoryleak", 10);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].entry_id, "m1");
        assert_eq!(hits[0].kind_label, "You");
        assert_eq!(hits[1].entry_id, "t1");
        assert_eq!(hits[1].kind_label, "Tool");
        assert!(hits[1].snippet.contains("FixMemoryLeak"));
    }
}
