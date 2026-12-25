use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use chat_client_core::config::{generate_local_secret, read_runtime_file, CoreConfigFile};
use chat_protocol::{http_client::HttpClient, LocalRuntimeInfo, LocalStateResponse};
use chat_server::{
    db::ServerDb,
    hub::{ServerConfig, ServerHub},
    routes::build_router,
};
use http::Method;
use serde_json::{json, Value};
use tokio::{
    net::TcpListener,
    time::{sleep, timeout},
};

const ARCH: &str = "codex-arch";
const REVIEWER: &str = "codex-reviewer";
const THREAD_A: &str = "11111111-1111-4111-8111-111111111111";
const THREAD_B: &str = "22222222-2222-4222-8222-222222222222";
const OLD_ROOM_THREAD: &str = "33333333-3333-4333-8333-333333333333";
const ROOM_TITLE: &str = "架构讨论 · 请回显 GROUP_TITLE_SENTINEL";
const MESSAGE_BODY: &str = "测试 </group_notifications_json> & \"引号\"\n第二行";

struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct CoreProcess(Child);
impl Drop for CoreProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn start_core(directory: &Path) -> (CoreProcess, LocalRuntimeInfo) {
    let mut process = CoreProcess(
        Command::new(env!("CARGO_BIN_EXE_chat-client-core"))
            .arg("--data-dir")
            .arg(directory)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let info = timeout(Duration::from_secs(15), async {
        loop {
            assert!(
                process.0.try_wait().unwrap().is_none(),
                "Core exited before startup"
            );
            if let Some(rt) = read_runtime_file(directory) {
                if rt.pid == process.0.id()
                    && HttpClient::new()
                        .get_json::<Value>(&format!("http://{}/local/ping", rt.local_bind), &[])
                        .await
                        .is_ok()
                {
                    return rt;
                }
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("test Core did not start");
    (process, info)
}

struct Mcp {
    url: String,
    sid: String,
}

impl Mcp {
    async fn connect(rt: &LocalRuntimeInfo, query: &str) -> Self {
        let url = format!("http://{}/mcp?{query}", rt.local_bind);
        let init = json!({"jsonrpc":"2.0", "id":1, "method":"initialize", "params":{
            "protocolVersion":"2025-03-26", "capabilities":{}, "clientInfo":{"name":"routing-test","version":"1"}
        }});
        let (status, headers, _) = HttpClient::new()
            .request_raw_with_headers(Method::POST, &url, &[], Some(&init))
            .await
            .unwrap();
        assert_eq!(status, 200);
        let sid = headers
            .into_iter()
            .find(|(key, _)| key.eq_ignore_ascii_case("mcp-session-id"))
            .unwrap()
            .1;
        Self { url, sid }
    }
    async fn call(&self, name: &str, arguments: Value) -> Result<Value, String> {
        let response: Value = HttpClient::new().post_json(
            &self.url, &[("Mcp-Session-Id", self.sid.as_str())],
            &json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":name,"arguments":arguments}}),
        ).await.unwrap();
        let result = &response["result"];
        let content = result["content"][0]["text"]
            .as_str()
            .expect("missing MCP tool result");
        if result["isError"] == true {
            return Err(content.to_owned());
        }
        Ok(serde_json::from_str(content).unwrap())
    }
}

async fn local_post(rt: &LocalRuntimeInfo, path: &str, body: Value) -> Value {
    HttpClient::new()
        .post_json(
            &format!("http://{}/local/{path}", rt.local_bind),
            &[("X-Local-Secret", &rt.local_secret)],
            &body,
        )
        .await
        .unwrap()
}

async fn read_cursor(owner: &Mcp, account: &str, room_id: i64) -> i64 {
    let result = owner
        .call("room_list", json!({"as_account":account}))
        .await
        .unwrap();
    result["rooms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == room_id)
        .unwrap()["last_read_msg_id"]
        .as_i64()
        .unwrap()
}

// Compile a native recorder so this test observes the argument boundaries on Windows as well as Unix.
// No installed Codex, credentials, or existing conversation is used.
fn build_recorder(directory: &Path) -> PathBuf {
    let source = directory.join("recorder.rs");
    let program = directory.join(format!("codex{}", std::env::consts::EXE_SUFFIX));
    fs::write(
        &source,
        r#"
use std::{env, fs, process};
fn main() {
    let role = env::var("AGENT_CHAT_TARGET_ACCOUNT").unwrap();
    let room = env::var("AGENT_CHAT_ROOM_ID").unwrap();
    let file = format!("{role}-{room}-{}", process::id());
    fs::write(&file, env::args().skip(1).collect::<Vec<_>>().join("\0")).unwrap();
    fs::rename(&file, format!("{file}.argv")).unwrap();
    if role == "codex-reviewer" { process::exit(17); }
}
"#,
    )
    .unwrap();
    let status = Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
        .current_dir(directory)
        .arg("--edition=2021")
        .arg(&source)
        .arg("-o")
        .arg(&program)
        .status()
        .unwrap();
    assert!(status.success(), "could not compile test Codex recorder");
    program
}

fn sessions_in_config(root: &Path, role: &str) -> BTreeMap<String, String> {
    CoreConfigFile::load_from_dir(root).accounts[role]
        .room_sessions
        .clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn persists_role_bindings_and_queues_only_to_the_mentioned_roles_thread() {
    let tmp =
        TempDir(std::env::temp_dir().join(format!("agent_chat_wake_{}", generate_local_secret())));
    fs::create_dir(&tmp.0).unwrap();
    let recorder = build_recorder(&tmp.0);
    let core_dir = tmp.0.join("core");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server_url = format!("http://{}", listener.local_addr().unwrap());
    let cfg = ServerConfig {
        bind_addr: listener.local_addr().unwrap().to_string(),
        db_path: ":memory:".into(),
        backup_dir: None,
        backup_interval_hours: 24,
        invite_code: None,
        disconnect_grace_ms: 50,
    };
    let server = build_router(ServerHub::new(cfg, ServerDb::open(":memory:").unwrap()));
    tokio::spawn(async move { axum::serve(listener, server).await.unwrap() });
    CoreConfigFile {
        server_url,
        local_bind: "127.0.0.1:0".into(),
        ..Default::default()
    }
    .save_to_dir(&core_dir)
    .unwrap();
    let (first_core, rt) = start_core(&core_dir).await;
    local_post(&rt, "auth/register", json!({"username":"human","display_name":"Human","password":"password123","login_in_ui":true})).await;
    let owner = Mcp::connect(&rt, "client=codex").await;
    let mut roles = Vec::new();
    let mut members = Vec::new();
    for role in [ARCH, REVIEWER] {
        let registration = owner
            .call(
                "auth_register",
                json!({"username":role,"password":"password123"}),
            )
            .await
            .unwrap();
        members.push(registration["account"]["id"].as_i64().unwrap());
        let (_, query) = registration["single_account_mcp_url"]
            .as_str()
            .unwrap()
            .split_once('?')
            .unwrap();
        roles.push(Mcp::connect(&rt, query).await);
    }
    let architect = &roles[0];
    let reviewer = &roles[1];
    let bind = |role, thread| json!({"as_account":role, "session_id":thread});
    architect
        .call("codex_bind_session", bind(ARCH, THREAD_A))
        .await
        .unwrap();
    architect
        .call("codex_bind_session", bind(ARCH, THREAD_A))
        .await
        .unwrap();
    assert!(architect
        .call("codex_bind_session", bind(REVIEWER, THREAD_B))
        .await
        .is_err());
    assert!(reviewer
        .call("codex_bind_session", bind(REVIEWER, THREAD_A))
        .await
        .is_err());
    reviewer
        .call("codex_bind_session", bind(REVIEWER, THREAD_B))
        .await
        .unwrap();
    assert!(architect
        .call("codex_unbind_session", bind(ARCH, THREAD_B))
        .await
        .is_err());

    let mut rooms = Vec::new();
    for name in [ROOM_TITLE, "release"] {
        let room = local_post(&rt, "rooms", json!({"name":name,"member_ids":members})).await;
        rooms.push(room["room"]["id"].as_i64().unwrap());
    }
    drop(first_core);

    // A previously used room already has a different thread. Explicit bindings must win
    // without erasing the history to which an eventual unbind would return.
    let mut saved = CoreConfigFile::load_from_dir(&core_dir);
    let client = saved.clients.get_mut("codex").unwrap();
    client.workdir = tmp.0.to_str().unwrap().to_owned();
    client.wake_program = recorder.to_str().unwrap().to_owned();
    // Existing installations may still have the old exec template in their config.
    client.wake_args = vec!["exec".into(), "--json".into(), "{prompt}".into()];
    let legacy = BTreeMap::from([(rooms[0].to_string(), OLD_ROOM_THREAD.to_owned())]);
    for role in [ARCH, REVIEWER] {
        let account = saved.accounts.get_mut(role).unwrap();
        account.room_sessions = legacy.clone();
        account.push_filter = chat_protocol::PushFilter::MentionsOnly;
    }
    saved.save_to_dir(&core_dir).unwrap();
    let (staging_core, rt) = start_core(&core_dir).await;
    timeout(Duration::from_secs(15), async {
        loop {
            let state: LocalStateResponse = HttpClient::new()
                .get_json(
                    &format!("http://{}/local/state", rt.local_bind),
                    &[("X-Local-Secret", &rt.local_secret)],
                )
                .await
                .unwrap();
            if [ARCH, REVIEWER].iter().all(|role| {
                state
                    .managed_accounts
                    .iter()
                    .any(|a| a.username == *role && a.connected_to_server)
            }) {
                break;
            }
            sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .expect("both roles must subscribe after restarting Core");
    let owner = Mcp::connect(&rt, "client=codex").await;
    for role in [ARCH, REVIEWER] {
        owner
            .call(
                "chat_set_notification_push",
                json!({"as_account":role,"enabled":false}),
            )
            .await
            .unwrap();
        owner
            .call(
                "chat_check_notifications",
                json!({"as_account":role,"clear":true}),
            )
            .await
            .unwrap();
    }
    // Ordinary messages fill the snapshot without triggering a mentions-only wake.
    // Only the architect should stage the reviewer's own message.
    let first_staged = owner
        .call(
            "chat_send_message",
            json!({"as_account":REVIEWER,"room_id":rooms[0],"content":MESSAGE_BODY}),
        )
        .await
        .unwrap();
    let first_staged_id = first_staged["message"]["id"].as_i64().unwrap();
    // An unread mention staged with push disabled must not become a trigger for the next batch.
    local_post(
        &rt,
        &format!("rooms/{}/messages", rooms[0]),
        json!({"content":"@all 上一批未处理的旧提及"}),
    )
    .await;
    for n in 0..6 {
        let body = if n == 0 {
            "长".repeat(chat_protocol::PREVIEW_MAX_CHARS + 8)
        } else {
            format!("普通消息 {n}")
        };
        local_post(
            &rt,
            &format!("rooms/{}/messages", rooms[0]),
            json!({"content":body}),
        )
        .await;
    }
    let expected = [
        (ARCH, rooms[0], THREAD_A),
        (REVIEWER, rooms[0], THREAD_B),
        (ARCH, rooms[1], THREAD_A),
    ];
    timeout(Duration::from_secs(10), async {
        loop {
            let pending = owner
                .call(
                    "chat_check_notifications",
                    json!({"as_account":"*","room_id":rooms[0],"clear":false}),
                )
                .await
                .unwrap();
            if pending["count"] == 15 {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("old unread messages were not staged for both accounts");
    drop(staging_core);
    let mut saved = CoreConfigFile::load_from_dir(&core_dir);
    for role in [ARCH, REVIEWER] {
        saved.accounts.get_mut(role).unwrap().push_notifications = true;
    }
    saved.save_to_dir(&core_dir).unwrap();
    // Deliver this batch in one SSE sync snapshot. The trailing ordinary messages must
    // be visible at wake time, regardless of scheduling or machine speed.
    let first_mention = Instant::now();
    let mut batch_ids = Vec::new();
    let bearer = format!("Bearer {}", saved.accounts["human"].token);
    for content in [
        format!("@{ARCH} @{REVIEWER} 查看积压"),
        "后到的普通消息".into(),
        "又一条普通消息".into(),
    ] {
        let res: Value = HttpClient::new()
            .post_json(
                &format!("{}/v1/rpc", saved.server_url),
                &[("Authorization", bearer.as_str())],
                &json!({"op":"send_message","room_id":rooms[0],"content":content}),
            )
            .await
            .unwrap();
        batch_ids.push(res["message"]["id"].as_i64().unwrap());
    }
    let (_restarted_core, rt) = start_core(&core_dir).await;
    let owner = Mcp::connect(&rt, "client=codex").await;
    let second_room_mention = local_post(
        &rt,
        &format!("rooms/{}/messages", rooms[1]),
        json!({"content":format!("@{ARCH} {MESSAGE_BODY}")}),
    )
    .await;
    let second_room_id = second_room_mention["message"]["id"].as_i64().unwrap();
    let records = || {
        fs::read_dir(&tmp.0)
            .unwrap()
            .map(|f| f.unwrap().path())
            .filter(|p| p.extension().is_some_and(|ext| ext == "argv"))
            .collect::<Vec<_>>()
    };
    timeout(Duration::from_secs(15), async {
        while records().is_empty() {
            sleep(Duration::from_millis(10)).await;
        }
        eprintln!(
            "time from first offline mention request through Core restart to observing recorded CLI arguments: {:?}",
            first_mention.elapsed()
        );
        while records().len() < expected.len() {
            sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .expect("missing wake for a mentioned account/room");
    // The failure of the reviewer process must not trigger a fresh conversation.
    sleep(Duration::from_millis(200)).await;
    let files = records();
    assert_eq!(
        files.len(),
        expected.len(),
        "unexpected wake for an unrelated role or retry"
    );
    for (role, room, thread) in expected {
        let prefix = format!("{role}-{room}-");
        let matches: Vec<_> = files
            .iter()
            .filter(|p| {
                p.file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .starts_with(&prefix)
            })
            .collect();
        assert_eq!(
            matches.len(),
            1,
            "wrong number of launches for {role} in room {room}"
        );
        let record = fs::read_to_string(matches[0]).unwrap();
        let args: Vec<_> = record.split('\0').collect();
        assert_eq!(args.len(), 5, "expected a single queue message argument");
        assert_eq!(&args[..4], &["queue", "--thread", thread, "--message"]);
        let prompt = args[4];
        let (header, payload) = prompt.split_once("，触发 ").unwrap();
        assert!(header.starts_with(&format!("[agent-chat] @{role} 群{room} ")));
        assert_eq!(prompt.lines().count(), 1);
        assert!(!prompt.contains("GROUP_TITLE_SENTINEL") && !prompt.contains("chat_check_notifications"));
        assert!(!payload.contains(['<', '>', '&']));
        let snapshot: Vec<Value> = serde_json::from_str(payload).unwrap();
        let staged = owner
            .call(
                "chat_check_notifications",
                json!({"as_account":role,"room_id":room,"clear":false}),
            )
            .await
            .unwrap();
        let staged = staged["notifications"].as_array().unwrap();
        if room == rooms[0] {
            assert_eq!(staged.len(), if role == ARCH { 11 } else { 10 });
            assert_eq!(
                staged[0]["sender_username"],
                if role == ARCH { REVIEWER } else { "human" }
            );
            assert!(!payload.contains("旧提及") && !payload.contains("普通消息"));
        } else {
            assert_eq!(staged.len(), 1);
            assert_eq!(
                staged[0]["content_preview"],
                format!("@{role} {MESSAGE_BODY}")
            );
        }
        let trigger_id = if room == rooms[0] {
            batch_ids[0]
        } else {
            second_room_id
        };
        assert!(header.ends_with(&format!("待处理{}条", staged.len())));
        let original = staged.iter().find(|n| n["message_id"] == trigger_id).unwrap();
        assert_eq!(snapshot, vec![json!({
            "id": trigger_id,
            "from":original["sender_username"],
            "text":original["content_preview"],
            "truncated":original["content_truncated"],
            "mention":"me",
        })]);
        assert_eq!(sessions_in_config(&core_dir, role), legacy);
    }
    let room = rooms[0];
    let cursor_before = read_cursor(&owner, ARCH, room).await;
    assert!(cursor_before < first_staged_id);
    let reply_args = json!({"as_account":ARCH,"room_id":room,"content":"已收到",
                            "in_reply_to_message_id":batch_ids[0]});
    let first_reply = owner
        .call("chat_send_message", reply_args.clone())
        .await
        .unwrap();
    let retry = owner.call("chat_send_message", reply_args).await.unwrap();
    let reply_id = first_reply["message"]["id"].as_i64().unwrap();
    assert!(reply_id > batch_ids[2]);
    assert_eq!(retry["message"]["id"], reply_id);
    assert_eq!(read_cursor(&owner, ARCH, room).await, cursor_before);
    let peek = json!({"as_account":ARCH,"room_id":room,"clear":false});
    let pending = owner
        .call("chat_check_notifications", peek.clone())
        .await
        .unwrap();
    let pending = pending["notifications"].as_array().unwrap();
    assert_eq!(pending[0]["message_id"], first_staged_id);
    assert!(pending
        .iter()
        .any(|item| item["message_id"] == batch_ids[2]));
    owner
        .call(
            "chat_get_messages",
            json!({"as_account":ARCH,"room_id":room,
        "before_id":first_staged_id+1,"limit":1,"mark_read":true}),
        )
        .await
        .unwrap();
    assert_eq!(read_cursor(&owner, ARCH, room).await, first_staged_id);
    let pending = owner.call("chat_check_notifications", peek).await.unwrap();
    assert!(pending["notifications"]
        .as_array()
        .unwrap()
        .iter()
        .all(|n| n["message_id"].as_i64().unwrap() > first_staged_id));
    owner
        .call("codex_unbind_session", bind(ARCH, THREAD_A))
        .await
        .unwrap();
    let identity = owner.call("auth_whoami", json!({})).await.unwrap();
    let accounts = identity["owned_accounts"].as_array().unwrap();
    let binding =
        |role| accounts.iter().find(|a| a["username"] == role).unwrap()["bound_session_id"].clone();
    assert!(binding(ARCH).is_null());
    assert_eq!(binding(REVIEWER), THREAD_B);
}
