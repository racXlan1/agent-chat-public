use std::collections::BTreeSet;

use chat_protocol::{AccountPublic, LocalStateResponse, PresenceStatus, PushFilter, RoomSummary};
use eframe::egui::{self, Color32, RichText, TextEdit};

use super::theme::{icon_button, paint_avatar, palette, primary_button, Icon};
use super::{ChatDesktopApp, SharedUiData, UiCommand};

#[derive(Default)]
pub(super) struct AgentManager {
    pub(super) processes: bool,
    pub(super) adding_client: bool,
}

/// Width is the content width. The header remains visible when the form scrolls.
pub(super) fn show_dialog(
    ctx: &egui::Context,
    id: &str,
    title: &str,
    width: f32,
    draw: impl FnOnce(&mut egui::Ui),
) -> bool {
    let screen = ctx.content_rect();
    let colors = palette(ctx);
    let dialog = egui::Modal::new(egui::Id::new(id))
        .backdrop_color(Color32::from_black_alpha(
            if ctx.theme() == egui::Theme::Dark {
                135
            } else {
                65
            },
        ))
        .frame(
            egui::Frame::new()
                .fill(colors.panel)
                .inner_margin(20)
                .corner_radius(14)
                .stroke((1.0, colors.border_strong)),
        )
        .show(ctx, |ui| {
            ui.set_width(width.min((screen.width() - 48.0).max(1.0)));
            // The area remembers the previous tab's size. Give the scroll view
            // the full height budget again when a shorter form is replaced.
            ui.set_max_height((screen.height() - 72.0).max(40.0));
            let close = ui
                .horizontal(|ui| {
                    ui.label(RichText::new(title).strong().size(17.0).color(colors.text));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        icon_button(ui, Icon::Close, "关闭").clicked()
                    })
                    .inner
                })
                .inner;
            ui.add_space(8.0);
            egui::ScrollArea::vertical()
                .id_salt("dialog_content")
                .max_height((screen.height() - 112.0).max(40.0))
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 7.0;
                    draw(ui);
                    ui.add_space(6.0);
                });
            close
        });
    dialog.inner || dialog.should_close()
}

impl ChatDesktopApp {
    pub(super) fn render_modals(&mut self, ctx: &egui::Context, snap: &SharedUiData) {
        if self.show_exit_modal {
            self.exit_dialog(ctx);
            return;
        }
        if self.plugin_manager.open {
            self.render_plugins(ctx, snap);
            return;
        }
        if self.show_register_other_modal {
            if show_dialog(ctx, "register_extra", "注册角色账号", 328.0, |ui| {
                self.render_register_form_fields(ui, ctx, snap, false);
            }) {
                self.show_register_other_modal = false;
            }
            return;
        }
        if self.show_ai_mgr_modal {
            if show_dialog(
                ctx,
                "agent_settings",
                "本机 AI 进程与通知",
                776.0,
                |ui| {
                    if let Some(st) = &snap.state {
                        self.agent_settings(ui, ctx, st);
                    } else {
                        ui.weak("正在连接本机 Core…");
                    }
                },
            ) {
                self.show_ai_mgr_modal = false;
                self.client_forms.clear();
                self.agent_manager.adding_client = false;
            }
            return;
        }

        let Some(st) = &snap.state else { return };
        let Some(me) = &st.ui_account else {
            self.show_profile_modal = false;
            self.show_create_room_modal = false;
            self.show_invite_modal = false;
            self.show_rename_modal = false;
            return;
        };
        if self.show_profile_modal {
            self.profile_dialog(ctx, me, st.ui_connected);
        } else if self.show_create_room_modal {
            self.create_room_dialog(ctx, snap, me.id);
        } else if let Some(room) = st
            .rooms
            .iter()
            .find(|room| Some(room.id) == snap.active_room_id)
        {
            if self.show_invite_modal {
                self.invite_dialog(ctx, snap, room);
            } else if self.show_rename_modal {
                self.rename_dialog(ctx, room.id);
            }
        } else {
            self.show_invite_modal = false;
            self.show_rename_modal = false;
        }
    }

    fn profile_dialog(&mut self, ctx: &egui::Context, me: &AccountPublic, connected: bool) {
        let close = show_dialog(ctx, "my_profile", "我的账号", 308.0, |ui| {
            ui.horizontal(|ui| {
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(38.0, 38.0), egui::Sense::hover());
                super::theme::paint_self_avatar(ui.painter(), rect);
                ui.vertical(|ui| {
                    ui.strong(&me.display_name);
                    ui.colored_label(palette(ctx).muted, format!("@{}", me.username));
                });
            });
            ui.separator();
            ui.label("我的状态");
            ui.horizontal_wrapped(|ui| {
                for status in [
                    PresenceStatus::Online,
                    PresenceStatus::Busy,
                    PresenceStatus::Offline,
                ] {
                    if ui
                        .selectable_label(me.status == status, status.label_zh())
                        .clicked()
                        && me.status != status
                    {
                        self.bridge.send(UiCommand::SetMyStatus {
                            status,
                            note: self.my_status_note_input.trim().to_string(),
                        });
                    }
                }
            });
            ui.label("状态签名");
            ui.add(
                TextEdit::singleline(&mut self.my_status_note_input)
                    .desired_width(f32::INFINITY)
                    .hint_text("写下当前状态"),
            );
            if primary_button(ui, "保存签名", 84.0).clicked() {
                self.bridge.send(UiCommand::SetMyStatus {
                    status: me.status,
                    note: self.my_status_note_input.trim().to_owned(),
                });
            }
            ui.separator();
            ui.weak(if connected {
                "已连接中心服务器"
            } else {
                "正在重连中心服务器…"
            });
            ui.horizontal_wrapped(|ui| {
                if ui.button("连接设置").clicked() {
                    self.show_profile_modal = false;
                    self.show_connection_modal = true;
                }
                if ui.button("刷新会话").clicked() {
                    self.bridge.send(UiCommand::RefreshAll);
                    self.show_profile_modal = false;
                }
            });
            ui.horizontal_wrapped(|ui| {
                if ui.button("退出登录").clicked() {
                    self.bridge.send(UiCommand::Logout);
                    self.show_profile_modal = false;
                }
                if ui.button("关闭窗口…").clicked() {
                    self.show_profile_modal = false;
                    self.show_exit_modal = true;
                }
            });
        });
        if close {
            self.show_profile_modal = false;
        }
    }

    fn create_room_dialog(&mut self, ctx: &egui::Context, snap: &SharedUiData, my_id: i64) {
        let close = show_dialog(ctx, "create_room", "新建群聊", 436.0, |ui| {
            ui.weak("人和 AI 角色账号都可以加入群聊。");
            ui.label("群名称");
            ui.add(
                TextEdit::singleline(&mut self.new_room_name)
                    .desired_width(f32::INFINITY)
                    .hint_text("输入群名称"),
            );
            self.directory_header(ui, "选择成员");
            select_members(
                ui,
                snap.directory.iter().filter(|m| m.id != my_id),
                &mut self.new_room_selected_ids,
                &mut self.member_picker_query,
            );
            ui.separator();
            footer_actions(ui, |ui| {
                let name = self.new_room_name.trim();
                if ui
                    .add_enabled_ui(!name.is_empty(), |ui| primary_button(ui, "创建群聊", 88.0))
                    .inner
                    .clicked()
                {
                    self.bridge.send(UiCommand::CreateRoom {
                        name: name.to_owned(),
                        member_ids: self.new_room_selected_ids.iter().copied().collect(),
                    });
                    self.show_create_room_modal = false;
                }
                if ui.button("取消").clicked() {
                    self.show_create_room_modal = false;
                }
            });
        });
        if close {
            self.show_create_room_modal = false;
        }
        if !self.show_create_room_modal {
            self.member_picker_query.clear();
        }
    }

    fn directory_header(&self, ui: &mut egui::Ui, title: &str) {
        ui.horizontal(|ui| {
            ui.label(title);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("刷新通讯录").clicked() {
                    self.bridge.send(UiCommand::FetchDirectory);
                }
            });
        });
    }

    fn invite_dialog(&mut self, ctx: &egui::Context, snap: &SharedUiData, room: &RoomSummary) {
        let close = show_dialog(ctx, "invite_members", "邀请成员", 436.0, |ui| {
            ui.weak(format!(
                "加入 #{} · 已在群里的成员不会出现在列表中",
                room.name
            ));
            self.directory_header(ui, "选择成员");
            let existing: BTreeSet<_> = room.members.iter().map(|m| m.id).collect();
            self.invite_selected_ids.retain(|id| !existing.contains(id));
            select_members(
                ui,
                snap.directory.iter().filter(|m| !existing.contains(&m.id)),
                &mut self.invite_selected_ids,
                &mut self.member_picker_query,
            );
            ui.separator();
            footer_actions(ui, |ui| {
                if ui
                    .add_enabled_ui(!self.invite_selected_ids.is_empty(), |ui| {
                        primary_button(
                            ui,
                            &format!("拉入 {} 人", self.invite_selected_ids.len()),
                            88.0,
                        )
                    })
                    .inner
                    .clicked()
                {
                    self.bridge.send(UiCommand::AddMembers {
                        room_id: room.id,
                        member_ids: self.invite_selected_ids.iter().copied().collect(),
                    });
                    self.show_invite_modal = false;
                }
                if ui.button("取消").clicked() {
                    self.show_invite_modal = false;
                }
            });
        });
        if close {
            self.show_invite_modal = false;
        }
        if !self.show_invite_modal {
            self.member_picker_query.clear();
        }
    }

    fn rename_dialog(&mut self, ctx: &egui::Context, room_id: i64) {
        let close = show_dialog(ctx, "rename_room", "修改群名", 308.0, |ui| {
            ui.label("群名称");
            ui.add(TextEdit::singleline(&mut self.rename_room_input).desired_width(f32::INFINITY));
            footer_actions(ui, |ui| {
                let name = self.rename_room_input.trim();
                if ui
                    .add_enabled_ui(!name.is_empty(), |ui| primary_button(ui, "保存群名", 88.0))
                    .inner
                    .clicked()
                {
                    self.bridge.send(UiCommand::RenameRoom {
                        room_id,
                        name: name.to_owned(),
                    });
                    self.show_rename_modal = false;
                }
                if ui.button("取消").clicked() {
                    self.show_rename_modal = false;
                }
            });
        });
        if close {
            self.show_rename_modal = false;
        }
    }

    fn agent_settings(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, st: &LocalStateResponse) {
        ui.weak("管理本机 Core 托管的角色账号、通知暂存区与唤醒方式");
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.agent_manager.processes, false, "账号与通知");
            ui.selectable_value(&mut self.agent_manager.processes, true, "AI 进程");
            if ui.button("插件管理").clicked() {
                self.plugin_manager.open = true;
            }
        });
        ui.separator();
        if self.agent_manager.processes {
            self.process_settings(ui, ctx, st);
        } else {
            self.role_settings(ui, ctx, st);
        }
    }

    fn role_settings(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, st: &LocalStateResponse) {
        let p = palette(ctx);
        egui::Frame::new()
            .fill(p.accent_soft)
            .corner_radius(8)
            .inner_margin(11)
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.label("收到的群消息会写入对应账号的通知暂存区。");
                ui.weak("开启主动推送后，所属进程通过启用的接入插件或已配置的唤醒命令接收提醒。");
            });
        ui.add_space(4.0);
        // Compact windows scroll this table horizontally so its controls remain reachable.
        egui::ScrollArea::horizontal()
            .id_salt("managed_table")
            .auto_shrink([false, true])
            .show(ui, |ui| {
                let width = ui.available_width().max(710.0);
                let col_widths = [width - 570.0, 108.0, 82.0, 78.0, 108.0, 104.0, 47.0];
                let cell = |ui: &mut egui::Ui,
                            i: usize,
                            height: f32,
                            render: &mut dyn FnMut(&mut egui::Ui)| {
                    ui.allocate_ui_with_layout(
                        egui::vec2(col_widths[i], height),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            ui.set_min_size(egui::vec2(col_widths[i], height));
                            render(ui);
                        },
                    );
                };
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 7.0;
                    for (i, title) in [
                        "账号",
                        "所属进程",
                        "状态",
                        "暂存通知",
                        "推送 / 唤醒命令",
                        "推送范围",
                        "MCP",
                    ]
                    .iter()
                    .enumerate()
                    {
                        cell(ui, i, 18.0, &mut |ui| {
                            ui.colored_label(p.muted, *title);
                        });
                    }
                });
                ui.separator();
                for acc in &st.managed_accounts {
                    ui.push_id(&acc.username, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 7.0;
                            cell(ui, 0, 39.0, &mut |ui| {
                                ui.horizontal(|ui| {
                                    let (r, _) = ui.allocate_exact_size(
                                        egui::vec2(30.0, 30.0),
                                        egui::Sense::hover(),
                                    );
                                    paint_avatar(ui.painter(), r, &acc.username, &acc.display_name);
                                    ui.vertical(|ui| {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(&acc.display_name).strong(),
                                            )
                                            .truncate(),
                                        );
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(format!("@{}", acc.username))
                                                    .color(p.faint)
                                                    .small(),
                                            )
                                            .truncate(),
                                        );
                                    });
                                });
                            });
                            cell(ui, 1, 39.0, &mut |ui| {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(
                                            acc.owner_client.as_deref().unwrap_or("未绑定"),
                                        )
                                        .monospace(),
                                    )
                                    .truncate(),
                                );
                            });
                            cell(ui, 2, 39.0, &mut |ui| {
                                status_badge(ui, acc.status);
                                if !acc.status_note.is_empty() {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&acc.status_note).small().color(p.faint),
                                        )
                                        .truncate(),
                                    )
                                    .on_hover_text(&acc.status_note);
                                }
                            });
                            cell(ui, 3, 39.0, &mut |ui| {
                                ui.horizontal(|ui| {
                                    ui.strong(acc.staged_count.to_string());
                                    if acc.staged_mentions > 0 {
                                        ui.colored_label(
                                            p.mention_border,
                                            format!("@{}", acc.staged_mentions),
                                        )
                                        .on_hover_text("暂存消息中提及该账号或全体成员的数量");
                                    }
                                });
                            });
                            let mut enabled = acc.push_notifications;
                            let mut filter = acc.push_filter;
                            cell(ui, 4, 39.0, &mut |ui| {
                                push_switch(ui, &mut enabled);
                                let (label, color, hint) = match acc.owner_client.as_deref() {
                                    None => ("未绑定进程", p.muted, "此账号没有所属 AI 进程。"),
                                    Some(owner)
                                        if st.managed_clients.iter().any(|client| {
                                            client.client_id == owner
                                                && super::plugins::wake_available(
                                                    client,
                                                    &st.plugins,
                                                )
                                        }) =>
                                    {
                                        ("已配置", p.muted, "所属进程已配置唤醒方式。")
                                    }
                                    Some(_) => (
                                        "未配置 · 仅暂存",
                                        p.busy,
                                        "请在「AI 进程」中查看关联插件和唤醒方式。",
                                    ),
                                };
                                ui.label(RichText::new(label).small().color(color))
                                    .on_hover_text(hint);
                            });
                            cell(ui, 5, 39.0, &mut |ui| {
                                ui.add_enabled_ui(enabled, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 2.0;
                                        ui.selectable_value(&mut filter, PushFilter::All, "全部");
                                        ui.selectable_value(
                                            &mut filter,
                                            PushFilter::MentionsOnly,
                                            "仅 @它",
                                        );
                                    });
                                });
                            });
                            if enabled != acc.push_notifications || filter != acc.push_filter {
                                self.bridge.send(UiCommand::UpdateAccountPush {
                                    username: acc.username.clone(),
                                    enabled,
                                    filter: match filter {
                                        PushFilter::All => "all",
                                        PushFilter::MentionsOnly => "mentions_only",
                                    }
                                    .to_owned(),
                                });
                            }
                            cell(ui, 6, 39.0, &mut |ui| {
                                if ui
                                    .small_button("复制")
                                    .on_hover_text("复制此账号的 MCP 地址")
                                    .clicked()
                                {
                                    ctx.copy_text(acc.mcp_url_by_token.clone());
                                }
                            });
                        });
                        ui.separator();
                    });
                }
            });
        if st.managed_accounts.is_empty() {
            ui.weak("暂无托管账号");
        }
        if ui.button("注册角色账号").clicked() {
            self.reg_username.clear();
            self.reg_display_name.clear();
            self.reg_password.clear();
            self.reg_invite_code.clear();
            self.reg_owner_client.clear();
            self.reg_login_in_ui = false;
            if let Ok(mut shared) = self.bridge.shared.lock() {
                shared.last_created_mcp_url = None;
            }
            self.show_register_other_modal = true;
        }
    }

    fn process_settings(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        st: &LocalStateResponse,
    ) {
        let clients = &st.managed_clients;
        let p = palette(ctx);
        self.sync_client_forms(clients);
        for c in clients {
            let Some(form) = self.client_forms.get_mut(&c.client_id) else {
                continue;
            };
            let current_plugin = c
                .plugin_id
                .as_ref()
                .and_then(|id| st.plugins.iter().find(|p| &p.id == id));
            ui.push_id(&c.client_id, |ui| {
                egui::Frame::new()
                    .fill(p.surface)
                    .stroke((1.0, p.border))
                    .corner_radius(10)
                    .inner_margin(14)
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new(&c.client_id).strong().monospace().size(15.0));
                            if !super::plugins::wake_available(c, &st.plugins) {
                                ui.colored_label(p.faint, "● 仅暂存");
                            } else if current_plugin
                                .is_some_and(|p| p.transport == "conversation-wait")
                            {
                                ui.colored_label(p.ok, "● 支持会话内等待");
                            } else {
                                ui.colored_label(p.ok, "● 可唤醒");
                            }
                            if let Some(plugin) = current_plugin {
                                ui.weak(&plugin.name);
                            }
                        });
                        super::plugins::plugin_picker(ui, &mut form.plugin_id, &st.plugins);
                        if let Some(id) = &c.plugin_id {
                            if !st
                                .plugins
                                .iter()
                                .any(|p| &p.id == id && p.installed && p.enabled)
                                && ui.link("关联插件未启用 · 去插件管理恢复").clicked()
                            {
                                self.plugin_manager.select(id);
                            }
                        }
                        let names = c
                            .accounts
                            .iter()
                            .map(|a| format!("@{a}"))
                            .collect::<Vec<_>>()
                            .join("、");
                        ui.weak(if names.is_empty() {
                            "暂无绑定角色".to_owned()
                        } else {
                            format!("持有 {} 个角色 · {names}", c.accounts.len())
                        });
                        ui.label("MCP 地址");
                        ui.horizontal(|ui| {
                            let width = (ui.available_width() - 62.0).max(100.0);
                            let mut url = c.mcp_url_by_client.as_str();
                            ui.add(
                                TextEdit::singleline(&mut url)
                                    .desired_width(width)
                                    .font(egui::TextStyle::Monospace),
                            );
                            if ui.button("复制").clicked() {
                                ctx.copy_text(c.mcp_url_by_client.clone());
                            }
                        });
                        ui.columns(2, |cols| {
                            cols[0].label("工作目录");
                            cols[0].add(
                                TextEdit::singleline(&mut form.workdir)
                                    .desired_width(f32::INFINITY)
                                    .hint_text("唤醒时使用的项目目录"),
                            );
                            cols[1].label("唤醒程序");
                            cols[1].add(
                                TextEdit::singleline(&mut form.wake_program)
                                    .desired_width(f32::INFINITY)
                                    .hint_text(
                                        if current_plugin.is_some() || !form.plugin_id.is_empty() {
                                            "留空使用插件默认接入方式"
                                        } else {
                                            "留空仅暂存消息"
                                        },
                                    ),
                            );
                        });
                        ui.label("启动参数");
                        let mut remove = None;
                        for (i, arg) in form.wake_args.iter_mut().enumerate() {
                            ui.push_id(i, |ui| {
                                ui.horizontal(|ui| {
                                    ui.add(
                                        TextEdit::singleline(arg)
                                            .desired_width((ui.available_width() - 62.0).max(60.0))
                                            .font(egui::TextStyle::Monospace)
                                            .hint_text("一个参数"),
                                    );
                                    if ui.small_button("移除").clicked() {
                                        remove = Some(i);
                                    }
                                });
                            });
                        }
                        if let Some(i) = remove {
                            form.wake_args.remove(i);
                        }
                        ui.horizontal_wrapped(|ui| {
                            if ui.small_button("+ 参数").clicked() {
                                form.wake_args.push(String::new());
                            }
                            ui.weak("可用占位符");
                            for token in
                                ["{prompt}", "{target_username}", "{room_id}", "{session_id}"]
                            {
                                if ui
                                    .small_button(
                                        RichText::new(token).monospace().color(p.code_text),
                                    )
                                    .on_hover_text("作为新参数加入")
                                    .clicked()
                                {
                                    form.wake_args.push(token.to_owned());
                                }
                            }
                        });
                        footer_actions(ui, |ui| {
                            if primary_button(ui, "保存", 72.0).clicked() {
                                self.bridge.send(UiCommand::UpdateClientWake {
                                    client_id: c.client_id.clone(),
                                    plugin_id: form.plugin_id.clone(),
                                    workdir: form.workdir.trim().to_owned(),
                                    wake_program: form.wake_program.trim().to_owned(),
                                    wake_args: form.wake_args.clone(),
                                });
                            }
                        });
                    });
            });
        }
        if self.agent_manager.adding_client {
            super::plugins::plugin_picker(ui, &mut self.new_client_plugin, &st.plugins);
            ui.label("新进程 ID");
            ui.horizontal_wrapped(|ui| {
                ui.add(TextEdit::singleline(&mut self.new_client_id_input).hint_text("例如 codex"));
                let id = self.new_client_id_input.trim();
                let valid = !id.is_empty() && !clients.iter().any(|c| c.client_id == id);
                if ui.add_enabled(valid, egui::Button::new("添加")).clicked() {
                    self.bridge.send(UiCommand::UpdateClientWake {
                        client_id: id.to_owned(),
                        plugin_id: self.new_client_plugin.clone(),
                        workdir: String::new(),
                        wake_program: String::new(),
                        wake_args: vec![],
                    });
                    self.agent_manager.adding_client = false;
                    self.new_client_id_input.clear();
                    self.new_client_plugin.clear();
                }
                if ui.button("取消").clicked() {
                    self.agent_manager.adding_client = false;
                }
            });
        } else if ui
            .add_sized(
                [ui.available_width(), 30.0],
                egui::Button::new("+ 添加 AI 进程"),
            )
            .clicked()
        {
            self.new_client_id_input.clear();
            self.new_client_plugin.clear();
            self.agent_manager.adding_client = true;
        }
    }

    fn exit_dialog(&mut self, ctx: &egui::Context) {
        let p = palette(ctx);
        let close = show_dialog(
            ctx,
            "close_application",
            "关闭 AgentChat 窗口？",
            400.0,
            |ui| {
                ui.weak("后台 Core 为本机 AI 提供 MCP 接入与通知暂存。");
                for (stop, title, description) in [
                    (false, "仅关闭窗口", "后台 Core 继续运行，AI 仍能收发消息。"),
                    (
                        true,
                        "彻底退出",
                        "同时停止 Core，本机托管的账号将断开连接。",
                    ),
                ] {
                    let selected = stop == self.exit_stop_core;
                    let row = egui::Frame::new()
                        .fill(if selected { p.accent_soft } else { p.surface })
                        .stroke((1.0, if selected { p.accent } else { p.border }))
                        .inner_margin(11)
                        .corner_radius(8)
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            let radio = ui.radio(selected, RichText::new(title).strong());
                            ui.colored_label(p.muted, description);
                            radio.clicked()
                        });
                    if !self.waiting_core_shutdown
                        && (row.inner || row.response.interact(egui::Sense::click()).clicked())
                    {
                        self.exit_stop_core = stop;
                    }
                }
                ui.separator();
                footer_actions(ui, |ui| {
                    if self.exit_stop_core {
                        if ui
                            .add_enabled(
                                !self.waiting_core_shutdown,
                                egui::Button::new(RichText::new("退出并停止 Core").color(p.danger)),
                            )
                            .clicked()
                        {
                            self.waiting_core_shutdown = true;
                            self.bridge.send(UiCommand::ShutdownCoreAndExit);
                        }
                    } else if primary_button(ui, "关闭窗口", 86.0).clicked() {
                        self.allow_window_close = true;
                        self.show_exit_modal = false;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    if ui
                        .add_enabled(!self.waiting_core_shutdown, egui::Button::new("取消"))
                        .clicked()
                    {
                        self.show_exit_modal = false;
                    }
                });
                if self.waiting_core_shutdown {
                    ui.weak("正在停止本机 Core…");
                }
            },
        );
        if close && !self.waiting_core_shutdown {
            self.show_exit_modal = false;
        }
        if !self.show_exit_modal {
            self.exit_stop_core = false;
        }
    }
}

fn footer_actions(ui: &mut egui::Ui, buttons: impl FnOnce(&mut egui::Ui)) {
    ui.horizontal(|ui| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), buttons);
    });
}

fn status_badge(ui: &mut egui::Ui, status: PresenceStatus) {
    let p = palette(ui.ctx());
    let color = match status {
        PresenceStatus::Online => p.ok,
        PresenceStatus::Busy => p.busy,
        PresenceStatus::Offline => p.off,
    };
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let (rect, _) = ui.allocate_exact_size(egui::vec2(7.0, 7.0), egui::Sense::hover());
        ui.painter().circle_filled(rect.center(), 3.5, color);
        ui.label(RichText::new(status.label_zh()).small());
    });
}

fn push_switch(ui: &mut egui::Ui, enabled: &mut bool) {
    let p = palette(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(egui::vec2(33.0, 19.0), egui::Sense::click());
    let response = response.on_hover_text("主动唤醒该账号所属的本地进程");
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::Checkbox,
            ui.is_enabled(),
            *enabled,
            "主动推送",
        )
    });
    if response.clicked() {
        *enabled = !*enabled;
    }
    ui.painter()
        .rect_filled(rect, 10, if *enabled { p.solid } else { p.border_strong });
    ui.painter().circle_filled(
        egui::pos2(
            if *enabled {
                rect.right() - 9.5
            } else {
                rect.left() + 9.5
            },
            rect.center().y,
        ),
        6.6,
        Color32::WHITE,
    );
}

fn select_members<'a>(
    ui: &mut egui::Ui,
    people: impl Iterator<Item = &'a AccountPublic>,
    selected: &mut BTreeSet<i64>,
    query: &mut String,
) {
    let p = palette(ui.ctx());
    let candidates: Vec<_> = people.collect();
    ui.weak(format!("已选 {} 人", selected.len()));
    if !selected.is_empty() {
        ui.horizontal_wrapped(|ui| {
            for person in &candidates {
                if selected.contains(&person.id)
                    && ui
                        .small_button(
                            RichText::new(format!("{} ×", person.display_name))
                                .color(p.accent_hover),
                        )
                        .on_hover_text("取消选择")
                        .clicked()
                {
                    selected.remove(&person.id);
                }
            }
        });
    }
    ui.add(
        TextEdit::singleline(query)
            .desired_width(f32::INFINITY)
            .hint_text("搜索昵称或 @句柄"),
    );
    let needle = query.trim().trim_start_matches('@').to_lowercase();
    egui::ScrollArea::vertical()
        .id_salt("member_choices")
        .max_height(245.0)
        .show(ui, |ui| {
            let mut found = false;
            for person in &candidates {
                if !person.display_name.to_lowercase().contains(&needle)
                    && !person.username.to_lowercase().contains(&needle)
                {
                    continue;
                }
                found = true;
                let checked = selected.contains(&person.id);
                let (r, response) = ui.allocate_exact_size(
                    egui::vec2(ui.available_width(), 42.0),
                    egui::Sense::click(),
                );
                response.widget_info(|| {
                    egui::WidgetInfo::selected(
                        egui::WidgetType::Checkbox,
                        ui.is_enabled(),
                        checked,
                        &person.display_name,
                    )
                });
                let painter = ui.painter();
                if checked || response.hovered() || response.has_focus() {
                    painter.rect_filled(r, 6, if checked { p.accent_soft } else { p.surface2 });
                }
                let check = egui::Rect::from_center_size(
                    egui::pos2(r.left() + 13.0, r.center().y),
                    egui::vec2(16.0, 16.0),
                );
                painter.rect(
                    check,
                    4,
                    if checked { p.solid } else { p.surface },
                    (1.0, if checked { p.solid } else { p.border_strong }),
                    egui::StrokeKind::Inside,
                );
                if checked {
                    let c = check.center();
                    painter.line_segment(
                        [c + egui::vec2(-4.0, 0.0), c + egui::vec2(-1.0, 3.0)],
                        (1.7, Color32::WHITE),
                    );
                    painter.line_segment(
                        [c + egui::vec2(-1.0, 3.0), c + egui::vec2(4.5, -3.5)],
                        (1.7, Color32::WHITE),
                    );
                }
                let avatar = egui::Rect::from_center_size(
                    egui::pos2(r.left() + 48.0, r.center().y),
                    egui::vec2(30.0, 30.0),
                );
                paint_avatar(painter, avatar, &person.username, &person.display_name);
                let start = r.left() + 72.0;
                let name_area = egui::Rect::from_min_max(
                    egui::pos2(start, r.top()),
                    egui::pos2(r.right() - 65.0, r.bottom()),
                );
                let label = painter.with_clip_rect(name_area.intersect(ui.clip_rect()));
                label.text(
                    egui::pos2(start, r.top() + 2.0),
                    egui::Align2::LEFT_TOP,
                    &person.display_name,
                    egui::FontId::proportional(14.0),
                    p.text,
                );
                let detail = if person.status_note.is_empty() {
                    format!("@{}", person.username)
                } else {
                    format!("@{} · {}", person.username, person.status_note)
                };
                label.text(
                    egui::pos2(start, r.top() + 23.0),
                    egui::Align2::LEFT_TOP,
                    &detail,
                    egui::FontId::proportional(11.5),
                    p.faint,
                );
                let status_color = match person.status {
                    PresenceStatus::Online => p.ok,
                    PresenceStatus::Busy => p.busy,
                    PresenceStatus::Offline => p.off,
                };
                painter.circle_filled(
                    egui::pos2(r.right() - 47.0, r.center().y),
                    3.5,
                    status_color,
                );
                painter.text(
                    egui::pos2(r.right() - 37.0, r.center().y),
                    egui::Align2::LEFT_CENTER,
                    person.status.label_zh(),
                    egui::FontId::proportional(12.0),
                    p.muted,
                );
                if response.on_hover_text(detail).clicked() {
                    if !selected.remove(&person.id) {
                        selected.insert(person.id);
                    }
                }
                ui.separator();
            }
            if !found {
                ui.weak("没有可选的成员");
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core_client::CoreBridge;
    use chat_protocol::ManagedAccountInfo;

    #[test]
    fn member_search_keeps_selections_and_toggles_the_visible_row() {
        let people = ["alice", "bob"].map(|name| AccountPublic {
            id: if name == "alice" { 1 } else { 2 },
            username: name.to_owned(),
            display_name: name.to_uppercase(),
            status: PresenceStatus::Online,
            status_note: String::new(),
            created_at: 0,
        });
        let ctx = egui::Context::default();
        let mut selected = BTreeSet::from([1]);
        let mut query = "@BO".to_owned();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(436.0, 400.0));
        let mut frame = |events| {
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ui| {
                    select_members(ui, people.iter(), &mut selected, &mut query);
                },
            )
        };
        frame(vec![]);
        let out = frame(vec![]);
        let text_pos = |value: &str| {
            out.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(t) if t.galley.text() == value => {
                    Some(t.galley.rect.translate(t.pos.to_vec2()).center())
                }
                _ => None,
            })
        };
        assert!(text_pos("ALICE ×").is_some());
        assert!(text_pos("@alice").is_none());
        let pos = text_pos("BOB").expect("matching person visible");
        for pressed in [true, false] {
            frame(vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::default(),
                },
            ]);
        }
        assert_eq!(selected, BTreeSet::from([1, 2]));
    }

    fn dialog_state() -> LocalStateResponse {
        LocalStateResponse {
            server_url: "http://127.0.0.1:8080".into(),
            server_reachable: true,
            server_version: None,
            require_invite_code: false,
            ui_account: None,
            ui_connected: false,
            plugins: vec![],
            rooms: vec![],
            managed_accounts: vec![ManagedAccountInfo {
                username: "reviewer".into(),
                display_name: "代码评审".into(),
                status: PresenceStatus::Busy,
                status_note: "正在审阅".into(),
                connected_to_server: true,
                owner_client: Some("local-agent".into()),
                push_notifications: true,
                push_filter: PushFilter::MentionsOnly,
                staged_count: 8,
                staged_mentions: 2,
                mcp_url_by_token: "test".into(),
            }],
            managed_clients: vec![chat_protocol::ManagedClientInfo {
                plugin_id: None,
                plugin_explicit: false,
                client_id: "local-agent".into(),
                default_account: Some("reviewer".into()),
                accounts: vec!["reviewer".into()],
                workdir: "work folder".into(),
                wake_program: "test.exe".into(),
                wake_args: vec!["one argument".into()],
                mcp_url_by_client: "http://127.0.0.1:18080/mcp?client=local-agent".into(),
            }],
        }
    }

    fn visible_label(out: &egui::FullOutput, label: &str, screen: egui::Rect) -> egui::Rect {
        out.shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(t) if t.galley.text() == label => {
                    let rect = t.galley.rect.translate(t.pos.to_vec2());
                    assert!(
                        shape.clip_rect.expand(1.0).contains_rect(rect),
                        "clipped {label}: {rect:?}"
                    );
                    assert!(
                        screen.contains_rect(rect),
                        "{label} outside the window: {rect:?}"
                    );
                    Some(rect)
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("label {label} missing from dialog"))
    }

    #[test]
    fn account_and_process_dialogs_fit_and_keep_argument_boundaries() {
        let snap = SharedUiData {
            state: Some(dialog_state()),
            ..Default::default()
        };
        let mut app = ChatDesktopApp::with_bridge(CoreBridge::disconnected());
        app.show_ai_mgr_modal = true;
        let ctx = egui::Context::default();
        for theme in [egui::Theme::Light, egui::Theme::Dark] {
            ctx.set_theme(theme);
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(860.0, 540.0));
            for processes in [false, true] {
                app.agent_manager.processes = processes;
                let mut frame = || {
                    ctx.run_ui(
                        egui::RawInput {
                            screen_rect: Some(screen),
                            ..Default::default()
                        },
                        |_| app.render_modals(&ctx, &snap),
                    )
                };
                frame();
                let out = frame();
                let labels: &[&str] = if processes {
                    &[
                        "MCP 地址",
                        "work folder",
                        "test.exe",
                        "one argument",
                        "{session_id}",
                        "保存",
                    ]
                } else {
                    &[
                        "代码评审",
                        "@reviewer",
                        "local-agent",
                        "正在审阅",
                        "8",
                        "@2",
                        "仅 @它",
                        "复制",
                    ]
                };
                let mut positions = Vec::new();
                for label in labels {
                    positions.push(visible_label(&out, label, screen));
                }
                for (i, rect) in positions.iter().enumerate() {
                    for other in &positions[i + 1..] {
                        assert!(!rect.intersects(*other), "overlap {rect:?} {other:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn wake_command_labels_follow_each_roles_saved_process() {
        let mut state = dialog_state();
        let reviewer = state.managed_accounts[0].clone();
        state.managed_accounts.extend([
            ManagedAccountInfo {
                username: "writer".into(),
                display_name: "文档助手".into(),
                owner_client: Some("writer-cli".into()),
                ..reviewer.clone()
            },
            ManagedAccountInfo {
                username: "human".into(),
                display_name: "群成员".into(),
                owner_client: None,
                ..reviewer
            },
        ]);
        state
            .managed_clients
            .push(chat_protocol::ManagedClientInfo {
                client_id: "writer-cli".into(),
                default_account: Some("writer".into()),
                accounts: vec!["writer".into()],
                ..state.managed_clients[0].clone()
            });
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(860.0, 540.0));
        let mut app = ChatDesktopApp::with_bridge(CoreBridge::disconnected());
        app.show_ai_mgr_modal = true;
        let ctx = egui::Context::default();
        for theme in [egui::Theme::Light, egui::Theme::Dark] {
            ctx.set_theme(theme);
            for (review_program, writer_program, configured, unconfigured) in [
                ("review.exe", "", "代码评审", "文档助手"),
                ("  ", "writer.exe", "文档助手", "代码评审"),
            ] {
                state.managed_clients[0].wake_program = review_program.into();
                state.managed_clients[1].wake_program = writer_program.into();
                let snap = SharedUiData {
                    state: Some(state.clone()),
                    ..Default::default()
                };
                let mut frame = || {
                    ctx.run_ui(
                        egui::RawInput {
                            screen_rect: Some(screen),
                            ..Default::default()
                        },
                        |_| app.render_modals(&ctx, &snap),
                    )
                };
                frame();
                let out = frame();
                let push = visible_label(&out, "推送 / 唤醒命令", screen);
                let filter = visible_label(&out, "推送范围", screen);
                let row_height = visible_label(&out, "文档助手", screen).top()
                    - visible_label(&out, "代码评审", screen).top();
                for (name, label) in [
                    (configured, "已配置"),
                    (unconfigured, "未配置 · 仅暂存"),
                    ("群成员", "未绑定进程"),
                ] {
                    let row = visible_label(&out, name, screen);
                    let status = visible_label(&out, label, screen);
                    assert!(
                        status.top() >= row.top() - 1.0
                            && status.bottom() <= row.top() + row_height
                    );
                    assert!(status.left() >= push.left() - 1.0 && status.right() < filter.left());
                }
            }
        }
    }
}
