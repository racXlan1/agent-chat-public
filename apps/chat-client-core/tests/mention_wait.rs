use std::{fs, sync::Arc, time::Duration};

use axum::{routing::get, Json};
use chat_client_core::{
    build_core_router,
    config::{generate_local_secret, CoreConfigFile},
    session_mgr::CoreEngine,
};
use chat_protocol::{http_client::HttpClient, ChatMessage};
use http::Method;
use serde_json::{json, Value};
use tokio::{net::TcpListener, task::JoinHandle, time::timeout};

const ALICE: (&str, &str) = ("Authorization", "Bearer alice-test-token");
const DESKTOP: (&str, &str) = ("X-Local-Secret", "test-desktop");

struct Fixture {
    core: Arc<CoreEngine>,
    url: String,
    server: JoinHandle<()>,
}

impl Fixture {
    async fn start() -> Self {
        let data =
            std::env::temp_dir().join(format!("agent-chat-mentions-{}", generate_local_secret()));
        fs::create_dir(&data).unwrap();
        let cfg: CoreConfigFile = serde_json::from_value(json!({
            "server_url":"http://127.0.0.1:9",
            "ui_active_account":"alice",
            "accounts":{
                "alice":{"username":"alice","token":"alice-test-token","push_notifications":false},
                "bob":{"username":"bob","token":"bob-test-token","push_notifications":false}
            }
        }))
        .unwrap();
        let core = CoreEngine::new(data, cfg, DESKTOP.1.into(), 1);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let router = build_core_router(core.clone()).route(
            "/v1/server-info",
            get(|| async { Json(json!({"version":"test","require_invite_code":false})) }),
        );
        let server = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        Self { core, url, server }
    }

    fn stage(&self, id: i64, room: i64, mention: Option<&str>) {
        let msg = ChatMessage {
            id,
            room_id: room,
            sender_id: 9,
            sender_username: "sender".into(),
            sender_display_name: "Sender".into(),
            github_repo: None,
            content: format!("message {id}"),
            mentions: mention
                .filter(|name| *name != "all")
                .into_iter()
                .map(str::to_owned)
                .collect(),
            mention_all: mention == Some("all"),
            created_at: id,
        };
        let mut inner = self.core.inner.lock().unwrap();
        for live in inner.live_accounts.values_mut() {
            assert!(live.inbox.stage_message("Test room", &msg).is_some());
        }
    }

    // Each long poll holds a shutdown receiver while it is pending.
    async fn wait_for_registered_polls(&self, count: usize) {
        timeout(Duration::from_secs(3), async {
            while self.core.shutdown_tx.receiver_count() < count {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("requests did not enter the wait handler");
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
        fs::remove_dir_all(&self.core.data_dir).unwrap();
    }
}

async fn local(url: &str, user: &str, query: &str, headers: &[(&str, &str)]) -> (u16, Value) {
    let path = format!("{url}/local/accounts/{user}/mentions/wait?{query}");
    let (status, _, raw) = HttpClient::new()
        .request_raw_with_headers(Method::GET, &path, headers, None)
        .await
        .unwrap();
    (status, serde_json::from_str(&raw).unwrap())
}

async fn mcp_wait(url: &str, args: Value) -> Value {
    let payload = json!({
        "jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{"name":"chat_wait_for_mentions","arguments":args}
    });
    let (status, _, raw) = HttpClient::new()
        .request_raw_with_headers(
            Method::POST,
            &format!("{url}/mcp"),
            &[ALICE],
            Some(&payload),
        )
        .await
        .unwrap();
    assert_eq!(status, 200, "{raw}");
    let rpc: Value = serde_json::from_str(&raw).unwrap();
    rpc["result"].clone()
}

fn mcp_batch(result: &Value) -> Value {
    assert_eq!(result["isError"], false, "{result}");
    serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
}

fn assert_batch(batch: &Value, username: &str, ids: &[i64]) {
    assert_eq!(batch["as_account"], username);
    assert_eq!(batch["timed_out"], ids.is_empty());
    let items = batch["notifications"].as_array().unwrap();
    assert_eq!(items.len(), ids.len(), "{batch}");
    for (item, id) in items.iter().zip(ids) {
        assert_eq!(item["target_username"], username);
        assert_eq!(item["kind"], "new_message");
        assert_eq!(item["message_id"], *id);
    }
}

#[tokio::test]
async fn queued_mentions_are_filtered_paginated_and_readable_only_by_the_recipient() {
    let f = Fixture::start().await;
    f.core
        .inner
        .lock()
        .unwrap()
        .live_accounts
        .get_mut("alice")
        .unwrap()
        .inbox
        .stage_room_invite(7, "Test room", 1)
        .unwrap();
    f.stage(1, 7, None);
    f.stage(2, 7, Some("bob"));
    f.stage(3, 8, Some("alice"));
    f.stage(6, 7, Some("all"));
    f.stage(4, 7, Some("ALICE"));

    let (status, batch) = local(
        &f.url,
        "alice",
        "room_id=7&after_id=0&limit=1&timeout_ms=0",
        &[ALICE],
    )
    .await;
    assert_eq!(status, 200);
    assert_batch(&batch, "alice", &[4]);
    let result = mcp_wait(
        &f.url,
        json!({"as_account":"alice","room_id":7,"after_id":4,"timeout_ms":0}),
    )
    .await;
    assert_batch(&mcp_batch(&result), "alice", &[6]);
    let (status, batch) = local(&f.url, "alice", "room_id=7&timeout_ms=0", &[DESKTOP]).await;
    assert_eq!(status, 200);
    assert_batch(&batch, "alice", &[4, 6]);
    let (status, batch) = local(
        &f.url,
        "alice",
        "room_id=7&after_id=6&timeout_ms=30",
        &[ALICE],
    )
    .await;
    assert_eq!(status, 200);
    assert_batch(&batch, "alice", &[]);

    assert_eq!(local(&f.url, "bob", "timeout_ms=0", &[ALICE]).await.0, 403);
    assert_eq!(
        local(&f.url, "bob", "timeout_ms=0", &[DESKTOP]).await.0,
        403
    );
    assert_eq!(local(&f.url, "alice", "timeout_ms=0", &[]).await.0, 401);
    for invalid in [json!(false), json!("  ")] {
        let result = mcp_wait(&f.url, json!({"as_account":invalid,"timeout_ms":0})).await;
        assert_eq!(result["isError"], true);
    }
    assert_eq!(
        mcp_wait(&f.url, json!({"as_account":"bob","timeout_ms":0})).await["isError"],
        true
    );
}

#[tokio::test]
async fn two_pending_waiters_receive_the_same_new_mention_with_push_off() {
    let f = Fixture::start().await;
    let url = f.url.clone();
    let mut desktop =
        tokio::spawn(
            async move { local(&url, "alice", "room_id=7&timeout_ms=8000", &[DESKTOP]).await },
        );
    let url = f.url.clone();
    let mut mcp =
        tokio::spawn(async move { mcp_wait(&url, json!({"room_id":7,"timeout_ms":8000})).await });
    f.wait_for_registered_polls(2).await;
    f.stage(1, 7, None);
    f.stage(2, 7, Some("bob"));
    f.stage(3, 8, Some("all"));
    tokio::select! {
        _ = &mut desktop => panic!("HTTP returned for an unrelated message"),
        _ = &mut mcp => panic!("MCP returned for an unrelated message"),
        _ = tokio::time::sleep(Duration::from_millis(30)) => {}
    }
    f.stage(4, 7, Some("alice"));
    let ((status, batch), result) = timeout(Duration::from_secs(2), async {
        (desktop.await.unwrap(), mcp.await.unwrap())
    })
    .await
    .expect("matching mention did not wake both readers");
    assert_eq!(status, 200);
    assert_batch(&batch, "alice", &[4]);
    assert_batch(&mcp_batch(&result), "alice", &[4]);
}

#[tokio::test]
async fn switching_servers_ends_the_old_account_wait() {
    let f = Fixture::start().await;
    let url = f.url.clone();
    let reader =
        tokio::spawn(async move { local(&url, "alice", "timeout_ms=8000", &[ALICE]).await });
    f.wait_for_registered_polls(1).await;
    f.core.set_server_url(&f.url).await.unwrap();
    let (status, body) = timeout(Duration::from_secs(2), reader)
        .await
        .expect("old reader stayed open")
        .unwrap();
    assert!(matches!(status, 403 | 409), "{status}: {body}");
    assert!(body.get("notifications").is_none());
    assert_eq!(
        local(&f.url, "alice", "timeout_ms=0", &[ALICE]).await.0,
        403
    );
}
