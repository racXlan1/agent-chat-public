use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

use chat_client_core::config::{generate_local_secret, CoreConfigFile};
use chat_client_core::session_mgr::CoreEngine;
use chat_protocol::{http_client::HttpClient, ChatMessage};
use http::Method;
use serde_json::{json, Value};
use tokio::net::TcpListener;

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn desktop_import_routes_by_role_and_uninstall_preserves_the_inbox() {
    let temp = Temp(
        std::env::temp_dir().join(format!("agent-chat-plugin-api-{}", generate_local_secret())),
    );
    let package = temp.0.join("package");
    let data = temp.0.join("core");
    fs::create_dir_all(&package).unwrap();
    fs::write(
        package.join("plugin.toml"),
        r#"
id = "test-host"
name = "Test host"
version = "1.0.0"
program = "test-host"
prompt = "role={target_username} data={notifications_json}"
[wake]
bound = ["deliver", "{session_id}", "{prompt}"]
unbound = ["start", "{prompt}"]
"#,
    )
    .unwrap();
    let cfg: CoreConfigFile = serde_json::from_value(json!({
        "clients":{"test":{}}, "accounts":{"agent":{"username":"agent","token":"fixture",
        "owner_client":"test","bound_session_id":"session-for-agent"}}
    }))
    .unwrap();
    let core = CoreEngine::new(data.clone(), cfg, "fixture-secret".into(), 1);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = chat_client_core::build_core_router(core.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let url = format!("{base}/local/plugins/action");
    let headers = [("x-local-secret", "fixture-secret")];
    let http = HttpClient::new();
    let post = |req: Value| {
        let endpoint = url.clone();
        async move {
            HttpClient::new()
                .post_json::<_, Value>(&endpoint, &headers, &req)
                .await
                .unwrap()
        }
    };
    let preview = json!({"action":"preview","path":package});
    assert!(http
        .post_json::<_, Value>(&url, &[], &preview)
        .await
        .is_err());
    let plugin = post(preview).await;
    let install = json!({"action":"install","id":"test-host","path":package,"fingerprint":plugin["fingerprint"]});
    assert_eq!(post(install).await["ok"], true);
    let client_url = format!("{base}/local/clients/test/wake");
    let (status, _, _) = http
        .request_raw_with_headers(
            Method::PUT,
            &client_url,
            &headers,
            Some(&json!({"plugin_id":"test-host"})),
        )
        .await
        .unwrap();
    assert_eq!(status, 200);
    let state: Value = http
        .get_json(&format!("{base}/local/state"), &headers)
        .await
        .unwrap();
    assert_eq!(state["managed_clients"][0]["plugin_id"], "test-host");
    let message:ChatMessage = serde_json::from_value(json!({"id":9,"room_id":5,"sender_id":2,"sender_username":"human",
        "sender_display_name":"Human","content":"@agent hi {session_id}","mentions":["agent"],"mention_all":false,"created_at":1})).unwrap();
    core.inner
        .lock()
        .unwrap()
        .live_accounts
        .get_mut("agent")
        .unwrap()
        .inbox
        .stage_message("test", &message)
        .unwrap();
    let ids: BTreeSet<_> = [Some(9)].into();
    let prepare = || core.prepare_wake_invocation(0, "agent", 5, "test", &ids);
    let spec = prepare().unwrap();
    assert_eq!(spec.program, "test-host");
    assert_eq!(&spec.args[..2], ["deliver", "session-for-agent"]);
    assert!(spec.args[2].contains("@agent hi {session_id}"));
    assert!(spec.codex_delivery.is_none());
    for action in ["disable", "enable", "uninstall", "restore"] {
        post(json!({"action":action,"id":"test-host","fingerprint":plugin["fingerprint"]})).await;
        assert_eq!(prepare().is_some(), matches!(action, "enable" | "restore"));
        assert_eq!(core.account_staged_count("agent"), 1);
    }
    server.abort();
    let _ = server.await;
}
