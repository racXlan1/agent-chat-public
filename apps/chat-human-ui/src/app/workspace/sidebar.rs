use super::*;
use std::{collections::BTreeSet, fs, io, path::PathBuf};

const PRESENCE_ORDER: [PresenceStatus; 3] = [
    PresenceStatus::Online,
    PresenceStatus::Busy,
    PresenceStatus::Offline,
];

#[derive(Clone, Default)]
struct RoomPins {
    ids: BTreeSet<i64>,
    file: Option<PathBuf>,
    error: Option<String>,
}

impl RoomPins {
    fn scope(server: &str, account: i64) -> Id {
        Id::new(("room_pins", server.trim_end_matches('/'), account))
    }

    fn load(dir: Option<PathBuf>, scope: Id) -> Self {
        let Some(dir) = dir else {
            return Self::default();
        };
        // A separate local preference file per server/account. Never use the URL as a path.
        let file = dir.join(format!("ui.pins.{:016x}.json", scope.value()));
        let mut pins = Self::default();
        match fs::read(&file).and_then(|bytes| Ok(serde_json::from_slice(&bytes)?)) {
            Ok(ids) => pins.ids = ids,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => pins.error = Some(format!("无法读取本机置顶群聊。{err}")),
        }
        pins.file = Some(file);
        pins
    }

    fn toggle(&mut self, room: i64) -> io::Result<()> {
        let mut ids = self.ids.clone();
        if !ids.remove(&room) {
            ids.insert(room);
        }
        if let Some(file) = &self.file {
            let temp = file.with_extension(format!("{}.tmp", std::process::id()));
            if let Some(dir) = file.parent() {
                fs::create_dir_all(dir)?;
            }
            fs::write(&temp, serde_json::to_vec(&ids)?)?;
            fs::rename(temp, file)?;
        }
        self.ids = ids;
        Ok(())
    }
}

impl ChatDesktopApp {
    pub(super) fn sidebar(
        &mut self,
        ui: &mut Ui,
        snap: &SharedUiData,
        st: &LocalStateResponse,
        me: &AccountPublic,
    ) {
        let t = theme::palette(ui.ctx());
        let screen = ui.ctx().content_rect();
        let pad = if screen.width() <= 1080. { 8 } else { 12 };
        let short = screen.height() <= 805.;
        let scope = RoomPins::scope(&st.server_url, me.id);
        let last_scope = ui.id().with("room_search_owner");
        if ui
            .data(|d| d.get_temp::<Id>(last_scope))
            .is_some_and(|previous| previous != scope)
        {
            self.room_search.clear();
        }
        ui.data_mut(|d| d.insert_temp(last_scope, scope));
        ui.painter().vline(
            ui.max_rect().right(),
            ui.max_rect().y_range(),
            (1., t.border),
        );
        ui.spacing_mut().item_spacing.y = 0.;
        Frame::NONE
            .inner_margin(Margin::symmetric(pad, 0))
            .show(ui, |ui| {
                self.account_header(ui, me);
                Frame::NONE
                    .inner_margin(Margin::symmetric(4, 0))
                    .show(ui, |ui| {
                        let field = scope.with("room_search");
                        // egui releases input focus before dispatching Escape.
                        if ui.memory(|m| {
                            m.had_focus_last_frame(field) && m.top_modal_layer().is_none()
                        }) && !egui::Popup::is_any_open(ui.ctx())
                            && ui.input_mut(|i| {
                                i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)
                            })
                        {
                            self.room_search.clear();
                            ui.memory_mut(|m| m.surrender_focus(field));
                        }
                        let search = ui.add(
                            TextEdit::singleline(&mut self.room_search)
                                .id(field)
                                .desired_width(f32::INFINITY)
                                .font(FontId::proportional(13.))
                                .margin(Margin {
                                    left: 36,
                                    right: 32,
                                    top: 9,
                                    bottom: 9,
                                })
                                .background_color(t.bg)
                                .hint_text(RichText::new("搜索群聊").color(t.faint)),
                        );
                        if search.has_focus() {
                            theme::focus_ring(ui.painter(), search.rect, 8);
                        }
                        paint_icon(
                            ui.painter(),
                            Icon::Search,
                            search.rect.left_center() + vec2(18., 0.),
                            if search.has_focus() {
                                t.accent
                            } else {
                                t.faint
                            },
                        );
                        if !self.room_search.is_empty() {
                            let clear = Rect::from_center_size(
                                search.rect.right_center() - vec2(17., 0.),
                                vec2(26., 26.),
                            );
                            if mini_icon(ui, clear, Icon::Close, "清空群聊搜索", t.muted).clicked()
                            {
                                self.room_search.clear();
                                search.request_focus();
                            }
                        }
                    });
                let footer_height = if short { 96. } else { 108. };
                let mut pins = ui
                    .data(|d| d.get_temp::<RoomPins>(scope))
                    .unwrap_or_else(|| {
                        RoomPins::load(
                            (!cfg!(test)).then(crate::core_client::default_data_dir),
                            scope,
                        )
                    });
                ScrollArea::vertical()
                    .id_salt(("rooms", scope, self.room_search.trim()))
                    .max_height((ui.available_height() - footer_height).max(40.))
                    .auto_shrink([false, false])
                    .show(ui, |ui| self.conversation_list(ui, snap, st, &mut pins));
                if let Some(error) = &pins.error {
                    if super::super::feedback::error_dialog(
                        ui.ctx(),
                        "room_pins",
                        "置顶设置异常",
                        error,
                    ) {
                        pins.error = None;
                    }
                }
                ui.data_mut(|d| d.insert_temp(scope, pins));
                self.side_footer(ui, st, footer_height);
            });
    }

    fn account_header(&mut self, ui: &mut Ui, me: &AccountPublic) {
        let t = theme::palette(ui.ctx());
        let screen = ui.ctx().content_rect();
        let h = if screen.height() <= 700. {
            66.
        } else if screen.width() <= 1240. {
            74.
        } else {
            83.
        };
        let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::hover());
        let pic = Rect::from_center_size(row.left_center() + vec2(28., 0.), vec2(42., 42.));
        theme::paint_self_avatar(ui.painter(), pic);
        let text = pic.right_top() + vec2(12., 0.);
        title_line(
            ui,
            &me.display_name,
            text,
            row.right() - text.x - 43.,
            16.,
            t.text,
        );
        let name = Rect::from_min_max(text, egui::pos2(row.right() - 43., pic.top() + 20.));
        if ui
            .interact(pic, ui.id().with("sidebar_avatar"), Sense::click())
            .union(ui.interact(name, ui.id().with("sidebar_profile"), Sense::click()))
            .on_hover_text(format!("@{} · 我的账号", me.username))
            .clicked()
        {
            self.my_status_note_input = me.status_note.clone();
            self.show_profile_modal = true;
        }

        let status = Rect::from_min_size(text + vec2(-3., 22.), vec2(66., 23.));
        let response = ui.interact(status, ui.id().with("sidebar_presence"), Sense::click());
        if response.hovered() || response.has_focus() {
            ui.painter().rect_filled(status, 6, t.surface3);
        }
        let (label, color) = presence(t, me.status);
        let origin = status.left_center() + vec2(7., 0.);
        ui.painter().circle_filled(origin, 3.5, color);
        ui.painter().text(
            origin + vec2(9., 0.),
            Align2::LEFT_CENTER,
            label,
            FontId::proportional(12.),
            if me.status == PresenceStatus::Online {
                t.ok
            } else {
                t.faint
            },
        );
        let arrow = origin + vec2(43., 0.);
        ui.painter().add(egui::Shape::line(
            vec![
                arrow - vec2(3., 1.5),
                arrow + vec2(0., 1.5),
                arrow + vec2(3., -1.5),
            ],
            Stroke::new(1.4, t.faint),
        ));
        if response.clicked() {
            self.my_status_note_input = me.status_note.clone();
        }
        egui::Popup::menu(&response)
            .width(205.)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                ui.set_width(193.);
                ui.spacing_mut().item_spacing.y = 2.;
                for status in PRESENCE_ORDER {
                    let (label, color) = presence(t, status);
                    let (rect, choice) =
                        ui.allocate_exact_size(vec2(ui.available_width(), 36.), Sense::click());
                    if me.status == status || choice.hovered() || choice.has_focus() {
                        ui.painter().rect_filled(
                            rect,
                            7,
                            if me.status == status {
                                t.accent_soft
                            } else {
                                t.surface3
                            },
                        );
                    }
                    ui.painter()
                        .circle_filled(rect.left_center() + vec2(16., 0.), 3.5, color);
                    if me.status == status {
                        paint_icon(
                            ui.painter(),
                            Icon::Check,
                            rect.right_center() - vec2(18., 0.),
                            t.accent,
                        );
                    }
                    ui.painter().text(
                        rect.left_center() + vec2(31., 0.),
                        Align2::LEFT_CENTER,
                        label,
                        FontId::proportional(13.),
                        if me.status == status {
                            t.accent
                        } else {
                            t.text
                        },
                    );
                    if choice.clicked() {
                        self.bridge.send(UiCommand::SetMyStatus {
                            status,
                            note: self.my_status_note_input.trim().to_owned(),
                        });
                        ui.close();
                        return;
                    }
                }
                ui.separator();
                let note = ui.add(
                    TextEdit::singleline(&mut self.my_status_note_input)
                        .desired_width(f32::INFINITY)
                        .margin(Margin::symmetric(8, 6))
                        .hint_text("状态备注，回车保存"),
                );
                if note.has_focus() {
                    theme::focus_ring(ui.painter(), note.rect, 8);
                }
                if (note.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                    || theme::menu_item(ui, Icon::Check, "保存备注").clicked()
                {
                    self.bridge.send(UiCommand::SetMyStatus {
                        status: me.status,
                        note: self.my_status_note_input.trim().to_owned(),
                    });
                    ui.close();
                }
            });
        let settings = Rect::from_center_size(row.right_center() - vec2(23., 0.), vec2(32., 32.));
        let settings = mini_icon(ui, settings, Icon::Settings, "个人设置", t.muted);
        egui::Popup::menu(&settings).show(|ui| {
            ui.set_min_width(188.);
            if theme::menu_item(ui, Icon::Github, "我的 GitHub 授权").clicked() {
                self.repository.manage_authorization();
                ui.close();
            }
            if theme::menu_item(ui, Icon::Moon, "切换外观").clicked() {
                theme::toggle_theme(ui.ctx());
                ui.close();
            }
            ui.separator();
            if theme::menu_item(ui, Icon::User, "账户设置").clicked() {
                self.my_status_note_input = me.status_note.clone();
                self.show_profile_modal = true;
                ui.close();
            }
            if theme::menu_item(ui, Icon::Plugin, "插件管理").clicked() {
                self.plugin_manager.open = true;
                ui.close();
            }
            ui.separator();
            if theme::menu_item(ui, Icon::Logout, "退出当前账号").clicked() {
                self.bridge.send(UiCommand::Logout);
                ui.close();
            }
        });
    }

    fn side_footer(&mut self, ui: &mut Ui, st: &LocalStateResponse, height: f32) {
        let t = theme::palette(ui.ctx());
        let (footer, _) =
            ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
        ui.painter()
            .hline(footer.x_range(), footer.top(), (1., t.border));
        let row = Rect::from_min_size(
            footer.min + vec2(0., if height < 100. { 9. } else { 11. }),
            vec2(footer.width(), 46.),
        );
        let agents = ui.interact(row, ui.id().with("open_agents"), Sense::click());
        if agents.hovered() || agents.has_focus() {
            ui.painter().rect_filled(row, 9, t.surface3);
        }
        let tile = Rect::from_center_size(row.left_center() + vec2(22.5, 0.), vec2(33., 33.));
        ui.painter().rect_filled(tile, 9, t.accent_soft);
        paint_icon(ui.painter(), Icon::Agent, tile.center(), t.accent);
        let connected = st
            .managed_accounts
            .iter()
            .filter(|a| a.owner_client.is_some() && a.connected_to_server)
            .count();
        let staged: usize = st
            .managed_accounts
            .iter()
            .filter(|a| a.owner_client.is_some())
            .map(|a| a.staged_count)
            .sum();
        let summary = if st.managed_clients.is_empty() {
            "暂无已绑定进程".to_owned()
        } else {
            format!("{connected} 个角色已连接")
        };
        let right = row.right_center() - vec2(17., 0.);
        let start = row.min + vec2(49., 4.);
        let badge_width = if staged > 0 { 34. } else { 0. };
        let width = row.width() - 81. - badge_width;
        draw_line(ui, "本机 AI 进程", start, width, 13., t.text);
        draw_line(ui, &summary, start + vec2(0., 21.), width, 12., t.faint);
        if staged > 0 {
            let count = if staged > 99 {
                "99+".into()
            } else {
                staged.to_string()
            };
            badge(ui, right - vec2(29., 0.), &count, t.solid, Color32::WHITE);
        }
        paint_icon(ui.painter(), Icon::ChevronRight, right, t.muted);
        if agents
            .on_hover_text(format!("查看本机 AI 进程 · {staged} 条暂存通知"))
            .clicked()
        {
            self.sync_client_forms(&st.managed_clients);
            self.show_ai_mgr_modal = true;
        }
        let row = Rect::from_min_size(
            footer.left_bottom() - vec2(0., if height < 100. { 37. } else { 42. }),
            vec2(footer.width(), 30.),
        );
        let con = ui.interact(row, ui.id().with("server_connection"), Sense::click());
        if con.hovered() || con.has_focus() {
            ui.painter().rect_filled(row, 7, t.surface3);
        }
        ui.painter().circle_filled(
            row.left_center() + vec2(15., 0.),
            3.5,
            if st.ui_connected { t.ok } else { t.busy },
        );
        ui.painter().text(
            row.left_center() + vec2(27., 0.),
            Align2::LEFT_CENTER,
            if st.ui_connected {
                "已连接服务器"
            } else {
                "正在重连服务器"
            },
            FontId::proportional(12.),
            t.faint,
        );
        let c = row.right_center() - vec2(18., 0.);
        let pen = Stroke::new(1.3, t.faint);
        let shield = [
            (-5.5, -4.5),
            (0., -6.5),
            (5.5, -4.5),
            (5.5, 1.),
            (4., 4.),
            (0., 6.5),
            (-4., 4.),
            (-5.5, 1.),
        ];
        ui.painter().add(egui::Shape::closed_line(
            shield.map(|(x, y)| c + vec2(x, y)).to_vec(),
            pen,
        ));
        if st.ui_connected {
            ui.painter().add(egui::Shape::line(
                vec![c + vec2(-2., 0.), c + vec2(-0.5, 1.5), c + vec2(2.5, -1.5)],
                pen,
            ));
        }
        if con
            .on_hover_text(format!("{} · 连接设置", st.server_url))
            .clicked()
        {
            self.show_connection_modal = true;
        }
    }

    fn room_caption(&mut self, ui: &mut Ui, pinned: bool, first: bool) {
        let t = theme::palette(ui.ctx());
        let short = ui.ctx().content_rect().height() <= 805.;
        let (caption, _) = ui.allocate_exact_size(
            vec2(ui.available_width(), if short { 40. } else { 51. }),
            Sense::hover(),
        );
        let center = caption.center() + vec2(0., if short { 4. } else { 7. });
        let mut text = egui::pos2(caption.left() + 9., center.y);
        if pinned {
            let c = text + vec2(6.5, 0.);
            let pen = Stroke::new(1.1, t.faint);
            ui.painter().add(egui::Shape::closed_line(
                [
                    (-3., -5.),
                    (3., -5.),
                    (2., -3.),
                    (2., 0.),
                    (4., 2.),
                    (4., 3.),
                    (-4., 3.),
                    (-4., 2.),
                    (-2., 0.),
                    (-2., -3.),
                ]
                .map(|(x, y)| c + vec2(x, y))
                .to_vec(),
                pen,
            ));
            ui.painter()
                .line_segment([c + vec2(0., 3.), c + vec2(0., 6.)], pen);
            text.x += 20.;
        }
        ui.painter().text(
            text,
            Align2::LEFT_CENTER,
            if pinned { "置顶" } else { "群聊" },
            FontId::proportional(12.),
            t.faint,
        );
        if first {
            let plus =
                Rect::from_center_size(egui::pos2(caption.right() - 18., center.y), vec2(30., 30.));
            if mini_icon(ui, plus, Icon::Plus, "新建群聊", t.muted).clicked() {
                self.new_room_name.clear();
                self.member_picker_query.clear();
                self.new_room_selected_ids.clear();
                self.bridge.send(UiCommand::FetchDirectory);
                self.show_create_room_modal = true;
            }
        }
    }

    fn conversation_list(
        &mut self,
        ui: &mut Ui,
        snap: &SharedUiData,
        st: &LocalStateResponse,
        pins: &mut RoomPins,
    ) {
        let query = self.room_search.trim().to_lowercase();
        let mut rows: Vec<_> = st
            .rooms
            .iter()
            .filter(|r| r.name.to_lowercase().contains(&query))
            .map(|room| {
                let cached = snap
                    .room_messages
                    .get(&room.id)
                    .and_then(|list| list.last())
                    .map(|m| {
                        (
                            m.id,
                            m.created_at,
                            m.sender_display_name.as_str(),
                            m.content.as_str(),
                        )
                    });
                let remote = room.last_message.as_ref().map(|m| {
                    (
                        m.id,
                        m.created_at,
                        m.sender_display_name.as_str(),
                        m.content_preview.as_str(),
                    )
                });
                let last = cached.into_iter().chain(remote).max_by_key(|m| m.0);
                (pins.ids.contains(&room.id), room, last)
            })
            .collect();
        rows.sort_by_key(|(pinned, r, last)| {
            std::cmp::Reverse((*pinned, last.map_or(r.created_at, |m| m.1), r.id))
        });
        let has_pinned = rows.first().is_some_and(|r| r.0);
        self.room_caption(ui, has_pinned, true);
        if rows.is_empty() {
            Frame::NONE.inner_margin(10).show(ui, |ui| {
                ui.weak(if query.is_empty() {
                    "暂无群聊"
                } else {
                    "找不到这个群聊"
                });
            });
        }
        let mut in_pinned = has_pinned;
        for (pinned, room, last) in rows {
            if in_pinned && !pinned {
                self.room_caption(ui, false, false);
                in_pinned = false;
            }
            let row = conversation_row(ui, room, last, Some(room.id) == snap.active_room_id);
            row.context_menu(|ui| {
                ui.set_min_width(188.);
                if theme::menu_item(
                    ui,
                    Icon::Pin,
                    if pinned {
                        "取消置顶"
                    } else {
                        "置顶群聊"
                    },
                )
                .clicked()
                {
                    if let Err(err) = pins.toggle(room.id) {
                        pins.error = Some(format!("无法保存本机置顶群聊。{err}"));
                    }
                    ui.close();
                }
            });
            if row.clicked() {
                self.bridge.send(UiCommand::SelectRoom(room.id));
                self.composer_ime_active = false;
            }
        }
    }

    pub(super) fn member_panel(
        &mut self,
        ui: &mut Ui,
        room: &RoomSummary,
        me: &AccountPublic,
        drawer_id: Id,
    ) {
        let t = theme::palette(ui.ctx());
        let compact = ui.ctx().content_rect().width() <= 940.;
        let h = theme::header_height(ui.ctx());
        let mut dismiss = false;
        ui.spacing_mut().item_spacing.y = 0.;
        ui.painter().vline(
            ui.max_rect().left(),
            ui.max_rect().y_range(),
            (1., t.border),
        );
        let (header, _) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::hover());
        ui.painter()
            .hline(header.x_range(), header.bottom(), (1., t.border));
        let start = header.left_center()
            + vec2(
                if ui.ctx().content_rect().width() <= 1240. {
                    16.
                } else {
                    21.
                },
                0.,
            );
        let title = ui.painter().text(
            start,
            Align2::LEFT_CENTER,
            "群成员",
            theme::strong_font(ui, 15.),
            t.text,
        );
        ui.painter().text(
            title.right_center() + vec2(7., 1.),
            Align2::LEFT_CENTER,
            room.members.len().to_string(),
            FontId::proportional(12.),
            t.faint,
        );
        // Match the repository header. The caption buttons paint the only separator.
        let gap = if header.width() < 395. { 0. } else { 4. };
        let tools = Rect::from_center_size(
            header.right_center() - vec2(window::WIDTH + 38. + gap, 0.),
            vec2(64. + gap, 32.),
        );
        window::drag_area(
            ui,
            Rect::from_min_max(header.min, egui::pos2(tools.left() - 2., header.bottom())),
        );
        let mut toolbar = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(tools)
                .layout(Layout::left_to_right(Align::Center)),
        );
        toolbar.spacing_mut().item_spacing.x = gap;
        if icon_button(&mut toolbar, Icon::Plus, "拉人进群").clicked() {
            self.open_invite();
            dismiss = compact;
        }
        if icon_button(&mut toolbar, Icon::Close, "收起成员面板").clicked() {
            dismiss = true;
        }
        let list_height = (ui.available_height() - 46.).max(48.);
        Frame::NONE
            .inner_margin(Margin::symmetric(18, 0))
            .show(ui, |ui| {
                ScrollArea::vertical()
                    .id_salt(("member_rows", room.id))
                    .auto_shrink([false, false])
                    .max_height(list_height)
                    .show(ui, |ui| {
                        for status in PRESENCE_ORDER {
                            let count = room.members.iter().filter(|m| m.status == status).count();
                            if count == 0 {
                                continue;
                            }
                            let (label, color) = presence(t, status);
                            let (caption, _) = ui.allocate_exact_size(
                                vec2(
                                    ui.available_width(),
                                    if ui.ctx().content_rect().height() <= 805. {
                                        40.
                                    } else {
                                        51.
                                    },
                                ),
                                Sense::hover(),
                            );
                            ui.painter().text(
                                caption.left_center() + vec2(9., 5.),
                                Align2::LEFT_CENTER,
                                format!("{label} · {count}"),
                                FontId::proportional(12.),
                                t.faint,
                            );
                            for m in room.members.iter().filter(|m| m.status == status) {
                                let (r, row) = ui.allocate_exact_size(
                                    vec2(ui.available_width(), 60.),
                                    Sense::hover(),
                                );
                                if !ui.is_rect_visible(r) {
                                    continue;
                                }
                                let hover = ui.rect_contains_pointer(r);
                                if hover {
                                    ui.painter().rect_filled(r, 9, t.surface2);
                                }
                                let pic = Rect::from_center_size(
                                    r.left_center() + vec2(26., 0.),
                                    vec2(38., 38.),
                                );
                                if m.id == me.id {
                                    theme::paint_self_avatar(ui.painter(), pic);
                                } else {
                                    paint_avatar(ui.painter(), pic, &m.username, &m.display_name);
                                }
                                paint_status_dot(
                                    ui,
                                    pic,
                                    color,
                                    if hover { t.surface2 } else { t.bg },
                                );
                                let remove = me.id == room.created_by && m.id != me.id;
                                let right = r.right_center() - vec2(22., 0.);
                                if m.id != me.id {
                                    let at = Rect::from_center_size(right, vec2(30., 30.));
                                    let mention = ui.interact(
                                        at,
                                        ui.id().with(("mention_member", room.id, m.id)),
                                        Sense::click(),
                                    );
                                    mention.widget_info(|| {
                                        egui::WidgetInfo::labeled(
                                            egui::WidgetType::Button,
                                            true,
                                            format!("提及 @{}", m.username),
                                        )
                                    });
                                    let active = mention.hovered() || mention.has_focus();
                                    if active {
                                        ui.painter().rect_filled(at, 7, t.accent_soft);
                                    }
                                    paint_icon(
                                        ui.painter(),
                                        Icon::Mention,
                                        at.center(),
                                        if active { t.accent } else { t.muted },
                                    );
                                    if mention
                                        .on_hover_text(format!("提及 @{}", m.username))
                                        .clicked()
                                    {
                                        self.insert_mention(ui.ctx(), me.id, room.id, &m.username);
                                        if compact {
                                            dismiss = true;
                                        }
                                    }
                                }
                                if remove {
                                    let remove_rect = Rect::from_center_size(
                                        right - vec2(30., 0.),
                                        vec2(28., 30.),
                                    );
                                    let button = ui
                                        .interact(
                                            remove_rect,
                                            ui.id().with(("remove_member", room.id, m.id)),
                                            Sense::click(),
                                        )
                                        .on_hover_text("移出群聊");
                                    if hover || button.has_focus() {
                                        paint_icon(
                                            ui.painter(),
                                            Icon::Close,
                                            remove_rect.center(),
                                            t.danger,
                                        );
                                    }
                                    egui::Popup::menu(&button).show(|ui| {
                                        ui.label(format!("移出 {}？", m.display_name));
                                        if theme::menu_item(ui, Icon::Trash, "确认移出").clicked()
                                        {
                                            self.bridge.send(UiCommand::RemoveMember {
                                                room_id: room.id,
                                                account_id: m.id,
                                            });
                                            ui.close();
                                        }
                                    });
                                }
                                let start = pic.right_top() + vec2(12., 0.);
                                let width = r.right()
                                    - start.x
                                    - if m.id == me.id {
                                        7.
                                    } else if remove {
                                        72.
                                    } else {
                                        42.
                                    };
                                let owner = m.id == room.created_by;
                                let name = if m.id == me.id {
                                    format!("{} · 我", m.display_name)
                                } else {
                                    m.display_name.clone()
                                };
                                let name_width = width - if owner { 49. } else { 0. };
                                draw_line(ui, &name, start, name_width, 14., t.text);
                                if owner {
                                    let actual = ui
                                        .painter()
                                        .layout_no_wrap(name, FontId::proportional(14.), t.text)
                                        .size()
                                        .x
                                        .min(name_width);
                                    let pill = Rect::from_min_size(
                                        start + vec2(actual + 6., -1.),
                                        vec2(40., 20.),
                                    );
                                    ui.painter().rect_filled(pill, 6, t.accent_soft);
                                    ui.painter().text(
                                        pill.center(),
                                        Align2::CENTER_CENTER,
                                        "群主",
                                        FontId::proportional(11.5),
                                        t.accent,
                                    );
                                }
                                let about = if m.status_note.trim().is_empty() {
                                    format!("@{}", m.username)
                                } else {
                                    format!("@{} · {}", m.username, m.status_note)
                                };
                                draw_line(ui, &about, start + vec2(0., 21.), width, 12., t.faint);
                                row.on_hover_text(about);
                            }
                        }
                    });
            });
        Frame::NONE
            .inner_margin(Margin::symmetric(18, 7))
            .show(ui, |ui| {
                let leave = ui.add_sized(
                    [ui.available_width(), 30.],
                    egui::Button::new(RichText::new("退出群聊").size(13.).color(t.muted))
                        .frame_when_inactive(false)
                        .corner_radius(8),
                );
                egui::Popup::menu(&leave).show(|ui| {
                    ui.label(format!("退出「{}」？", room.name));
                    if theme::menu_item(ui, Icon::Logout, "确认退出").clicked() {
                        self.bridge.send(UiCommand::RemoveMember {
                            room_id: room.id,
                            account_id: me.id,
                        });
                        ui.close();
                    }
                });
            });
        if dismiss {
            if compact {
                ui.data_mut(|d| d.insert_temp(drawer_id, false));
            } else {
                self.show_members = false;
            }
        }
    }
}

fn title_line(ui: &Ui, text: &str, pos: egui::Pos2, width: f32, size: f32, color: Color32) {
    if width > 0. {
        let mut job =
            LayoutJob::simple(text.to_owned(), theme::strong_font(ui, size), color, width);
        job.wrap.max_rows = 1;
        job.wrap.break_anywhere = true;
        ui.painter()
            .galley(pos, ui.painter().layout_job(job), color);
    }
}

fn conversation_row(
    ui: &mut Ui,
    room: &RoomSummary,
    last: Option<(i64, i64, &str, &str)>,
    selected: bool,
) -> Response {
    let t = theme::palette(ui.ctx());
    let screen = ui.ctx().content_rect();
    let narrow = screen.width() <= 1240.;
    let h = if screen.height() <= 805. {
        63.
    } else if narrow {
        65.
    } else {
        67.
    };
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::hover());
    let res = ui.interact(r, ui.id().with(("room", room.id)), Sense::click());
    ui.add_space(4.);
    if !ui.is_rect_visible(r) {
        return res;
    }
    if selected {
        ui.painter()
            .rect_filled(r, 11, t.solid.gamma_multiply(0.11));
    } else if res.hovered() || res.has_focus() {
        ui.painter().rect_filled(r, 11, t.surface3);
    }
    let pad = if narrow { 8. } else { 10. };
    let pic = Rect::from_center_size(r.left_center() + vec2(18. + pad, 0.), vec2(36., 36.));
    room_icon(ui, pic, room.id, selected);
    let start = pic.right_top() + vec2(if narrow { 9. } else { 11. }, -2.);
    let width = r.right() - pad - start.x;
    let mut title_width = width;
    if screen.width() > 1080. {
        if let Some((_, time, _, _)) = last {
            let time = ui.painter().text(
                start + vec2(width, 2.),
                Align2::RIGHT_TOP,
                time_label(time),
                FontId::proportional(11.),
                t.faint,
            );
            title_width -= time.width() + 7.;
        }
    }
    title_line(
        ui,
        &room.name,
        start,
        title_width,
        if narrow { 13.5 } else { 14. },
        if selected { t.accent } else { t.text },
    );
    let mut preview_width = width;
    if room.unread_mentions > 0 || room.unread_count > 0 {
        let (count, base) = if room.unread_mentions > 0 {
            (
                format!("@{}", room.unread_mentions),
                Color32::from_rgb(216, 59, 76),
            )
        } else if room.unread_count > 99 {
            ("99+".to_owned(), t.solid)
        } else {
            (room.unread_count.to_string(), t.solid)
        };
        let size = count.len() as f32 * 6.5 + 13.;
        badge(
            ui,
            start + vec2(width - size / 2., 32.),
            &count,
            base,
            Color32::WHITE,
        );
        preview_width -= size + 5.;
    }
    let preview = last.map_or_else(
        || "暂无消息".to_owned(),
        |(_, _, name, content)| format!("{name}：{}", preview_text(content)),
    );
    draw_line(
        ui,
        &preview,
        start + vec2(0., 23.),
        preview_width,
        12.5,
        t.faint,
    );
    res.on_hover_text(&room.name)
}

// Keep a room's mark stable when it is renamed or re-ordered by new messages.
fn room_icon(ui: &Ui, pic: Rect, id: i64, selected: bool) {
    let t = theme::palette(ui.ctx());
    let variant = id.wrapping_sub(1).rem_euclid(6);
    let (base, ink) = if selected {
        (t.solid, Color32::WHITE)
    } else {
        let rgb = |v: u32| Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8);
        let (light, normal, dark, bright) = match variant {
            1 => (0xf0eafe, 0x8052c1, 0x332847, 0xc09cff),
            2 => (0xe8f1ff, 0x3566bb, 0x223450, 0x90baff),
            3 => (0xe8f7ef, 0x178151, 0x183a2d, 0x64d69b),
            4 => (0xfff3d8, 0x99610d, 0x3b311e, 0xf1bd66),
            5 => (0xffeaed, 0xc83746, 0x43252f, 0xff8d98),
            _ => return draw_hash(ui, pic, t.accent_soft, t.accent),
        };
        if ui.ctx().theme() == egui::Theme::Dark {
            (rgb(dark), rgb(bright))
        } else {
            (rgb(light), rgb(normal))
        }
    };
    let p = ui.painter();
    let c = pic.center();
    p.rect_filled(pic, 10, base);
    let pen = Stroke::new(1.6, ink);
    let line = |points: &[(f32, f32)]| {
        p.add(egui::Shape::line(
            points.iter().map(|&(x, y)| c + vec2(x, y)).collect(),
            pen,
        ))
    };
    match variant {
        1 => {
            p.circle_stroke(c, 8., pen);
            for (x, y) in [(-4., 0.), (-2., -4.), (2., -4.), (4., 0.)] {
                p.circle_filled(c + vec2(x, y), 1.2, ink);
            }
            p.circle_filled(c + vec2(4.5, 6.), 3.2, base);
            line(&[(7., 4.), (3., 4.), (2., 5.), (2., 7.8)]);
        }
        2 => {
            line(&[(-5., -4.), (-9., 0.), (-5., 4.)]);
            line(&[(5., -4.), (9., 0.), (5., 4.)]);
            line(&[(2., -7.), (-2., 7.)]);
        }
        3 => {
            line(&[
                (-4., 0.),
                (1., -6.),
                (5., -8.),
                (8., -8.),
                (8., -5.),
                (6., -1.),
                (0., 4.),
                (-4., 0.),
            ]);
            line(&[(-4., 0.), (-8., 0.), (-4., -4.), (-1., -4.)]);
            line(&[(0., 4.), (0., 8.), (4., 4.), (4., 1.)]);
            p.circle_stroke(c + vec2(3.5, -3.5), 1.35, pen);
            line(&[(-5., 3.), (-8., 7.), (-3., 6.)]);
        }
        4 => {
            for (x, y) in [(-4., -4.), (4., -4.), (-4., 4.), (4., 4.)] {
                p.rect_stroke(
                    Rect::from_center_size(c + vec2(x, y), vec2(5.5, 5.5)),
                    1,
                    pen,
                    egui::StrokeKind::Middle,
                );
            }
        }
        5 => {
            line(&[
                (-7., -2.),
                (5., -2.),
                (5., 4.),
                (3., 7.),
                (-5., 7.),
                (-7., 4.),
                (-7., -2.),
            ]);
            line(&[(5., -2.), (8., -2.), (9., 1.), (8., 3.), (5., 3.)]);
            for x in [-5., -1., 3.] {
                line(&[(x, -8.), (x, -5.)]);
            }
        }
        _ => draw_hash(ui, pic, base, ink),
    }
}
fn draw_hash(ui: &Ui, pic: Rect, base: Color32, ink: Color32) {
    let center = pic.center();
    ui.painter().rect_filled(pic, 10, base);
    for d in [-3., 3.] {
        ui.painter().line_segment(
            [center + vec2(d + 1., -8.), center + vec2(d - 1., 8.)],
            (1.65, ink),
        );
        ui.painter()
            .line_segment([center + vec2(-8., d), center + vec2(8., d)], (1.65, ink));
    }
}
fn preview_text(content: &str) -> String {
    let mut summary = String::new();
    for block in message_blocks::parse(content) {
        match block {
            MessageBlock::Code { .. } => summary.push_str("[代码]"),
            MessageBlock::Markdown(_) => summary.push_str("[Markdown]"),
            MessageBlock::Text(text) => summary.extend(text.chars().take(120).map(|c| {
                if c == '\n' || c == '\r' {
                    ' '
                } else {
                    c
                }
            })),
        }
        if summary.len() >= 130 {
            break;
        }
    }
    summary
}

#[cfg(test)]
mod tests {
    use super::super::tests::{fixture, painted};
    use super::*;
    use crate::core_client::CoreBridge;
    use egui::{Event, FullOutput, Pos2};

    fn click(frame: &mut impl FnMut(Vec<Event>) -> FullOutput, pos: Pos2) -> FullOutput {
        click_with(frame, pos, egui::PointerButton::Primary)
    }

    fn click_with(
        frame: &mut impl FnMut(Vec<Event>) -> FullOutput,
        pos: Pos2,
        button: egui::PointerButton,
    ) -> FullOutput {
        frame(vec![Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            frame(vec![Event::PointerButton {
                pos,
                pressed,
                button,
                modifiers: Default::default(),
            }]);
        }
        frame(vec![]);
        frame(vec![])
    }

    #[test]
    fn pin_files_are_opt_in_and_scoped_to_server_and_account() {
        let dir = std::env::temp_dir().join(format!(
            "agent-chat-pins-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_micros()
        ));
        let load =
            |server, account| RoomPins::load(Some(dir.clone()), RoomPins::scope(server, account));
        let mut pins = load("http://server-a/", 1);
        assert!(!dir.exists());
        pins.toggle(12).unwrap();
        let mut reloaded = load("http://server-a", 1);
        assert!(reloaded.ids.contains(&12));
        assert!(load("http://server-a", 2).ids.is_empty());
        assert!(load("http://server-b", 1).ids.is_empty());
        reloaded.toggle(12).unwrap();
        assert!(load("http://server-a", 1).ids.is_empty());
        fs::remove_file(reloaded.file.unwrap()).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn right_click_groups_pinned_rooms_without_selecting_them() {
        let (me, mut st, snap) = fixture();
        st.rooms[0].name = "工作组".into();
        st.rooms.push(RoomSummary {
            id: 43,
            name: "设计组".into(),
            created_at: 3,
            ..st.rooms[0].clone()
        });
        let (bridge, mut rx) = CoreBridge::test_channel();
        let mut app = ChatDesktopApp::with_bridge(bridge);
        let ctx = egui::Context::default();
        crate::install_cjk_fonts(&ctx);
        let mut frame = |events| {
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(860., 540.))),
                    events,
                    ..Default::default()
                },
                |ui| {
                    egui::Panel::left("groups")
                        .exact_size(210.)
                        .frame(Frame::NONE)
                        .show(ui, |ui| app.sidebar(ui, &snap, &st, &me));
                },
            )
        };
        let locate = |out: &FullOutput, text: &str| {
            painted(out, text)
                .unwrap_or_else(|| panic!("missing {text}"))
                .center()
        };
        frame(vec![]);
        let original = frame(vec![]);
        assert!(painted(&original, "置顶").is_none());
        assert!(locate(&original, "设计组").y < locate(&original, "工作组").y);
        let menu = click_with(
            &mut frame,
            locate(&original, "工作组"),
            egui::PointerButton::Secondary,
        );
        let pinned = click(&mut frame, locate(&menu, "置顶群聊"));
        assert!(locate(&pinned, "置顶").y < locate(&pinned, "工作组").y);
        assert!(locate(&pinned, "工作组").y < locate(&pinned, "群聊").y);
        assert!(locate(&pinned, "群聊").y < locate(&pinned, "设计组").y);
        let menu = click_with(
            &mut frame,
            locate(&pinned, "工作组"),
            egui::PointerButton::Secondary,
        );
        let normal = click(&mut frame, locate(&menu, "取消置顶"));
        assert!(painted(&normal, "置顶").is_none());
        assert!(rx.try_recv().is_err());
        click(&mut frame, locate(&normal, "设计组"));
        assert!(matches!(rx.try_recv(), Ok(UiCommand::SelectRoom(43))));
        click(&mut frame, locate(&normal, "搜索群聊"));
        let filtered = frame(vec![Event::Text("设计".into())]);
        assert!(painted(&filtered, "工作组").is_none());
        assert!(painted(&filtered, "设计组").is_some());
        let cleared = click(&mut frame, egui::pos2(181., locate(&normal, "搜索群聊").y));
        assert!(painted(&cleared, "工作组").is_some());
        assert!(painted(&cleared, "搜索群聊").is_some());
        let filtered = frame(vec![Event::Text("工作".into())]);
        assert!(painted(&filtered, "设计组").is_none());
        let cleared = frame(vec![Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        }]);
        assert!(painted(&cleared, "设计组").is_some());
        click(&mut frame, locate(&cleared, "搜索群聊"));
        let empty = frame(vec![Event::Text("不存在".into())]);
        assert!(painted(&empty, "找不到这个群聊").is_some());
        click(&mut frame, egui::pos2(184., locate(&empty, "群聊").y));
        assert!(matches!(rx.try_recv(), Ok(UiCommand::FetchDirectory)));
        assert!(app.show_create_room_modal);
    }

    #[test]
    fn settings_can_open_personal_github_authorization_without_a_room() {
        let (me, mut st, mut snap) = fixture();
        st.rooms.clear();
        snap.active_room_id = None;
        let mut app = ChatDesktopApp::with_bridge(CoreBridge::disconnected());
        let ctx = egui::Context::default();
        crate::install_cjk_fonts(&ctx);
        theme::install(&ctx);
        let mut frame = |events| {
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(860., 540.))),
                    events,
                    ..Default::default()
                },
                |ui| app.render_workspace(ui, &ctx, &snap, &st, &me),
            )
        };
        frame(vec![]);
        frame(vec![]);
        let menu = click(&mut frame, egui::pos2(179., 33.));
        let account = painted(&menu, "我的 GitHub 授权").unwrap();
        assert!(account.bottom() < painted(&menu, "插件管理").unwrap().top());
        let dialog = click(&mut frame, account.center());
        assert!(
            painted(&dialog, "连接 GitHub 账号").is_some()
                || painted(&dialog, "断开授权").is_some()
        );
        assert!(app.repository.has_dialog());
    }

    #[test]
    fn member_header_buttons_stay_clear_of_window_controls() {
        for width in [860., 941., 1180.] {
            for invite in [false, true] {
                let (me, st, snap) = fixture();
                let (bridge, mut rx) = CoreBridge::test_channel();
                let mut app = ChatDesktopApp::with_bridge(bridge);
                app.show_members = true;
                let ctx = egui::Context::default();
                crate::install_cjk_fonts(&ctx);
                theme::install(&ctx);
                let mut frame = |events| {
                    ctx.run_ui(
                        egui::RawInput {
                            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 540.))),
                            events,
                            ..Default::default()
                        },
                        |ui| {
                            let drawer_id = ui.id().with(("compact_members", me.id));
                            ui.data_mut(|d| {
                                d.get_temp_mut_or(drawer_id, true);
                            });
                            app.render_workspace(ui, &ctx, &snap, &st, &me);
                        },
                    )
                };
                frame(vec![]);
                let out = frame(vec![]);
                let center = painted(&out, "群成员").unwrap().center().y;
                let out = click(
                    &mut frame,
                    egui::pos2(width - if invite { 165. } else { 130. }, center),
                );
                assert!(!window::take_close(&ctx));
                assert_eq!(app.show_invite_modal, invite);
                assert_eq!(
                    matches!(rx.try_recv(), Ok(UiCommand::FetchDirectory)),
                    invite
                );
                assert_eq!(painted(&out, "群成员").is_some(), invite && width > 940.);
            }
        }
    }

    #[test]
    fn mentioning_a_member_closes_only_the_compact_drawer() {
        for width in [860., 941., 1180.] {
            let (me, st, snap) = fixture();
            let mut app = ChatDesktopApp::with_bridge(CoreBridge::disconnected());
            app.show_members = true;
            let ctx = egui::Context::default();
            crate::install_cjk_fonts(&ctx);
            theme::install(&ctx);
            let mut frame = |events| {
                ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 540.))),
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        let drawer_id = ui.id().with(("compact_members", me.id));
                        ui.data_mut(|d| {
                            d.get_temp_mut_or(drawer_id, true);
                        });
                        app.render_workspace(ui, &ctx, &snap, &st, &me)
                    },
                )
            };
            frame(vec![]);
            let out = frame(vec![]);
            let group = painted(&out, "忙碌 · 1").unwrap();
            let at = egui::pos2(width - 40., group.center().y + 45.);
            assert!(painted(&out, "群主").is_some());
            assert!(painted(&out, "退出群聊").is_some());
            let after = click(&mut frame, at);
            assert_eq!(app.composer_drafts[&(me.id, 42)], "@agent ");
            assert_eq!(painted(&after, "退出群聊").is_some(), width > 940.);
        }
    }

    #[test]
    fn profile_dropdown_and_footer_work_in_both_column_widths() {
        for (w, theme) in [(210., egui::Theme::Dark), (235., egui::Theme::Light)] {
            let (me, mut st, snap) = fixture();
            for id in 43..66 {
                st.rooms.push(RoomSummary {
                    id,
                    ..st.rooms[0].clone()
                });
            }
            let (bridge, mut rx) = CoreBridge::test_channel();
            let mut app = ChatDesktopApp::with_bridge(bridge);
            let ctx = egui::Context::default();
            crate::install_cjk_fonts(&ctx);
            theme::install(&ctx);
            ctx.set_theme(theme);
            let mut frame = |events| {
                ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(
                            Pos2::ZERO,
                            vec2(if w == 210. { 860. } else { 1180. }, 540.),
                        )),
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        egui::Panel::left("groups")
                            .exact_size(w)
                            .frame(Frame::NONE)
                            .show(ui, |ui| app.sidebar(ui, &snap, &st, &me));
                    },
                )
            };
            frame(vec![]);
            let out = frame(vec![]);
            let locate = |out: &FullOutput, text: &str| {
                painted(out, text).unwrap_or_else(|| panic!("missing {text}"))
            };
            assert!(painted(&out, "状态备注，回车保存").is_none());
            assert!(locate(&out, "在线").bottom() < locate(&out, "搜索群聊").top());
            let server = locate(&out, "已连接服务器");
            assert!(server.bottom() < 540. && server.top() > locate(&out, "本机 AI 进程").bottom());
            let menu = click(&mut frame, locate(&out, "在线").center());
            locate(&menu, "状态备注，回车保存");
            click(&mut frame, locate(&menu, "忙碌").center());
            assert!(matches!(
                rx.try_recv(),
                Ok(UiCommand::SetMyStatus {
                    status: PresenceStatus::Busy,
                    ..
                })
            ));
            let note_menu = click(&mut frame, locate(&out, "在线").center());
            click(
                &mut frame,
                locate(&note_menu, "状态备注，回车保存").center(),
            );
            frame(vec![Event::Text("  正在编译   ".into())]);
            frame(vec![Event::Key {
                key: egui::Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            }]);
            assert!(
                matches!(rx.try_recv(),Ok(UiCommand::SetMyStatus{status:PresenceStatus::Online,note}) if note=="正在编译")
            );
            assert!(rx.try_recv().is_err());
            frame(vec![]);
            click(&mut frame, server.center());
            assert!(app.show_connection_modal);
        }
    }
}
