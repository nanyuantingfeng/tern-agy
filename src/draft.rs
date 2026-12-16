use tern_sdk::keys::Key;

/// Draft state whose `cursor` and `anchor` are measured in UTF-16 code units,
/// matching Tern Surface Protocol's `editor` and `input` wire specification.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Draft {
    pub text: String,
    pub cursor: usize,
    pub anchor: Option<usize>,
}

impl Draft {
    pub fn utf16_len(&self) -> usize {
        utf16_len(&self.text)
    }
}

pub fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// Convert a UTF-16 code unit offset into the nearest floor UTF-8 character boundary.
pub fn utf16_to_byte(s: &str, u16_offset: usize) -> usize {
    let mut acc = 0usize;
    for (byte_idx, ch) in s.char_indices() {
        let next = acc + ch.len_utf16();
        if next > u16_offset {
            return byte_idx;
        }
        acc = next;
    }
    s.len()
}

/// Convert a UTF-8 byte offset into a UTF-16 code unit offset.
pub fn byte_to_utf16(s: &str, byte_offset: usize) -> usize {
    let clamped = byte_offset.min(s.len());
    let mut acc = 0usize;
    for (byte_idx, ch) in s.char_indices() {
        if byte_idx >= clamped {
            break;
        }
        acc += ch.len_utf16();
    }
    acc
}

fn floor_utf16(s: &str, u16_offset: usize) -> usize {
    byte_to_utf16(s, utf16_to_byte(s, u16_offset))
}

fn char_width(ch: char) -> usize {
    let cp = ch as u32;
    if cp > 0xffff || (0x1100..=0x115f).contains(&cp) || cp >= 0x2e80 {
        2
    } else {
        1
    }
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

pub fn replace_utf16(draft: &Draft, from_u16: usize, to_u16: usize, insert: &str) -> Draft {
    let b_from = utf16_to_byte(&draft.text, from_u16.min(to_u16));
    let b_to = utf16_to_byte(&draft.text, from_u16.max(to_u16));
    let mut next = String::with_capacity(draft.text.len() - (b_to - b_from) + insert.len());
    next.push_str(&draft.text[..b_from]);
    next.push_str(insert);
    next.push_str(&draft.text[b_to..]);
    let cursor = byte_to_utf16(&next, b_from + insert.len());
    Draft {
        text: next,
        cursor,
        anchor: None,
    }
}

fn prev_char_u16(s: &str, cursor_u16: usize) -> usize {
    let b = utf16_to_byte(s, cursor_u16);
    if b == 0 {
        return 0;
    }
    let prev_b = s[..b]
        .char_indices()
        .next_back()
        .map(|(i, _)| i)
        .unwrap_or(0);
    byte_to_utf16(s, prev_b)
}

fn next_char_u16(s: &str, cursor_u16: usize) -> usize {
    let b = utf16_to_byte(s, cursor_u16);
    if b >= s.len() {
        return utf16_len(s);
    }
    let mut it = s[b..].chars();
    let step = it.next().map(char::len_utf8).unwrap_or(0);
    byte_to_utf16(s, b + step)
}

pub fn move_word_left(s: &str, cursor_u16: usize) -> usize {
    let b = utf16_to_byte(s, cursor_u16);
    let chars: Vec<(usize, char)> = s[..b].char_indices().collect();
    let mut i = chars.len();
    while i > 0 && chars[i - 1].1.is_whitespace() {
        i -= 1;
    }
    if i == 0 {
        return 0;
    }
    let word = is_word_char(chars[i - 1].1);
    while i > 0 && !chars[i - 1].1.is_whitespace() && is_word_char(chars[i - 1].1) == word {
        i -= 1;
    }
    let target_b = chars.get(i).map(|(idx, _)| *idx).unwrap_or(0);
    byte_to_utf16(s, target_b)
}

pub fn move_word_right(s: &str, cursor_u16: usize) -> usize {
    let start_b = utf16_to_byte(s, cursor_u16);
    let chars: Vec<(usize, char)> = s.char_indices().collect();
    let Some(mut i) = chars.iter().position(|(idx, _)| *idx >= start_b) else {
        return utf16_len(s);
    };
    while i < chars.len() && chars[i].1.is_whitespace() {
        i += 1;
    }
    if i >= chars.len() {
        return utf16_len(s);
    }
    let word = is_word_char(chars[i].1);
    while i < chars.len() && !chars[i].1.is_whitespace() && is_word_char(chars[i].1) == word {
        i += 1;
    }
    let target_b = chars.get(i).map(|(idx, _)| *idx).unwrap_or(s.len());
    byte_to_utf16(s, target_b)
}

#[derive(Clone, Copy, Debug)]
struct VisualRow {
    start_b: usize,
    end_b: usize,
}

fn visual_rows(s: &str, wrap_width: Option<usize>) -> Vec<VisualRow> {
    let width_limit = wrap_width.filter(|&w| w >= 8);
    let mut rows = Vec::new();
    let mut pos = 0usize;
    loop {
        let nl = s[pos..].find('\n').map(|o| pos + o);
        let line_end = nl.unwrap_or(s.len());
        if width_limit.is_none() || line_end == pos {
            rows.push(VisualRow {
                start_b: pos,
                end_b: line_end,
            });
        } else if let Some(limit) = width_limit {
            let mut row_start = pos;
            let mut col_w = 0usize;
            for (rel, ch) in s[pos..line_end].char_indices() {
                let w = char_width(ch);
                if col_w > 0 && col_w + w > limit {
                    rows.push(VisualRow {
                        start_b: row_start,
                        end_b: pos + rel,
                    });
                    row_start = pos + rel;
                    col_w = 0;
                }
                col_w += w;
            }
            rows.push(VisualRow {
                start_b: row_start,
                end_b: line_end,
            });
        }
        match nl {
            Some(at) => pos = at + 1,
            None => break,
        }
    }
    rows
}

fn row_index_at(rows: &[VisualRow], cursor_b: usize) -> usize {
    let mut found = 0usize;
    for (i, row) in rows.iter().enumerate() {
        if cursor_b >= row.start_b && cursor_b <= row.end_b {
            found = i;
        }
    }
    found
}

pub fn is_cursor_on_first_row(s: &str, cursor_u16: usize, wrap_width: Option<usize>) -> bool {
    let rows = visual_rows(s, wrap_width);
    row_index_at(&rows, utf16_to_byte(s, cursor_u16)) == 0
}

pub fn is_cursor_on_last_row(s: &str, cursor_u16: usize, wrap_width: Option<usize>) -> bool {
    let rows = visual_rows(s, wrap_width);
    row_index_at(&rows, utf16_to_byte(s, cursor_u16)) + 1 >= rows.len()
}

fn move_vertical(s: &str, cursor_u16: usize, dir: isize, wrap_width: Option<usize>) -> usize {
    let rows = visual_rows(s, wrap_width);
    let cursor_b = utf16_to_byte(s, cursor_u16);
    let idx = row_index_at(&rows, cursor_b) as isize;
    let target_idx = idx + dir;
    if target_idx < 0 {
        return 0;
    }
    if target_idx as usize >= rows.len() {
        return utf16_len(s);
    }
    let cur = rows[idx as usize];
    let tgt = rows[target_idx as usize];
    let target_col: usize = s[cur.start_b..cursor_b].chars().map(char_width).sum();
    let mut w = 0usize;
    for (rel, ch) in s[tgt.start_b..tgt.end_b].char_indices() {
        let cw = char_width(ch);
        if w + cw > target_col {
            return byte_to_utf16(s, tgt.start_b + rel);
        }
        w += cw;
    }
    byte_to_utf16(s, tgt.end_b)
}

/// Apply a native Tern `Edit` event when `edit.len` still matches the draft's UTF-16 length.
pub fn edit_draft(
    draft: &Draft,
    from: usize,
    to: usize,
    text: &str,
    cursor: usize,
    len: usize,
) -> Draft {
    if len != draft.utf16_len() {
        return draft.clone();
    }
    let next = replace_utf16(draft, from, to, text);
    let clamped = floor_utf16(&next.text, cursor);
    Draft {
        text: next.text,
        cursor: clamped,
        anchor: None,
    }
}

pub struct DraftKeyResult {
    pub draft: Draft,
    pub send: bool,
}

pub fn draft_key(draft: &Draft, key: &Key, wrap_width: Option<usize>) -> DraftKeyResult {
    let unchanged = || DraftKeyResult {
        draft: draft.clone(),
        send: false,
    };
    let anchor = draft.anchor.unwrap_or(draft.cursor);
    let low = anchor.min(draft.cursor);
    let high = anchor.max(draft.cursor);
    let has_selection = low != high;

    let insert = |text: &str| DraftKeyResult {
        draft: replace_utf16(draft, low, high, text),
        send: false,
    };
    let move_to = |cursor: usize, extend: bool| DraftKeyResult {
        draft: Draft {
            text: draft.text.clone(),
            cursor,
            anchor: if extend {
                Some(draft.anchor.unwrap_or(draft.cursor))
            } else {
                None
            },
        },
        send: false,
    };

    if key.name == "paste" {
        let cleaned = key
            .text
            .as_deref()
            .unwrap_or("")
            .replace("\r\n", "\n")
            .replace('\r', "\n");
        return insert(&cleaned);
    }
    if key.name == "enter" && !key.ctrl && !key.alt && !key.meta {
        return if key.shift {
            insert("\n")
        } else {
            DraftKeyResult {
                draft: draft.clone(),
                send: true,
            }
        };
    }

    let previous = || prev_char_u16(&draft.text, draft.cursor);
    let next = || next_char_u16(&draft.text, draft.cursor);
    let line_start = || {
        let cursor_b = utf16_to_byte(&draft.text, draft.cursor);
        let line_start_b = draft.text[..cursor_b]
            .rfind('\n')
            .map(|i| i + 1)
            .unwrap_or(0);
        byte_to_utf16(&draft.text, line_start_b)
    };
    let line_end = || {
        let cursor_b = utf16_to_byte(&draft.text, draft.cursor);
        let line_end_b = draft.text[cursor_b..]
            .find('\n')
            .map(|i| cursor_b + i)
            .unwrap_or(draft.text.len());
        byte_to_utf16(&draft.text, line_end_b)
    };
    let total_len = || draft.utf16_len();

    let del_back = || DraftKeyResult {
        draft: replace_utf16(
            draft,
            if has_selection { low } else { previous() },
            high,
            "",
        ),
        send: false,
    };
    let del_fwd = || DraftKeyResult {
        draft: replace_utf16(
            draft,
            low,
            if has_selection { high } else { next() },
            "",
        ),
        send: false,
    };
    let del_word_back = || DraftKeyResult {
        draft: replace_utf16(
            draft,
            if has_selection {
                low
            } else {
                move_word_left(&draft.text, draft.cursor)
            },
            high,
            "",
        ),
        send: false,
    };
    let del_word_fwd = || DraftKeyResult {
        draft: replace_utf16(
            draft,
            low,
            if has_selection {
                high
            } else {
                move_word_right(&draft.text, draft.cursor)
            },
            "",
        ),
        send: false,
    };

    if key.ctrl && !key.alt && !key.meta {
        return match key.name.as_str() {
            "a" => move_to(line_start(), key.shift),
            "e" => move_to(line_end(), key.shift),
            "b" => move_to(
                if !key.shift && has_selection {
                    low
                } else {
                    previous()
                },
                key.shift,
            ),
            "f" => move_to(
                if !key.shift && has_selection {
                    high
                } else {
                    next()
                },
                key.shift,
            ),
            "p" => move_to(move_vertical(&draft.text, draft.cursor, -1, wrap_width), key.shift),
            "n" => move_to(move_vertical(&draft.text, draft.cursor, 1, wrap_width), key.shift),
            "left" => move_to(move_word_left(&draft.text, draft.cursor), key.shift),
            "right" => move_to(move_word_right(&draft.text, draft.cursor), key.shift),
            "home" => move_to(0, key.shift),
            "end" => move_to(total_len(), key.shift),
            "h" => del_back(),
            "d" => del_fwd(),
            "w" | "backspace" => del_word_back(),
            "delete" => del_word_fwd(),
            "k" => {
                let end = line_end();
                let to = if has_selection {
                    high
                } else if draft.cursor == end && end < total_len() {
                    end + 1
                } else {
                    end
                };
                DraftKeyResult {
                    draft: replace_utf16(draft, if has_selection { low } else { draft.cursor }, to, ""),
                    send: false,
                }
            }
            "u" => DraftKeyResult {
                draft: replace_utf16(
                    draft,
                    if has_selection { low } else { line_start() },
                    high,
                    "",
                ),
                send: false,
            },
            _ => unchanged(),
        };
    }

    if key.alt && !key.ctrl && !key.meta {
        return match key.name.as_str() {
            "b" | "left" => move_to(move_word_left(&draft.text, draft.cursor), key.shift),
            "f" | "right" => move_to(move_word_right(&draft.text, draft.cursor), key.shift),
            "backspace" => del_word_back(),
            "d" | "delete" => del_word_fwd(),
            _ => unchanged(),
        };
    }

    if key.meta && !key.ctrl && !key.alt {
        return match key.name.as_str() {
            "a" => {
                let total = total_len();
                if total > 0 {
                    DraftKeyResult {
                        draft: Draft {
                            text: draft.text.clone(),
                            cursor: total,
                            anchor: Some(0),
                        },
                        send: false,
                    }
                } else {
                    unchanged()
                }
            }
            "left" => move_to(line_start(), key.shift),
            "right" => move_to(line_end(), key.shift),
            "up" => move_to(0, key.shift),
            "down" => move_to(total_len(), key.shift),
            "backspace" => DraftKeyResult {
                draft: replace_utf16(
                    draft,
                    if has_selection { low } else { line_start() },
                    high,
                    "",
                ),
                send: false,
            },
            _ => unchanged(),
        };
    }

    if key.ctrl || key.alt || key.meta {
        return unchanged();
    }

    match key.name.as_str() {
        "backspace" => del_back(),
        "delete" => del_fwd(),
        "left" => move_to(
            if !key.shift && has_selection {
                low
            } else {
                previous()
            },
            key.shift,
        ),
        "right" => move_to(
            if !key.shift && has_selection {
                high
            } else {
                next()
            },
            key.shift,
        ),
        "home" => move_to(line_start(), key.shift),
        "end" => move_to(line_end(), key.shift),
        "up" => move_to(move_vertical(&draft.text, draft.cursor, -1, wrap_width), key.shift),
        "down" => move_to(move_vertical(&draft.text, draft.cursor, 1, wrap_width), key.shift),
        _ => match key.typed() {
            Some(text) => insert(text),
            None => unchanged(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_utf16_surrogate_pairs_and_cjk_editing() {
        let mut d = Draft::default();
        // 'a' (1 u16) + U+1F600 (2 u16) + '中' (1 u16) = 4 u16
        d = replace_utf16(&d, 0, 0, "a\u{1F600}中");
        assert_eq!(d.cursor, 4);
        assert_eq!(d.utf16_len(), 4);

        // Move left across '中' -> cursor 3
        d = draft_key(&d, &Key::named("left"), None).draft;
        assert_eq!(d.cursor, 3);
        // Move left across U+1F600 -> cursor 1
        d = draft_key(&d, &Key::named("left"), None).draft;
        assert_eq!(d.cursor, 1);

        // Apply native Tern edit replacing U+1F600 (1..3) with '文'
        d = edit_draft(&d, 1, 3, "文", 2, 4);
        assert_eq!(d.text, "a文中");
        assert_eq!(d.cursor, 2);

        // Word navigation and Ctrl+U clear line
        let mut d2 = Draft {
            text: "hello world".to_string(),
            cursor: utf16_len("hello world"),
            anchor: None,
        };
        d2 = draft_key(&d2, &Key { ctrl: true, ..Key::named("w") }, None).draft;
        assert_eq!(d2.text, "hello ");
        d2 = draft_key(&d2, &Key { ctrl: true, ..Key::named("u") }, None).draft;
        assert_eq!(d2.text, "");
    }
}
