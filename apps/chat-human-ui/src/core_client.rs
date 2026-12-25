use std::collections::{HashMap, VecDeque};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chat_protocol::{
    http_client::HttpClient, AccountPublic, ChatMessage, LocalRuntimeInfo, LocalStateResponse,
    LocalUiEvent, PresenceStatus, ServerInfoResponse,
};
use eframe::egui;
use http::Method;
use serde_json::{json, Value};
use tokio::sync::mpsc;

#[derive(Debug, Default, Clone)]
pub struct SharedUiData {
    pub testing_connection: bool,
    pub failed_address: Option<String>,
    pub connection_result: Option<(String, ServerInfoResponse)>,
    pub core_connected: bool,
    pub core_bind: String,
    pub state: Option<LocalStateResponse>,
    pub directory: Vec<AccountPublic>,
    pub room_messages: HashMap<i64, Vec<ChatMessage>>,
    pub(crate) loaded_room_id: Option<i64>,
    pub first_unread: HashMap<i64, i64>,
    pub unsent: Vec<(String, (i64, i64), String)>,
    pub shutdown_failed: bool,
    pub active_room_id: Option<i64>,
    pub(crate) errors: UiErrors,
    pub last_created_mcp_url: Option<String>,
    pub core_shutdown_done: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ErrorSource {
    Core,
    Sync,
    Action(&'static str),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct UiError {
    source: ErrorSource,
    pub message: String,
}

impl UiError {
    pub fn title(&self) -> &'static str {
        match self.source {
            ErrorSource::Core => "无法连接本机 Core",
            ErrorSource::Sync => "聊天同步失败",
            ErrorSource::Action(title) => title,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct UiErrors {
    pending: VecDeque<UiError>,
    core_failed: bool,
    sync_failed: bool,
}

impl UiErrors {
    pub fn current(&self) -> Option<&UiError> {
        self.pending.front()
    }

    pub fn dismiss(&mut self, shown: &UiError) {
        if self.current() == Some(shown) {
            self.pending.pop_front();
        }
    }

    // Retries for an outage stay quiet after dismissal until that service recovers.
    // A successful background refresh must never erase a failed user action.
    fn record(&mut self, source: ErrorSource, result: Result<(), String>) {
        let failed = match source {
            ErrorSource::Core => Some(&mut self.core_failed),
            ErrorSource::Sync => Some(&mut self.sync_failed),
            ErrorSource::Action(_) => None,
        };
        if let Some(failed) = failed {
            if *failed == result.is_err() {
                return;
            }
            *failed = result.is_err();
            if !*failed {
                self.pending.retain(|e| e.source != source);
            }
        }
        if let Err(message) = result {
            let error = UiError {
                source,
                message: display_error(message),
            };
            if !self.pending.contains(&error) {
                self.pending.push_back(error);
            }
        }
    }
}

fn display_error(mut message: String) -> String {
    // The HTTP decoder includes the response body, which may contain credentials.
    if let Some(start) = message.find(" (raw: ") {
        message.truncate(start);
    }
    message
}

#[derive(Debug)]
pub enum UiCommand {
    RefreshAll,
    SetServerUrl(String),
    TestServerUrl(String),
    Login {
        server_url: Option<String>,
        username: String,
        password: String,
    },
    Register {
        server_url: Option<String>,
        username: String,
        display_name: String,
        password: String,
        invite_code: String,
        login_in_ui: bool,
        owner_client: Option<String>,
    },
    Logout,
    SetMyStatus {
        status: PresenceStatus,
        note: String,
    },
    FetchDirectory,
    SelectRoom(i64),
    RefreshOpenRoom(i64),
    CreateRoom {
        name: String,
        member_ids: Vec<i64>,
    },
    RenameRoom {
        room_id: i64,
        name: String,
    },
    ClearRoomHistory {
        server_url: String,
        account_id: i64,
        room_id: i64,
        through_message_id: i64,
    },
    SetRoomGithubRepo {
        server_url: String,
        account_id: i64,
        room_id: i64,
        github_repo: Option<String>,
    },
    AddMembers {
        room_id: i64,
        member_ids: Vec<i64>,
    },
    RemoveMember {
        room_id: i64,
        account_id: i64,
    },
    SendMessage {
        server_url: String,
        account_id: i64,
        room_id: i64,
        content: String,
    },
    UpdateAccountPush {
        username: String,
        enabled: bool,
        filter: String,
    },
    UpdateClientWake {
        client_id: String,
        plugin_id: String,
        workdir: String,
        wake_program: String,
        wake_args: Vec<String>,
    },
    PluginAction {
        request: Value,
        reply: tokio::sync::oneshot::Sender<Result<Value, String>>,
    },
    ShutdownCoreAndExit,
}

impl UiCommand {
    fn error_source(&self) -> ErrorSource {
        ErrorSource::Action(match self {
            Self::RefreshAll | Self::RefreshOpenRoom(_) => return ErrorSource::Sync,
            Self::TestServerUrl(_) | Self::SetServerUrl(_) => "连接服务器失败",
            Self::Login { .. } => "登录时遇到问题",
            Self::Register { .. } => "注册时遇到问题",
            Self::Logout => "退出账号时遇到问题",
            Self::SetMyStatus { .. } => "更新状态时遇到问题",
            Self::FetchDirectory => "加载账号列表失败",
            Self::SelectRoom(_) => "加载聊天记录失败",
            Self::SendMessage { .. } => "消息发送未确认",
            Self::ClearRoomHistory { .. } => "清空聊天记录时遇到问题",
            Self::SetRoomGithubRepo { .. } => "更新 GitHub 仓库时遇到问题",
            Self::CreateRoom { .. }
            | Self::RenameRoom { .. }
            | Self::AddMembers { .. }
            | Self::RemoveMember { .. } => "更新群聊时遇到问题",
            Self::UpdateAccountPush { .. } | Self::UpdateClientWake { .. } => {
                "保存通知设置时遇到问题"
            }
            Self::PluginAction { .. } => "刷新本机插件状态失败",
            Self::ShutdownCoreAndExit => "停止本机 Core 失败",
        })
    }
}

pub struct CoreBridge {
    pub shared: Arc<Mutex<SharedUiData>>,
    pub(crate) worker: Option<tokio::runtime::Handle>,
    tx: mpsc::UnboundedSender<UiCommand>,
}

impl CoreBridge {
    #[cfg(test)]
    pub fn disconnected() -> Self {
        Self::test_channel().0
    }

    #[cfg(test)]
    pub fn test_channel() -> (Self, mpsc::UnboundedReceiver<UiCommand>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (
            Self {
                shared: Arc::default(),
                worker: None,
                tx,
            },
            rx,
        )
    }

    pub fn start(egui_ctx: egui::Context) -> Self {
        let shared = Arc::new(Mutex::new(SharedUiData::default()));
        let (tx, rx) = mpsc::unbounded_channel();

        let shared_bg = Arc::clone(&shared);
        let tx_bg = tx.clone();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("failed to start UI background tokio runtime");
        let worker = Some(rt.handle().clone());
        std::thread::spawn(move || {
            rt.block_on(run_bridge_loop(shared_bg, rx, tx_bg, egui_ctx));
        });

        Self { shared, worker, tx }
    }

    pub fn send(&self, cmd: UiCommand) {
        let Err(mpsc::error::SendError(cmd)) = self.tx.send(cmd) else {
            return;
        };
        if let Ok(mut g) = self.shared.lock() {
            let source = cmd.error_source();
            match cmd {
                UiCommand::SendMessage {
                    server_url,
                    account_id,
                    room_id,
                    content,
                } => {
                    g.unsent.push((server_url, (account_id, room_id), content));
                }
                UiCommand::ShutdownCoreAndExit => g.shutdown_failed = true,
                // The plugin manager displays a closed reply channel itself.
                UiCommand::PluginAction { .. } => return,
                _ => {}
            }
            g.errors
                .record(source, Err("本机请求通道已关闭，请重新打开客户端。".into()));
        }
    }
}

pub(crate) fn default_data_dir() -> PathBuf {
    if let Ok(custom) = env::var("AGENT_CHAT_HOME") {
        if !custom.trim().is_empty() {
            return PathBuf::from(custom.trim());
        }
    }
    let home = env::var("USERPROFILE")
        .or_else(|_| env::var("HOME"))
        .unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home).join(".agent-chat")
}

fn read_runtime_info(data_dir: &Path) -> Option<LocalRuntimeInfo> {
    let raw = fs::read_to_string(data_dir.join("core.runtime.json")).ok()?;
    serde_json::from_str(&raw).ok()
}

fn try_autospawn_core_process(data_dir: &Path) -> Result<(), String> {
    let current_exe = env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
    let exe_dir = current_exe
        .parent()
        .ok_or_else(|| "cannot resolve executable directory".to_string())?;

    let bin_name = if cfg!(windows) {
        "chat-client-core.exe"
    } else {
        "chat-client-core"
    };
    let candidate = exe_dir.join(bin_name);
    if !candidate.exists() {
        return Err(format!(
            "未找到同目录后台核心程序 {:?}，请先编译或手动启动 chat-client-core",
            candidate
        ));
    }

    let mut cmd = Command::new(&candidate);
    cmd.arg("--data-dir").arg(data_dir);

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    cmd.spawn()
        .map_err(|e| format!("启动 chat-client-core 失败: {e}"))?;
    Ok(())
}

fn is_local_loopback_server(url: &str) -> bool {
    let u = url.trim().trim_end_matches('/').to_ascii_lowercase();
    u == "http://127.0.0.1:8080" || u == "http://localhost:8080"
}

async fn try_autospawn_local_server_if_needed(http: &HttpClient, server_url: &str) -> bool {
    if !is_local_loopback_server(server_url) {
        return false;
    }
    let probe = format!("{}/v1/server-info", server_url.trim().trim_end_matches('/'));
    if tokio::time::timeout(
        Duration::from_millis(700),
        http.get_json::<Value>(&probe, &[]),
    )
    .await
    .is_ok_and(|r| r.is_ok())
    {
        return false;
    }

    let Ok(current_exe) = env::current_exe() else {
        return false;
    };
    let Some(exe_dir) = current_exe.parent() else {
        return false;
    };
    let bin_name = if cfg!(windows) {
        "chat-server.exe"
    } else {
        "chat-server"
    };
    let candidate = exe_dir.join(bin_name);
    if !candidate.exists() {
        return false;
    }

    let mut cmd = Command::new(&candidate);
    cmd.current_dir(exe_dir);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    if cmd.spawn().is_err() {
        return false;
    }

    for _ in 0..15 {
        tokio::time::sleep(Duration::from_millis(150)).await;
        if tokio::time::timeout(
            Duration::from_millis(600),
            http.get_json::<Value>(&probe, &[]),
        )
        .await
        .is_ok_and(|r| r.is_ok())
        {
            return true;
        }
    }
    false
}

async fn ensure_core_connection(
    http: &HttpClient,
    data_dir: &Path,
) -> Result<LocalRuntimeInfo, String> {
    if let Some(info) = read_runtime_info(data_dir) {
        let ping_url = format!("http://{}/local/ping", info.local_bind);
        if http.get_json::<Value>(&ping_url, &[]).await.is_ok() {
            return Ok(info);
        }
    }

    try_autospawn_core_process(data_dir)?;

    for _ in 0..25 {
        tokio::time::sleep(Duration::from_millis(200)).await;
        if let Some(info) = read_runtime_info(data_dir) {
            let ping_url = format!("http://{}/local/ping", info.local_bind);
            if http.get_json::<Value>(&ping_url, &[]).await.is_ok() {
                return Ok(info);
            }
        }
    }

    Err("等待本地后台服务 chat-client-core 就绪超时".to_string())
}

async fn run_bridge_loop(
    shared: Arc<Mutex<SharedUiData>>,
    mut rx: mpsc::UnboundedReceiver<UiCommand>,
    tx_self: mpsc::UnboundedSender<UiCommand>,
    egui_ctx: egui::Context,
) {
    let http = HttpClient::new();
    let data_dir = default_data_dir();

    let initial_rt = loop {
        match ensure_core_connection(&http, &data_dir).await {
            Ok(rt) => {
                if let Ok(mut g) = shared.lock() {
                    g.core_connected = true;
                    g.core_bind = rt.local_bind.clone();
                    g.errors.record(ErrorSource::Core, Ok(()));
                }
                egui_ctx.request_repaint();
                break rt;
            }
            Err(e) => {
                if let Ok(mut g) = shared.lock() {
                    g.core_connected = false;
                    g.errors.record(ErrorSource::Core, Err(e));
                }
                egui_ctx.request_repaint();
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
    };

    let runtime_holder = Arc::new(Mutex::new(initial_rt.clone()));

    // Spawn local SSE listener with automatic Core respawn & secret reload if Core restarts.
    {
        let shared_sse = Arc::clone(&shared);
        let rt_sse = Arc::clone(&runtime_holder);
        let data_dir_sse = data_dir.clone();
        let ctx_sse = egui_ctx.clone();
        let tx_sse = tx_self.clone();
        tokio::spawn(async move {
            let sse_http = HttpClient::new();
            loop {
                let (bind, secret) = {
                    let g = rt_sse.lock().expect("runtime mutex poisoned");
                    (g.local_bind.clone(), g.local_secret.clone())
                };
                let url = format!("http://{bind}/local/events?secret={secret}");
                let _ = sse_http
                    .subscribe_sse(&url, &[], |data| {
                        if let Ok(evt) = serde_json::from_str::<LocalUiEvent>(&data) {
                            match evt {
                                LocalUiEvent::StateChanged => {
                                    let _ = tx_sse.send(UiCommand::RefreshAll);
                                }
                                LocalUiEvent::MessageNew {
                                    server_url,
                                    account_id,
                                    room_id,
                                    message,
                                } => {
                                    let mut need_ack = false;
                                    if let Ok(mut g) = shared_sse.lock() {
                                        need_ack = g.receive_event(
                                            &server_url,
                                            account_id,
                                            room_id,
                                            *message,
                                        );
                                    }
                                    if need_ack {
                                        let _ = tx_sse.send(UiCommand::RefreshOpenRoom(room_id));
                                    } else {
                                        let _ = tx_sse.send(UiCommand::RefreshAll);
                                    }
                                    ctx_sse.request_repaint();
                                }
                            }
                        }
                        true
                    })
                    .await;

                // Do not auto-respawn Core if the user explicitly requested ShutdownCoreAndExit.
                let shutting_down = shared_sse.lock().ok().is_some_and(|g| g.core_shutdown_done);
                if shutting_down {
                    break;
                }

                tokio::time::sleep(Duration::from_millis(1200)).await;
                match ensure_core_connection(&sse_http, &data_dir_sse).await {
                    Ok(new_rt) => {
                        if let Ok(mut g) = rt_sse.lock() {
                            *g = new_rt.clone();
                        }
                        if let Ok(mut g) = shared_sse.lock() {
                            g.core_connected = true;
                            g.core_bind = new_rt.local_bind;
                            g.errors.record(ErrorSource::Core, Ok(()));
                        }
                        let _ = tx_sse.send(UiCommand::RefreshAll);
                    }
                    Err(error) => {
                        if let Ok(mut g) = shared_sse.lock() {
                            g.core_connected = false;
                            g.errors.record(ErrorSource::Core, Err(error));
                        }
                    }
                }
                ctx_sse.request_repaint();
            }
        });
    }

    // Initial state pull + auto-start sibling local `chat-server.exe` when configured for 127.0.0.1:8080
    let mut initial = refresh_state_and_active_room(&http, &initial_rt, &shared).await;
    let maybe_local_srv = shared.lock().ok().and_then(|g| {
        g.state
            .as_ref()
            .map(|s| (s.server_reachable, s.server_url.clone()))
    });
    if let Some((false, srv_url)) = maybe_local_srv {
        if try_autospawn_local_server_if_needed(&http, &srv_url).await {
            initial = handle_command(
                &http,
                &initial_rt,
                &shared,
                UiCommand::SetServerUrl(srv_url),
            )
            .await;
        }
    }
    if let Ok(mut g) = shared.lock() {
        g.errors.record(ErrorSource::Sync, initial);
    }
    egui_ctx.request_repaint();

    while let Some(cmd) = rx.recv().await {
        let is_shutdown = matches!(cmd, UiCommand::ShutdownCoreAndExit);
        let source = cmd.error_source();
        let test_address = match &cmd {
            UiCommand::SetServerUrl(address) | UiCommand::TestServerUrl(address) => {
                Some(address.clone())
            }
            _ => None,
        };
        if let Some(addr) = &test_address {
            let _ = try_autospawn_local_server_if_needed(&http, addr).await;
            if let Ok(mut g) = shared.lock() {
                g.testing_connection = true;
                g.failed_address = None;
                g.connection_result = None;
            }
            egui_ctx.request_repaint();
        }

        let cur_rt = runtime_holder
            .lock()
            .expect("runtime mutex poisoned")
            .clone();
        let res = handle_command(&http, &cur_rt, &shared, cmd).await;
        let reconnect = res.is_err() && !is_shutdown;
        if let Ok(mut g) = shared.lock() {
            if let Some(address) = test_address {
                g.testing_connection = false;
                g.failed_address = res.is_err().then_some(address);
            }
            g.errors.record(source, res);
        }
        egui_ctx.request_repaint();
        // Reconnecting recovers our IPC session, not the command. Never replay writes
        // or turn a login/send failure into success just because Core answered a ping.
        if reconnect {
            if let Ok(new_rt) = ensure_core_connection(&http, &data_dir).await {
                if new_rt.pid != cur_rt.pid
                    || new_rt.local_secret != cur_rt.local_secret
                    || new_rt.local_bind != cur_rt.local_bind
                {
                    if let Ok(mut g) = runtime_holder.lock() {
                        *g = new_rt;
                    }
                    let _ = tx_self.send(UiCommand::RefreshAll);
                }
            }
        }
    }
}

async fn handle_command(
    http: &HttpClient,
    rt: &LocalRuntimeInfo,
    shared: &Arc<Mutex<SharedUiData>>,
    cmd: UiCommand,
) -> Result<(), String> {
    let base = format!("http://{}", rt.local_bind);
    let headers = [("X-Local-Secret", rt.local_secret.as_str())];

    match cmd {
        UiCommand::RefreshAll => {
            refresh_state_and_active_room(http, rt, shared).await?;
        }
        UiCommand::TestServerUrl(address) => {
            #[derive(serde::Deserialize)]
            struct ProbeResponse {
                server_info: ServerInfoResponse,
            }
            let reply: ProbeResponse = http
                .post_json(
                    &format!("{base}/local/server-probe"),
                    &headers,
                    &json!({ "server_url": address }),
                )
                .await?;
            if let Ok(mut g) = shared.lock() {
                g.connection_result = Some((address, reply.server_info));
            }
        }
        UiCommand::SetServerUrl(server_url) => {
            let _: Value = http
                .post_json(
                    &format!("{base}/local/server-url"),
                    &headers,
                    &json!({ "server_url": server_url }),
                )
                .await?;
            refresh_state_and_active_room(http, rt, shared).await?;
        }
        UiCommand::Login {
            username,
            password,
            server_url,
        } => {
            let _: Value = http
                .post_json(
                    &format!("{base}/local/auth/login"),
                    &headers,
                    &json!({ "username": username, "password": password, "server_url": server_url }),
                )
                .await?;
            refresh_state_and_active_room(http, rt, shared).await?;
            fetch_directory(http, &base, &headers, shared).await?;
        }
        UiCommand::Register {
            server_url,
            username,
            display_name,
            password,
            invite_code,
            login_in_ui,
            owner_client,
        } => {
            let resp: Value = http
                .post_json(
                    &format!("{base}/local/auth/register"),
                    &headers,
                    &json!({
                        "server_url": server_url,
                        "username": username,
                        "display_name": display_name,
                        "password": password,
                        "invite_code": invite_code,
                        "login_in_ui": login_in_ui,
                        "owner_client": owner_client,
                    }),
                )
                .await?;
            let mcp_url = resp
                .get("local_mcp_url")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            refresh_state_and_active_room(http, rt, shared).await?;
            if let Ok(mut g) = shared.lock() {
                g.last_created_mcp_url = mcp_url;
            }
            if login_in_ui {
                let _ = fetch_directory(http, &base, &headers, shared).await;
            }
        }
        UiCommand::Logout => {
            let _: Value = http
                .post_json(&format!("{base}/local/auth/logout"), &headers, &json!({}))
                .await?;
            if let Ok(mut g) = shared.lock() {
                g.active_room_id = None;
                g.room_messages.clear();
            }
            refresh_state_and_active_room(http, rt, shared).await?;
        }
        UiCommand::SetMyStatus { status, note } => {
            let body = json!({ "status": status.as_str(), "note": note });
            let _ = http
                .request_json::<Value>(
                    Method::PATCH,
                    &format!("{base}/local/me/status"),
                    &headers,
                    Some(&body),
                )
                .await?;
            refresh_state_and_active_room(http, rt, shared).await?;
        }
        UiCommand::FetchDirectory => {
            fetch_directory(http, &base, &headers, shared).await?;
        }
        UiCommand::SelectRoom(room_id) => {
            if let Ok(mut g) = shared.lock() {
                if g.active_room_id != Some(room_id) {
                    g.first_unread.clear();
                }
                g.active_room_id = Some(room_id);
            }
            fetch_room_messages(http, &base, &headers, shared, room_id, true).await?;
            refresh_state_only(http, &base, &headers, shared).await?;
        }
        UiCommand::RefreshOpenRoom(room_id) => {
            let active = shared.lock().ok().and_then(|g| g.active_room_id);
            if active == Some(room_id) {
                fetch_room_messages(http, &base, &headers, shared, room_id, false).await?;
                refresh_state_only(http, &base, &headers, shared).await?;
            }
        }
        UiCommand::CreateRoom { name, member_ids } => {
            let resp: Value = http
                .post_json(
                    &format!("{base}/local/rooms"),
                    &headers,
                    &json!({ "name": name, "member_ids": member_ids }),
                )
                .await?;
            let new_id = resp
                .get("room")
                .and_then(|r| r.get("id"))
                .and_then(Value::as_i64);
            refresh_state_only(http, &base, &headers, shared).await?;
            if let Some(rid) = new_id {
                if let Ok(mut g) = shared.lock() {
                    g.active_room_id = Some(rid);
                }
                fetch_room_messages(http, &base, &headers, shared, rid, true).await?;
            }
        }
        UiCommand::RenameRoom { room_id, name } => {
            let body = json!({ "name": name });
            let _ = http
                .request_json::<Value>(
                    Method::PATCH,
                    &format!("{base}/local/rooms/{room_id}"),
                    &headers,
                    Some(&body),
                )
                .await?;
            refresh_state_only(http, &base, &headers, shared).await?;
        }
        UiCommand::ClearRoomHistory {
            server_url,
            account_id,
            room_id,
            through_message_id,
        } => {
            let result: Value = http.post_json(
                &format!("{base}/local/rooms/{room_id}/clear-history"),
                &headers,
                &json!({ "server_url":server_url,"account_id":account_id,"through_message_id":through_message_id }),
            ).await.map_err(room_setting_error)?;
            let through = result["cleared_through_msg_id"]
                .as_i64()
                .ok_or("服务器未确认清空位置")?;
            if let Ok(mut g) = shared.lock() {
                if g.session() == Some((server_url.as_str(), account_id)) {
                    g.clear_through(room_id, through);
                }
            }
            refresh_state_only(http, &base, &headers, shared).await?;
        }
        UiCommand::SetRoomGithubRepo {
            server_url,
            account_id,
            room_id,
            github_repo,
        } => {
            let body = json!({ "server_url":server_url,"account_id":account_id,"github_repo":github_repo });
            http.request_json::<Value>(
                Method::PUT,
                &format!("{base}/local/rooms/{room_id}/github-repo"),
                &headers,
                Some(&body),
            )
            .await
            .map_err(room_setting_error)?;
            refresh_state_only(http, &base, &headers, shared).await?;
        }
        UiCommand::AddMembers {
            room_id,
            member_ids,
        } => {
            let _: Value = http
                .post_json(
                    &format!("{base}/local/rooms/{room_id}/members"),
                    &headers,
                    &json!({ "member_ids": member_ids }),
                )
                .await?;
            refresh_state_only(http, &base, &headers, shared).await?;
        }
        UiCommand::RemoveMember {
            room_id,
            account_id,
        } => {
            let _ = http
                .request_json::<Value>(
                    Method::DELETE,
                    &format!("{base}/local/rooms/{room_id}/members/{account_id}"),
                    &headers,
                    None,
                )
                .await?;
            refresh_state_and_active_room(http, rt, shared).await?;
        }
        UiCommand::SendMessage {
            server_url,
            account_id,
            room_id,
            content,
        } => {
            #[derive(serde::Deserialize)]
            struct MessageReply {
                message: ChatMessage,
            }
            let active = shared.lock().ok().is_some_and(|g| {
                g.state.as_ref().is_some_and(|st| {
                    st.server_url == server_url
                        && st.ui_account.as_ref().is_some_and(|a| a.id == account_id)
                })
            });
            let result = if active {
                http.post_json(
                    &format!("{base}/local/rooms/{room_id}/messages"),
                    &headers,
                    &json!({ "content": content }),
                )
                .await
            } else {
                Err("当前账号已切换".to_string())
            };
            let resp: MessageReply = match result {
                Ok(response) => response,
                Err(e) => {
                    if let Ok(mut g) = shared.lock() {
                        g.unsent.push((server_url, (account_id, room_id), content));
                    }
                    return Err(format!("已保留草稿，请核对聊天记录后再发送。\n{e}"));
                }
            };
            if let Ok(mut g) = shared.lock() {
                g.receive_message(resp.message);
            }
        }
        UiCommand::UpdateAccountPush {
            username,
            enabled,
            filter,
        } => {
            let body = json!({ "enabled": enabled, "filter": filter });
            let _ = http
                .request_json::<Value>(
                    Method::PATCH,
                    &format!("{base}/local/accounts/{username}/push"),
                    &headers,
                    Some(&body),
                )
                .await?;
            refresh_state_only(http, &base, &headers, shared).await?;
        }
        UiCommand::UpdateClientWake {
            client_id,
            plugin_id,
            workdir,
            wake_program,
            wake_args,
        } => {
            let body = json!({
                "plugin_id": plugin_id,
                "workdir": workdir,
                "wake_program": wake_program,
                "wake_args": wake_args,
            });
            let _ = http
                .request_json::<Value>(
                    Method::PUT,
                    &format!("{base}/local/clients/{client_id}/wake"),
                    &headers,
                    Some(&body),
                )
                .await?;
            refresh_state_only(http, &base, &headers, shared).await?;
        }
        UiCommand::PluginAction { request, reply } => {
            let response = http
                .post_json::<Value, Value>(
                    &format!("{base}/local/plugins/action"),
                    &headers,
                    &request,
                )
                .await;
            let changed = !matches!(request["action"].as_str(), Some("preview" | "detect"));
            // An install can leave the plugin disabled if the selected host file cannot be written.
            let refresh = if changed {
                refresh_state_only(http, &base, &headers, shared)
                    .await
                    .map(|_| ())
            } else {
                Ok(())
            };
            let succeeded = response.is_ok();
            let _ = reply.send(response.map_err(display_error));
            if succeeded {
                refresh?;
            }
        }
        UiCommand::ShutdownCoreAndExit => {
            let shutdown = http
                .post_json::<Value, Value>(&format!("{base}/local/shutdown"), &headers, &json!({}))
                .await;
            if let Ok(mut g) = shared.lock() {
                g.core_shutdown_done = shutdown.is_ok();
                g.shutdown_failed = shutdown.is_err();
            }
            shutdown?;
        }
    }

    Ok(())
}

fn room_setting_error(error: String) -> String {
    if error.starts_with("HTTP 404:") || error.starts_with("HTTP 405:") {
        "请更新并重启本机 Core 后再使用此功能".into()
    } else if error.contains("unknown variant")
        && (error.contains("set_room_github_repo") || error.contains("clear_room_history"))
    {
        "中心服务器版本较旧，请更新 chat-server 后再使用此功能".into()
    } else {
        error
    }
}

impl SharedUiData {
    fn session(&self) -> Option<(&str, i64)> {
        let state = self.state.as_ref()?;
        Some((&state.server_url, state.ui_account.as_ref()?.id))
    }

    fn receive_event(
        &mut self,
        server: &str,
        account: Option<i64>,
        room_id: i64,
        message: ChatMessage,
    ) -> bool {
        let Some(account) = account else {
            // Legacy event: fetch the open room with the current login instead.
            return self.active_room_id == Some(room_id);
        };
        if self.session() != Some((server, account)) || message.room_id != room_id {
            return false;
        }
        self.receive_message(message);
        self.active_room_id == Some(room_id)
    }

    fn room(&self, room_id: i64) -> Option<&chat_protocol::RoomSummary> {
        self.state.as_ref()?.rooms.iter().find(|r| r.id == room_id)
    }

    fn receive_message(&mut self, message: ChatMessage) {
        let Some(room) = self.room(message.room_id) else {
            return;
        };
        if message.id <= room.cleared_through_msg_id {
            return;
        }
        let list = self.room_messages.entry(message.room_id).or_default();
        if let Err(at) = list.binary_search_by_key(&message.id, |m| m.id) {
            list.insert(at, message);
        }
    }

    fn clear_through(&mut self, room_id: i64, through: i64) {
        if let Some(room) = self
            .state
            .as_mut()
            .and_then(|s| s.rooms.iter_mut().find(|r| r.id == room_id))
        {
            room.cleared_through_msg_id = room.cleared_through_msg_id.max(through);
            Self::prune_preview(room);
        }
        self.prune_messages(room_id, through);
    }

    fn prune_preview(room: &mut chat_protocol::RoomSummary) {
        let through = room.cleared_through_msg_id;
        room.last_read_msg_id = room.last_read_msg_id.max(Some(through));
        if room.last_message.as_ref().is_none_or(|m| m.id <= through) {
            room.last_message = None;
            room.unread_mentions = 0;
            room.unread_count = 0;
        }
    }

    fn prune_messages(&mut self, room_id: i64, through: i64) {
        if let Some(list) = self.room_messages.get_mut(&room_id) {
            list.retain(|m| m.id > through);
        }
        if self
            .first_unread
            .get(&room_id)
            .is_some_and(|id| *id <= through)
        {
            self.first_unread.remove(&room_id);
        }
    }

    fn apply_state(&mut self, mut snap: LocalStateResponse) -> Option<i64> {
        let switched = self.state.as_ref().is_some_and(|prior| {
            prior.server_url != snap.server_url
                || prior.ui_account.as_ref().map(|a| (a.id, &a.username))
                    != snap.ui_account.as_ref().map(|a| (a.id, &a.username))
        });
        if switched {
            self.room_messages.clear();
            self.loaded_room_id = None;
            self.first_unread.clear();
            self.directory.clear();
            self.last_created_mcp_url = None;
            self.active_room_id = None;
            self.state = None;
        }
        let selected = self
            .active_room_id
            .filter(|id| snap.rooms.iter().any(|r| r.id == *id))
            .or_else(|| snap.rooms.first().map(|room| room.id));
        if self.active_room_id != selected {
            self.first_unread.clear();
            self.loaded_room_id = None;
        }
        for room in &mut snap.rooms {
            if let Some(previous) = self.room(room.id) {
                // A snapshot predating the clear may still contain the old preview and unread counts.
                if previous.cleared_through_msg_id > room.cleared_through_msg_id {
                    *room = previous.clone();
                }
            }
            if room.cleared_through_msg_id > 0 {
                Self::prune_preview(room);
                self.prune_messages(room.id, room.cleared_through_msg_id);
            }
            // A state refresh after reconnect can be the only signal of a missed SSE message.
            if self.loaded_room_id == Some(room.id)
                && room.last_message.as_ref().map(|m| m.id)
                    > self
                        .room_messages
                        .get(&room.id)
                        .and_then(|list| list.last())
                        .map(|m| m.id)
            {
                self.loaded_room_id = None;
            }
        }
        self.room_messages
            .retain(|id, _| snap.rooms.iter().any(|r| r.id == *id));
        self.active_room_id = selected;
        self.state = Some(snap);
        selected
    }

    fn apply_page(
        &mut self,
        room_id: i64,
        mut msgs: Vec<ChatMessage>,
        boundary: Option<(i64, i64)>,
    ) {
        let Some(room) = self.room(room_id) else {
            return;
        };
        let cutoff = room.cleared_through_msg_id;
        msgs.retain(|m| m.room_id == room_id && m.id > cutoff);
        // A live event or a local send can reach the cache after this page was read.
        let last = msgs.last().map_or(cutoff, |m| m.id);
        if let Some(cached) = self.room_messages.remove(&room_id) {
            msgs.extend(cached.into_iter().filter(|m| m.id > last));
        }
        if let Some((last_read_id, account_id)) = boundary {
            if let Some(first) = msgs
                .iter()
                .find(|m| m.id > last_read_id && m.sender_id != account_id)
            {
                self.first_unread.entry(room_id).or_insert(first.id);
            }
        }
        self.room_messages.insert(room_id, msgs);
        self.loaded_room_id = Some(room_id);
    }
}

async fn refresh_state_only(
    http: &HttpClient,
    base: &str,
    headers: &[(&str, &str)],
    shared: &Arc<Mutex<SharedUiData>>,
) -> Result<Option<i64>, String> {
    let snap = http
        .get_json(&format!("{base}/local/state"), headers)
        .await?;
    Ok(shared.lock().ok().and_then(|mut g| g.apply_state(snap)))
}

async fn refresh_state_and_active_room(
    http: &HttpClient,
    rt: &LocalRuntimeInfo,
    shared: &Arc<Mutex<SharedUiData>>,
) -> Result<(), String> {
    let base = format!("http://{}", rt.local_bind);
    let headers = [("X-Local-Secret", rt.local_secret.as_str())];
    let selected = refresh_state_only(http, &base, &headers, shared).await?;
    if let Some(room_id) = selected {
        let has_cached = shared
            .lock()
            .ok()
            .map(|g| g.loaded_room_id == Some(room_id))
            .unwrap_or(false);
        if !has_cached {
            fetch_room_messages(http, &base, &headers, shared, room_id, true).await?;
            refresh_state_only(http, &base, &headers, shared).await?;
        }
    }
    Ok(())
}

async fn fetch_directory(
    http: &HttpClient,
    base: &str,
    headers: &[(&str, &str)],
    shared: &Arc<Mutex<SharedUiData>>,
) -> Result<(), String> {
    #[derive(serde::Deserialize)]
    struct Directory {
        accounts: Vec<AccountPublic>,
    }
    let directory: Directory = http
        .get_json(&format!("{base}/local/directory"), headers)
        .await?;
    if let Ok(mut g) = shared.lock() {
        g.directory = directory.accounts;
    }
    Ok(())
}

async fn fetch_room_messages(
    http: &HttpClient,
    base: &str,
    headers: &[(&str, &str)],
    shared: &Arc<Mutex<SharedUiData>>,
    room_id: i64,
    entering: bool,
) -> Result<(), String> {
    let Some((server, account_id, boundary)) = shared.lock().ok().and_then(|g| {
        let (server, account_id) = g.session()?;
        let room = g.room(room_id)?;
        let boundary = room
            .last_read_msg_id
            .filter(|_| entering && room.unread_count > 0)
            .map(|last_read| (last_read, account_id));
        Some((server.to_owned(), account_id, boundary))
    }) else {
        return Ok(());
    };
    #[derive(serde::Deserialize)]
    struct Page {
        messages: Vec<ChatMessage>,
    }
    let page: Page = http
        .get_json(
            &format!("{base}/local/rooms/{room_id}/messages?limit=100"),
            headers,
        )
        .await?;
    if let Ok(mut g) = shared.lock() {
        if g.session() == Some((server.as_str(), account_id)) && g.active_room_id == Some(room_id) {
            g.apply_page(room_id, page.messages, boundary);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    const SERVER: &str = "http://example.test:8080";

    #[test]
    fn background_faults_are_quiet_until_recovery_and_do_not_replace_action_errors() {
        let mut errors = UiErrors::default();
        let login = UiCommand::Login {
            server_url: None,
            username: "test".into(),
            password: String::new(),
        }
        .error_source();
        errors.record(login, Err("账号或密码错误".into()));
        errors.record(ErrorSource::Core, Ok(()));
        errors.record(ErrorSource::Sync, Ok(()));
        let shown = errors.current().unwrap().clone();
        assert_eq!(shown.message, "账号或密码错误");
        errors.dismiss(&shown);
        for source in [ErrorSource::Core, ErrorSource::Sync] {
            errors.record(source, Err("连接失败".into()));
            let first = errors.current().unwrap().clone();
            errors.dismiss(&first);
            errors.record(source, Err("正在重连".into()));
            assert!(errors.current().is_none());
            errors.record(source, Ok(()));
            errors.record(source, Err("连接失败".into()));
            assert_eq!(errors.current(), Some(&first));
            errors.record(source, Ok(()));
            assert!(errors.current().is_none());
        }
        errors.record(login, Err("账号或密码错误".into()));
        assert_eq!(errors.current(), Some(&shown));
    }

    #[test]
    fn errors_never_include_decoder_response_bodies() {
        let mut errors = UiErrors::default();
        errors.record(
            ErrorSource::Sync,
            Err("failed to parse JSON response: missing field (raw: private reply)".into()),
        );
        assert_eq!(
            errors.current().unwrap().message,
            "failed to parse JSON response: missing field"
        );
    }

    #[tokio::test]
    async fn failed_send_retains_the_correct_draft_and_survives_a_background_refresh() {
        let rt = LocalRuntimeInfo {
            pid: 1,
            local_bind: String::new(),
            local_secret: String::new(),
        };
        let shared = Arc::new(Mutex::new(SharedUiData::default()));
        shared.lock().unwrap().apply_state(state());
        let cmd = UiCommand::SendMessage {
            server_url: SERVER.into(),
            account_id: 99,
            room_id: 42,
            content: "还没发出去".into(),
        };
        let source = cmd.error_source();
        let result = handle_command(&HttpClient::new(), &rt, &shared, cmd).await;
        let mut ui = shared.lock().unwrap();
        ui.errors.record(source, result);
        ui.errors.record(ErrorSource::Sync, Ok(()));
        assert!(ui.errors.current().unwrap().message.contains("已保留草稿"));
        assert_eq!(
            ui.unsent,
            vec![(SERVER.into(), (99, 42), "还没发出去".into())]
        );
    }

    #[test]
    fn stopped_bridge_returns_the_unsent_draft_and_allows_window_close() {
        let bridge = CoreBridge::disconnected();
        bridge.send(UiCommand::SendMessage {
            server_url: SERVER.into(),
            account_id: 99,
            room_id: 42,
            content: "草稿".into(),
        });
        bridge.send(UiCommand::ShutdownCoreAndExit);
        let ui = bridge.shared.lock().unwrap();
        assert_eq!(ui.unsent, vec![(SERVER.into(), (99, 42), "草稿".into())]);
        assert!(ui.shutdown_failed);
        assert!(ui.errors.current().is_some());
    }

    fn message(id: i64) -> ChatMessage {
        ChatMessage {
            id,
            room_id: 42,
            sender_id: 2,
            sender_username: "someone".into(),
            sender_display_name: "Someone".into(),
            content: format!("消息 {id}"),
            mention_all: true,
            mentions: vec![],
            created_at: id,
            github_repo: None,
        }
    }

    fn state() -> LocalStateResponse {
        let mut state: LocalStateResponse = serde_json::from_value(json!({
            "server_url": SERVER, "server_reachable": true, "require_invite_code": false,
            "ui_connected": true, "managed_accounts": [], "managed_clients": [],
            "ui_account": { "id": 1, "username": "alex", "display_name": "Alex", "status": "online", "status_note": "", "created_at": 0 },
            "rooms": [{ "id": 42, "name":"测试群", "created_by": 1, "created_at": 0, "unread_count": 1,
                "unread_mentions": 1, "members": [], "last_read_msg_id": 6 }]
        })).unwrap();
        state.rooms[0].last_message = Some((&message(7)).into());
        state
    }

    #[test]
    fn delayed_state_page_and_events_cannot_undo_a_clear_or_drop_new_messages() {
        let mut ui = SharedUiData::default();
        ui.apply_state(state());
        ui.apply_page(42, vec![message(7)], Some((6, 1)));
        assert_eq!(ui.first_unread[&42], 7);
        assert!(ui.receive_event(SERVER, Some(1), 42, message(9)));
        ui.clear_through(42, 7);
        ui.apply_state(state());
        ui.receive_event(SERVER, Some(1), 42, message(7));
        ui.receive_event(SERVER, Some(1), 42, message(9));
        ui.apply_page(42, vec![message(7), message(8)], None);
        let room = ui.room(42).unwrap();
        assert_eq!(room.cleared_through_msg_id, 7);
        assert_eq!(room.last_read_msg_id, Some(7));
        assert!(room.last_message.is_none());
        assert_eq!((room.unread_count, room.unread_mentions), (0, 0));
        assert!(!ui.first_unread.contains_key(&42));
        assert_eq!(
            ui.room_messages[&42]
                .iter()
                .map(|m| m.id)
                .collect::<Vec<_>>(),
            [8, 9]
        );
    }

    #[test]
    fn remote_clear_then_reconnect_fetches_missing_new_message_and_keeps_badges() {
        let mut ui = SharedUiData::default();
        ui.apply_state(state());
        ui.apply_page(42, vec![message(7)], Some((6, 1)));
        let mut snapshot = state();
        snapshot.rooms[0].cleared_through_msg_id = 7;
        snapshot.rooms[0].last_message = Some((&message(8)).into());
        ui.apply_state(snapshot);
        assert!(ui.room_messages[&42].is_empty());
        assert!(ui.first_unread.is_empty());
        assert_eq!(ui.loaded_room_id, None);
        let room = ui.room(42).unwrap();
        assert_eq!(room.last_message.as_ref().unwrap().id, 8);
        assert_eq!((room.unread_count, room.unread_mentions), (1, 1));
    }

    #[test]
    fn legacy_and_previous_session_events_never_seed_the_current_history() {
        let mut ui = SharedUiData::default();
        ui.apply_state(state());
        ui.clear_through(42, 7);
        ui.receive_message(message(8));
        let mut other = state();
        other.ui_account.as_mut().unwrap().id = 3;
        ui.apply_state(other);
        assert_eq!(ui.room(42).unwrap().cleared_through_msg_id, 0);
        assert!(!ui.receive_event(SERVER, Some(1), 42, message(8)));
        assert!(!ui.receive_event("http://other.test", Some(3), 42, message(8)));
        let legacy: LocalUiEvent = serde_json::from_value(json!({
            "type": "message_new", "room_id": 42, "message": message(8)
        }))
        .unwrap();
        let LocalUiEvent::MessageNew {
            server_url,
            account_id,
            room_id,
            message: old,
        } = legacy
        else {
            panic!()
        };
        assert!(ui.receive_event(&server_url, account_id, room_id, *old));
        assert!(ui.room_messages.is_empty());
        assert!(ui.receive_event(SERVER, Some(3), 42, message(7)));
        assert_eq!(ui.room_messages[&42][0].id, 7);
    }
}
