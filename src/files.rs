use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet};
use std::io::Cursor;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use image::ImageEncoder as _;
use image::codecs::png::PngEncoder;
use tokio::io::AsyncReadExt as _;
use tokio::process::Command;

use crate::draft::{Draft, byte_to_utf16, utf16_to_byte};

pub const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
pub const INLINE_IMAGE_GLYPH: &str = "\u{F02E9}";

static CLIPBOARD_IMAGE_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageAttachment {
    pub data: Arc<str>,
    pub mime_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceAttachment {
    pub uri: String,
    pub text: String,
    pub mime_type: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedImageAttachment {
    pub path: String,
    pub mime_type: String,
    pub data: Arc<str>,
    pub size: u64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub index: Option<usize>,
}

impl LoadedImageAttachment {
    pub fn as_acp_image(&self) -> ImageAttachment {
        ImageAttachment {
            data: Arc::clone(&self.data),
            mime_type: self.mime_type.clone(),
        }
    }

    /// Apply a Tern image-annotator `change` event value (`{ mime, data, w, h }`) in place.
    /// Returns the decoded raw image bytes so the caller can upload a fresh Tern blob.
    pub fn apply_annotation(&mut self, value: &serde_json::Value) -> Option<Vec<u8>> {
        let mime = value
            .get("mime")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| s.starts_with("image/"))?;
        let data = value
            .get("data")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        let bytes = BASE64.decode(data).ok()?;
        if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
            return None;
        }
        let mut width = value
            .get("w")
            .and_then(|v| v.as_u64())
            .and_then(|n| u32::try_from(n).ok())
            .filter(|&n| n > 0);
        let mut height = value
            .get("h")
            .and_then(|v| v.as_u64())
            .and_then(|n| u32::try_from(n).ok())
            .filter(|&n| n > 0);
        if (width.is_none() || height.is_none())
            && let Ok(reader) = image::ImageReader::new(Cursor::new(&bytes)).with_guessed_format()
            && let Ok((w, h)) = reader.into_dimensions()
        {
            width = width.or(Some(w));
            height = height.or(Some(h));
        }
        self.mime_type = mime.to_string();
        self.data = Arc::from(data);
        self.size = bytes.len() as u64;
        self.width = width;
        self.height = height;
        Some(bytes)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceEntry {
    pub path: String,
    pub kind: WorkspaceEntryKind,
    pub ignored: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceEntryKind {
    File,
    Dir,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryPreviewEntry {
    pub name: String,
    pub path: String,
    pub kind: WorkspaceEntryKind,
    pub ignored: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryPreview {
    pub path: String,
    pub entries: Vec<DirectoryPreviewEntry>,
    pub total_count: usize,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AtMention {
    /// Start offset in UTF-16 code units.
    pub start: usize,
    /// End offset in UTF-16 code units.
    pub end: usize,
    pub query: String,
    pub quoted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineDecorRange {
    /// Start offset in UTF-16 code units.
    pub from: usize,
    /// End offset in UTF-16 code units.
    pub to: usize,
    pub style: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextPreview {
    pub path: String,
    pub text: String,
    pub truncated: bool,
}

pub fn image_mime_type(path: &str) -> Option<&'static str> {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())?;
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        "gif" => Some("image/gif"),
        _ => None,
    }
}

fn next_clipboard_image_path(ext: &str) -> String {
    let seq = CLIPBOARD_IMAGE_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!("clipboard-{millis:x}-{seq}.{ext}")
}

pub fn parse_image_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let cursor = Cursor::new(bytes);
    let reader = image::ImageReader::new(cursor).with_guessed_format().ok()?;
    reader.into_dimensions().ok()
}

fn build_loaded_image(path: String, mime_type: &str, payload: &[u8]) -> LoadedImageAttachment {
    let dims = parse_image_dimensions(payload);
    LoadedImageAttachment {
        path,
        mime_type: mime_type.to_string(),
        size: payload.len() as u64,
        data: Arc::from(BASE64.encode(payload)),
        width: dims.map(|(w, _)| w),
        height: dims.map(|(_, h)| h),
        index: None,
    }
}

pub fn read_image_attachment(cwd: &Path, file_path: &str) -> Result<LoadedImageAttachment, String> {
    let mime = image_mime_type(file_path)
        .ok_or_else(|| format!("Unsupported image format: {file_path}"))?;
    let abs = resolve_path(cwd, file_path);
    let meta = std::fs::metadata(&abs).map_err(|err| format!("Could not read {file_path}: {err}"))?;
    if !meta.is_file() {
        return Err(format!("Not a file: {file_path}"));
    }
    if meta.len() as usize > MAX_IMAGE_BYTES {
        return Err(format!(
            "Image exceeds 10 MB limit ({:.1} MB).",
            meta.len() as f64 / (1024.0 * 1024.0)
        ));
    }
    let payload = std::fs::read(&abs).map_err(|err| format!("Could not read {file_path}: {err}"))?;
    let display = if Path::new(file_path).is_absolute() {
        file_path.to_string()
    } else {
        rel_display(cwd, &abs)
    };
    Ok(build_loaded_image(display, mime, &payload))
}

pub fn build_pasted_image_attachment(
    mime_type: &str,
    payload: &[u8],
) -> Result<LoadedImageAttachment, String> {
    if payload.is_empty() {
        return Err("Clipboard image is empty.".to_string());
    }
    if payload.len() > MAX_IMAGE_BYTES {
        return Err(format!(
            "Clipboard image exceeds 10 MB limit ({:.1} MB).",
            payload.len() as f64 / (1024.0 * 1024.0)
        ));
    }
    let normalized_mime = match mime_type.trim().to_ascii_lowercase().as_str() {
        "image/png" => "image/png",
        "image/jpeg" | "image/jpg" => "image/jpeg",
        "image/webp" => "image/webp",
        "image/gif" => "image/gif",
        other => return Err(format!("Unsupported clipboard image MIME type: {other}")),
    };
    let ext = match normalized_mime {
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        _ => "png",
    };
    Ok(build_loaded_image(
        next_clipboard_image_path(ext),
        normalized_mime,
        payload,
    ))
}

#[cfg(target_os = "macos")]
const MACOS_CLIPBOARD_IMAGE_JXA: &str = r#"
ObjC.import("AppKit");
function run() {
  const pb = $.NSPasteboard.generalPasteboard;
  if (!pb || pb.isNil()) return "EMPTY";
  const direct = [
    ["public.png", "image/png"],
    ["public.jpeg", "image/jpeg"],
    ["org.webmproject.webp", "image/webp"],
    ["com.compuserve.gif", "image/gif"],
  ];
  for (const [uti, mime] of direct) {
    const data = pb.dataForType($(uti));
    if (data && !data.isNil() && data.length > 0) {
      return "MIME:" + mime + "\n" + ObjC.unwrap(data.base64EncodedStringWithOptions(0));
    }
  }
  const tiff = pb.dataForType($("public.tiff"));
  if (tiff && !tiff.isNil() && tiff.length > 0) {
    const rep = $.NSBitmapImageRep.imageRepWithData(tiff);
    if (rep && !rep.isNil()) {
      const png = rep.representationUsingTypeProperties($.NSBitmapImageFileTypePNG, $({}));
      if (png && !png.isNil() && png.length > 0) {
        return "MIME:image/png\n" + ObjC.unwrap(png.base64EncodedStringWithOptions(0));
      }
    }
  }
  const furl = pb.stringForType($("public.file-url"));
  if (furl && !furl.isNil()) {
    return "URL:" + ObjC.unwrap(furl);
  }
  return "EMPTY";
}
"#;

/// Read an image from the system clipboard using native `arboard` first, with macOS `osascript`/
/// `pngpaste` and Linux `wl-paste`/`xclip` fallbacks so screenshots and Finder-copied images work.
pub fn read_clipboard_image(cwd: &Path) -> Result<LoadedImageAttachment, String> {
    if let Ok(mut clipboard) = arboard::Clipboard::new() {
        if let Ok(img) = clipboard.get_image() {
            let mut png_bytes = Vec::new();
            let encoder = PngEncoder::new(&mut png_bytes);
            if encoder
                .write_image(
                    img.bytes.as_ref(),
                    img.width as u32,
                    img.height as u32,
                    image::ExtendedColorType::Rgba8,
                )
                .is_ok()
                && !png_bytes.is_empty()
            {
                return build_pasted_image_attachment("image/png", &png_bytes);
            }
        }
        if let Ok(text) = clipboard.get_text()
            && let Some(path) = resolve_pasted_image_path(cwd, &text)
        {
            return read_image_attachment(cwd, &path);
        }
    }

    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = std::process::Command::new("pngpaste").arg("-").output()
            && out.status.success()
            && !out.stdout.is_empty()
        {
            return build_pasted_image_attachment("image/png", &out.stdout);
        }
        if let Ok(out) = std::process::Command::new("osascript")
            .args(["-l", "JavaScript", "-e", MACOS_CLIPBOARD_IMAGE_JXA])
            .output()
            && out.status.success()
        {
            let text = String::from_utf8_lossy(&out.stdout);
            let trimmed = text.trim();
            if let Some(rest) = trimmed.strip_prefix("MIME:") {
                if let Some((mime, b64)) = rest.split_once('\n')
                    && let Ok(bytes) = BASE64.decode(b64.trim())
                {
                    return build_pasted_image_attachment(mime.trim(), &bytes);
                }
            } else if let Some(url) = trimmed.strip_prefix("URL:")
                && let Some(path) = resolve_pasted_image_path(cwd, url)
            {
                return read_image_attachment(cwd, &path);
            }
        }
    }

    #[cfg(not(target_os = "macos"))]
    {
        for (bin, args) in [
            ("wl-paste", &["--no-newline", "--type", "image/png"][..]),
            ("xclip", &["-selection", "clipboard", "-t", "image/png", "-o"][..]),
        ] {
            if let Ok(out) = std::process::Command::new(bin).args(args).output()
                && out.status.success()
                && !out.stdout.is_empty()
            {
                return build_pasted_image_attachment("image/png", &out.stdout);
            }
        }
    }

    Err("Clipboard does not contain a PNG, JPEG, or WebP image.".to_string())
}

pub fn read_clipboard_text() -> Option<String> {
    if let Ok(mut clipboard) = arboard::Clipboard::new()
        && let Ok(text) = clipboard.get_text()
        && !text.is_empty()
    {
        return Some(text);
    }
    None
}

/// Detect if bracketed-paste / dropped text refers to an existing local image file.
pub fn resolve_pasted_image_path(cwd: &Path, raw_text: &str) -> Option<String> {
    let trimmed = raw_text.trim();
    if trimmed.is_empty() || trimmed.contains('\n') {
        return None;
    }
    let mut candidate = trimmed.to_string();
    if (candidate.starts_with('\'') && candidate.ends_with('\''))
        || (candidate.starts_with('"') && candidate.ends_with('"'))
    {
        if candidate.len() < 2 {
            return None;
        }
        candidate = candidate[1..candidate.len() - 1].to_string();
    }
    if let Some(rest) = candidate.strip_prefix("file://") {
        candidate = percent_decode(rest.strip_prefix("localhost").unwrap_or(rest));
    } else {
        candidate = unescape_shell_path(&candidate);
    }
    image_mime_type(&candidate)?;
    let abs = resolve_path(cwd, &candidate);
    if std::fs::metadata(&abs).ok()?.is_file() {
        Some(abs.to_string_lossy().into_owned())
    } else {
        None
    }
}

fn unescape_shell_path(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\'
            && let Some(&next) = chars.peek()
            && matches!(next, ' ' | '\\' | '\'' | '"')
        {
            out.push(next);
            chars.next();
            continue;
        }
        out.push(ch);
    }
    out
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Detect an active `@file`, `@dir/`, `@"path with spaces`, or `@path\ with\ spaces` mention
/// immediately preceding the caret (UTF-16 cursor).
pub fn at_mention_query(text: &str, cursor_utf16: usize) -> Option<AtMention> {
    let cursor_byte = utf16_to_byte(text, cursor_utf16);
    let before = &text[..cursor_byte];

    // Check quoted form: (start|ws|'(') @"[^"@\n]*$
    if let Some(at_pos) = before.rfind("@\"") {
        let valid_boundary = at_pos == 0
            || before[..at_pos]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_whitespace() || c == '(');
        let tail = &before[at_pos + 2..];
        if valid_boundary && !tail.contains('"') && !tail.contains('@') && !tail.contains('\n') {
            return Some(AtMention {
                start: byte_to_utf16(text, at_pos),
                end: byte_to_utf16(text, cursor_byte),
                query: tail.to_string(),
                quoted: true,
            });
        }
    }

    // Check unquoted form: (start|ws|'(') @((?:\\ |[^\s@])*)$
    let mut scan = cursor_byte;
    let bytes = before.as_bytes();
    while scan > 0 {
        let prev_char = before[..scan].chars().next_back()?;
        let char_len = prev_char.len_utf8();
        if prev_char == '@' {
            let at_pos = scan - char_len;
            let valid_boundary = at_pos == 0
                || before[..at_pos]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_whitespace() || c == '(');
            if valid_boundary {
                let raw = &before[at_pos + 1..];
                return Some(AtMention {
                    start: byte_to_utf16(text, at_pos),
                    end: byte_to_utf16(text, cursor_byte),
                    query: raw.replace("\\ ", " "),
                    quoted: false,
                });
            }
            return None;
        }
        if prev_char == ' ' && scan >= 2 && bytes[scan - 2] == b'\\' {
            scan -= 2;
            continue;
        }
        if prev_char.is_whitespace() {
            return None;
        }
        scan -= char_len;
    }
    None
}

pub fn drill_down_at_mention(draft: &Draft, mention: &AtMention, dir_path: &str) -> Draft {
    let normalized = ensure_trailing_slash(&dir_path.replace('\\', "/"));
    let needs_quote = mention.quoted || normalized.chars().any(char::is_whitespace);
    let inserted = if needs_quote {
        format!("@\"{normalized}")
    } else {
        format!("@{normalized}")
    };
    let start_b = utf16_to_byte(&draft.text, mention.start);
    let end_b = utf16_to_byte(&draft.text, mention.end);
    let mut text = String::with_capacity(draft.text.len() + inserted.len());
    text.push_str(&draft.text[..start_b]);
    text.push_str(&inserted);
    let new_cursor_byte = text.len();
    text.push_str(&draft.text[end_b..]);
    let cursor = byte_to_utf16(&text, new_cursor_byte);
    Draft {
        text,
        cursor,
        anchor: None,
    }
}

pub fn next_image_attachment_index(images: &[LoadedImageAttachment]) -> usize {
    images
        .iter()
        .enumerate()
        .map(|(i, img)| img.index.unwrap_or(i + 1))
        .max()
        .unwrap_or(0)
        + 1
}

pub fn inline_attachment_token(
    path_value: &str,
    kind: &str,
    image_index: Option<usize>,
) -> String {
    if kind == "image" {
        if let Some(idx) = image_index
            && idx > 0
        {
            return format!("{INLINE_IMAGE_GLYPH} #{idx}");
        }
        let name = Path::new(path_value)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(path_value);
        return format!("[Image: {name}]");
    }
    let target = if kind == "dir" {
        ensure_trailing_slash(path_value)
    } else {
        path_value.to_string()
    };
    if target.chars().any(char::is_whitespace) {
        format!("@\"{target}\"")
    } else {
        format!("@{target}")
    }
}

pub fn replace_at_mention_with_inline_token(
    draft: &Draft,
    mention: &AtMention,
    token: &str,
) -> Draft {
    let start_b = utf16_to_byte(&draft.text, mention.start);
    let end_b = utf16_to_byte(&draft.text, mention.end);
    let before = &draft.text[..start_b];
    let after = &draft.text[end_b..];
    let prefix = if !before.is_empty()
        && !before
            .chars()
            .next_back()
            .is_some_and(|c| c.is_whitespace() || c == '(')
    {
        " "
    } else {
        ""
    };
    let suffix = if after.starts_with(' ') || after.starts_with('\n') {
        ""
    } else {
        " "
    };
    let mut text = String::with_capacity(draft.text.len() + token.len() + 2);
    text.push_str(before);
    text.push_str(prefix);
    text.push_str(token);
    text.push_str(suffix);
    let after_insert_b = text.len() + usize::from(after.starts_with(' '));
    text.push_str(after);
    let cursor = byte_to_utf16(&text, after_insert_b.min(text.len()));
    Draft {
        text,
        cursor,
        anchor: None,
    }
}

pub fn insert_inline_token_at_cursor(draft: &Draft, token: &str) -> Draft {
    let cursor_b = utf16_to_byte(&draft.text, draft.cursor);
    let before = &draft.text[..cursor_b];
    let after = &draft.text[cursor_b..];
    let prefix = if !before.is_empty()
        && !before
            .chars()
            .next_back()
            .is_some_and(|c| c.is_whitespace() || c == '(' || c == '\n')
    {
        " "
    } else {
        ""
    };
    let suffix = if after.starts_with(' ') || after.starts_with('\n') {
        ""
    } else {
        " "
    };
    let mut text = String::with_capacity(draft.text.len() + token.len() + 2);
    text.push_str(before);
    text.push_str(prefix);
    text.push_str(token);
    text.push_str(suffix);
    let new_cursor_b = text.len();
    text.push_str(after);
    let cursor = byte_to_utf16(&text, new_cursor_b);
    Draft {
        text,
        cursor,
        anchor: None,
    }
}

pub fn remove_inline_token(draft: &Draft, token: &str) -> Draft {
    if token.is_empty() {
        return draft.clone();
    }
    let Some(idx) = draft.text.find(token) else {
        return draft.clone();
    };
    let mut start = idx;
    let mut end = idx + token.len();
    if draft.text[end..].starts_with(' ') {
        end += 1;
    } else if start > 0 && draft.text[..start].ends_with(' ') {
        start -= 1;
    }
    let start_u16 = byte_to_utf16(&draft.text, start);
    let end_u16 = byte_to_utf16(&draft.text, end);
    let removed_u16 = end_u16 - start_u16;
    let mut text = String::with_capacity(draft.text.len() - (end - start));
    text.push_str(&draft.text[..start]);
    text.push_str(&draft.text[end..]);
    let next_cursor = if draft.cursor <= start_u16 {
        draft.cursor
    } else if draft.cursor >= end_u16 {
        draft.cursor - removed_u16
    } else {
        start_u16
    };
    let max_u16 = text.encode_utf16().count();
    Draft {
        text,
        cursor: next_cursor.min(max_u16),
        anchor: None,
    }
}

fn find_inline_token_ranges(text: &str, needle: &str) -> Vec<(usize, usize)> {
    if text.is_empty() || needle.is_empty() {
        return Vec::new();
    }
    let needle_utf16_len = needle.encode_utf16().count();
    let mut ranges = Vec::new();
    let mut pos = 0;
    let mut last_byte = 0;
    let mut last_utf16 = 0;
    while pos < text.len() {
        let Some(rel) = text[pos..].find(needle) else {
            break;
        };
        let idx = pos + rel;
        let end = idx + needle.len();
        let before = text[..idx].chars().next_back();
        let after = text[end..].chars().next();
        let boundary_before =
            before.is_none_or(|c| c.is_whitespace() || c == '(' || c == '\n');
        let boundary_after = after.is_none_or(|c| {
            c.is_whitespace() || matches!(c, ')' | ',' | '.' | ':' | ';' | '!' | '?' | '\n')
        });
        if boundary_before && boundary_after {
            last_utf16 += text[last_byte..idx].encode_utf16().count();
            let end_utf16 = last_utf16 + needle_utf16_len;
            ranges.push((last_utf16, end_utf16));
            last_byte = end;
            last_utf16 = end_utf16;
        }
        pos = end;
    }
    ranges
}

pub fn extract_inline_reference_decor(
    text: &str,
    attached_files: &[String],
    attached_dirs: &[String],
    attached_images: &[LoadedImageAttachment],
) -> Vec<InlineDecorRange> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut ranges = Vec::new();
    for file in attached_files {
        let token = inline_attachment_token(file, "file", None);
        for (from, to) in find_inline_token_ranges(text, &token) {
            ranges.push(InlineDecorRange {
                from,
                to,
                style: "accent",
            });
        }
    }
    for dir in attached_dirs {
        let token = inline_attachment_token(dir, "dir", None);
        for (from, to) in find_inline_token_ranges(text, &token) {
            ranges.push(InlineDecorRange {
                from,
                to,
                style: "accent",
            });
        }
    }
    for (i, img) in attached_images.iter().enumerate() {
        let idx = img.index.unwrap_or(i + 1);
        let glyph_token = inline_attachment_token(&img.path, "image", Some(idx));
        for (from, to) in find_inline_token_ranges(text, &glyph_token) {
            ranges.push(InlineDecorRange {
                from,
                to,
                style: "strong pending",
            });
        }
        let legacy_token = inline_attachment_token(&img.path, "image", None);
        for (from, to) in find_inline_token_ranges(text, &legacy_token) {
            ranges.push(InlineDecorRange {
                from,
                to,
                style: "info",
            });
        }
    }
    ranges.sort_by_key(|r| (r.from, r.to));
    ranges
}

pub fn format_prompt_with_attachments(
    text: &str,
    attachments: &[String],
    directories: &[String],
) -> String {
    if attachments.is_empty() && directories.is_empty() {
        return text.to_string();
    }
    let mut tags = Vec::new();
    for file in attachments {
        let tag = inline_attachment_token(file, "file", None);
        if find_inline_token_ranges(text, &tag).is_empty() {
            tags.push(tag);
        }
    }
    for dir in directories {
        let tag = inline_attachment_token(dir, "dir", None);
        if find_inline_token_ranges(text, &tag).is_empty() {
            tags.push(tag);
        }
    }
    if tags.is_empty() {
        let trimmed = text.trim();
        return if trimmed.is_empty() {
            text.to_string()
        } else {
            trimmed.to_string()
        };
    }
    let header = tags.join(" ");
    let body = text.trim();
    if body.is_empty() {
        header
    } else {
        format!("{header}\n\n{body}")
    }
}

pub fn ensure_trailing_slash(path_value: &str) -> String {
    if path_value.ends_with('/') {
        path_value.to_string()
    } else {
        format!("{path_value}/")
    }
}

pub fn trim_trailing_slash(path_value: &str) -> &str {
    path_value.trim_end_matches('/')
}

fn is_vendor_path(path_value: &str) -> bool {
    let clean = trim_trailing_slash(path_value);
    let Some(first) = clean.split('/').next() else {
        return false;
    };
    matches!(
        first,
        "node_modules"
            | ".venv"
            | "venv"
            | "target"
            | "__pycache__"
            | ".next"
            | ".nuxt"
            | ".turbo"
            | ".gradle"
            | "Pods"
    )
}

fn add_ancestor_dirs(
    map: &mut BTreeMap<String, WorkspaceEntry>,
    file_path: &str,
    ignored: bool,
    prefix: &str,
) {
    let rel = if !prefix.is_empty() {
        file_path
            .strip_prefix(prefix)
            .unwrap_or(file_path)
            .trim_start_matches('/')
    } else {
        file_path
    };
    let parts: Vec<&str> = trim_trailing_slash(rel)
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    if parts.len() <= 1 {
        return;
    }
    for i in 0..parts.len() - 1 {
        let sub = parts[..=i].join("/");
        let full = if !prefix.is_empty() {
            ensure_trailing_slash(&format!("{}/{}", trim_trailing_slash(prefix), sub))
        } else {
            ensure_trailing_slash(&sub)
        };
        match map.get_mut(&full) {
            None => {
                map.insert(
                    full.clone(),
                    WorkspaceEntry {
                        path: full,
                        kind: WorkspaceEntryKind::Dir,
                        ignored,
                    },
                );
            }
            Some(existing) => {
                if !ignored && existing.ignored {
                    existing.ignored = false;
                }
            }
        }
    }
}

fn compact_search_key_from_lower(lower_value: &str) -> String {
    let mut out = String::with_capacity(lower_value.len());
    for c in lower_value.chars() {
        if !c.is_whitespace() && c != '_' && c != '-' {
            out.push(c);
        }
    }
    out
}

fn is_ordered_subsequence(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let mut needle_chars = needle.chars();
    let mut target = needle_chars.next();
    for ch in haystack.chars() {
        if Some(ch) == target {
            target = needle_chars.next();
            if target.is_none() {
                return true;
            }
        }
    }
    false
}

struct PreparedNeedle {
    needle: String,
    clean_len: usize,
    ends_with_slash: bool,
    compact_needle: String,
    tokens: Vec<String>,
}

impl PreparedNeedle {
    fn new(raw_needle: &str) -> Self {
        let needle = raw_needle
            .replace('\\', "/")
            .trim_start_matches("./")
            .to_lowercase();
        let clean = trim_trailing_slash(&needle);
        let clean_len = clean.len();
        let ends_with_slash = needle.ends_with('/');
        let compact_needle = compact_search_key_from_lower(clean);
        let tokens = clean
            .split(|c: char| c.is_whitespace() || matches!(c, '/' | '_' | '-'))
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .collect();
        Self {
            needle,
            clean_len,
            ends_with_slash,
            compact_needle,
            tokens,
        }
    }

    fn clean_needle(&self) -> &str {
        &self.needle[..self.clean_len]
    }
}

fn to_lowercase_cow(s: &str) -> Cow<'_, str> {
    if s.bytes().all(|b| b.is_ascii() && !b.is_ascii_uppercase()) {
        Cow::Borrowed(s)
    } else {
        Cow::Owned(s.to_lowercase())
    }
}

fn score_entry_path(entry_path: &str, prepared: &PreparedNeedle) -> Option<u8> {
    let normalized_path: Cow<'_, str> = if entry_path.contains('\\') {
        Cow::Owned(entry_path.replace('\\', "/"))
    } else {
        Cow::Borrowed(entry_path)
    };
    let lower = to_lowercase_cow(&normalized_path);
    let clean_lower = trim_trailing_slash(&lower);
    let base = clean_lower.rsplit('/').next().unwrap_or(clean_lower);
    let needle = prepared.needle.as_str();
    let clean_needle = prepared.clean_needle();

    if prepared.ends_with_slash {
        if lower.as_ref() == needle {
            return Some(0);
        }
        if let Some(rest_raw) = lower.strip_prefix(needle) {
            let rest = trim_trailing_slash(rest_raw);
            if !rest.contains('/') {
                return Some(if normalized_path.ends_with('/') { 1 } else { 2 });
            }
            return Some(3);
        }
        return None;
    }

    if base == clean_needle || clean_lower == clean_needle || lower.as_ref() == needle {
        return Some(0);
    }
    if base.starts_with(clean_needle) {
        return Some(1);
    }
    if lower.starts_with(needle) {
        return Some(2);
    }
    if base.contains(clean_needle) {
        return Some(3);
    }
    if lower.contains(needle) {
        return Some(4);
    }

    let compact_needle = prepared.compact_needle.as_str();
    let mut compact_base: Option<String> = None;
    let mut compact_clean: Option<String> = None;
    if compact_needle.len() >= 2 {
        let cb = compact_search_key_from_lower(base);
        if cb.contains(compact_needle) {
            return Some(5);
        }
        compact_base = Some(cb);
        let cc = compact_search_key_from_lower(clean_lower);
        if cc.contains(compact_needle) {
            return Some(6);
        }
        compact_clean = Some(cc);
    }

    if prepared.tokens.len() > 1
        && prepared
            .tokens
            .iter()
            .all(|tok| lower.contains(tok.as_str()))
    {
        return Some(
            if prepared.tokens.iter().all(|tok| base.contains(tok.as_str())) {
                5
            } else {
                7
            },
        );
    }

    if compact_needle.len() >= 2 {
        let cb = compact_base.as_deref().unwrap_or("");
        if is_ordered_subsequence(cb, compact_needle) {
            return Some(8);
        }
        let cc = compact_clean.as_deref().unwrap_or("");
        if is_ordered_subsequence(cc, compact_needle) {
            return Some(9);
        }
    }
    None
}

pub fn filter_workspace_entries(
    entries: &[WorkspaceEntry],
    query: &str,
    limit: usize,
) -> Vec<WorkspaceEntry> {
    if limit == 0 || entries.is_empty() {
        return Vec::new();
    }
    let needle = query.trim();
    if needle.is_empty() {
        let mut refs: Vec<&WorkspaceEntry> = entries.iter().collect();
        let cmp = |a: &&WorkspaceEntry, b: &&WorkspaceEntry| {
            a.ignored
                .cmp(&b.ignored)
                .then_with(|| a.path.len().cmp(&b.path.len()))
                .then_with(|| a.path.cmp(&b.path))
        };
        if refs.len() > limit {
            refs.select_nth_unstable_by(limit, cmp);
            refs.truncate(limit);
        }
        refs.sort_by(cmp);
        return refs.into_iter().cloned().collect();
    }
    let prepared = PreparedNeedle::new(needle);
    let mut scored: Vec<(&WorkspaceEntry, u8)> = entries
        .iter()
        .filter_map(|entry| score_entry_path(&entry.path, &prepared).map(|s| (entry, s)))
        .collect();
    let cmp = |(a, sa): &(&WorkspaceEntry, u8), (b, sb): &(&WorkspaceEntry, u8)| {
        sa.cmp(sb)
            .then_with(|| a.ignored.cmp(&b.ignored))
            .then_with(|| a.path.len().cmp(&b.path.len()))
            .then_with(|| a.path.cmp(&b.path))
    };
    if scored.len() > limit {
        scored.select_nth_unstable_by(limit, cmp);
        scored.truncate(limit);
    }
    scored.sort_by(cmp);
    scored
        .into_iter()
        .map(|(entry, _)| entry.clone())
        .collect()
}

async fn run_git_command(
    cwd: &Path,
    args: &[&str],
    max_bytes: usize,
    allow_exit_one: bool,
) -> Option<String> {
    let mut cmd = Command::new("git");
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let child = cmd.spawn().ok()?;
    let output = tokio::time::timeout(Duration::from_millis(1_500), child.wait_with_output())
        .await
        .ok()?
        .ok()?;
    let ok = output.status.success() || (allow_exit_one && output.status.code() == Some(1));
    if !ok {
        return None;
    }
    let slice = if output.stdout.len() > max_bytes {
        &output.stdout[..max_bytes]
    } else {
        &output.stdout[..]
    };
    Some(String::from_utf8_lossy(slice).into_owned())
}

fn split_null_separated(raw: &str) -> Vec<&str> {
    raw.split('\0')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect()
}

async fn list_via_git_entries(
    cwd: &Path,
    limit: usize,
    prefix: &str,
) -> Option<Vec<WorkspaceEntry>> {
    let (non_ignored_raw, ignored_dir_raw) = tokio::join!(
        run_git_command(
            cwd,
            &["ls-files", "-z", "--cached", "--others", "--exclude-standard"],
            1_024 * 1024,
            false
        ),
        run_git_command(
            cwd,
            &[
                "ls-files",
                "-z",
                "--others",
                "--ignored",
                "--exclude-standard",
                "--directory"
            ],
            256 * 1024,
            false
        )
    );
    let non_ignored_raw = non_ignored_raw?;
    let mut map: BTreeMap<String, WorkspaceEntry> = BTreeMap::new();
    if !prefix.is_empty() {
        let p = ensure_trailing_slash(prefix);
        map.insert(
            p.clone(),
            WorkspaceEntry {
                path: p,
                kind: WorkspaceEntryKind::Dir,
                ignored: false,
            },
        );
    }

    for rel in split_null_separated(&non_ignored_raw) {
        let full = if prefix.is_empty() {
            rel.to_string()
        } else {
            format!("{}/{}", trim_trailing_slash(prefix), rel)
        };
        add_ancestor_dirs(&mut map, &full, false, prefix);
        map.insert(
            full.clone(),
            WorkspaceEntry {
                path: full,
                kind: WorkspaceEntryKind::File,
                ignored: false,
            },
        );
    }

    let mut non_vendor_ignored_dirs: Vec<String> = Vec::new();
    for entry_rel in split_null_separated(ignored_dir_raw.as_deref().unwrap_or("")) {
        let clean_rel = trim_trailing_slash(entry_rel);
        if clean_rel.is_empty() || clean_rel == ".git" || clean_rel.starts_with(".git/") {
            continue;
        }
        if entry_rel.ends_with('/') {
            let full = ensure_trailing_slash(&if prefix.is_empty() {
                clean_rel.to_string()
            } else {
                format!("{}/{}", trim_trailing_slash(prefix), clean_rel)
            });
            map.entry(full.clone()).or_insert(WorkspaceEntry {
                path: full.clone(),
                kind: WorkspaceEntryKind::Dir,
                ignored: true,
            });
            add_ancestor_dirs(&mut map, trim_trailing_slash(&full), true, prefix);
            if !is_vendor_path(clean_rel) {
                non_vendor_ignored_dirs.push(clean_rel.to_string());
            }
        } else if !is_vendor_path(clean_rel) {
            let full = if prefix.is_empty() {
                clean_rel.to_string()
            } else {
                format!("{}/{}", trim_trailing_slash(prefix), clean_rel)
            };
            map.entry(full.clone()).or_insert(WorkspaceEntry {
                path: full.clone(),
                kind: WorkspaceEntryKind::File,
                ignored: true,
            });
            add_ancestor_dirs(&mut map, &full, true, prefix);
        }
    }

    for chunk in non_vendor_ignored_dirs.chunks(64) {
        if map.len() >= limit {
            break;
        }
        let mut args: Vec<&str> = vec![
            "ls-files",
            "-z",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--",
        ];
        args.extend(chunk.iter().map(String::as_str));
        if let Some(expanded) = run_git_command(cwd, &args, 512 * 1024, false).await {
            for rel in split_null_separated(&expanded) {
                if map.len() >= limit {
                    break;
                }
                if rel == ".git" || rel.starts_with(".git/") {
                    continue;
                }
                let full = if prefix.is_empty() {
                    rel.to_string()
                } else {
                    format!("{}/{}", trim_trailing_slash(prefix), rel)
                };
                map.entry(full.clone()).or_insert(WorkspaceEntry {
                    path: full.clone(),
                    kind: WorkspaceEntryKind::File,
                    ignored: true,
                });
                add_ancestor_dirs(&mut map, &full, true, prefix);
            }
        }
    }

    let mut entries: Vec<WorkspaceEntry> = map.into_values().collect();
    entries.sort_by(|a, b| {
        is_vendor_path(&a.path)
            .cmp(&is_vendor_path(&b.path))
            .then_with(|| a.path.cmp(&b.path))
    });
    entries.truncate(limit);
    Some(entries)
}

fn walk_directory_entries(cwd: &Path, limit: usize, prefix: &str) -> Vec<WorkspaceEntry> {
    let mut results = Vec::new();
    if !prefix.is_empty() {
        results.push(WorkspaceEntry {
            path: ensure_trailing_slash(prefix),
            kind: WorkspaceEntryKind::Dir,
            ignored: false,
        });
    }
    let walker = ignore::WalkBuilder::new(cwd)
        .hidden(false)
        .git_ignore(true)
        .filter_entry(|entry| entry.file_name() != ".git")
        .build();
    for entry in walker.flatten() {
        if results.len() >= limit {
            break;
        }
        let path = entry.path();
        if path == cwd {
            continue;
        }
        let Ok(rel) = path.strip_prefix(cwd) else {
            continue;
        };
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        if rel_str.is_empty() {
            continue;
        }
        let full = if prefix.is_empty() {
            rel_str
        } else {
            format!("{}/{}", trim_trailing_slash(prefix), rel_str)
        };
        let is_dir = entry.file_type().is_some_and(|ft| ft.is_dir());
        results.push(WorkspaceEntry {
            path: if is_dir {
                ensure_trailing_slash(&full)
            } else {
                full
            },
            kind: if is_dir {
                WorkspaceEntryKind::Dir
            } else {
                WorkspaceEntryKind::File
            },
            ignored: false,
        });
    }
    results.sort_by(|a, b| {
        is_vendor_path(&a.path)
            .cmp(&is_vendor_path(&b.path))
            .then_with(|| a.path.cmp(&b.path))
    });
    results.truncate(limit);
    results
}

pub async fn list_workspace_entries(
    cwd: &Path,
    limit: usize,
    extra_dirs: &[PathBuf],
) -> Vec<WorkspaceEntry> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    let primary = match list_via_git_entries(cwd, limit, "").await {
        Some(entries) => entries,
        None => {
            let cwd_owned = cwd.to_path_buf();
            tokio::task::spawn_blocking(move || walk_directory_entries(&cwd_owned, limit, ""))
                .await
                .unwrap_or_default()
        }
    };
    for item in primary {
        if seen.insert(item.path.clone()) {
            out.push(item);
        }
    }
    let per_extra = (limit / (extra_dirs.len() + 1).max(1)).max(80);
    for extra in extra_dirs {
        if out.len() >= limit {
            break;
        }
        let root = if extra.is_absolute() {
            extra.clone()
        } else {
            cwd.join(extra)
        };
        if root == cwd {
            continue;
        }
        let prefix = root.to_string_lossy().into_owned();
        let extra_entries = match list_via_git_entries(&root, per_extra, &prefix).await {
            Some(entries) => entries,
            None => {
                let root_owned = root.clone();
                let prefix_owned = prefix.clone();
                tokio::task::spawn_blocking(move || {
                    walk_directory_entries(&root_owned, per_extra, &prefix_owned)
                })
                .await
                .unwrap_or_default()
            }
        };
        for item in extra_entries {
            if out.len() >= limit {
                break;
            }
            if seen.insert(item.path.clone()) {
                out.push(item);
            }
        }
    }
    out
}

pub async fn list_directory_entries_preview(
    cwd: &Path,
    dir_path: &str,
    limit: usize,
) -> Result<DirectoryPreview, String> {
    let clean = trim_trailing_slash(dir_path.trim());
    let abs = resolve_path(cwd, clean);
    let meta = tokio::fs::metadata(&abs)
        .await
        .map_err(|err| format!("Could not read directory {dir_path}: {err}"))?;
    if !meta.is_dir() {
        return Err(format!("Not a directory: {dir_path}"));
    }
    let mut rd = tokio::fs::read_dir(&abs)
        .await
        .map_err(|err| format!("Could not read directory {dir_path}: {err}"))?;
    let mut raw = Vec::new();
    while let Some(entry) = rd.next_entry().await.map_err(|e| e.to_string())? {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == ".git" {
            continue;
        }
        let is_dir = entry
            .file_type()
            .await
            .map(|ft| ft.is_dir())
            .unwrap_or(false);
        raw.push((name, is_dir));
    }
    raw.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let total_count = raw.len();
    let truncated = total_count > limit;
    let rel_dir = if Path::new(dir_path).is_absolute() {
        clean.to_string()
    } else {
        rel_display(cwd, &abs)
    };
    let display_dir = ensure_trailing_slash(if rel_dir.is_empty() { "." } else { &rel_dir });
    let entries = raw
        .into_iter()
        .take(limit)
        .map(|(name, is_dir)| {
            let child_rel = if rel_dir == "." || rel_dir.is_empty() {
                name.clone()
            } else {
                format!("{}/{}", trim_trailing_slash(&rel_dir), name)
            };
            DirectoryPreviewEntry {
                name,
                path: if is_dir {
                    ensure_trailing_slash(&child_rel)
                } else {
                    child_rel
                },
                kind: if is_dir {
                    WorkspaceEntryKind::Dir
                } else {
                    WorkspaceEntryKind::File
                },
                ignored: false,
            }
        })
        .collect();
    Ok(DirectoryPreview {
        path: display_dir,
        entries,
        total_count,
        truncated,
    })
}

pub async fn load_directory_summary_resources(
    cwd: &Path,
    dir_paths: &[String],
    max_entries_per_dir: usize,
) -> Vec<ResourceAttachment> {
    let mut resources = Vec::new();
    for dir_path in dir_paths {
        if let Ok(preview) = list_directory_entries_preview(cwd, dir_path, max_entries_per_dir).await
        {
            let abs = resolve_path(cwd, trim_trailing_slash(dir_path));
            let mut lines: Vec<String> = preview
                .entries
                .iter()
                .map(|item| {
                    let display = if item.kind == WorkspaceEntryKind::Dir {
                        ensure_trailing_slash(&item.name)
                    } else {
                        item.name.clone()
                    };
                    format!("- {display}")
                })
                .collect();
            if preview.truncated {
                lines.push(format!(
                    "... ({} more entries)",
                    preview.total_count.saturating_sub(preview.entries.len())
                ));
            }
            resources.push(ResourceAttachment {
                uri: path_to_file_url(&abs),
                mime_type: Some("text/plain".to_string()),
                text: format!(
                    "Directory {} ({} items):\n{}",
                    preview.path,
                    preview.total_count,
                    lines.join("\n")
                ),
            });
        }
    }
    resources
}

pub async fn load_embedded_resource_attachments(
    cwd: &Path,
    file_paths: &[String],
    max_bytes_per_file: usize,
) -> (Vec<ResourceAttachment>, Vec<String>) {
    let mut resources = Vec::new();
    let mut overflow = Vec::new();
    for file_path in file_paths {
        let abs = resolve_path(cwd, file_path);
        match tokio::fs::metadata(&abs).await {
            Ok(meta) if meta.is_file() && meta.len() as usize <= max_bytes_per_file => {
                match tokio::fs::read(&abs).await {
                    Ok(buf) if !buf.contains(&0) => {
                        resources.push(ResourceAttachment {
                            uri: path_to_file_url(&abs),
                            mime_type: Some("text/plain".to_string()),
                            text: String::from_utf8_lossy(&buf).into_owned(),
                        });
                    }
                    _ => overflow.push(file_path.clone()),
                }
            }
            _ => overflow.push(file_path.clone()),
        }
    }
    (resources, overflow)
}

pub async fn read_workspace_text_preview(
    cwd: &Path,
    file_path: &str,
    max_bytes: usize,
) -> Result<TextPreview, String> {
    let abs = resolve_path(cwd, file_path);
    let meta = tokio::fs::metadata(&abs)
        .await
        .map_err(|err| format!("Could not read {file_path}: {err}"))?;
    if !meta.is_file() {
        return Err(format!("Not a file: {file_path}"));
    }
    let file = tokio::fs::File::open(&abs)
        .await
        .map_err(|err| format!("Could not read {file_path}: {err}"))?;
    let cap = max_bytes.saturating_add(1);
    let mut buf = Vec::with_capacity(cap.min(64 * 1024 + 1));
    file.take(cap as u64)
        .read_to_end(&mut buf)
        .await
        .map_err(|err| format!("Could not read {file_path}: {err}"))?;
    let truncated = buf.len() > max_bytes;
    let slice = if truncated { &buf[..max_bytes] } else { &buf[..] };
    let display = if Path::new(file_path).is_absolute() {
        file_path.to_string()
    } else {
        rel_display(cwd, &abs)
    };
    Ok(TextPreview {
        path: display,
        text: String::from_utf8_lossy(slice).into_owned(),
        truncated,
    })
}

pub async fn write_transcript_export(
    cwd: &Path,
    contents: &str,
    requested_name: Option<&str>,
) -> Result<String, String> {
    let stamp = chrono::Utc::now().format("%Y-%m-%dT%H-%M").to_string();
    let raw_name = requested_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("agy-session-{stamp}.md"));
    let file_name = if raw_name.ends_with(".md") || raw_name.ends_with(".json") {
        raw_name
    } else {
        format!("{raw_name}.md")
    };
    let target = normalize_lexical(&cwd.join(&file_name));
    let root = normalize_lexical(cwd);
    let rel = target
        .strip_prefix(&root)
        .map_err(|_| "Export path must stay inside the active workspace.".to_string())?;
    if rel.as_os_str().is_empty() {
        return Err("Export path must stay inside the active workspace.".to_string());
    }
    if let Some(parent) = target.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|err| format!("Failed to create export directory: {err}"))?;
    }
    tokio::fs::write(&target, contents)
        .await
        .map_err(|err| format!("Failed to write export: {err}"))?;
    Ok(rel.to_string_lossy().replace('\\', "/"))
}

pub fn resolve_path(cwd: &Path, file_path: &str) -> PathBuf {
    let p = Path::new(file_path);
    if p.is_absolute() {
        normalize_lexical(p)
    } else {
        normalize_lexical(&cwd.join(p))
    }
}

fn rel_display(cwd: &Path, abs: &Path) -> String {
    abs.strip_prefix(cwd)
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| abs.to_string_lossy().replace('\\', "/"))
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

pub fn path_to_file_url(path: &Path) -> String {
    let s = path.to_string_lossy();
    let mut encoded = String::with_capacity(s.len() + 16);
    encoded.push_str("file://");
    for b in s.as_bytes() {
        match b {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'/'
            | b'-'
            | b'_'
            | b'.'
            | b'~' => encoded.push(*b as char),
            other => encoded.push_str(&format!("%{other:02X}")),
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_at_mentions_and_quoted_mentions() {
        let m = at_mention_query("check @src/ma", 13).expect("mention");
        assert_eq!(m.query, "src/ma");
        assert!(!m.quoted);
        assert_eq!(m.start, 6);
        assert_eq!(m.end, 13);

        let q = at_mention_query("see @\"my dir/f", 14).expect("quoted");
        assert_eq!(q.query, "my dir/f");
        assert!(q.quoted);

        assert!(at_mention_query("email user@example.com", 22).is_none());
    }

    #[test]
    fn replaces_and_decorates_inline_tokens() {
        let draft = Draft {
            text: "look at @src/m".to_string(),
            cursor: 14,
            anchor: None,
        };
        let mention = at_mention_query(&draft.text, draft.cursor).unwrap();
        let next = replace_at_mention_with_inline_token(&draft, &mention, "@src/main.rs");
        assert_eq!(next.text, "look at @src/main.rs ");
        let decor = extract_inline_reference_decor(
            &next.text,
            &["src/main.rs".to_string()],
            &[],
            &[],
        );
        assert_eq!(decor.len(), 1);
        assert_eq!(decor[0].style, "accent");
    }

    #[test]
    fn ranks_workspace_entries() {
        let entries = vec![
            WorkspaceEntry {
                path: "docs/readme.md".into(),
                kind: WorkspaceEntryKind::File,
                ignored: false,
            },
            WorkspaceEntry {
                path: "src/main.rs".into(),
                kind: WorkspaceEntryKind::File,
                ignored: false,
            },
            WorkspaceEntry {
                path: "target/main.rs".into(),
                kind: WorkspaceEntryKind::File,
                ignored: true,
            },
        ];
        let matched = filter_workspace_entries(&entries, "main", 5);
        assert_eq!(matched[0].path, "src/main.rs");
    }

    #[test]
    fn applies_tern_image_annotation_payload_in_place() {
        let mut img = LoadedImageAttachment {
            path: "clipboard-1.png".to_string(),
            mime_type: "image/png".to_string(),
            data: Arc::from(BASE64.encode(b"old-bytes")),
            size: 9,
            width: Some(100),
            height: Some(80),
            index: Some(1),
        };
        let new_bytes = b"annotated-png-bytes";
        let payload = serde_json::json!({
            "mime": "image/jpeg",
            "data": BASE64.encode(new_bytes),
            "w": 596,
            "h": 396,
        });
        let decoded = img.apply_annotation(&payload).expect("valid annotation");
        assert_eq!(decoded, new_bytes);
        assert_eq!(img.path, "clipboard-1.png");
        assert_eq!(img.index, Some(1));
        assert_eq!(img.mime_type, "image/jpeg");
        assert_eq!(img.size, new_bytes.len() as u64);
        assert_eq!(img.width, Some(596));
        assert_eq!(img.height, Some(396));

        // Invalid payloads must not mutate the existing attachment.
        assert!(img.apply_annotation(&serde_json::json!({"mime": "text/plain", "data": "AA=="})).is_none());
        assert!(img.apply_annotation(&serde_json::json!({"mime": "image/png", "data": "not base64!!!"})).is_none());
        assert_eq!(img.mime_type, "image/jpeg");
    }

    #[tokio::test]
    async fn read_workspace_text_preview_bounds_read_to_max_bytes() {
        let tmp = std::env::temp_dir().join(format!(
            "agyx-preview-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        tokio::fs::create_dir_all(&tmp).await.unwrap();
        let file_path = tmp.join("large.log");
        let content = "0123456789abcdef".repeat(1024); // 16 KiB
        tokio::fs::write(&file_path, &content).await.unwrap();

        let preview = read_workspace_text_preview(&tmp, "large.log", 64)
            .await
            .unwrap();
        assert!(preview.truncated);
        assert_eq!(preview.text.len(), 64);
        assert_eq!(preview.text, &content[..64]);

        let exact = read_workspace_text_preview(&tmp, "large.log", content.len())
            .await
            .unwrap();
        assert!(!exact.truncated);
        assert_eq!(exact.text.len(), content.len());

        let _ = tokio::fs::remove_dir_all(&tmp).await;
    }

    #[test]
    fn find_inline_token_ranges_matches_utf16_with_surrogate_pairs() {
        let text = "😀 @src/main.rs and 🚀 @src/main.rs!";
        let ranges = find_inline_token_ranges(text, "@src/main.rs");
        assert_eq!(ranges.len(), 2);
        assert_eq!(ranges[0], (3, 15));
        assert_eq!(ranges[1], (23, 35));
    }

    #[test]
    fn filter_workspace_entries_preserves_ranking_and_limit() {
        let entries = vec![
            WorkspaceEntry {
                path: "src/ui_format.rs".into(),
                kind: WorkspaceEntryKind::File,
                ignored: false,
            },
            WorkspaceEntry {
                path: "src/ui/mod.rs".into(),
                kind: WorkspaceEntryKind::File,
                ignored: false,
            },
            WorkspaceEntry {
                path: "src/".into(),
                kind: WorkspaceEntryKind::Dir,
                ignored: false,
            },
            WorkspaceEntry {
                path: "target/ui_format.rs".into(),
                kind: WorkspaceEntryKind::File,
                ignored: true,
            },
        ];
        // Empty query puts non-ignored shortest paths first and respects limit.
        let empty = filter_workspace_entries(&entries, "", 2);
        assert_eq!(empty.len(), 2);
        assert_eq!(empty[0].path, "src/");

        // Compact query matches underscore-separated basename.
        let compact = filter_workspace_entries(&entries, "uiformat", 4);
        assert_eq!(compact[0].path, "src/ui_format.rs");

        // Slash query lists directory children.
        let slash = filter_workspace_entries(&entries, "src/", 4);
        assert_eq!(slash[0].path, "src/");
        assert!(slash.iter().any(|e| e.path == "src/ui_format.rs"));
    }
}
