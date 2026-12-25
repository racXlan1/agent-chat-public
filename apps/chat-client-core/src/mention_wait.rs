//! Non-consuming, per-account long polls backed by the same inbox as push delivery.
use crate::session_mgr::{CoreEngine, CoreInner};
use chat_protocol::StagedNotification;
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tokio::time::Instant;

#[derive(Deserialize)]
pub(crate) struct MentionQuery {
    pub room_id: Option<i64>,
    pub after_id: Option<i64>,
    pub limit: Option<usize>,
    pub timeout_ms: Option<u64>,
}

#[derive(Serialize)]
pub(crate) struct MentionBatch {
    as_account: String,
    timed_out: bool,
    notifications: Vec<StagedNotification>,
}

pub(crate) enum WaitCaller<'a> {
    Mcp(&'a str),
    Desktop,
    Bearer(&'a str),
}

pub(crate) enum WaitError {
    Invalid(&'static str),
    Denied,
    Disconnected,
}

impl WaitError {
    pub fn message(&self) -> &str {
        match self {
            Self::Invalid(reason) => reason,
            Self::Denied => "无权等待这个账号的提及",
            Self::Disconnected => "账号或服务已断开，请重新连接",
        }
    }
}

impl WaitCaller<'_> {
    fn authorize(&self, inner: &CoreInner, account: &str) -> Result<(), WaitError> {
        let allowed = match self {
            Self::Mcp(sid) => inner
                .mcp_sessions
                .get(*sid)
                .is_some_and(|session| session.owned_accounts.contains(account)),
            Self::Desktop => inner.cfg.ui_active_account.as_deref() == Some(account),
            Self::Bearer(token) => inner
                .cfg
                .accounts
                .get(account)
                .is_some_and(|stored| !token.is_empty() && stored.token == *token),
        };
        if allowed {
            Ok(())
        } else {
            Err(WaitError::Denied)
        }
    }
}

impl CoreEngine {
    pub(crate) async fn wait_for_mentions(
        &self,
        caller: WaitCaller<'_>,
        account: &str,
        query: MentionQuery,
    ) -> Result<MentionBatch, WaitError> {
        let limit = query.limit.unwrap_or(20);
        let wait = query.timeout_ms.unwrap_or(25_000);
        if !(1..=200).contains(&limit) || wait > 60_000 {
            return Err(WaitError::Invalid(
                "limit 必须为 1–200，timeout_ms 必须为 0–60000",
            ));
        }
        if query.room_id.is_some_and(|id| id <= 0) || query.after_id.is_some_and(|id| id < 0) {
            return Err(WaitError::Invalid("room_id 必须为正数，after_id 必须非负"));
        }

        let mut shutdown = self.shutdown_tx.subscribe();
        let deadline = Instant::now() + Duration::from_millis(wait);
        let mut changes = {
            let inner = self.inner.lock().map_err(|_| WaitError::Disconnected)?;
            caller.authorize(&inner, account)?;
            let live = inner
                .live_accounts
                .get(account)
                .ok_or(WaitError::Disconnected)?;
            live.inbox.subscribe_mentions()
        };

        loop {
            {
                let inner = self.inner.lock().map_err(|_| WaitError::Disconnected)?;
                caller.authorize(&inner, account)?;
                // A replaced inbox (even with the same username on a new server) drops its sender.
                if *shutdown.borrow() || changes.has_changed().is_err() {
                    return Err(WaitError::Disconnected);
                }
                let live = inner
                    .live_accounts
                    .get(account)
                    .ok_or(WaitError::Disconnected)?;
                let notifications =
                    live.inbox
                        .pending_mentions(query.room_id, query.after_id, limit);
                let timed_out = notifications.is_empty() && Instant::now() >= deadline;
                if !notifications.is_empty() || timed_out {
                    return Ok(MentionBatch {
                        as_account: account.to_owned(),
                        timed_out,
                        notifications,
                    });
                }
            }
            // Subscribe before inspecting the inbox so an arrival between inspection and await is retained.
            tokio::select! {
                changed = changes.changed() => if changed.is_err() { return Err(WaitError::Disconnected) },
                _ = shutdown.changed() => return Err(WaitError::Disconnected),
                _ = tokio::time::sleep_until(deadline) => {}
            }
        }
    }
}
