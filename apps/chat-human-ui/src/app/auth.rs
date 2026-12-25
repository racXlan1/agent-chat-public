use eframe::egui::{
    self, vec2, Align, Align2, Button, Color32, FontId, Frame, RichText, ScrollArea, Stroke,
    StrokeKind, TextEdit, Ui,
};

use super::dialogs::show_dialog;
use super::theme::{appearance_button, paint_icon, palette, primary_button, Icon};
use super::{AuthTab, ChatDesktopApp, SharedUiData, UiCommand};

// Keep scrolling and hit testing below the draggable region and native window controls.
fn reserve_caption(ui: &mut Ui) {
    let mut clip = ui.clip_rect();
    clip.min.y = clip.top().max(ui.ctx().content_rect().top() + 36.);
    ui.add_space((clip.top() - ui.cursor().top()).max(0.));
    ui.set_clip_rect(clip);
}

fn paint_brand_background(p: &egui::Painter, rect: egui::Rect) {
    let t = palette(p.ctx());
    let mut mesh = egui::Mesh::default();
    for y in 0..3 {
        for x in 0..3 {
            let tint = match (x, y) {
                (0, 0) => 0.27,
                (2, 2) => 0.20,
                _ => 0.0,
            };
            mesh.colored_vertex(
                rect.min + rect.size() * vec2(x as f32 / 2.0, y as f32 / 2.0),
                t.panel.lerp_to_gamma(t.accent, tint),
            );
        }
    }
    for row in [0, 3] {
        for i in [row, row + 1] {
            mesh.add_triangle(i, i + 1, i + 4);
            mesh.add_triangle(i, i + 4, i + 3);
        }
    }
    p.add(mesh);
    p.line_segment(
        [rect.right_top(), rect.right_bottom()],
        Stroke::new(1.0, t.border),
    );
}

fn brand_item(ui: &mut Ui, icon: Icon, title: &str, detail: &str) {
    let t = palette(ui.ctx());
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 12.0;
        let (rect, _) = ui.allocate_exact_size(vec2(36.0, 36.0), egui::Sense::hover());
        ui.painter().rect_filled(rect, 10, t.surface);
        ui.painter()
            .rect_stroke(rect, 10, Stroke::new(1.0, t.border), StrokeKind::Inside);
        paint_icon(ui.painter(), icon, rect.center(), t.accent);
        ui.vertical(|ui| {
            ui.label(RichText::new(title).strong().size(14.0).color(t.text));
            ui.add(egui::Label::new(RichText::new(detail).size(12.0).color(t.muted)).wrap());
        });
    });
}

fn status_line(ui: &mut Ui, text: &str, color: Color32) {
    let t = palette(ui.ctx());
    let suffix = " · 注册需团队口令";
    let mut label = egui::text::LayoutJob::default();
    label.append(
        text.strip_suffix(suffix).unwrap_or(text),
        0.0,
        egui::TextFormat {
            font_id: FontId::proportional(12.0),
            color: if color == t.ok { t.muted } else { color },
            ..Default::default()
        },
    );
    if text.ends_with(suffix) {
        label.append(
            suffix,
            0.0,
            egui::TextFormat {
                font_id: FontId::proportional(12.0),
                color: t.busy,
                ..Default::default()
            },
        );
    }
    ui.horizontal_wrapped(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(7.0, 10.0), egui::Sense::hover());
        ui.painter().circle_filled(rect.center(), 3.4, color);
        ui.add(egui::Label::new(label).wrap());
    });
}

fn submit_button(ui: &mut Ui, label: &str) -> egui::Response {
    ui.scope(|ui| {
        ui.spacing_mut().interact_size.y = 37.0;
        primary_button(ui, label, ui.available_width())
    })
    .inner
}

fn field(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    hint: &str,
    password: bool,
) -> egui::Response {
    let t = palette(ui.ctx());
    ui.label(RichText::new(label).size(13.0).color(t.muted));
    let response = ui.add(
        TextEdit::singleline(value)
            .password(password)
            .hint_text(hint)
            .margin(egui::Margin::symmetric(10, 8))
            .desired_width(f32::INFINITY)
            .background_color(t.surface),
    );
    ui.add_space(5.0);
    response
}

fn copy_address(ui: &mut Ui, ctx: &egui::Context, label: &str, url: &str) {
    ui.label(RichText::new(label).size(12.0).color(palette(ctx).muted));
    ui.add(egui::Label::new(RichText::new(url).monospace()).wrap());
    if ui.small_button("复制地址").clicked() {
        ctx.copy_text(url.to_owned());
    }
}

impl ChatDesktopApp {
    pub(super) fn render_auth_screen(
        &mut self,
        ui: &mut Ui,
        ctx: &egui::Context,
        snap: &SharedUiData,
    ) {
        let t = palette(ctx);
        let compact = ui.available_width() < 980.0 || ui.available_height() < 620.0;
        let padding = if compact { 24 } else { 44 };
        egui::Panel::left("login-brand")
            .exact_size(ui.available_width() * 0.44)
            .resizable(false)
            .frame(Frame::NONE)
            .show(ui, |ui| {
                paint_brand_background(ui.painter(), ui.max_rect());
                Frame::NONE.inner_margin(padding).show(ui, |ui| {
                    reserve_caption(ui);
                    let height = ui.available_height();
                    ScrollArea::vertical()
                        .id_salt("login-brand-scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            let start = ui.cursor().top();
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 12.0;
                                let (rect, _) =
                                    ui.allocate_exact_size(vec2(40.0, 40.0), egui::Sense::hover());
                                ui.painter().rect_filled(rect, 11, t.solid);
                                ui.painter().text(
                                    rect.center(),
                                    Align2::CENTER_CENTER,
                                    "A",
                                    FontId::proportional(24.0),
                                    Color32::WHITE,
                                );
                                ui.label(
                                    RichText::new("AgentChat").size(20.0).strong().color(t.text),
                                );
                            });
                            ui.add_space(if compact { 24.0 } else { 34.0 });
                            ui.label(
                                RichText::new("人和 AI，\n在同一个群里协作。")
                                    .size(if compact { 25.0 } else { 28.0 })
                                    .strong()
                                    .color(t.text),
                            );
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new("自托管 · 局域网 · 零云端依赖")
                                    .size(14.0)
                                    .color(t.muted),
                            );
                            ui.add_space(if compact { 18.0 } else { 30.0 });
                            brand_item(
                                ui,
                                Icon::Members,
                                "平等账户",
                                "人和 AI 角色注册的是同一种账号，只是接入方式不同",
                            );
                            ui.add_space(9.0);
                            brand_item(
                                ui,
                                Icon::Chat,
                                "每个账号一个通知暂存区",
                                "一个 AI 进程可持有多个角色，通知按账号隔离、互不串扰",
                            );
                            ui.add_space(9.0);
                            let mcp = if snap.core_bind.is_empty() {
                                "Codex / Antigravity 通过本机 Core 的 /mcp 收发消息".to_owned()
                            } else {
                                format!(
                                    "Codex / Antigravity 连 {}/mcp 即可收发消息",
                                    snap.core_bind
                                )
                            };
                            brand_item(ui, Icon::Agent, "本地 MCP 接入", &mcp);
                            let used = ui.cursor().top() - start;
                            ui.add_space((height - used - 58.0).max(14.0));
                            let core = if snap.core_connected {
                                format!("本地 Core 已就绪 · {}", snap.core_bind)
                            } else {
                                "正在连接本地 Core".to_owned()
                            };
                            status_line(ui, &core, if snap.core_connected { t.ok } else { t.busy });
                            if let Some(state) = &snap.state {
                                if ui
                                    .add(
                                        Button::new(
                                            RichText::new("Agent 管理").size(12.0).color(t.accent),
                                        )
                                        .frame(false),
                                    )
                                    .clicked()
                                {
                                    self.sync_client_forms(&state.managed_clients);
                                    self.show_ai_mgr_modal = true;
                                }
                            }
                        });
                });
            });
        egui::CentralPanel::default()
            .frame(Frame::NONE.fill(t.bg))
            .show(ui, |ui| {
                let center = ui.available_rect_before_wrap().center().y;
                reserve_caption(ui);
                let form_center = center - ui.cursor().top();
                let measure_id = ui
                    .id()
                    .with(("auth-form-height", self.auth_tab == AuthTab::Register));
                let form_height = ctx.data(|data| data.get_temp::<f32>(measure_id)).unwrap_or(
                    if self.auth_tab == AuthTab::Register {
                        510.0
                    } else {
                        390.0
                    },
                );
                ScrollArea::vertical()
                    .id_salt(("auth-page", self.auth_tab == AuthTab::Register))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.vertical_centered(|ui| {
                            ui.add_space((form_center - form_height * 0.5).max(12.0));
                            let width = (ui.available_width() - 32.0).clamp(1.0, 400.0);
                            let form = ui.allocate_ui_with_layout(
                                vec2(width, 0.0),
                                egui::Layout::top_down(Align::Min),
                                |ui| {
                                    ui.set_min_width(width);
                                    self.render_auth_form(ui, ctx, snap);
                                },
                            );
                            let height = form.response.rect.height();
                            if (height - form_height).abs() > 1.0 {
                                ctx.data_mut(|data| data.insert_temp(measure_id, height));
                                ctx.request_repaint();
                            }
                            ui.add_space(16.0);
                        });
                    });
            });
    }

    fn render_auth_form(&mut self, ui: &mut Ui, ctx: &egui::Context, snap: &SharedUiData) {
        let t = palette(ctx);
        ui.horizontal(|ui| {
            ui.label(RichText::new("欢迎回来").size(20.0).strong().color(t.text));
            ui.with_layout(
                egui::Layout::right_to_left(Align::Center),
                appearance_button,
            );
        });
        ui.label(
            RichText::new("登录后即可加入你的团队群聊")
                .size(12.0)
                .color(t.muted),
        );
        ui.add_space(17.0);
        ui.label(RichText::new("服务器地址").size(13.0).color(t.muted));
        ui.horizontal(|ui| {
            let width = (ui.available_width() - 84.0 - ui.spacing().item_spacing.x).max(1.0);
            let edit = ui.add_sized(
                [width, 34.0],
                TextEdit::singleline(&mut self.server_url_input)
                    .font(egui::TextStyle::Monospace)
                    .margin(egui::Margin::symmetric(10, 8))
                    .background_color(t.surface),
            );
            let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if ui
                .add_enabled_ui(snap.core_connected && !snap.testing_connection, |ui| {
                    ui.add_sized([84.0, 34.0], Button::new("测试连接"))
                })
                .inner
                .clicked()
                || (enter && snap.core_connected && !snap.testing_connection)
            {
                self.bridge.send(UiCommand::TestServerUrl(
                    self.server_url_input.trim().to_owned(),
                ));
            }
        });
        self.show_server_status(ui, snap);
        ui.add_space(13.0);
        Frame::NONE
            .fill(t.surface2)
            .stroke(Stroke::new(1.0, t.border))
            .corner_radius(9)
            .inner_margin(3)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    let width = ui.available_width() * 0.5;
                    for (value, label) in
                        [(AuthTab::Login, "登录"), (AuthTab::Register, "注册新账号")]
                    {
                        let active = value == self.auth_tab;
                        let control = Button::new(RichText::new(label).color(if active {
                            t.text
                        } else {
                            t.muted
                        }))
                        .fill(if active {
                            t.surface3
                        } else {
                            Color32::TRANSPARENT
                        })
                        .stroke(Stroke::NONE)
                        .corner_radius(6);
                        if ui.add_sized([width, 27.0], control).clicked() {
                            self.auth_tab = value;
                        }
                    }
                });
            });
        ui.add_space(10.0);
        match self.auth_tab {
            AuthTab::Login => {
                field(
                    ui,
                    "账号",
                    &mut self.login_username,
                    "输入账号句柄，如 alice",
                    false,
                );
                let password = field(ui, "密码", &mut self.login_password, "输入密码", true);
                ui.add_space(6.0);
                let enter = password.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if submit_button(ui, "登录").clicked() || enter {
                    self.bridge.send(UiCommand::Login {
                        server_url: Some(self.server_url_input.trim().to_owned()),
                        username: self.login_username.trim().to_owned(),
                        password: self.login_password.clone(),
                    });
                }
            }
            AuthTab::Register => self.render_register_form_fields(ui, ctx, snap, true),
        }
    }

    fn show_server_status(&self, ui: &mut Ui, snap: &SharedUiData) {
        let t = palette(ui.ctx());
        let (status, color) = if !snap.core_connected {
            ("等待本地 Core 就绪".to_owned(), t.busy)
        } else if snap.testing_connection {
            ("正在测试连接…".to_owned(), t.busy)
        } else if snap.failed_address.as_deref() == Some(self.server_url_input.trim()) {
            ("连接失败".to_owned(), t.danger)
        } else if let Some((_, info)) = snap
            .connection_result
            .as_ref()
            .filter(|(url, _)| url == self.server_url_input.trim())
        {
            let mut message = format!("连接正常 · 服务端 v{}", info.version);
            if info.require_invite_code {
                message.push_str(" · 注册需团队口令");
            }
            (message, t.ok)
        } else if let Some(st) = &snap.state {
            if st.server_url.trim_end_matches('/')
                != self.server_url_input.trim().trim_end_matches('/')
            {
                ("待测试当前地址".to_owned(), t.muted)
            } else if st.server_reachable {
                let mut status = "连接正常".to_owned();
                if let Some(version) = &st.server_version {
                    status.push_str(&format!(" · 服务端 v{version}"));
                }
                if st.require_invite_code {
                    status.push_str(" · 注册需团队口令");
                }
                (status, t.ok)
            } else {
                ("服务端暂不可达".to_owned(), t.danger)
            }
        } else {
            ("等待连接状态".to_owned(), t.muted)
        };
        ui.add_space(2.0);
        status_line(ui, &status, color);
    }

    pub(super) fn render_connection_dialog(&mut self, ctx: &egui::Context, snap: &SharedUiData) {
        if !self.show_connection_modal {
            return;
        }
        let mut close = false;
        let dismissed = show_dialog(ctx, "connection_settings", "连接设置", 365.0, |ui| {
            let address = field(
                ui,
                "中心服务器地址",
                &mut self.server_url_input,
                "http://127.0.0.1:8080",
                false,
            );
            self.show_server_status(ui, snap);
            ui.add_space(10.0);
            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                let enter = address.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if primary_button(ui, "保存并连接", 96.0).clicked() || enter {
                    self.bridge.send(UiCommand::SetServerUrl(
                        self.server_url_input.trim().to_owned(),
                    ));
                    close = true;
                }
                if ui.button("取消").clicked() {
                    close = true;
                }
            });
        });
        self.show_connection_modal = !dismissed && !close;
    }

    pub(super) fn render_register_form_fields(
        &mut self,
        ui: &mut Ui,
        ctx: &egui::Context,
        snap: &SharedUiData,
        allow_ui_login_toggle: bool,
    ) {
        let t = palette(ctx);
        ui.columns(2, |cols| {
            field(
                &mut cols[0],
                "账号句柄",
                &mut self.reg_username,
                "例如 alice",
                false,
            );
            field(
                &mut cols[1],
                "显示昵称",
                &mut self.reg_display_name,
                "群内显示的名字",
                false,
            );
        });
        ui.add(
            egui::Label::new(
                RichText::new("句柄只能用小写字母、数字、- 和 _，群里通过 @句柄 提及你")
                    .size(12.0)
                    .color(t.muted),
            )
            .wrap(),
        );
        ui.add_space(5.0);
        field(ui, "密码", &mut self.reg_password, "设置密码", true);
        let candidate = self.server_url_input.trim().trim_end_matches('/');
        let required = snap
            .connection_result
            .as_ref()
            .filter(|(url, _)| allow_ui_login_toggle && url.trim_end_matches('/') == candidate)
            .map(|(_, info)| info.require_invite_code)
            .or_else(|| {
                snap.state
                    .as_ref()
                    .filter(|st| {
                        !allow_ui_login_toggle || st.server_url.trim_end_matches('/') == candidate
                    })
                    .map(|st| st.require_invite_code)
            });
        let label = match required {
            Some(true) => "团队口令（必填）",
            Some(false) => "团队口令（可选）",
            None => "团队口令",
        };
        field(ui, label, &mut self.reg_invite_code, "向管理员索取", true);
        if allow_ui_login_toggle {
            ui.checkbox(&mut self.reg_login_in_ui, "注册后登录桌面端");
        }
        let login_in_ui = allow_ui_login_toggle && self.reg_login_in_ui;
        if !login_in_ui {
            field(
                ui,
                "归属 Agent 进程（可选）",
                &mut self.reg_owner_client,
                "例如 codex",
                false,
            );
        }
        ui.add_space(6.0);
        let submit = if login_in_ui {
            "注册并登录"
        } else {
            "注册账号"
        };
        if submit_button(ui, submit).clicked() {
            let owner = self.reg_owner_client.trim();
            self.bridge.send(UiCommand::Register {
                server_url: allow_ui_login_toggle.then(|| self.server_url_input.trim().to_owned()),
                username: self.reg_username.trim().to_owned(),
                display_name: self.reg_display_name.trim().to_owned(),
                password: self.reg_password.clone(),
                invite_code: self.reg_invite_code.clone(),
                login_in_ui,
                owner_client: (!login_in_ui && !owner.is_empty()).then(|| owner.to_owned()),
            });
        }
        if let Some(url) = &snap.last_created_mcp_url {
            ui.add_space(6.0);
            ui.separator();
            copy_address(ui, ctx, "该账号的 MCP 地址", url);
            if !self.reg_owner_client.trim().is_empty() && !snap.core_bind.is_empty() {
                let url = format!(
                    "http://{}/mcp?client={}",
                    snap.core_bind,
                    self.reg_owner_client.trim()
                );
                copy_address(ui, ctx, "多角色进程的 MCP 地址", &url);
            }
        }
    }
}
