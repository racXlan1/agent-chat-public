use std::sync::Arc;
use std::time::Duration;

use chat_server::{
    db::ServerDb,
    hub::{ServerConfig, ServerHub},
    routes::build_router,
};
use tokio::net::TcpListener;

#[tokio::main]
async fn main() {
    let config = ServerConfig::from_env();
    let db = match ServerDb::open(&config.db_path) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("[chat-server ERROR] Failed to open SQLite: {e}");
            std::process::exit(1);
        }
    };

    println!("[chat-server INFO] SQLite WAL ready at {:?}", db.db_path());
    if config.invite_code.is_some() {
        println!("[chat-server INFO] Invite passcode protection ENABLED");
    }

    let hub = ServerHub::new(config.clone(), db);

    if let Some(backup_dir) = config.backup_dir.clone() {
        let secs = config.backup_interval_hours.saturating_mul(3600).max(60);
        let h = Arc::clone(&hub);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(secs));
            ticker.tick().await;
            loop {
                ticker.tick().await;
                match h.db.hot_backup_to_dir(&backup_dir) {
                    Ok(p) => println!("[chat-server INFO] Hot backup written to {:?}", p),
                    Err(e) => eprintln!("[chat-server WARN] Hot backup failed: {e}"),
                }
            }
        });
    }

    let app = build_router(Arc::clone(&hub));
    let listener = match TcpListener::bind(&config.bind_addr).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("[chat-server ERROR] Bind {} failed: {e}", config.bind_addr);
            std::process::exit(1);
        }
    };

    println!("[chat-server INFO] Listening on http://{}", config.bind_addr);

    let _ = axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
            println!("[chat-server INFO] Shutting down...");
        })
        .await;
}
