use super::*;
use tokio::io::DuplexStream;
use tokio_tungstenite::tungstenite::protocol::Role;

/// Opt-in compatibility check against an installed CLI. Both ends get a fresh CODEX_HOME.
/// The mock model endpoint accepts no data, keeping the first turn active without billing.
#[tokio::test]
#[ignore = "requires AGENTCHAT_TEST_CODEX_EXE pointing at a local Codex CLI"]
async fn isolated_cli_starts_then_steers_the_same_turn() {
    let exe = std::env::var_os("AGENTCHAT_TEST_CODEX_EXE").expect("set test CLI path");
    let suffix = crate::config::generate_local_secret();
    let dir = std::env::temp_dir().join(format!("ac-{}", &suffix[..8]));
    std::fs::create_dir(&dir).unwrap();
    struct Fixture(std::path::PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _fixture = Fixture(dir.clone());
    let model = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let config = format!(
        r#"model_provider = "fixture"
model = "fixture"
cli_auth_credentials_store = "file"
[analytics]
enabled = false
[model_providers.fixture]
name = "fixture"
base_url = "http://{}/v1"
wire_api = "responses"
"#,
        model.local_addr().unwrap()
    );
    std::fs::write(dir.join("config.toml"), config).unwrap();
    let command = || {
        let mut cmd = Command::new(&exe);
        cmd.env("CODEX_HOME", &dir)
            .env_remove("OPENAI_API_KEY")
            .env_remove("CODEX_API_KEY")
            .env_remove("CODEX_THREAD_ID")
            .current_dir(&dir)
            .kill_on_drop(true);
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000);
        cmd
    };
    let mut host = command()
        .args(["app-server", "--listen", "unix://"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut desktop = timeout(Duration::from_secs(20), async {
        loop {
            assert!(
                host.try_wait().unwrap().is_none(),
                "isolated app-server exited"
            );
            if let Ok(rpc) = connect_relay(command()).await {
                break rpc;
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    })
    .await
    .expect("isolated control socket unavailable");
    let created = desktop.call("thread/start",json!({
        "cwd":dir,"modelProvider":"fixture","model":"fixture","approvalPolicy":"never","sandbox":"read-only"
    })).await.expect("create isolated thread");
    let session = created["thread"]["id"].as_str().unwrap();
    let mut sender = connect_relay(command()).await.unwrap();
    assert_eq!(
        deliver_on(&mut sender, session, "fixture one").await,
        Delivery::Accepted,
        "idle input"
    );
    timeout(Duration::from_secs(5), async {
        loop {
            if sender.thread(session).await.unwrap().busy == Some(true) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(75)).await;
        }
    })
    .await
    .expect("fixture did not enter active state");
    // Older CLIs reject remote resume during an active turn. Newer builds may
    // not expose --remote on the exec subcommand at all.
    let resume = timeout(
        Duration::from_secs(5),
        command()
            .args([
                "exec",
                "--remote",
                "unix://",
                "resume",
                session,
                "fixture three",
            ])
            .output(),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!resume.status.success());
    let refusal = String::from_utf8_lossy(&resume.stderr);
    assert!(
        refusal.contains("active turn") || refusal.contains("unexpected argument '--remote'"),
        "unexpected remote resume failure: {refusal}"
    );
    let latest_turn = json!({
        "threadId": session, "limit": 1, "sortDirection": "desc", "itemsView": "notLoaded"
    });
    let before = sender
        .call("thread/turns/list", latest_turn.clone())
        .await
        .unwrap();
    let turn_id = before["data"][0]["id"].as_str().unwrap();
    assert_eq!(before["data"][0]["status"], "inProgress");
    assert_eq!(
        deliver_on(&mut sender, session, "fixture two").await,
        Delivery::Accepted,
        "active input"
    );
    let after = sender.call("thread/turns/list", latest_turn).await.unwrap();
    assert_eq!(after["data"][0]["id"], turn_id);
    assert_eq!(after["data"][0]["status"], "inProgress");
    drop(sender);
    drop(desktop);
    host.kill().await.unwrap();
}

async fn pair() -> (Rpc<DuplexStream>, WebSocketStream<DuplexStream>) {
    let (client, host) = tokio::io::duplex(32 * 1024);
    let (wire, host) = tokio::join!(
        WebSocketStream::from_raw_socket(client, Role::Client, None),
        WebSocketStream::from_raw_socket(host, Role::Server, None),
    );
    (
        Rpc {
            wire,
            next_id: 0,
            _relay: None,
        },
        host,
    )
}

async fn next(host: &mut WebSocketStream<DuplexStream>, method: &str) -> Value {
    let frame = host.next().await.unwrap().unwrap();
    let req: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
    assert_eq!(req["method"], method);
    assert_eq!(req["params"]["threadId"], "bound");
    req
}

async fn send(host: &mut WebSocketStream<DuplexStream>, value: Value) {
    host.send(Message::Text(value.to_string().into()))
        .await
        .unwrap();
}

async fn answer_read(
    host: &mut WebSocketStream<DuplexStream>,
    id: &str,
    state: &str,
    accepts: bool,
) {
    let req = next(host, "thread/read").await;
    assert_eq!(req["params"]["includeTurns"], false);
    send(
        host,
        json!({"id":req["id"],"result":{"thread":{
            "id":id,"status":{"type":state},"canAcceptDirectInput":accepts
        }}}),
    )
    .await;
}

#[tokio::test]
async fn inserts_into_exact_active_turn_and_checks_receipt() {
    let (mut rpc, mut host) = pair().await;
    let host = tokio::spawn(async move {
        answer_read(&mut host, "bound", "active", true).await;
        let list = next(&mut host, "thread/turns/list").await;
        assert_eq!(list["params"]["itemsView"], "notLoaded");
        send(
            &mut host,
            json!({"id":list["id"],"result":{"data":[{"id":"live","status":"inProgress"}]}}),
        )
        .await;
        let req = next(&mut host, "turn/steer").await;
        assert_eq!(req["params"]["expectedTurnId"], "live");
        assert_eq!(req["params"]["input"][0]["text"], "mention");
        send(
            &mut host,
            json!({"id":req["id"],"result":{"turnId":"live"}}),
        )
        .await;
    });
    assert_eq!(
        deliver_on(&mut rpc, "bound", "mention").await,
        Delivery::Accepted
    );
    host.await.unwrap();
}

#[tokio::test]
async fn idle_starts_exactly_one_turn_and_ambiguous_ack_never_queues() {
    for (reply, expected) in [
        (json!({"result":{"turn":{"id":"new"}}}), Delivery::Accepted),
        (json!({"error":{"code":-32602}}), Delivery::QueueFallback),
        (
            json!({"result":{}}),
            Delivery::Unknown("Codex 未确认 turn/start 投递结果".into()),
        ),
        (
            Value::Null,
            Delivery::Unknown("Codex 未确认 turn/start 投递结果".into()),
        ),
    ] {
        let (mut rpc, mut host) = pair().await;
        let host = tokio::spawn(async move {
            answer_read(&mut host, "bound", "idle", true).await;
            let req = next(&mut host, "turn/start").await;
            if !reply.is_null() {
                let mut response = reply;
                response["id"] = req["id"].clone();
                send(&mut host, response).await;
            }
        });
        assert_eq!(deliver_on(&mut rpc, "bound", "mention").await, expected);
        host.await.unwrap();
    }
}

#[tokio::test]
async fn wrong_thread_or_ineligible_host_receives_no_input() {
    for (id, state, direct) in [
        ("other", "active", true),
        ("bound", "notLoaded", true),
        ("bound", "idle", false),
    ] {
        let (mut rpc, mut host) = pair().await;
        let host = tokio::spawn(async move {
            answer_read(&mut host, id, state, direct).await;
            assert!(host.next().await.is_none_or(|m| m.is_err()));
        });
        assert_eq!(
            deliver_on(&mut rpc, "bound", "mention").await,
            Delivery::QueueFallback
        );
        drop(rpc);
        host.await.unwrap();
    }
}

#[tokio::test]
async fn observes_desktop_events_for_bound_thread_only_and_does_not_publish_idle_on_disconnect() {
    let binding = Binding {
        generation: 3,
        username: "codex".into(),
        session: "bound".into(),
        program: "codex".into(),
        workdir: String::new(),
    };
    let (_tx, mut rx) = watch::channel(vec![binding.clone()]);
    let (mut rpc, mut host) = pair().await;
    let host = tokio::spawn(async move {
        answer_read(&mut host, "bound", "idle", true).await;
        for (id, state) in [
            ("other", "active"),
            ("bound", "active"),
            ("bound", "active"),
        ] {
            send(&mut host,json!({"method":"thread/status/changed","params":{"threadId":id,"status":{"type":state}}})).await;
        }
    });
    let states = std::sync::Mutex::new(Vec::new());
    let update = |b: Binding, value| {
        assert_eq!(b, binding);
        states.lock().unwrap().push(value);
        std::future::ready(true)
    };
    assert!(observe_connected(&mut rpc, &mut rx, &update).await.is_err());
    assert_eq!(*states.lock().unwrap(), vec![false, true]);
    host.await.unwrap();
}
