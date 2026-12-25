use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use chat_client_core::{
    build_core_router,
    config::{
        default_data_dir, load_or_create_local_secret, read_runtime_file, write_runtime_file,
        CoreConfigFile,
    },
    session_mgr::CoreEngine,
};
use chat_protocol::http_client::HttpClient;
use serde_json::Value;
use tokio::net::TcpListener;

#[tokio::main]
async fn main() {
    let data_dir = parse_data_dir_arg().unwrap_or_else(default_data_dir);
    let cfg = CoreConfigFile::load_from_dir(&data_dir);

    // Single-instance check: if an existing `chat-client-core` is already alive on `local_bind`, exit cleanly.
    if let Some(existing) = read_runtime_file(&data_dir) {
        let ping_url = format!("http://{}/local/ping", existing.local_bind);
        if HttpClient::new()
            .get_json::<Value>(&ping_url, &[])
            .await
            .is_ok()
        {
            println!(
                "[chat-client-core INFO] Already running on http://{} (pid={})",
                existing.local_bind, existing.pid
            );
            return;
        }
    }

    let listener = match TcpListener::bind(&cfg.local_bind).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!(
                "[chat-client-core ERROR] Failed to bind {}: {e}",
                cfg.local_bind
            );
            std::process::exit(1);
        }
    };
    let actual_bind = listener
        .local_addr()
        .map(|a| a.to_string())
        .unwrap_or_else(|_| cfg.local_bind.clone());

    let secret = load_or_create_local_secret(&data_dir);
    let runtime_file = match write_runtime_file(&data_dir, &actual_bind, &secret) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("[chat-client-core ERROR] {e}");
            std::process::exit(1);
        }
    };

    let engine = CoreEngine::new(data_dir.clone(), cfg, secret, 250);
    engine.boot_sync_loops();

    println!("[chat-client-core INFO] Headless Core running on http://{actual_bind}");
    println!("[chat-client-core INFO]   Local MCP Server : http://{actual_bind}/mcp");
    println!("[chat-client-core INFO]   Data Directory   : {:?}", data_dir);

    let mut shutdown_rx = engine.shutdown_tx.subscribe();
    let app = build_core_router(Arc::clone(&engine));

    let _ = axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = shutdown_rx.changed() => {}
            }
            println!("[chat-client-core INFO] Shutting down...");
        })
        .await;

    let _ = fs::remove_file(runtime_file);
}

fn parse_data_dir_arg() -> Option<PathBuf> {
    let args: Vec<String> = std::env::args().collect();
    for i in 0..args.len() {
        if args[i] == "--data-dir" {
            if let Some(val) = args.get(i + 1) {
                return Some(PathBuf::from(val));
            }
        }
    }
    None
}
