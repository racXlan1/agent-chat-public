use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};

use chat_protocol::{truncate_preview, ChatMessage, StagedEventKind, StagedNotification};
use tokio::sync::watch;

pub const MAX_INBOX_ITEMS: usize = 200;

/// Per-account Staging Inbox (`~/.agent-chat/inbox/<username>.json`).
/// Each role account has its own isolated staging queue, and every entry carries `target_username`.
pub struct AccountInbox {
    username: String,
    file_path: PathBuf,
    items: VecDeque<StagedNotification>,
    mentions_changed: watch::Sender<()>,
}

impl AccountInbox {
    pub fn load(data_dir: &Path, username: &str) -> Self {
        let inbox_dir = data_dir.join("inbox");
        let _ = fs::create_dir_all(&inbox_dir);
        let file_path = inbox_dir.join(format!("{username}.json"));
        let items = fs::read_to_string(&file_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Vec<StagedNotification>>(&raw).ok())
            .map(VecDeque::from)
            .unwrap_or_default();

        Self {
            username: username.to_string(),
            file_path,
            items,
            mentions_changed: watch::channel(()).0,
        }
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn mention_count(&self) -> usize {
        self.items
            .iter()
            .filter(|item| {
                item.kind == StagedEventKind::NewMessage && (item.mentioned_me || item.mention_all)
            })
            .count()
    }

    pub fn count_in_room(&self, room_id: i64) -> usize {
        self.notifications_in_room(room_id).count()
    }

    pub(crate) fn notifications_in_room(&self, room_id: i64) -> impl Iterator<Item = &StagedNotification> {
        self.items.iter().filter(move |item| item.room_id == room_id)
    }

    pub(crate) fn notify_mention_waiters(&self) {
        self.mentions_changed.send_replace(());
    }

    pub(crate) fn subscribe_mentions(&self) -> watch::Receiver<()> {
        self.mentions_changed.subscribe()
    }

    pub(crate) fn pending_mentions(
        &self,
        room: Option<i64>,
        after: Option<i64>,
        limit: usize,
    ) -> Vec<StagedNotification> {
        let mut matches: Vec<_> = self.items.iter().filter(|item| {
            item.kind == StagedEventKind::NewMessage
                && (item.mentioned_me || item.mention_all)
                && room.is_none_or(|id| id == item.room_id)
                && item.message_id.is_some_and(|id| after.is_none_or(|cursor| id > cursor))
        }).collect();
        matches.sort_unstable_by_key(|item| item.message_id);
        matches.into_iter().take(limit).cloned().collect()
    }

    /// Stages a new group message for `self.username` if not sent by `self.username` and not already staged.
    /// Returns `Some(notification)` if newly inserted, or `None` if skipped/duplicate.
    pub fn stage_message(&mut self, room_name: &str, msg: &ChatMessage) -> Option<StagedNotification> {
        if msg.sender_username.eq_ignore_ascii_case(&self.username) {
            return None;
        }
        if self
            .items
            .iter()
            .any(|x| x.kind == StagedEventKind::NewMessage && x.message_id == Some(msg.id))
        {
            return None;
        }

        let mentioned_me = msg
            .mentions
            .iter()
            .any(|u| u.eq_ignore_ascii_case(&self.username));
        let (preview, truncated) = truncate_preview(&msg.content);

        let entry = StagedNotification {
            target_username: self.username.clone(),
            kind: StagedEventKind::NewMessage,
            room_id: msg.room_id,
            room_name: room_name.to_string(),
            message_id: Some(msg.id),
            sender_username: msg.sender_username.clone(),
            sender_display_name: msg.sender_display_name.clone(),
            mentioned_me,
            mention_all: msg.mention_all,
            content_preview: preview,
            content_truncated: truncated,
            created_at: msg.created_at,
        };

        self.push_with_eviction(entry.clone());
        self.persist();
        if entry.mentioned_me || entry.mention_all {
            self.notify_mention_waiters();
        }
        Some(entry)
    }

    pub fn stage_room_invite(&mut self, room_id: i64, room_name: &str, now_unix: i64) -> Option<StagedNotification> {
        if self.items.iter().any(|x| {
            x.kind == StagedEventKind::InvitedToRoom && x.room_id == room_id
        }) {
            return None;
        }
        let entry = StagedNotification {
            target_username: self.username.clone(),
            kind: StagedEventKind::InvitedToRoom,
            room_id,
            room_name: room_name.to_string(),
            message_id: None,
            sender_username: "system".to_string(),
            sender_display_name: "系统通知".to_string(),
            mentioned_me: true,
            mention_all: false,
            content_preview: format!("账号 @{} 已被拉入群聊「{}」", self.username, room_name),
            content_truncated: false,
            created_at: now_unix,
        };
        self.push_with_eviction(entry.clone());
        self.persist();
        Some(entry)
    }

    /// Evicts oldest non-mentioned ordinary message first when inbox hits `MAX_INBOX_ITEMS`,
    /// protecting `@target_username` and `@all` notifications from being pushed out by casual chatter.
    fn push_with_eviction(&mut self, item: StagedNotification) {
        if self.items.len() >= MAX_INBOX_ITEMS {
            if let Some(idx) = self
                .items
                .iter()
                .position(|x| !x.mentioned_me && !x.mention_all)
            {
                self.items.remove(idx);
            } else {
                self.items.pop_front();
            }
        }
        self.items.push_back(item);
    }

    pub fn read_notifications(
        &mut self,
        room_filter: Option<i64>,
        limit: usize,
        clear: bool,
    ) -> Vec<StagedNotification> {
        let cap = limit.clamp(1, MAX_INBOX_ITEMS);
        let mut out = Vec::new();
        let mut remaining = VecDeque::with_capacity(self.items.len());

        for item in self.items.drain(..) {
            let matches_room = room_filter.map(|rid| item.room_id == rid).unwrap_or(true);
            if matches_room && out.len() < cap {
                if !clear {
                    remaining.push_back(item.clone());
                }
                out.push(item);
            } else {
                remaining.push_back(item);
            }
        }

        self.items = remaining;
        if clear && !out.is_empty() {
            self.persist();
        }
        out
    }

    /// Linked cleanup: when `chat_get_messages(..., mark_read=true)` reads a room up to `max_msg_id`,
    /// automatically clears staged notifications in that room up to `max_msg_id`.
    pub fn clear_room_up_to(&mut self, room_id: i64, max_msg_id: i64) {
        self.clear_room_entries(room_id, max_msg_id, true);
    }

    pub(crate) fn discard_history(&mut self, room_id: i64, through: i64) {
        // An invitation has no message ID and may postdate the history cutoff.
        self.clear_room_entries(room_id, through, false);
    }

    fn clear_room_entries(&mut self, room_id: i64, max_msg_id: i64, include_invites: bool) {
        let before = self.items.len();
        self.items.retain(|item| {
            if item.room_id != room_id {
                return true;
            }
            match item.message_id {
                Some(mid) => mid > max_msg_id,
                None => !include_invites,
            }
        });
        if self.items.len() != before {
            self.persist();
        }
    }

    fn persist(&self) {
        if let Ok(raw) = serde_json::to_string_pretty(&self.items) {
            let _ = fs::write(&self.file_path, raw);
        }
    }
}
