use std::sync::Arc;
use std::time::Duration;

use axum::body::{to_bytes, Body};
use axum::extract::Request;
use axum::middleware::{from_fn, Next};
use chat_client_core::{
    build_core_router,
    config::{generate_local_secret, CoreConfigFile},
    session_mgr::CoreEngine,
};
use chat_protocol::{http_client::HttpClient, LocalStateResponse, ServerRpcRequest};
use chat_server::{
    db::ServerDb,
    hub::{ServerConfig, ServerHub},
    routes::build_router,
};
use http::Method;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::Notify;

async fn wait_for(core: &CoreEngine, check: impl Fn(&LocalStateResponse) -> bool) {
    let mut events = core.ui_tx.subscribe();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !check(&core.build_local_state_snapshot()) {
            events.recv().await.unwrap();
        }
    })
    .await
    .expect("timed out waiting for state synchronization");
}

async fn send(core: &CoreEngine, room_id: i64, content: &str) -> i64 {
    let result = core
        .rpc_as(
            "bob",
            &ServerRpcRequest::SendMessage {
                room_id,
                content: content.into(),
            },
        )
        .await
        .unwrap();
    result["message"]["id"].as_i64().unwrap()
}

#[tokio::test]
async fn repository_is_shared_but_history_cutoffs_only_follow_the_same_user() {
    let root = std::env::temp_dir().join(generate_local_secret());
    let cfg = ServerConfig {
        bind_addr: "127.0.0.1:0".into(),
        db_path: root.join("chat.db"),
        backup_dir: None,
        backup_interval_hours: 24,
        invite_code: None,
        disconnect_grace_ms: 5,
    };
    let db = ServerDb::open(&cfg.db_path).unwrap();
    let (alice, a_token) = db
        .register_account("alice", "Alice", "test-password")
        .unwrap();
    let (bob, b_token) = db.register_account("bob", "Bob", "test-password").unwrap();
    let room_id = db.create_room(alice.id, "Chat", &[bob.id]).unwrap().id;
    // Hold one history page after its SQL query until another device clears its contents.
    let page_ready = Arc::new(Notify::new());
    let release_page = Arc::new(Notify::new());
    let hold_page = {
        let ready = Arc::clone(&page_ready);
        let release = Arc::clone(&release_page);
        from_fn(move |request: Request, next: Next| {
            let ready = Arc::clone(&ready);
            let release = Arc::clone(&release);
            async move {
                if request.uri().path() != "/v1/rpc" {
                    return next.run(request).await;
                }
                let (parts, body) = request.into_parts();
                let bytes = to_bytes(body, 65536).await.unwrap();
                let rpc = serde_json::from_slice::<ServerRpcRequest>(&bytes).unwrap();
                let result = next
                    .run(Request::from_parts(parts, Body::from(bytes)))
                    .await;
                if matches!(
                    rpc,
                    ServerRpcRequest::GetMessages {
                        before_id: Some(_),
                        ..
                    }
                ) {
                    ready.notify_one();
                    release.notified().await;
                }
                result
            }
        })
    };
    let routes = build_router(ServerHub::new(cfg, db)).layer(hold_page);
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", server.local_addr().unwrap());
    let server_task = tokio::spawn(async move { axum::serve(server, routes).await.unwrap() });

    let core_cfg: CoreConfigFile = serde_json::from_value(json!({
        "server_url": url,
        "ui_active_account": "alice",
        "accounts": {
            "alice": {"username":"alice","token":a_token,"push_notifications":false},
            "bob": {"username":"bob","token":b_token,"push_notifications":false}
        }
    }))
    .unwrap();
    let secret = generate_local_secret();
    let core = CoreEngine::new(root.join("one"), core_cfg.clone(), secret.clone(), 10);
    let peer = CoreEngine::new(
        root.join("two"),
        core_cfg.clone(),
        generate_local_secret(),
        10,
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!(
        "http://{}/local/rooms/{room_id}",
        listener.local_addr().unwrap()
    );
    let local = build_core_router(Arc::clone(&core));
    let local_task = tokio::spawn(async move { axum::serve(listener, local).await.unwrap() });
    core.boot_sync_loops();
    peer.ensure_account_sync_task("alice");
    for device in [&core, &peer] {
        wait_for(device, |s| s.ui_connected && s.rooms.len() == 1).await;
    }

    let http = HttpClient::new();
    let headers = [("X-Local-Secret", secret.as_str())];
    let repo = format!("{endpoint}/github-repo");
    let clear = format!("{endpoint}/clear-history");
    let mut binding = json!({"account_id":alice.id,"server_url":url,"github_repo":"https://github.com/acme/test.git"});
    let (_, result) = http
        .request_json::<Value>(Method::PUT, &repo, &headers, Some(&binding))
        .await
        .unwrap();
    assert_eq!(result["github_repo"], "acme/test");
    wait_for(&peer, |s| {
        s.rooms[0].github_repo.as_deref() == Some("acme/test")
    })
    .await;
    let missing = json!({"account_id":alice.id,"server_url":url});
    assert!(http
        .request_json::<Value>(Method::PUT, &repo, &headers, Some(&missing))
        .await
        .is_err());

    let old = send(&core, room_id, "@alice old #1").await;
    let new = send(&core, room_id, "@alice newer #2").await;
    for device in [&core, &peer] {
        wait_for(device, |s| s.rooms[0].unread_mentions == 2).await;
    }
    let mut request = json!({"account_id":alice.id,"server_url":url,"through_message_id":old});
    let mut wrong_user = request.clone();
    wrong_user["account_id"] = json!(bob.id);
    assert!(http
        .post_json::<_, Value>(&clear, &headers, &wrong_user)
        .await
        .is_err());
    assert!(http
        .post_json::<_, Value>(&clear, &[], &request)
        .await
        .is_err());
    let late_page = {
        let peer = Arc::clone(&peer);
        tokio::spawn(async move {
            peer.get_messages_as("alice", room_id, None, Some(new), 10, false)
                .await
                .unwrap()
        })
    };
    tokio::time::timeout(Duration::from_secs(5), page_ready.notified())
        .await
        .expect("history page was not requested");
    let cleared: Value = http.post_json(&clear, &headers, &request).await.unwrap();
    assert_eq!(cleared["cleared_through_msg_id"], old);
    wait_for(&peer, |s| s.rooms[0].cleared_through_msg_id == old).await;
    release_page.notify_one();
    assert!(late_page.await.unwrap().is_empty());
    for device in [&core, &peer] {
        wait_for(device, |s| s.rooms[0].cleared_through_msg_id == old).await;
        let state = device.build_local_state_snapshot();
        let room = &state.rooms[0];
        assert_eq!(room.last_message.as_ref().unwrap().id, new);
        assert_eq!((room.unread_count, room.unread_mentions), (1, 1));
        let user = state
            .managed_accounts
            .iter()
            .find(|a| a.username == "alice")
            .unwrap();
        assert_eq!((user.staged_count, user.staged_mentions), (1, 1));
    }

    binding["github_repo"] = Value::Null;
    http.request_json::<Value>(Method::PUT, &repo, &headers, Some(&binding))
        .await
        .unwrap();
    wait_for(&peer, |s| s.rooms[0].github_repo.is_none()).await;
    request["through_message_id"] = json!(new);
    let _: Value = http.post_json(&clear, &headers, &request).await.unwrap();
    for device in [&core, &peer] {
        wait_for(device, |s| s.rooms[0].cleared_through_msg_id == new).await;
        let state = device.build_local_state_snapshot();
        assert!(state.rooms[0].last_message.is_none());
        assert_eq!(
            (state.rooms[0].unread_count, state.rooms[0].unread_mentions),
            (0, 0)
        );
        assert_eq!(device.account_staged_count("alice"), 0);
    }
    let visible = core
        .get_messages_as("bob", room_id, None, None, 10, false)
        .await
        .unwrap();
    assert_eq!(visible.len(), 2);
    assert_eq!(visible[0].github_repo.as_deref(), Some("acme/test"));

    // Restore from a new connection and the same persisted inbox.
    peer.shutdown_tx.send_replace(true);
    let restored = CoreEngine::new(
        root.join("two"),
        core_cfg.clone(),
        generate_local_secret(),
        10,
    );
    restored.ensure_account_sync_task("alice");
    wait_for(&restored, |s| {
        s.ui_connected && s.rooms[0].cleared_through_msg_id == new
    })
    .await;
    assert_eq!(restored.account_staged_count("alice"), 0);
    let next = send(&core, room_id, "@alice next").await;
    wait_for(&restored, |s| s.rooms[0].unread_mentions == 1).await;
    let page = restored
        .get_messages_as("alice", room_id, None, None, 10, true)
        .await
        .unwrap();
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].id, next);
    assert!(page[0].github_repo.is_none());

    // A reconnecting stream resumes before the clear. It must cache the message
    // read on another device, but only the later unread mention should wake Alice.
    let unread = send(&core, room_id, "@alice pending").await;
    let resumed = CoreEngine::new(root.join("three"), core_cfg, generate_local_secret(), 10);
    {
        let mut state = resumed.inner.lock().unwrap();
        state
            .live_accounts
            .get_mut("alice")
            .unwrap()
            .max_seen_msg_id = old;
    }
    resumed.ensure_account_sync_task("alice");
    wait_for(&resumed, |s| {
        s.ui_connected && s.rooms[0].unread_mentions == 1
    })
    .await;
    {
        let state = resumed.inner.lock().unwrap();
        let alice = &state.live_accounts["alice"];
        let cached: Vec<_> = alice.messages[&room_id].iter().map(|m| m.id).collect();
        assert_eq!(cached, [next, unread]);
    }
    let pending = resumed.read_staged_notifications(&["alice".into()], Some(room_id), 10, false);
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].message_id, Some(unread));
    resumed.shutdown_tx.send_replace(true);
    core.shutdown_tx.send_replace(true);
    restored.shutdown_tx.send_replace(true);
    local_task.abort();
    server_task.abort();
    let _ = std::fs::remove_dir_all(root);
}
