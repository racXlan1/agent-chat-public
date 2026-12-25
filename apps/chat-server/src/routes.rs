use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::Arc;

use axum::{
    extract::{Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Response,
    },
    routing::{get, post},
    Json, Router,
};
use chat_protocol::{
    AuthLoginRequest, AuthPasswordRequest, AuthRegisterRequest, AuthTokenResponse,
    RemoteStreamEvent, ServerInfoResponse, ServerRpcRequest,
};
use serde_json::{json, Value};

use crate::db::{constant_time_eq, AccountRecord};
use crate::hub::ServerHub;

pub fn build_router(hub: Arc<ServerHub>) -> Router {
    Router::new()
        .route("/v1/server-info", get(server_info))
        .route("/v1/auth/register", post(auth_register))
        .route("/v1/auth/login", post(auth_login))
        .route("/v1/auth/password", post(auth_password))
        .route("/v1/rpc", post(handle_rpc))
        .route("/v1/stream", get(handle_stream))
        .with_state(hub)
}

async fn server_info(State(hub): State<Arc<ServerHub>>) -> Json<ServerInfoResponse> {
    Json(ServerInfoResponse {
        version: env!("CARGO_PKG_VERSION").to_string(),
        require_invite_code: hub.config.invite_code.is_some(),
    })
}

async fn auth_register(
    State(hub): State<Arc<ServerHub>>,
    Json(req): Json<AuthRegisterRequest>,
) -> Result<Json<AuthTokenResponse>, HttpErr> {
    if let Some(expected) = &hub.config.invite_code {
        if !constant_time_eq(req.invite_code.trim(), expected) {
            return Err(HttpErr::forbidden("团队注册口令不正确"));
        }
    }
    let (acc, token) = hub
        .db
        .register_account(&req.username, &req.display_name, &req.password)
        .map_err(HttpErr::bad_request)?;
    Ok(Json(AuthTokenResponse {
        account: acc.to_public(),
        token,
    }))
}

async fn auth_login(
    State(hub): State<Arc<ServerHub>>,
    Json(req): Json<AuthLoginRequest>,
) -> Result<Json<AuthTokenResponse>, HttpErr> {
    let (acc, token) = hub
        .db
        .login_account(&req.username, &req.password)
        .map_err(HttpErr::unauthorized)?;
    Ok(Json(AuthTokenResponse {
        account: acc.to_public(),
        token,
    }))
}

async fn auth_password(
    State(hub): State<Arc<ServerHub>>,
    Json(req): Json<AuthPasswordRequest>,
) -> Result<Json<AuthTokenResponse>, HttpErr> {
    let (acc, new_token) = hub
        .db
        .change_password(&req.username, &req.old_password, &req.new_password)
        .map_err(HttpErr::bad_request)?;
    hub.emit_token_revoked(acc.id);
    Ok(Json(AuthTokenResponse {
        account: acc.to_public(),
        token: new_token,
    }))
}

async fn handle_rpc(
    State(hub): State<Arc<ServerHub>>,
    headers: HeaderMap,
    Json(rpc): Json<ServerRpcRequest>,
) -> Result<Json<Value>, HttpErr> {
    let caller = authenticate(&hub, &headers, None)?;

    match rpc {
        ServerRpcRequest::SetMyStatus {
            status,
            status_note,
        } => {
            let updated = hub
                .db
                .set_own_status(caller.id, status, &status_note)
                .map_err(HttpErr::bad_request)?;
            hub.emit(RemoteStreamEvent::AccountStatusChanged {
                account_id: updated.id,
                username: updated.username.clone(),
                status: updated.status,
                status_note: updated.status_note.clone(),
            });
            Ok(Json(json!({ "account": updated })))
        }
        ServerRpcRequest::ListDirectory => {
            let accounts = hub.db.list_directory().map_err(HttpErr::internal)?;
            Ok(Json(json!({ "accounts": accounts })))
        }
        ServerRpcRequest::ListMyRooms => {
            let rooms = hub
                .db
                .list_rooms_for_account(caller.id)
                .map_err(HttpErr::internal)?;
            Ok(Json(json!({ "rooms": rooms })))
        }
        ServerRpcRequest::CreateRoom { name, member_ids } => {
            let room = hub
                .db
                .create_room(caller.id, &name, &member_ids)
                .map_err(HttpErr::bad_request)?;
            hub.emit_room_changed(room.id);
            Ok(Json(json!({ "room": room })))
        }
        ServerRpcRequest::RenameRoom { room_id, name } => {
            hub.db
                .rename_room(caller.id, room_id, &name)
                .map_err(HttpErr::forbidden)?;
            hub.emit_room_changed(room_id);
            Ok(Json(json!({ "ok": true })))
        }
        ServerRpcRequest::ClearRoomHistory {
            room_id,
            through_message_id,
        } => {
            let cutoff = hub
                .db
                .clear_room_history(caller.id, room_id, through_message_id)
                .map_err(HttpErr::bad_request)?;
            hub.emit_history_cleared(caller.id, room_id, cutoff);
            Ok(Json(
                json!({ "ok": true, "cleared_through_msg_id": cutoff }),
            ))
        }
        ServerRpcRequest::SetRoomGithubRepo {
            room_id,
            github_repo,
        } => {
            let repo = hub
                .db
                .set_room_github_repo(caller.id, room_id, github_repo.as_deref())
                .map_err(HttpErr::forbidden)?;
            hub.emit_room_changed(room_id);
            Ok(Json(json!({ "ok": true, "github_repo": repo })))
        }
        ServerRpcRequest::AddRoomMembers {
            room_id,
            member_ids,
        } => {
            let added = hub
                .db
                .add_room_members(caller.id, room_id, &member_ids)
                .map_err(HttpErr::forbidden)?;
            hub.emit_room_changed(room_id);
            Ok(Json(json!({ "ok": true, "added": added })))
        }
        ServerRpcRequest::RemoveRoomMember {
            room_id,
            account_id,
        } => {
            hub.db
                .remove_room_member(caller.id, room_id, account_id)
                .map_err(HttpErr::forbidden)?;
            hub.emit_room_changed(room_id);
            Ok(Json(json!({ "ok": true })))
        }
        ServerRpcRequest::SendMessage { room_id, content } => {
            let msg = hub
                .db
                .insert_message(room_id, caller.id, &content)
                .map_err(HttpErr::bad_request)?;
            hub.emit(RemoteStreamEvent::MessageCreated {
                room_id,
                message: msg.clone(),
            });
            Ok(Json(json!({ "message": msg })))
        }
        ServerRpcRequest::ReplyToMessage {
            room_id,
            in_reply_to_message_id,
            content,
        } => {
            let (message, inserted) = hub
                .db
                .reply_to_message(room_id, caller.id, in_reply_to_message_id, &content)
                .map_err(HttpErr::bad_request)?;
            if inserted {
                hub.emit(RemoteStreamEvent::MessageCreated {
                    room_id,
                    message: message.clone(),
                });
            }
            Ok(Json(
                json!({ "message": message, "already_replied": !inserted }),
            ))
        }
        ServerRpcRequest::GetMessages {
            room_id,
            after_id,
            before_id,
            limit,
            mark_read,
        } => {
            let msgs = hub
                .db
                .get_messages(room_id, caller.id, after_id, before_id, limit, mark_read)
                .map_err(HttpErr::forbidden)?;
            Ok(Json(json!({ "messages": msgs })))
        }
        ServerRpcRequest::AckRead {
            room_id,
            up_to_msg_id,
        } => {
            hub.db
                .ack_read(caller.id, room_id, up_to_msg_id)
                .map_err(HttpErr::bad_request)?;
            Ok(Json(json!({ "ok": true })))
        }
    }
}

async fn handle_stream(
    State(hub): State<Arc<ServerHub>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, HttpErr> {
    let caller = authenticate(&hub, &headers, query.get("token").map(String::as_str))?;
    let after_msg_id = query
        .get("after_msg_id")
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|&n| n > 0);

    // Subscribe before reading the snapshot so a concurrent clear or rebind
    // is either included there or delivered over the live stream.
    let rx = hub.tx.subscribe();
    let (rooms, missed) = hub
        .db
        .stream_snapshot(caller.id, after_msg_id)
        .map_err(HttpErr::internal)?;

    let initial_evt = RemoteStreamEvent::SyncSnapshot {
        me: caller.to_public(),
        rooms,
        missed_messages: missed,
    };

    let guard = hub.register_stream(caller.id);
    let uid = caller.id;

    let stream = futures_util::stream::unfold(
        (Some(initial_evt), rx, hub, uid, guard),
        |(mut init_opt, mut rx, hub, uid, guard)| async move {
            if let Some(first) = init_opt.take() {
                if let Ok(data) = serde_json::to_string(&first) {
                    return Some((
                        Ok::<Event, Infallible>(Event::default().data(data)),
                        (None, rx, hub, uid, guard),
                    ));
                }
            }

            loop {
                // On lag, reconnect with a fresh snapshot instead of losing state changes.
                let event = rx.recv().await.ok()?;
                if let Some(evt) = hub.event_for_account(event, uid) {
                    if let Ok(data) = serde_json::to_string(&evt) {
                        return Some((
                            Ok(Event::default().data(data)),
                            (None, rx, hub, uid, guard),
                        ));
                    }
                }
            }
        },
    );

    Ok(Sse::new(stream).keep_alive(KeepAlive::default()).into_response())
}

fn authenticate(
    hub: &ServerHub,
    headers: &HeaderMap,
    query_token: Option<&str>,
) -> Result<AccountRecord, HttpErr> {
    let raw = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| query_token.map(str::trim).filter(|s| !s.is_empty()))
        .ok_or_else(|| HttpErr::unauthorized("缺少认证令牌"))?;

    hub.db
        .find_account_by_token(raw)
        .map_err(HttpErr::internal)?
        .ok_or_else(|| HttpErr::unauthorized("令牌无效或已失效"))
}

pub struct HttpErr {
    status: StatusCode,
    msg: String,
}

impl HttpErr {
    pub fn bad_request(m: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            msg: m.into(),
        }
    }
    pub fn unauthorized(m: impl Into<String>) -> Self {
        Self {
            status: StatusCode::UNAUTHORIZED,
            msg: m.into(),
        }
    }
    pub fn forbidden(m: impl Into<String>) -> Self {
        Self {
            status: StatusCode::FORBIDDEN,
            msg: m.into(),
        }
    }
    pub fn internal(m: impl Into<String>) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            msg: m.into(),
        }
    }
}

impl IntoResponse for HttpErr {
    fn into_response(self) -> Response {
        (self.status, Json(json!({ "error": self.msg }))).into_response()
    }
}
