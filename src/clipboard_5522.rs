use std::collections::HashMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;

/// DEC private mode 5522: enables unsolicited OSC 5522 clipboard paste notifications
/// (so Cmd+V / Ctrl+Shift+V delivers screenshots, images, and text directly via Tern).
pub const ENABLE_PASTE_EVENTS: &[u8] = b"\x1b[?5522h";
pub const DISABLE_PASTE_EVENTS: &[u8] = b"\x1b[?5522l";

const MAX_PASTE_BYTES: usize = 12 * 1024 * 1024;
const CLIENT_NAME_B64: &str = "YWd5eA=="; // base64("agyx")

#[derive(Debug, PartialEq, Eq)]
pub enum Osc5522Action {
    WriteRequest(Vec<u8>),
    PasteImage { mime: String, bytes: Vec<u8> },
    PasteUriList(String),
    PasteText(String),
    FallbackLocalClipboard,
    PasteError(String),
}

#[derive(Default)]
struct PendingOffer {
    mime_bytes: Vec<u8>,
}

#[derive(Default)]
struct PendingRead {
    mime: String,
    bytes: Vec<u8>,
    oversized: bool,
}

#[derive(Default)]
pub struct Osc5522State {
    offers: HashMap<String, PendingOffer>,
    reads: HashMap<String, PendingRead>,
    next_id: u64,
}

impl Osc5522State {
    pub fn new() -> Self {
        Self::default()
    }

    /// Process one incoming `Input::Clipboard(payload)` packet stripped of `ESC ] 5522;` and ST.
    pub fn handle_packet(&mut self, raw: &[u8], accept_images: bool) -> Option<Osc5522Action> {
        let text = std::str::from_utf8(raw).ok()?;
        let (meta_part, payload_part) = match text.split_once(';') {
            Some((m, p)) => (m, p),
            None => (text, ""),
        };

        let mut pkt_type = "";
        let mut status = "";
        let mut pw: Option<&str> = None;
        let mut id: Option<&str> = None;
        let mut mime_b64: Option<&str> = None;

        for pair in meta_part.split(':') {
            if let Some((k, v)) = pair.split_once('=') {
                match k {
                    "type" => pkt_type = v,
                    "status" => status = v,
                    "pw" => pw = Some(v),
                    "id" => id = Some(v),
                    "mime" => mime_b64 = Some(v),
                    _ => {}
                }
            }
        }

        if pkt_type != "read" {
            return None;
        }

        // Branch A: Unsolicited paste notification carrying one-time password `pw=` (no `id=`).
        if let Some(pw_tok) = pw
            && id.is_none()
        {
            return self.handle_offer_packet(pw_tok, status, mime_b64, payload_part, accept_images);
        }

        // Branch B: Response stream for one of our own `type=read:pw=...:name=...:id=...` requests.
        if let Some(req_id) = id {
            return self.handle_read_packet(req_id, status, mime_b64, payload_part);
        }

        None
    }

    fn handle_offer_packet(
        &mut self,
        pw_tok: &str,
        status: &str,
        mime_b64: Option<&str>,
        payload_part: &str,
        accept_images: bool,
    ) -> Option<Osc5522Action> {
        match status {
            "OK" => {
                // Keep offer table bounded in case stale notifications never finish.
                if self.offers.len() > 8 {
                    self.offers.clear();
                }
                self.offers
                    .insert(pw_tok.to_string(), PendingOffer::default());
                None
            }
            "DATA" => {
                let mime_decoded = mime_b64.and_then(decode_utf8_b64).unwrap_or_default();
                if mime_decoded == "."
                    && !payload_part.is_empty()
                    && let Ok(chunk) = BASE64.decode(payload_part.trim())
                {
                    let entry = self.offers.entry(pw_tok.to_string()).or_default();
                    if entry.mime_bytes.len().saturating_add(chunk.len()) <= 64 * 1024 {
                        entry.mime_bytes.extend_from_slice(&chunk);
                    }
                }
                None
            }
            "DONE" => {
                let offer = self.offers.remove(pw_tok)?;
                let mime_list = String::from_utf8_lossy(&offer.mime_bytes);
                let offered: Vec<&str> = mime_list
                    .split_whitespace()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect();
                let Some(chosen) = choose_preferred_mime(&offered, accept_images) else {
                    if accept_images
                        && (offered.is_empty()
                            || offered
                                .iter()
                                .any(|m| m.to_ascii_lowercase().starts_with("image/")))
                    {
                        return Some(Osc5522Action::FallbackLocalClipboard);
                    }
                    return None;
                };
                self.next_id = self.next_id.wrapping_add(1);
                let req_id = format!("p{}", self.next_id);
                if self.reads.len() > 8 {
                    self.reads.clear();
                }
                self.reads.insert(
                    req_id.clone(),
                    PendingRead {
                        mime: chosen.to_string(),
                        bytes: Vec::new(),
                        oversized: false,
                    },
                );
                let chosen_b64 = BASE64.encode(chosen.as_bytes());
                let seq = format!(
                    "\x1b]5522;type=read:pw={pw_tok}:name={CLIENT_NAME_B64}:id={req_id};{chosen_b64}\x1b\\"
                );
                Some(Osc5522Action::WriteRequest(seq.into_bytes()))
            }
            _ => {
                self.offers.remove(pw_tok);
                None
            }
        }
    }

    fn handle_read_packet(
        &mut self,
        req_id: &str,
        status: &str,
        mime_b64: Option<&str>,
        payload_part: &str,
    ) -> Option<Osc5522Action> {
        match status {
            "OK" => None,
            "DATA" => {
                let entry = self.reads.get_mut(req_id)?;
                if let Some(m) = mime_b64.and_then(decode_utf8_b64)
                    && !m.is_empty()
                {
                    entry.mime = m;
                }
                if !entry.oversized
                    && !payload_part.is_empty()
                    && let Ok(chunk) = BASE64.decode(payload_part.trim())
                {
                    if entry.bytes.len().saturating_add(chunk.len()) > MAX_PASTE_BYTES {
                        entry.oversized = true;
                        entry.bytes = Vec::new();
                    } else {
                        entry.bytes.extend_from_slice(&chunk);
                    }
                }
                None
            }
            "DONE" => {
                let entry = self.reads.remove(req_id)?;
                if entry.oversized {
                    return Some(Osc5522Action::PasteError(
                        "Pasted clipboard item exceeds size limit.".to_string(),
                    ));
                }
                if entry.bytes.is_empty() {
                    return None;
                }
                let mime_lower = entry.mime.to_ascii_lowercase();
                if mime_lower.starts_with("image/") {
                    return Some(Osc5522Action::PasteImage {
                        mime: normalize_image_mime(&mime_lower),
                        bytes: entry.bytes,
                    });
                }
                if mime_lower.starts_with("text/uri-list") {
                    let s = String::from_utf8_lossy(&entry.bytes).into_owned();
                    return Some(Osc5522Action::PasteUriList(s));
                }
                let text = String::from_utf8_lossy(&entry.bytes).into_owned();
                Some(Osc5522Action::PasteText(text))
            }
            _ => {
                self.reads.remove(req_id);
                None
            }
        }
    }
}

fn decode_utf8_b64(raw: &str) -> Option<String> {
    let bytes = BASE64.decode(raw.trim()).ok()?;
    String::from_utf8(bytes).ok()
}

fn normalize_image_mime(mime: &str) -> String {
    let base = mime.split(';').next().unwrap_or(mime).trim();
    match base {
        "image/jpg" => "image/jpeg".to_string(),
        other => other.to_string(),
    }
}

pub fn choose_preferred_mime<'a>(offered: &[&'a str], accept_images: bool) -> Option<&'a str> {
    let find_exact = |needle: &str| {
        offered
            .iter()
            .copied()
            .find(|m| m.eq_ignore_ascii_case(needle))
    };

    if accept_images {
        for img in ["image/png", "image/jpeg", "image/jpg", "image/webp", "image/gif"] {
            if let Some(m) = find_exact(img) {
                return Some(m);
            }
        }
        if let Some(m) = find_exact("text/uri-list") {
            return Some(m);
        }
    }

    if let Some(m) = find_exact("text/plain;charset=utf-8") {
        return Some(m);
    }
    if let Some(m) = find_exact("text/plain") {
        return Some(m);
    }
    if let Some(m) = offered
        .iter()
        .copied()
        .find(|m| m.to_ascii_lowercase().starts_with("text/plain"))
    {
        return Some(m);
    }
    if let Some(m) = find_exact("text/uri-list") {
        return Some(m);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_image_mime_when_accepting_images_and_text_in_modals() {
        let offered = ["text/plain", "text/html", "image/png"];
        assert_eq!(choose_preferred_mime(&offered, true), Some("image/png"));
        assert_eq!(choose_preferred_mime(&offered, false), Some("text/plain"));
    }

    #[test]
    fn roundtrips_osc_5522_offer_and_chunked_image_read() {
        let mut st = Osc5522State::new();
        let pw = BASE64.encode(b"secret123");
        let mimes_b64 = BASE64.encode(b"text/plain\nimage/png\n");

        assert_eq!(
            st.handle_packet(format!("type=read:status=OK:pw={pw}").as_bytes(), true),
            None
        );
        assert_eq!(
            st.handle_packet(
                format!("type=read:status=DATA:mime=Lg==:pw={pw};{mimes_b64}").as_bytes(),
                true
            ),
            None
        );
        let req = st.handle_packet(format!("type=read:status=DONE:pw={pw}").as_bytes(), true);
        let Some(Osc5522Action::WriteRequest(bytes)) = req else {
            panic!("expected WriteRequest");
        };
        let req_str = String::from_utf8(bytes).unwrap();
        assert!(req_str.starts_with(&format!("\x1b]5522;type=read:pw={pw}:name={CLIENT_NAME_B64}:id=p1;")));
        assert!(req_str.ends_with(&format!("{}\x1b\\", BASE64.encode(b"image/png"))));

        // Stream PNG bytes back in 2 chunks.
        let mime_png = BASE64.encode(b"image/png");
        let c1 = BASE64.encode(b"\x89PNG");
        let c2 = BASE64.encode(b"\r\n\x1a\n");
        assert_eq!(st.handle_packet(b"type=read:status=OK:id=p1", true), None);
        assert_eq!(
            st.handle_packet(
                format!("type=read:status=DATA:id=p1:mime={mime_png};{c1}").as_bytes(),
                true
            ),
            None
        );
        assert_eq!(
            st.handle_packet(
                format!("type=read:status=DATA:id=p1:mime={mime_png};{c2}").as_bytes(),
                true
            ),
            None
        );
        assert_eq!(
            st.handle_packet(b"type=read:status=DONE:id=p1", true),
            Some(Osc5522Action::PasteImage {
                mime: "image/png".to_string(),
                bytes: b"\x89PNG\r\n\x1a\n".to_vec(),
            })
        );
    }

    #[test]
    fn releases_buffer_on_oversized_paste_and_cleans_up_unknown_error_status() {
        let mut st = Osc5522State::new();
        st.reads.insert(
            "p-big".to_string(),
            PendingRead {
                mime: "text/plain".to_string(),
                bytes: vec![b'x'; MAX_PASTE_BYTES - 1],
                oversized: false,
            },
        );
        let extra = BASE64.encode(b"overflow");
        assert_eq!(
            st.handle_packet(format!("type=read:status=DATA:id=p-big;{extra}").as_bytes(), true),
            None
        );
        let entry = st.reads.get("p-big").expect("entry retained until DONE");
        assert!(entry.oversized);
        assert_eq!(entry.bytes.capacity(), 0);

        // Any unexpected error status cleans up the pending read instead of leaking it.
        assert_eq!(
            st.handle_packet(b"type=read:status=EBUSY:id=p-big", true),
            None
        );
        assert!(!st.reads.contains_key("p-big"));
    }
}
