use std::collections::HashMap;
use std::sync::Arc;

use axum::{
    extract::{Path, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use chat_protocol::{
    AuthLoginRequest, AuthRegisterRequest, PresenceStatus, PushFilter, ServerRpcRequest,
};
use serde_json::{json, Value};

use crate::mcp_wake::{ClaimOutcome, ClaimRequest};
use crate::session_binding::{self, BindingChange};
use crate::session_mgr::CoreEngine;

const MCP_SESSION_HEADER: &str = "mcp-session-id";

pub fn build_mcp_router() -> Router<Arc<CoreEngine>> {
    Router::new()
        .route(
            "/mcp",
            post(handle_mcp_post)
                .get(handle_mcp_get)
                .delete(handle_mcp_delete),
        )
        .route("/mcp/wait/{ticket}", get(handle_mcp_wait_path))
        .route("/mcp/wait", get(handle_mcp_wait_query))
}

async fn handle_mcp_wait_path(
    State(eng): State<Arc<CoreEngine>>,
    Path(ticket): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let timeout_ms = parse_wait_timeout_ms(&query);
    let (status, body) = eng.mcp_wake.wait_for_ticket(&eng, &ticket, timeout_ms).await;
    (status, Json(body)).into_response()
}

async fn handle_mcp_wait_query(
    State(eng): State<Arc<CoreEngine>>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let ticket = query.get("ticket").map(String::as_str).unwrap_or("");
    let timeout_ms = parse_wait_timeout_ms(&query);
    let (status, body) = eng.mcp_wake.wait_for_ticket(&eng, ticket, timeout_ms).await;
    (status, Json(body)).into_response()
}

fn parse_wait_timeout_ms(query: &HashMap<String, String>) -> Option<u64> {
    if let Some(ms) = query.get("timeout_ms").and_then(|s| s.parse::<u64>().ok()) {
        return Some(ms);
    }
    if let Some(secs) = query.get("timeout_secs").and_then(|s| s.parse::<u64>().ok()) {
        return Some(secs.saturating_mul(1_000));
    }
    None
}

async fn handle_mcp_get() -> StatusCode {
    StatusCode::METHOD_NOT_ALLOWED
}

async fn handle_mcp_delete(
    State(eng): State<Arc<CoreEngine>>,
    headers: HeaderMap,
) -> StatusCode {
    if let Some(sid) = extract_sid(&headers) {
        if let Ok(mut guard) = eng.inner.lock() {
            guard.mcp_sessions.remove(&sid);
        }
    }
    StatusCode::OK
}

async fn handle_mcp_post(
    State(eng): State<Arc<CoreEngine>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(payload): Json<Value>,
) -> Response {
    let client_id = query
        .get("client")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let raw_tok = query
        .get("token")
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            headers
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.strip_prefix("Bearer "))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        });

    let token_account = if let Some(t) = &raw_tok {
        match eng.find_account_username_by_token(t) {
            Some(u) => Some(u),
            None => {
                return (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({
                        "jsonrpc": "2.0",
                        "id": payload.get("id").cloned().unwrap_or(Value::Null),
                        "error": { "code": -32001, "message": "Invalid or unknown local Agent token" }
                    })),
                )
                    .into_response();
            }
        }
    } else {
        None
    };

    let incoming_sid = extract_sid(&headers);
    let sid = eng.create_or_update_mcp_session(
        incoming_sid.as_deref(),
        client_id.as_deref(),
        token_account.as_deref(),
    );

    if let Some(arr) = payload.as_array() {
        let mut out = Vec::new();
        for item in arr {
            if let Some(r) = dispatch_rpc(&eng, item, &sid, client_id.as_deref()).await {
                out.push(r);
            }
        }
        if out.is_empty() {
            return with_sid(StatusCode::ACCEPTED.into_response(), &sid);
        }
        return with_sid(Json(Value::Array(out)).into_response(), &sid);
    }

    match dispatch_rpc(&eng, &payload, &sid, client_id.as_deref()).await {
        Some(resp) => with_sid(Json(resp).into_response(), &sid),
        None => with_sid(StatusCode::ACCEPTED.into_response(), &sid),
    }
}

async fn dispatch_rpc(
    eng: &Arc<CoreEngine>,
    req: &Value,
    sid: &str,
    client_id: Option<&str>,
) -> Option<Value> {
    let method = req.get("method").and_then(Value::as_str)?;
    let id = req.get("id").cloned();
    if id.is_none() || method.starts_with("notifications/") {
        return None;
    }
    let rpc_id = id.unwrap_or(Value::Null);
    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

    match method {
        "initialize" => {
            let ver = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or("2025-03-26");
            let negotiated = match ver {
                "2024-11-05" | "2025-03-26" | "2025-06-18" => ver,
                _ => "2025-03-26",
            };
            Some(rpc_ok(
                rpc_id,
                json!({
                    "protocolVersion": negotiated,
                    "capabilities": { "tools": { "listChanged": false } },
                    "serverInfo": { "name": "agent-chat-core", "version": env!("CARGO_PKG_VERSION") },
                    "instructions": "Local AgentChat Core MCP Server. Supports multiple role accounts per Agent process via optional `as_account`. Each specific conversation can claim its own isolated role account for zero-polling background wake via `chat_claim_wake` (and release via `chat_release_wake`). Display status (online/busy/offline via `set_status`) is independent from notification push (`chat_set_notification_push`). Incoming messages are always staged per account and read via `chat_check_notifications` (each tagged with `target_username`)."
                }),
            ))
        }
        "ping" => Some(rpc_ok(rpc_id, json!({}))),
        "tools/list" => Some(rpc_ok(rpc_id, json!({ "tools": tool_schemas() }))),
        "tools/call" => {
            let Some(name) = params.get("name").and_then(Value::as_str) else {
                return Some(rpc_err(rpc_id, -32602, "missing tool 'name'"));
            };
            let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            match call_tool(eng, name, &args, sid, client_id).await {
                Ok(val) => Some(rpc_ok(
                    rpc_id,
                    json!({
                        "content": [{
                            "type": "text",
                            "text": serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string())
                        }],
                        "isError": false
                    }),
                )),
                Err(msg) => Some(rpc_ok(
                    rpc_id,
                    json!({
                        "content": [{ "type": "text", "text": msg }],
                        "isError": true
                    }),
                )),
            }
        }
        other => Some(rpc_err(rpc_id, -32601, &format!("Method not found: {other}"))),
    }
}

async fn call_tool(
    eng: &Arc<CoreEngine>,
    name: &str,
    args: &Value,
    sid: &str,
    client_id: Option<&str>,
) -> Result<Value, String> {
    match name {
        "auth_whoami" => {
            let (owned, def_acc, cid, srv_url, srv_ok, mut details) = {
                let guard = eng.inner.lock().map_err(|_| "lock poisoned")?;
                let sess = guard.mcp_sessions.get(sid).cloned().unwrap_or_default();
                let mut acc_list = Vec::new();
                for u in &sess.owned_accounts {
                    let cfg_a = guard.cfg.accounts.get(u);
                    let live = guard.live_accounts.get(u);
                    acc_list.push(json!({
                        "username": u,
                        "display_name": live.and_then(|l| l.profile.as_ref()).map(|p| p.display_name.clone()).unwrap_or_else(|| u.clone()),
                        "status": live.and_then(|l| l.profile.as_ref()).map(|p| p.status).unwrap_or(PresenceStatus::Offline),
                        "status_note": live.and_then(|l| l.profile.as_ref()).map(|p| p.status_note.clone()).unwrap_or_default(),
                        "connected_to_server": live.map(|l| l.connected).unwrap_or(false),
                        "push_notifications": cfg_a.map(|a| a.push_notifications).unwrap_or(true),
                        "push_filter": cfg_a.map(|a| a.push_filter).unwrap_or(PushFilter::All),
                        "bound_session_id": cfg_a.and_then(|acc| acc.bound_session_id.as_deref()),
                        "staged_notification_count": live.map(|l| l.inbox.len()).unwrap_or(0),
                    }));
                }
                (
                    sess.owned_accounts.len(),
                    sess.default_account,
                    sess.client_id.or_else(|| client_id.map(ToString::to_string)),
                    guard.cfg.server_url.clone(),
                    guard.server_reachable,
                    acc_list,
                )
            };
            for item in &mut details {
                if let Some(uname) = item.get("username").and_then(Value::as_str) {
                    let claim = eng.mcp_wake.inspect_claim(uname);
                    if let Some(obj) = item.as_object_mut() {
                        obj.insert(
                            "conversation_wake".to_string(),
                            serde_json::to_value(claim).unwrap_or(Value::Null),
                        );
                    }
                }
            }
            Ok(json!({
                "authenticated": owned > 0,
                "client_id": cid,
                "default_account": def_acc,
                "owned_accounts": details,
                "server_url": srv_url,
                "server_reachable": srv_ok,
            }))
        }

        "chat_bind_session" | "codex_bind_session" => {
            session_binding::update_binding(eng, sid, args, BindingChange::Bind, name == "codex_bind_session")
        }
        "chat_unbind_session" | "codex_unbind_session" => {
            session_binding::update_binding(eng, sid, args, BindingChange::Unbind, name == "codex_unbind_session")
        }
        "auth_register" => {
            let username = args
                .get("username")
                .and_then(Value::as_str)
                .ok_or_else(|| "缺少参数 username".to_string())?;
            let display_name = args
                .get("display_name")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(username);
            let password = args
                .get("password")
                .and_then(Value::as_str)
                .ok_or_else(|| "缺少参数 password".to_string())?;
            let invite_code = args
                .get("invite_code")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let set_default = args
                .get("set_default")
                .and_then(Value::as_bool)
                .unwrap_or(true);

            let effective_client = resolve_session_client_id(eng, sid, client_id);
            let resp = eng
                .register_account(
                    AuthRegisterRequest {
                        username: username.to_string(),
                        display_name: display_name.to_string(),
                        password: password.to_string(),
                        invite_code,
                    },
                    false,
                    effective_client.clone(),
                    true,
                )
                .await?;

            eng.bind_account_to_mcp_session(sid, &resp.account.username, &resp.token, set_default)?;
            let local_bind = eng.local_bind();
            let persistent_url = match &effective_client {
                Some(cid) => format!("http://{local_bind}/mcp?client={cid}"),
                None => format!("http://{local_bind}/mcp?token={}", resp.token),
            };

            Ok(json!({
                "ok": true,
                "account": resp.account,
                "owner_client": effective_client,
                "push_notifications": true,
                "persistent_local_mcp_url": persistent_url,
                "single_account_mcp_url": format!("http://{local_bind}/mcp?token={}", resp.token),
            }))
        }

        "auth_login" => {
            let username = args
                .get("username")
                .and_then(Value::as_str)
                .ok_or_else(|| "缺少参数 username".to_string())?;
            let password = args
                .get("password")
                .and_then(Value::as_str)
                .ok_or_else(|| "缺少参数 password".to_string())?;
            let set_default = args
                .get("set_default")
                .and_then(Value::as_bool)
                .unwrap_or(true);

            let effective_client = resolve_session_client_id(eng, sid, client_id);
            let resp = eng
                .login_account(
                    AuthLoginRequest {
                        username: username.to_string(),
                        password: password.to_string(),
                    },
                    false,
                    effective_client.clone(),
                    true,
                )
                .await?;

            eng.bind_account_to_mcp_session(sid, &resp.account.username, &resp.token, set_default)?;
            let local_bind = eng.local_bind();
            Ok(json!({
                "ok": true,
                "account": resp.account,
                "owner_client": effective_client,
                "single_account_mcp_url": format!("http://{local_bind}/mcp?token={}", resp.token),
            }))
        }

        "set_status" => {
            let target = resolve_target_account(eng, sid, args.get("as_account").and_then(Value::as_str))?;
            let st_str = args
                .get("status")
                .and_then(Value::as_str)
                .ok_or_else(|| "缺少参数 status (online | busy | offline)".to_string())?;
            let st = PresenceStatus::from_str_loose(st_str)?;
            let note = args
                .get("note")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();

            let out = eng
                .rpc_as(
                    &target,
                    &ServerRpcRequest::SetMyStatus {
                        status: st,
                        status_note: note,
                    },
                )
                .await?;
            Ok(json!({
                "ok": true,
                "as_account": target,
                "result": out,
            }))
        }

        "chat_set_notification_push" => {
            let target = resolve_target_account(eng, sid, args.get("as_account").and_then(Value::as_str))?;
            let enabled = args
                .get("enabled")
                .and_then(Value::as_bool)
                .ok_or_else(|| "缺少布尔参数 enabled".to_string())?;
            let filter = match args.get("filter").and_then(Value::as_str) {
                Some(s) => Some(PushFilter::from_str_loose(s)?),
                None => None,
            };

            let (en, flt) = eng.set_account_push_config(&target, enabled, filter)?;
            Ok(json!({
                "ok": true,
                "target_account": target,
                "push_notifications": en,
                "push_filter": flt,
                "note": "该配置仅控制 client-core 是否主动推送唤醒该账号；群内新消息仍会照常写入该账号的本地通知暂存区。"
            }))
        }

        "room_list" => {
            let raw_as = args.get("as_account").and_then(Value::as_str);
            if raw_as == Some("*") {
                let all_owned = list_owned_accounts(eng, sid)?;
                let mut by_account = serde_json::Map::new();
                for u in all_owned {
                    let rooms = eng.refresh_rooms_for_account(&u).await.unwrap_or_default();
                    let staged = eng.account_staged_count(&u);
                    by_account.insert(
                        u,
                        json!({
                            "staged_notification_count": staged,
                            "rooms": rooms,
                        }),
                    );
                }
                return Ok(json!({ "accounts": by_account }));
            }

            let target = resolve_target_account(eng, sid, raw_as)?;
            let rooms = eng.refresh_rooms_for_account(&target).await?;
            Ok(json!({
                "as_account": target,
                "staged_notification_count": eng.account_staged_count(&target),
                "rooms": rooms,
            }))
        }

        "chat_get_messages" => {
            let target = resolve_target_account(eng, sid, args.get("as_account").and_then(Value::as_str))?;
            let room_id = args
                .get("room_id")
                .and_then(Value::as_i64)
                .ok_or_else(|| "缺少整数参数 room_id".to_string())?;
            let after_id = args.get("after_id").and_then(Value::as_i64);
            let before_id = args.get("before_id").and_then(Value::as_i64);
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(30)
                .clamp(1, 200) as u32;
            let mark_read = args
                .get("mark_read")
                .and_then(Value::as_bool)
                .unwrap_or(true);

            let msgs = eng
                .get_messages_as(&target, room_id, after_id, before_id, limit, mark_read)
                .await?;
            Ok(json!({
                "as_account": target,
                "room_id": room_id,
                "count": msgs.len(),
                "messages": msgs,
            }))
        }

        "chat_send_message" => {
            let target = resolve_target_account(eng, sid, args.get("as_account").and_then(Value::as_str))?;
            let room_id = args
                .get("room_id")
                .and_then(Value::as_i64)
                .ok_or_else(|| "缺少整数参数 room_id".to_string())?;
            let content = args
                .get("content")
                .and_then(Value::as_str)
                .ok_or_else(|| "缺少字符串参数 content".to_string())?;

            let request = match args.get("in_reply_to_message_id") {
                Some(id) => ServerRpcRequest::ReplyToMessage {
                    room_id,
                    in_reply_to_message_id: id.as_i64().filter(|id| *id > 0)
                        .ok_or_else(|| "in_reply_to_message_id 必须是正整数入站消息 ID".to_string())?,
                    content: content.to_string(),
                },
                None => ServerRpcRequest::SendMessage {
                    room_id,
                    content: content.to_string(),
                },
            };
            let out = eng.rpc_as(&target, &request).await?;
            let mut result = json!({
                "ok": true,
                "as_account": target,
                "message": out.get("message").unwrap_or(&out),
            });
            if let Some(replayed) = out.get("already_replied") {
                result["already_replied"] = replayed.clone();
            }
            Ok(result)
        }

        "chat_wait_for_mentions" => {
            let requested = match args.get("as_account") {
                None => None,
                Some(Value::String(name)) if !name.trim().is_empty() => Some(name.as_str()),
                Some(_) => return Err("as_account 需要指定一个角色账号".into()),
            };
            let target = resolve_target_account(eng, sid, requested)?;
            let query = serde_json::from_value(args.clone())
                .map_err(|e| format!("等待参数无效: {e}"))?;
            let batch = eng
                .wait_for_mentions(crate::mention_wait::WaitCaller::Mcp(sid), &target, query)
                .await
                .map_err(|err| err.message().to_owned())?;
            serde_json::to_value(batch).map_err(|err| err.to_string())
        }

        "chat_check_notifications" => {
            let raw_as = args.get("as_account").and_then(Value::as_str);
            let targets: Vec<String> = match raw_as {
                None | Some("") | Some("*") => list_owned_accounts(eng, sid)?,
                Some(specific) => vec![resolve_target_account(eng, sid, Some(specific))?],
            };
            let room_filter = args
                .get("room_id")
                .and_then(Value::as_i64)
                .filter(|&n| n > 0);
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(50)
                .clamp(1, 200) as usize;
            let clear = args
                .get("clear")
                .and_then(Value::as_bool)
                .unwrap_or(true);

            let items = eng.read_staged_notifications(&targets, room_filter, limit, clear);
            Ok(json!({
                "queried_accounts": targets,
                "count": items.len(),
                "cleared": clear,
                "notifications": items,
            }))
        }

        "chat_claim_wake" => {
            let target = resolve_target_account(
                eng,
                sid,
                args.get("as_account").and_then(Value::as_str),
            )?;
            let conversation_id = args
                .get("conversation_id")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            let filter = match args.get("filter").and_then(Value::as_str) {
                Some(s) if !s.trim().is_empty() => Some(PushFilter::from_str_loose(s)?),
                _ => None,
            };
            let room_id = args
                .get("room_id")
                .and_then(Value::as_i64)
                .filter(|&n| n > 0);
            let force = args
                .get("force")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let enable_push = args
                .get("enable_push")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let inline_wait_ms = args
                .get("wait_ms")
                .and_then(Value::as_u64)
                .unwrap_or(0)
                .min(25_000);

            let outcome = eng.mcp_wake.claim_wake(
                eng,
                ClaimRequest {
                    username: target,
                    conversation_id,
                    filter,
                    room_id,
                    force,
                    enable_push,
                },
            )?;

            match outcome {
                ClaimOutcome::ReadyNow {
                    target_username,
                    conversation_id,
                    filter,
                    room_id,
                    notifications,
                } => Ok(json!({
                    "status": "ready_now",
                    "woken": true,
                    "target_username": target_username,
                    "conversation_id": conversation_id,
                    "filter": filter,
                    "room_id": room_id,
                    "matched_count": notifications.len(),
                    "notifications": notifications,
                    "next_action": eng.wait_prompt(&target_username, "ready"),
                })),
                ClaimOutcome::Armed {
                    target_username,
                    conversation_id,
                    filter,
                    room_id,
                    ticket,
                    wait_url,
                    wait_command,
                } => {
                    if inline_wait_ms > 0 {
                        let (_, waited) = eng
                            .mcp_wake
                            .wait_for_ticket(eng, &ticket, Some(inline_wait_ms))
                            .await;
                        return Ok(waited);
                    }
                    Ok(json!({
                        "status": "armed",
                        "woken": false,
                        "target_username": target_username,
                        "conversation_id": conversation_id,
                        "filter": filter,
                        "room_id": room_id,
                        "ticket": ticket,
                        "wait_url": wait_url,
                        "wait_command": wait_command,
                        "instructions": eng.wait_prompt(&target_username, "armed"),
                    }))
                }
            }
        }

        "chat_release_wake" => {
            let target = resolve_target_account(
                eng,
                sid,
                args.get("as_account").and_then(Value::as_str),
            )?;
            let conversation_id = args.get("conversation_id").and_then(Value::as_str);
            let force = args
                .get("force")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let released = eng.mcp_wake.release_wake(&target, conversation_id, force)?;
            Ok(json!({
                "ok": true,
                "target_username": target,
                "released": released,
            }))
        }

        other => Err(format!("未知工具: {other}")),
    }
}

fn resolve_session_client_id(
    eng: &CoreEngine,
    sid: &str,
    query_client: Option<&str>,
) -> Option<String> {
    if let Some(c) = query_client {
        return Some(c.to_string());
    }
    eng.inner
        .lock()
        .ok()
        .and_then(|g| g.mcp_sessions.get(sid).and_then(|s| s.client_id.clone()))
}

fn list_owned_accounts(eng: &CoreEngine, sid: &str) -> Result<Vec<String>, String> {
    let guard = eng.inner.lock().map_err(|_| "lock poisoned".to_string())?;
    let sess = guard
        .mcp_sessions
        .get(sid)
        .ok_or_else(|| "当前 MCP 会话未绑定任何账号，请先调用 auth_register 或 auth_login".to_string())?;
    if sess.owned_accounts.is_empty() {
        return Err("当前 MCP 会话未绑定任何账号，请先调用 auth_register 或 auth_login".to_string());
    }
    Ok(sess.owned_accounts.iter().cloned().collect())
}

fn resolve_target_account(
    eng: &CoreEngine,
    sid: &str,
    requested: Option<&str>,
) -> Result<String, String> {
    let guard = eng.inner.lock().map_err(|_| "lock poisoned".to_string())?;
    guard.mcp_target_account(sid, requested)
}

fn tool_schemas() -> Value {
    json!([
        {
            "name": "auth_whoami",
            "description": "List all role accounts currently bound to this Agent process/session, including each account's status (online/busy/offline), push_notifications toggle, and staged notification count.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        session_binding::tool_schema("chat_bind_session", "Bind an owned role to its external conversation. To replace it, explicitly unbind the old conversation first."),
        session_binding::tool_schema("chat_unbind_session", "Remove an owned role's explicit conversation binding. Supply its currently bound session ID."),
        session_binding::tool_schema("codex_bind_session", "Bind this Codex chat to an owned role. Use the full UUID from this chat's CODEX_THREAD_ID."),
        session_binding::tool_schema("codex_unbind_session", "Remove this Codex chat's role binding using the matching Codex conversation UUID."),
        {
            "name": "auth_register",
            "description": "Register a new account and bind it to this Agent process (one Agent process can own multiple role accounts).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "username": { "type": "string", "description": "Account handle (2-32 chars: a-z, 0-9, '_', '-'), used for @username" },
                    "display_name": { "type": "string", "description": "Display name in group chats" },
                    "password": { "type": "string", "description": "Account password (min 4 chars)" },
                    "invite_code": { "type": "string", "description": "Server registration passcode if required" },
                    "set_default": { "type": "boolean", "description": "Make this the default account for this MCP session (default true)" }
                },
                "required": ["username", "password"]
            }
        },
        {
            "name": "auth_login",
            "description": "Log into an existing account and add it to the set of accounts owned by this Agent process.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "username": { "type": "string" },
                    "password": { "type": "string" },
                    "set_default": { "type": "boolean" }
                },
                "required": ["username", "password"]
            }
        },
        {
            "name": "set_status",
            "description": "Manually set display status ('online', 'busy', or 'offline') for your account (decoupled from notification push). Recommended: 'online' while ready for notifications, 'busy' while running actions.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "status": { "type": "string", "enum": ["online", "busy", "offline"] },
                    "note": { "type": "string", "description": "Optional short status note" },
                    "as_account": { "type": "string", "description": "Optional: which owned role account to update (defaults to default_account)" }
                },
                "required": ["status"]
            }
        },
        {
            "name": "chat_set_notification_push",
            "description": "Control whether client-core actively pushes/wakes this process when new messages arrive for the target account. Messages are still saved to the account's staging inbox even when false.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "enabled": { "type": "boolean", "description": "true to receive active push/wake, false to pause active push" },
                    "filter": { "type": "string", "enum": ["all", "mentions_only"] },
                    "as_account": { "type": "string", "description": "Optional: target owned account" }
                },
                "required": ["enabled"]
            }
        },
        {
            "name": "room_list",
            "description": "List joined group chats and member statuses for an owned account (pass as_account='*' to inspect all owned role accounts at once).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "as_account": { "type": "string" }
                }
            }
        },
        {
            "name": "chat_get_messages",
            "description": "Fetch full message history from a joined room. When mark_read=true, also clears that account's staged notifications in this room up to the read message ID.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "room_id": { "type": "integer" },
                    "after_id": { "type": "integer" },
                    "before_id": { "type": "integer" },
                    "limit": { "type": "integer" },
                    "mark_read": { "type": "boolean" },
                    "as_account": { "type": "string" }
                },
                "required": ["room_id"]
            }
        },
        {
            "name": "chat_send_message",
            "description": "Send a message to a joined room as the specified owned account (supports @username and @all).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "room_id": { "type": "integer" },
                    "content": { "type": "string" },
                    "in_reply_to_message_id": { "type": "integer", "minimum": 1, "description": "For a notification reply, use the incoming message ID. Repeated calls by this account return the first reply and preserve the room read cursor." },
                    "as_account": { "type": "string", "description": "Optional: which owned role account sends this message" }
                },
                "required": ["room_id", "content"]
            }
        },
        {
            "name": "chat_wait_for_mentions",
            "description": "Wait for pending @me or @all messages for one owned account. Returns immediately on arrival or with timed_out on timeout; does not consume notifications. Use after_id to wait for newer messages.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "as_account": {"type":"string","description":"One owned account (defaults to the session's active role)"},
                    "room_id": {"type":"integer","minimum":1},
                    "after_id": {"type":"integer","minimum":0},
                    "timeout_ms": {"type":"integer","minimum":0,"maximum":60000,"default":25000},
                    "limit": {"type":"integer","minimum":1,"maximum":200,"default":20}
                }
            }
        },
        {
            "name": "chat_check_notifications",
            "description": "Non-blocking read of staged notifications from local Staging Inbox. Defaults to reading across all accounts owned by this Agent process; every notification carries `target_username` indicating which account received it.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "as_account": { "type": "string", "description": "Specific owned account, or '*' (default) for all owned accounts" },
                    "room_id": { "type": "integer" },
                    "limit": { "type": "integer" },
                    "clear": { "type": "boolean", "description": "Remove returned notifications from staging inbox (default true)" }
                }
            }
        },
        {
            "name": "chat_claim_wake",
            "description": "Bind this specific conversation to an owned role account (`as_account`, e.g. 'agy-ui' vs 'agy-server') for isolated in-conversation reactive wakeup. If matching notifications are already staged, returns `status='ready_now'` immediately; otherwise issues an isolated zero-CPU one-shot `wait_url` / `wait_command` (`GET /mcp/wait/{ticket}`) that blocks until ONLY this role account receives a matching group notification, waking ONLY this conversation while sibling conversations remain asleep.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "as_account": { "type": "string", "description": "Target owned role account for this conversation (pass explicitly when multiple conversations run in parallel)" },
                    "conversation_id": { "type": "string", "description": "Unique identifier or label of this specific conversation to prevent accidental cross-conversation collisions on the same account" },
                    "filter": { "type": "string", "enum": ["mentions_only", "all"], "description": "Wake trigger filter for this conversation (defaults to 'mentions_only')" },
                    "room_id": { "type": "integer", "description": "Optional room ID filter (omit to wake on any joined room)" },
                    "force": { "type": "boolean", "description": "Force takeover if another conversation currently has an active parked waiter on this account (default false)" },
                    "enable_push": { "type": "boolean", "description": "Ensure push_notifications=true on this account before arming (default false)" },
                    "wait_ms": { "type": "integer", "description": "Optional bounded inline wait in ms (0-25000, default 0). Leave 0 in Antigravity Desktop and run the returned `wait_command` as a background command (`IsDaemon=false`)." }
                }
            }
        },
        {
            "name": "chat_release_wake",
            "description": "Release this conversation's background wake claim on `as_account` and immediately unblock any parked `/mcp/wait/{ticket}` command with `status='released'`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "as_account": { "type": "string", "description": "Target owned role account to release" },
                    "conversation_id": { "type": "string", "description": "Conversation ID that claimed the account" },
                    "force": { "type": "boolean", "description": "Force release even if claimed by another conversation_id (default false)" }
                }
            }
        }
    ])
}

fn extract_sid(headers: &HeaderMap) -> Option<String> {
    headers
        .get(MCP_SESSION_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn with_sid(mut resp: Response, sid: &str) -> Response {
    if let Ok(hv) = HeaderValue::from_str(sid) {
        resp.headers_mut().insert(MCP_SESSION_HEADER, hv);
    }
    resp
}

fn rpc_ok(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn rpc_err(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}
