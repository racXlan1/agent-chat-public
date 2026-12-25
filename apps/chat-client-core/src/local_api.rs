use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::Arc;

use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Response,
    },
    routing::{delete, get, patch, post, put},
    Json, Router,
};
use chat_protocol::{
    AuthLoginRequest, AuthRegisterRequest, PresenceStatus, PushFilter, ServerRpcRequest,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::mention_wait::{MentionBatch, MentionQuery, WaitCaller, WaitError};
use crate::session_mgr::CoreEngine;

const LOCAL_SECRET_HEADER: &str = "x-local-secret";

pub fn build_local_router() -> Router<Arc<CoreEngine>> {
    Router::new()
        .route("/local/ping", get(ping))
        .route("/local/state", get(get_state))
        .route("/local/server-url", post(set_server_url))
        .route("/local/server-probe", post(test_server_url))
        .route("/local/auth/register", post(register))
        .route("/local/auth/login", post(login))
        .route("/local/auth/logout", post(logout))
        .route("/local/me/status", patch(update_my_status))
        .route("/local/directory", get(list_directory))
        .route("/local/rooms", post(create_room))
        .route("/local/rooms/{id}", patch(rename_room))
        .route("/local/rooms/{id}/clear-history", post(clear_room_history))
        .route("/local/rooms/{id}/github-repo", put(set_room_github_repo))
        .route("/local/rooms/{id}/members", post(add_members))
        .route("/local/rooms/{id}/members/{uid}", delete(remove_member))
        .route(
            "/local/rooms/{id}/messages",
            get(get_messages).post(send_message),
        )
        .route("/local/accounts/{username}/push", patch(update_account_push))
        .route(
            "/local/accounts/{username}/mentions/wait",
            get(wait_for_mentions),
        )
        .route("/local/clients/{client_id}/wake", put(update_client_wake))
        .route("/local/plugins/action", post(plugin_action))
        .route("/local/events", get(local_events))
        .route("/local/shutdown", post(shutdown_core))
}

async fn ping() -> Json<Value> {
    Json(json!({ "ok": true, "pid": std::process::id() }))
}

async fn wait_for_mentions(
    State(eng): State<Arc<CoreEngine>>,
    Path(username): Path<String>,
    headers: HeaderMap,
    Query(query): Query<MentionQuery>,
) -> Result<Json<MentionBatch>, LocalErr> {
    let token = headers.get("authorization")
        .and_then(|header| header.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    let caller = if let Some(token) = token {
        WaitCaller::Bearer(token)
    } else {
        check_secret(&eng, &headers, None)?;
        WaitCaller::Desktop
    };
    eng.wait_for_mentions(caller, &username, query)
        .await
        .map(Json)
        .map_err(|err| LocalErr {
            status: match err {
                WaitError::Denied => StatusCode::FORBIDDEN,
                WaitError::Invalid(_) => StatusCode::BAD_REQUEST,
                WaitError::Disconnected => StatusCode::CONFLICT,
            },
            msg: err.message().to_owned(),
        })
}

async fn get_state(
    State(eng): State<Arc<CoreEngine>>,
    headers: HeaderMap,
) -> Result<Json<Value>, LocalErr> {
    check_secret(&eng, &headers, None)?;
    let snap = eng.build_local_state_snapshot();
    Ok(Json(serde_json::to_value(snap).unwrap_or_default()))
}

#[derive(Deserialize)]
struct ServerUrlReq {
    server_url: String,
}

async fn test_server_url(
    State(eng): State<Arc<CoreEngine>>,
    headers: HeaderMap,
    Json(req): Json<ServerUrlReq>,
) -> Result<Json<Value>, LocalErr> {
    check_secret(&eng, &headers, None)?;
    let info = eng
        .test_server_url(&req.server_url)
        .await
        .map_err(LocalErr::bad)?;
    Ok(Json(json!({ "ok": true, "server_info": info })))
}

async fn set_server_url(
    State(eng): State<Arc<CoreEngine>>,
    headers: HeaderMap,
    Json(req): Json<ServerUrlReq>,
) -> Result<Json<Value>, LocalErr> {
    check_secret(&eng, &headers, None)?;
    let info = eng
        .set_server_url(&req.server_url)
        .await
        .map_err(LocalErr::bad)?;
    Ok(Json(json!({ "ok": true, "server_info": info })))
}

#[derive(Deserialize)]
struct LocalRegisterReq {
    #[serde(default)]
    server_url: Option<String>,
    username: String,
    display_name: String,
    password: String,
    #[serde(default)]
    invite_code: String,
    #[serde(default = "default_true")]
    login_in_ui: bool,
    #[serde(default)]
    owner_client: Option<String>,
}

fn default_true() -> bool {
    true
}

async fn register(
    State(eng): State<Arc<CoreEngine>>,
    headers: HeaderMap,
    Json(req): Json<LocalRegisterReq>,
) -> Result<Json<Value>, LocalErr> {
    check_secret(&eng, &headers, None)?;
    let push_default = !req.login_in_ui || req.owner_client.is_some();
    let resp = eng
        .register_account_at(
            req.server_url.as_deref(),
            AuthRegisterRequest {
                username: req.username,
                display_name: req.display_name,
                password: req.password,
                invite_code: req.invite_code,
            },
            req.login_in_ui,
            req.owner_client.filter(|s| !s.trim().is_empty()),
            push_default,
        )
        .await
        .map_err(LocalErr::bad)?;

    let local_bind = eng.local_bind();
    let mcp_url = format!("http://{local_bind}/mcp?token={}", resp.token);
    Ok(Json(json!({
        "account": resp.account,
        "token": resp.token,
        "local_mcp_url": mcp_url,
    })))
}

#[derive(Deserialize)]
struct LocalLoginReq {
    #[serde(default)]
    server_url: Option<String>,
    #[serde(flatten)]
    account: AuthLoginRequest,
}

async fn login(
    State(eng): State<Arc<CoreEngine>>,
    headers: HeaderMap,
    Json(req): Json<LocalLoginReq>,
) -> Result<Json<Value>, LocalErr> {
    check_secret(&eng, &headers, None)?;
    let resp = eng
        .login_account_at(req.server_url.as_deref(), req.account, true, None, false)
        .await
        .map_err(LocalErr::bad)?;
    Ok(Json(json!({
        "account": resp.account,
    })))
}

async fn logout(
    State(eng): State<Arc<CoreEngine>>,
    headers: HeaderMap,
) -> Result<Json<Value>, LocalErr> {
    check_secret(&eng, &headers, None)?;
    eng.logout_ui_account().await.map_err(LocalErr::bad)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct StatusReq {
    status: String,
    #[serde(default)]
    note: String,
}

async fn update_my_status(
    State(eng): State<Arc<CoreEngine>>,
    headers: HeaderMap,
    Json(req): Json<StatusReq>,
) -> Result<Json<Value>, LocalErr> {
    check_secret(&eng, &headers, None)?;
    let me = require_ui_username(&eng)?;
    let st = PresenceStatus::from_str_loose(&req.status).map_err(LocalErr::bad)?;
    let out = eng
        .rpc_as(
            &me,
            &ServerRpcRequest::SetMyStatus {
                status: st,
                status_note: req.note,
            },
        )
        .await
        .map_err(LocalErr::bad)?;
    Ok(Json(out))
}

async fn list_directory(
    State(eng): State<Arc<CoreEngine>>,
    headers: HeaderMap,
) -> Result<Json<Value>, LocalErr> {
    check_secret(&eng, &headers, None)?;
    let me = require_ui_username(&eng)?;
    let out = eng
        .rpc_as(&me, &ServerRpcRequest::ListDirectory)
        .await
        .map_err(LocalErr::bad)?;
    Ok(Json(out))
}

#[derive(Deserialize)]
struct CreateRoomReq {
    name: String,
    #[serde(default)]
    member_ids: Vec<i64>,
}

async fn create_room(
    State(eng): State<Arc<CoreEngine>>,
    headers: HeaderMap,
    Json(req): Json<CreateRoomReq>,
) -> Result<Json<Value>, LocalErr> {
    check_secret(&eng, &headers, None)?;
    let me = require_ui_username(&eng)?;
    let out = eng
        .rpc_as(
            &me,
            &ServerRpcRequest::CreateRoom {
                name: req.name,
                member_ids: req.member_ids,
            },
        )
        .await
        .map_err(LocalErr::bad)?;
    let _ = eng.refresh_rooms_for_account(&me).await;
    Ok(Json(out))
}

#[derive(Deserialize)]
struct RenameReq {
    name: String,
}

async fn rename_room(
    State(eng): State<Arc<CoreEngine>>,
    headers: HeaderMap,
    Path(room_id): Path<i64>,
    Json(req): Json<RenameReq>,
) -> Result<Json<Value>, LocalErr> {
    check_secret(&eng, &headers, None)?;
    let me = require_ui_username(&eng)?;
    let out = eng
        .rpc_as(
            &me,
            &ServerRpcRequest::RenameRoom {
                room_id,
                name: req.name,
            },
        )
        .await
        .map_err(LocalErr::bad)?;
    let _ = eng.refresh_rooms_for_account(&me).await;
    Ok(Json(out))
}

#[derive(Deserialize)]
struct HistoryClearReq {
    server_url: String,
    account_id: i64,
    through_message_id: i64,
}

async fn clear_room_history(
    State(eng): State<Arc<CoreEngine>>,
    headers: HeaderMap,
    Path(room_id): Path<i64>,
    Json(req): Json<HistoryClearReq>,
) -> Result<Json<Value>, LocalErr> {
    check_secret(&eng, &headers, None)?;
    eng.update_desktop_room(
        &req.server_url,
        req.account_id,
        ServerRpcRequest::ClearRoomHistory {
            room_id,
            through_message_id: req.through_message_id,
        },
    )
    .await
    .map(Json)
    .map_err(LocalErr::bad)
}

#[derive(Deserialize)]
struct GithubRepoReq {
    server_url: String,
    account_id: i64,
    // Missing is malformed, only an explicit null unbinds a repository.
    #[serde(deserialize_with = "Deserialize::deserialize")]
    github_repo: Option<String>,
}

async fn set_room_github_repo(
    State(eng): State<Arc<CoreEngine>>,
    headers: HeaderMap,
    Path(room_id): Path<i64>,
    Json(req): Json<GithubRepoReq>,
) -> Result<Json<Value>, LocalErr> {
    check_secret(&eng, &headers, None)?;
    eng.update_desktop_room(
        &req.server_url,
        req.account_id,
        ServerRpcRequest::SetRoomGithubRepo {
            room_id,
            github_repo: req.github_repo,
        },
    )
    .await
    .map(Json)
    .map_err(LocalErr::bad)
}

#[derive(Deserialize)]
struct MembersReq {
    member_ids: Vec<i64>,
}

async fn add_members(
    State(eng): State<Arc<CoreEngine>>,
    headers: HeaderMap,
    Path(room_id): Path<i64>,
    Json(req): Json<MembersReq>,
) -> Result<Json<Value>, LocalErr> {
    check_secret(&eng, &headers, None)?;
    let me = require_ui_username(&eng)?;
    let out = eng
        .rpc_as(
            &me,
            &ServerRpcRequest::AddRoomMembers {
                room_id,
                member_ids: req.member_ids,
            },
        )
        .await
        .map_err(LocalErr::bad)?;
    let _ = eng.refresh_rooms_for_account(&me).await;
    Ok(Json(out))
}

async fn remove_member(
    State(eng): State<Arc<CoreEngine>>,
    headers: HeaderMap,
    Path((room_id, target_uid)): Path<(i64, i64)>,
) -> Result<Json<Value>, LocalErr> {
    check_secret(&eng, &headers, None)?;
    let me = require_ui_username(&eng)?;
    let out = eng
        .rpc_as(
            &me,
            &ServerRpcRequest::RemoveRoomMember {
                room_id,
                account_id: target_uid,
            },
        )
        .await
        .map_err(LocalErr::bad)?;
    let _ = eng.refresh_rooms_for_account(&me).await;
    Ok(Json(out))
}

async fn get_messages(
    State(eng): State<Arc<CoreEngine>>,
    headers: HeaderMap,
    Path(room_id): Path<i64>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Json<Value>, LocalErr> {
    check_secret(&eng, &headers, None)?;
    let me = require_ui_username(&eng)?;
    let after_id = q.get("after_id").and_then(|s| s.parse().ok());
    let before_id = q.get("before_id").and_then(|s| s.parse().ok());
    let limit = q
        .get("limit")
        .and_then(|s| s.parse().ok())
        .unwrap_or(80u32);
    let msgs = eng
        .get_messages_as(&me, room_id, after_id, before_id, limit, true)
        .await
        .map_err(LocalErr::bad)?;
    Ok(Json(json!({ "messages": msgs })))
}

#[derive(Deserialize)]
struct SendMsgReq {
    content: String,
}

async fn send_message(
    State(eng): State<Arc<CoreEngine>>,
    headers: HeaderMap,
    Path(room_id): Path<i64>,
    Json(req): Json<SendMsgReq>,
) -> Result<Json<Value>, LocalErr> {
    check_secret(&eng, &headers, None)?;
    let me = require_ui_username(&eng)?;
    let out = eng
        .rpc_as(
            &me,
            &ServerRpcRequest::SendMessage {
                room_id,
                content: req.content,
            },
        )
        .await
        .map_err(LocalErr::bad)?;
    Ok(Json(out))
}

#[derive(Deserialize)]
struct PushUpdateReq {
    enabled: bool,
    #[serde(default)]
    filter: Option<String>,
}

async fn update_account_push(
    State(eng): State<Arc<CoreEngine>>,
    headers: HeaderMap,
    Path(username): Path<String>,
    Json(req): Json<PushUpdateReq>,
) -> Result<Json<Value>, LocalErr> {
    check_secret(&eng, &headers, None)?;
    let parsed_filter = match req.filter {
        Some(f) => Some(PushFilter::from_str_loose(&f).map_err(LocalErr::bad)?),
        None => None,
    };
    let (en, flt) = eng
        .set_account_push_config(&username, req.enabled, parsed_filter)
        .map_err(LocalErr::bad)?;
    Ok(Json(json!({ "ok": true, "push_notifications": en, "push_filter": flt })))
}

#[derive(Deserialize)]
struct WakeUpdateReq {
    #[serde(default)]
    plugin_id: Option<String>,
    #[serde(default)]
    workdir: String,
    #[serde(default)]
    wake_program: String,
    #[serde(default)]
    wake_args: Vec<String>,
}

async fn update_client_wake(
    State(eng): State<Arc<CoreEngine>>,
    headers: HeaderMap,
    Path(client_id): Path<String>,
    Json(req): Json<WakeUpdateReq>,
) -> Result<Json<Value>, LocalErr> {
    check_secret(&eng, &headers, None)?;
    eng.set_client_wake_plugin(&client_id, req.workdir, req.wake_program, req.wake_args, req.plugin_id)
        .map_err(LocalErr::bad)?;
    Ok(Json(json!({ "ok": true })))
}

async fn plugin_action(State(eng): State<Arc<CoreEngine>>, headers: HeaderMap,
    Json(req): Json<crate::plugin_service::PluginAction>) -> Result<Json<Value>,LocalErr> {
    check_secret(&eng,&headers,None)?;
    tokio::task::spawn_blocking(move || eng.plugin_action(req)).await
        .map_err(|e| LocalErr::bad(e.to_string()))?.map(Json).map_err(LocalErr::bad)
}

async fn local_events(
    State(eng): State<Arc<CoreEngine>>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, LocalErr> {
    check_secret(&eng, &headers, q.get("secret").map(String::as_str))?;
    let rx = eng.ui_tx.subscribe();

    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        loop {
            match rx.recv().await {
                Ok(evt) => {
                    if let Ok(data) = serde_json::to_string(&evt) {
                        return Some((Ok::<Event, Infallible>(Event::default().data(data)), rx));
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
            }
        }
    });

    Ok(Sse::new(stream).keep_alive(KeepAlive::default()).into_response())
}

async fn shutdown_core(
    State(eng): State<Arc<CoreEngine>>,
    headers: HeaderMap,
) -> Result<Json<Value>, LocalErr> {
    check_secret(&eng, &headers, None)?;
    let _ = eng.shutdown_tx.send(true);
    Ok(Json(json!({ "ok": true })))
}

fn require_ui_username(eng: &CoreEngine) -> Result<String, LocalErr> {
    let guard = eng.inner.lock().map_err(|_| LocalErr::bad("lock error"))?;
    guard
        .cfg
        .ui_active_account
        .clone()
        .ok_or_else(|| LocalErr::unauth("桌面端尚未登录账号"))
}

fn check_secret(
    eng: &CoreEngine,
    headers: &HeaderMap,
    query_secret: Option<&str>,
) -> Result<(), LocalErr> {
    let provided = headers
        .get(LOCAL_SECRET_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .or_else(|| query_secret.map(str::trim))
        .unwrap_or("");
    if provided != eng.local_secret {
        return Err(LocalErr::unauth("本地 IPC 密钥校验失败"));
    }
    Ok(())
}

pub struct LocalErr {
    status: StatusCode,
    msg: String,
}

impl LocalErr {
    fn bad(m: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            msg: m.into(),
        }
    }
    fn unauth(m: impl Into<String>) -> Self {
        Self {
            status: StatusCode::UNAUTHORIZED,
            msg: m.into(),
        }
    }
}

impl IntoResponse for LocalErr {
    fn into_response(self) -> Response {
        (self.status, Json(json!({ "error": self.msg }))).into_response()
    }
}
