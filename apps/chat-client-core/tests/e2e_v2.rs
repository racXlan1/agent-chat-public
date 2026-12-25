use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chat_client_core::{
    build_core_router,
    config::{generate_local_secret, CoreConfigFile},
    session_mgr::CoreEngine,
};
use chat_protocol::{http_client::HttpClient, LocalStateResponse, PresenceStatus};
use chat_server::{
    db::ServerDb,
    hub::{ServerConfig, ServerHub},
    routes::build_router as build_server_router,
};
use http::Method;
use serde_json::{json, Value};
use tokio::net::TcpListener;

fn make_temp_dir(prefix: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("agent_chat_{prefix}_{nanos}"));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

struct McpTestClient {
    http: HttpClient,
    url: String,
    session_id: Option<String>,
    next_id: i64,
}

impl McpTestClient {
    fn new(url: String) -> Self {
        Self {
            http: HttpClient::new(),
            url,
            session_id: None,
            next_id: 1,
        }
    }

    async fn rpc(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });

        let mut hdrs = Vec::new();
        let sid_owned = self.session_id.clone();
        if let Some(sid) = &sid_owned {
            hdrs.push(("Mcp-Session-Id", sid.as_str()));
        }

        let (status, resp_headers, raw) = self
            .http
            .request_raw_with_headers(Method::POST, &self.url, &hdrs, Some(&payload))
            .await
            .expect("MCP HTTP call failed");
        assert_eq!(status, 200, "unexpected MCP HTTP status: {raw}");

        for (k, v) in resp_headers {
            if k == "mcp-session-id" {
                self.session_id = Some(v);
            }
        }

        serde_json::from_str(&raw).expect("parse MCP JSON-RPC response")
    }

    async fn call_tool(&mut self, name: &str, arguments: Value) -> Value {
        let resp = self
            .rpc(
                "tools/call",
                json!({
                    "name": name,
                    "arguments": arguments,
                }),
            )
            .await;
        let result = resp.get("result").expect("missing result in tools/call");
        let is_err = result
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let text = result["content"][0]["text"]
            .as_str()
            .expect("missing tool text content");
        assert!(!is_err, "MCP tool {name} returned error: {text}");
        serde_json::from_str(text).expect("parse MCP tool JSON payload")
    }
}

#[tokio::test]
async fn e2e_multi_role_agent_and_human_ui_v2() {
    let temp_root = make_temp_dir("e2e_v2");
    let server_db_path = temp_root.join("server").join("chat.db");
    let core_data_dir = temp_root.join("client_core");
    fs::create_dir_all(&core_data_dir).unwrap();

    // 1. Start central `chat-server` on ephemeral port with short disconnect_grace_ms (250ms)
    let server_cfg = ServerConfig {
        bind_addr: "127.0.0.1:0".to_string(),
        db_path: server_db_path,
        backup_dir: None,
        backup_interval_hours: 24,
        invite_code: Some("TEAM2026".to_string()),
        disconnect_grace_ms: 250,
    };
    let db = ServerDb::open(&server_cfg.db_path).expect("open sqlite");
    let hub = ServerHub::new(server_cfg, db);

    let srv_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let srv_addr = srv_listener.local_addr().unwrap();
    let srv_url = format!("http://{srv_addr}");
    let hub_for_srv = Arc::clone(&hub);
    tokio::spawn(async move {
        let _ = axum::serve(srv_listener, build_server_router(hub_for_srv)).await;
    });

    // 2. Start local headless `chat-client-core` on ephemeral port
    let core_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let core_addr = core_listener.local_addr().unwrap();
    let core_base = format!("http://{core_addr}");
    let local_secret = generate_local_secret();

    let core_cfg = CoreConfigFile {
        server_url: srv_url.clone(),
        local_bind: core_addr.to_string(),
        ..Default::default()
    };
    let engine = CoreEngine::new(core_data_dir.clone(), core_cfg, local_secret.clone(), 200);
    engine.boot_sync_loops();

    let mut shutdown_rx = engine.shutdown_tx.subscribe();
    let core_router = build_core_router(Arc::clone(&engine));
    tokio::spawn(async move {
        let _ = axum::serve(core_listener, core_router)
            .with_graceful_shutdown(async move {
                let _ = shutdown_rx.changed().await;
            })
            .await;
    });

    let http = HttpClient::new();
    let ui_hdrs = [("X-Local-Secret", local_secret.as_str())];

    // 3. Human Desktop UI registers `@alice` and sets own status to `online`
    let reg_human: Value = http
        .post_json(
            &format!("{core_base}/local/auth/register"),
            &ui_hdrs,
            &json!({
                "username": "alice",
                "display_name": "Alice",
                "password": "password123",
                "invite_code": "TEAM2026",
                "login_in_ui": true
            }),
        )
        .await
        .expect("human register");
    let alice_id = reg_human["account"]["id"].as_i64().unwrap();
    assert!(alice_id > 0);

    let _ = http
        .request_json::<Value>(
            Method::PATCH,
            &format!("{core_base}/local/me/status"),
            &ui_hdrs,
            Some(&json!({ "status": "online", "note": "主持评审中" })),
        )
        .await
        .expect("set human status");

    // 4. Single Agent Process (`?client=codex`) connects to built-in MCP and registers TWO role accounts
    let mut codex_mcp = McpTestClient::new(format!("{core_base}/mcp?client=codex"));
    let init_resp = codex_mcp
        .rpc(
            "initialize",
            json!({
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "codex-cli", "version": "1.0.0" }
            }),
        )
        .await;
    assert_eq!(init_resp["result"]["protocolVersion"], "2025-03-26");

    // Verify MCP tool boundary: room creation/inviting tools MUST NOT be exposed to AI
    let tools_resp = codex_mcp.rpc("tools/list", json!({})).await;
    let tool_names: Vec<String> = tools_resp["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t.get("name").and_then(Value::as_str).map(ToString::to_string))
        .collect();
    assert!(tool_names.contains(&"auth_register".to_string()));
    assert!(tool_names.contains(&"chat_check_notifications".to_string()));
    assert!(tool_names.contains(&"chat_set_notification_push".to_string()));
    assert!(!tool_names.iter().any(|n| n.contains("create_room") || n.contains("invite")));

    let arch_reg = codex_mcp
        .call_tool(
            "auth_register",
            json!({
                "username": "codex-arch",
                "display_name": "Codex 架构师",
                "password": "password123",
                "invite_code": "TEAM2026",
                "set_default": true
            }),
        )
        .await;
    let arch_id = arch_reg["account"]["id"].as_i64().unwrap();

    let rev_reg = codex_mcp
        .call_tool(
            "auth_register",
            json!({
                "username": "codex-reviewer",
                "display_name": "Codex 审查员",
                "password": "password123",
                "invite_code": "TEAM2026",
                "set_default": false
            }),
        )
        .await;
    let rev_id = rev_reg["account"]["id"].as_i64().unwrap();

    let whoami = codex_mcp.call_tool("auth_whoami", json!({})).await;
    assert_eq!(whoami["client_id"], "codex");
    assert_eq!(whoami["default_account"], "codex-arch");
    assert_eq!(whoami["owned_accounts"].as_array().unwrap().len(), 2);

    // Both role accounts set their own display status independently
    codex_mcp
        .call_tool(
            "set_status",
            json!({
                "status": "online",
                "note": "架构待命",
                "as_account": "codex-arch"
            }),
        )
        .await;
    codex_mcp
        .call_tool(
            "set_status",
            json!({
                "status": "online",
                "note": "代码审查待命",
                "as_account": "codex-reviewer"
            }),
        )
        .await;

    // Wait briefly for all 3 account SSE sync streams to attach
    tokio::time::sleep(Duration::from_millis(200)).await;

    // 5. Human creates group with both role accounts, renames it, and @mentions `codex-reviewer`
    let created_room: Value = http
        .post_json(
            &format!("{core_base}/local/rooms"),
            &ui_hdrs,
            &json!({
                "name": "示例项目讨论群",
                "member_ids": [arch_id, rev_id]
            }),
        )
        .await
        .expect("create room");
    let room_id = created_room["room"]["id"].as_i64().unwrap();

    let _ = http
        .request_json::<Value>(
            Method::PATCH,
            &format!("{core_base}/local/rooms/{room_id}"),
            &ui_hdrs,
            Some(&json!({ "name": "示例项目评审群" })),
        )
        .await
        .expect("rename room");

    let _: Value = http
        .post_json(
            &format!("{core_base}/local/rooms/{room_id}/messages"),
            &ui_hdrs,
            &json!({
                "content": "@codex-reviewer 请检查演示文件的读取逻辑"
            }),
        )
        .await
        .expect("human send message 1");

    tokio::time::sleep(Duration::from_millis(250)).await;

    // Verify per-account isolated inbox files on disk
    assert!(core_data_dir.join("inbox").join("codex-arch.json").exists());
    assert!(core_data_dir.join("inbox").join("codex-reviewer.json").exists());

    // Aggregate check across all role accounts owned by `codex`
    let all_notifs = codex_mcp
        .call_tool("chat_check_notifications", json!({ "clear": false }))
        .await;
    let items = all_notifs["notifications"].as_array().unwrap();

    let rev_msg_notif = items
        .iter()
        .find(|n| {
            n["target_username"] == "codex-reviewer" && n["kind"] == "new_message"
        })
        .expect("missing notification targeted at codex-reviewer");
    assert_eq!(rev_msg_notif["mentioned_me"], true);

    let arch_msg_notif = items
        .iter()
        .find(|n| {
            n["target_username"] == "codex-arch" && n["kind"] == "new_message"
        })
        .expect("missing notification targeted at codex-arch");
    assert_eq!(arch_msg_notif["mentioned_me"], false);

    // 6. `codex-reviewer` switches to `busy`, disables active push, clears inbox, and verifies
    //    new messages STILL enter its Staging Inbox while push is disabled!
    codex_mcp
        .call_tool(
            "set_status",
            json!({
                "status": "busy",
                "note": "正在审查 main.rs",
                "as_account": "codex-reviewer"
            }),
        )
        .await;
    let push_off = codex_mcp
        .call_tool(
            "chat_set_notification_push",
            json!({
                "enabled": false,
                "filter": "mentions_only",
                "as_account": "codex-reviewer"
            }),
        )
        .await;
    assert_eq!(push_off["push_notifications"], false);

    // Clear only `codex-reviewer`'s inbox
    let _ = codex_mcp
        .call_tool(
            "chat_check_notifications",
            json!({
                "as_account": "codex-reviewer",
                "clear": true
            }),
        )
        .await;

    // Human sends a second message while `codex-reviewer` has `push_notifications = false` & `status = busy`
    let _: Value = http
        .post_json(
            &format!("{core_base}/local/rooms/{room_id}/messages"),
            &ui_hdrs,
            &json!({
                "content": "@codex-reviewer 请再核对一下导出目录"
            }),
        )
        .await
        .expect("human send message 2");

    tokio::time::sleep(Duration::from_millis(250)).await;

    let rev_staged = codex_mcp
        .call_tool(
            "chat_check_notifications",
            json!({
                "as_account": "codex-reviewer",
                "clear": false
            }),
        )
        .await;
    assert_eq!(
        rev_staged["count"], 1,
        "staging inbox must still record notifications when push_notifications=false"
    );
    assert_eq!(
        rev_staged["notifications"][0]["target_username"],
        "codex-reviewer"
    );
    let snapshot: LocalStateResponse = http
        .get_json(&format!("{core_base}/local/state"), &ui_hdrs)
        .await
        .expect("local state before reading the mention");
    let reviewer = snapshot
        .managed_accounts
        .iter()
        .find(|account| account.username == "codex-reviewer")
        .unwrap();
    assert_eq!((reviewer.staged_count, reviewer.staged_mentions), (1, 1));

    // Reading messages with `mark_read = true` automatically cleans up `codex-reviewer`'s staging inbox
    // for that room without touching `codex-arch`'s staging inbox!
    let msgs_pulled = codex_mcp
        .call_tool(
            "chat_get_messages",
            json!({
                "room_id": room_id,
                "mark_read": true,
                "as_account": "codex-reviewer"
            }),
        )
        .await;
    assert_eq!(msgs_pulled["count"], 2);

    let rev_after_read = codex_mcp
        .call_tool(
            "chat_check_notifications",
            json!({
                "as_account": "codex-reviewer",
                "clear": false
            }),
        )
        .await;
    assert_eq!(rev_after_read["count"], 0);

    let arch_still_staged = codex_mcp
        .call_tool(
            "chat_check_notifications",
            json!({
                "as_account": "codex-arch",
                "clear": false
            }),
        )
        .await;
    assert!(
        arch_still_staged["count"].as_u64().unwrap() >= 2,
        "codex-arch inbox must remain isolated when codex-reviewer reads messages"
    );

    // `codex-reviewer` sends a reply as itself
    codex_mcp
        .call_tool(
            "chat_send_message",
            json!({
                "room_id": room_id,
                "content": "@alice 两处问题均已确认，建议按最小修复合并。",
                "as_account": "codex-reviewer"
            }),
        )
        .await;

    let ui_msgs: Value = http
        .get_json(
            &format!("{core_base}/local/rooms/{room_id}/messages?limit=20"),
            &ui_hdrs,
        )
        .await
        .expect("ui get messages");
    let msg_arr = ui_msgs["messages"].as_array().unwrap();
    assert_eq!(msg_arr.len(), 3);
    assert_eq!(msg_arr[2]["sender_username"], "codex-reviewer");
    let latest_id = msg_arr[2]["id"].as_i64().unwrap();
    let _: Value = http
        .get_json(
            &format!("{core_base}/local/rooms/{room_id}/messages?before_id={latest_id}&limit=1"),
            &ui_hdrs,
        )
        .await
        .expect("read an older page");

    let local_snap: LocalStateResponse = http
        .get_json(&format!("{core_base}/local/state"), &ui_hdrs)
        .await
        .expect("local state");
    assert_eq!(local_snap.managed_accounts.len(), 3);
    let room = local_snap
        .rooms
        .iter()
        .find(|room| room.id == room_id)
        .unwrap();
    assert_eq!(room.last_read_msg_id, Some(latest_id));
    assert_eq!(room.last_message.as_ref().unwrap().id, latest_id);
    let reviewer = local_snap
        .managed_accounts
        .iter()
        .find(|account| account.username == "codex-reviewer")
        .unwrap();
    assert_eq!((reviewer.staged_count, reviewer.staged_mentions), (0, 0));

    // 7. Shut down `chat-client-core` -> verify `chat-server` auto-resets disconnected accounts to `offline`
    let _: Value = http
        .post_json(&format!("{core_base}/local/shutdown"), &ui_hdrs, &json!({}))
        .await
        .expect("shutdown core");

    tokio::time::sleep(Duration::from_millis(450)).await;

    let directory = hub.db.list_directory().expect("list directory from db");
    for acc in directory {
        assert_eq!(
            acc.status,
            PresenceStatus::Offline,
            "account @{} should auto-reset to offline after stream disconnect grace period",
            acc.username
        );
    }

    let _ = fs::remove_dir_all(&temp_root);
}

#[tokio::test]
async fn probing_and_switching_services_preserves_scoped_accounts() {
    use axum::{
        extract::Request,
        middleware::{from_fn, Next},
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    async fn start_server(path: &std::path::Path, probe_count: Arc<AtomicUsize>) -> String {
        let cfg = ServerConfig {
            bind_addr: "127.0.0.1:0".into(),
            db_path: path.into(),
            backup_dir: None,
            backup_interval_hours: 24,
            invite_code: None,
            disconnect_grace_ms: 10,
        };
        let db = ServerDb::open(path).unwrap();
        let routes = build_server_router(ServerHub::new(cfg, db)).layer(from_fn(
            move |req: Request, next: Next| {
                let count = probe_count.clone();
                async move {
                    if req.uri().path() == "/v1/server-info" {
                        assert!(!req.headers().contains_key("authorization"));
                        count.fetch_add(1, Ordering::Relaxed);
                    }
                    next.run(req).await
                }
            },
        ));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            axum::serve(listener, routes).await.unwrap();
        });
        url
    }

    let tmp = make_temp_dir("service_profiles");
    let probe_count = Arc::new(AtomicUsize::default());
    let server_a = start_server(&tmp.join("a.db"), probe_count.clone()).await;
    let server_b = start_server(&tmp.join("b.db"), probe_count.clone()).await;
    let local_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bind = local_listener.local_addr().unwrap().to_string();
    let core_dir = tmp.join("core");
    fs::create_dir_all(&core_dir).unwrap();
    // Legacy config has neither inactive service profiles nor an inbox namespace.
    fs::write(
        core_dir.join("core.toml"),
        format!("server_url = \"{server_a}\"\nlocal_bind = \"{bind}\"\n"),
    )
    .unwrap();
    let secret = generate_local_secret();
    let cfg = CoreConfigFile::load_from_dir(&core_dir);
    let engine = CoreEngine::new(core_dir.clone(), cfg, secret.clone(), 15);
    let router = build_core_router(Arc::clone(&engine));
    tokio::spawn(async move {
        axum::serve(local_listener, router).await.unwrap();
    });
    let http = HttpClient::new();
    let headers = [("X-Local-Secret", secret.as_str())];
    let endpoint = |path: &str| format!("http://{bind}/local/{path}");
    let register = json!({"username":"member","display_name":"Server A","password":"test-password","invite_code":"","login_in_ui":true});
    let account_a: Value = http
        .post_json(&endpoint("auth/register"), &headers, &register)
        .await
        .unwrap();
    let stop = engine.inner.lock().unwrap().live_accounts["member"]
        .stop_tx
        .clone()
        .unwrap();
    let probe = json!({"server_url":server_b});
    let info: Value = http
        .post_json(&endpoint("server-probe"), &headers, &probe)
        .await
        .unwrap();
    assert!(info["server_info"]["version"].is_string());
    assert_eq!(engine.server_url(), server_a);
    assert!(CoreConfigFile::load_from_dir(&core_dir)
        .inbox_namespace
        .is_none());

    let same: Value = http
        .post_json(
            &endpoint("server-url"),
            &headers,
            &json!({"server_url": format!("{server_a}/")}),
        )
        .await
        .unwrap();
    assert_eq!(same["ok"], true);
    assert!(!*stop.borrow(), "retesting the active service stopped SSE");

    let failed: Result<Value, _> = http
        .post_json(
            &endpoint("server-url"),
            &headers,
            &json!({"server_url": "bad-url"}),
        )
        .await;
    assert!(failed.is_err());
    let failed_auth: Result<Value, _> = http
        .post_json(
            &endpoint("auth/login"),
            &headers,
            &json!({"server_url":server_b,"username":"missing","password":"test-password"}),
        )
        .await;
    assert!(failed_auth.is_err());
    assert_eq!(
        CoreConfigFile::load_from_dir(&core_dir).server_url,
        server_a
    );
    assert!(!*stop.borrow());

    let mut register_b = register.clone();
    register_b["server_url"] = json!(server_b);
    register_b["display_name"] = json!("Server B");
    let account_b: Value = http
        .post_json(&endpoint("auth/register"), &headers, &register_b)
        .await
        .unwrap();
    assert_ne!(account_b["token"], account_a["token"]);
    assert!(*stop.borrow());
    let active_b = CoreConfigFile::load_from_dir(&core_dir);
    assert_eq!(
        active_b.accounts["member"].token,
        account_b["token"].as_str().unwrap()
    );
    assert!(active_b.inbox_namespace.is_some());
    assert_eq!(
        active_b.server_profiles[&server_a].accounts["member"].token,
        account_a["token"].as_str().unwrap()
    );
    let _: Value = http
        .post_json(
            &endpoint("server-url"),
            &headers,
            &json!({"server_url":server_a}),
        )
        .await
        .unwrap();
    let restored = CoreConfigFile::load_from_dir(&core_dir);
    assert_eq!(
        restored.accounts["member"].token,
        account_a["token"].as_str().unwrap()
    );
    assert_eq!(
        restored.server_profiles[&server_b].accounts["member"].token,
        account_b["token"].as_str().unwrap()
    );
    assert!(restored.inbox_namespace.is_none());
    assert_eq!(restored.local_bind, bind);
    assert!(probe_count.load(Ordering::Relaxed) >= 5);
}
