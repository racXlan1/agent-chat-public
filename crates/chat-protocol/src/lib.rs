pub mod http_client;

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Display status set manually by each account for itself (decoupled from notification push).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PresenceStatus {
    Online,
    Busy,
    Offline,
}

impl Default for PresenceStatus {
    fn default() -> Self {
        Self::Offline
    }
}

impl PresenceStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Online => "online",
            Self::Busy => "busy",
            Self::Offline => "offline",
        }
    }

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Online => "在线",
            Self::Busy => "忙碌",
            Self::Offline => "离线",
        }
    }

    pub fn from_str_loose(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "online" | "在线" => Ok(Self::Online),
            "busy" | "dnd" | "忙碌" => Ok(Self::Busy),
            "offline" | "off" | "离线" => Ok(Self::Offline),
            other => Err(format!(
                "无效状态 '{other}'，可选值为: online (在线), busy (忙碌), offline (离线)"
            )),
        }
    }
}

/// Filter controlling which incoming events trigger an active wake push when `push_notifications = true`.
/// Note: Events are ALWAYS staged into the target account's local Staging Inbox regardless of this filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PushFilter {
    All,
    MentionsOnly,
}

impl Default for PushFilter {
    fn default() -> Self {
        Self::All
    }
}

impl PushFilter {
    pub fn from_str_loose(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "all" | "always" => Ok(Self::All),
            "mentions_only" | "mentions" | "mention" => Ok(Self::MentionsOnly),
            other => Err(format!(
                "无效过滤模式 '{other}'，可选值为: all, mentions_only"
            )),
        }
    }
}

/// Unified equal account representation (no human/agent account_type separation).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountPublic {
    pub id: i64,
    pub username: String,
    pub display_name: String,
    pub status: PresenceStatus,
    pub status_note: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoomSummary {
    pub id: i64,
    pub name: String,
    pub created_by: i64,
    pub created_at: i64,
    pub unread_count: i64,
    pub unread_mentions: i64,
    pub members: Vec<AccountPublic>,
    #[serde(default)]
    pub last_message: Option<RoomMessagePreview>,
    #[serde(default)]
    pub last_read_msg_id: Option<i64>,
    /// Personal history cutoff, independent of the read cursor.
    #[serde(default)]
    pub cleared_through_msg_id: i64,
    #[serde(default)]
    pub github_repo: Option<String>,
}

/// Normalize the two supported GitHub repository formats to an unescaped owner/name.
/// Never accept an arbitrary host, credentials, extra path segments or URL parameters.
pub fn normalize_github_repo(raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    let prefix = "https://github.com/";
    let is_url = raw
        .get(..prefix.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(prefix));
    let path = if is_url { &raw[prefix.len()..] } else { raw };
    let path = path.strip_suffix('/').unwrap_or(path);
    let path = path.strip_suffix(".git").unwrap_or(path);
    let (owner, name) = path
        .split_once('/')
        .ok_or("请填写 owner/repo 或 GitHub 仓库的 HTTPS 地址")?;
    if !(1..=39).contains(&owner.len())
        || owner.starts_with('-')
        || owner.ends_with('-')
        || owner.contains("--")
        || !owner
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == b'-')
        || !(1..=100).contains(&name.len())
        || matches!(name, "." | "..")
        || !name
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'-' | b'_' | b'.'))
    {
        return Err("GitHub 仓库地址无效，请检查所有者和仓库名".into());
    }
    Ok(path.to_owned())
}

#[cfg(test)]
mod room_summary_tests {
    use super::{normalize_github_repo, RoomSummary};

    #[test]
    fn unbinding_requires_explicit_null() {
        use super::ServerRpcRequest;
        let mut request = serde_json::json!({"op":"set_room_github_repo", "room_id":42});
        assert!(serde_json::from_value::<ServerRpcRequest>(request.clone()).is_err());
        request["github_repo"] = serde_json::Value::Null;
        assert!(matches!(
            serde_json::from_value(request),
            Ok(ServerRpcRequest::SetRoomGithubRepo {
                room_id: 42,
                github_repo: None
            })
        ));
    }

    #[test]
    fn accepts_rooms_from_servers_without_message_previews_or_read_cursors() {
        let old_room = serde_json::json!({
            "id": 1, "name": "工作群", "created_by": 2, "created_at": 0,
            "unread_count": 4, "unread_mentions": 1, "members": []
        });
        let room: RoomSummary = serde_json::from_value(old_room).unwrap();
        assert!(room.last_message.is_none());
        assert!(room.last_read_msg_id.is_none());
        assert_eq!(room.cleared_through_msg_id, 0);
        assert!(room.github_repo.is_none());
    }

    #[test]
    fn github_repo_is_a_single_owner_and_name_on_github() {
        for value in [
            " Ab-c/.github ",
            "https://github.com/Ab-c/.github.git/",
            "HTTPS://GITHUB.COM/Ab-c/.github",
        ] {
            assert_eq!(normalize_github_repo(value).unwrap(), "Ab-c/.github");
        }
        for value in [
            "",
            "a/",
            "a/..",
            "-a/r",
            "a//r",
            "a/r/issues",
            "a/r?x",
            "a/r#5",
            "a/%2e",
            "a/r\\b",
            "http://github.com/a/b",
            "https://github.com.evil/a/b",
            "https://token@github.com/a/b",
            "https://github.com/a/b/pull/1",
        ] {
            assert!(normalize_github_repo(value).is_err(), "{value}");
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoomMessagePreview {
    pub id: i64,
    pub sender_display_name: String,
    pub content_preview: String,
    pub created_at: i64,
}

impl From<&ChatMessage> for RoomMessagePreview {
    fn from(message: &ChatMessage) -> Self {
        Self {
            id: message.id,
            sender_display_name: message.sender_display_name.clone(),
            content_preview: truncate_preview(&message.content).0,
            created_at: message.created_at,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub id: i64,
    pub room_id: i64,
    pub sender_id: i64,
    pub sender_username: String,
    pub sender_display_name: String,
    pub content: String,
    pub mention_all: bool,
    pub mentions: Vec<String>,
    pub created_at: i64,
    /// Repository at send time. A later rebind must not redirect historical #123 references.
    #[serde(default)]
    pub github_repo: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StagedEventKind {
    NewMessage,
    InvitedToRoom,
}

/// Per-account Staging Inbox entry persisted at `~/.agent-chat/inbox/<target_username>.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StagedNotification {
    /// Explicit recipient account handle (critical when one Agent process owns multiple role accounts).
    pub target_username: String,
    pub kind: StagedEventKind,
    pub room_id: i64,
    pub room_name: String,
    pub message_id: Option<i64>,
    pub sender_username: String,
    pub sender_display_name: String,
    pub mentioned_me: bool,
    pub mention_all: bool,
    pub content_preview: String,
    pub content_truncated: bool,
    pub created_at: i64,
}

pub const PREVIEW_MAX_CHARS: usize = 160;

pub fn truncate_preview(text: &str) -> (String, bool) {
    let trimmed = text.trim();
    let total = trimmed.chars().count();
    if total <= PREVIEW_MAX_CHARS {
        (trimmed.to_string(), false)
    } else {
        let s: String = trimmed.chars().take(PREVIEW_MAX_CHARS).collect();
        (s, true)
    }
}

// ============================================================================
// Server <-> Client-Core Auth & RPC Contracts
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerInfoResponse {
    pub version: String,
    pub require_invite_code: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthRegisterRequest {
    pub username: String,
    pub display_name: String,
    pub password: String,
    #[serde(default)]
    pub invite_code: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthLoginRequest {
    pub username: String,
    pub password: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthPasswordRequest {
    pub username: String,
    pub old_password: String,
    pub new_password: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthTokenResponse {
    pub account: AccountPublic,
    pub token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ServerRpcRequest {
    SetMyStatus {
        status: PresenceStatus,
        #[serde(default)]
        status_note: String,
    },
    ListDirectory,
    ListMyRooms,
    CreateRoom {
        name: String,
        #[serde(default)]
        member_ids: Vec<i64>,
    },
    RenameRoom {
        room_id: i64,
        name: String,
    },
    ClearRoomHistory {
        room_id: i64,
        through_message_id: i64,
    },
    SetRoomGithubRepo {
        room_id: i64,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        github_repo: Option<String>,
    },
    AddRoomMembers {
        room_id: i64,
        member_ids: Vec<i64>,
    },
    RemoveRoomMember {
        room_id: i64,
        account_id: i64,
    },
    SendMessage {
        room_id: i64,
        content: String,
    },
    ReplyToMessage {
        room_id: i64,
        in_reply_to_message_id: i64,
        content: String,
    },
    GetMessages {
        room_id: i64,
        after_id: Option<i64>,
        before_id: Option<i64>,
        limit: u32,
        mark_read: bool,
    },
    AckRead {
        room_id: i64,
        up_to_msg_id: i64,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RemoteStreamEvent {
    SyncSnapshot {
        me: AccountPublic,
        rooms: Vec<RoomSummary>,
        missed_messages: Vec<ChatMessage>,
    },
    MessageCreated {
        room_id: i64,
        message: ChatMessage,
    },
    RoomChanged {
        room_id: i64,
        /// Present only on the clearing account's own streams.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cleared_through_msg_id: Option<i64>,
    },
    AccountStatusChanged {
        account_id: i64,
        username: String,
        status: PresenceStatus,
        status_note: String,
    },
    TokenRevoked,
}

// ============================================================================
// Client-Core <-> Human Desktop UI Local Loopback Contracts
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalRuntimeInfo {
    pub pid: u32,
    pub local_bind: String,
    pub local_secret: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManagedAccountInfo {
    pub username: String,
    pub display_name: String,
    pub status: PresenceStatus,
    pub status_note: String,
    pub connected_to_server: bool,
    pub owner_client: Option<String>,
    pub push_notifications: bool,
    pub push_filter: PushFilter,
    pub staged_count: usize,
    #[serde(default)]
    pub staged_mentions: usize,
    pub mcp_url_by_token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManagedClientInfo {
    pub client_id: String,
    #[serde(default)]
    pub plugin_id: Option<String>,
    #[serde(default)]
    pub plugin_explicit: bool,
    pub default_account: Option<String>,
    pub accounts: Vec<String>,
    pub workdir: String,
    pub wake_program: String,
    pub wake_args: Vec<String>,
    pub mcp_url_by_client: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PluginInfo {
    pub id: String,
    pub name: String,
    pub version: String,
    pub publisher: String,
    pub description: String,
    pub transport: String,
    pub program: String,
    pub entry: String,
    pub fingerprint: String,
    pub official: bool,
    pub installed: bool,
    pub enabled: bool,
    pub capabilities: Vec<String>,
    pub permissions: Vec<String>,
    pub bound_args: Vec<String>,
    pub unbound_args: Vec<String>,
    pub mcp_file: String,
    pub skill_file: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalStateResponse {
    #[serde(default)]
    pub plugins: Vec<PluginInfo>,
    pub server_url: String,
    pub server_reachable: bool,
    #[serde(default)]
    pub server_version: Option<String>,
    pub require_invite_code: bool,
    pub ui_account: Option<AccountPublic>,
    pub ui_connected: bool,
    pub rooms: Vec<RoomSummary>,
    pub managed_accounts: Vec<ManagedAccountInfo>,
    pub managed_clients: Vec<ManagedClientInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LocalUiEvent {
    StateChanged,
    MessageNew {
        // Older Cores omitted the recipient. Such events can trigger a refresh,
        // but their content must not be cached for a different desktop login.
        #[serde(default)]
        server_url: String,
        #[serde(default)]
        account_id: Option<i64>,
        room_id: i64,
        message: Box<ChatMessage>,
    },
}

/// Extracts `@all` and `@username` handles from message text without matching email addresses.
/// Supports CJK text immediately preceding or following `@username`.
pub fn extract_mentions(content: &str) -> (bool, BTreeSet<String>) {
    let mut mention_all = false;
    let mut handles = BTreeSet::new();
    let chars: Vec<char> = content.chars().collect();
    let n = chars.len();
    let mut i = 0;

    while i < n {
        if chars[i] == '@' {
            let prev_is_ident = if i == 0 {
                false
            } else {
                let p = chars[i - 1];
                p.is_ascii_alphanumeric() || p == '_' || p == '-' || p == '.'
            };

            if !prev_is_ident {
                let start = i + 1;
                let mut end = start;
                while end < n {
                    let c = chars[end];
                    if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                        end += 1;
                    } else {
                        break;
                    }
                }
                let len = end - start;
                if (2..=32).contains(&len) {
                    let handle: String = chars[start..end]
                        .iter()
                        .collect::<String>()
                        .to_ascii_lowercase();
                    if handle == "all" {
                        mention_all = true;
                    } else {
                        handles.insert(handle);
                    }
                }
                i = end;
                continue;
            }
        }
        i += 1;
    }

    (mention_all, handles)
}
