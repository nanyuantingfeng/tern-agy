use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

use agent_client_protocol::schema::v1::UsageUpdate;

use crate::files::LoadedImageAttachment;

pub const DEFAULT_EMBEDDED_RESOURCE_BYTES: u64 = 64 * 1024;
pub const DEFAULT_DIR_ESTIMATE_BYTES: u64 = 1_536;
pub const ESTIMATED_TOKENS_PER_IMAGE: u64 = 1_200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DraftBudgetLevel {
    Ok,
    Warn,
    Tight,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachmentKind {
    File,
    Dir,
    Image,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentSizeEntry {
    pub path: String,
    pub kind: AttachmentKind,
    pub bytes: u64,
    pub estimated_tokens: u64,
    pub capped: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftContextBudget {
    pub draft_tokens: u64,
    pub attachment_tokens: u64,
    pub total_estimated_tokens: u64,
    pub remaining_tokens: Option<u64>,
    pub percent_of_remaining: Option<u64>,
    pub level: DraftBudgetLevel,
    pub entries: Vec<AttachmentSizeEntry>,
}

/// Estimate UTF-8 token count coarsely (~4 bytes per token) for pre-send display.
pub fn estimate_text_tokens(text: &str) -> u64 {
    let bytes = text.len() as u64;
    if bytes == 0 {
        0
    } else {
        bytes.div_ceil(4).max(1)
    }
}

/// Format token quantities compactly (e.g. `850`, `2.4K`, `12K`, `1.0M`).
pub fn format_compact_tokens(tokens: u64) -> String {
    if tokens < 1_000 {
        return tokens.to_string();
    }
    if tokens >= 1_000_000 {
        let m = tokens as f64 / 1_000_000.0;
        if m >= 10.0 {
            return format!("{}M", m.round() as u64);
        }
        return format!("{m:.1}M");
    }
    let k = tokens as f64 / 1_000.0;
    if k >= 10.0 {
        format!("{}K", k.round() as u64)
    } else {
        let formatted = format!("{k:.1}");
        format!("{}K", formatted.trim_end_matches(".0"))
    }
}

pub struct DraftBudgetInput<'a> {
    pub draft_text: &'a str,
    pub attached_files: &'a [String],
    pub attached_dirs: &'a [String],
    pub attached_images: &'a [LoadedImageAttachment],
    pub file_sizes: &'a HashMap<String, u64>,
    pub usage: Option<&'a UsageUpdate>,
}

/// Estimate pre-send draft + attachment context weight against reported ACP remaining window.
pub fn compute_draft_context_budget(input: DraftBudgetInput<'_>) -> DraftContextBudget {
    let draft_tokens = estimate_text_tokens(input.draft_text);
    let mut entries = Vec::with_capacity(
        input.attached_files.len() + input.attached_dirs.len() + input.attached_images.len(),
    );
    let mut attachment_tokens = 0u64;

    for file in input.attached_files {
        let raw_bytes = input.file_sizes.get(file).copied();
        let capped = raw_bytes.is_some_and(|b| b > DEFAULT_EMBEDDED_RESOURCE_BYTES);
        let effective_bytes = raw_bytes
            .map(|b| b.min(DEFAULT_EMBEDDED_RESOURCE_BYTES))
            .unwrap_or(0);
        let tokens = if effective_bytes > 0 {
            effective_bytes.div_ceil(4).max(1)
        } else {
            16
        };
        entries.push(AttachmentSizeEntry {
            path: file.clone(),
            kind: AttachmentKind::File,
            bytes: raw_bytes.unwrap_or(0),
            estimated_tokens: tokens,
            capped,
        });
        attachment_tokens = attachment_tokens.saturating_add(tokens);
    }

    for dir in input.attached_dirs {
        let tokens = DEFAULT_DIR_ESTIMATE_BYTES.div_ceil(4);
        entries.push(AttachmentSizeEntry {
            path: dir.clone(),
            kind: AttachmentKind::Dir,
            bytes: DEFAULT_DIR_ESTIMATE_BYTES,
            estimated_tokens: tokens,
            capped: false,
        });
        attachment_tokens = attachment_tokens.saturating_add(tokens);
    }

    for image in input.attached_images {
        entries.push(AttachmentSizeEntry {
            path: image.path.clone(),
            kind: AttachmentKind::Image,
            bytes: image.size,
            estimated_tokens: ESTIMATED_TOKENS_PER_IMAGE,
            capped: false,
        });
        attachment_tokens = attachment_tokens.saturating_add(ESTIMATED_TOKENS_PER_IMAGE);
    }

    let total_estimated_tokens = draft_tokens.saturating_add(attachment_tokens);
    let remaining_tokens = input
        .usage
        .filter(|u| u.size > 0)
        .map(|u| u.size.saturating_sub(u.used));
    let percent_of_remaining = remaining_tokens.map(|remaining| {
        if remaining == 0 {
            if total_estimated_tokens > 0 {
                100
            } else {
                0
            }
        } else {
            ((total_estimated_tokens as f64 / remaining as f64) * 100.0).round() as u64
        }
    });

    let level = if let Some(pct) = percent_of_remaining {
        if pct >= 80 {
            DraftBudgetLevel::Tight
        } else if pct >= 40 {
            DraftBudgetLevel::Warn
        } else {
            DraftBudgetLevel::Ok
        }
    } else if total_estimated_tokens >= 24_000 {
        DraftBudgetLevel::Tight
    } else if total_estimated_tokens >= 10_000 {
        DraftBudgetLevel::Warn
    } else {
        DraftBudgetLevel::Ok
    };

    DraftContextBudget {
        draft_tokens,
        attachment_tokens,
        total_estimated_tokens,
        remaining_tokens,
        percent_of_remaining,
        level,
        entries,
    }
}

const MAX_ATTACHMENT_SIZE_CACHE_ENTRIES: usize = 512;

/// Synchronously accessed cache of attachment file byte sizes populated by background tasks.
#[derive(Debug, Default)]
pub struct AttachmentSizeCache {
    sizes: HashMap<String, u64>,
    order: VecDeque<String>,
    in_flight: HashSet<String>,
}

impl AttachmentSizeCache {
    pub fn snapshot(&self) -> &HashMap<String, u64> {
        &self.sizes
    }

    /// Returns `(file_path, abs_path)` pairs that need background `stat` resolution.
    pub fn take_missing(&mut self, cwd: &Path, file_paths: &[String]) -> Vec<(String, PathBuf)> {
        let mut needed = Vec::new();
        for file_path in file_paths {
            if self.sizes.contains_key(file_path) || self.in_flight.contains(file_path) {
                continue;
            }
            self.in_flight.insert(file_path.clone());
            let candidate = Path::new(file_path);
            let abs = if candidate.is_absolute() {
                candidate.to_path_buf()
            } else {
                cwd.join(candidate)
            };
            needed.push((file_path.clone(), abs));
        }
        needed
    }

    pub fn record(&mut self, file_path: String, size: u64) {
        self.in_flight.remove(&file_path);
        if self.sizes.insert(file_path.clone(), size).is_none() {
            self.order.push_back(file_path);
            while self.sizes.len() > MAX_ATTACHMENT_SIZE_CACHE_ENTRIES {
                let Some(oldest) = self.order.pop_front() else {
                    break;
                };
                self.sizes.remove(&oldest);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimates_tokens_and_formats_compactly() {
        assert_eq!(estimate_text_tokens(""), 0);
        assert_eq!(estimate_text_tokens("hi"), 1);
        assert_eq!(estimate_text_tokens("12345678"), 2);
        assert_eq!(format_compact_tokens(850), "850");
        assert_eq!(format_compact_tokens(2_400), "2.4K");
        assert_eq!(format_compact_tokens(12_000), "12K");
        assert_eq!(format_compact_tokens(1_000_000), "1.0M");
    }

    #[test]
    fn computes_budget_levels_with_and_without_usage() {
        let mut sizes = HashMap::new();
        sizes.insert("a.rs".to_string(), 80_000);
        let usage = UsageUpdate::new(90_000, 100_000);
        let budget = compute_draft_context_budget(DraftBudgetInput {
            draft_text: "hello world",
            attached_files: &["a.rs".to_string()],
            attached_dirs: &[],
            attached_images: &[],
            file_sizes: &sizes,
            usage: Some(&usage),
        });
        assert!(budget.entries[0].capped);
        assert_eq!(budget.remaining_tokens, Some(10_000));
        assert_eq!(budget.level, DraftBudgetLevel::Tight);
    }

    #[test]
    fn attachment_size_cache_evicts_oldest_entries_beyond_cap() {
        let mut cache = AttachmentSizeCache::default();
        for i in 0..(MAX_ATTACHMENT_SIZE_CACHE_ENTRIES + 50) {
            cache.record(format!("file-{i}.txt"), i as u64);
        }
        assert_eq!(cache.snapshot().len(), MAX_ATTACHMENT_SIZE_CACHE_ENTRIES);
        assert!(!cache.snapshot().contains_key("file-0.txt"));
        assert!(
            cache
                .snapshot()
                .contains_key(&format!("file-{}.txt", MAX_ATTACHMENT_SIZE_CACHE_ENTRIES + 49))
        );
    }
}
