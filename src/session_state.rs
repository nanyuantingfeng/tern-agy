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

    pub fn step_prompt_history(&mut self, history: &[String], direction: i8) -> bool {
        if history.is_empty() {
            return false;
        }
        let st = &mut self.active_state;
        if direction < 0 {
            match st.history_index {
                None => {
                    if !st.draft.text.is_empty() {
                        return false;
                    }
                    st.history_stash = Some(st.draft.clone());
                    st.history_index = Some(history.len() - 1);
                }
                Some(idx) if idx > 0 => {
                    st.history_index = Some(idx - 1);
                }
                Some(_) => return true,
            }
            if let Some(idx) = st.history_index {
                let value = history[idx].clone();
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
        if idx + 1 < history.len() {
            let next_idx = idx + 1;
            st.history_index = Some(next_idx);
            let value = history[next_idx].clone();
            let cursor = utf16_len(&value);
            st.draft = Draft {
                text: value,
                cursor,
                anchor: None,
            };
        } else {
            st.draft = st.history_stash.take().unwrap_or_default();
            st.history_index = None;
        }
        true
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

    pub fn drain_next_queued(&mut self) -> Option<QueuedPrompt> {
        if self.active_state.queued_prompts.is_empty() {
            None
        } else {
            Some(self.active_state.queued_prompts.remove(0))
        }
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

    pub fn user_prompt_history(&self) -> Vec<String> {
        self.active_conversation
            .entries
            .iter()
            .filter_map(|e| match e {
                TranscriptEntry::Message(m) if m.role == MessageRole::User => Some(m.text.clone()),
                _ => None,
            })
            .collect()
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
}
