use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::process::Command;

use crate::config::ClientProcessConfig;
use crate::session_mgr::CoreEngine;

/// Debounced, single-flight local CLI process wake runner.
/// Roles run independently. Each role drains its pending rooms one at a time.
pub struct WakePusher {
    gates: Mutex<HashMap<(u64, String), AccountWakeGate>>,
    debounce_ms: u64,
}

#[derive(Default)]
struct AccountWakeGate {
    rooms: VecDeque<RoomWake>,
}

struct RoomWake {
    room_id: i64,
    name: String,
    // The inbox keeps at most one invitation (no message ID) per room.
    trigger_ids: BTreeSet<Option<i64>>,
}

impl AccountWakeGate {
    fn enqueue(&mut self, room_id: i64, name: String, message_id: Option<i64>) {
        if let Some(pending) = self.rooms.iter_mut().find(|room| room.room_id == room_id) {
            pending.name = name;
            pending.trigger_ids.insert(message_id);
        } else {
            self.rooms.push_back(RoomWake {
                room_id,
                name,
                trigger_ids: BTreeSet::from([message_id]),
            });
        }
    }
}

impl WakePusher {
    pub fn new(debounce_ms: u64) -> Arc<Self> {
        Arc::new(Self {
            gates: Mutex::new(HashMap::new()),
            debounce_ms,
        })
    }

    pub fn schedule_wake(
        self: &Arc<Self>,
        engine: Arc<CoreEngine>,
        generation: u64,
        target_username: String,
        room_id: i64,
        room_name: String,
        message_id: Option<i64>,
    ) {
        let should_spawn_timer = {
            let mut map = self.gates.lock().expect("wake gates poisoned");
            let key = (generation, target_username.clone());
            let first = !map.contains_key(&key);
            map.entry(key)
                .or_default()
                .enqueue(room_id, room_name, message_id);
            first
        };

        if !should_spawn_timer {
            return;
        }

        let pusher = Arc::clone(self);
        let debounce = Duration::from_millis(self.debounce_ms);

        tokio::spawn(async move {
            tokio::time::sleep(debounce).await;
            pusher
                .run_single_flight_loop(engine, generation, target_username)
                .await;
        });
    }

    async fn run_single_flight_loop(
        self: &Arc<Self>,
        engine: Arc<CoreEngine>,
        generation: u64,
        target_username: String,
    ) {
        let key = (generation, target_username.clone());
        loop {
            let room = {
                let mut map = self.gates.lock().expect("wake gates poisoned");
                let Some(gate) = map.get_mut(&key) else {
                    return;
                };
                let Some(room) = gate.rooms.pop_front() else {
                    map.remove(&key);
                    return;
                };
                room
            };

            // Re-verify that push_notifications is STILL enabled and a wake program is configured
            let room_id = room.room_id;
            let Some(mut wake_spec) = engine.prepare_wake_invocation(
                generation,
                &target_username,
                room_id,
                &room.name,
                &room.trigger_ids,
            ) else {
                continue;
            };

            if let Some((session, prompt)) = &wake_spec.codex_delivery {
                use crate::codex_runtime::Delivery;
                match crate::codex_runtime::deliver(
                    &wake_spec.program,
                    &wake_spec.profile.workdir,
                    session,
                    prompt,
                )
                .await
                {
                    Delivery::Accepted => continue,
                    Delivery::Unknown(reason) => {
                        eprintln!("[chat-client-core] Codex delivery uncertain for @{target_username}, room {room_id}: {reason}");
                        continue;
                    }
                    Delivery::QueueFallback => {
                        let latest = engine.prepare_wake_invocation(
                            generation,
                            &target_username,
                            room_id,
                            &room.name,
                            &room.trigger_ids,
                        );
                        let Some(current) = latest.filter(|w| {
                            w.codex_delivery
                                .as_ref()
                                .is_some_and(|(id, _)| id == session)
                                && w.program == wake_spec.program
                                && w.matches_room_cache_profile(&wake_spec.profile)
                                && w.plugin_fingerprint == wake_spec.plugin_fingerprint
                        }) else {
                            continue;
                        };
                        wake_spec = current;
                    }
                }
            }
            let mut cmd = Command::new(&wake_spec.program);
            cmd.args(&wake_spec.args).kill_on_drop(true);
            if !wake_spec.profile.workdir.is_empty() {
                cmd.current_dir(&wake_spec.profile.workdir);
            }
            cmd.env("AGENT_CHAT_TARGET_ACCOUNT", &target_username);
            cmd.env("AGENT_CHAT_ROOM_ID", room_id.to_string());
            #[cfg(windows)]
            {
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                cmd.creation_flags(CREATE_NO_WINDOW);
            }

            let output = async {
                if let Some(request) = &wake_spec.adapter_request {
                    use std::process::Stdio;
                    use tokio::io::AsyncWriteExt;
                    let mut child = cmd
                        .stdin(Stdio::piped())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::null())
                        .spawn()?;
                    let mut pipe = child.stdin.take().expect("piped stdin");
                    pipe.write_all(format!("{request}\n").as_bytes()).await?;
                    drop(pipe);
                    child.wait_with_output().await
                } else {
                    cmd.output().await
                }
            };
            match tokio::time::timeout(Duration::from_secs(300), output).await {
                Ok(Ok(out)) if out.status.success() => {
                    if wake_spec.room_cache_owner.is_some() {
                        let stdout = String::from_utf8_lossy(&out.stdout);
                        let session = if wake_spec.adapter_request.is_some() {
                            serde_json::from_str::<serde_json::Value>(&stdout).ok()
                                .filter(|v| v["id"] == 1 && v["jsonrpc"] == "2.0" && v.get("error").is_none())
                                .and_then(|v| v["result"]["session_id"].as_str().map(str::to_owned))
                        } else { extract_session_id_from_stdout(&stdout) };
                        if let Some(sid) = session {
                            engine.record_room_session_id(
                                generation, &target_username, room_id, &sid, &wake_spec,
                            );
                        }
                    }
                }
                Ok(Ok(out)) => eprintln!(
                    "[chat-client-core] Wake for @{target_username}, room {room_id} failed: {}",
                    out.status
                ),
                Ok(Err(e)) => eprintln!(
                    "[chat-client-core] Could not run wake for @{target_username}, room {room_id}: {e}"
                ),
                Err(_) => eprintln!("[chat-client-core] Wake timed out for @{target_username}, room {room_id}"),
            }
        }
    }
}

pub struct WakeInvocation {
    pub plugin_fingerprint: Option<String>,
    pub program: String,
    pub codex_delivery: Option<(String, String)>,
    pub adapter_request: Option<serde_json::Value>,
    pub profile: ClientProcessConfig,
    pub args: Vec<String>,
    pub room_cache_owner: Option<String>,
}

impl WakeInvocation {
    pub fn matches_room_cache_profile(&self, current: &ClientProcessConfig) -> bool {
        self.profile.plugin_id == current.plugin_id
            && self.profile.wake_program == current.wake_program
            && self.profile.workdir == current.workdir
            && self.profile.wake_args == current.wake_args
    }
}

fn extract_session_id_from_stdout(stdout: &str) -> Option<String> {
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('{') && trimmed.ends_with('}') {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) {
                for key in ["session_id", "thread_id", "conversation_id", "sessionId"] {
                    if let Some(s) = v.get(key).and_then(|x| x.as_str()) {
                        if !s.trim().is_empty() {
                            return Some(s.trim().to_string());
                        }
                    }
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::AccountWakeGate;

    #[test]
    fn debounce_coalesces_each_room_without_losing_other_mentions() {
        let mut gate = AccountWakeGate::default();
        gate.enqueue(10, "first".into(), Some(7));
        gate.enqueue(11, "second".into(), None);
        gate.enqueue(10, "renamed".into(), Some(9));
        gate.enqueue(10, "renamed".into(), Some(7));
        let first = gate.rooms.pop_front().unwrap();
        assert_eq!((first.room_id, first.name.as_str()), (10, "renamed"));
        assert_eq!(first.trigger_ids, [Some(7), Some(9)].into());

        gate.enqueue(10, "again while running".into(), Some(12));
        let second = gate.rooms.pop_front().unwrap();
        assert_eq!(second.room_id, 11);
        assert_eq!(second.trigger_ids, [None].into());
        let next_batch = gate.rooms.pop_front().unwrap();
        assert_eq!(next_batch.room_id, 10);
        assert_eq!(next_batch.trigger_ids, [Some(12)].into());
        assert!(gate.rooms.is_empty());
    }
}
