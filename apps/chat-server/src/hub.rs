use std::collections::HashMap;
use std::env;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chat_protocol::{PresenceStatus, RemoteStreamEvent};
use tokio::sync::broadcast;

use crate::db::ServerDb;

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub bind_addr: String,
    pub db_path: PathBuf,
    pub backup_dir: Option<PathBuf>,
    pub backup_interval_hours: u64,
    pub invite_code: Option<String>,
    pub disconnect_grace_ms: u64,
}

impl ServerConfig {
    pub fn from_env() -> Self {
        let db_path = env::var("CHAT_DB_PATH")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(default_server_db_path);

        Self {
            bind_addr: env::var("CHAT_BIND").unwrap_or_else(|_| "0.0.0.0:8080".to_string()),
            db_path,
            backup_dir: env::var("CHAT_BACKUP_DIR")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .map(PathBuf::from),
            backup_interval_hours: env::var("CHAT_BACKUP_INTERVAL_HOURS")
                .ok()
                .and_then(|s| s.parse::<u64>().ok())
                .filter(|&h| h > 0)
                .unwrap_or(24),
            invite_code: env::var("CHAT_INVITE_CODE")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            disconnect_grace_ms: 5_000,
        }
    }
}

fn default_server_db_path() -> PathBuf {
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            if dir.file_name().and_then(|n| n.to_str()) != Some("deps") {
                return dir.join("data").join("chat.db");
            }
        }
    }
    PathBuf::from("./data/chat.db")
}

#[derive(Debug, Clone)]
pub enum InternalHubEvent {
    Broadcast(RemoteStreamEvent),
    HistoryCleared {
        account_id: i64,
        room_id: i64,
        through_id: i64,
    },
    RevokeAccountTokens {
        account_id: i64,
    },
}

pub struct ServerHub {
    pub config: ServerConfig,
    pub db: ServerDb,
    pub tx: broadcast::Sender<InternalHubEvent>,
    active_streams: Mutex<HashMap<i64, usize>>,
}

impl ServerHub {
    pub fn new(config: ServerConfig, db: ServerDb) -> Arc<Self> {
        let (tx, _) = broadcast::channel(1024);
        Arc::new(Self {
            config,
            db,
            tx,
            active_streams: Mutex::new(HashMap::new()),
        })
    }

    pub fn emit(&self, evt: RemoteStreamEvent) {
        let _ = self.tx.send(InternalHubEvent::Broadcast(evt));
    }

    pub fn emit_room_changed(&self, room_id: i64) {
        self.emit(RemoteStreamEvent::RoomChanged {
            room_id,
            cleared_through_msg_id: None,
        });
    }

    pub fn emit_history_cleared(&self, account_id: i64, room_id: i64, through_id: i64) {
        let _ = self.tx.send(InternalHubEvent::HistoryCleared {
            account_id,
            room_id,
            through_id,
        });
    }

    pub fn event_for_account(
        &self,
        event: InternalHubEvent,
        viewer: i64,
    ) -> Option<RemoteStreamEvent> {
        match event {
            InternalHubEvent::RevokeAccountTokens { account_id } => {
                (account_id == viewer).then_some(RemoteStreamEvent::TokenRevoked)
            }
            InternalHubEvent::HistoryCleared {
                account_id,
                room_id,
                through_id,
            } => (account_id == viewer).then_some(RemoteStreamEvent::RoomChanged {
                room_id,
                cleared_through_msg_id: Some(through_id),
            }),
            InternalHubEvent::Broadcast(evt) => {
                let deliver = match &evt {
                    RemoteStreamEvent::MessageCreated { message, .. } => {
                        self.db.can_receive_message(viewer, message).ok()?
                    }
                    RemoteStreamEvent::RoomChanged {
                        room_id,
                        cleared_through_msg_id: None,
                    } => self.db.is_room_member(*room_id, viewer).ok()?,
                    RemoteStreamEvent::AccountStatusChanged { .. } => true,
                    _ => false, // Private events must not be broadcast.
                };
                deliver.then_some(evt)
            }
        }
    }

    pub fn emit_token_revoked(&self, account_id: i64) {
        let _ = self
            .tx
            .send(InternalHubEvent::RevokeAccountTokens { account_id });
    }

    pub fn register_stream(self: &Arc<Self>, account_id: i64) -> StreamDropGuard {
        if let Ok(mut map) = self.active_streams.lock() {
            *map.entry(account_id).or_insert(0) += 1;
        }
        StreamDropGuard {
            hub: Arc::clone(self),
            account_id,
        }
    }

    pub fn active_stream_count(&self, account_id: i64) -> usize {
        self.active_streams
            .lock()
            .ok()
            .and_then(|m| m.get(&account_id).copied())
            .unwrap_or(0)
    }
}

pub struct StreamDropGuard {
    hub: Arc<ServerHub>,
    account_id: i64,
}

impl Drop for StreamDropGuard {
    fn drop(&mut self) {
        let mut hit_zero = false;
        if let Ok(mut map) = self.hub.active_streams.lock() {
            if let Some(cnt) = map.get_mut(&self.account_id) {
                *cnt = cnt.saturating_sub(1);
                if *cnt == 0 {
                    map.remove(&self.account_id);
                    hit_zero = true;
                }
            }
        }

        if hit_zero {
            let hub = Arc::clone(&self.hub);
            let uid = self.account_id;
            let grace = Duration::from_millis(hub.config.disconnect_grace_ms);
            tokio::spawn(async move {
                tokio::time::sleep(grace).await;
                if hub.active_stream_count(uid) == 0 {
                    if let Ok(Some(rec)) = hub.db.find_account_by_id(uid) {
                        if rec.status != PresenceStatus::Offline {
                            if let Ok(updated) =
                                hub.db.set_own_status(uid, PresenceStatus::Offline, "")
                            {
                                hub.emit(RemoteStreamEvent::AccountStatusChanged {
                                    account_id: updated.id,
                                    username: updated.username,
                                    status: PresenceStatus::Offline,
                                    status_note: String::new(),
                                });
                            }
                        }
                    }
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{InternalHubEvent, RemoteStreamEvent, ServerConfig, ServerDb, ServerHub};

    #[test]
    fn a_clear_notifies_only_the_account_that_requested_it() {
        let db = ServerDb::open(":memory:").unwrap();
        let hub = ServerHub::new(ServerConfig::from_env(), db);
        let mut rx = hub.tx.subscribe();
        hub.emit_history_cleared(10, 42, 123);
        let event = rx.try_recv().unwrap();
        assert!(hub.event_for_account(event.clone(), 11).is_none());
        let personal = hub.event_for_account(event, 10).unwrap();
        assert!(matches!(
            personal,
            RemoteStreamEvent::RoomChanged {
                room_id: 42,
                cleared_through_msg_id: Some(123),
            }
        ));
        assert!(hub
            .event_for_account(InternalHubEvent::Broadcast(personal), 11)
            .is_none());
    }
}
