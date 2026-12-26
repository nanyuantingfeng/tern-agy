use std::borrow::Cow;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use agent_client_protocol::schema::v1::{
    CompactionStatus, ContentBlock, EmbeddedResourceResource, NoticeSeverity, PlanEntry,
    SessionUpdate, ToolCall, ToolCallStatus, ToolCallUpdate,
};
use agent_client_protocol::schema::MaybeUndefined;

use crate::ui_format::{
    CachedToolRender, build_cached_tool_render_for_call, summarize_thought_topic,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineImage {
    pub data: String,
    pub mime_type: String,
    pub blob_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageRole {
    User,
    Agent,
}

#[derive(Debug, Clone)]
pub struct ChatMessage {
    pub id: String,
    pub role: MessageRole,
    pub message_id: Option<String>,
    pub text: String,
    pub time: Option<String>,
    pub images: Vec<InlineImage>,
}

/// Lazily populated per-`ThoughtEntry` topic summary cache, cleared when new chunks stream in.
#[derive(Default)]
pub struct ThoughtCache {
    topic_68: OnceLock<Option<String>>,
}

impl std::fmt::Debug for ThoughtCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ThoughtCache")
            .field("populated", &self.topic_68.get().is_some())
            .finish()
    }
}

impl Clone for ThoughtCache {
    fn clone(&self) -> Self {
        let next = OnceLock::new();
        if let Some(existing) = self.topic_68.get() {
            let _ = next.set(existing.clone());
        }
        Self { topic_68: next }
    }
}

#[derive(Debug, Clone)]
pub struct ThoughtEntry {
    pub id: String,
    pub text: String,
    pub started_at: u64,
    pub ended_at: Option<u64>,
    pub cache: ThoughtCache,
}

impl ThoughtEntry {
    pub fn invalidate_cache(&mut self) {
        self.cache = ThoughtCache::default();
    }

    pub fn cached_topic(&self) -> Option<&str> {
        self.cache
            .topic_68
            .get_or_init(|| summarize_thought_topic(&self.text, 68))
            .as_deref()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolApproval {
    Once,
    Always,
    Denied,
}

/// Lazily populated per-`ToolStep` render cache (summary, diffs, body previews, shared call `Arc`).
/// Cleared automatically whenever `Conversation` mutates the underlying `ToolCallUpdate`.
#[derive(Default)]
pub struct ToolStepCache {
    inner: OnceLock<Arc<CachedToolRender>>,
}

impl ToolStepCache {
    pub fn get_or_build<'a, F>(&self, cwd: &Path, get_call: F) -> Arc<CachedToolRender>
    where
        F: FnOnce() -> &'a ToolCallUpdate,
    {
        if let Some(cached) = self.inner.get()
            && cached.cwd == cwd
        {
            return Arc::clone(cached);
        }
        let built = Arc::new(build_cached_tool_render_for_call(get_call(), cwd));
        let _ = self.inner.set(Arc::clone(&built));
        built
    }
}

impl std::fmt::Debug for ToolStepCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolStepCache")
            .field("populated", &self.inner.get().is_some())
            .finish()
    }
}

impl Clone for ToolStepCache {
    fn clone(&self) -> Self {
        let next = OnceLock::new();
        if let Some(existing) = self.inner.get() {
            let _ = next.set(Arc::clone(existing));
        }
        Self { inner: next }
    }
}

#[derive(Debug, Clone)]
pub struct ToolStep {
    pub id: String,
    pub call: Arc<ToolCallUpdate>,
    pub approved: Option<ToolApproval>,
    pub started_at: Option<u64>,
    pub ended_at: Option<u64>,
    pub cache: ToolStepCache,
}

impl ToolStep {
    pub fn invalidate_cache(&mut self) {
        self.cache = ToolStepCache::default();
    }

    pub fn cached_render(&self, cwd: &Path) -> Arc<CachedToolRender> {
        self.cache.get_or_build(cwd, || &self.call)
    }
}

#[derive(Debug, Clone)]
pub struct AgentPlan {
    pub id: String,
    pub entries: Vec<PlanEntry>,
}

#[derive(Debug, Clone)]
pub struct NoticeEntry {
    pub id: String,
    pub text: String,
    pub error: bool,
    pub retryable: bool,
    pub title: Option<String>,
    pub items: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
pub struct CompactionEntry {
    pub id: String,
    pub status: CompactionStatus,
    pub text: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub enum TranscriptEntry {
    Message(ChatMessage),
    Thought(ThoughtEntry),
    Tool(Box<ToolStep>),
    Plan(AgentPlan),
    Notice(NoticeEntry),
    Compaction(CompactionEntry),
}

impl TranscriptEntry {
    pub fn id(&self) -> &str {
        match self {
            Self::Message(m) => &m.id,
            Self::Thought(t) => &t.id,
            Self::Tool(t) => &t.id,
            Self::Plan(p) => &p.id,
            Self::Notice(n) => &n.id,
            Self::Compaction(c) => &c.id,
        }
    }
}

pub fn content_text_cow(content: &ContentBlock) -> Cow<'_, str> {
    match content {
        ContentBlock::Text(t) => Cow::Borrowed(t.text.as_str()),
        ContentBlock::ResourceLink(l) => {
            let label = l.title.as_deref().unwrap_or(&l.name);
            Cow::Owned(format!("{label}\n{}", l.uri))
        }
        ContentBlock::Resource(r) => match &r.resource {
            EmbeddedResourceResource::TextResourceContents(t) => {
                Cow::Owned(format!("{}\n{}", t.uri, t.text))
            }
            EmbeddedResourceResource::BlobResourceContents(b) => {
                Cow::Owned(format!("{} (binary resource)", b.uri))
            }
            _ => Cow::Borrowed(""),
        },
        ContentBlock::Image(i) => Cow::Owned(format!("[Image: {}]", i.mime_type)),
        ContentBlock::Audio(a) => Cow::Owned(format!("[Audio: {}]", a.mime_type)),
        _ => Cow::Borrowed(""),
    }
}

pub fn content_text(content: &ContentBlock) -> String {
    content_text_cow(content).into_owned()
}

#[derive(Debug, Default)]
pub struct Conversation {
    pub entries: Vec<TranscriptEntry>,
    tools: HashMap<String, usize>,
    messages: HashMap<String, usize>,
    compactions: HashMap<String, usize>,
    plan_index: Option<usize>,
    active_thought_index: Option<usize>,
    pending_image_blobs: bool,
    sequence: u64,
    revision: u64,
}

impl Conversation {
    pub fn new() -> Self {
        Self::default()
    }

    fn next_id(&mut self) -> String {
        self.sequence += 1;
        format!("entry-{}", self.sequence)
    }

    fn touch(&mut self) {
        self.revision += 1;
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn has_pending_image_blobs(&self) -> bool {
        self.pending_image_blobs
    }

    pub fn set_pending_image_blobs(&mut self, pending: bool) {
        self.pending_image_blobs = pending;
    }

    pub fn current_plan(&self) -> Option<&AgentPlan> {
        let idx = self.plan_index?;
        match self.entries.get(idx)? {
            TranscriptEntry::Plan(p) => Some(p),
            _ => None,
        }
    }

    pub fn get_tool_mut(&mut self, tool_call_id: &str) -> Option<&mut ToolStep> {
        let idx = *self.tools.get(tool_call_id)?;
        match self.entries.get_mut(idx)? {
            TranscriptEntry::Tool(step) => Some(step),
            _ => None,
        }
    }

    fn close_thought(&mut self, now_ms: u64) {
        if let Some(idx) = self.active_thought_index.take()
            && let Some(TranscriptEntry::Thought(thought)) = self.entries.get_mut(idx)
            && thought.ended_at.is_none()
        {
            thought.ended_at = Some(now_ms);
            self.touch();
        }
    }

    pub fn finish_turn(&mut self, now_ms: u64, aborted: bool) {
        self.close_thought(now_ms);
        let mut changed = false;
        for entry in &mut self.entries {
            if let TranscriptEntry::Tool(step) = entry {
                let active = matches!(
                    step.call.fields.status,
                    None | Some(ToolCallStatus::Pending) | Some(ToolCallStatus::InProgress)
                );
                if active {
                    // Drop cached render reference first so `Arc::make_mut` mutates in place.
                    step.invalidate_cache();
                    Arc::make_mut(&mut step.call).fields.status = Some(if aborted {
                        ToolCallStatus::Failed
                    } else {
                        ToolCallStatus::Completed
                    });
                    if step.started_at.is_some() && step.ended_at.is_none() {
                        step.ended_at = Some(now_ms);
                    }
                    changed = true;
                }
            }
        }
        if changed {
            self.touch();
        }
    }

    pub fn start_prompt(&mut self, text: String, time: Option<String>, now_ms: u64) {
        self.close_thought(now_ms);
        self.messages.clear();
        self.plan_index = None;
        let id = self.next_id();
        self.entries.push(TranscriptEntry::Message(ChatMessage {
            id,
            role: MessageRole::User,
            message_id: None,
            text,
            time,
            images: Vec::new(),
        }));
        self.touch();
    }

    pub fn notice(&mut self, text: impl Into<String>, error: bool, retryable: bool, now_ms: u64) {
        self.close_thought(now_ms);
        let id = self.next_id();
        self.entries.push(TranscriptEntry::Notice(NoticeEntry {
            id,
            text: text.into(),
            error,
            retryable,
            title: None,
            items: Vec::new(),
        }));
        self.touch();
    }

    pub fn record_follow_up_response(
        &mut self,
        title: String,
        items: Vec<(String, String)>,
        text: String,
        now_ms: u64,
    ) {
        self.close_thought(now_ms);
        let id = self.next_id();
        self.entries.push(TranscriptEntry::Notice(NoticeEntry {
            id,
            text,
            error: false,
            retryable: false,
            title: Some(title),
            items,
        }));
        self.touch();
    }

    pub fn upsert_tool(&mut self, update: ToolCallUpdate, now_ms: u64) -> usize {
        let call_id = update.tool_call_id.0.to_string();
        let idx = if let Some(&existing_idx) = self.tools.get(&call_id) {
            existing_idx
        } else {
            let initial_active = matches!(
                update.fields.status,
                None | Some(ToolCallStatus::Pending) | Some(ToolCallStatus::InProgress)
            );
            let id = self.next_id();
            let idx = self.entries.len();
            self.entries.push(TranscriptEntry::Tool(Box::new(ToolStep {
                id,
                call: Arc::new(ToolCallUpdate::new(
                    update.tool_call_id.clone(),
                    agent_client_protocol::schema::v1::ToolCallUpdateFields::new(),
                )),
                approved: None,
                started_at: initial_active.then_some(now_ms),
                ended_at: None,
                cache: ToolStepCache::default(),
            })));
            self.tools.insert(call_id, idx);
            idx
        };

        if let Some(TranscriptEntry::Tool(step)) = self.entries.get_mut(idx) {
            // Invalidate render cache before `Arc::make_mut` so `strong_count` returns to 1
            // and fields mutate in place without cloning large diffs or tool outputs.
            step.invalidate_cache();
            let src = update.fields;
            let dst = &mut Arc::make_mut(&mut step.call).fields;
            if let Some(title) = src.title {
                dst.title = Some(title);
            }
            if let Some(kind) = src.kind {
                dst.kind = Some(kind);
            }
            if let Some(name) = src.name {
                dst.name = Some(name);
            }
            if let Some(status) = src.status {
                dst.status = Some(status);
            }
            if let Some(content) = src.content {
                dst.content = Some(content);
            }
            if let Some(locations) = src.locations {
                dst.locations = Some(locations);
            }
            if let Some(raw_input) = src.raw_input {
                dst.raw_input = Some(raw_input);
            }
            if let Some(raw_output) = src.raw_output {
                dst.raw_output = Some(raw_output);
            }
            if step.started_at.is_some()
                && step.ended_at.is_none()
                && matches!(
                    dst.status,
                    Some(ToolCallStatus::Completed) | Some(ToolCallStatus::Failed)
                )
            {
                step.ended_at = Some(now_ms);
            }
        }
        self.touch();
        idx
    }

    #[cfg(test)]
    pub fn update(&mut self, update: &SessionUpdate, now_ms: u64, time: Option<String>) {
        let _ = self.update_with_lazy_time(update, now_ms, || time);
    }

    /// Apply a `SessionUpdate`, evaluating `make_time` only when creating a new `ChatMessage`,
    /// and returning the number of streamed agent characters (for live throughput telemetry).
    pub fn update_with_lazy_time<F>(
        &mut self,
        update: &SessionUpdate,
        now_ms: u64,
        make_time: F,
    ) -> u64
    where
        F: FnOnce() -> Option<String>,
    {
        let mut streamed_chars = 0u64;
        match update {
            SessionUpdate::AgentThoughtChunk(chunk) => {
                let text = content_text_cow(&chunk.content);
                if text.is_empty() {
                    return 0;
                }
                streamed_chars = text.chars().count() as u64;
                let reuse = self
                    .active_thought_index
                    .is_some_and(|idx| idx + 1 == self.entries.len());
                if !reuse {
                    self.close_thought(now_ms);
                    let id = self.next_id();
                    let idx = self.entries.len();
                    self.entries.push(TranscriptEntry::Thought(ThoughtEntry {
                        id,
                        text: String::new(),
                        started_at: now_ms,
                        ended_at: None,
                        cache: ThoughtCache::default(),
                    }));
                    self.active_thought_index = Some(idx);
                }
                if let Some(idx) = self.active_thought_index
                    && let Some(TranscriptEntry::Thought(thought)) = self.entries.get_mut(idx)
                {
                    thought.text.push_str(&text);
                    thought.invalidate_cache();
                }
                self.touch();
            }
            SessionUpdate::AgentMessageChunk(chunk) | SessionUpdate::UserMessageChunk(chunk) => {
                self.close_thought(now_ms);
                let role = if matches!(update, SessionUpdate::AgentMessageChunk(_)) {
                    MessageRole::Agent
                } else {
                    MessageRole::User
                };
                let role_prefix = match role {
                    MessageRole::Agent => "agent",
                    MessageRole::User => "user",
                };
                let msg_id = chunk.message_id.as_ref().map(|m| m.0.to_string());
                let map_key = msg_id.as_ref().map(|m| format!("{role_prefix}:{m}"));

                let target_idx = if let Some(key) = &map_key {
                    self.messages.get(key).copied()
                } else {
                    match self.entries.last() {
                        Some(TranscriptEntry::Message(m))
                            if m.role == role && m.message_id.is_none() =>
                        {
                            Some(self.entries.len() - 1)
                        }
                        _ => None,
                    }
                };

                let idx = match target_idx {
                    Some(i) => i,
                    None => {
                        let id = self.next_id();
                        let i = self.entries.len();
                        self.entries.push(TranscriptEntry::Message(ChatMessage {
                            id,
                            role,
                            message_id: msg_id,
                            text: String::new(),
                            time: make_time(),
                            images: Vec::new(),
                        }));
                        if let Some(key) = map_key {
                            self.messages.insert(key, i);
                        }
                        i
                    }
                };

                if let Some(TranscriptEntry::Message(msg)) = self.entries.get_mut(idx) {
                    if let ContentBlock::Image(img) = &chunk.content {
                        if role == MessageRole::Agent {
                            streamed_chars = content_text_cow(&chunk.content).chars().count() as u64;
                        }
                        msg.images.push(InlineImage {
                            data: img.data.clone(),
                            mime_type: img.mime_type.clone(),
                            blob_id: None,
                        });
                        self.pending_image_blobs = true;
                    } else {
                        let text = content_text_cow(&chunk.content);
                        if role == MessageRole::Agent {
                            streamed_chars = text.chars().count() as u64;
                        }
                        msg.text.push_str(&text);
                    }
                }
                self.touch();
            }
            SessionUpdate::ToolCall(tc) => {
                self.close_thought(now_ms);
                let converted: ToolCallUpdate = ToolCall::clone(tc).into();
                self.upsert_tool(converted, now_ms);
            }
            SessionUpdate::ToolCallUpdate(tcu) => {
                self.close_thought(now_ms);
                self.upsert_tool(tcu.clone(), now_ms);
            }
            SessionUpdate::Plan(plan) => {
                self.close_thought(now_ms);
                let idx = match self.plan_index {
                    Some(i) => i,
                    None => {
                        let id = self.next_id();
                        let i = self.entries.len();
                        self.entries.push(TranscriptEntry::Plan(AgentPlan {
                            id,
                            entries: Vec::new(),
                        }));
                        self.plan_index = Some(i);
                        i
                    }
                };
                if let Some(TranscriptEntry::Plan(p)) = self.entries.get_mut(idx) {
                    p.entries = plan.entries.clone();
                }
                self.touch();
            }
            SessionUpdate::Notice(notice) => {
                let text = match &notice.description {
                    Some(desc) if !desc.is_empty() => format!("{}: {desc}", notice.title),
                    _ => notice.title.clone(),
                };
                let is_error = notice.severity == NoticeSeverity::Error;
                self.notice(text, is_error, false, now_ms);
            }
            SessionUpdate::CompactionUpdate(cu) => {
                self.close_thought(now_ms);
                let cid = cu.compaction_id.0.to_string();
                let idx = match self.compactions.get(&cid).copied() {
                    Some(i) => i,
                    None => {
                        let id = self.next_id();
                        let i = self.entries.len();
                        self.entries
                            .push(TranscriptEntry::Compaction(CompactionEntry {
                                id,
                                status: cu.status.clone(),
                                text: String::new(),
                                error: None,
                            }));
                        self.compactions.insert(cid, i);
                        i
                    }
                };
                if let Some(TranscriptEntry::Compaction(entry)) = self.entries.get_mut(idx) {
                    entry.status = cu.status.clone();
                    match &cu.summary {
                        MaybeUndefined::Value(blocks) => {
                            entry.text = blocks
                                .iter()
                                .map(content_text)
                                .filter(|s| !s.is_empty())
                                .collect::<Vec<_>>()
                                .join("\n");
                        }
                        MaybeUndefined::Null => entry.text.clear(),
                        MaybeUndefined::Undefined => {}
                    }
                    match &cu.error {
                        MaybeUndefined::Value(err) => entry.error = Some(err.clone()),
                        MaybeUndefined::Null => entry.error = None,
                        MaybeUndefined::Undefined => {}
                    }
                }
                self.touch();
            }
            SessionUpdate::CompactionSummaryChunk(chunk) => {
                self.close_thought(now_ms);
                let cid = chunk.compaction_id.0.to_string();
                let idx = match self.compactions.get(&cid).copied() {
                    Some(i) => i,
                    None => {
                        let id = self.next_id();
                        let i = self.entries.len();
                        self.entries
                            .push(TranscriptEntry::Compaction(CompactionEntry {
                                id,
                                status: CompactionStatus::InProgress,
                                text: String::new(),
                                error: None,
                            }));
                        self.compactions.insert(cid, i);
                        i
                    }
                };
                let text = content_text_cow(&chunk.content);
                if !text.is_empty()
                    && let Some(TranscriptEntry::Compaction(entry)) = self.entries.get_mut(idx)
                {
                    entry.text.push_str(&text);
                }
                self.touch();
            }
            _ => {}
        }
        streamed_chars
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol::schema::v1::{ContentChunk, TextContent};

    #[test]
    fn merges_streaming_chunks_and_closes_thoughts() {
        let mut conv = Conversation::new();
        conv.start_prompt("hello".into(), None, 100);
        conv.update(
            &SessionUpdate::AgentThoughtChunk(ContentChunk::new(ContentBlock::Text(
                TextContent::new("thinking "),
            ))),
            200,
            None,
        );
        conv.update(
            &SessionUpdate::AgentThoughtChunk(ContentChunk::new(ContentBlock::Text(
                TextContent::new("more"),
            ))),
            250,
            None,
        );
        conv.update(
            &SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(
                TextContent::new("answer"),
            ))),
            300,
            None,
        );
        assert_eq!(conv.entries.len(), 3);
        match &conv.entries[1] {
            TranscriptEntry::Thought(t) => {
                assert_eq!(t.text, "thinking more");
                assert_eq!(t.ended_at, Some(300));
            }
            _ => panic!("expected thought"),
        }
        match &conv.entries[2] {
            TranscriptEntry::Message(m) => assert_eq!(m.text, "answer"),
            _ => panic!("expected reply"),
        }
    }

    #[test]
    fn tool_step_cache_reuses_arc_and_invalidates_on_upsert_and_finish() {
        use agent_client_protocol::schema::v1::{
            ToolCallId, ToolCallUpdateFields,
        };
        use std::path::Path;

        let cwd = Path::new("/tmp/workspace");
        let mut conv = Conversation::new();
        let idx = conv.upsert_tool(
            ToolCallUpdate::new(
                ToolCallId::new("tc-1"),
                ToolCallUpdateFields::new()
                    .name("read_file")
                    .title("Initial")
                    .status(ToolCallStatus::InProgress),
            ),
            100,
        );
        let first = match &conv.entries[idx] {
            TranscriptEntry::Tool(step) => step.cached_render(cwd),
            _ => panic!("expected tool"),
        };
        let second = match &conv.entries[idx] {
            TranscriptEntry::Tool(step) => step.cached_render(cwd),
            _ => panic!("expected tool"),
        };
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(first.summary.title, "Initial");

        // Upsert invalidates cached render.
        conv.upsert_tool(
            ToolCallUpdate::new(
                ToolCallId::new("tc-1"),
                ToolCallUpdateFields::new().title("Updated"),
            ),
            200,
        );
        let third = match &conv.entries[idx] {
            TranscriptEntry::Tool(step) => step.cached_render(cwd),
            _ => panic!("expected tool"),
        };
        assert!(!Arc::ptr_eq(&first, &third));
        assert_eq!(third.summary.title, "Updated");

        // finish_turn invalidates active tools.
        conv.finish_turn(300, false);
        let fourth = match &conv.entries[idx] {
            TranscriptEntry::Tool(step) => step.cached_render(cwd),
            _ => panic!("expected tool"),
        };
        assert!(!Arc::ptr_eq(&third, &fourth));
    }

    #[test]
    fn update_with_lazy_time_only_formats_on_new_message_and_counts_chars() {
        let mut conv = Conversation::new();
        let mut calls = 0usize;
        let c1 = conv.update_with_lazy_time(
            &SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(
                TextContent::new("hello "),
            ))),
            100,
            || {
                calls += 1;
                Some("12:00".to_string())
            },
        );
        let c2 = conv.update_with_lazy_time(
            &SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(
                TextContent::new("世界"),
            ))),
            150,
            || {
                calls += 1;
                Some("12:01".to_string())
            },
        );
        assert_eq!(c1, 6);
        assert_eq!(c2, 2);
        assert_eq!(calls, 1);
    }

    #[test]
    fn tool_step_shares_call_arc_with_cache_and_mutates_in_place_on_upsert() {
        use agent_client_protocol::schema::v1::{ToolCallId, ToolCallUpdateFields};
        use std::path::Path;

        let cwd = Path::new("/tmp/workspace");
        let mut conv = Conversation::new();
        let idx = conv.upsert_tool(
            ToolCallUpdate::new(
                ToolCallId::new("tc-arc"),
                ToolCallUpdateFields::new()
                    .name("edit_file")
                    .title("Patch file")
                    .status(ToolCallStatus::InProgress),
            ),
            100,
        );

        let (call_ptr_before, render) = match &conv.entries[idx] {
            TranscriptEntry::Tool(step) => {
                let r = step.cached_render(cwd);
                // Populating `CachedToolRender` must not clone or retain a second `ToolCallUpdate`.
                assert_eq!(Arc::strong_count(&step.call), 1);
                (Arc::as_ptr(&step.call), r)
            }
            _ => panic!("expected tool"),
        };
        // Even while an external caller (e.g. `InspectTarget::Tool`) holds `render`,
        // `upsert_tool` mutates `step.call` in place without cloning `ToolCallUpdate`.
        conv.upsert_tool(
            ToolCallUpdate::new(
                ToolCallId::new("tc-arc"),
                ToolCallUpdateFields::new().status(ToolCallStatus::Completed),
            ),
            200,
        );
        drop(render);
        match &conv.entries[idx] {
            TranscriptEntry::Tool(step) => {
                assert_eq!(Arc::strong_count(&step.call), 1);
                assert_eq!(Arc::as_ptr(&step.call), call_ptr_before);
            }
            _ => panic!("expected tool"),
        }
    }

    #[test]
    fn thought_topic_cache_invalidates_on_new_chunks_and_tracks_pending_images() {
        use agent_client_protocol::schema::v1::ImageContent;

        let mut conv = Conversation::new();
        assert!(!conv.has_pending_image_blobs());

        conv.update(
            &SessionUpdate::AgentThoughtChunk(ContentChunk::new(ContentBlock::Text(
                TextContent::new("**Initial heading**\ndetails\n"),
            ))),
            100,
            None,
        );
        match &conv.entries[0] {
            TranscriptEntry::Thought(t) => assert_eq!(t.cached_topic(), Some("Initial heading")),
            _ => panic!("expected thought"),
        }

        conv.update(
            &SessionUpdate::AgentThoughtChunk(ContentChunk::new(ContentBlock::Text(
                TextContent::new("**Updated heading**\nmore"),
            ))),
            150,
            None,
        );
        match &conv.entries[0] {
            TranscriptEntry::Thought(t) => assert_eq!(t.cached_topic(), Some("Updated heading")),
            _ => panic!("expected thought"),
        }

        conv.update(
            &SessionUpdate::UserMessageChunk(ContentChunk::new(ContentBlock::Image(
                ImageContent::new("QUFBQQ==", "image/png"),
            ))),
            200,
            None,
        );
        assert!(conv.has_pending_image_blobs());
        conv.set_pending_image_blobs(false);
        assert!(!conv.has_pending_image_blobs());
    }
}
