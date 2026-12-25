use super::{Dialog, Loaded, Repository, RoomSummary};
use crate::app::theme::{self, icon_button, paint_icon, Icon};
use crate::core_client::{CoreBridge, UiCommand};
use chat_protocol::normalize_github_repo;
use egui::{
    vec2, Align, Color32, Context, Frame, Layout, Margin, RichText, Sense, Stroke, StrokeKind,
    TextEdit, Ui,
};

#[cfg(test)]
mod tests;

fn modal(ctx: &Context, mode: Dialog, title: &str, draw: impl FnOnce(&mut Ui, bool)) -> bool {
    let t = theme::palette(ctx);
    let screen = ctx.content_rect();
    let danger = matches!(mode, Dialog::Clear(_) | Dialog::Unbind);
    let dark = ctx.theme() == egui::Theme::Dark;
    let modal = egui::Modal::new(egui::Id::new(("repository_action", title)))
        .backdrop_color(if dark {
            Color32::from_rgba_unmultiplied(5, 7, 17, 156)
        } else {
            Color32::from_rgba_unmultiplied(19, 27, 52, 66)
        })
        .frame(
            Frame::new()
                .fill(t.bg)
                .corner_radius(18)
                .shadow(egui::epaint::Shadow {
                    offset: [0, if dark { 10 } else { 8 }],
                    blur: if dark { 34 } else { 30 },
                    spread: 0,
                    color: if dark {
                        Color32::from_black_alpha(85)
                    } else {
                        Color32::from_rgba_unmultiplied(31, 37, 65, 26)
                    },
                })
                .stroke((1., t.border))
                .inner_margin(Margin {
                    left: 27,
                    right: 27,
                    top: 26,
                    bottom: 24,
                }),
        )
        .show(ctx, |ui| {
            ui.set_width((screen.width() - 86.).clamp(1., 399.));
            ui.set_max_height((screen.height() - 84.).max(40.));
            ui.spacing_mut().item_spacing.y = 0.;
            let layer = ui.layer_id();
            let opening = ui.memory(|m| !m.areas().visible_last_frame(&layer));
            let close = ui
                .horizontal_top(|ui| {
                    let (tile, _) = ui.allocate_exact_size(vec2(44., 44.), Sense::hover());
                    let p = ui.painter();
                    let rose = if dark {
                        Color32::from_rgb(67, 37, 47)
                    } else {
                        Color32::from_rgb(255, 234, 237)
                    };
                    p.rect_filled(tile, 13, if danger { rose } else { t.accent_soft });
                    let icon = match mode {
                        Dialog::Clear(_) => Icon::Trash,
                        Dialog::Unbind => Icon::Link,
                        _ => Icon::Github,
                    };
                    paint_icon(
                        p,
                        icon,
                        tile.center(),
                        if danger { t.danger } else { t.accent },
                    );
                    ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                        icon_button(ui, Icon::Close, "关闭").clicked()
                    })
                    .inner
                })
                .inner;
            ui.add_space(16.);
            ui.label(
                RichText::new(title)
                    .font(theme::strong_font(ui, 19.))
                    .line_height(Some(27.5))
                    .color(t.text),
            );
            ui.add_space(8.);
            draw(ui, opening);
            close
        });
    modal.inner || modal.should_close()
}

// Use a single wrapping label so emphasizing a name never splits the sentence.
fn paragraph(ui: &mut Ui, parts: &[(&str, bool)], size: f32) {
    let t = theme::palette(ui.ctx());
    let mut job = egui::text::LayoutJob::default();
    for &(part, strong) in parts {
        job.append(
            part,
            0.,
            egui::TextFormat {
                font_id: if strong {
                    theme::strong_font(ui, size)
                } else {
                    egui::FontId::proportional(size)
                },
                color: if strong { t.text } else { t.muted },
                line_height: Some(size * if size < 13.5 { 1.6 } else { 1.8 }),
                ..Default::default()
            },
        );
    }
    ui.add(egui::Label::new(job).wrap());
}

fn field_style(ui: &Ui, field: &egui::Response, opening: bool) {
    if opening {
        field.request_focus();
    }
    if field.has_focus() {
        let accent = theme::palette(ui.ctx()).accent;
        ui.painter().rect_stroke(
            field.rect.expand(1.5),
            10,
            (3., accent.gamma_multiply(0.09)),
            StrokeKind::Middle,
        );
        ui.painter()
            .rect_stroke(field.rect, 8, (1., accent), StrokeKind::Inside);
    }
}

struct FormState {
    enabled: bool,
    validate_address: bool,
    authorize: bool,
}

impl Repository {
    fn binding_fields(&mut self, ui: &mut Ui, room_name: &str, opening: bool) -> FormState {
        let t = theme::palette(ui.ctx());
        if let Some(bound) = &self.bound {
            paragraph(
                ui,
                &[
                    (&format!("「{room_name}」当前关联 "), false),
                    (bound, true),
                    ("。更换后，历史消息中的仓库链接仍指向原地址。", false),
                ],
                13.5,
            );
        } else {
            paragraph(
                ui,
                &[
                    ("绑定后，「", false),
                    (room_name, true),
                    ("」成员可在群内查看 Issue 和 PR。", false),
                ],
                13.5,
            );
        }
        ui.add_space(15.);
        ui.label(
            RichText::new("仓库地址")
                .font(theme::strong_font(ui, 13.))
                .color(t.text),
        );
        let field = ui.add(
            TextEdit::singleline(&mut self.address)
                .id_salt("github_repository_address")
                .desired_width(f32::INFINITY)
                .font(egui::FontId::proportional(14.))
                .text_color(t.text)
                .margin(Margin {
                    left: 36,
                    right: 11,
                    top: 11,
                    bottom: 11,
                })
                .hint_text("仓库所有者/仓库名 或 GitHub 链接"),
        );
        paint_icon(
            ui.painter(),
            Icon::Link,
            field.rect.left_center() + vec2(18., 0.),
            t.faint,
        );
        field_style(ui, &field, opening);
        if field.changed() {
            self.checked = None;
            self.pending = None;
            self.form_error = None;
        }
        let parsed = normalize_github_repo(&self.address);
        let same = parsed.as_ref().is_ok_and(|repo| {
            self.bound
                .as_ref()
                .is_some_and(|bound| repo.eq_ignore_ascii_case(bound))
        });
        let enabled = parsed.is_ok() && !same;
        // Enter in the address field may verify, but never bind the repository.
        let validate_address = field.lost_focus()
            && !field.changed()
            && self.checked.is_none()
            && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let (hint, color) = match &parsed {
            _ if same => ("这个仓库已绑定。", t.faint),
            Err(reason) if !self.address.trim().is_empty() => (reason.as_str(), t.danger),
            _ => ("支持 owner/repo 或 https://github.com/owner/repo", t.faint),
        };
        ui.label(RichText::new(hint).size(12.).color(color));
        if let Ok(name) = parsed {
            let checked = self
                .checked
                .as_ref()
                .filter(|checked| name.eq_ignore_ascii_case(&checked.full_name));
            let subtitle = match checked {
                Some(repo) if repo.private => "私有仓库 · 当前账号可访问",
                Some(_) => "公开仓库 · 可访问",
                None if same => "当前群聊已绑定",
                None if self.pending.is_some() => "正在验证仓库权限…",
                None => "待验证 · 尚未确认访问权限",
            };
            preview(
                ui,
                checked.map_or(&name, |r| &r.full_name),
                subtitle,
                checked.is_some(),
                false,
            );
        }
        note(
            ui,
            "群成员都能看到仓库名。查看私有内容需要各自的 GitHub 权限。凭据仅保存在本机。",
        );
        let authorize = self.checked.is_none() && ui.link("管理我的 GitHub 授权").clicked();
        FormState {
            enabled,
            validate_address,
            authorize,
        }
    }

    fn token_fields(&mut self, ui: &mut Ui, opening: bool) {
        ui.label("公开仓库可以直接浏览。查看私有内容时，请使用有仓库访问权限的个人令牌。");
        ui.hyperlink_to(
            "在 GitHub 创建细粒度令牌",
            "https://github.com/settings/personal-access-tokens/new",
        );
        ui.label("选择要访问的仓库，授予 Issues 和 Pull requests 只读权限。");
        let field = ui.add_enabled(
            self.pending.is_none(),
            TextEdit::singleline(&mut *self.token)
                .id_salt("github_personal_token")
                .password(true)
                .margin(egui::Margin::symmetric(9, 7))
                .desired_width(f32::INFINITY)
                .hint_text("GitHub 个人访问令牌"),
        );
        field_style(ui, &field, opening);
        if field.changed() {
            self.form_error = None;
        }
        // A masked text edit still keeps cleartext in its undo history.
        if let Some(mut state) = TextEdit::load_state(ui.ctx(), field.id) {
            state.clear_undoer();
            state.store(ui.ctx(), field.id);
        }

        #[cfg(windows)]
        note(
            ui,
            "验证后保存在本机 Windows 凭据管理器，仅由桌面客户端发往 GitHub。",
        );
        #[cfg(not(windows))]
        note(ui, "本次登录期间使用，仅由桌面客户端发往 GitHub。");
    }

    pub(in crate::app) fn dialog(
        &mut self,
        ctx: &Context,
        bridge: &CoreBridge,
        room: &RoomSummary,
    ) {
        let owner = self
            .user
            .as_ref()
            .is_some_and(|user| user.account == room.created_by);
        self.render_dialog(ctx, bridge, owner, &room.name);
    }

    pub(in crate::app) fn authorization_dialog(&mut self, ctx: &Context, bridge: &CoreBridge) {
        if self.dialog == Some(Dialog::Authorize) {
            self.render_dialog(ctx, bridge, false, "");
        }
    }

    fn render_dialog(&mut self, ctx: &Context, bridge: &CoreBridge, owner: bool, room_name: &str) {
        let Some(mode) = self.dialog else {
            if self.open && self.show_failure {
                if let Some(err) = &self.error {
                    if crate::app::feedback::error_dialog(
                        ctx,
                        "github_error",
                        "无法读取 GitHub",
                        &err.to_string(),
                    ) {
                        self.show_failure = false;
                    }
                }
            }
            return;
        };
        if mode == Dialog::Authorize
            && bridge.worker.is_some()
            && self.client.is_none()
            && self.form_error.is_none()
        {
            if let Err(err) = self.init_client() {
                self.form_error = Some(err.to_string());
            }
        }
        if matches!(mode, Dialog::Bind | Dialog::Unbind) && !owner {
            self.pending = None;
            self.checked = None;
            self.finish_dialog();
            return;
        }
        let (title, action) = match mode {
            Dialog::Clear(_) => ("清空我的聊天记录？", "确认清空"),
            Dialog::Unbind => ("解除仓库绑定？", "解除绑定"),
            Dialog::Bind if self.checked.is_none() => (
                if self.bound.is_some() {
                    "更换 GitHub 仓库"
                } else {
                    "绑定 GitHub 仓库"
                },
                "验证仓库",
            ),
            Dialog::Bind if self.bound.is_some() => ("更换 GitHub 仓库", "确认更换"),
            Dialog::Bind => ("绑定 GitHub 仓库", "绑定仓库"),
            Dialog::Authorize if self.authorized() => ("我的 GitHub 授权", "断开授权"),
            Dialog::Authorize => ("连接 GitHub 账号", "验证并保存"),
        };
        let destructive = matches!(mode, Dialog::Clear(_) | Dialog::Unbind)
            || (mode == Dialog::Authorize && self.authorized());
        let t = theme::palette(ctx);
        let mut cancel = false;
        let mut submit = false;
        let mut authorize = false;
        let close = modal(ctx, mode, title, |ui, opening| {
            // Keep the actions in view at minimum size, even after a long error.
            let form = egui::ScrollArea::vertical()
                .id_salt(("repository_form", title))
                .max_height((ctx.content_rect().height() - 243.).max(90.))
                .auto_shrink([false, true])
                .show(ui, |ui| self.contents(ui, mode, room_name, opening))
                .inner;
            authorize = form.authorize;
            let loading =
                self.pending.is_some() && matches!(mode, Dialog::Bind | Dialog::Authorize);
            ui.add_space(26.);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.;
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let button = egui::Button::new(
                        RichText::new(if loading { "验证中…" } else { action })
                            .color(Color32::WHITE),
                    )
                    .min_size(egui::vec2(86., 36.))
                    .stroke(Stroke::NONE)
                    .corner_radius(8)
                    .fill(if destructive {
                        Color32::from_rgb(216, 59, 76)
                    } else {
                        t.solid
                    });
                    submit = ui.add_enabled(form.enabled && !loading, button).clicked()
                        || (form.enabled && !loading && form.validate_address);
                    let secondary = ui.add_sized(
                        [78., 36.],
                        egui::Button::new(RichText::new("取消").color(t.text))
                            .fill(t.surface)
                            .stroke((1., t.border_strong))
                            .corner_radius(8),
                    );
                    if opening && destructive {
                        secondary.request_focus();
                    }
                    cancel = secondary.clicked();
                })
            });
        });
        if cancel || close {
            if matches!(mode, Dialog::Bind | Dialog::Authorize) {
                self.pending = None;
                self.form_error = None;
            }
            self.finish_dialog();
        } else if authorize {
            self.show_dialog(Dialog::Authorize);
        } else if submit {
            self.submit(ctx, bridge, mode);
        }
    }

    fn contents(&mut self, ui: &mut Ui, mode: Dialog, room_name: &str, opening: bool) -> FormState {
        let t = theme::palette(ui.ctx());
        let mut result = FormState {
            enabled: true,
            authorize: false,
            validate_address: false,
        };
        ui.set_min_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 7.;
        ui.style_mut().visuals.override_text_color = Some(t.muted);
        match mode {
            Dialog::Clear(_) => {
                paragraph(
                    ui,
                    &[
                        ("将清空你在「", false),
                        (room_name, true),
                        ("」中的所有历史消息，包括未读消息和提及提醒。", false),
                    ],
                    13.5,
                );
                notice(
                    ui,
                    Icon::Devices,
                    &[
                        ("这会同步到你登录此账号的", false),
                        ("所有设备", true),
                        ("。其他群成员仍可查看原记录。", false),
                    ],
                );
                paragraph(
                    ui,
                    &[("清空后无法恢复。打开此窗口后收到的新消息会保留。", false)],
                    13.5,
                );
            }
            Dialog::Unbind => {
                paragraph(
                    ui,
                    &[
                        ("「", false),
                        (room_name, true),
                        ("」将移除 ", false),
                        (self.bound.as_deref().unwrap_or_default(), true),
                        (" 的入口。之前发到群里的链接和编号仍指向原仓库。", false),
                    ],
                    13.5,
                );
            }
            Dialog::Bind => {
                result = self.binding_fields(ui, room_name, opening);
            }
            Dialog::Authorize if self.authorized() => {
                let login = self
                    .client
                    .as_ref()
                    .and_then(|c| c.login())
                    .unwrap_or("GitHub");
                preview(ui, login, "本机账号 · 只读访问", true, true);
                paragraph(
                    ui,
                    &[(
                        "断开后将移除本机该账号的 GitHub 凭据和当前预览，保留群内的仓库绑定。",
                        false,
                    )],
                    13.5,
                );
            }
            Dialog::Authorize => {
                self.token_fields(ui, opening);
                result.enabled = !self.token.trim().is_empty();
            }
        }
        if !matches!(mode, Dialog::Clear(_) | Dialog::Unbind) {
            let warning_id = ui.id().with("form_error_visible");
            let had_warning = ui.data_mut(|d| {
                let had = d.get_temp::<bool>(warning_id).unwrap_or(false);
                d.insert_temp(warning_id, self.form_error.is_some());
                had
            });
            if let Some(message) = &self.form_error {
                let warning =
                    ui.add(egui::Label::new(RichText::new(message).color(t.danger)).wrap());
                if !had_warning {
                    warning.scroll_to_me(Some(Align::Max));
                }
            }
        }

        result
    }

    fn submit(&mut self, ctx: &Context, bridge: &CoreBridge, mode: Dialog) {
        let user = self.user.as_ref().unwrap();
        let room_id = self.room_id;
        let account_id = user.account;
        let server_url = user.server.clone();
        match mode {
            Dialog::Clear(through_message_id) => {
                ctx.data_mut(|d| {
                    d.remove::<String>(egui::Id::new(("message_search", account_id, room_id)))
                });
                bridge.send(UiCommand::ClearRoomHistory {
                    server_url,
                    account_id,
                    room_id,
                    through_message_id,
                });
            }
            Dialog::Bind if self.checked.is_none() => {
                let Ok(repo) = normalize_github_repo(&self.address) else {
                    return;
                };
                self.request(ctx, bridge, move |client| async move {
                    client.repository(&repo).await.map(Loaded::Checked)
                });
                return;
            }
            Dialog::Bind | Dialog::Unbind => {
                let github_repo = if mode == Dialog::Bind {
                    let Some(checked) = self.checked.take() else {
                        return;
                    };
                    if !normalize_github_repo(&self.address)
                        .is_ok_and(|repo| repo.eq_ignore_ascii_case(&checked.full_name))
                    {
                        self.form_error = Some("仓库地址已更改，请重新验证。".into());
                        return;
                    }
                    Some(checked.full_name)
                } else {
                    None
                };
                bridge.send(UiCommand::SetRoomGithubRepo {
                    server_url,
                    account_id,
                    room_id,
                    github_repo,
                });
                self.view_list();
            }
            Dialog::Authorize if self.authorized() => {
                if let Err(err) = self.client.as_mut().unwrap().disconnect() {
                    self.form_error = Some(err.to_string());
                    return;
                }
                self.reset_access();
            }
            Dialog::Authorize => {
                let token = std::mem::take(&mut self.token);
                self.request(ctx, bridge, move |mut client| async move {
                    client.authorize(token.trim()).await?;
                    Ok(Loaded::Authorized(client))
                });
                return;
            }
        }
        self.finish_dialog();
    }
}

fn preview(ui: &mut Ui, name: &str, subtitle: &str, verified: bool, account: bool) {
    let t = theme::palette(ui.ctx());
    ui.add_space(7.);
    Frame::new()
        .fill(t.bg)
        .stroke((1., t.border))
        .corner_radius(10)
        .inner_margin(14)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 12.;
                let badge = if account {
                    54.
                } else if verified {
                    18.
                } else {
                    0.
                };
                let width = if account { 38. } else { 24. };
                let (mark, _) = ui.allocate_exact_size(vec2(width, 38.), Sense::hover());
                if account {
                    theme::paint_avatar(ui.painter(), mark, name, name);
                } else {
                    paint_icon(ui.painter(), Icon::Github, mark.center(), t.text);
                }
                let available = ui.available_width() - badge - 12.;
                ui.vertical(|ui| {
                    ui.set_width(available.max(1.));
                    ui.spacing_mut().item_spacing.y = 3.;
                    ui.add(
                        egui::Label::new(
                            RichText::new(name)
                                .font(theme::strong_font(ui, 14.))
                                .color(t.text),
                        )
                        .truncate(),
                    )
                    .on_hover_text(name);
                    ui.label(
                        RichText::new(subtitle)
                            .size(12.)
                            .color(if verified && !account { t.ok } else { t.faint }),
                    );
                });
                if account {
                    Frame::new()
                        .fill(t.ok.gamma_multiply(0.12))
                        .inner_margin(Margin::symmetric(6, 2))
                        .corner_radius(6)
                        .show(ui, |ui| {
                            ui.label(RichText::new("已授权").size(12.).color(t.ok));
                        });
                } else if verified {
                    let (status, _) = ui.allocate_exact_size(vec2(badge, 18.), Sense::hover());
                    let c = status.center();
                    let stroke = Stroke::new(1.5, t.ok);
                    ui.painter().circle_stroke(c, 7.5, stroke);
                    ui.painter().add(egui::Shape::line(
                        vec![c - vec2(3., 0.), c + vec2(-1., 2.), c + vec2(3.5, -2.5)],
                        stroke,
                    ));
                }
            });
        });
}

fn note(ui: &mut Ui, text: &str) {
    notice(ui, Icon::Shield, &[(text, false)]);
}

fn notice(ui: &mut Ui, icon: Icon, parts: &[(&str, bool)]) {
    let t = theme::palette(ui.ctx());
    ui.add_space(8.);
    Frame::new()
        .fill(t.surface2)
        .corner_radius(9)
        .inner_margin(13)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal_top(|ui| {
                let (mark, _) = ui.allocate_exact_size(vec2(18., 19.), Sense::hover());
                paint_icon(ui.painter(), icon, mark.center(), t.muted);
                paragraph(ui, parts, 13.);
            });
        });
    ui.add_space(8.);
}
