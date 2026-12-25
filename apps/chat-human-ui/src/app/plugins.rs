use std::collections::BTreeMap;

use chat_protocol::{LocalStateResponse, ManagedClientInfo, PluginInfo};
use eframe::egui::{self, RichText, Ui};
use serde_json::{json, Value};
use tokio::sync::oneshot;

use super::dialogs::show_dialog;
use super::theme::{paint_avatar, palette, primary_button};
use super::{ChatDesktopApp, CoreBridge, SharedUiData, UiCommand};

#[derive(Clone, Copy, PartialEq, Default)]
enum Page {
    #[default]
    Installed,
    Library,
    Import,
}

#[derive(Clone, Copy, PartialEq, Default)]
enum Tab {
    #[default]
    Overview,
    Templates,
    Permissions,
}

enum Operation {
    Preview(String),
    Detect(String),
    Change,
}

struct Confirmation {
    plugin: PluginInfo,
    path: Option<String>,
    action: &'static str,
    mcp: bool,
    skill: bool,
    clear_settings: bool,
}

impl Confirmation {
    fn new(plugin: PluginInfo, path: Option<String>, action: &'static str) -> Self {
        Self {
            mcp: !plugin.mcp_file.is_empty(),
            skill: !plugin.skill_file.is_empty(),
            plugin,
            path,
            action,
            clear_settings: false,
        }
    }

    fn request(&self) -> Value {
        let mut request = json!({
            "action": self.action,
            "id": self.plugin.id,
            "fingerprint": self.plugin.fingerprint,
            "mcp": self.mcp, "skill": self.skill, "clear_settings": self.clear_settings,
        });
        if let Some(path) = &self.path {
            request["path"] = json!(path);
        }
        request
    }
}

#[derive(Default)]
pub(super) struct PluginManager {
    pub open: bool,
    page: Page,
    tab: Tab,
    query: String,
    selected: String,
    path: String,
    confirm: Option<Confirmation>,
    pending: Option<(Operation, oneshot::Receiver<Result<Value, String>>)>,
    detection: BTreeMap<String, (bool, String)>,
    error: Option<String>,
}

impl PluginManager {
    pub fn select(&mut self, id: &str) {
        self.open = true;
        self.page = Page::Library;
        self.tab = Tab::Overview;
        self.query.clear();
        self.selected = id.to_owned();
    }

    fn send(&mut self, bridge: &CoreBridge, request: Value, operation: Operation) {
        if self.pending.is_some() {
            return;
        }
        let (reply, rx) = oneshot::channel();
        bridge.send(UiCommand::PluginAction { request, reply });
        self.pending = Some((operation, rx));
    }

    fn poll(&mut self) -> Option<String> {
        let (_, rx) = self.pending.as_mut()?;
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(oneshot::error::TryRecvError::Empty) => return None,
            Err(oneshot::error::TryRecvError::Closed) => Err("与本机 Core 的请求通道已关闭".into()),
        };
        let (operation, _) = self.pending.take().unwrap();
        let mut cleared_settings = None;
        let result = result.and_then(|value| {
            match operation {
                Operation::Preview(path) => {
                    let plugin: PluginInfo = serde_json::from_value(value)
                        .map_err(|err| format!("无法读取插件清单：{err}"))?;
                    if plugin.fingerprint.is_empty() {
                        return Err("Core 未返回插件校验值，请更新 Core 后重新预览".into());
                    }
                    self.confirm = Some(Confirmation::new(plugin, Some(path), "install"));
                }
                Operation::Detect(id) => {
                    #[derive(serde::Deserialize)]
                    struct Detection {
                        detected: bool,
                        detail: String,
                    }
                    let result: Detection = serde_json::from_value(value)
                        .map_err(|err| format!("无法读取环境检测结果：{err}"))?;
                    self.detection.insert(id, (result.detected, result.detail));
                }
                Operation::Change => {
                    if value["ok"] != true {
                        return Err("Core 未确认插件操作".into());
                    }
                    if let Some(confirm) = self.confirm.take() {
                        if confirm.clear_settings {
                            cleared_settings = Some(confirm.plugin.id.clone());
                        }
                        self.select(&confirm.plugin.id);
                    }
                }
            }
            Ok(())
        });
        self.error = result.err();
        cleared_settings
    }

    fn progress(&self, ui: &mut Ui) {
        if self.pending.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.weak("正在等待本机 Core…");
            });
        }
    }
}

pub(super) fn wake_available(client: &ManagedClientInfo, plugins: &[PluginInfo]) -> bool {
    match &client.plugin_id {
        Some(id) => plugins
            .iter()
            .any(|p| p.id == *id && p.enabled && p.installed),
        None => !client.wake_program.trim().is_empty(),
    }
}

pub(super) fn plugin_picker(ui: &mut Ui, id: &mut String, plugins: &[PluginInfo]) {
    ui.horizontal_wrapped(|ui| {
        ui.label("接入插件");
        let name = if id.is_empty() {
            "自动识别"
        } else {
            plugins
                .iter()
                .find(|p| &p.id == id)
                .map_or(id.as_str(), |p| p.name.as_str())
        };
        egui::ComboBox::from_id_salt("instance_plugin")
            .selected_text(name)
            .show_ui(ui, |ui| {
                ui.selectable_value(id, String::new(), "自动识别");
                for plugin in plugins.iter().filter(|p| p.installed && p.enabled) {
                    ui.selectable_value(id, plugin.id.clone(), &plugin.name);
                }
            });
    });
}

impl ChatDesktopApp {
    pub(super) fn render_plugins(&mut self, ctx: &egui::Context, snap: &SharedUiData) {
        self.render_plugin_manager(ctx, snap);
        if let Some(error) = self.plugin_manager.error.as_deref() {
            if super::feedback::error_dialog(ctx, "plugin_error", "插件操作失败", error) {
                self.plugin_manager.error = None;
            }
        }
    }

    fn render_plugin_manager(&mut self, ctx: &egui::Context, snap: &SharedUiData) {
        let manager = &mut self.plugin_manager;
        let cleared_settings = manager.poll();
        let Some(state) = snap.state.as_ref() else {
            if show_dialog(ctx, "plugins_offline", "插件管理", 460.0, |ui| {
                ui.weak("正在连接本机 Core…");
            }) {
                manager.open = false;
            }
            return;
        };
        if let Some(id) = cleared_settings {
            for client in &state.managed_clients {
                if client.plugin_id.as_deref() == Some(&id) {
                    self.client_forms.remove(&client.client_id);
                }
            }
        }
        if manager.confirm.is_some() {
            manager.confirm_dialog(ctx, state, &self.bridge);
            return;
        }
        let mut open_process = None;
        let close = show_dialog(ctx, "plugins", "插件管理", 912.0, |ui| {
            let wide = ui.available_width() >= 690.0;
            if wide {
                ui.set_min_height((ctx.content_rect().height() - 160.0).clamp(160.0, 450.0));
            }
            ui.add_enabled_ui(manager.pending.is_none(), |ui| {
                if wide {
                    let width = ui.available_width();
                    ui.horizontal_top(|ui| {
                        column(ui, 123.0, |ui| manager.navigation(ui, state, true));
                        ui.separator();
                        column(ui, (width - 149.0).max(200.0), |ui| {
                            open_process = manager.body(ui, state, &self.bridge, true);
                        });
                    });
                } else {
                    manager.navigation(ui, state, false);
                    ui.separator();
                    open_process = manager.body(ui, state, &self.bridge, false);
                }
            });
            manager.progress(ui);
        });
        if close {
            manager.open = false;
        }
        if let Some((id, create)) = open_process {
            manager.open = false;
            self.show_ai_mgr_modal = true;
            self.agent_manager.processes = true;
            self.agent_manager.adding_client = create;
            if create {
                self.new_client_id_input.clear();
                self.new_client_plugin = id;
            }
        }
    }
}

fn column(ui: &mut Ui, width: f32, content: impl FnOnce(&mut Ui)) {
    ui.allocate_ui_with_layout(
        egui::vec2(width, 0.0),
        egui::Layout::top_down(egui::Align::Min),
        |ui| {
            ui.set_width(width);
            content(ui);
        },
    );
}

fn status(p: &PluginInfo) -> &'static str {
    if !p.installed {
        "未安装"
    } else if p.enabled {
        "已启用"
    } else {
        "已停用"
    }
}

fn matches_query(p: &PluginInfo, q: &str) -> bool {
    [&p.id, &p.name, &p.description]
        .iter()
        .any(|s| s.to_lowercase().contains(q))
}

impl PluginManager {
    fn navigation(&mut self, ui: &mut Ui, st: &LocalStateResponse, vertical: bool) {
        let installed = st.plugins.iter().filter(|p| p.installed).count();
        let mut items = |ui: &mut Ui| {
            for (page, name) in [
                (Page::Installed, format!("已安装  {installed}")),
                (Page::Library, format!("插件库  {}", st.plugins.len())),
                (Page::Import, "从本地安装".to_owned()),
            ] {
                if ui.selectable_value(&mut self.page, page, name).changed() {
                    self.query.clear();
                }
            }
        };
        if vertical {
            items(ui);
        } else {
            ui.horizontal_wrapped(items);
        }
    }

    // A request to open the instance manager carries the plugin ID and the create-instance flag.
    fn body(
        &mut self,
        ui: &mut Ui,
        st: &LocalStateResponse,
        bridge: &CoreBridge,
        wide: bool,
    ) -> Option<(String, bool)> {
        if self.page == Page::Import {
            self.import(ui, bridge);
            return None;
        }
        let mut navigate = None;
        if wide {
            let width = ui.available_width();
            let list_width = (width * 0.3).clamp(158.0, 226.0);
            ui.horizontal_top(|ui| {
                column(ui, list_width, |ui| self.list(ui, st));
                ui.separator();
                column(ui, (width - list_width - 25.0).max(180.0), |ui| {
                    navigate = self.detail(ui, st, bridge);
                });
            });
        } else {
            self.list(ui, st);
            ui.separator();
            navigate = self.detail(ui, st, bridge);
        }
        navigate
    }

    fn list(&mut self, ui: &mut Ui, st: &LocalStateResponse) {
        ui.add(
            egui::TextEdit::singleline(&mut self.query)
                .hint_text("搜索 Agent 插件…")
                .desired_width(f32::INFINITY),
        );
        let query = self.query.trim().to_lowercase();
        let plugins: Vec<_> = st
            .plugins
            .iter()
            .filter(|p| (self.page != Page::Installed || p.installed) && matches_query(p, &query))
            .collect();
        if !plugins.iter().any(|p| p.id == self.selected) {
            self.selected = plugins.first().map(|p| p.id.clone()).unwrap_or_default();
            self.tab = Tab::Overview;
        }
        if plugins.is_empty() {
            ui.weak(if query.is_empty() {
                "暂无插件"
            } else {
                "没有匹配的插件"
            });
        }
        let list_height = (ui.ctx().content_rect().height() * 0.46).clamp(120.0, 400.0);
        egui::ScrollArea::vertical()
            .id_salt("plugin_list")
            .auto_shrink([false, true])
            .min_scrolled_height(list_height)
            .max_height(list_height)
            .show(ui, |ui| {
                for p in plugins {
                    if plugin_row(ui, p, self.selected == p.id).clicked() {
                        self.selected = p.id.clone();
                        self.tab = Tab::Overview;
                    }
                }
            });
    }

    fn import(&mut self, ui: &mut Ui, bridge: &CoreBridge) {
        ui.heading("从本地安装");
        let p = palette(ui.ctx());
        egui::Frame::new()
            .fill(p.accent_soft)
            .stroke((1.0, p.border))
            .corner_radius(9)
            .inner_margin(16)
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.strong("拖入插件包或插件目录");
                ui.weak("也可以直接粘贴 plugin.toml 的本机路径。");
                #[cfg(windows)]
                if ui.button("选择插件包或清单…").clicked() {
                    match choose_plugin_file() {
                        Ok(Some(path)) => self.path = path,
                        Ok(None) => {}
                        Err(msg) => self.error = Some(msg),
                    }
                }
            });
        if let Some(path) = ui
            .ctx()
            .input(|i| i.raw.dropped_files.iter().find_map(|f| f.path.clone()))
        {
            self.path = path.to_string_lossy().into_owned();
        }
        ui.label("本地路径");
        ui.add(
            egui::TextEdit::singleline(&mut self.path)
                .desired_width(f32::INFINITY)
                .font(egui::TextStyle::Monospace)
                .hint_text("plugin.toml / .acplugin"),
        );
        let path = self.path.trim();
        if ui
            .add_enabled_ui(!path.is_empty(), |ui| primary_button(ui, "解析清单", 98.0))
            .inner
            .clicked()
        {
            let path = path.to_owned();
            self.send(
                bridge,
                json!({"action":"preview","path":path}),
                Operation::Preview(path),
            );
        }
    }

    fn detail(
        &mut self,
        ui: &mut Ui,
        st: &LocalStateResponse,
        bridge: &CoreBridge,
    ) -> Option<(String, bool)> {
        let plugin = st.plugins.iter().find(|p| p.id == self.selected)?;
        let p = palette(ui.ctx());
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
        ui.horizontal_wrapped(|ui| {
            let (tile, _) = ui.allocate_exact_size(egui::vec2(32.0, 32.0), egui::Sense::hover());
            paint_avatar(ui.painter(), tile, &plugin.id, &plugin.name);
            ui.heading(&plugin.name);
            ui.monospace(format!("v{}", plugin.version));
            ui.colored_label(
                p.muted,
                if plugin.official {
                    "官方"
                } else {
                    "本地插件"
                },
            );
            ui.colored_label(
                if plugin.installed && plugin.enabled {
                    p.ok
                } else {
                    p.faint
                },
                status(plugin),
            );
        });
        ui.horizontal_wrapped(|ui| {
            if plugin.installed {
                let action = if plugin.enabled { "停用" } else { "启用" };
                if ui.button(action).clicked() {
                    self.send(bridge, json!({
                        "action": if plugin.enabled { "disable" } else { "enable" }, "id":plugin.id,
                    }), Operation::Change);
                }
                if (!plugin.skill_file.is_empty() || !plugin.mcp_file.is_empty())
                    && ui.button("配置宿主接入").clicked()
                {
                    self.confirm = Some(Confirmation::new(plugin.clone(), None, "configure"));
                }
                if ui.button(RichText::new("卸载").color(p.danger)).clicked() {
                    self.confirm = Some(Confirmation::new(plugin.clone(), None, "uninstall"));
                }
            } else if plugin.official && primary_button(ui, "恢复安装", 90.0).clicked() {
                self.confirm = Some(Confirmation::new(plugin.clone(), None, "restore"));
            } else if !plugin.official && ui.button("从本地重新导入").clicked() {
                self.page = Page::Import;
            }
        });
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut self.tab, Tab::Overview, "概览与实例");
            ui.selectable_value(&mut self.tab, Tab::Templates, "唤醒与接入模板");
            ui.selectable_value(&mut self.tab, Tab::Permissions, "权限与清单");
        });
        ui.add_space(5.0);
        match self.tab {
            Tab::Permissions => {
                permissions(ui, plugin);
                property(ui, "插件 ID", &plugin.id);
                property(ui, "发布者", &plugin.publisher);
                property(ui, "适配器入口", &plugin.entry);
            }
            Tab::Templates => {
                property(ui, "通信方式", &plugin.transport);
                property(ui, "默认唤醒程序", &plugin.program);
                arguments(ui, "绑定会话的启动参数", &plugin.bound_args);
                arguments(ui, "未绑定会话的启动参数", &plugin.unbound_args);
                property(ui, "MCP 配置位置", &plugin.mcp_file);
                property(ui, "群聊技能位置", &plugin.skill_file);
            }
            Tab::Overview => {
                if plugin.official && plugin.id == "openai-codex" {
                    ui.label(
                        "宿主开放直投时，提及可加入当前回合；仅支持队列时，提及将在下一回合送达。",
                    );
                } else {
                    ui.label(&plugin.description);
                }
                if !plugin.capabilities.is_empty() {
                    ui.weak("支持能力");
                    ui.horizontal_wrapped(|ui| {
                        for cap in &plugin.capabilities {
                            let text = match cap.as_str() {
                                "bind" => "会话绑定",
                                "queue" => "消息排队",
                                "wake" => "消息唤醒",
                                "mcp" => "MCP 接入",
                                "skill" => "群聊技能",
                                "inconv" => "会话内等待",
                                "codex-app-server" => "Codex App Server",
                                other => other,
                            };
                            egui::Frame::new()
                                .corner_radius(5)
                                .inner_margin(egui::Margin::symmetric(6, 2))
                                .fill(p.surface2)
                                .show(ui, |ui| ui.small(text));
                        }
                    });
                }
                ui.separator();
                ui.horizontal_wrapped(|ui| {
                    ui.strong("本机环境检测");
                    if ui.small_button("检测").clicked() {
                        self.send(
                            bridge,
                            json!({"action":"detect","id":plugin.id}),
                            Operation::Detect(plugin.id.clone()),
                        );
                    }
                });
                if let Some((detected, detail)) = self.detection.get(&plugin.id) {
                    ui.colored_label(if *detected { p.ok } else { p.busy }, detail);
                }
                ui.separator();
                ui.strong("关联的本机 AI 进程");
                let count = affected(ui, st, plugin);
                if count == 0 {
                    ui.weak("暂无关联进程");
                }
                let mut navigate = None;
                ui.horizontal_wrapped(|ui| {
                    if count > 0 && ui.button("管理进程").clicked() {
                        navigate = Some((plugin.id.clone(), false));
                    }
                    if plugin.installed
                        && plugin.enabled
                        && ui.button("+ 用此插件新建进程").clicked()
                    {
                        navigate = Some((plugin.id.clone(), true));
                    }
                });
                return navigate;
            }
        }
        None
    }

    fn confirm_dialog(
        &mut self,
        ctx: &egui::Context,
        st: &LocalStateResponse,
        bridge: &CoreBridge,
    ) {
        let Some(confirm) = self.confirm.as_mut() else {
            return;
        };
        let uninstall = confirm.action == "uninstall";
        let configure = confirm.action == "configure";
        let verb = match confirm.action {
            "uninstall" => "卸载",
            "configure" => "配置",
            _ => "安装",
        };
        let title = format!(
            "{} · {}",
            if configure {
                "配置宿主接入".to_owned()
            } else {
                format!("{verb}插件")
            },
            confirm.plugin.name
        );
        let mut submit = false;
        let mut cancel = false;
        let busy = self.pending.is_some();
        let close = show_dialog(ctx, "confirm_plugin_action", &title, 500.0, |ui| {
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
            let p = &confirm.plugin;
            ui.weak(format!("{} · v{}", p.id, p.version));
            if let Some(path) = confirm.path.as_ref() {
                ui.monospace(path);
            }
            if uninstall {
                ui.strong("受影响的本机 AI 进程与角色");
                if affected(ui, st, p) == 0 {
                    ui.weak("暂无关联进程");
                }
                ui.label("卸载后关联角色仅暂存消息。账号和已有通知会保留。");
            } else {
                ui.label(&p.description);
                permissions(ui, p);
                if !configure {
                    property(ui, "唤醒程序", &p.program);
                    arguments(ui, "绑定会话的启动参数", &p.bound_args);
                    arguments(ui, "未绑定会话的启动参数", &p.unbound_args);
                    property(ui, "适配器入口", &p.entry);
                }
            }
            ui.separator();
            ui.add_enabled_ui(!busy, |ui| {
                if !p.mcp_file.is_empty() {
                    ui.checkbox(
                        &mut confirm.mcp,
                        if uninstall {
                            "移除插件写入的 MCP 配置"
                        } else {
                            "写入宿主 MCP 配置"
                        },
                    );
                    ui.weak(&p.mcp_file);
                }
                if !p.skill_file.is_empty() {
                    ui.checkbox(
                        &mut confirm.skill,
                        if uninstall {
                            "移除插件安装的群聊技能"
                        } else {
                            "安装群聊技能"
                        },
                    );
                    ui.weak(&p.skill_file);
                }
                if uninstall {
                    ui.checkbox(&mut confirm.clear_settings, "同时清除插件本地参数");
                }
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    submit = if uninstall {
                        ui.button(RichText::new("确认卸载").color(palette(ui.ctx()).danger))
                            .clicked()
                    } else if configure {
                        ui.add_enabled_ui(confirm.mcp || confirm.skill, |ui| {
                            primary_button(ui, "确认配置", 112.0)
                        })
                        .inner
                        .clicked()
                    } else {
                        primary_button(ui, "授权并安装", 112.0).clicked()
                    };
                    cancel = ui.button("取消").clicked();
                });
            });
            if busy {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.weak("正在应用插件变更…");
                });
            }
        });
        if (cancel || close) && !busy {
            self.confirm = None;
        } else if submit {
            let request = confirm.request();
            self.send(bridge, request, Operation::Change);
        }
    }
}

fn plugin_row(ui: &mut Ui, plugin: &PluginInfo, selected: bool) -> egui::Response {
    let t = palette(ui.ctx());
    let (rect, res) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 61.0), egui::Sense::click());
    let fill = if selected {
        t.accent_soft
    } else if res.hovered() || res.has_focus() {
        t.surface2
    } else {
        t.surface
    };
    ui.painter().rect_filled(rect, 8, fill);
    if selected {
        ui.painter()
            .rect_stroke(rect, 8, (1.0, t.accent), egui::StrokeKind::Inside);
    }
    let tile = egui::Rect::from_min_size(rect.min + egui::vec2(8.0, 13.0), egui::vec2(35.0, 35.0));
    paint_avatar(ui.painter(), tile, &plugin.id, &plugin.name);
    let left = rect.left() + 51.0;
    let width = rect.right() - left - 8.0;
    for (offset, size, color, label) in [
        (4.0, 13.5, t.text, plugin.name.as_str()),
        (23.0, 11.5, t.muted, plugin.description.as_str()),
        (
            40.0,
            11.5,
            t.faint,
            &format!("v{} · {}", plugin.version, status(plugin)),
        ),
    ] {
        super::workspace::draw_line(
            ui,
            label,
            egui::pos2(left, rect.top() + offset),
            width,
            size,
            color,
        );
    }
    res.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), &plugin.name)
    });
    res.on_hover_text(&plugin.description)
}

#[cfg(windows)]
fn choose_plugin_file() -> Result<Option<String>, String> {
    use windows_sys::Win32::UI::Controls::Dialogs::{
        CommDlgExtendedError, GetOpenFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR,
        OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;

    let filter: Vec<u16> = "AgentChat 插件与清单\0*.acplugin;plugin.toml\0\0"
        .encode_utf16()
        .collect();
    let mut path = vec![0u16; 32768];
    // Both buffers remain valid for the duration of the native modal call.
    let mut dialog = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: unsafe { GetActiveWindow() },
        lpstrFilter: filter.as_ptr(),
        lpstrFile: path.as_mut_ptr(),
        nMaxFile: path.len() as u32,
        Flags: OFN_EXPLORER | OFN_NOCHANGEDIR | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST,
        ..Default::default()
    };
    if unsafe { GetOpenFileNameW(&mut dialog) } == 0 {
        let code = unsafe { CommDlgExtendedError() };
        return if code == 0 {
            Ok(None)
        } else {
            Err(format!("无法打开文件选择器（{code:#x}）"))
        };
    }
    let end = path.iter().position(|&ch| ch == 0).unwrap_or(path.len());
    String::from_utf16(&path[..end])
        .map(Some)
        .map_err(|err| err.to_string())
}

fn permissions(ui: &mut Ui, plugin: &PluginInfo) {
    ui.strong("清单声明的本机权限");
    if plugin.permissions.is_empty() {
        ui.weak("未声明权限");
    }
    for permission in &plugin.permissions {
        ui.label(format!("•  {permission}"));
    }
}

fn property(ui: &mut Ui, name: &str, value: &str) {
    if !value.is_empty() {
        ui.weak(name);
        ui.monospace(value);
    }
}

fn arguments(ui: &mut Ui, name: &str, args: &[String]) {
    if !args.is_empty() {
        ui.weak(name);
        // JSON preserves argument boundaries and quoting exactly as the manifest declares them.
        ui.monospace(json!(args).to_string());
    }
}

fn affected(ui: &mut Ui, st: &LocalStateResponse, plugin: &PluginInfo) -> usize {
    let mut count = 0;
    for client in st
        .managed_clients
        .iter()
        .filter(|c| c.plugin_id.as_deref() == Some(&plugin.id))
    {
        count += 1;
        ui.horizontal_wrapped(|ui| {
            ui.monospace(&client.client_id);
            if client.accounts.is_empty() {
                ui.weak("暂无绑定角色");
            }
            for name in &client.accounts {
                ui.weak(format!("@{name}"));
            }
        });
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc::UnboundedReceiver;

    fn plugin() -> PluginInfo {
        PluginInfo {
            name: "Demo adapter".into(),
            id: "demo".into(),
            version: "1.2".into(),
            permissions: vec!["launch".into()],
            transport: "command".into(),
            program: "demo-cli".into(),
            mcp_file: "mcp.json".into(),
            fingerprint: "sample-hash".into(),
            ..Default::default()
        }
    }

    struct View {
        ctx: egui::Context,
        screen: egui::Rect,
        app: ChatDesktopApp,
        snap: SharedUiData,
        commands: UnboundedReceiver<UiCommand>,
    }

    impl View {
        fn new(width: f32, theme: egui::Theme) -> Self {
            let ctx = egui::Context::default();
            ctx.set_theme(theme);
            let (bridge, commands) = CoreBridge::test_channel();
            let mut app = ChatDesktopApp::with_bridge(bridge);
            app.plugin_manager.open = true;
            let mut p = plugin();
            p.official = true;
            p.installed = true;
            p.enabled = true;
            let state = serde_json::from_value(json!({
                "plugins":[p],
                "server_url":"local", "server_reachable":true, "require_invite_code":false,
                "ui_account":{"id":1,"username":"bob","display_name":"Bob","status":"online","status_note":"","created_at":0},
                "ui_connected":true, "rooms":[], "managed_accounts":[], "managed_clients":[{
                    "client_id":"demo-1","plugin_id":"demo","plugin_explicit":true,
                    "accounts":["bob"],"workdir":"","wake_program":"","wake_args":[],"mcp_url_by_client":""
                }]
            })).unwrap();
            Self {
                ctx,
                app,
                commands,
                screen: egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 640.0)),
                snap: SharedUiData {
                    state: Some(state),
                    ..Default::default()
                },
            }
        }

        fn draw(&mut self, events: Vec<egui::Event>) -> egui::FullOutput {
            self.ctx.run_ui(
                egui::RawInput {
                    events,
                    screen_rect: Some(self.screen),
                    ..Default::default()
                },
                |ui| {
                    let st = self.snap.state.as_ref().unwrap();
                    self.app.render_workspace(
                        ui,
                        &self.ctx,
                        &self.snap,
                        st,
                        st.ui_account.as_ref().unwrap(),
                    );
                    self.app.render_modals(&self.ctx, &self.snap);
                },
            )
        }

        fn label(&mut self, label: &str) -> egui::Rect {
            self.draw(vec![]);
            let out = self.draw(vec![]);
            for shape in &out.shapes {
                if let egui::Shape::Text(t) = &shape.shape {
                    if t.galley.text() == label {
                        let rect = t.galley.rect.translate(t.pos.to_vec2());
                        assert!(
                            shape.clip_rect.expand(1.0).contains_rect(rect),
                            "clipped {label}"
                        );
                        assert!(self.screen.contains_rect(rect), "{label} outside viewport");
                        return rect;
                    }
                }
            }
            panic!("label missing: {label}");
        }

        fn click(&mut self, label: &str) {
            let pos = self.label(label).center();
            self.click_at(pos);
        }

        fn click_at(&mut self, pos: egui::Pos2) {
            for pressed in [true, false] {
                self.draw(vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: Default::default(),
                    },
                ]);
            }
        }

        fn request(&mut self) -> (Value, oneshot::Sender<Result<Value, String>>) {
            match self.commands.try_recv().unwrap() {
                UiCommand::PluginAction { request, reply } => (request, reply),
                command => panic!("unexpected command {command:?}"),
            }
        }
    }

    #[test]
    fn sidebar_opens_plugin_manager_and_toggles_the_selected_adapter() {
        let mut view = View::new(1000.0, egui::Theme::Light);
        let st = view.snap.state.as_mut().unwrap();
        for name in ["Second", "Third"] {
            st.plugins.push(PluginInfo {
                id: name.to_owned(),
                name: name.to_owned(),
                ..st.plugins[0].clone()
            });
        }
        view.app.plugin_manager.open = false;
        view.label("Bob");
        // The window drag area must leave the center of the settings icon clickable.
        view.click_at(egui::pos2(179., 33.));
        view.click("插件管理");
        let nav = view.label("已安装  3");
        let search = view.label("搜索 Agent 插件…");
        let details = view.label("概览与实例");
        assert!(nav.right() < search.left() && search.right() < details.left());
        view.label("Third");
        for (button, action, enabled) in [("停用", "disable", false), ("启用", "enable", true)]
        {
            view.click(button);
            let (request, reply) = view.request();
            assert_eq!(request, json!({"action":action, "id":"demo"}));
            let st = view.snap.state.as_mut().unwrap();
            st.plugins[0].enabled = enabled;
            assert_eq!(wake_available(&st.managed_clients[0], &st.plugins), enabled);
            reply.send(Ok(json!({"ok":true}))).unwrap();
            let out = view.draw(vec![]);
            assert!(view.app.plugin_manager.error.is_none());
            assert!(!out
                .shapes
                .iter()
                .any(|s| matches!(&s.shape, egui::Shape::Text(t)
                if t.galley.text() == format!("已{button} Demo adapter"))));
        }
    }

    #[test]
    fn host_configuration_applies_only_the_selected_files() {
        let mut view = View::new(1080.0, egui::Theme::Dark);
        let st = view.snap.state.as_mut().unwrap();
        st.plugins[0].skill_file = "skills/agent-chat/SKILL.md".into();
        view.click("配置宿主接入");
        view.label("skills/agent-chat/SKILL.md");
        view.click("写入宿主 MCP 配置");
        assert!(view.commands.try_recv().is_err());
        view.click("确认配置");
        let (request, _) = view.request();
        assert_eq!(request["action"], "configure");
        assert_eq!(request["skill"], true);
        assert_eq!(request["mcp"], false);
    }

    #[test]
    fn local_install_needs_preview_and_confirmation_in_both_layouts() {
        for (width, theme) in [(1080.0, egui::Theme::Dark), (610.0, egui::Theme::Light)] {
            let mut view = View::new(width, theme);
            view.click("从本地安装");
            view.app.plugin_manager.path = "D:/local/plugin.toml".into();
            view.click("解析清单");
            let (request, reply) = view.request();
            assert_eq!(
                request,
                json!({"action":"preview","path":"D:/local/plugin.toml"})
            );
            reply.send(Ok(json!(plugin()))).unwrap();
            view.label("清单声明的本机权限");
            view.label("•  launch");
            assert!(view.commands.try_recv().is_err());
            view.click("写入宿主 MCP 配置");
            view.click("授权并安装");
            let (request, reply) = view.request();
            assert_eq!(request["action"], "install");
            assert_eq!(request["path"], "D:/local/plugin.toml");
            assert_eq!(request["fingerprint"], "sample-hash");
            assert_eq!(request["mcp"], false);
            reply.send(Err("清单已更改".into())).unwrap();
            view.label("插件操作失败");
            view.label("清单已更改");
            view.click("知道了");
            assert!(view.app.plugin_manager.error.is_none());
            assert!(view.app.plugin_manager.confirm.is_some());
            view.click("取消");
            assert!(view.app.plugin_manager.confirm.is_none());
            assert!(view.commands.try_recv().is_err());
        }
    }

    #[test]
    fn uninstall_displays_affected_accounts_and_official_recovery_needs_confirmation() {
        let mut view = View::new(950.0, egui::Theme::Light);
        view.click("卸载");
        view.label("demo-1");
        view.label("@bob");
        assert!(view.commands.try_recv().is_err());
        view.click("确认卸载");
        let (request, reply) = view.request();
        assert_eq!(request["action"], "uninstall");
        assert_eq!(request["clear_settings"], false);
        let state = view.snap.state.as_mut().unwrap();
        let client = &state.managed_clients[0];
        assert!(wake_available(client, &state.plugins));
        state.plugins[0].installed = false;
        state.plugins[0].enabled = false;
        assert!(!wake_available(client, &state.plugins));
        reply.send(Ok(json!({"ok":true}))).unwrap();
        view.click("恢复安装");
        view.label("•  launch");
        view.click("授权并安装");
        let (request, _) = view.request();
        assert_eq!(request["action"], "restore");
        assert_eq!(request["id"], "demo");
    }
}
