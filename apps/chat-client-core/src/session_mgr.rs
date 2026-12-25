use std::collections::{BTreeSet, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chat_protocol::{
    http_client::HttpClient, AccountPublic, AuthLoginRequest, AuthRegisterRequest,
    AuthTokenResponse, ChatMessage, LocalStateResponse, LocalUiEvent, ManagedAccountInfo,
    ManagedClientInfo, PresenceStatus, PushFilter, RemoteStreamEvent, RoomSummary,
    ServerInfoResponse, ServerRpcRequest, StagedNotification,
};
use rand_core::{OsRng, RngCore};
use serde_json::Value;
use tokio::sync::{broadcast, watch};

use crate::config::{CoreConfigFile, StoredAccountConfig};
use crate::inbox::AccountInbox;
use crate::mcp_wake::McpWakeRegistry;
use crate::pusher::{WakeInvocation, WakePusher};

const MAX_CACHED_MSGS_PER_ROOM: usize = 200;

pub struct LiveAccountState {
    pub profile: Option<AccountPublic>,
    pub connected: bool,
    pub rooms: Vec<RoomSummary>,
    pub messages: HashMap<i64, VecDeque<ChatMessage>>,
    pub max_seen_msg_id: i64,
    pub inbox: AccountInbox,
    pub stop_tx: Option<watch::Sender<bool>>,
    // Keep a monotone floor even while a room is absent from an in-flight room list.
    history_floors: HashMap<i64, i64>,
    room_updates: Arc<tokio::sync::Mutex<()>>,
}

impl LiveAccountState {
    fn new(inbox: AccountInbox) -> Self {
        Self {
            profile: None,
            connected: false,
            rooms: Vec::new(),
            messages: HashMap::new(),
            max_seen_msg_id: 0,
            inbox,
            stop_tx: None,
            history_floors: HashMap::new(),
            room_updates: Default::default(),
        }
    }

    fn history_floor(&self, room_id: i64) -> i64 {
        self.history_floors.get(&room_id).copied().unwrap_or(0)
    }

    fn discard_history(&mut self, room_id: i64, through: i64) {
        if through <= self.history_floor(room_id) {
            return;
        }
        self.history_floors.insert(room_id, through);
        self.inbox.discard_history(room_id, through);
        if let Some(messages) = self.messages.get_mut(&room_id) {
            messages.retain(|m| m.id > through);
        }
        if let Some(room) = self.rooms.iter_mut().find(|room| room.id == room_id) {
            room.cleared_through_msg_id = through;
            if room.last_message.as_ref().is_some_and(|m| m.id <= through) {
                room.last_message = None;
            }
        }
        self.advance_read_cursor(room_id, through);
    }

    fn advance_read_cursor(&mut self, room_id: i64, through: i64) {
        if let Some(room) = self.rooms.iter_mut().find(|room| room.id == room_id) {
            if through > room.last_read_msg_id.unwrap_or(0) {
                room.last_read_msg_id = Some(through);
                // A newer message may have arrived while a read or clear was pending.
                // The next server summary supplies exact totals beyond the bounded cache.
                room.unread_count = 0;
                room.unread_mentions = 0;
                for entry in self.inbox.notifications_in_room(room_id) {
                    if entry.message_id.is_some() {
                        room.unread_count += 1;
                        if entry.mentioned_me || entry.mention_all {
                            room.unread_mentions += 1;
                        }
                    }
                }
            }
        }
    }

    fn replace_rooms(&mut self, mut rooms: Vec<RoomSummary>) {
        for room in &mut rooms {
            self.discard_history(room.id, room.cleared_through_msg_id);
            let floor = self.history_floor(room.id);
            let previous = self.rooms.iter().find(|r| r.id == room.id);
            if room.cleared_through_msg_id < floor {
                // A room list requested before a clear can finish after its SSE event.
                if let Some(previous) = previous {
                    *room = previous.clone();
                } else {
                    room.cleared_through_msg_id = floor;
                    room.last_read_msg_id = Some(floor);
                    room.last_message = None;
                    room.unread_count = 0;
                    room.unread_mentions = 0;
                }
            } else if let Some(previous) = previous {
                // The refresh triggered by clearing history can itself lose a race to
                // the next live message. Keep its unread badge, but accept new metadata.
                let current_id = previous.last_message.as_ref().map(|m| m.id);
                let listed_id = room.last_message.as_ref().map(|m| m.id);
                if current_id > listed_id {
                    room.last_message = previous.last_message.clone();
                }
                if (current_id > listed_id && previous.last_read_msg_id >= room.last_read_msg_id)
                    || (current_id == listed_id && previous.last_read_msg_id > room.last_read_msg_id)
                {
                    room.last_read_msg_id = previous.last_read_msg_id;
                    room.unread_count = previous.unread_count;
                    room.unread_mentions = previous.unread_mentions;
                }
            }
        }
        self.rooms = rooms;
    }
}

#[derive(Debug, Clone, Default)]
pub struct McpSessionBinding {
    pub client_id: Option<String>,
    pub owned_accounts: BTreeSet<String>,
    pub default_account: Option<String>,
    pub last_used_unix: i64,
}

pub struct CoreInner {
    pub plugins: crate::plugins::PluginRegistry,
    pub cfg: CoreConfigFile,
    pub(crate) service_generation: u64,
    pub server_reachable: bool,
    pub server_version: Option<String>,
    pub require_invite_code: bool,
    pub live_accounts: HashMap<String, LiveAccountState>,
    pub mcp_sessions: HashMap<String, McpSessionBinding>,
}

impl CoreInner {
    pub(crate) fn mcp_target_account(&self, sid: &str, requested: Option<&str>) -> Result<String, String> {
        let sess = self
            .mcp_sessions
            .get(sid)
            .ok_or_else(|| "当前 MCP 会话尚未登录账号，请先调用 auth_register 或 auth_login".to_string())?;

        if let Some(req_user) = requested.map(str::trim).filter(|s| !s.is_empty()) {
            let lower = req_user.trim_start_matches('@').to_ascii_lowercase();
            if sess.owned_accounts.contains(&lower) {
                return Ok(lower);
            }
            return Err(format!(
                "当前 Agent 进程未持有账号 '@{lower}'（当前已拥有: {:?}）。如需使用该角色，请先调用 auth_login 登录将其绑定到本进程。",
                sess.owned_accounts
            ));
        }

        sess.default_account
            .as_ref()
            .filter(|u| sess.owned_accounts.contains(*u))
            .cloned()
            .or_else(|| sess.owned_accounts.iter().next().cloned())
            .ok_or_else(|| "当前 MCP 会话未绑定任何账号，请先调用 auth_register 或 auth_login".to_string())
    }
}

pub struct CoreEngine {
    pub(crate) presence_updates: tokio::sync::Mutex<()>,
    pub data_dir: PathBuf,
    pub local_secret: String,
    pub http: HttpClient,
    pub inner: Mutex<CoreInner>,
    pub ui_tx: broadcast::Sender<LocalUiEvent>,
    pub mcp_wake: Arc<McpWakeRegistry>,
    pub pusher: Arc<WakePusher>,
    pub shutdown_tx: watch::Sender<bool>,
    service_change: tokio::sync::Mutex<()>,
}

impl CoreEngine {
    pub fn new(
        data_dir: PathBuf,
        cfg: CoreConfigFile,
        local_secret: String,
        debounce_ms: u64,
    ) -> Arc<Self> {
        let (ui_tx, _) = broadcast::channel(512);
        let (shutdown_tx, _) = watch::channel(false);

        let mut live_accounts = HashMap::new();
        let inbox_dir = cfg.inbox_data_dir(&data_dir);
        for uname in cfg.accounts.keys() {
            live_accounts.insert(
                uname.clone(),
                LiveAccountState::new(AccountInbox::load(&inbox_dir, uname)),
            );
        }

        let plugins = crate::plugins::PluginRegistry::load(&data_dir);
        Arc::new(Self {
            presence_updates: Default::default(),
            data_dir,
            local_secret,
            http: HttpClient::new(),
            inner: Mutex::new(CoreInner {
                plugins,
                cfg,
                service_generation: 0,
                server_reachable: false,
                server_version: None,
                require_invite_code: false,
                live_accounts,
                mcp_sessions: HashMap::new(),
            }),
            ui_tx,
            mcp_wake: Arc::new(McpWakeRegistry::new()),
            pusher: WakePusher::new(debounce_ms),
            shutdown_tx,
            service_change: tokio::sync::Mutex::new(()),
        })
    }

    pub fn boot_sync_loops(self: &Arc<Self>) {
        self.start_codex_presence();
        let usernames: Vec<String> = {
            let guard = self.inner.lock().expect("core mutex poisoned");
            guard.cfg.accounts.keys().cloned().collect()
        };
        for u in usernames {
            self.ensure_account_sync_task(&u);
        }

        let eng = Arc::clone(self);
        tokio::spawn(async move {
            let _ = eng.probe_server_info().await;
        });
    }

    pub async fn probe_server_info(&self) -> Result<ServerInfoResponse, String> {
        let url = self.server_url();
        let res = self.test_server_url(&url).await;
        let mut guard = self.inner.lock().expect("core mutex poisoned");
        if guard.cfg.server_url == url {
            guard.server_reachable = res.is_ok();
            guard.server_version = res.as_ref().ok().map(|info| info.version.clone());
            if let Ok(info) = &res {
                guard.require_invite_code = info.require_invite_code;
            }
            let _ = self.ui_tx.send(LocalUiEvent::StateChanged);
        }
        res
    }

    pub async fn test_server_url(&self, new_url: &str) -> Result<ServerInfoResponse, String> {
        let url = new_url.trim().trim_end_matches('/');
        if url.is_empty() {
            return Err("服务器地址不能为空".to_string());
        }
        let endpoint = format!("{url}/v1/server-info");
        tokio::time::timeout(Duration::from_secs(6), self.http.get_json(&endpoint, &[]))
            .await
            .map_err(|_| "连接服务器超时".to_owned())?
    }

    pub async fn set_server_url(
        self: &Arc<Self>,
        new_url: &str,
    ) -> Result<ServerInfoResponse, String> {
        let _change = self.service_change.lock().await;
        let url = new_url.trim().trim_end_matches('/');
        let info = self.test_server_url(url).await?;
        self.activate_service(url, &info)?;
        Ok(info)
    }

    fn activate_service(
        self: &Arc<Self>,
        url: &str,
        info: &ServerInfoResponse,
    ) -> Result<(), String> {
        let (users, switched) = {
            let mut guard = self.inner.lock().expect("core mutex poisoned");
            let mut users = Vec::new();
            let mut switched = false;
            if guard.cfg.server_url != url {
                // Publish the new service only after its configuration is safely persisted.
                let mut next = guard.cfg.clone();
                next.select_server(url);
                next.save_to_dir(&self.data_dir)?;
                for (_, st) in guard.live_accounts.drain() {
                    if let Some(stop) = st.stop_tx {
                        let _ = stop.send(true);
                    }
                }
                guard.mcp_sessions.clear();
                guard.service_generation += 1;
                users.extend(next.accounts.keys().cloned());
                guard.cfg = next;
                switched = true;
            }
            guard.server_reachable = true;
            guard.server_version = Some(info.version.clone());
            guard.require_invite_code = info.require_invite_code;
            (users, switched)
        };
        if switched {
            self.mcp_wake.clear_all();
        }
        for username in users {
            self.ensure_account_sync_task(&username);
        }
        let _ = self.ui_tx.send(LocalUiEvent::StateChanged);
        Ok(())
    }

    pub async fn register_account(
        self: &Arc<Self>,
        req: AuthRegisterRequest,
        for_ui: bool,
        owner_client: Option<String>,
        push_default: bool,
    ) -> Result<AuthTokenResponse, String> {
        self.register_account_at(None, req, for_ui, owner_client, push_default)
            .await
    }

    pub async fn register_account_at(
        self: &Arc<Self>,
        candidate: Option<&str>,
        req: AuthRegisterRequest,
        for_ui: bool,
        owner_client: Option<String>,
        push_default: bool,
    ) -> Result<AuthTokenResponse, String> {
        let _change = self.service_change.lock().await;
        let active = self.server_url();
        let server_url = candidate.unwrap_or(&active).trim().trim_end_matches('/');
        let info = if server_url != active {
            Some(self.test_server_url(server_url).await?)
        } else {
            None
        };
        let resp: AuthTokenResponse = self
            .http
            .post_json(&format!("{server_url}/v1/auth/register"), &[], &req)
            .await?;

        if let Some(info) = info {
            self.activate_service(server_url, &info)?;
        }
        self.upsert_stored_account(
            &resp.account,
            &resp.token,
            for_ui,
            owner_client,
            push_default,
        )?;
        Ok(resp)
    }

    pub async fn login_account(
        self: &Arc<Self>,
        req: AuthLoginRequest,
        for_ui: bool,
        owner_client: Option<String>,
        push_default: bool,
    ) -> Result<AuthTokenResponse, String> {
        self.login_account_at(None, req, for_ui, owner_client, push_default)
            .await
    }

    pub async fn login_account_at(
        self: &Arc<Self>,
        candidate: Option<&str>,
        req: AuthLoginRequest,
        for_ui: bool,
        owner_client: Option<String>,
        push_default: bool,
    ) -> Result<AuthTokenResponse, String> {
        let _change = self.service_change.lock().await;
        let active = self.server_url();
        let server_url = candidate.unwrap_or(&active).trim().trim_end_matches('/');
        let info = if server_url != active {
            Some(self.test_server_url(server_url).await?)
        } else {
            None
        };
        let resp: AuthTokenResponse = self
            .http
            .post_json(&format!("{server_url}/v1/auth/login"), &[], &req)
            .await?;

        if let Some(info) = info {
            self.activate_service(server_url, &info)?;
        }
        self.upsert_stored_account(
            &resp.account,
            &resp.token,
            for_ui,
            owner_client,
            push_default,
        )?;
        Ok(resp)
    }

    fn upsert_stored_account(
        self: &Arc<Self>,
        account: &AccountPublic,
        token: &str,
        for_ui: bool,
        owner_client: Option<String>,
        push_default: bool,
    ) -> Result<(), String> {
        let uname = account.username.clone();
        let owner_transferred;
        {
            let mut guard = self.inner.lock().expect("core mutex poisoned");
            let mut next = guard.cfg.clone();
            let entry = next.accounts.entry(uname.clone()).or_insert_with(|| StoredAccountConfig {
                username: uname.clone(),
                token: token.to_owned(),
                owner_client: None,
                push_notifications: push_default,
                push_filter: PushFilter::All,
                bound_session_id: None,
                room_sessions: Default::default(),
            });
            entry.token = token.to_owned();
            let changed_owner = owner_client.as_deref().filter(|cid| entry.owner_client.as_deref() != Some(*cid));
            owner_transferred = changed_owner.is_some();
            if let Some(new_owner) = changed_owner {
                let old_owner = entry.owner_client.replace(new_owner.to_owned());
                entry.bound_session_id = None;
                entry.room_sessions.clear();
                if let Some(old) = old_owner {
                    if let Some(client) = next.clients.get_mut(&old) {
                        if client.default_account.as_ref() == Some(&uname) {
                            client.default_account = next.accounts.values()
                                .find(|acc| acc.owner_client.as_ref() == Some(&old))
                                .map(|acc| acc.username.clone());
                        }
                    }
                }
            }
            if let Some(cid) = &owner_client {
                next.clients.entry(cid.clone()).or_default()
                    .default_account.get_or_insert_with(|| uname.clone());
            }
            if for_ui {
                next.ui_active_account = Some(uname.clone());
            }
            next.save_to_dir(&self.data_dir)?;
            guard.cfg = next;
            guard.server_reachable = true;
            if let Some(new_owner) = changed_owner {
                for session in guard.mcp_sessions.values_mut() {
                    if session.client_id.as_deref().is_some_and(|cid| cid != new_owner) {
                        session.owned_accounts.remove(&uname);
                        if session.default_account.as_ref() == Some(&uname) {
                            session.default_account = session.owned_accounts.iter().next().cloned();
                        }
                    }
                }
                if let Some(live) = guard.live_accounts.get(&uname) {
                    live.inbox.notify_mention_waiters();
                }
            }

            let data_dir = guard.cfg.inbox_data_dir(&self.data_dir);
            let live = guard
                .live_accounts
                .entry(uname.clone())
                .or_insert_with(|| LiveAccountState::new(AccountInbox::load(&data_dir, &uname)));
            live.profile = Some(account.clone());
            if let Some(old_stop) = live.stop_tx.take() {
                let _ = old_stop.send(true);
            }

        }

        if owner_transferred {
            self.mcp_wake.release_account(&uname);
        }
        self.ensure_account_sync_task(&uname);
        let _ = self.ui_tx.send(LocalUiEvent::StateChanged);
        Ok(())
    }

    pub async fn logout_ui_account(&self) -> Result<(), String> {
        let _change = self.service_change.lock().await;
        let maybe_user = {
            let mut guard = self.inner.lock().expect("core mutex poisoned");
            let u = guard.cfg.ui_active_account.take();
            let _ = guard.cfg.save_to_dir(&self.data_dir);
            u
        };

        if let Some(uname) = maybe_user {
            let _ = self
                .rpc_as(
                    &uname,
                    &ServerRpcRequest::SetMyStatus {
                        status: PresenceStatus::Offline,
                        status_note: String::new(),
                    },
                )
                .await;

            // Stop background stream if this account isn't also owned by an Agent client
            let mut guard = self.inner.lock().expect("core mutex poisoned");
            let still_owned_by_agent = guard
                .cfg
                .accounts
                .get(&uname)
                .and_then(|a| a.owner_client.as_ref())
                .is_some();
            if !still_owned_by_agent {
                guard.cfg.accounts.remove(&uname);
                if let Some(mut live) = guard.live_accounts.remove(&uname) {
                    if let Some(tx) = live.stop_tx.take() {
                        let _ = tx.send(true);
                    }
                }
                let _ = guard.cfg.save_to_dir(&self.data_dir);
            }
        }
        let _ = self.ui_tx.send(LocalUiEvent::StateChanged);
        Ok(())
    }

    pub fn ensure_account_sync_task(self: &Arc<Self>, username: &str) {
        let stop_rx = {
            let mut guard = self.inner.lock().expect("core mutex poisoned");
            if !guard.cfg.accounts.contains_key(username) {
                return;
            }
            let data_dir = guard.cfg.inbox_data_dir(&self.data_dir);
            let live = guard
                .live_accounts
                .entry(username.to_string())
                .or_insert_with(|| LiveAccountState::new(AccountInbox::load(&data_dir, username)));
            if live.stop_tx.is_some() {
                return;
            }
            let (tx, rx) = watch::channel(false);
            live.stop_tx = Some(tx);
            rx
        };

        let eng = Arc::clone(self);
        let uname = username.to_string();
        tokio::spawn(async move {
            eng.run_account_stream_loop(uname, stop_rx).await;
        });
    }

    async fn run_account_stream_loop(
        self: Arc<Self>,
        username: String,
        mut stop_rx: watch::Receiver<bool>,
    ) {
        let mut backoff_idx = 0usize;
        let backoffs = [1u64, 2, 5, 10];

        loop {
            if *stop_rx.borrow() || *self.shutdown_tx.borrow() {
                break;
            }

            let (server_url, token, cursor, generation) = {
                let guard = self.inner.lock().expect("core mutex poisoned");
                if *stop_rx.borrow() {
                    break;
                }
                let Some(acc_cfg) = guard.cfg.accounts.get(&username) else {
                    break;
                };
                let cur = guard
                    .live_accounts
                    .get(&username)
                    .map(|l| l.max_seen_msg_id)
                    .unwrap_or(0);
                (
                    guard.cfg.server_url.clone(),
                    acc_cfg.token.clone(),
                    cur,
                    guard.service_generation,
                )
            };

            let stream_url = if cursor > 0 {
                format!("{server_url}/v1/stream?after_msg_id={cursor}")
            } else {
                format!("{server_url}/v1/stream")
            };
            let auth_hdr = format!("Bearer {token}");
            let eng_cb = Arc::clone(&self);
            let uname_cb = username.clone();
            let stream_stop = stop_rx.clone();

            let mut shutdown_rx = self.shutdown_tx.subscribe();
            let sse_headers = [("Authorization", auth_hdr.as_str())];
            let sse_fut = self.http.subscribe_sse(
                &stream_url,
                &sse_headers,
                move |raw_data| {
                    if *stream_stop.borrow() {
                        return false;
                    }
                    if let Ok(evt) = serde_json::from_str::<RemoteStreamEvent>(&raw_data) {
                        return eng_cb.handle_remote_event(&uname_cb, evt, generation);
                    }
                    true
                },
            );

            let res = tokio::select! {
                r = sse_fut => r,
                _ = stop_rx.changed() => break,
                _ = shutdown_rx.changed() => break,
            };

            {
                let mut guard = self.inner.lock().expect("core mutex poisoned");
                if *stop_rx.borrow() || guard.service_generation != generation {
                    break;
                }
                if let Some(live) = guard.live_accounts.get_mut(&username) {
                    live.connected = false;
                }
            }
            let _ = self.ui_tx.send(LocalUiEvent::StateChanged);

            if res.is_ok() {
                backoff_idx = 0;
            } else {
                let wait_secs = backoffs[backoff_idx.min(backoffs.len() - 1)];
                backoff_idx = (backoff_idx + 1).min(backoffs.len() - 1);
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(wait_secs)) => {}
                    _ = stop_rx.changed() => break,
                }
            }
        }
    }

    fn handle_remote_event(
        self: &Arc<Self>,
        username: &str,
        evt: RemoteStreamEvent,
        generation: u64,
    ) -> bool {
        match evt {
            RemoteStreamEvent::SyncSnapshot {
                me,
                rooms,
                missed_messages,
            } => {
                let mut wake_candidates = Vec::new();
                let mut newly_staged = Vec::new();
                {
                    let mut guard = self.inner.lock().expect("core mutex poisoned");
                    if guard.service_generation != generation {
                        return false;
                    }
                    guard.server_reachable = true;
                    let push_cfg = guard.cfg.accounts.get(username).cloned();
                    if let Some(live) = guard.live_accounts.get_mut(username) {
                        live.connected = true;
                        live.profile = Some(me);
                        live.replace_rooms(rooms);

                        for msg in missed_messages {
                            live.max_seen_msg_id = live.max_seen_msg_id.max(msg.id);
                            if msg.id <= live.history_floor(msg.room_id) {
                                continue;
                            }
                            push_cached_msg(&mut live.messages, &msg);
                            // A reconnect cursor can predate reads made on another device.
                            // Keep those messages in history without waking this account again.
                            let room = live.rooms.iter().find(|r| r.id == msg.room_id);
                            if room.and_then(|r| r.last_read_msg_id).is_some_and(|id| msg.id <= id) {
                                continue;
                            }
                            let room_name = room
                                .map(|r| r.name.clone())
                                .unwrap_or_else(|| format!("群#{}", msg.room_id));
                            if let Some(staged) = live.inbox.stage_message(&room_name, &msg) {
                                if should_trigger_push(push_cfg.as_ref(), &staged) {
                                    wake_candidates.push((msg.room_id, room_name, staged.message_id));
                                }
                                newly_staged.push(staged);
                            }
                        }
                    }
                }
                for staged in &newly_staged {
                    self.mcp_wake.notify_staged(username, staged);
                }
                if !self.mcp_wake.has_active_claim(username) {
                    for (rid, rname, message_id) in wake_candidates {
                        self.pusher.schedule_wake(
                            Arc::clone(self),
                            generation,
                            username.to_string(),
                            rid,
                            rname,
                            message_id,
                        );
                    }
                }
                let _ = self.ui_tx.send(LocalUiEvent::StateChanged);
                true
            }
            RemoteStreamEvent::MessageCreated { room_id, message } => {
                let ui_recipient;
                let mut wake_target = None;
                let mut newly_staged = None;
                {
                    let mut guard = self.inner.lock().expect("core mutex poisoned");
                    if guard.service_generation != generation {
                        return false;
                    }
                    ui_recipient =
                        (guard.cfg.ui_active_account.as_deref() == Some(username)).then(|| {
                            let account_id = guard
                                .live_accounts
                                .get(username)
                                .and_then(|live| live.profile.as_ref())
                                .map(|me| me.id);
                            (guard.cfg.server_url.clone(), account_id)
                        });
                    let push_cfg = guard.cfg.accounts.get(username).cloned();

                    if let Some(live) = guard.live_accounts.get_mut(username) {
                        live.max_seen_msg_id = live.max_seen_msg_id.max(message.id);
                        if message.id <= live.history_floor(room_id) {
                            return true;
                        }
                        push_cached_msg(&mut live.messages, &message);

                        let mut room_name = format!("群#{room_id}");
                        let mut already_read = false;
                        if let Some(r) = live.rooms.iter_mut().find(|r| r.id == room_id) {
                            room_name = r.name.clone();
                            already_read = r.last_read_msg_id.is_some_and(|id| message.id <= id);
                            // Snapshot and SSE overlap by design. A preview already includes
                            // all counts up to its message ID, even for a short catch-up page.
                            let newer = r.last_message.as_ref().is_none_or(|m| message.id > m.id);
                            if newer {
                                r.last_message = Some((&message).into());
                            }
                            if newer
                                && !already_read
                                && !message.sender_username.eq_ignore_ascii_case(username)
                            {
                                r.unread_count += 1;
                                if message.mention_all
                                    || message
                                        .mentions
                                        .iter()
                                        .any(|m| m.eq_ignore_ascii_case(username))
                                {
                                    r.unread_mentions += 1;
                                }
                            }
                        }

                        // An overlapping delivery must not re-stage an acknowledged message.
                        if !already_read {
                            newly_staged = live.inbox.stage_message(&room_name, &message);
                        }
                        if let Some(staged) = &newly_staged {
                            if should_trigger_push(push_cfg.as_ref(), staged) {
                                wake_target = Some((room_id, room_name, staged.message_id));
                            }
                        }
                    }
                }

                if let Some(staged) = &newly_staged {
                    self.mcp_wake.notify_staged(username, staged);
                }
                if let Some((server_url, account_id)) = ui_recipient {
                    let _ = self.ui_tx.send(LocalUiEvent::MessageNew {
                        server_url,
                        account_id,
                        room_id,
                        message: Box::new(message),
                    });
                }
                if let Some((rid, rname, message_id)) = wake_target {
                    if !self.mcp_wake.has_active_claim(username) {
                        self.pusher.schedule_wake(
                            Arc::clone(self),
                            generation,
                            username.to_string(),
                            rid,
                            rname,
                            message_id,
                        );
                    }
                }
                true
            }
            RemoteStreamEvent::RoomChanged { room_id, cleared_through_msg_id } => {
                if let Some(through) = cleared_through_msg_id {
                    let mut guard = self.inner.lock().expect("core mutex poisoned");
                    if guard.service_generation != generation {
                        return false;
                    }
                    if let Some(live) = guard.live_accounts.get_mut(username) {
                        live.discard_history(room_id, through);
                    }
                    let _ = self.ui_tx.send(LocalUiEvent::StateChanged);
                }
                let eng = Arc::clone(self);
                let uname = username.to_string();
                tokio::spawn(async move {
                    let _ = eng.refresh_rooms_in_service(&uname, generation).await;
                });
                true
            }
            RemoteStreamEvent::AccountStatusChanged {
                account_id,
                username: changed_user,
                status,
                status_note,
            } => {
                {
                    let mut guard = self.inner.lock().expect("core mutex poisoned");
                    if guard.service_generation != generation {
                        return false;
                    }
                    if let Some(live) = guard.live_accounts.get_mut(username) {
                        if let Some(me) = &mut live.profile {
                            if me.id == account_id {
                                me.status = status;
                                me.status_note = status_note.clone();
                            }
                        }
                        for room in &mut live.rooms {
                            for m in &mut room.members {
                                if m.id == account_id || m.username == changed_user {
                                    m.status = status;
                                    m.status_note = status_note.clone();
                                }
                            }
                        }
                    }
                }
                let _ = self.ui_tx.send(LocalUiEvent::StateChanged);
                true
            }
            RemoteStreamEvent::TokenRevoked => {
                {
                    let mut guard = self.inner.lock().expect("core mutex poisoned");
                    if guard.service_generation != generation {
                        return false;
                    }
                    guard.cfg.accounts.remove(username);
                    if guard.cfg.ui_active_account.as_deref() == Some(username) {
                        guard.cfg.ui_active_account = None;
                    }
                    if let Some(mut live) = guard.live_accounts.remove(username) {
                        if let Some(tx) = live.stop_tx.take() {
                            let _ = tx.send(true);
                        }
                    }
                    let _ = guard.cfg.save_to_dir(&self.data_dir);
                }
                self.mcp_wake.release_account(username);
                let _ = self.ui_tx.send(LocalUiEvent::StateChanged);
                false
            }
        }
    }

    pub async fn refresh_rooms_for_account(self: &Arc<Self>, username: &str) -> Result<Vec<RoomSummary>, String> {
        let generation = self.inner.lock().expect("core mutex poisoned").service_generation;
        self.refresh_rooms_in_service(username, generation).await
    }

    async fn refresh_rooms_in_service(
        self: &Arc<Self>,
        username: &str,
        generation: u64,
    ) -> Result<Vec<RoomSummary>, String> {
        // Serialize room-list responses and settings writes for this account only.
        // A slow refresh started before a rebind must never restore the old repository.
        let updates = {
            let guard = self.inner.lock().expect("core mutex poisoned");
            guard.live_accounts.get(username).ok_or("本地未登录账号")?.room_updates.clone()
        };
        let _update = updates.lock().await;
        let val = tokio::time::timeout(
            Duration::from_secs(10),
            self.rpc_in_service(username, &ServerRpcRequest::ListMyRooms, generation),
        )
        .await
        .map_err(|_| "获取群聊列表超时")??;
        let mut rooms: Vec<RoomSummary> = serde_json::from_value(
            val.get("rooms").cloned().unwrap_or_else(|| Value::Array(vec![])),
        )
        .map_err(|e| e.to_string())?;

        let mut wake_invites = Vec::new();
        let mut newly_staged = Vec::new();
        {
            let mut guard = self.inner.lock().expect("core mutex poisoned");
            if guard.service_generation != generation {
                return Err("服务器已切换".into());
            }
            let push_cfg = guard.cfg.accounts.get(username).cloned();
            if let Some(live) = guard.live_accounts.get_mut(username) {
                if !Arc::ptr_eq(&updates, &live.room_updates) {
                    return Err("账号已切换".into());
                }
                let prev_ids: BTreeSet<i64> = live.rooms.iter().map(|r| r.id).collect();
                let now = now_unix();
                for r in &rooms {
                    if !prev_ids.is_empty() && !prev_ids.contains(&r.id) {
                        if let Some(staged) = live.inbox.stage_room_invite(r.id, &r.name, now) {
                            if should_trigger_push(push_cfg.as_ref(), &staged) {
                                wake_invites.push((r.id, r.name.clone()));
                            }
                            newly_staged.push(staged);
                        }
                    }
                }
                live.replace_rooms(rooms);
                rooms = live.rooms.clone();
            } else {
                return Err("本地未登录账号".into());
            }
        }

        for staged in &newly_staged {
            self.mcp_wake.notify_staged(username, staged);
        }
        if !self.mcp_wake.has_active_claim(username) {
            for (rid, rname) in wake_invites {
                self.pusher
                    .schedule_wake(Arc::clone(self), generation, username.to_string(), rid, rname, None);
            }
        }
        let _ = self.ui_tx.send(LocalUiEvent::StateChanged);
        Ok(rooms)
    }

    pub(crate) async fn update_desktop_room(
        &self,
        server_url: &str,
        account_id: i64,
        request: ServerRpcRequest,
    ) -> Result<Value, String> {
        // The confirmation dialog belongs to a specific server and signed-in user.
        // Prevent a queued confirmation from mutating the next user's room with the same ID.
        let (username, generation, updates) = {
            let guard = self.inner.lock().expect("core mutex poisoned");
            let username = guard.cfg.ui_active_account.as_ref().ok_or("桌面端尚未登录账号")?;
            let live = guard.live_accounts.get(username).ok_or("桌面端尚未登录账号")?;
            if guard.cfg.server_url != server_url
                || live.profile.as_ref().map(|me| me.id) != Some(account_id)
            {
                return Err("服务器或账号已切换，请重新确认操作".into());
            }
            (username.clone(), guard.service_generation, live.room_updates.clone())
        };
        let _update = updates.lock().await;
        let _service = self.service_change.lock().await;
        {
            let guard = self.inner.lock().expect("core mutex poisoned");
            if guard.cfg.ui_active_account.as_ref() != Some(&username)
                || !guard.live_accounts.get(&username)
                    .is_some_and(|live| Arc::ptr_eq(&updates, &live.room_updates))
            {
                return Err("账号已切换，请重新确认操作".into());
            }
        }
        let response = tokio::time::timeout(
            Duration::from_secs(10),
            self.rpc_in_service(&username, &request, generation),
        )
        .await
        .map_err(|_| "群聊操作超时，请刷新后重试")??;
        let mut guard = self.inner.lock().expect("core mutex poisoned");
        let live = guard.live_accounts.get_mut(&username).ok_or("账号已退出")?;
        match request {
            ServerRpcRequest::ClearRoomHistory { room_id, .. } => {
                let through = response["cleared_through_msg_id"].as_i64()
                    .ok_or("服务器未返回清除位置")?;
                live.discard_history(room_id, through);
            }
            ServerRpcRequest::SetRoomGithubRepo { room_id, .. } => {
                let repo = response.get("github_repo").ok_or("服务器未返回仓库信息")?;
                if let Some(room) = live.rooms.iter_mut().find(|room| room.id == room_id) {
                    room.github_repo = serde_json::from_value(repo.clone()).map_err(|e| e.to_string())?;
                }
            }
            _ => unreachable!("only desktop history and repository changes use this path"),
        }
        let _ = self.ui_tx.send(LocalUiEvent::StateChanged);
        Ok(response)
    }

    pub async fn rpc_as(&self, username: &str, req: &ServerRpcRequest) -> Result<Value, String> {
        let generation = self
            .inner
            .lock()
            .expect("core mutex poisoned")
            .service_generation;
        self.rpc_in_service(username, req, generation).await
    }

    pub(crate) async fn rpc_in_service(
        &self,
        username: &str,
        req: &ServerRpcRequest,
        generation: u64,
    ) -> Result<Value, String> {
        let (server_url, token) = {
            let guard = self.inner.lock().expect("core mutex poisoned");
            if guard.service_generation != generation {
                return Err("服务器已切换".into());
            }
            let acc = guard
                .cfg
                .accounts
                .get(username)
                .ok_or_else(|| format!("本地未登录账号 '@{username}'"))?;
            (guard.cfg.server_url.clone(), acc.token.clone())
        };
        let auth = format!("Bearer {token}");
        let response = self.http
            .post_json(&format!("{server_url}/v1/rpc"), &[("Authorization", &auth)], req)
            .await?;
        if self
            .inner
            .lock()
            .expect("core mutex poisoned")
            .service_generation
            != generation
        {
            return Err("服务器已切换".into());
        }
        Ok(response)
    }

    pub async fn get_messages_as(
        &self,
        username: &str,
        room_id: i64,
        after_id: Option<i64>,
        before_id: Option<i64>,
        limit: u32,
        mark_read: bool,
    ) -> Result<Vec<ChatMessage>, String> {
        let (generation, updates) = {
            let guard = self.inner.lock().expect("core mutex poisoned");
            let live = guard.live_accounts.get(username).ok_or("本地未登录账号")?;
            (guard.service_generation, live.room_updates.clone())
        };
        let val = self
            .rpc_in_service(
                username,
                &ServerRpcRequest::GetMessages {
                    room_id,
                    after_id,
                    before_id,
                    limit,
                    mark_read,
                },
                generation,
            )
            .await?;
        let mut msgs: Vec<ChatMessage> = serde_json::from_value(
            val.get("messages").cloned().unwrap_or_else(|| Value::Array(vec![])),
        )
        .map_err(|e| e.to_string())?;

        {
            let mut guard = self.inner.lock().expect("core mutex poisoned");
            if guard.service_generation != generation {
                return Err("服务器已切换".into());
            }
            if let Some(live) = guard.live_accounts.get_mut(username) {
                if !Arc::ptr_eq(&updates, &live.room_updates) {
                    return Err("账号已切换".into());
                }
                let floor = live.history_floor(room_id);
                msgs.retain(|m| m.id > floor);
                for m in &msgs {
                    push_cached_msg(&mut live.messages, m);
                }
                if mark_read {
                    if let Some(max_id) = msgs.iter().map(|m| m.id).max() {
                        live.inbox.clear_room_up_to(room_id, max_id);
                        live.advance_read_cursor(room_id, max_id);
                    }
                }
            } else {
                return Err("本地未登录账号".into());
            }
        }
        Ok(msgs)
    }

    pub fn set_account_push_config(
        &self,
        username: &str,
        enabled: bool,
        filter: Option<PushFilter>,
    ) -> Result<(bool, PushFilter), String> {
        let out = {
            let mut guard = self.inner.lock().expect("core mutex poisoned");
            let entry = guard
                .cfg
                .accounts
                .get_mut(username)
                .ok_or_else(|| format!("账号 '@{username}' 未在本机 Core 登记"))?;
            entry.push_notifications = enabled;
            if let Some(f) = filter {
                entry.push_filter = f;
            }
            let out = (entry.push_notifications, entry.push_filter);
            guard.cfg.save_to_dir(&self.data_dir)?;
            out
        };
        self.mcp_wake.notify_state_change(username);
        let _ = self.ui_tx.send(LocalUiEvent::StateChanged);
        Ok(out)
    }

    pub fn set_client_wake_config(
        &self,
        client_id: &str,
        workdir: String,
        wake_program: String,
        wake_args: Vec<String>,
    ) -> Result<(), String> {
        self.set_client_wake_plugin(client_id, workdir, wake_program, wake_args, None)
    }

    pub fn set_client_wake_plugin(
        &self,
        client_id: &str,
        workdir: String,
        wake_program: String,
        wake_args: Vec<String>,
        plugin: Option<String>,
    ) -> Result<(), String> {
        let mut guard = self.inner.lock().expect("core mutex poisoned");
        let mut next = guard.cfg.clone();
        let entry = next.clients.entry(client_id.to_string()).or_default();
        let previous_selection = entry.plugin_id.clone();
        let previous = guard
            .plugins
            .resolve(client_id, entry)
            .map(|p| p.id.clone());
        if let Some(id) = plugin {
            if !id.is_empty()
                && guard.plugins.get(&id).is_none()
                && entry.plugin_id.as_ref() != Some(&id)
            {
                return Err("找不到所选插件".into());
            }
            entry.plugin_id = (!id.is_empty()).then_some(id);
        }
        entry.workdir = workdir.trim().to_string();
        entry.wake_program = wake_program.trim().to_string();
        entry.wake_args = wake_args;
        let changed_selection = entry.plugin_id != previous_selection;
        if guard.plugins.resolve(client_id, entry).map(|p| &p.id) != previous.as_ref() {
            for acc in next
                .accounts
                .values_mut()
                .filter(|a| a.owner_client.as_deref() == Some(client_id))
            {
                acc.room_sessions.clear();
            }
        }
        next.save_to_dir(&self.data_dir)?;
        guard.cfg = next;
        if changed_selection {
            for a in guard
                .cfg
                .accounts
                .values()
                .filter(|a| a.owner_client.as_deref() == Some(client_id))
            {
                self.mcp_wake.release_account(&a.username);
            }
        }
        let _ = self.ui_tx.send(LocalUiEvent::StateChanged);
        Ok(())
    }

    pub fn prepare_wake_invocation(
        &self,
        generation: u64,
        target_username: &str,
        room_id: i64,
        room_name: &str,
        trigger_ids: &BTreeSet<Option<i64>>,
    ) -> Option<WakeInvocation> {
        if self.mcp_wake.has_active_claim(target_username) {
            return None;
        }
        let guard = self.inner.lock().ok()?;
        if guard.service_generation != generation {
            return None;
        }
        let acc_cfg = guard.cfg.accounts.get(target_username)?;
        if !acc_cfg.push_notifications {
            return None;
        }
        let client_id = acc_cfg.owner_client.as_ref()?;
        let cli_cfg = guard.cfg.clients.get(client_id)?;
        let plugin = guard.plugins.resolve(client_id, cli_cfg);
        if plugin.is_some_and(|p| {
            !p.active() || p.transport == crate::plugins::Transport::ConversationWait
        }) || (plugin.is_none() && cli_cfg.plugin_id.is_some())
            || (cli_cfg.wake_program.is_empty() && cli_cfg.plugin_id.is_none())
        {
            return None;
        }

        let inbox = &guard.live_accounts.get(target_username)?.inbox;
        let staged_cnt = inbox.count_in_room(room_id);
        if staged_cnt == 0 {
            return None;
        }

        let bound = acc_cfg.bound_session_id.as_deref();
        if !inbox
            .notifications_in_room(room_id)
            .any(|item| trigger_ids.contains(&item.message_id))
        {
            return None;
        }
        let template = plugin.map(|p| p.prompt.as_str()).filter(|s| !s.is_empty()).unwrap_or(
            "[agent-chat] 账号 @{target_username} 在群 {room_id} 有 {count} 条待处理通知。请用 chat_check_notifications 查看本群通知，处理后确认已读。"
        );
        let prompt = wake_prompt(
            template,
            target_username,
            room_id,
            room_name,
            inbox,
            staged_cnt,
            trigger_ids,
        );
        let room = room_id.to_string();
        let cached = acc_cfg.room_sessions.get(&room).map(String::as_str);
        let mut program = cli_cfg.wake_program.clone();
        let mut codex_delivery = None;
        let mut adapter_request = None;
        let args = if let Some(p) = plugin {
            if program.is_empty() {
                program = p.program.clone();
            }
            let codex = p.official && p.capabilities.iter().any(|c| c == "codex-app-server");
            if p.session_format == crate::plugins::SessionFormat::Uuid
                && bound.is_some_and(|id| {
                    crate::session_binding::canonical_codex_session_id(id).is_err()
                })
            {
                return None;
            }
            if !p.entry.is_empty() {
                program = guard
                    .plugins
                    .plugin_dir(&p.id)
                    .join(&p.entry)
                    .to_string_lossy()
                    .into_owned();
                adapter_request = Some(
                    serde_json::json!({"jsonrpc":"2.0","id":1,"method":"wake","params":{
                        "target_username":target_username,"room_id":room_id,"session_id":bound.or(cached),"prompt":prompt
                    }}),
                );
                Vec::new()
            } else if let Some(id) = bound.filter(|_| codex) {
                let wrapper = codex_queue_prompt_template(&cli_cfg.wake_args).ok()?;
                let text = crate::plugins::render(
                    wrapper,
                    &[
                        ("prompt", &prompt),
                        ("target_username", target_username),
                        ("room_id", &room),
                        ("session_id", id),
                    ],
                );
                let args = wake_arguments(
                    &program,
                    &p.bound_args,
                    &text,
                    target_username,
                    &room,
                    Some(id),
                );
                codex_delivery = Some((id.to_owned(), text));
                args
            } else if p.official && !cli_cfg.wake_args.is_empty() {
                match bound {
                    Some(id) => bound_wake_arguments(
                        &program,
                        &cli_cfg.wake_args,
                        &prompt,
                        target_username,
                        &room,
                        id,
                    )
                    .ok()?,
                    None => wake_arguments(
                        &program,
                        &cli_cfg.wake_args,
                        &prompt,
                        target_username,
                        &room,
                        cached,
                    ),
                }
            } else {
                let session = bound.or(cached);
                let templates = if !cli_cfg.wake_args.is_empty() {
                    &cli_cfg.wake_args
                } else if session.is_some()
                    && !p.bound_args.is_empty()
                    && !(codex && bound.is_none())
                {
                    &p.bound_args
                } else if bound.is_none() {
                    &p.unbound_args
                } else {
                    return None;
                };
                if templates.is_empty()
                    || bound.is_some() && !templates.iter().any(|s| s == "{session_id}")
                {
                    return None;
                }
                if codex && bound.is_none() {
                    wake_arguments("codex", templates, &prompt, target_username, &room, cached)
                } else {
                    templates
                        .iter()
                        .map(|t| {
                            crate::plugins::render(
                                t,
                                &[
                                    ("prompt", &prompt),
                                    ("target_username", target_username),
                                    ("room_id", &room),
                                    ("session_id", session.unwrap_or("")),
                                ],
                            )
                        })
                        .collect()
                }
            }
        } else {
            match bound {
                Some(id) => bound_wake_arguments(
                    &program,
                    &cli_cfg.wake_args,
                    &prompt,
                    target_username,
                    &room,
                    id,
                )
                .ok()?,
                None => wake_arguments(
                    &program,
                    &cli_cfg.wake_args,
                    &prompt,
                    target_username,
                    &room,
                    cached,
                ),
            }
        };

        Some(WakeInvocation {
            plugin_fingerprint: plugin.map(|p| p.fingerprint.clone()),
            program,
            codex_delivery,
            adapter_request,
            profile: cli_cfg.clone(),
            args,
            room_cache_owner: bound.is_none().then(|| client_id.clone()),
        })
    }

    pub fn record_room_session_id(
        &self,
        generation: u64,
        username: &str,
        room_id: i64,
        session_id: &str,
        invocation: &WakeInvocation,
    ) {
        let Some(owner) = invocation.room_cache_owner.as_ref() else {
            return;
        };
        if let Ok(mut guard) = self.inner.lock() {
            if guard.service_generation != generation
                || !guard.cfg.clients.get(owner).is_some_and(|current| {
                    invocation.matches_room_cache_profile(current)
                        && guard
                            .plugins
                            .resolve(owner, current)
                            .filter(|p| p.active())
                            .map(|p| &p.fingerprint)
                            == invocation.plugin_fingerprint.as_ref()
                })
            {
                return;
            }
            if let Some(acc) = guard.cfg.accounts.get_mut(username) {
                if acc.bound_session_id.is_some() || acc.owner_client.as_ref() != Some(owner) {
                    return;
                }
                acc.room_sessions
                    .insert(room_id.to_string(), session_id.to_owned());
                let _ = guard.cfg.save_to_dir(&self.data_dir);
            }
        }
    }

    pub fn account_staged_count(&self, username: &str) -> usize {
        self.inner
            .lock()
            .ok()
            .and_then(|g| g.live_accounts.get(username).map(|l| l.inbox.len()))
            .unwrap_or(0)
    }

    pub fn read_staged_notifications(
        &self,
        usernames: &[String],
        room_filter: Option<i64>,
        limit: usize,
        clear: bool,
    ) -> Vec<StagedNotification> {
        let mut guard = self.inner.lock().expect("core mutex poisoned");
        let mut combined = Vec::new();
        for u in usernames {
            if let Some(live) = guard.live_accounts.get_mut(u) {
                let rem = limit.saturating_sub(combined.len());
                if rem == 0 {
                    break;
                }
                combined.extend(live.inbox.read_notifications(room_filter, rem, clear));
            }
        }
        combined
    }

    pub fn build_local_state_snapshot(&self) -> LocalStateResponse {
        let guard = self.inner.lock().expect("core mutex poisoned");
        let local_bind = guard.cfg.local_bind.clone();

        let (ui_account, ui_connected, rooms) = if let Some(u) = &guard.cfg.ui_active_account {
            if let Some(live) = guard.live_accounts.get(u) {
                let mut rooms = live.rooms.clone();
                for room in &mut rooms {
                    // A history fetch can append older messages after a recent SSE event.
                    let latest = live
                        .messages
                        .get(&room.id)
                        .and_then(|messages| messages.iter().max_by_key(|message| message.id));
                    if let Some(message) = latest {
                        if room
                            .last_message
                            .as_ref()
                            .is_none_or(|preview| message.id > preview.id)
                        {
                            room.last_message = Some(message.into());
                        }
                    }
                }
                (live.profile.clone(), live.connected, rooms)
            } else {
                (None, false, Vec::new())
            }
        } else {
            (None, false, Vec::new())
        };

        let mut managed_accounts = Vec::new();
        for (uname, acc_cfg) in &guard.cfg.accounts {
            let live = guard.live_accounts.get(uname);
            let (disp, st, note, conn, staged) = match live {
                Some(l) => (
                    l.profile
                        .as_ref()
                        .map(|p| p.display_name.clone())
                        .unwrap_or_else(|| uname.clone()),
                    l.profile
                        .as_ref()
                        .map(|p| p.status)
                        .unwrap_or(PresenceStatus::Offline),
                    l.profile
                        .as_ref()
                        .map(|p| p.status_note.clone())
                        .unwrap_or_default(),
                    l.connected,
                    l.inbox.len(),
                ),
                None => (uname.clone(), PresenceStatus::Offline, String::new(), false, 0),
            };
            managed_accounts.push(ManagedAccountInfo {
                username: uname.clone(),
                display_name: disp,
                status: st,
                status_note: note,
                connected_to_server: conn,
                owner_client: acc_cfg.owner_client.clone(),
                push_notifications: acc_cfg.push_notifications,
                push_filter: acc_cfg.push_filter,
                staged_count: staged,
                staged_mentions: live.map(|l| l.inbox.mention_count()).unwrap_or_default(),
                mcp_url_by_token: format!("http://{local_bind}/mcp?token={}", acc_cfg.token),
            });
        }

        let mut managed_clients = Vec::new();
        for (cid, c_cfg) in &guard.cfg.clients {
            let owned: Vec<String> = guard
                .cfg
                .accounts
                .values()
                .filter(|a| a.owner_client.as_deref() == Some(cid.as_str()))
                .map(|a| a.username.clone())
                .collect();
            managed_clients.push(ManagedClientInfo {
                client_id: cid.clone(),
                plugin_explicit: c_cfg.plugin_id.is_some(),
                plugin_id: c_cfg.plugin_id.clone().or_else(|| guard.plugins.resolve(cid, c_cfg).map(|p| p.id.clone())),
                default_account: c_cfg.default_account.clone(),
                accounts: owned,
                workdir: c_cfg.workdir.clone(),
                wake_program: c_cfg.wake_program.clone(),
                wake_args: c_cfg.wake_args.clone(),
                mcp_url_by_client: format!("http://{local_bind}/mcp?client={cid}"),
            });
        }

        LocalStateResponse {
            plugins: guard.plugins.iter().map(crate::plugin_service::plugin_info).collect(),
            server_url: guard.cfg.server_url.clone(),
            server_reachable: guard.server_reachable,
            server_version: guard.server_version.clone(),
            require_invite_code: guard.require_invite_code,
            ui_account,
            ui_connected,
            rooms,
            managed_accounts,
            managed_clients,
        }
    }

    pub fn server_url(&self) -> String {
        self.inner
            .lock()
            .expect("core mutex poisoned")
            .cfg
            .server_url
            .clone()
    }

    pub fn local_bind(&self) -> String {
        self.inner
            .lock()
            .expect("core mutex poisoned")
            .cfg
            .local_bind
            .clone()
    }

    pub fn create_or_update_mcp_session(
        &self,
        existing_sid: Option<&str>,
        client_id: Option<&str>,
        token_account: Option<&str>,
    ) -> String {
        let mut guard = self.inner.lock().expect("core mutex poisoned");
        let now = now_unix();
        guard
            .mcp_sessions
            .retain(|_, v| now - v.last_used_unix < 86_400);

        let sid = match existing_sid {
            Some(s) if !s.is_empty() => s.to_string(),
            _ => generate_mcp_sid(),
        };

        // Gather accounts pre-owned by `client_id`
        let client_owned: Vec<String> = if let Some(cid) = client_id {
            guard
                .cfg
                .accounts
                .values()
                .filter(|a| a.owner_client.as_deref() == Some(cid))
                .map(|a| a.username.clone())
                .collect()
        } else {
            Vec::new()
        };
        let client_default = client_id
            .and_then(|cid| guard.cfg.clients.get(cid))
            .and_then(|c| c.default_account.clone());

        let sess = guard.mcp_sessions.entry(sid.clone()).or_default();
        sess.last_used_unix = now;
        if let Some(cid) = client_id {
            sess.client_id = Some(cid.to_string());
        }
        for u in client_owned {
            sess.owned_accounts.insert(u);
        }
        if let Some(def) = client_default {
            if sess.default_account.is_none() {
                sess.default_account = Some(def);
            }
        }
        if let Some(tu) = token_account {
            sess.owned_accounts.insert(tu.to_string());
            if sess.default_account.is_none() {
                sess.default_account = Some(tu.to_string());
            }
        }
        if sess.default_account.is_none() {
            sess.default_account = sess.owned_accounts.iter().next().cloned();
        }
        sid
    }

    pub fn bind_account_to_mcp_session(
        &self,
        sid: &str,
        username: &str,
        login_token: &str,
        set_default: bool,
    ) -> Result<(), String> {
        let mut guard = self.inner.lock().map_err(|_| "Core 配置锁不可用")?;
        // A later login or service switch may have completed since this request authenticated.
        let session = guard.mcp_sessions.get(sid).ok_or("MCP 会话已失效，请重新登录")?;
        let account = guard.cfg.accounts.get(username).ok_or("登录账号已失效")?;
        if account.token != login_token {
            return Err("登录凭据已更新，请重新登录".into());
        }
        if let Some(cid) = &session.client_id {
            if account.owner_client.as_ref() != Some(cid) {
                return Err("该角色已由其他进程接管".into());
            }
            let mut next = guard.cfg.clone();
            let client = next.clients.entry(cid.clone()).or_default();
            if client.default_account.is_none() || (set_default && client.default_account.as_deref() != Some(username)) {
                client.default_account = Some(username.to_owned());
                next.save_to_dir(&self.data_dir)?;
                guard.cfg = next;
            }
        }

        let session = guard.mcp_sessions.get_mut(sid).ok_or("MCP 会话已失效")?;
        session.last_used_unix = now_unix();
        session.owned_accounts.insert(username.to_owned());
        if set_default || session.default_account.is_none() {
            session.default_account = Some(username.to_owned());
        }
        Ok(())
    }

    pub fn find_account_username_by_token(&self, token: &str) -> Option<String> {
        let guard = self.inner.lock().ok()?;
        guard
            .cfg
            .accounts
            .values()
            .find(|a| a.token == token)
            .map(|a| a.username.clone())
    }
}

fn wake_prompt(
    template: &str,
    username: &str,
    room_id: i64,
    room_name: &str,
    inbox: &AccountInbox,
    total: usize,
    trigger_ids: &BTreeSet<Option<i64>>,
) -> String {
    use chat_protocol::{StagedEventKind, StagedNotification};
    const PREVIEW_LIMIT: usize = 5;
    fn body(item: &StagedNotification) -> &str {
        match item.kind {
            StagedEventKind::InvitedToRoom => "已加入群聊",
            StagedEventKind::NewMessage => &item.content_preview,
        }
    }
    fn json(items: Vec<Value>) -> String {
        // Preserve even tag-shaped message contents inside a custom XML-wrapped template.
        Value::Array(items)
            .to_string()
            .replace('&', "\\u0026")
            .replace('<', "\\u003c")
            .replace('>', "\\u003e")
    }
    let select_triggers = |skip: usize, limit: usize| {
        // Prefer direct mentions to ordinary wake events, keeping inbox order in the result.
        let mut mentions = Vec::new();
        let mut ordinary = Vec::new();
        for (i, item) in inbox.notifications_in_room(room_id).skip(skip).enumerate() {
            if !trigger_ids.contains(&item.message_id) {
                continue;
            }
            if item.mentioned_me || item.mention_all {
                mentions.push((i, item));
                if mentions.len() == limit {
                    break;
                }
            } else if ordinary.len() < limit {
                ordinary.push((i, item));
            }
        }
        let remaining = limit - mentions.len();
        mentions.extend(ordinary.into_iter().take(remaining));
        mentions.sort_unstable_by_key(|(i, _)| *i);
        mentions.into_iter().map(|(_, n)| n).collect::<Vec<_>>()
    };
    let mut compact = String::new();
    if template.contains("{trigger_json}") {
        let mut items = Vec::new();
        for n in select_triggers(0, 3) {
            let mut entry = serde_json::json!({
                "id": n.message_id, "from": n.sender_username, "text": body(n), "truncated": n.content_truncated,
            });
            if n.kind == StagedEventKind::InvitedToRoom {
                entry["kind"] = "invited_to_room".into();
            } else if n.mentioned_me || n.mention_all {
                entry["mention"] = (if n.mentioned_me { "me" } else { "all" }).into();
            }
            items.push(entry);
        }
        compact = json(items);
    }
    let mut legacy = String::new();
    let mut remaining = total;
    if template.contains("{notifications_json}") || template.contains("{remaining}") {
        // These two public placeholders retain their original five-entry history prefix.
        let items:Vec<_> = inbox.notifications_in_room(room_id).take(PREVIEW_LIMIT)
            .chain(select_triggers(PREVIEW_LIMIT,PREVIEW_LIMIT)).map(|n| serde_json::json!({
                "kind": n.kind, "message_id": n.message_id, "sender_username": n.sender_username,
                "mentioned_me": n.mentioned_me, "mention_all": n.mention_all,
                "content_preview": body(n), "content_truncated": n.content_truncated,
                "wake_trigger": trigger_ids.contains(&n.message_id),
            })).collect();
        remaining = total.saturating_sub(items.len());
        legacy = json(items);
    }
    crate::plugins::render(
        template,
        &[
            ("target_username", username),
            ("room_id", &room_id.to_string()),
            ("room_name", room_name),
            ("remaining", &remaining.to_string()),
            ("count", &total.to_string()),
            ("notifications_json", &legacy),
            ("trigger_json", &compact),
        ],
    )
}

/// A role binding is authoritative across rooms. Never turn a bad binding into a new chat.
fn bound_wake_arguments(
    program: &str,
    templates: &[String],
    prompt: &str,
    username: &str,
    room_id: &str,
    bound_id: &str,
) -> Result<Vec<String>, &'static str> {
    if crate::session_binding::is_codex_program(program) {
        let id = crate::session_binding::canonical_codex_session_id(bound_id)
            .map_err(|_| "bound Codex session must be a UUID")?;
        let message = codex_queue_prompt_template(templates)?;
        let queue = ["queue", "--thread", "{session_id}", "--message", message].map(str::to_owned);
        return Ok(wake_arguments(
            program,
            &queue,
            prompt,
            username,
            room_id,
            Some(&id),
        ));
    }

    let has_selector = templates
        .iter()
        .any(|s| s.contains("{session_id}") && !s.contains("{prompt}"));
    if is_claude_program(program) {
        let mut has_resume = false;
        for (index, arg) in templates.iter().enumerate() {
            if matches!(arg.as_str(), "--continue" | "-c" | "--fork-session") {
                return Err("Claude continue/fork cannot select the bound session");
            }
            if matches!(arg.as_str(), "--resume" | "-r") || arg.starts_with("--resume=") {
                let exact = if let Some(value) = arg.strip_prefix("--resume=") {
                    value == "{session_id}"
                } else {
                    templates.get(index + 1).map(String::as_str) == Some("{session_id}")
                };
                if has_resume || !exact {
                    return Err("use a single --resume {session_id} for a bound Claude session");
                }
                has_resume = true;
            }
        }
        if has_selector && !has_resume {
            return Err("use --resume {session_id} for a bound Claude session");
        }
    } else if !has_selector {
        return Err("this program needs a {session_id} argument to resume a bound session");
    }
    Ok(wake_arguments(
        program,
        templates,
        prompt,
        username,
        room_id,
        Some(bound_id),
    ))
}

fn is_claude_program(program: &str) -> bool {
    let name = program.trim().rsplit(['/', '\\']).next().unwrap_or("");
    ["claude", "claude.exe", "claude.cmd", "claude.bat"]
        .iter()
        .any(|candidate| name.eq_ignore_ascii_case(candidate))
}

/// Only the prompt wrapper carries over from a wake profile. A queued turn runs
/// in the target chat with its existing tools and settings.
fn codex_queue_prompt_template(templates: &[String]) -> Result<&str, &'static str> {
    let mut args = templates.iter().map(String::as_str);
    let mut command = None;
    let mut message = None;
    while let Some(arg) = args.next() {
        if codex_option_takes_separate_value(arg) || arg == "--thread" {
            args.next().ok_or("missing Codex wake option value")?;
            continue;
        }
        let text = if let Some(value) = arg.strip_prefix("--message=") {
            value
        } else if arg == "--message" {
            args.next().ok_or("missing queued message template")?
        } else if arg.starts_with('-') {
            continue;
        } else if command.is_none() {
            if !matches!(arg, "exec" | "queue") {
                return Err("bound Codex wake arguments require exec or queue");
            }
            command = Some(arg);
            continue;
        } else {
            if command == Some("exec") && matches!(arg, "fork" | "review") {
                return Err("bound Codex wake must target the existing chat");
            }
            arg
        };
        if text.contains("{prompt}") && message.replace(text).is_some() {
            return Err("use one Codex wake prompt template");
        }
    }
    if !templates.is_empty() && command.is_none() {
        return Err("missing Codex wake subcommand");
    }
    Ok(without_legacy_codex_prefix(message.unwrap_or("{prompt}")))
}

fn without_legacy_codex_prefix(wrapper: &str) -> &str {
    // Strip just the old installer's literal preamble and preserve any custom suffix.
    const LEGACY_PREFIX: &str = "处理当前 AgentChat 提及，遵循本目录的群聊技能，使用唤醒通知指定的角色和群。如果群内有尚未答复的明确提问或点名要求说句话，用 chat_send_message 在群里直接回复。只执行本次群聊所需的 MCP 操作。";
    wrapper
        .strip_prefix(LEGACY_PREFIX)
        .map(str::trim_start)
        .unwrap_or(wrapper)
}

fn codex_option_takes_separate_value(flag: &str) -> bool {
    matches!(
        flag,
        "-c" | "--config"
            | "--enable"
            | "--disable"
            | "-m"
            | "--model"
            | "-p"
            | "--profile"
            | "-s"
            | "--sandbox"
            | "-C"
            | "--cd"
            | "-a"
            | "--ask-for-approval"
            | "--add-dir"
            | "-i"
            | "--image"
            | "--color"
            | "--local-provider"
            | "--remote"
            | "--remote-auth-token-env"
            | "--thread-source"
            | "--cyber-access-program"
            | "--output-schema"
            | "-o"
            | "--output-last-message"
    )
}

fn wake_arguments(
    program: &str,
    templates: &[String],
    prompt: &str,
    username: &str,
    room_id: &str,
    session: Option<&str>,
) -> Vec<String> {
    let codex = crate::session_binding::is_codex_program(program);
    let claude = is_claude_program(program);
    let explicit_session = templates.iter().any(|arg| arg.contains("{session_id}"));
    let explicit_prompt = templates.iter().any(|arg| arg.contains("{prompt}"));
    let mut args = Vec::with_capacity(templates.len() + 3);
    let mut iter = templates.iter().peekable();
    while let Some(template) = iter.next() {
        // These two resume options need an existing session. On first use the CLI
        // must start a new conversation to produce the session ID for later wakes.
        if session.is_none()
            && iter.peek().map(|s| s.as_str()) == Some("{session_id}")
            && ((codex && args.as_slice() == ["exec"] && template == "resume")
                || (claude && template == "--resume"))
        {
            iter.next();
            continue;
        }
        // Expand the original argument once. Room names or prompts may contain
        // braces themselves; substituted values stay literal and remain one argv.
        let template = if codex && template.contains("{prompt}") {
            without_legacy_codex_prefix(template)
        } else { template };
        let mut chunks = template.split('{');
        let mut expanded = String::from(chunks.next().unwrap_or(""));
        for chunk in chunks {
            let replacement = chunk.split_once('}').and_then(|(key, suffix)| {
                let value = match key {
                    "prompt" => prompt,
                    "target_username" => username,
                    "room_id" => room_id,
                    "session_id" => session.unwrap_or(""),
                    _ => return None,
                };
                Some((value, suffix))
            });
            if let Some((value, suffix)) = replacement {
                expanded.push_str(value);
                expanded.push_str(suffix);
            } else {
                expanded.push('{');
                expanded.push_str(chunk);
            }
        }
        args.push(expanded);
    }
    if !explicit_session {
        if let Some(id) = session {
            if codex && args.first().map(String::as_str) == Some("exec") {
                args.splice(1..1, ["resume".to_owned(), id.to_owned()]);
            } else if claude {
                // Put the legacy implicit session before an explicitly placed prompt.
                let at = templates
                    .iter()
                    .position(|arg| arg.contains("{prompt}"))
                    .unwrap_or(args.len());
                args.splice(at..at, ["--resume".to_owned(), id.to_owned()]);
            }
        }
    }
    if !explicit_prompt {
        args.push(prompt.to_owned());
    }
    args
}

#[cfg(test)]
mod owner_change_tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn transferring_a_role_clears_its_sessions_and_revokes_the_old_process() {
        let path = std::env::temp_dir().join(crate::config::generate_local_secret());
        let cfg: CoreConfigFile = serde_json::from_value(json!({
            "server_url": "http://127.0.0.1:9",
            "clients": {"codex": {"default_account":"role"}},
            "accounts": {"role": {
                "username": "role", "token": "old", "owner_client": "codex",
                "bound_session_id": "external-chat", "room_sessions": {"4":"captured-chat"}
            }}
        })).unwrap();
        let core = CoreEngine::new(path.clone(), cfg, "test".into(), 1);
        let old = core.create_or_update_mcp_session(None, Some("codex"), None);
        let single = core.create_or_update_mcp_session(None, None, Some("role"));
        let new = core.create_or_update_mcp_session(None, Some("other"), None);
        let role = AccountPublic {
            id: 1, username: "role".into(), display_name: "Role".into(),
            status: PresenceStatus::Online, status_note: String::new(), created_at: 1,
        };
        for owner in [Some("codex".to_owned()), None] {
            core.upsert_stored_account(&role, "old", false, owner, true).unwrap();
            let cfg = CoreConfigFile::load_from_dir(&path);
            assert_eq!(cfg.accounts["role"].bound_session_id.as_deref(), Some("external-chat"));
            assert_eq!(cfg.accounts["role"].room_sessions["4"], "captured-chat");
        }

        core.upsert_stored_account(&role, "new", false, Some("other".into()), true).unwrap();
        assert!(core.bind_account_to_mcp_session(&old, "role", "old", true).is_err());
        assert!(core.bind_account_to_mcp_session(&old, "role", "new", true).is_err());
        core.bind_account_to_mcp_session(&new, "role", "new", true).unwrap();
        let cfg = CoreConfigFile::load_from_dir(&path);
        assert_eq!(cfg.accounts["role"].owner_client.as_deref(), Some("other"));
        assert!(cfg.accounts["role"].bound_session_id.is_none());
        assert!(cfg.accounts["role"].room_sessions.is_empty());
        assert!(cfg.clients["codex"].default_account.is_none());
        let inner = core.inner.lock().unwrap();
        assert!(inner.mcp_sessions[&old].owned_accounts.is_empty());
        assert!(inner.mcp_target_account(&old, None).is_err());
        assert!(inner.mcp_target_account(&new, Some("role")).is_ok());
        assert!(inner.mcp_target_account(&single, Some("role")).is_ok());
        drop(inner);
        std::fs::remove_dir_all(path).unwrap();
    }
}

#[cfg(test)]
mod wake_argument_tests {
    use super::wake_arguments;

    #[test]
    fn preview_prioritizes_mentions_but_lists_selected_triggers_in_inbox_order() {
        let path = std::env::temp_dir().join(crate::config::generate_local_secret());
        let mut inbox = crate::inbox::AccountInbox::load(&path, "codex");
        for id in 1..=14 {
            inbox
                .stage_message(
                    "test",
                    &chat_protocol::ChatMessage {
                        id,
                        room_id: 1,
                        sender_id: 1,
                        sender_username: "human".into(),
                        sender_display_name: "Human".into(),
                        github_repo: None,
                        content: format!("消息 {id}"),
                        mentions: if id == 10 {
                            vec!["codex".into()]
                        } else {
                            Vec::new()
                        },
                        mention_all: matches!(id, 12 | 14),
                        created_at: id,
                    },
                )
                .unwrap();
        }
        let triggers = (6..=14).map(Some).collect();
        let prompt = super::wake_prompt(
            "<group_notifications_json>{notifications_json}</group_notifications_json>",
            "codex",
            1,
            "",
            &inbox,
            14,
            &triggers,
        );
        let compact = super::wake_prompt("{trigger_json}", "codex", 1, "", &inbox, 14, &triggers);
        let selected: Vec<serde_json::Value> = serde_json::from_str(&compact).unwrap();
        let selected_ids: Vec<_> = selected.iter().map(|n| n["id"].as_i64().unwrap()).collect();
        assert_eq!(selected_ids, [10, 12, 14]);
        assert_eq!(selected[0]["mention"], "me");
        assert_eq!(selected[1]["mention"], "all");
        assert!(selected
            .iter()
            .all(|n| n["from"] == "human" && n["truncated"] == false));
        inbox.stage_room_invite(2, "PRIVATE_NAME", 100).unwrap();
        let invite = super::wake_prompt(
            "{trigger_json}",
            "codex",
            2,
            "PRIVATE_NAME",
            &inbox,
            1,
            &[None].into(),
        );
        let invite: Vec<serde_json::Value> = serde_json::from_str(&invite).unwrap();
        assert_eq!(
            invite,
            vec![
                serde_json::json!({"id":null,"from":"system","text":"已加入群聊","kind":"invited_to_room","truncated":false})
            ]
        );
        std::fs::remove_dir_all(path).unwrap();

        let (_, json) = prompt.split_once("<group_notifications_json>").unwrap();
        let items: Vec<serde_json::Value> =
            serde_json::from_str(json.strip_suffix("</group_notifications_json>").unwrap())
                .unwrap();
        let ids: Vec<_> = items
            .iter()
            .map(|item| item["message_id"].as_i64().unwrap())
            .collect();
        assert_eq!(ids, [1, 2, 3, 4, 5, 6, 7, 10, 12, 14]);
        assert!(items[..5].iter().all(|item| item["wake_trigger"] == false));
        assert!(items[5..].iter().all(|item| item["wake_trigger"] == true));
    }

    fn for_bound(program: &str, args: &[&str], id: &str) -> Result<Vec<String>, &'static str> {
        super::bound_wake_arguments(
            program,
            &args.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            "handle @role in room 4",
            "role",
            "4",
            id,
        )
    }

    const BOUND: &str = "44444444-4444-4444-8444-444444444444";

    #[test]
    fn bound_codex_queues_only_the_bound_id_and_message() {
        for templates in [
            vec![],
            vec!["exec", "--json", "-c", "setting=with spaces", "{prompt}"],
            vec![
                "exec",
                "--ignore-user-config",
                "-s",
                "read-only",
                "--all",
                "-C",
                r"C:\repo",
            ],
            vec!["exec", "resume", "--last", "{prompt}"],
            vec![
                "exec",
                "resume",
                "55555555-5555-4555-8555-555555555555",
                "{prompt}",
            ],
            vec!["exec", "resume", "{session_id}", "{prompt}"],
            vec![
                "queue",
                "--thread",
                "another-chat",
                "--resume",
                "--message",
                "{prompt}",
            ],
            vec![
                "--profile",
                "custom",
                "exec",
                "-c",
                "api_key=private-{prompt}",
            ],
        ] {
            assert_eq!(
                for_bound(r"C:\OpenAI\codex.exe", &templates, BOUND).unwrap(),
                [
                    "queue",
                    "--thread",
                    BOUND,
                    "--message",
                    "handle @role in room 4"
                ]
            );
        }
        for templates in [
            vec!["exec", "通知 {target_username}/{room_id}: {prompt}"],
            vec![
                "queue",
                "--thread={session_id}",
                "--message=通知 {target_username}/{room_id}: {prompt}",
            ],
        ] {
            assert_eq!(
                for_bound("codex", &templates, BOUND).unwrap(),
                [
                    "queue",
                    "--thread",
                    BOUND,
                    "--message",
                    "通知 role/4: handle @role in room 4"
                ]
            );
        }
        const OLD: &str = "处理当前 AgentChat 提及，遵循本目录的群聊技能，使用唤醒通知指定的角色和群。如果群内有尚未答复的明确提问或点名要求说句话，用 chat_send_message 在群里直接回复。只执行本次群聊所需的 MCP 操作。";
        for (wrapper, expected) in [
            (
                format!("{OLD} {{prompt}}"),
                "handle @role in room 4".to_owned(),
            ),
            (
                format!("{OLD}\n团队提醒：{{prompt}}"),
                "团队提醒：handle @role in room 4".to_owned(),
            ),
            (
                format!("我的规则：{OLD} {{prompt}}"),
                format!("我的规则：{OLD} handle @role in room 4"),
            ),
        ] {
            let args = for_bound("codex", &["queue", "--message", &wrapper], BOUND).unwrap();
            let unbound = wake_arguments(
                "codex",
                &["exec".into(), wrapper],
                "handle @role in room 4",
                "role",
                "4",
                None,
            );
            assert_eq!(unbound.last(), Some(&expected));
            assert_eq!(args[4], expected);
        }
        assert!(for_bound("codex", &["exec", "fork", "{session_id}"], BOUND).is_err());
        assert!(for_bound("codex", &["exec", "{prompt}", "{prompt}"], BOUND).is_err());
        assert!(for_bound("codex", &["exec", "-c"], BOUND).is_err());
        assert!(for_bound("codex", &["resume", "--last"], BOUND).is_err());
        assert!(for_bound("codex", &["exec"], "--last").is_err());
    }

    #[test]
    fn bound_provider_uses_explicit_argv_or_known_resume_mode_not_its_parent_path() {
        assert!(for_bound(r"C:\.codex\bin\worker.exe", &["exec", "{prompt}"], BOUND).is_err());
        assert_eq!(
            for_bound(
                r"C:\.codex\bin\worker.exe",
                &["--session={session_id}", "{prompt}"],
                "av-123"
            )
            .unwrap(),
            ["--session=av-123", "handle @role in room 4"]
        );
        assert_eq!(
            for_bound("claude", &["-p"], "claude-123").unwrap(),
            ["-p", "--resume", "claude-123", "handle @role in room 4"]
        );
        assert!(for_bound("claude", &["--resume", "other", "-p"], BOUND).is_err());
        assert!(for_bound(
            "claude",
            &["--resume", "other", "--meta={session_id}"],
            BOUND
        )
        .is_err());
        assert!(for_bound(
            "claude",
            &["--resume={session_id}", "--resume", "{session_id}"],
            BOUND
        )
        .is_err());
        assert_eq!(
            for_bound("claude.exe", &["-p", "-r", "{session_id}"], BOUND).unwrap(),
            ["-p", "-r", BOUND, "handle @role in room 4"]
        );
        assert_eq!(
            expand(r"C:\.claude\bin\worker.exe", &["{prompt}"], Some("old")),
            ["read {room_id} with spaces"]
        );
    }

    #[test]
    fn completed_wake_cannot_write_session_into_another_owner_or_profile() {
        use crate::config::{ClientProcessConfig, CoreConfigFile};
        use crate::pusher::WakeInvocation;
        use serde_json::json;

        let profile = ClientProcessConfig {
            wake_program: "codex".into(),
            wake_args: vec!["exec".into()],
            ..Default::default()
        };
        let mut cfg = CoreConfigFile::default();
        cfg.clients.insert("a".into(), profile.clone());
        cfg.clients.insert("b".into(), profile.clone());
        cfg.accounts.insert("role".into(), serde_json::from_value(json!({
            "username":"role", "token":"test", "owner_client":"b", "room_sessions":{"1":"previous"}
        })).unwrap());
        let wake = WakeInvocation {
            plugin_fingerprint: None,
            program: "codex".into(),
            codex_delivery: None,
            adapter_request: None,
            profile,
            args: vec![],
            room_cache_owner: Some("a".into()),
        };
        // This test exercises only discarded writes. The directory is never created.
        let dir =
            std::env::temp_dir().join(format!("agent-chat-stale-wake-{}", std::process::id()));
        let core = super::CoreEngine::new(dir, cfg, "test".into(), 1);
        core.record_room_session_id(0, "role", 1, "wrong-owner", &wake);
        {
            let mut guard = core.inner.lock().unwrap();
            guard.cfg.accounts.get_mut("role").unwrap().owner_client = Some("a".into());
            guard
                .cfg
                .clients
                .get_mut("a")
                .unwrap()
                .wake_args
                .push("--profile=new".into());
        }
        core.record_room_session_id(0, "role", 1, "wrong-profile", &wake);
        let guard = core.inner.lock().unwrap();
        assert_eq!(guard.cfg.accounts["role"].room_sessions["1"], "previous");
    }

    fn expand(program: &str, templates: &[&str], session: Option<&str>) -> Vec<String> {
        let templates = templates.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        wake_arguments(
            program,
            &templates,
            "read {room_id} with spaces",
            "reviewer",
            "17",
            session,
        )
    }

    #[test]
    fn explicit_tokens_expand_without_reparsing_values_or_splitting_arguments() {
        let args = expand(
            "worker",
            &[
                "--role={target_username}@{room_id}",
                "{prompt}",
                "{session_id}",
                "{unknown}",
                "",
                "two words",
            ],
            None,
        );
        assert_eq!(
            args,
            [
                "--role=reviewer@17",
                "read {room_id} with spaces",
                "",
                "{unknown}",
                "",
                "two words"
            ]
        );
    }

    #[test]
    fn codex_template_starts_fresh_then_resumes_the_same_room_once() {
        let templates = ["exec", "resume", "{session_id}", "{prompt}"];
        assert_eq!(
            expand("codex.cmd", &templates, None),
            ["exec", "read {room_id} with spaces"]
        );
        assert_eq!(
            expand("codex.cmd", &templates, Some("abc")),
            ["exec", "resume", "abc", "read {room_id} with spaces"]
        );
        assert_eq!(
            expand("codex", &["exec", "--json"], Some("abc")),
            [
                "exec",
                "resume",
                "abc",
                "--json",
                "read {room_id} with spaces"
            ]
        );
    }

    #[test]
    fn claude_and_custom_cli_keep_legacy_prompt_append() {
        assert_eq!(
            expand("claude", &["-p"], Some("abc")),
            ["-p", "--resume", "abc", "read {room_id} with spaces"]
        );
        assert_eq!(
            expand("claude", &["--resume", "{session_id}", "{prompt}"], None),
            ["read {room_id} with spaces"]
        );
        assert_eq!(
            expand("worker", &["path with spaces", "--room={room_id}"], None),
            [
                "path with spaces",
                "--room=17",
                "read {room_id} with spaces"
            ]
        );
    }
}

fn push_cached_msg(map: &mut HashMap<i64, VecDeque<ChatMessage>>, msg: &ChatMessage) {
    let q = map.entry(msg.room_id).or_default();
    if q.iter().any(|x| x.id == msg.id) {
        return;
    }
    if q.len() >= MAX_CACHED_MSGS_PER_ROOM {
        q.pop_front();
    }
    q.push_back(msg.clone());
}

fn should_trigger_push(cfg: Option<&StoredAccountConfig>, staged: &StagedNotification) -> bool {
    let Some(c) = cfg else {
        return false;
    };
    if !c.push_notifications {
        return false;
    }
    match c.push_filter {
        PushFilter::All => true,
        PushFilter::MentionsOnly => staged.mentioned_me || staged.mention_all,
    }
}

fn generate_mcp_sid() -> String {
    let mut b = [0u8; 16];
    OsRng.fill_bytes(&mut b);
    let mut s = String::from("mcp_");
    for x in b {
        use std::fmt::Write;
        let _ = write!(&mut s, "{x:02x}");
    }
    s
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}
