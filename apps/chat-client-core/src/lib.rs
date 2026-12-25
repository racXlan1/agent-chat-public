mod mention_wait;
pub mod config;
pub mod inbox;
pub mod local_api;
pub mod mcp_server;
pub mod mcp_wake;
pub mod pusher;
pub mod plugins;
pub(crate) mod plugin_hostfiles;
pub mod codex_runtime;
mod plugin_service;
mod session_binding;
pub mod session_mgr;

use std::sync::Arc;

use axum::Router;
use session_mgr::CoreEngine;

pub fn build_core_router(engine: Arc<CoreEngine>) -> Router {
    Router::new()
        .merge(local_api::build_local_router())
        .merge(mcp_server::build_mcp_router())
        .with_state(engine)
}
