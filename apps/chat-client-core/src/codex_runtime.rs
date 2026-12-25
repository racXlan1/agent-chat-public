//! The official Codex control socket uses WebSocket, including through the byte-for-byte
//! `app-server proxy` stdio relay. Never start a second app-server to control a desktop turn.
use std::collections::HashMap;
use std::future::Future;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::watch;
use tokio::time::{interval, timeout, MissedTickBehavior};
use tokio_tungstenite::tungstenite::protocol::{Message, WebSocketConfig};
use tokio_tungstenite::{client_async_with_config, WebSocketStream};

const RPC_TIMEOUT: Duration = Duration::from_secs(4);
const REFRESH: Duration = Duration::from_secs(3);
type ProxyIo = tokio::io::Join<ChildStdout, ChildStdin>;

#[derive(Debug, PartialEq, Eq)]
pub enum Delivery {
    Accepted,
    QueueFallback,
    /// A mutation may have reached the host. Do not try a second delivery.
    Unknown(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Binding {
    pub generation: u64,
    pub username: String,
    pub session: String,
    pub program: String,
    pub workdir: String,
}

struct Rpc<T> {
    wire: WebSocketStream<T>,
    next_id: u64,
    _relay: Option<Child>,
}

#[derive(Debug)]
enum Error {
    Disconnected,
    Rejected(i64),
}

async fn connect(program: &str, workdir: &str) -> Result<Rpc<ProxyIo>, Error> {
    let mut cmd = Command::new(program);
    if !workdir.is_empty() {
        cmd.current_dir(workdir);
    }
    connect_relay(cmd).await
}

async fn connect_relay(mut cmd: Command) -> Result<Rpc<ProxyIo>, Error> {
    cmd.args(["app-server", "proxy"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    let mut child = cmd.spawn().map_err(|_| Error::Disconnected)?;
    let io = tokio::io::join(
        child.stdout.take().ok_or(Error::Disconnected)?,
        child.stdin.take().ok_or(Error::Disconnected)?,
    );
    let config = WebSocketConfig::default()
        .max_message_size(Some(2 * 1024 * 1024))
        .max_frame_size(Some(2 * 1024 * 1024));
    let (wire, _) = timeout(
        RPC_TIMEOUT,
        client_async_with_config("ws://localhost/rpc", io, Some(config)),
    )
    .await
    .map_err(|_| Error::Disconnected)?
    .map_err(|_| Error::Disconnected)?;
    let mut rpc = Rpc {
        wire,
        next_id: 0,
        _relay: Some(child),
    };
    rpc.call("initialize", json!({
        "clientInfo":{"name":"agent_chat","title":"AgentChat","version":env!("CARGO_PKG_VERSION")},
        "capabilities":{"experimentalApi":true}
    })).await?;
    timeout(RPC_TIMEOUT, rpc.send(json!({"method":"initialized"})))
        .await
        .map_err(|_| Error::Disconnected)??;
    Ok(rpc)
}

impl<T: AsyncRead + AsyncWrite + Unpin> Rpc<T> {
    async fn send(&mut self, value: Value) -> Result<(), Error> {
        self.wire
            .send(Message::Text(value.to_string().into()))
            .await
            .map_err(|_| Error::Disconnected)
    }

    async fn receive(&mut self) -> Result<Value, Error> {
        loop {
            match self.wire.next().await {
                Some(Ok(Message::Text(text))) => {
                    return serde_json::from_str(&text).map_err(|_| Error::Disconnected)
                }
                Some(Ok(Message::Ping(_))) => {
                    self.wire.flush().await.map_err(|_| Error::Disconnected)?
                }
                Some(Ok(Message::Pong(_))) => {}
                _ => return Err(Error::Disconnected),
            }
        }
    }

    async fn call(&mut self, method: &str, params: Value) -> Result<Value, Error> {
        self.next_id += 1;
        let id = self.next_id;
        timeout(RPC_TIMEOUT, async {
            self.send(json!({"id":id,"method":method,"params":params}))
                .await?;
            loop {
                let mut reply = self.receive().await?;
                // Server requests have their own id sequence, even when it matches ours.
                if reply.get("method").is_some() || reply["id"].as_u64() != Some(id) {
                    continue;
                }
                if let Some(code) = reply["error"]["code"].as_i64() {
                    return Err(Error::Rejected(code));
                }
                return reply
                    .get_mut("result")
                    .map(Value::take)
                    .ok_or(Error::Disconnected);
            }
        })
        .await
        .map_err(|_| Error::Disconnected)?
    }

    async fn thread(&mut self, session: &str) -> Result<ThreadState, Error> {
        let reply = self
            .call(
                "thread/read",
                json!({"threadId":session,"includeTurns":false}),
            )
            .await?;
        if reply["thread"]["id"].as_str() != Some(session) {
            return Err(Error::Rejected(-32602));
        }
        let thread = &reply["thread"];
        Ok(ThreadState {
            busy: busy(&thread["status"]),
            accepts_input: thread["canAcceptDirectInput"].as_bool() == Some(true),
        })
    }
}

struct ThreadState {
    busy: Option<bool>,
    accepts_input: bool,
}

pub async fn deliver(program: &str, workdir: &str, session: &str, prompt: &str) -> Delivery {
    let Ok(mut rpc) = connect(program, workdir).await else {
        return Delivery::QueueFallback;
    };
    deliver_on(&mut rpc, session, prompt).await
}

async fn deliver_on<T: AsyncRead + AsyncWrite + Unpin>(
    rpc: &mut Rpc<T>,
    session: &str,
    prompt: &str,
) -> Delivery {
    let Ok(thread) = rpc.thread(session).await else {
        return Delivery::QueueFallback;
    };
    if !thread.accepts_input {
        return Delivery::QueueFallback;
    }
    let mut params = json!({"threadId":session,"input":[{"type":"text","text":prompt}]});
    let mut expected = None;
    let method = match thread.busy {
        Some(true) => {
            let Ok(turns) = rpc.call("thread/turns/list", json!({
                "threadId":session, "limit":1, "sortDirection":"desc", "itemsView":"notLoaded"
            })).await else { return Delivery::QueueFallback };
            let turn = &turns["data"][0];
            let Some(id) = turn["id"].as_str().filter(|s| !s.is_empty()) else {
                return Delivery::QueueFallback;
            };
            if turn["status"] != "inProgress" {
                return Delivery::QueueFallback;
            }
            params["expectedTurnId"] = json!(id);
            expected = Some(id.to_owned());
            "turn/steer"
        }
        Some(false) => "turn/start",
        _ => return Delivery::QueueFallback,
    };
    match rpc.call(method, params).await {
        Ok(r)
            if match expected {
                Some(ref turn) => r["turnId"].as_str() == Some(turn.as_str()),
                None => r["turn"]["id"].as_str().is_some_and(|id| !id.is_empty()),
            } =>
        {
            Delivery::Accepted
        }
        // Invalid request / method / parameters, including mismatched expected turn.
        Err(Error::Rejected(-32602 | -32601 | -32600)) => Delivery::QueueFallback,
        _ => Delivery::Unknown(format!("Codex 未确认 {method} 投递结果")),
    }
}

fn busy(status: &Value) -> Option<bool> {
    match status["type"].as_str() {
        Some("active") => Some(true),
        Some("idle") => Some(false),
        _ => None,
    }
}

/// One observer per distinct relay command and working directory, shared across roles. Binding
/// changes cancel unused observers. Loss of a host connection is never evidence of idle.
pub async fn monitor<S, U, F>(mut shutdown: watch::Receiver<bool>, bindings: S, update: U)
where
    S: Fn() -> Vec<Binding>,
    U: Fn(Binding, bool) -> F + Send + Sync + 'static,
    F: Future<Output = bool> + Send + 'static,
{
    let update = Arc::new(update);
    let mut endpoints: HashMap<(String, String), watch::Sender<Vec<Binding>>> = HashMap::new();
    let mut tasks = tokio::task::JoinSet::new();
    let mut tick = interval(REFRESH);
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    while !*shutdown.borrow() {
        tokio::select! {
            biased;
            change = shutdown.changed() => if change.is_err() { break },
            Some(_) = tasks.join_next(), if !tasks.is_empty() => {},
            _ = tick.tick() => {
                let mut grouped: HashMap<(String, String), Vec<Binding>> = HashMap::new();
                for binding in bindings() {
                    let key = (binding.program.clone(), binding.workdir.clone());
                    grouped.entry(key).or_default().push(binding);
                }
                endpoints.retain(|key, _| grouped.contains_key(key));
                for (key, mut group) in grouped {
                    group.sort();
                    if let Some(sender) = endpoints.get(&key).filter(|s| !s.is_closed()) {
                        sender.send_if_modified(|old| {
                            if group == *old { return false; }
                            *old = group;
                            true
                        });
                    } else {
                        let (sender, rx) = watch::channel(group);
                        endpoints.insert(key, sender);
                        tasks.spawn(observe(rx, update.clone()));
                    }
                }
            }
        }
    }
    tasks.shutdown().await;
}

async fn observe<U, F>(mut rx: watch::Receiver<Vec<Binding>>, update: Arc<U>)
where
    U: Fn(Binding, bool) -> F,
    F: Future<Output = bool>,
{
    let mut retry = Duration::from_secs(1);
    loop {
        let endpoint = rx.borrow_and_update()[0].clone();
        if let Ok(mut rpc) = connect(&endpoint.program, &endpoint.workdir).await {
            retry = Duration::from_secs(1);
            if observe_connected(&mut rpc, &mut rx, &*update).await.is_ok() {
                return;
            }
        }
        tokio::select! {
            result = rx.changed() => if result.is_err() { return },
            _ = tokio::time::sleep(retry) => {}
        }
        retry = (retry * 2).min(Duration::from_secs(30));
    }
}

async fn publish<U, F>(
    last: &mut HashMap<Binding, bool>,
    binding: &Binding,
    value: bool,
    update: &U,
) where
    U: Fn(Binding, bool) -> F,
    F: Future<Output = bool>,
{
    if last.get(binding) != Some(&value) && update(binding.clone(), value).await {
        last.insert(binding.clone(), value);
    }
}

async fn observe_connected<T, U, F>(
    rpc: &mut Rpc<T>,
    rx: &mut watch::Receiver<Vec<Binding>>,
    update: &U,
) -> Result<(), Error>
where
    T: AsyncRead + AsyncWrite + Unpin,
    U: Fn(Binding, bool) -> F,
    F: Future<Output = bool>,
{
    let mut last = HashMap::new();
    let mut tick = interval(REFRESH);
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            biased;
            change = rx.changed() => {
                if change.is_err() { return Ok(()); }
                tick.reset_immediately();
            }
            _ = tick.tick() => {
                let group = rx.borrow().clone();
                last.retain(|binding, _| group.contains(binding));
                for binding in &group {
                    match rpc.thread(&binding.session).await {
                        Ok(thread) => if let Some(value) = thread.busy {
                            publish(&mut last, binding, value, update).await;
                        },
                        Err(Error::Rejected(_)) => continue,
                        Err(e) => return Err(e),
                    }
                }
            }
            value = rpc.receive() => {
                let msg = value?;
                let params = &msg["params"];
                let Some(thread_id) = params["threadId"].as_str() else { continue; };
                let group: Vec<_> = rx.borrow().iter().filter(|b| b.session == thread_id).cloned().collect();
                if group.is_empty() { continue; }
                let state = match msg["method"].as_str() {
                    Some("thread/status/changed") => busy(&params["status"]),
                    Some("turn/started") => Some(true),
                    // Re-read the actual thread state; a newer turn could already be running.
                    Some("turn/completed") => { tick.reset_immediately(); None },
                    _ => None,
                };
                if let Some(state) = state {
                    for binding in &group {
                        publish(&mut last, binding, state, update).await;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
