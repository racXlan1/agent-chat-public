use std::path::{Path, PathBuf};
use std::sync::Arc;

use chat_protocol::{LocalUiEvent, PluginInfo, PresenceStatus, ServerRpcRequest};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::codex_runtime::Binding;
use crate::config::ClientProcessConfig;
use crate::plugins::{render, Plugin, PluginRegistry, Transport};
use crate::session_mgr::{CoreEngine, CoreInner};

pub(crate) fn plugin_info(p: &Plugin) -> PluginInfo {
    let permissions = [
        ("运行", &p.permissions.run),
        ("读取", &p.permissions.read),
        ("写入", &p.permissions.write),
        ("网络", &p.permissions.net),
    ]
    .into_iter()
    .flat_map(|(label, entries)| {
        entries
            .iter()
            .map(move |entry| format!("{label} · {entry}"))
    })
    .collect();
    PluginInfo {
        id: p.id.clone(),
        name: p.name.clone(),
        version: p.version.clone(),
        publisher: p.publisher.clone(),
        description: p.description.clone(),
        transport: match p.transport {
            Transport::Command => "command",
            Transport::ConversationWait => "conversation-wait",
        }
        .into(),
        program: p.program.clone(),
        entry: p.entry.clone(),
        fingerprint: p.fingerprint.clone(),
        official: p.official,
        installed: p.installed,
        enabled: p.enabled,
        capabilities: p.capabilities.clone(),
        permissions,
        bound_args: p.bound_args.clone(),
        unbound_args: p.unbound_args.clone(),
        mcp_file: p
            .mcp
            .as_ref()
            .map(|m| format!("{}#{}", m.file, m.key))
            .unwrap_or_default(),
        skill_file: p.skill.as_ref().map(|s| s.file.clone()).unwrap_or_default(),
    }
}

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
#[derive(Default)]
pub(crate) struct PluginAction {
    pub action: String,
    id: String,
    path: PathBuf,
    fingerprint: String,
    mcp: bool,
    skill: bool,
    clear_settings: bool,
}

impl CoreEngine {
    pub(crate) fn plugin_action(&self, req: PluginAction) -> Result<Value, String> {
        let mut guard = self.inner.lock().map_err(|_| "Core 插件锁不可用")?;
        if req.action == "preview" {
            let p = guard.plugins.preview(&req.path)?;
            return Ok(json!(plugin_info(&p)));
        }
        if req.action == "detect" {
            let p = guard.plugins.get(&req.id).ok_or("找不到插件")?.clone();
            let configured = guard
                .cfg
                .clients
                .iter()
                .filter(|(id, c)| matches_plugin(&guard.plugins, id, c, &p.id))
                .map(|(_, c)| c.wake_program.clone())
                .collect::<Vec<_>>();
            let directory = guard.plugins.plugin_dir(&req.id);
            drop(guard);
            return Ok(detect(&p, &directory, configured));
        }
        let id = &req.id;
        let affected = guard
            .cfg
            .accounts
            .values()
            .filter(|a| {
                a.owner_client
                    .as_ref()
                    .and_then(|cid| {
                        guard
                            .cfg
                            .clients
                            .get(cid)
                            .map(|cfg| matches_plugin(&guard.plugins, cid, cfg, id))
                    })
                    .unwrap_or(false)
            })
            .map(|a| a.username.clone())
            .collect::<Vec<_>>();
        let local_bind = guard.cfg.local_bind.clone();
        match req.action.as_str() {
            "install" | "restore" | "configure" => {
                if req.action == "install" {
                    let preview = guard.plugins.preview(&req.path)?;
                    if preview.id != *id
                        || req.fingerprint.is_empty()
                        || preview.fingerprint != req.fingerprint
                    {
                        return Err("插件预览已改变，请重新确认".into());
                    }
                    guard.plugins.install(&req.path, &req.fingerprint)?;
                } else if req.action == "restore" {
                    if guard
                        .plugins
                        .get(id)
                        .is_none_or(|p| p.fingerprint != req.fingerprint)
                    {
                        return Err("插件信息已改变，请重新确认".into());
                    }
                    guard.plugins.restore(id)?;
                }
                let p = guard.plugins.get(id).ok_or("安装后找不到插件")?.clone();
                if !p.installed || p.fingerprint != req.fingerprint {
                    return Err("插件状态已改变，请重新确认".into());
                }
                if let Err(err) = crate::plugin_hostfiles::apply(
                    &self.data_dir,
                    &p,
                    &local_bind,
                    true,
                    req.mcp,
                    req.skill,
                ) {
                    if req.action == "configure" {
                        return Err(err);
                    }
                    guard.plugins.set_enabled(id, false)?;
                    for user in &affected {
                        self.mcp_wake.release_account(user);
                    }
                    let _ = self.ui_tx.send(LocalUiEvent::StateChanged);
                    return Err(format!("插件已安装并停用，宿主配置未完成：{err}"));
                }
            }
            "enable" | "disable" => guard.plugins.set_enabled(id, req.action == "enable")?,
            "uninstall" => {
                let p = guard.plugins.get(id).ok_or("找不到插件")?.clone();
                crate::plugin_hostfiles::apply(
                    &self.data_dir,
                    &p,
                    &local_bind,
                    false,
                    req.mcp,
                    req.skill,
                )?;
                guard.plugins.uninstall(id)?;
                if req.clear_settings {
                    let mut next = guard.cfg.clone();
                    for clients in std::iter::once(&mut next.clients)
                        .chain(next.server_profiles.values_mut().map(|s| &mut s.clients))
                    {
                        for (cid, c) in clients {
                            if matches_plugin(&guard.plugins, cid, c, id) {
                                c.plugin_id = Some(id.clone());
                                c.wake_args.clear();
                                c.wake_program.clear();
                                c.workdir.clear();
                            }
                        }
                    }
                    next.save_to_dir(&self.data_dir)?;
                    guard.cfg = next;
                }
            }
            _ => return Err("未知插件操作".into()),
        }
        if req.action != "configure" {
            for user in affected {
                self.mcp_wake.release_account(&user);
            }
        }
        let _ = self.ui_tx.send(LocalUiEvent::StateChanged);
        Ok(json!({"ok":true}))
    }

    pub(crate) fn start_codex_presence(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        let update = weak.clone();
        let stop = self.shutdown_tx.subscribe();
        tokio::spawn(crate::codex_runtime::monitor(
            stop,
            move || {
                let Some(engine) = weak.upgrade() else {
                    return Vec::new();
                };
                let g = engine.inner.lock().expect("core mutex poisoned");
                g.cfg
                    .accounts
                    .keys()
                    .filter_map(|u| codex_binding(&g, u))
                    .collect()
            },
            move |binding, busy| {
                let update = update.clone();
                async move {
                    let Some(engine) = update.upgrade() else {
                        return false;
                    };
                    engine.publish_codex_presence(&binding, busy).await
                }
            },
        ));
    }

    async fn publish_codex_presence(&self, binding: &Binding, busy: bool) -> bool {
        let _order = self.presence_updates.lock().await;
        let note = {
            let guard = self.inner.lock().expect("core mutex poisoned");
            if codex_binding(&guard, &binding.username).as_ref() != Some(binding) {
                return false;
            }
            guard
                .live_accounts
                .get(&binding.username)
                .and_then(|l| l.profile.as_ref())
                .map(|p| p.status_note.clone())
                .unwrap_or_default()
        };
        let status = if busy {
            PresenceStatus::Busy
        } else {
            PresenceStatus::Online
        };
        tokio::time::timeout(
            std::time::Duration::from_secs(4),
            self.rpc_in_service(
                &binding.username,
                &ServerRpcRequest::SetMyStatus {
                    status,
                    status_note: note,
                },
                binding.generation,
            ),
        )
        .await
        .is_ok_and(|r| r.is_ok())
    }

    pub(crate) fn wait_prompt(&self, user: &str, kind: &str) -> String {
        let guard = self.inner.lock().expect("core mutex poisoned");
        let p = account_plugin(&guard, user)
            .filter(|p| p.transport == Transport::ConversationWait)
            .or_else(|| guard.plugins.get("google-antigravity"));
        let text = p
            .map(|p| match kind {
                "armed" => &p.armed_prompt,
                "ready" => &p.ready_prompt,
                _ => &p.wake_prompt,
            })
            .map(String::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("请以 @{target_username} 处理本次群通知。");
        render(text, &[("target_username", user)])
    }
}

fn matches_plugin(
    registry: &PluginRegistry,
    id: &str,
    cfg: &ClientProcessConfig,
    plugin: &str,
) -> bool {
    cfg.plugin_id.as_deref() == Some(plugin)
        || registry.resolve(id, cfg).is_some_and(|p| p.id == plugin)
}

fn account_plugin<'a>(guard: &'a CoreInner, user: &str) -> Option<&'a Plugin> {
    let owner = guard.cfg.accounts.get(user)?.owner_client.as_ref()?;
    guard.plugins.resolve(owner, guard.cfg.clients.get(owner)?)
}

pub(crate) fn check_wait_plugin(guard: &CoreInner, username: &str) -> Result<(), String> {
    let owner = guard
        .cfg
        .accounts
        .get(username)
        .and_then(|a| a.owner_client.as_ref());
    if let Some((cid, cfg)) = owner.and_then(|cid| guard.cfg.clients.get(cid).map(|c| (cid, c))) {
        if let Some(p) = guard.plugins.resolve(cid, cfg) {
            if !p.active() || cfg.plugin_id.is_some() && p.transport != Transport::ConversationWait
            {
                return Err("所选插件已暂停或不支持会话内等待".into());
            }
        } else if cfg.plugin_id.is_some() {
            return Err("所选插件未安装".into());
        }
    }
    Ok(())
}

pub(crate) fn codex_binding(g: &CoreInner, u: &str) -> Option<Binding> {
    if !g.live_accounts.get(u)?.connected {
        return None;
    }
    let a = g.cfg.accounts.get(u)?;
    let owner = a.owner_client.as_ref()?;
    let c = g.cfg.clients.get(owner)?;
    let p = g.plugins.resolve(owner, c)?;
    if !p.active() || !p.official || !p.capabilities.iter().any(|s| s == "codex-app-server") {
        return None;
    }
    let session =
        crate::session_binding::canonical_codex_session_id(a.bound_session_id.as_deref()?).ok()?;
    let program = if c.wake_program.is_empty() {
        &p.program
    } else {
        &c.wake_program
    };
    Some(Binding {
        generation: g.service_generation,
        username: u.into(),
        session,
        program: program.clone(),
        workdir: c.workdir.clone(),
    })
}

fn detect(p: &Plugin, dir: &Path, configured: Vec<String>) -> Value {
    if !p.entry.is_empty() {
        let adapter = dir.join(&p.entry);
        return json!({"detected":adapter.is_file(),"detail":adapter.to_string_lossy()});
    }
    let paths: Vec<_> = std::env::var_os("PATH")
        .map(|v| std::env::split_paths(&v).collect())
        .unwrap_or_default();
    for name in configured
        .iter()
        .chain(p.detect.programs.iter())
        .chain(std::iter::once(&p.program))
        .filter(|s| !s.is_empty())
    {
        let program = Path::new(name);
        let found = if program.is_absolute() {
            program.is_file().then(|| program.to_owned())
        } else {
            paths.iter().map(|d| d.join(program)).find(|f| f.is_file())
        };
        if let Some(found) = found {
            return json!({"detected":true,"detail":format!("已找到 {}",found.display())});
        }
    }
    json!({"detected":false,"detail":if p.transport == Transport::ConversationWait {
        "未找到宿主程序；会话内等待由已连接的宿主发起，无需 CLI 命令"
    } else {"在进程配置和 PATH 中未找到程序"}})
}
