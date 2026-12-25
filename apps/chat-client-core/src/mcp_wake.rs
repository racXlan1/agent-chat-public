use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::http::StatusCode;
use chat_protocol::{PushFilter, StagedNotification};
use rand_core::{OsRng, RngCore};
use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::watch;

use crate::session_mgr::CoreEngine;

/// Public snapshot of an account's in-conversation wake binding (exposed in `auth_whoami`).
#[derive(Debug, Clone, Serialize)]
pub struct ConversationWakeInfo {
    pub target_username: String,
    pub conversation_id: Option<String>,
    pub filter: PushFilter,
    pub room_id: Option<i64>,
    pub waiter_parked: bool,
    pub armed_at_unix: i64,
}

pub struct ClaimRequest {
    pub username: String,
    pub conversation_id: Option<String>,
    pub filter: Option<PushFilter>,
    pub room_id: Option<i64>,
    pub force: bool,
    pub enable_push: bool,
}

pub enum ClaimOutcome {
    ReadyNow {
        target_username: String,
        conversation_id: Option<String>,
        filter: PushFilter,
        room_id: Option<i64>,
        notifications: Vec<StagedNotification>,
    },
    Armed {
        target_username: String,
        conversation_id: Option<String>,
        filter: PushFilter,
        room_id: Option<i64>,
        ticket: String,
        wait_url: String,
        wait_command: String,
    },
}

struct AccountWakeSlot {
    conversation_id: Option<String>,
    filter: PushFilter,
    room_id: Option<i64>,
    active_ticket: Option<String>,
    generation: u64,
    active_waiters: usize,
    armed_at_unix: i64,
    /// Dedicated per-account wake signal channel so waking `@agy-ui` never wakes `@agy-server`.
    seq_tx: watch::Sender<u64>,
}

/// Manages per-account isolated in-conversation wake claims and one-shot blocking tickets.
/// Lock ordering rule: `slots` mutex is never held while acquiring `CoreEngine::inner`.
pub struct McpWakeRegistry {
    slots: Mutex<HashMap<String, AccountWakeSlot>>,
}

impl Default for McpWakeRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl McpWakeRegistry {
    pub fn new() -> Self {
        Self {
            slots: Mutex::new(HashMap::new()),
        }
    }

    /// Returns `true` when an in-conversation MCP claim owns `username`,
    /// suppressing external CLI `WakePusher` spawns for this specific account only.
    pub fn has_active_claim(&self, username: &str) -> bool {
        let key = normalize_user(username);
        self.slots
            .lock()
            .ok()
            .and_then(|map| {
                map.get(&key)
                    .map(|s| s.active_ticket.is_some() || s.active_waiters > 0)
            })
            .unwrap_or(false)
    }

    pub fn inspect_claim(&self, username: &str) -> Option<ConversationWakeInfo> {
        let key = normalize_user(username);
        let guard = self.slots.lock().ok()?;
        let slot = guard.get(&key)?;
        if slot.active_ticket.is_none() && slot.active_waiters == 0 {
            return None;
        }
        Some(ConversationWakeInfo {
            target_username: key,
            conversation_id: slot.conversation_id.clone(),
            filter: slot.filter,
            room_id: slot.room_id,
            waiter_parked: slot.active_waiters > 0,
            armed_at_unix: slot.armed_at_unix,
        })
    }

    /// Signals ONLY `username`'s dedicated watch channel when a matching notification arrives.
    /// Other accounts' parked waiters remain 100% asleep in the async runtime.
    pub fn notify_staged(&self, username: &str, staged: &StagedNotification) {
        let key = normalize_user(username);
        if let Ok(guard) = self.slots.lock() {
            if let Some(slot) = guard.get(&key) {
                if matches_claim(staged, slot.filter, slot.room_id) {
                    bump_seq(&slot.seq_tx);
                }
            }
        }
    }

    /// Wakes `username`'s channel on state changes (such as `push_notifications` toggled off).
    pub fn notify_state_change(&self, username: &str) {
        let key = normalize_user(username);
        if let Ok(guard) = self.slots.lock() {
            if let Some(slot) = guard.get(&key) {
                bump_seq(&slot.seq_tx);
            }
        }
    }

    pub fn release_account(&self, username: &str) {
        let key = normalize_user(username);
        if let Ok(mut guard) = self.slots.lock() {
            if let Some(slot) = guard.remove(&key) {
                bump_seq(&slot.seq_tx);
            }
        }
    }

    pub fn clear_all(&self) {
        if let Ok(mut guard) = self.slots.lock() {
            for (_, slot) in guard.drain() {
                bump_seq(&slot.seq_tx);
            }
        }
    }

    pub fn release_wake(
        &self,
        username: &str,
        conversation_id: Option<&str>,
        force: bool,
    ) -> Result<bool, String> {
        let key = normalize_user(username);
        let req_conv = normalize_opt_str(conversation_id);
        let mut guard = self
            .slots
            .lock()
            .map_err(|_| "mcp_wake lock poisoned".to_string())?;

        let Some(existing) = guard.get(&key) else {
            return Ok(false);
        };

        if !force && existing.active_waiters > 0 {
            if let Some(owner_conv) = &existing.conversation_id {
                if req_conv.as_deref() != Some(owner_conv.as_str()) {
                    return Err(format!(
                        "账号 '@{key}' 当前正由对话 '{owner_conv}' 挂起监听中；如需跨对话强制释放，请传 force=true。"
                    ));
                }
            }
        }

        if let Some(slot) = guard.remove(&key) {
            bump_seq(&slot.seq_tx);
            return Ok(true);
        }
        Ok(false)
    }

    pub fn claim_wake(
        &self,
        engine: &CoreEngine,
        req: ClaimRequest,
    ) -> Result<ClaimOutcome, String> {
        let username = normalize_user(&req.username);
        let conv_id = normalize_opt_str(req.conversation_id.as_deref());

        if req.enable_push {
            let _ = engine.set_account_push_config(&username, true, None);
        }

        // Step 1: Read account config, local_bind, and current inbox snapshot WITHOUT holding `slots` lock.
        let (push_enabled, _default_filter, local_bind, all_staged) =
            read_account_inbox_snapshot(engine, &username, req.room_id)?;

        if !push_enabled {
            return Err(format!(
                "账号 '@{username}' 当前已关闭主动推送 (push_notifications=false)。请先开启推送，或在调用 chat_claim_wake 时传 enable_push=true。"
            ));
        }

        let effective_filter = req.filter.unwrap_or(PushFilter::MentionsOnly);
        let ready: Vec<StagedNotification> = all_staged
            .into_iter()
            .filter(|n| matches_claim(n, effective_filter, req.room_id))
            .collect();

        // Serialize plugin deactivation and slot publication using Core -> slots lock order.
        let core = engine.inner.lock().map_err(|_| "Core 配置不可用")?;
        crate::plugin_service::check_wait_plugin(&core, &username)?;
        if !core.cfg.accounts.get(&username).is_some_and(|a| a.push_notifications) {
            return Err("主动推送已关闭".into());
        }
        let mut guard = self
            .slots
            .lock()
            .map_err(|_| "mcp_wake lock poisoned".to_string())?;

        if let Some(existing) = guard.get(&username) {
            let currently_busy = existing.active_waiters > 0;
            let same_non_empty_conv = match (&existing.conversation_id, &conv_id) {
                (Some(a), Some(b)) => a == b,
                _ => false,
            };
            let different_explicit_conv = match (&existing.conversation_id, &conv_id) {
                (Some(a), Some(b)) => a != b,
                _ => false,
            };

            if !req.force
                && ((currently_busy && !same_non_empty_conv)
                    || (existing.active_ticket.is_some() && different_explicit_conv))
            {
                let holder = existing
                    .conversation_id
                    .as_deref()
                    .unwrap_or("未命名对话");
                return Err(format!(
                    "账号 '@{username}' 当前已被另一对话 ({holder}) 认领监听。为保证多对话互不干扰，请为当前对话绑定专属角色账号（如 auth_register 注册新角色），或传 force=true 强制接管。"
                ));
            }
        }

        let now = now_unix();

        if !ready.is_empty() {
            // Even when returning ReadyNow, record ownership (with no parked ticket needed yet)
            // and supersede any stale waiter from the same conversation.
            let slot = guard.entry(username.clone()).or_insert_with(|| {
                let (seq_tx, _) = watch::channel(0u64);
                AccountWakeSlot {
                    conversation_id: conv_id.clone(),
                    filter: effective_filter,
                    room_id: req.room_id,
                    active_ticket: None,
                    generation: 0,
                    active_waiters: 0,
                    armed_at_unix: now,
                    seq_tx,
                }
            });
            slot.conversation_id = conv_id.clone().or_else(|| slot.conversation_id.clone());
            slot.filter = effective_filter;
            slot.room_id = req.room_id;
            slot.active_ticket = None;
            slot.generation = slot.generation.wrapping_add(1);
            slot.armed_at_unix = now;
            bump_seq(&slot.seq_tx);

            return Ok(ClaimOutcome::ReadyNow {
                target_username: username,
                conversation_id: slot.conversation_id.clone(),
                filter: effective_filter,
                room_id: req.room_id,
                notifications: ready,
            });
        }

        let ticket = generate_wake_ticket();
        let slot = guard.entry(username.clone()).or_insert_with(|| {
            let (seq_tx, _) = watch::channel(0u64);
            AccountWakeSlot {
                conversation_id: conv_id.clone(),
                filter: effective_filter,
                room_id: req.room_id,
                active_ticket: None,
                generation: 0,
                active_waiters: 0,
                armed_at_unix: now,
                seq_tx,
            }
        });
        let effective_conv = conv_id.or_else(|| slot.conversation_id.clone());
        slot.conversation_id = effective_conv.clone();
        slot.filter = effective_filter;
        slot.room_id = req.room_id;
        slot.active_ticket = Some(ticket.clone());
        slot.generation = slot.generation.wrapping_add(1);
        slot.armed_at_unix = now;
        // Supersede any old parked waiter on this same account before the new waiter attaches.
        bump_seq(&slot.seq_tx);

        let host_port = loopback_host_port(&local_bind);
        let wait_url = format!("http://{host_port}/mcp/wait/{ticket}");
        let wait_command = format!("curl.exe -sS --no-buffer {wait_url}");

        Ok(ClaimOutcome::Armed {
            target_username: username,
            conversation_id: effective_conv,
            filter: effective_filter,
            room_id: req.room_id,
            ticket,
            wait_url,
            wait_command,
        })
    }

    /// Zero-polling async wait for a specific one-shot `ticket`.
    /// Blocks on `username`'s dedicated `watch` channel until a matching notification is in the inbox,
    /// the claim is superseded/released, `push_notifications` is disabled, optional timeout elapses,
    /// or `chat-client-core` shuts down.
    pub async fn wait_for_ticket(
        self: &Arc<Self>,
        engine: &Arc<CoreEngine>,
        raw_ticket: &str,
        timeout_ms: Option<u64>,
    ) -> (StatusCode, Value) {
        let ticket = raw_ticket.trim();
        if ticket.is_empty() {
            return (
                StatusCode::BAD_REQUEST,
                json!({ "status": "invalid_ticket", "woken": false, "error": "缺少唤醒 ticket" }),
            );
        }

        // Locate target account, generation, and subscribe to its dedicated `watch` channel.
        let (username, expected_gen, filter, room_id, conv_id, mut seq_rx) = {
            let mut guard = match self.slots.lock() {
                Ok(g) => g,
                Err(_) => {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        json!({ "status": "error", "woken": false, "error": "lock poisoned" }),
                    );
                }
            };

            let found = guard
                .iter_mut()
                .find(|(_, slot)| slot.active_ticket.as_deref() == Some(ticket));

            let Some((uname, slot)) = found else {
                return (
                    StatusCode::NOT_FOUND,
                    json!({
                        "status": "invalid_or_expired_ticket",
                        "woken": false,
                        "error": "唤醒 ticket 无效、已被消费或已被新挂起任务接替"
                    }),
                );
            };

            slot.active_waiters += 1;
            let mut rx = slot.seq_tx.subscribe();
            let _ = rx.borrow_and_update();
            (
                uname.clone(),
                slot.generation,
                slot.filter,
                slot.room_id,
                slot.conversation_id.clone(),
                rx,
            )
        };

        let _waiter_guard = ActiveWaiterGuard {
            registry: Arc::clone(self),
            username: username.clone(),
        };

        let mut shutdown_rx = engine.shutdown_tx.subscribe();
        let deadline = timeout_ms
            .filter(|&ms| ms > 0)
            .map(|ms| tokio::time::Instant::now() + Duration::from_millis(ms));

        loop {
            // 1. Check whether our ticket is still the active generation on `username`.
            {
                let Ok(guard) = self.slots.lock() else {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        json!({ "status": "error", "woken": false }),
                    );
                };
                match guard.get(&username) {
                    None => {
                        return (
                            StatusCode::OK,
                            json!({
                                "status": "released",
                                "woken": false,
                                "target_username": username,
                                "conversation_id": conv_id,
                            }),
                        );
                    }
                    Some(slot)
                        if slot.generation != expected_gen
                            || slot.active_ticket.as_deref() != Some(ticket) =>
                    {
                        return (
                            StatusCode::OK,
                            json!({
                                "status": "superseded",
                                "woken": false,
                                "target_username": username,
                                "conversation_id": conv_id,
                            }),
                        );
                    }
                    Some(_) => {}
                }
            }

            // 2. Check `push_notifications` and current inbox WITHOUT holding `slots` lock.
            match read_account_inbox_snapshot(engine, &username, room_id) {
                Ok((push_enabled, _, _, staged_list)) => {
                    if !push_enabled {
                        self.consume_ticket_if_matches(&username, expected_gen, ticket);
                        return (
                            StatusCode::OK,
                            json!({
                                "status": "push_disabled",
                                "woken": false,
                                "target_username": username,
                                "conversation_id": conv_id,
                            }),
                        );
                    }

                    let matched: Vec<StagedNotification> = staged_list
                        .into_iter()
                        .filter(|n| matches_claim(n, filter, room_id))
                        .collect();

                    if !matched.is_empty() {
                        if self.consume_ticket_if_matches(&username, expected_gen, ticket) {
                            return (
                                StatusCode::OK,
                                json!({
                                    "status": "woken",
                                    "woken": true,
                                    "target_username": username,
                                    "conversation_id": conv_id,
                                    "matched_count": matched.len(),
                                    "notifications": matched,
                                    "next_action": engine.wait_prompt(&username, "wake"),
                                }),
                            );
                        } else {
                            return (
                                StatusCode::OK,
                                json!({
                                    "status": "superseded",
                                    "woken": false,
                                    "target_username": username,
                                    "conversation_id": conv_id,
                                }),
                            );
                        }
                    }
                }
                Err(e) => {
                    self.release_account(&username);
                    return (
                        StatusCode::GONE,
                        json!({
                            "status": "account_removed",
                            "woken": false,
                            "target_username": username,
                            "error": e,
                        }),
                    );
                }
            }

            // 3. Sleep at 0% CPU until `username`'s watch channel changes, Core shuts down, or optional timeout fires.
            if let Some(until) = deadline {
                tokio::select! {
                    changed = seq_rx.changed() => {
                        if changed.is_err() {
                            return (
                                StatusCode::OK,
                                json!({ "status": "released", "woken": false, "target_username": username }),
                            );
                        }
                    }
                    _ = shutdown_rx.changed() => {
                        return (
                            StatusCode::OK,
                            json!({ "status": "core_shutdown", "woken": false, "target_username": username }),
                        );
                    }
                    _ = tokio::time::sleep_until(until) => {
                        return (
                            StatusCode::OK,
                            json!({
                                "status": "timeout",
                                "woken": false,
                                "target_username": username,
                                "conversation_id": conv_id,
                            }),
                        );
                    }
                }
            } else {
                tokio::select! {
                    changed = seq_rx.changed() => {
                        if changed.is_err() {
                            return (
                                StatusCode::OK,
                                json!({ "status": "released", "woken": false, "target_username": username }),
                            );
                        }
                    }
                    _ = shutdown_rx.changed() => {
                        return (
                            StatusCode::OK,
                            json!({ "status": "core_shutdown", "woken": false, "target_username": username }),
                        );
                    }
                }
            }
        }
    }

    fn consume_ticket_if_matches(&self, username: &str, expected_gen: u64, ticket: &str) -> bool {
        if let Ok(mut guard) = self.slots.lock() {
            if let Some(slot) = guard.get_mut(username) {
                if slot.generation == expected_gen
                    && slot.active_ticket.as_deref() == Some(ticket)
                {
                    slot.active_ticket = None;
                    return true;
                }
            }
        }
        false
    }
}

struct ActiveWaiterGuard {
    registry: Arc<McpWakeRegistry>,
    username: String,
}

impl Drop for ActiveWaiterGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.registry.slots.lock() {
            if let Some(slot) = guard.get_mut(&self.username) {
                slot.active_waiters = slot.active_waiters.saturating_sub(1);
            }
        }
    }
}

fn read_account_inbox_snapshot(
    engine: &CoreEngine,
    username: &str,
    room_filter: Option<i64>,
) -> Result<(bool, PushFilter, String, Vec<StagedNotification>), String> {
    let mut guard = engine
        .inner
        .lock()
        .map_err(|_| "core mutex poisoned".to_string())?;
    crate::plugin_service::check_wait_plugin(&guard, username)?;
    let acc_cfg = guard
        .cfg
        .accounts
        .get(username)
        .ok_or_else(|| format!("账号 '@{username}' 未在本机 Core 登录"))?;
    let push_enabled = acc_cfg.push_notifications;
    let push_filter = acc_cfg.push_filter;
    let local_bind = guard.cfg.local_bind.clone();

    let items = guard
        .live_accounts
        .get_mut(username)
        .map(|live| live.inbox.read_notifications(room_filter, 200, false))
        .unwrap_or_default();

    Ok((push_enabled, push_filter, local_bind, items))
}

pub fn matches_claim(
    staged: &StagedNotification,
    filter: PushFilter,
    room_id: Option<i64>,
) -> bool {
    if let Some(rid) = room_id {
        if staged.room_id != rid {
            return false;
        }
    }
    match filter {
        PushFilter::All => true,
        PushFilter::MentionsOnly => staged.mentioned_me || staged.mention_all,
    }
}

fn bump_seq(tx: &watch::Sender<u64>) {
    tx.send_modify(|n| *n = n.wrapping_add(1));
}

fn normalize_user(u: &str) -> String {
    u.trim().trim_start_matches('@').to_ascii_lowercase()
}

fn normalize_opt_str(s: Option<&str>) -> Option<String> {
    s.map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToString::to_string)
}

fn loopback_host_port(bind: &str) -> String {
    let trimmed = bind.trim();
    if let Some(port) = trimmed.strip_prefix("0.0.0.0:") {
        format!("127.0.0.1:{port}")
    } else if let Some(port) = trimmed.strip_prefix("[::]:") {
        format!("127.0.0.1:{port}")
    } else {
        trimmed.to_string()
    }
}

fn generate_wake_ticket() -> String {
    let mut b = [0u8; 16];
    OsRng.fill_bytes(&mut b);
    let mut s = String::from("wk_");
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
