use std::collections::{HashMap, VecDeque};

use crate::draft::{Draft, utf16_len};
use crate::files::LoadedImageAttachment;
use crate::model::{Conversation, MessageRole, TranscriptEntry};
use crate::permissions::SessionAllowRules;

pub const DEFAULT_HISTORY_VISIBLE: usize = 30;
pub const DEFAULT_MAX_IN_MEMORY_CONVERSATIONS: usize = 6;

#[derive(Debug, Clone)]
pub struct QueuedPrompt {
    pub id: String,
    pub text: String,
    pub files: Vec<String>,
    pub dirs: Vec<String>,
    pub images: Vec<LoadedImageAttachment>,
}

#[derive(Debug, Clone)]
pub struct SessionUiState {
    pub session_id: String,
    pub draft: Draft,
    pub undo_stack: Vec<Draft>,
    pub history_index: Option<usize>,
    pub history_stash: Option<Draft>,
    pub attached_files: Vec<String>,
    pub attached_dirs: Vec<String>,
    pub attached_images: Vec<LoadedImageAttachment>,
    pub queued_prompts: Vec<QueuedPrompt>,
    pub last_prompt: String,
    pub last_images: Vec<LoadedImageAttachment>,
    pub last_files: Vec<String>,
    pub last_dirs: Vec<String>,
    pub thought_fold_overrides: HashMap<String, bool>,
    pub tool_fold_overrides: HashMap<String, bool>,
    pub work_group_overrides: HashMap<String, bool>,
    pub history_visible_count: usize,
    pub session_allow_rules: SessionAllowRules,
}

impl SessionUiState {
    pub fn new(session_id: impl Into<String>, initial_draft: Option<Draft>) -> Self {
        Self {
            session_id: session_id.into(),
            draft: initial_draft.unwrap_or_default(),
            undo_stack: Vec::new(),
            history_index: None,
            history_stash: None,
            attached_files: Vec::new(),
            attached_dirs: Vec::new(),
            attached_images: Vec::new(),
            queued_prompts: Vec::new(),
            last_prompt: String::new(),
            last_images: Vec::new(),
            last_files: Vec::new(),
            last_dirs: Vec::new(),
            thought_fold_overrides: HashMap::new(),
            tool_fold_overrides: HashMap::new(),
            work_group_overrides: HashMap::new(),
            history_visible_count: DEFAULT_HISTORY_VISIBLE,
            session_allow_rules: SessionAllowRules::default(),
        }
    }
}

pub struct SessionStateManager {
    max_in_memory: usize,
    ui_states: HashMap<String, SessionUiState>,
    conversations: HashMap<String, Conversation>,
    lru: VecDeque<String>,
    active_session_id: String,
    active_state: SessionUiState,
    active_conversation: Conversation,
    queue_sequence: u64,
}

impl SessionStateManager {
    pub fn new(initial_draft: Option<Draft>, max_in_memory: usize) -> Self {
        Self {
            max_in_memory: max_in_memory.max(1),
            ui_states: HashMap::new(),
            conversations: HashMap::new(),
            lru: VecDeque::new(),
            active_session_id: String::new(),
            active_state: SessionUiState::new("", initial_draft),
            active_conversation: Conversation::new(),
            queue_sequence: 0,
        }
    }

    pub fn active_session_id(&self) -> &str {
        &self.active_session_id
    }

    pub fn active(&self) -> &SessionUiState {
        &self.active_state
    }

    pub fn active_mut(&mut self) -> &mut SessionUiState {
        &mut self.active_state
    }

    pub fn conversation(&self) -> &Conversation {
        &self.active_conversation
    }

    pub fn conversation_mut(&mut self) -> &mut Conversation {
        &mut self.active_conversation
    }

    /// Switch the active session, returning any session IDs evicted from memory.
    pub fn switch_session(&mut self, next_id: String, fresh_conversation: bool) -> Vec<String> {
        if self.active_session_id.is_empty() {
            self.active_session_id = next_id.clone();
            self.active_state.session_id = next_id.clone();
            self.touch_lru(&next_id);
            return Vec::new();
        }
        if self.active_session_id == next_id {
            if fresh_conversation {
                self.active_conversation = Conversation::new();
            }
            self.touch_lru(&next_id);
            return Vec::new();
        }

        // Save outgoing active state + conversation.
        let prev_id = std::mem::replace(&mut self.active_session_id, next_id.clone());
        let prev_state = std::mem::replace(
            &mut self.active_state,
            self.ui_states
                .remove(&next_id)
                .unwrap_or_else(|| SessionUiState::new(next_id.clone(), None)),
        );
        self.ui_states.insert(prev_id.clone(), prev_state);

        let next_conv = if fresh_conversation {
            self.conversations.remove(&next_id);
            Conversation::new()
        } else {
            self.conversations
                .remove(&next_id)
                .unwrap_or_default()
        };
        let prev_conv = std::mem::replace(&mut self.active_conversation, next_conv);
        self.conversations.insert(prev_id.clone(), prev_conv);
        self.touch_lru(&prev_id);
        self.touch_lru(&next_id);
        self.evict_oldest()
    }

    pub fn delete_session(&mut self, session_id: &str) -> bool {
        if session_id.is_empty() || session_id == self.active_session_id {
            return false;
        }
        let a = self.conversations.remove(session_id).is_some();
        let b = self.ui_states.remove(session_id).is_some();
        self.lru.retain(|id| id != session_id);
        a || b
    }

    pub fn record_undo(&mut self, prev: Draft, next: &Draft) {
        if prev.text == next.text {
            return;
        }
        let stack = &mut self.active_state.undo_stack;
        stack.push(prev);
        if stack.len() > 50 {
            stack.remove(0);
        }
        self.active_state.history_index = None;
        self.active_state.history_stash = None;
    }

    pub fn apply_undo(&mut self) -> Option<Draft> {
        let prev = self.active_state.undo_stack.pop()?;
        self.active_state.draft = prev.clone();
        self.active_state.history_index = None;
        self.active_state.history_stash = None;
        Some(prev)
    }

    pub fn step_active_prompt_history(&mut self, direction: i8) -> bool {
        let user_count = self
            .active_conversation
            .entries
            .iter()
            .filter(|e| matches!(e, TranscriptEntry::Message(m) if m.role == MessageRole::User))
            .count();
        if user_count == 0 {
            return false;
        }
        fn nth_user_prompt(conv: &Conversation, idx: usize) -> Option<&str> {
            conv.entries
                .iter()
                .filter_map(|e| match e {
                    TranscriptEntry::Message(m) if m.role == MessageRole::User => {
                        Some(m.text.as_str())
                    }
                    _ => None,
                })
                .nth(idx)
        }

        let st = &mut self.active_state;
        if direction < 0 {
            match st.history_index {
                None => {
                    if !st.draft.text.is_empty() {
                        return false;
                    }
                    st.history_stash = Some(st.draft.clone());
                    st.history_index = Some(user_count - 1);
                }
                Some(idx) if idx > 0 => {
                    st.history_index = Some(idx - 1);
                }
                Some(_) => return true,
            }
            if let Some(idx) = st.history_index
                && let Some(raw) = nth_user_prompt(&self.active_conversation, idx)
            {
                let value = raw.to_string();
                let cursor = utf16_len(&value);
                st.draft = Draft {
                    text: value,
                    cursor,
                    anchor: None,
                };
            }
            return true;
        }

        let Some(idx) = st.history_index else {
            return false;
        };
        if idx + 1 < user_count {
            let next_idx = idx + 1;
            st.history_index = Some(next_idx);
            if let Some(raw) = nth_user_prompt(&self.active_conversation, next_idx) {
                let value = raw.to_string();
                let cursor = utf16_len(&value);
                st.draft = Draft {
                    text: value,
                    cursor,
                    anchor: None,
                };
            }
        } else {
            st.draft = st.history_stash.take().unwrap_or_default();
            st.history_index = None;
        }
        true
    }

    pub fn is_retained_session(&self, session_id: &str) -> bool {
        !session_id.is_empty()
            && (self.active_session_id == session_id
                || self.ui_states.contains_key(session_id)
                || self.conversations.contains_key(session_id))
    }

    pub fn enqueue_prompt(
        &mut self,
        text: String,
        files: Vec<String>,
        dirs: Vec<String>,
        images: Vec<LoadedImageAttachment>,
    ) {
        self.queue_sequence += 1;
        self.active_state.queued_prompts.push(QueuedPrompt {
            id: format!("q-{}", self.queue_sequence),
            text,
            files,
            dirs,
            images,
        });
    }

    pub fn enqueue_prompt_front(&mut self, item: QueuedPrompt) {
        self.active_state.queued_prompts.insert(0, item);
    }

    pub fn drain_next_queued(&mut self) -> Option<QueuedPrompt> {
        if self.active_state.queued_prompts.is_empty() {
            None
        } else {
            Some(self.active_state.queued_prompts.remove(0))
        }
    }

    /// Drains all queued prompts and merges them into a single prompt, preserving order
    /// and deduplicating file, directory, and image attachments.
    pub fn drain_all_queued(&mut self) -> Option<QueuedPrompt> {
        if self.active_state.queued_prompts.is_empty() {
            return None;
        }
        let items = std::mem::take(&mut self.active_state.queued_prompts);
        combine_queued_prompts(items)
    }

    pub fn pull_queued_at(&mut self, idx: usize) -> Option<QueuedPrompt> {
        if idx >= self.active_state.queued_prompts.len() {
            return None;
        }
        let pulled = self.active_state.queued_prompts.remove(idx);
        let cursor = utf16_len(&pulled.text);
        self.active_state.draft = Draft {
            text: pulled.text.clone(),
            cursor,
            anchor: None,
        };
        self.active_state.attached_files = pulled.files.clone();
        self.active_state.attached_dirs = pulled.dirs.clone();
        self.active_state.attached_images = pulled.images.clone();
        Some(pulled)
    }

    pub fn drop_queued_at(&mut self, idx: usize) -> Option<QueuedPrompt> {
        if idx >= self.active_state.queued_prompts.len() {
            None
        } else {
            Some(self.active_state.queued_prompts.remove(idx))
        }
    }

    pub fn move_queued(&mut self, from: usize, to: usize) -> bool {
        let len = self.active_state.queued_prompts.len();
        if from >= len || to >= len || from == to {
            return false;
        }
        let item = self.active_state.queued_prompts.remove(from);
        self.active_state.queued_prompts.insert(to, item);
        true
    }

    pub fn clear_pending_draft_inputs(&mut self) {
        self.active_state.draft = Draft::default();
        self.active_state.undo_stack.clear();
        self.active_state.history_index = None;
        self.active_state.history_stash = None;
        self.active_state.attached_files.clear();
        self.active_state.attached_dirs.clear();
        self.active_state.attached_images.clear();
    }

    /// Take the pending draft text and attachments without cloning the rest of `SessionUiState`,
    /// resetting the active composer draft/undo/attachment state in place.
    pub fn take_pending_draft_inputs(
        &mut self,
    ) -> (String, Vec<String>, Vec<String>, Vec<LoadedImageAttachment>) {
        let text = std::mem::take(&mut self.active_state.draft.text);
        self.active_state.draft = Draft::default();
        self.active_state.undo_stack.clear();
        self.active_state.history_index = None;
        self.active_state.history_stash = None;
        let files = std::mem::take(&mut self.active_state.attached_files);
        let dirs = std::mem::take(&mut self.active_state.attached_dirs);
        let images = std::mem::take(&mut self.active_state.attached_images);
        (text, files, dirs, images)
    }

    /// Collect all live image blob keys referenced by the active and cached in-memory sessions.
    pub fn collect_live_image_blob_keys(&self, out: &mut std::collections::HashSet<String>) {
        let collect_state = |st: &SessionUiState, out: &mut std::collections::HashSet<String>| {
            for img in &st.attached_images {
                out.insert(format!("att:{}", img.path));
            }
            for img in &st.last_images {
                out.insert(format!("att:{}", img.path));
            }
            for q in &st.queued_prompts {
                for img in &q.images {
                    out.insert(format!("att:{}", img.path));
                }
            }
        };
        let collect_conv =
            |sid: &str, conv: &Conversation, out: &mut std::collections::HashSet<String>| {
                for entry in &conv.entries {
                    if let TranscriptEntry::Message(m) = entry {
                        for i in 0..m.images.len() {
                            out.insert(format!("{sid}:{}:img:{i}", m.id));
                        }
                    }
                }
            };

        collect_state(&self.active_state, out);
        collect_conv(&self.active_session_id, &self.active_conversation, out);
        for (sid, st) in &self.ui_states {
            collect_state(st, out);
            if let Some(conv) = self.conversations.get(sid) {
                collect_conv(sid, conv, out);
            }
        }
        for (sid, conv) in &self.conversations {
            if !self.ui_states.contains_key(sid) {
                collect_conv(sid, conv, out);
            }
        }
    }

    pub fn set_retry_payload(
        &mut self,
        prompt: String,
        images: Vec<LoadedImageAttachment>,
        files: Vec<String>,
        dirs: Vec<String>,
    ) {
        self.active_state.last_prompt = prompt;
        self.active_state.last_images = images;
        self.active_state.last_files = files;
        self.active_state.last_dirs = dirs;
    }

    fn touch_lru(&mut self, id: &str) {
        self.lru.retain(|existing| existing != id);
        self.lru.push_back(id.to_string());
    }

    fn evict_oldest(&mut self) -> Vec<String> {
        let mut evicted = Vec::new();
        let mut attempts = self.lru.len();
        while (self.conversations.len() + 1 > self.max_in_memory
            || self.ui_states.len() + 1 > self.max_in_memory)
            && attempts > 0
        {
            attempts -= 1;
            let Some(oldest) = self.lru.pop_front() else {
                break;
            };
            if oldest == self.active_session_id {
                self.lru.push_back(oldest);
                continue;
            }
            let removed_conv = self.conversations.remove(&oldest).is_some();
            let removed_ui = self.ui_states.remove(&oldest).is_some();
            if removed_conv || removed_ui {
                evicted.push(oldest);
            }
        }
        evicted
    }
}

/// Combines one or more queued prompts into a single prompt in order, deduplicating
/// attached files, directories, and images (by path).
pub fn combine_queued_prompts(items: Vec<QueuedPrompt>) -> Option<QueuedPrompt> {
    if items.is_empty() {
        return None;
    }
    if items.len() == 1 {
        return items.into_iter().next();
    }
    let mut id = String::new();
    let mut texts: Vec<String> = Vec::with_capacity(items.len());
    let mut files: Vec<String> = Vec::new();
    let mut seen_files = std::collections::HashSet::new();
    let mut dirs: Vec<String> = Vec::new();
    let mut seen_dirs = std::collections::HashSet::new();
    let mut images: Vec<LoadedImageAttachment> = Vec::new();
    let mut seen_images = std::collections::HashSet::new();

    for item in items {
        if id.is_empty() {
            id = item.id;
        }
        let trimmed = item.text.trim();
        if !trimmed.is_empty() {
            texts.push(trimmed.to_string());
        }
        for f in item.files {
            if seen_files.insert(f.clone()) {
                files.push(f);
            }
        }
        for d in item.dirs {
            if seen_dirs.insert(d.clone()) {
                dirs.push(d);
            }
        }
        for mut img in item.images {
            if seen_images.insert(img.path.clone()) {
                img.index = Some(images.len() + 1);
                images.push(img);
            }
        }
    }

    Some(QueuedPrompt {
        id,
        text: texts.join("\n\n---\n\n"),
        files,
        dirs,
        images,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evict_oldest_clears_both_conversations_and_ui_states() {
        let mut mgr = SessionStateManager::new(None, 2);
        mgr.switch_session("s1".into(), false);
        mgr.active_mut().last_prompt = "prompt-1".into();
        mgr.switch_session("s2".into(), false);
        mgr.active_mut().last_prompt = "prompt-2".into();
        let evicted = mgr.switch_session("s3".into(), false);

        assert_eq!(evicted, vec!["s1".to_string()]);
        assert!(mgr.conversations.len() < 2);
        assert!(mgr.ui_states.len() < 2);
        assert!(!mgr.conversations.contains_key("s1"));
        assert!(!mgr.ui_states.contains_key("s1"));
    }

    #[test]
    fn evict_oldest_skips_active_session_if_at_front() {
        let mut mgr = SessionStateManager::new(None, 2);
        mgr.switch_session("s1".into(), false);
        mgr.switch_session("s2".into(), false);
        // Simulate active session accidentally at front of LRU.
        mgr.lru.push_front("s2".into());
        let evicted = mgr.switch_session("s3".into(), false);
        assert!(!evicted.contains(&"s3".to_string()));
        assert!(mgr.conversations.len() < 2);
        assert!(mgr.ui_states.len() < 2);
    }

    #[test]
    fn drain_all_queued_merges_texts_and_deduplicates_attachments() {
        let mut mgr = SessionStateManager::new(None, 4);
        let img1 = LoadedImageAttachment {
            path: "a.png".into(),
            mime_type: "image/png".into(),
            data: "AAAA".into(),
            size: 3,
            width: Some(10),
            height: Some(10),
            index: Some(1),
        };
        let img2 = LoadedImageAttachment {
            path: "b.png".into(),
            mime_type: "image/png".into(),
            data: "BBBB".into(),
            size: 3,
            width: Some(10),
            height: Some(10),
            index: Some(1),
        };
        mgr.enqueue_prompt(
            "First follow-up".into(),
            vec!["src/a.rs".into(), "src/b.rs".into()],
            vec!["src/".into()],
            vec![img1.clone()],
        );
        mgr.enqueue_prompt(
            "Second follow-up".into(),
            vec!["src/b.rs".into(), "src/c.rs".into()],
            vec!["src/".into(), "docs/".into()],
            vec![img1, img2],
        );

        let merged = mgr.drain_all_queued().expect("merged batch");
        assert!(mgr.active().queued_prompts.is_empty());
        assert_eq!(merged.text, "First follow-up\n\n---\n\nSecond follow-up");
        assert_eq!(merged.files, vec!["src/a.rs", "src/b.rs", "src/c.rs"]);
        assert_eq!(merged.dirs, vec!["src/", "docs/"]);
        assert_eq!(merged.images.len(), 2);
        assert_eq!(merged.images[0].path, "a.png");
        assert_eq!(merged.images[0].index, Some(1));
        assert_eq!(merged.images[1].path, "b.png");
        assert_eq!(merged.images[1].index, Some(2));
    }

    #[test]
    fn step_active_prompt_history_navigates_without_full_clone_and_tracks_retention() {
        use agent_client_protocol::schema::v1::{ContentBlock, ContentChunk, SessionUpdate, TextContent};

        let mut mgr = SessionStateManager::new(None, 2);
        mgr.switch_session("s1".into(), false);
        mgr.conversation_mut().start_prompt("first prompt".into(), None, 10);
        mgr.conversation_mut().update(
            &SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(
                TextContent::new("agent reply"),
            ))),
            20,
            None,
        );
        mgr.conversation_mut().start_prompt("second prompt".into(), None, 30);

        // Non-empty unsent draft blocks accidental Up-arrow overwrite.
        mgr.active_mut().draft.text = "unsent".into();
        assert!(!mgr.step_active_prompt_history(-1));
        assert_eq!(mgr.active().draft.text, "unsent");

        mgr.active_mut().draft = Draft::default();
        assert!(mgr.step_active_prompt_history(-1));
        assert_eq!(mgr.active().draft.text, "second prompt");
        assert!(mgr.step_active_prompt_history(-1));
        assert_eq!(mgr.active().draft.text, "first prompt");
        assert!(mgr.step_active_prompt_history(1));
        assert_eq!(mgr.active().draft.text, "second prompt");
        assert!(mgr.step_active_prompt_history(1));
        assert_eq!(mgr.active().draft.text, "");

        mgr.switch_session("s2".into(), false);
        assert!(mgr.is_retained_session("s1"));
        assert!(mgr.is_retained_session("s2"));
        mgr.switch_session("s3".into(), false);
        assert!(!mgr.is_retained_session("s1"));
        assert!(mgr.is_retained_session("s2"));
        assert!(mgr.is_retained_session("s3"));
    }
}
