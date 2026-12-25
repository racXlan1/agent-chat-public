use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chat_client_core::{
    build_core_router,
    config::{generate_local_secret, CoreConfigFile},
    session_mgr::CoreEngine,
};
use chat_protocol::http_client::HttpClient;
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

    async fn call_tool_raw(&mut self, name: &str, arguments: Value) -> (bool, String) {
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
            .expect("missing tool text content")
            .to_string();
        (is_err, text)
    }

    async fn call_tool(&mut self, name: &str, arguments: Value) -> Value {
        let (is_err, text) = self.call_tool_raw(name, arguments).await;
        assert!(!is_err, "MCP tool {name} returned error: {text}");
        serde_json::from_str(&text).expect("parse MCP tool JSON payload")
    }
}

#[tokio::test]
async fn isolated_per_conversation_wake_between_agy_ui_and_agy_server() {
    let temp_root = make_temp_dir("mcp_conv_wake");
    let server_db_path = temp_root.join("server").join("chat.db");
    let core_data_dir = temp_root.join("client_core");
    fs::create_dir_all(&core_data_dir).unwrap();

    // 1. Boot central `chat-server`
    let server_cfg = ServerConfig {
        bind_addr: "127.0.0.1:0".to_string(),
        db_path: server_db_path,
        backup_dir: None,
        backup_interval_hours: 24,
        invite_code: None,
        disconnect_grace_ms: 500,
    };
    let db = ServerDb::open(&server_cfg.db_path).expect("open sqlite");
    let hub = ServerHub::new(server_cfg, db);

    let srv_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let srv_addr = srv_listener.local_addr().unwrap();
    let srv_url = format!("http://{srv_addr}");
    tokio::spawn(async move {
        let _ = axum::serve(srv_listener, build_server_router(hub)).await;
    });

    // 2. Boot local `chat-client-core`
    let core_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let core_addr = core_listener.local_addr().unwrap();
    let core_base = format!("http://{core_addr}");
    let local_secret = generate_local_secret();

    let core_cfg = CoreConfigFile {
        server_url: srv_url,
        local_bind: core_addr.to_string(),
        ..Default::default()
    };
    let engine = CoreEngine::new(core_data_dir.clone(), core_cfg, local_secret.clone(), 150);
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

    // 3. Human registers `@alice` in Desktop UI
    let _: Value = http
        .post_json(
            &format!("{core_base}/local/auth/register"),
            &ui_hdrs,
            &json!({
                "username": "alice",
                "display_name": "Alice",
                "password": "password123",
                "login_in_ui": true
            }),
        )
        .await
        .expect("human register");

    // 4. Shared Antigravity Desktop MCP connection (`?client=antigravity`) registers TWO role accounts
    //    representing Conversation C (`@agy-ui`) and Conversation D (`@agy-server`) sharing ONE MCP session!
    let mut agy_mcp = McpTestClient::new(format!("{core_base}/mcp?client=antigravity"));
    let _ = agy_mcp
        .rpc(
            "initialize",
            json!({
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "antigravity-desktop", "version": "2.0.0" }
            }),
        )
        .await;

    let ui_reg = agy_mcp
        .call_tool(
            "auth_register",
            json!({
                "username": "agy-ui",
                "display_name": "AGY 界面会话",
                "password": "password123",
                "set_default": false
            }),
        )
        .await;
    let ui_id = ui_reg["account"]["id"].as_i64().unwrap();

    let srv_reg = agy_mcp
        .call_tool(
            "auth_register",
            json!({
                "username": "agy-server",
                "display_name": "AGY 后端会话",
                "password": "password123",
                "set_default": false
            }),
        )
        .await;
    let srv_id = srv_reg["account"]["id"].as_i64().unwrap();

    tokio::time::sleep(Duration::from_millis(200)).await;

    // Human creates room with BOTH `@agy-ui` and `@agy-server`
    let created_room: Value = http
        .post_json(
            &format!("{core_base}/local/rooms"),
            &ui_hdrs,
            &json!({
                "name": "前后端联调群",
                "member_ids": [ui_id, srv_id]
            }),
        )
        .await
        .expect("create room");
    let room_id = created_room["room"]["id"].as_i64().unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;

    // 5. Conversation C claims `@agy-ui`, Conversation D claims `@agy-server`
    let claim_ui = agy_mcp
        .call_tool(
            "chat_claim_wake",
            json!({
                "as_account": "agy-ui",
                "conversation_id": "conv-C-ui"
            }),
        )
        .await;
    assert_eq!(claim_ui["status"], "armed");
    assert_eq!(claim_ui["target_username"], "agy-ui");
    let wait_url_ui = claim_ui["wait_url"].as_str().unwrap().to_string();
    let wait_cmd_ui = claim_ui["wait_command"].as_str().unwrap().to_string();
    assert!(
        wait_cmd_ui.starts_with("curl.exe -sS --no-buffer http://127.0.0.1:"),
        "wait_command must stay quote-free and auto-approvable: {wait_cmd_ui}"
    );

    let claim_srv = agy_mcp
        .call_tool(
            "chat_claim_wake",
            json!({
                "as_account": "agy-server",
                "conversation_id": "conv-D-server"
            }),
        )
        .await;
    assert_eq!(claim_srv["status"], "armed");
    assert_eq!(claim_srv["target_username"], "agy-server");
    let wait_url_srv = claim_srv["wait_url"].as_str().unwrap().to_string();

    // Verify external CLI WakePusher is suppressed for claimed account `@agy-ui`
    engine
        .set_client_wake_config(
            "antigravity",
            String::new(),
            "nonexistent-cli.exe".to_string(),
            vec!["{prompt}".to_string()],
        )
        .unwrap();
    assert!(
        engine
            .prepare_wake_invocation(0, "agy-ui", room_id, "前后端联调群", &Default::default())
            .is_none(),
        "external CLI wake must be suppressed while an in-conversation claim is active"
    );

    // Park both zero-polling background waiters simultaneously
    let http_ui = HttpClient::new();
    let waiter_c = tokio::spawn(async move {
        http_ui.get_json::<Value>(&wait_url_ui, &[]).await.unwrap()
    });

    let http_srv = HttpClient::new();
    let waiter_d = tokio::spawn(async move {
        http_srv.get_json::<Value>(&wait_url_srv, &[]).await.unwrap()
    });

    tokio::time::sleep(Duration::from_millis(120)).await;

    // Verify `auth_whoami` reports both parked conversation wakes
    let who = agy_mcp.call_tool("auth_whoami", json!({})).await;
    let owned = who["owned_accounts"].as_array().unwrap();
    for entry in owned {
        assert_eq!(entry["conversation_wake"]["waiter_parked"], true);
    }

    // Verify collision protection: Conversation E cannot accidentally hijack `@agy-ui` without `force=true`
    let (collision_err, err_msg) = agy_mcp
        .call_tool_raw(
            "chat_claim_wake",
            json!({
                "as_account": "agy-ui",
                "conversation_id": "conv-E-other"
            }),
        )
        .await;
    assert!(collision_err, "expected collision guard error, got: {err_msg}");
    assert!(err_msg.contains("conv-C-ui"));

    // 6. Unrelated group chatter (no `@`) MUST NOT wake EITHER Conversation C or Conversation D!
    let _: Value = http
        .post_json(
            &format!("{core_base}/local/rooms/{room_id}/messages"),
            &ui_hdrs,
            &json!({ "content": "大家下午好，准备联调" }),
        )
        .await
        .expect("send chatter");

    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!waiter_c.is_finished(), "chatter without @ must not wake conv-C");
    assert!(!waiter_d.is_finished(), "chatter without @ must not wake conv-D");

    // 7. Human mentions `@agy-ui` -> ONLY Conversation C wakes; Conversation D MUST stay asleep!
    let _: Value = http
        .post_json(
            &format!("{core_base}/local/rooms/{room_id}/messages"),
            &ui_hdrs,
            &json!({ "content": "@agy-ui 把消息气泡圆角改成 12px" }),
        )
        .await
        .expect("mention agy-ui");

    let c_result = tokio::time::timeout(Duration::from_secs(3), waiter_c)
        .await
        .expect("waiter_c should wake promptly")
        .expect("join waiter_c");
    assert_eq!(c_result["status"], "woken");
    assert_eq!(c_result["woken"], true);
    assert_eq!(c_result["target_username"], "agy-ui");
    assert_eq!(c_result["conversation_id"], "conv-C-ui");
    assert_eq!(c_result["matched_count"], 1);
    assert_eq!(
        c_result["notifications"][0]["content_preview"],
        "@agy-ui 把消息气泡圆角改成 12px"
    );

    // Confirm Conversation D (`@agy-server`) remained completely undisturbed!
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(
        !waiter_d.is_finished(),
        "Conversation D (@agy-server) must remain asleep when only @agy-ui was mentioned"
    );

    // 8. Race-free `ready_now` check: since Conversation C hasn't marked `@agy-ui`'s message read yet,
    //    calling `chat_claim_wake` immediately returns `status = "ready_now"` instead of sleeping past it!
    let re_claim_before_ack = agy_mcp
        .call_tool(
            "chat_claim_wake",
            json!({
                "as_account": "agy-ui",
                "conversation_id": "conv-C-ui"
            }),
        )
        .await;
    assert_eq!(re_claim_before_ack["status"], "ready_now");
    assert_eq!(re_claim_before_ack["matched_count"], 1);

    // Conversation C marks read up to latest message, then re-arms cleanly (`status = "armed"`)
    let _ = agy_mcp
        .call_tool(
            "chat_get_messages",
            json!({
                "as_account": "agy-ui",
                "room_id": room_id,
                "limit": 10,
                "mark_read": true
            }),
        )
        .await;
    let re_armed_ui = agy_mcp
        .call_tool(
            "chat_claim_wake",
            json!({
                "as_account": "agy-ui",
                "conversation_id": "conv-C-ui"
            }),
        )
        .await;
    assert_eq!(re_armed_ui["status"], "armed");

    // 9. Now Human mentions `@agy-server` -> Conversation D wakes up!
    let _: Value = http
        .post_json(
            &format!("{core_base}/local/rooms/{room_id}/messages"),
            &ui_hdrs,
            &json!({ "content": "@agy-server 检查一下 WAL 备份锁" }),
        )
        .await
        .expect("mention agy-server");

    let d_result = tokio::time::timeout(Duration::from_secs(3), waiter_d)
        .await
        .expect("waiter_d should wake promptly")
        .expect("join waiter_d");
    assert_eq!(d_result["status"], "woken");
    assert_eq!(d_result["target_username"], "agy-server");
    assert_eq!(d_result["conversation_id"], "conv-D-server");

    // 10. Test `chat_release_wake` unblocking a parked waiter cleanly
    let wait_url_ui_2 = re_armed_ui["wait_url"].as_str().unwrap().to_string();
    let http_ui_2 = HttpClient::new();
    let waiter_c_2 = tokio::spawn(async move {
        http_ui_2
            .get_json::<Value>(&wait_url_ui_2, &[])
            .await
            .unwrap()
    });
    tokio::time::sleep(Duration::from_millis(100)).await;

    let rel = agy_mcp
        .call_tool(
            "chat_release_wake",
            json!({
                "as_account": "agy-ui",
                "conversation_id": "conv-C-ui"
            }),
        )
        .await;
    assert_eq!(rel["released"], true);

    let c2_result = tokio::time::timeout(Duration::from_secs(2), waiter_c_2)
        .await
        .expect("released waiter should exit immediately")
        .expect("join waiter_c_2");
    assert_eq!(c2_result["status"], "released");
    assert_eq!(c2_result["woken"], false);

    // Shutdown test core cleanly
    let _: Value = http
        .post_json(&format!("{core_base}/local/shutdown"), &ui_hdrs, &json!({}))
        .await
        .expect("shutdown core");
    let _ = fs::remove_dir_all(&temp_root);
}
