mod search;
#[cfg(test)]
mod selection_scroll_tests;
mod sidebar;
pub(super) mod timeline_label;
use super::window;

use super::message_blocks::{self, MessageBlock};
use super::repository::links;
use super::theme::{self, icon_button, paint_avatar, paint_icon, Icon, Palette};
use super::{
    AccountPublic, ChatDesktopApp, ChatMessage, LocalStateResponse, RoomSummary, SharedUiData,
    UiCommand,
};
use chat_protocol::PresenceStatus;
use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, Utc};
use eframe::egui::{
    self, vec2, Align, Align2, Color32, FontId, Frame, Id, Layout, Margin, Rect, Response,
    RichText, ScrollArea, Sense, Stroke, TextEdit, Ui,
};
use egui::text::{CCursor, CCursorRange, LayoutJob, TextFormat};
use std::ops::Range;

fn scroll_while_selecting(ui: &Ui, viewport: Rect) {
    if !timeline_label::dragging(ui.ctx()) {
        return;
    }
    let (pointer, wheel, dt) = ui.input(|i| {
        (
            i.pointer.interact_pos(),
            i.smooth_scroll_delta().y,
            i.stable_dt.min(0.05),
        )
    });
    let Some(pointer) = pointer else { return };
    let visible = viewport.translate(ui.min_rect().min.to_vec2());
    if !visible.x_range().contains(pointer.x) || visible.height() <= 0.0 {
        return;
    }

    // Positive deltas move the contents down, revealing earlier messages.
    let edge = 32.0_f32.min(visible.height() / 2.0);
    let up = ((visible.top() + edge - pointer.y) / edge).clamp(0.0, 1.0);
    let down = ((pointer.y - visible.bottom() + edge) / edge).clamp(0.0, 1.0);
    let delta = if wheel != 0.0 {
        // Before the drag threshold egui can still deliver the wheel normally.
        if ui.ctx().dragged_id().is_none() && visible.contains(pointer) {
            return;
        }
        wheel
    } else {
        (up - down) * 720.0 * dt
    };
    let remaining = (ui.min_size().y - viewport.bottom()).max(0.0);
    let delta = delta.clamp(-remaining, viewport.top().max(0.0));
    if delta != 0.0 {
        ui.scroll_with_delta_animation(vec2(0.0, delta), egui::style::ScrollAnimation::none());
    }
}

fn columns(width: f32) -> (f32, f32) {
    if width <= 940. {
        (210., 410_f32.min(width * 0.95))
    } else if width <= 1080. {
        (210., 337.)
    } else if width <= 1240. {
        (235., 350.)
    } else {
        (
            (width * 0.19).clamp(236., 278.),
            (width * 0.30).clamp(365., 466.),
        )
    }
}

impl ChatDesktopApp {
    pub(super) fn render_workspace(
        &mut self,
        ui: &mut Ui,
        ctx: &egui::Context,
        snap: &SharedUiData,
        st: &LocalStateResponse,
        me: &AccountPublic,
    ) {
        let t = theme::palette(ctx);
        let width = ui.available_width();
        let compact = width <= 940.;
        let (sidebar_width, drawer_width) = columns(width);
        let room = st.rooms.iter().find(|r| Some(r.id) == snap.active_room_id);
        self.repository.sync(&st.server_url, me, room);
        let drawer_id = ui.id().with(("compact_members", me.id));
        let scope = Id::new((&st.server_url, me.id, room.map(|r| r.id)));
        if self.workspace_scope != Some(scope) {
            if self.workspace_scope.is_some() {
                ctx.data_mut(|d| d.remove::<bool>(drawer_id));
            }
            self.workspace_scope = Some(scope);
            self.composer_ime_active = false;
            if let Some(room) = room {
                search::close(ctx, search::id(me.id, room.id));
                ctx.data_mut(|d| d.remove::<String>(Id::new(("edit_title", me.id, room.id))));
            }
        }
        // A repository and the member list share one slot. Closing the active
        // drawer must never reveal a second drawer underneath.
        if self.repository.open {
            self.show_members = false;
            ctx.data_mut(|d| d.remove::<bool>(drawer_id));
        }
        let mut drawer = compact && ui.data(|d| d.get_temp::<bool>(drawer_id)).unwrap_or(false);
        let popup_open = egui::Popup::is_any_open(ctx);
        egui::Panel::left("group_sidebar")
            .exact_size(sidebar_width)
            .resizable(false)
            .frame(Frame::NONE.fill(t.panel))
            .show(ui, |ui| self.sidebar(ui, snap, st, me));
        let Some(room) = room else {
            egui::CentralPanel::default()
                .frame(Frame::NONE.fill(t.bg))
                .show(ui, |ui| {
                    theme::empty_state(ui, Icon::Messages, "选择一个群聊", "点击左侧 ＋ 新建群聊");
                    window::plain_header(ui);
                });
            self.repository.authorization_dialog(ctx, &self.bridge);
            return;
        };
        let search_id = search::id(me.id, room.id);
        let renaming = ctx.data(|d| {
            d.get_temp::<String>(Id::new(("edit_title", me.id, room.id)))
                .is_some()
        });
        let modal = ctx.memory(|m| m.top_modal_layer());
        let drawer_on_top = compact
            && modal.is_some_and(|layer| {
                (self.repository.open && layer.id == Id::new("github_drawer"))
                    || (drawer && layer.id == drawer_id.with("drawer"))
            });
        let allow_keys = !popup_open
            && !renaming
            && !self.repository.has_dialog()
            && !self.composer_ime_active
            && !ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Ime(_))))
            && (modal.is_none() || drawer_on_top);
        if allow_keys
            && !drawer_on_top
            && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::F))
        {
            search::open(ctx, search_id);
        }
        let overlay = compact;
        let docked = !compact && (self.repository.open || self.show_members);
        if docked {
            egui::Panel::right("room_details")
                .exact_size(drawer_width)
                .resizable(false)
                .frame(Frame::NONE.fill(t.bg))
                .show(ui, |ui| {
                    if self.repository.open {
                        self.repository
                            .panel(ui, &self.bridge, room.created_by == me.id)
                    } else {
                        self.member_panel(ui, room, me, drawer_id);
                    }
                });
        }
        let clear_through = snap
            .room_messages
            .get(&room.id)
            .and_then(|list| list.last())
            .map_or(0, |m| m.id)
            .max(room.last_message.as_ref().map_or(0, |m| m.id));
        let side = if width <= 1240. { 15 } else { 21 };
        egui::Panel::top("room_header")
            .exact_size(theme::header_height(ctx))
            .resizable(false)
            .frame(Frame::NONE.fill(t.bg).inner_margin(Margin {
                left: side,
                right: if docked {
                    side
                } else {
                    window::WIDTH as i8 + 9
                },
                top: 0,
                bottom: 0,
            }))
            .show(ui, |ui| {
                self.room_header(ui, room, me, compact, drawer_id, clear_through)
            });
        if !(compact && (drawer || self.repository.open)) {
            window::controls(ui);
        }
        let text_height = self
            .composer_drafts
            .get(&(me.id, room.id))
            .filter(|s| !s.is_empty())
            .map_or(0.0, |s| {
                ui.painter()
                    .layout(
                        s.to_owned(),
                        FontId::proportional(13.5),
                        t.text,
                        (ui.available_width() - 64.0).max(40.0),
                    )
                    .size()
                    .y
            });
        let height = ctx.content_rect().height();
        let base = if height <= 700. {
            36.
        } else if height <= 805. && !compact {
            40.
        } else if width >= 1500. {
            58.
        } else {
            48.
        };
        let input_height = (text_height + 6.).clamp(base, 134.);
        let (x, top, bottom) = if width >= 1500. {
            (28, 10, 25)
        } else if width <= 1240. {
            (15, 6, 15)
        } else {
            (22, 8, 21)
        };
        let sent = egui::Panel::bottom("composer_panel")
            .exact_size(input_height + 57. + f32::from(top + bottom))
            .show_separator_line(false)
            .resizable(false)
            .frame(Frame::NONE.fill(t.bg).inner_margin(Margin {
                left: x,
                right: x,
                top,
                bottom,
            }))
            .show(ui, |ui| self.compose(ui, room, me, input_height))
            .inner;
        if sent {
            search::close(ctx, search_id);
        }
        if allow_keys && !self.composer_ime_active && plain_key(ui, egui::Key::Escape) {
            if drawer {
                drawer = false;
                ctx.data_mut(|d| d.remove::<bool>(drawer_id));
            } else if !drawer_on_top && search::active(ctx, search_id) {
                search::close(ctx, search_id);
            } else if self.repository.open {
                self.repository.back_or_close();
            } else {
                self.show_members = false;
            }
            ctx.request_repaint();
        }
        egui::CentralPanel::default()
            .frame(Frame::NONE.fill(t.bg))
            .show(ui, |ui| {
                let (needle, query_changed) = search::field(ui, search_id);
                let selecting = timeline_label::dragging(ctx);
                let normal_scroll = ui.spacing().scroll;
                if selecting {
                    // egui treats a text drag as leaving the scroll area and fades its thumb.
                    let scroll = &mut ui.spacing_mut().scroll;
                    scroll.floating_width = scroll.floating_width.max(6.0).min(scroll.bar_width);
                    scroll.dormant_handle_opacity = scroll.active_handle_opacity.max(0.7);
                    scroll.active_handle_opacity = scroll.dormant_handle_opacity;
                }
                // Keep a single search scroll position, separate from the reading
                // position. Never retain arbitrary query strings as widget IDs.
                let mut timeline = ScrollArea::vertical()
                    .id_salt(("timeline", scope, !needle.is_empty()))
                    .auto_shrink([false, false])
                    .stick_to_bottom(needle.is_empty())
                    .animated(!selecting && !sent);
                if query_changed && !needle.is_empty() {
                    timeline = timeline.vertical_scroll_offset(0.);
                }
                timeline.show_viewport(ui, |ui, viewport| {
                    if selecting {
                        // Nested scroll areas (e.g. a wide code block) keep their normal style.
                        ui.spacing_mut().scroll = normal_scroll;
                    }
                    timeline_label::begin_pass(ui, viewport);
                    ui.spacing_mut().item_spacing.y = 0.0;
                    ui.set_min_width(ui.available_width());
                    let Some(messages) = snap.room_messages.get(&room.id) else {
                        egui::Spinner::new().paint_at(
                            ui,
                            Rect::from_center_size(ui.clip_rect().center(), vec2(22., 22.)),
                        );
                        return;
                    };
                    let results = (!needle.is_empty()).then(|| {
                        messages
                            .iter()
                            .filter(|msg| search::matches(msg, &needle))
                            .collect::<Vec<_>>()
                    });
                    if let Some(matches) = &results {
                        if !matches.is_empty() {
                            divider(
                                ui,
                                &format!("找到 {} 条消息", matches.len()),
                                t.faint,
                                t.border,
                            );
                        }
                    }
                    let count = results.as_ref().map_or(messages.len(), Vec::len);
                    let mut previous: Option<&ChatMessage> = None;
                    let copying = ui.input(|i| i.events.contains(&egui::Event::Copy));
                    for index in 0..count {
                        let msg = results
                            .as_ref()
                            .map_or_else(|| &messages[index], |list| list[index]);
                        if results.is_none() {
                            if previous.is_none_or(|p| {
                                local_day(p.created_at) != local_day(msg.created_at)
                            }) {
                                divider(ui, &day_label(msg.created_at), t.faint, t.border);
                            }
                            if snap.first_unread.get(&room.id) == Some(&msg.id) {
                                divider(ui, "新消息", t.danger, t.danger.gamma_multiply(0.55));
                            }
                        }
                        // Keep selection endpoints attached to their messages when the history shifts.
                        let id = ui.id().with(("message", me.id, room.id, msg.id));
                        let drawn = ui.scope_builder(egui::UiBuilder::new().id(id), |ui| {
                            if copying {
                                timeline_label::begin_message_copy(ui);
                            }
                            // Only the local Core knows which accounts it hosts for AI clients.
                            let is_agent = st.managed_accounts.iter().any(|account| {
                                account.owner_client.is_some()
                                    && account.username == msg.sender_username
                            });
                            let status = room
                                .members
                                .iter()
                                .find(|member| member.id == msg.sender_id)
                                .map(|member| member.status);
                            draw_message(ui, msg, me, status, is_agent, &self.repository)
                        });
                        if let Some(handle) = drawn.inner {
                            self.insert_mention(ctx, me.id, room.id, handle);
                        }
                        previous = Some(msg);
                    }
                    if previous.is_none() {
                        let (icon, title, copy) = if !needle.is_empty() {
                            (Icon::Search, "没有匹配的消息", "换个关键词再试试。")
                        } else if room.cleared_through_msg_id > 0 {
                            (
                                Icon::Messages,
                                "已清空我的聊天记录",
                                "之后收到的新消息会显示在这里。",
                            )
                        } else {
                            (Icon::Messages, "暂无消息", "发送第一条消息吧。")
                        };
                        theme::empty_state(ui, icon, title, copy);
                    }
                    ui.add_space(12.0);
                    if sent {
                        ui.scroll_to_cursor(Some(Align::BOTTOM));
                    } else {
                        scroll_while_selecting(ui, viewport);
                    }
                });
            });
        if overlay && self.repository.open {
            self.repository
                .overlay(ctx, &self.bridge, room.created_by == me.id);
        } else if drawer {
            let id = drawer_id.with("drawer");
            let modal = egui::Modal::new(id)
                .area(egui::Modal::default_area(id).anchor(Align2::RIGHT_CENTER, vec2(0., 0.)))
                .backdrop_color(Color32::from_black_alpha(75))
                .frame(Frame::NONE.fill(t.bg))
                .show(ctx, |ui| {
                    ui.set_width(drawer_width);
                    ui.set_height(ctx.content_rect().height());
                    self.member_panel(ui, room, me, drawer_id);
                    window::controls(ui);
                });
            if modal.should_close() {
                ctx.data_mut(|d| d.insert_temp(drawer_id, false));
            }
        }
        if let Some(target) = links::Reference::take(ctx) {
            self.repository.view_item(target);
            ctx.request_repaint();
        }
        if let Some(link) = self.repository.take_quote() {
            let draft = self.composer_drafts.entry((me.id, room.id)).or_default();
            let id = editor_id(me.id, room.id);
            let pos = cursor_range(draft, ctx, id).start;
            let spacer = if draft[..pos]
                .chars()
                .next_back()
                .is_some_and(|ch| !ch.is_whitespace())
            {
                " "
            } else {
                ""
            };
            insert_text(draft, ctx, id, &format!("{spacer}{link} "), false);
            if overlay {
                self.repository.close();
            }
            ctx.request_repaint();
        }
        self.repository.dialog(ctx, &self.bridge, room);
    }

    fn room_header(
        &mut self,
        ui: &mut Ui,
        room: &RoomSummary,
        me: &AccountPublic,
        compact: bool,
        drawer_id: Id,
        clear_through: i64,
    ) {
        let t = theme::palette(ui.ctx());
        let edit_id = Id::new(("edit_title", me.id, room.id));
        let query_id = search::id(me.id, room.id);
        ui.horizontal_centered(|ui| {
            let width = ui.ctx().content_rect().width();
            let gap = if width <= 1240. { 1. } else { 3. };
            ui.spacing_mut().item_spacing.x = gap;
            let show_name = compact || width > 1080.;
            let tools = self.repository.header_width(ui, show_name) + 3. * 32. + 4. * gap + 5.;
            let w = (ui.available_width() - tools).max(50.);
            ui.allocate_ui_with_layout(vec2(w, 46.), Layout::top_down(Align::Min), |ui| {
                ui.set_max_width(w);
                let edit = ui.data(|d| d.get_temp::<String>(edit_id));
                if let Some(mut name) = edit {
                    ui.horizontal(|ui| {
                        let edit = ui.add(
                            TextEdit::singleline(&mut name)
                                .id(edit_id.with("field"))
                                .desired_width((w - 83.0).max(20.0)),
                        );
                        let save = ui.small_button("保存").clicked()
                            || (edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)));
                        let cancel = ui.small_button("取消").clicked()
                            || ui.input(|i| i.key_pressed(egui::Key::Escape));
                        if save && !name.trim().is_empty() {
                            self.bridge.send(UiCommand::RenameRoom {
                                room_id: room.id,
                                name: name.trim().to_owned(),
                            });
                            ui.data_mut(|d| d.remove::<String>(edit_id));
                        } else if cancel {
                            ui.data_mut(|d| d.remove::<String>(edit_id));
                        } else {
                            ui.data_mut(|d| d.insert_temp(edit_id, name));
                        }
                    });
                } else {
                    let (title, _) = ui.allocate_exact_size(vec2(w, 46.), Sense::hover());
                    let font = theme::strong_font(ui, 17.);
                    let mut job = LayoutJob::simple(room.name.clone(), font, t.text, w - 7.);
                    job.wrap.max_rows = 1;
                    job.wrap.break_anywhere = true;
                    let galley = ui.painter().layout_job(job);
                    ui.painter().galley(title.left_top(), galley, t.text);
                    let online = room
                        .members
                        .iter()
                        .filter(|m| m.status == PresenceStatus::Online)
                        .count();
                    let meta = title.left_bottom() - vec2(0., 10.);
                    let count = ui.painter().text(
                        meta,
                        Align2::LEFT_CENTER,
                        format!("{} 名成员  ·", room.members.len()),
                        FontId::proportional(12.),
                        t.faint,
                    );
                    let dot = count.right_center() + vec2(10., 0.);
                    if dot.x < title.right() - 6. {
                        ui.painter()
                            .circle_filled(dot, 3.5, Color32::from_rgb(35, 179, 113));
                        draw_line(
                            ui,
                            &format!("{online} 人在线"),
                            dot + vec2(9., -8.),
                            title.right() - dot.x - 13.,
                            12.,
                            t.faint,
                        );
                    }
                    window::drag_area(
                        ui,
                        Rect::from_min_max(
                            egui::pos2(title.left(), 0.),
                            egui::pos2(title.right() - 4., theme::header_height(ui.ctx())),
                        ),
                    );
                }
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let more = icon_button(ui, Icon::More, "群聊操作");
                let mut members_clicked = false;
                let mut search_clicked = false;
                egui::Popup::menu(&more).show(|ui| {
                    ui.set_min_width(188.);
                    ui.spacing_mut().item_spacing.y = 2.;
                    if theme::menu_item(ui, Icon::Members, "群成员").clicked() {
                        members_clicked = true;
                        ui.close();
                    }
                    if theme::menu_item(ui, Icon::Search, "搜索消息").clicked() {
                        search_clicked = true;
                        ui.close();
                    }
                    ui.separator();
                    if theme::menu_item(ui, Icon::Edit, "修改群名").clicked() {
                        begin_rename(ui, edit_id, &room.name);
                        ui.close();
                    }
                    if theme::menu_item(ui, Icon::Plus, "拉人进群").clicked() {
                        self.open_invite();
                        ui.close();
                    }
                    self.repository
                        .menu(ui, room.created_by == me.id, clear_through);
                });
                let members_active = if compact {
                    ui.data(|d| d.get_temp::<bool>(drawer_id)).unwrap_or(false)
                } else {
                    self.show_members && !self.repository.open
                };
                if theme::active_icon(ui, Icon::Members, "成员面板", members_active).clicked()
                    || members_clicked
                {
                    self.repository.close();
                    if compact {
                        ui.data_mut(|d| d.insert_temp(drawer_id, !members_active));
                    } else {
                        self.show_members = !members_active;
                    }
                }
                let searching = search::active(ui.ctx(), query_id);
                if theme::active_icon(ui, Icon::Search, "搜索消息 (Ctrl+F)", searching).clicked()
                    || search_clicked
                {
                    search::toggle(ui.ctx(), query_id);
                }
                ui.add_space(5.);
                self.repository.header_button(ui, show_name);
            });
        });
    }

    fn open_invite(&mut self) {
        self.member_picker_query.clear();
        self.invite_selected_ids.clear();
        self.bridge.send(UiCommand::FetchDirectory);
        self.show_invite_modal = true;
    }
    fn insert_mention(&mut self, ctx: &egui::Context, account: i64, room: i64, handle: &str) {
        let id = editor_id(account, room);
        let draft = self.composer_drafts.entry((account, room)).or_default();
        let pos = cursor_range(draft, ctx, id).start;
        let spaced = draft[..pos]
            .chars()
            .next_back()
            .is_some_and(|c| !c.is_whitespace());
        insert_text(
            draft,
            ctx,
            id,
            &format!("{}@{handle} ", if spaced { " " } else { "" }),
            false,
        );
    }

    fn compose(
        &mut self,
        ui: &mut Ui,
        room: &RoomSummary,
        me: &AccountPublic,
        input_height: f32,
    ) -> bool {
        let t = theme::palette(ui.ctx());
        let id = editor_id(me.id, room.id);
        let draft = self.composer_drafts.entry((me.id, room.id)).or_default();
        let focus = ui.memory(|m| m.has_focus(id));
        let composing = ime_in_progress(ui, focus, &mut self.composer_ime_active);
        let choice_id = id.with("choice");
        let hidden_id = id.with("dismissed_mention");
        let mut choice = ui.data(|d| d.get_temp::<usize>(choice_id)).unwrap_or(0);
        let mut moved = false;
        let mut dismissed = ui.data(|d| d.get_temp::<String>(hidden_id));
        if focus && !composing {
            let range = cursor_range(draft, ui.ctx(), id);
            if let Some(prefix) = mention_range(draft, range.end).filter(|_| range.is_empty()) {
                let key = format!("{}:{}", prefix.start, &draft[prefix.clone()]);
                let options = mention_options(room, &draft[prefix.start + 1..prefix.end], me.id);
                if dismissed.as_deref() != Some(key.as_str()) && !options.is_empty() {
                    choice = choice.min(options.len() - 1);
                    if plain_key(ui, egui::Key::ArrowDown) {
                        choice = (choice + 1) % options.len();
                        moved = true;
                    }
                    if plain_key(ui, egui::Key::ArrowUp) {
                        choice = (choice + options.len() - 1) % options.len();
                        moved = true;
                    }
                    if plain_key(ui, egui::Key::Escape) {
                        dismissed = Some(key);
                    } else if plain_key(ui, egui::Key::Tab) || plain_key(ui, egui::Key::Enter) {
                        insert_text(
                            draft,
                            ui.ctx(),
                            id,
                            &format!("@{} ", options[choice].0),
                            true,
                        );
                        choice = 0;
                    }
                }
            } else {
                choice = 0;
                dismissed = None;
            }
        }
        ui.data_mut(|d| {
            d.insert_temp(choice_id, choice);
            if let Some(s) = &dismissed {
                d.insert_temp(hidden_id, s.clone());
            } else {
                d.remove::<String>(hidden_id);
            }
        });
        let send = focus && !composing && plain_key(ui, egui::Key::Enter);
        let frame = Frame::NONE
            .fill(t.bg)
            .shadow(egui::epaint::Shadow {
                offset: [0, 2],
                blur: 6,
                spread: 0,
                color: Color32::from_black_alpha(7),
            })
            .stroke(Stroke::new(
                1.0,
                if focus { t.accent } else { t.border_strong },
            ))
            .corner_radius(14)
            .inner_margin(Margin {
                left: 12,
                right: 12,
                top: 12,
                bottom: 9,
            });
        let composer = frame.show(ui, |ui| {
            ui.spacing_mut().item_spacing = vec2(2., 2.);
            let field = ScrollArea::vertical()
                .id_salt(id.with("scroll"))
                .max_height(input_height)
                .min_scrolled_height(input_height)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.add(
                        TextEdit::multiline(draft)
                            .id(id)
                            .desired_rows(1)
                            .desired_width(f32::INFINITY)
                            .font(FontId::proportional(14.))
                            .hint_text(
                                RichText::new(format!("发送到 {}…", room.name)).color(t.faint),
                            )
                            .frame(Frame::NONE)
                            .return_key(egui::KeyboardShortcut::new(
                                egui::Modifiers::SHIFT,
                                egui::Key::Enter,
                            )),
                    )
                })
                .inner;
            let clicked = ui
                .horizontal(|ui| {
                    if icon_button(ui, Icon::Mention, "提及成员").clicked() {
                        let pos = cursor_range(draft, ui.ctx(), id).start;
                        let spaced = draft[..pos]
                            .chars()
                            .next_back()
                            .is_some_and(|c| !c.is_whitespace());
                        insert_text(draft, ui.ctx(), id, if spaced { " @" } else { "@" }, false);
                        ui.data_mut(|d| d.remove::<String>(hidden_id));
                        dismissed = None;
                    }
                    if icon_button(ui, Icon::Code, "插入代码块").clicked() {
                        let range = cursor_range(draft, ui.ctx(), id);
                        let lead = if range.start > 0 && !draft[..range.start].ends_with('\n') {
                            "\n"
                        } else {
                            ""
                        };
                        let insertion = format!("{lead}```\n{}\n```\n", &draft[range.clone()]);
                        let cursor =
                            draft[..range.start].chars().count() + insertion.chars().count() - 5;
                        insert_text(draft, ui.ctx(), id, &insertion, false);
                        set_cursor(ui.ctx(), id, cursor);
                    }
                    if icon_button(ui, Icon::Link, "引用 Issue 或 PR").clicked() {
                        self.repository.view_list();
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let enabled = !draft.trim().is_empty();
                        let (rect, resp) = ui.allocate_exact_size(
                            vec2(79., 32.),
                            if enabled {
                                Sense::click()
                            } else {
                                Sense::hover()
                            },
                        );
                        let fill = if !enabled {
                            t.solid.gamma_multiply(0.48)
                        } else if resp.hovered() {
                            Color32::from_rgb(77, 73, 212)
                        } else {
                            t.solid
                        };
                        ui.painter().rect_filled(rect, 8, fill);
                        let ink = if enabled {
                            Color32::WHITE
                        } else {
                            Color32::from_white_alpha(142)
                        };
                        paint_icon(
                            ui.painter(),
                            Icon::Send,
                            rect.left_center() + vec2(22., 0.),
                            ink,
                        );
                        ui.painter().text(
                            rect.center() + vec2(11., 0.),
                            Align2::CENTER_CENTER,
                            "发送",
                            FontId::proportional(13.),
                            ink,
                        );
                        resp.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, "发送")
                        });
                        let send = enabled && resp.clicked();
                        if ui.ctx().content_rect().width() > 1240. && ui.available_width() > 176. {
                            ui.add_space(9.);
                            ui.label(
                                RichText::new("Enter 发送 · Shift+Enter 换行")
                                    .size(11.0)
                                    .color(t.faint),
                            );
                        }
                        send
                    })
                    .inner
                })
                .inner;
            (field, clicked)
        });
        let (field, clicked) = composer.inner;
        if field.has_focus() {
            theme::focus_ring(ui.painter(), composer.response.rect, 14);
        }
        let range = cursor_range(draft, ui.ctx(), id);
        if !composing
            && range.is_empty()
            && (field.has_focus() || ui.input(|i| i.pointer.any_down() || i.pointer.any_released()))
        {
            if let Some(prefix) = mention_range(draft, range.end) {
                let opts = mention_options(room, &draft[prefix.start + 1..prefix.end], me.id);
                let key = format!("{}:{}", prefix.start, &draft[prefix.clone()]);
                if !opts.is_empty() && dismissed.as_deref() != Some(key.as_str()) {
                    ui.memory_mut(|m| {
                        m.set_focus_lock_filter(
                            id,
                            egui::EventFilter {
                                horizontal_arrows: true,
                                vertical_arrows: true,
                                tab: true,
                                escape: true,
                            },
                        )
                    });
                    egui::Popup::from_response(&field)
                        .id(id.with("mention_list"))
                        .open(true)
                        .align(egui::RectAlign::TOP_START)
                        .width(field.rect.width().clamp(160.0, 318.0))
                        .show(|ui| {
                            ui.label(
                                RichText::new("提及成员   ↑↓ 选择 · Enter 确认 · Esc 关闭")
                                    .size(11.0)
                                    .color(t.faint),
                            );
                            ScrollArea::vertical()
                                .id_salt(id.with("mention_scroll"))
                                .max_height(175.0)
                                .show(ui, |ui| {
                                    for (idx, (handle, name)) in opts.iter().enumerate() {
                                        let (r, res) = ui.allocate_exact_size(
                                            vec2(ui.available_width(), 30.0),
                                            Sense::click(),
                                        );
                                        if idx == choice || res.hovered() {
                                            ui.painter().rect_filled(r, 6, t.accent_soft);
                                        }
                                        if moved && idx == choice {
                                            res.scroll_to_me(None);
                                        }
                                        let pic = Rect::from_center_size(
                                            r.left_center() + vec2(16.0, 0.0),
                                            vec2(22.0, 22.0),
                                        );
                                        paint_avatar(ui.painter(), pic, handle, name);
                                        let member =
                                            room.members.iter().find(|m| m.username == *handle);
                                        let reserved = if let Some(member) = member {
                                            let (label, c) = presence(t, member.status);
                                            ui.painter().circle_filled(
                                                r.right_center() - vec2(40.0, 0.0),
                                                3.0,
                                                c,
                                            );
                                            ui.painter().text(
                                                r.right_center() - vec2(6.0, 0.0),
                                                Align2::RIGHT_CENTER,
                                                label,
                                                FontId::proportional(11.0),
                                                t.faint,
                                            );
                                            48.0
                                        } else {
                                            0.0
                                        };
                                        draw_line(
                                            ui,
                                            &format!("{name}   @{handle}"),
                                            r.min + vec2(34.0, 6.0),
                                            r.width() - 36.0 - reserved,
                                            12.5,
                                            t.text,
                                        );
                                        if res.clicked() {
                                            insert_text(
                                                draft,
                                                ui.ctx(),
                                                id,
                                                &format!("@{handle} "),
                                                true,
                                            );
                                        }
                                    }
                                });
                        });
                }
            }
        }
        if (send || clicked) && !draft.trim().is_empty() {
            let content = draft.trim().to_owned();
            draft.clear();
            self.bridge.send(UiCommand::SendMessage {
                server_url: self.synced_server_url.clone().unwrap_or_default(),
                account_id: me.id,
                room_id: room.id,
                content,
            });
            field.request_focus();
            return true;
        }
        false
    }
}

fn plain_key(ui: &Ui, key: egui::Key) -> bool {
    ui.input_mut(|input| {
        let mut pressed = false;
        input.events.retain(|event| {
            if let egui::Event::Key {
                key: k,
                pressed: true,
                repeat,
                modifiers,
                ..
            } = event
            {
                if *k == key && modifiers.is_none() {
                    pressed |= !*repeat;
                    return false;
                }
            }
            true
        });
        pressed
    })
}
fn ime_in_progress(ui: &Ui, focus: bool, active: &mut bool) -> bool {
    if !focus {
        *active = false;
        return false;
    }
    ui.input(|i| {
        let mut block = *active;
        for event in &i.events {
            if let egui::Event::Ime(event) = event {
                match event {
                    egui::ImeEvent::Preedit { text, .. } => {
                        *active = !text.is_empty();
                        block = true;
                    }
                    egui::ImeEvent::Commit(_) => {
                        *active = false;
                        block = true;
                    }
                    #[allow(deprecated)]
                    egui::ImeEvent::Disabled => {
                        *active = false;
                    }
                    _ => {}
                }
            }
        }
        block
    })
}
fn begin_rename(ui: &Ui, id: Id, name: &str) {
    ui.data_mut(|d| d.insert_temp(id, name.to_owned()));
    let field = id.with("field");
    let mut state = TextEdit::load_state(ui.ctx(), field).unwrap_or_default();
    state.cursor.set_char_range(Some(CCursorRange::two(
        CCursor::new(0),
        CCursor::new(name.chars().count()),
    )));
    state.store(ui.ctx(), field);
    ui.memory_mut(|m| m.request_focus(field));
}
fn presence(t: Palette, s: PresenceStatus) -> (&'static str, Color32) {
    match s {
        PresenceStatus::Online => ("在线", t.ok),
        PresenceStatus::Busy => ("忙碌", t.busy),
        PresenceStatus::Offline => ("离线", t.off),
    }
}
fn paint_status_dot(ui: &Ui, pic: Rect, color: Color32, base: Color32) {
    let dot = pic.right_bottom() - vec2(4.0, 4.0);
    ui.painter().circle_filled(dot, 6., base);
    ui.painter().circle_filled(dot, 4., color);
}
fn mini_icon(ui: &Ui, r: Rect, icon: Icon, hint: &str, color: Color32) -> Response {
    let res = ui.interact(
        r,
        ui.id().with((r.min.x.to_bits(), r.min.y.to_bits(), hint)),
        Sense::click(),
    );
    if res.hovered() {
        ui.painter()
            .rect_filled(r, 5, theme::palette(ui.ctx()).surface3);
    }
    paint_icon(ui.painter(), icon, r.center(), color);
    res.on_hover_text(hint)
}
fn badge(ui: &Ui, center: egui::Pos2, s: &str, base: Color32, ink: Color32) {
    let w = (s.chars().count() as f32 * 6.5 + 11.0).max(19.0);
    let r = Rect::from_center_size(center, vec2(w, 18.0));
    ui.painter().rect_filled(r, 9, base);
    ui.painter().text(
        center,
        Align2::CENTER_CENTER,
        s,
        FontId::proportional(11.0),
        ink,
    );
}
pub(super) fn draw_line(
    ui: &Ui,
    text: &str,
    pos: egui::Pos2,
    width: f32,
    size: f32,
    color: Color32,
) {
    if width <= 0.0 {
        return;
    }
    let mut job = LayoutJob::simple(text.to_owned(), FontId::proportional(size), color, width);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    ui.painter()
        .galley(pos, ui.painter().layout_job(job), color);
}

fn local_datetime(seconds: i64) -> Option<NaiveDateTime> {
    let local = DateTime::<Utc>::from_timestamp(seconds, 0)?.with_timezone(&Local);
    local.naive_utc().checked_add_offset(*local.offset())
}
fn local_day(seconds: i64) -> Option<NaiveDate> {
    local_datetime(seconds).map(|dt| dt.date())
}
fn day_label(seconds: i64) -> String {
    let Some(day) = local_day(seconds) else {
        return "日期未知".to_owned();
    };
    match (Local::now().date_naive() - day).num_days() {
        0 => "今天".to_owned(),
        1 => "昨天".to_owned(),
        n if n > 0 => format!("{n} 天前"),
        n => format!("{} 天后", -n),
    }
}
fn clock_label(seconds: i64) -> String {
    local_datetime(seconds).map_or_else(|| "--:--".to_owned(), |dt| dt.format("%H:%M").to_string())
}
fn time_label(seconds: i64) -> String {
    let day = day_label(seconds);
    if day == "今天" {
        clock_label(seconds)
    } else {
        day
    }
}
fn divider(ui: &mut Ui, label: &str, ink: Color32, line: Color32) {
    let top = if label == "新消息" {
        2.
    } else if ui.ctx().content_rect().height() <= 805. {
        13.
    } else {
        21.
    };
    ui.add_space(top);
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 23.0), Sense::hover());
    let text = ui
        .painter()
        .layout_no_wrap(label.to_string(), FontId::proportional(11.5), ink);
    let left = r.center() - vec2(text.size().x * 0.5, 0.0);
    let end = left + vec2(text.size().x, 0.0);
    ui.painter().line_segment(
        [r.left_center() + vec2(20.0, 0.0), left - vec2(12.0, 0.0)],
        Stroke::new(1.0, line),
    );
    ui.painter().line_segment(
        [end + vec2(12.0, 0.0), r.right_center() - vec2(20.0, 0.0)],
        Stroke::new(1.0, line),
    );
    ui.painter()
        .galley(left - vec2(0.0, text.size().y * 0.5), text, ink);
}
fn mentions_me(msg: &ChatMessage, me: &AccountPublic) -> bool {
    msg.sender_id != me.id
        && (msg.mention_all
            || msg
                .mentions
                .iter()
                .any(|m| m.eq_ignore_ascii_case(&me.username)))
}
fn draw_message<'a>(
    ui: &mut Ui,
    msg: &'a ChatMessage,
    me: &AccountPublic,
    status: Option<PresenceStatus>,
    is_agent: bool,
    repository: &super::repository::Repository,
) -> Option<&'a str> {
    let t = theme::palette(ui.ctx());
    let mention = mentions_me(msg, me);
    let screen = ui.ctx().content_rect();
    let short = screen.height() <= 805. && screen.width() > 940.;
    let dense = screen.width() <= 1240.;
    let large = screen.width() >= 1500.;
    let avatar = if screen.width() <= 1080. { 34. } else { 38. };
    let low = screen.height() <= 700.;
    ui.add_space(if low {
        2.
    } else if short {
        3.
    } else {
        6.
    });
    let last_rect_id = ui.id().with(("message_rect", me.id, msg.room_id, msg.id));
    let hover = ui
        .data(|d| d.get_temp::<Rect>(last_rect_id))
        .is_some_and(|r| ui.rect_contains_pointer(r));
    let bg = if mention {
        t.mention_bg
    } else if hover {
        t.surface2
    } else {
        t.bg
    };
    let response = Frame::NONE
        .fill(bg)
        .inner_margin(Margin {
            left: if dense {
                17
            } else if large {
                32
            } else {
                25
            },
            right: if dense {
                13
            } else if large {
                30
            } else {
                20
            },
            top: if low {
                8
            } else if short {
                7
            } else if large {
                14
            } else {
                10
            },
            bottom: if low {
                8
            } else if short {
                7
            } else if large {
                14
            } else {
                11
            },
        })
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.spacing_mut().item_spacing.x = if dense { 11. } else { 13. };
            ui.horizontal_top(|ui| {
                let (gutter, _) = ui.allocate_exact_size(vec2(avatar, avatar), Sense::hover());
                if msg.sender_id == me.id {
                    theme::paint_self_avatar(ui.painter(), gutter);
                } else {
                    paint_avatar(
                        ui.painter(),
                        gutter,
                        &msg.sender_username,
                        &msg.sender_display_name,
                    );
                }
                if let Some(status) = status {
                    paint_status_dot(ui, gutter, presence(t, status).1, bg);
                }
                ui.vertical(|ui| {
                    ui.set_width(ui.available_width().max(1.0));
                    ui.spacing_mut().item_spacing = vec2(9., 4.);
                    // Sender metadata repeats on every row, but must not be
                    // interleaved with the body when copying across messages.
                    ui.horizontal_wrapped(|ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(&msg.sender_display_name)
                                    .font(theme::strong_font(ui, 14.5))
                                    .color(t.text),
                            )
                            .selectable(false),
                        )
                        .on_hover_text(format!("@{}", msg.sender_username));
                        if msg.sender_id == me.id {
                            tag(ui, "我", t.accent_soft, t.accent);
                        } else if is_agent {
                            tag(ui, "AI", t.ice, t.blue);
                        }
                        ui.add(
                            egui::Label::new(
                                RichText::new(clock_label(msg.created_at))
                                    .size(11.5)
                                    .color(t.faint),
                            )
                            .selectable(false),
                        );
                        if mention {
                            tag(ui, "提及你", t.mention_bg, t.mention_border);
                        }
                    });
                    if let Some(target) = message_body(ui, msg, me, repository) {
                        repository.preview(ui, target);
                    }
                });
            });
        })
        .response;
    let r = response.rect;
    ui.data_mut(|d| d.insert_temp(last_rect_id, r));
    if mention {
        ui.painter().rect_filled(
            Rect::from_min_size(r.min, vec2(3.0, r.height())),
            0,
            t.mention_border,
        );
    }
    let mut reply = false;
    if ui.rect_contains_pointer(r) {
        let bar = Rect::from_min_size(r.right_top() - vec2(63.0, 0.0), vec2(50.0, 23.0));
        ui.painter().rect_filled(bar, 6, t.surface2);
        let at = Rect::from_min_size(bar.min, vec2(24.0, 23.0));
        reply = mini_icon(ui, at, Icon::Mention, "@ 回复", t.muted).clicked();
        let copy = Rect::from_min_size(bar.min + vec2(25.0, 0.0), vec2(24.0, 23.0));
        let click = ui
            .interact(copy, last_rect_id.with("copy"), Sense::click())
            .on_hover_text("复制消息");
        let p = ui.painter();
        let c = copy.center();
        for d in [vec2(-2.0, -2.0), vec2(1.0, 1.0)] {
            let boxrect = Rect::from_center_size(c + d, vec2(9.0, 11.0));
            p.rect_filled(boxrect, 2, t.surface2);
            p.rect_stroke(
                boxrect,
                2,
                Stroke::new(1.1, t.muted),
                egui::StrokeKind::Inside,
            );
        }
        if click.clicked() {
            ui.ctx().copy_text(msg.content.clone());
        }
    }
    reply.then_some(msg.sender_username.as_str())
}
fn tag(ui: &mut Ui, text: &str, base: Color32, ink: Color32) {
    Frame::NONE
        .fill(base)
        .corner_radius(4)
        .inner_margin(Margin::symmetric(4, 0))
        .show(ui, |ui| {
            ui.add(egui::Label::new(RichText::new(text).size(10.5).color(ink)).selectable(false));
        });
}
fn message_body(
    ui: &mut Ui,
    msg: &ChatMessage,
    me: &AccountPublic,
    repository: &super::repository::Repository,
) -> Option<links::Reference> {
    let t = theme::palette(ui.ctx());
    let mut preview = None;
    let mut blocks = message_blocks::parse(&msg.content).enumerate().peekable();
    while let Some((index, block)) = blocks.next() {
        let (title, source, is_markdown) = match block {
            MessageBlock::Text(text) => {
                let text = if blocks.peek().is_some() {
                    text.strip_suffix("\r\n")
                        .or_else(|| text.strip_suffix('\n'))
                        .unwrap_or(text)
                } else {
                    text
                };
                if !text.is_empty() {
                    let link = inline_body(ui, text, msg, me, repository);
                    if preview.is_none() {
                        preview = link;
                    }
                }
                continue;
            }
            MessageBlock::Markdown(source) => ("Markdown".to_owned(), source, true),
            MessageBlock::Code { language, source } => {
                let title = if language.is_empty() {
                    "代码".to_owned()
                } else {
                    language.to_uppercase()
                };
                (title, source, false)
            }
        };
        ui.add_space(4.0);
        Frame::NONE
            .fill(if is_markdown { t.panel } else { t.code_bg })
            .stroke(Stroke::new(1.0, t.border))
            .corner_radius(8)
            .inner_margin(Margin::symmetric(10, 6))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    timeline_label::show(
                        ui,
                        egui::Label::new(RichText::new(title).size(10.5).color(t.faint)),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let label = if is_markdown {
                            "复制 Markdown"
                        } else {
                            "复制"
                        };
                        if ui.small_button(label).clicked() {
                            ui.ctx().copy_text(source.to_owned());
                        }
                    });
                });
                if is_markdown {
                    ui.push_id((msg.room_id, msg.id, index), |ui| {
                        super::markdown::show_in_room(ui, source, msg.github_repo.as_deref())
                    });
                    return;
                }
                ScrollArea::horizontal()
                    .id_salt((msg.room_id, msg.id, index))
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        timeline_label::show(
                            ui,
                            egui::Label::new(
                                RichText::new(source)
                                    .monospace()
                                    .size(12.5)
                                    .color(t.code_text),
                            )
                            .extend(),
                        );
                    });
            });
    }
    preview
}
fn inline_body(
    ui: &mut Ui,
    text: &str,
    msg: &ChatMessage,
    me: &AccountPublic,
    repository: &super::repository::Repository,
) -> Option<links::Reference> {
    let t = theme::palette(ui.ctx());
    let screen = ui.ctx().content_rect();
    let small = screen.width() <= 1080. || screen.height() <= 805.;
    let normal = TextFormat {
        font_id: FontId::proportional(if small { 14. } else { 14.5 }),
        line_height: Some(if small { 23.8 } else { 26.1 }),
        color: t.text,
        ..Default::default()
    };
    let mut job = LayoutJob::default();
    let mut refs = Vec::new();
    let mut start = 0;
    let mut byte = 0;
    while byte < text.len() {
        let ch = text[byte..].chars().next().unwrap();
        let token = if ch == '`' {
            let run = text[byte..].bytes().take_while(|&b| b == b'`').count();
            if run > 1 {
                byte += run;
                continue;
            }
            let line = text[byte + 1..].split('\n').next().unwrap_or_default();
            line.find('`')
                .filter(|&n| !line[n + 1..].starts_with('`'))
                .map(|n| {
                    (
                        byte + n + 2,
                        &line[..n],
                        TextFormat {
                            font_id: FontId::monospace(12.5),
                            line_height: normal.line_height,
                            color: t.code_text,
                            background: t.surface3,
                            ..Default::default()
                        },
                    )
                })
        } else if ch == '@'
            && !text[..byte]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        {
            let len = text[byte + 1..]
                .bytes()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
                .count();
            let handle = &text[byte + 1..byte + 1 + len];
            let all = msg.mention_all && handle.eq_ignore_ascii_case("all");
            (all || msg.mentions.iter().any(|m| m.eq_ignore_ascii_case(handle))).then(|| {
                let mine = all || handle.eq_ignore_ascii_case(&me.username);
                (
                    byte + 1 + len,
                    &text[byte..byte + 1 + len],
                    TextFormat {
                        color: if mine { t.busy } else { t.accent_hover },
                        background: if mine { t.mention_bg } else { t.accent_soft },
                        ..normal.clone()
                    },
                )
            })
        } else {
            None
        };
        if let Some((end, content, fmt)) = token {
            links::append(
                &mut job,
                &mut refs,
                &text[start..byte],
                normal.clone(),
                msg.github_repo.as_deref(),
                t.accent,
            );
            job.append(content, 0.0, fmt);
            start = end;
            byte = end;
        } else {
            byte += ch.len_utf8();
        }
    }
    links::append(
        &mut job,
        &mut refs,
        &text[start..],
        normal,
        msg.github_repo.as_deref(),
        t.accent,
    );
    let preview = refs
        .iter()
        .find(|(r, target)| {
            !job.text[r.clone()].starts_with('#') || repository.cached_item(target).is_some()
        })
        .map(|(_, target)| target.clone());
    timeline_label::with_refs(ui, job, &refs);
    preview
}

fn editor_id(account: i64, room: i64) -> Id {
    Id::new(("composer", account, room))
}
fn cursor_range(text: &str, ctx: &egui::Context, id: Id) -> Range<usize> {
    let chars = TextEdit::load_state(ctx, id)
        .and_then(|state| state.cursor.char_range())
        .map(|c| c.as_sorted_char_range());
    let Some(chars) = chars else {
        return text.len()..text.len();
    };
    let byte_at = |idx: usize| text.char_indices().nth(idx).map_or(text.len(), |(b, _)| b);
    byte_at(chars.start.0)..byte_at(chars.end.0)
}

fn mention_range(text: &str, cursor: usize) -> Option<Range<usize>> {
    let before = text.get(..cursor)?;
    let at = before.rfind('@')?;
    if before[..at]
        .chars()
        .next_back()
        .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return None;
    }
    let prefix = &before[at + 1..];
    prefix
        .chars()
        .all(|c| c.is_alphanumeric() || c == '_' || c == '-')
        .then_some(at..cursor)
}

fn mention_options<'a>(room: &'a RoomSummary, prefix: &str, me: i64) -> Vec<(&'a str, &'a str)> {
    let lower = prefix.to_lowercase();
    let mut handles = Vec::new();
    if "all".starts_with(&lower) || "全体成员".contains(prefix) {
        handles.push(("all", "全体成员"));
    }
    handles.extend(
        room.members
            .iter()
            .filter(|m| {
                m.id != me
                    && (m.username.to_lowercase().contains(&lower)
                        || m.display_name.to_lowercase().contains(&lower))
            })
            .map(|m| (m.username.as_str(), m.display_name.as_str())),
    );
    handles
}

fn insert_text(
    text: &mut String,
    ctx: &egui::Context,
    id: Id,
    value: &str,
    complete_mention: bool,
) {
    let mut range = cursor_range(text, ctx, id);
    if complete_mention && range.is_empty() {
        if let Some(prefix) = mention_range(text, range.end) {
            range = prefix;
        }
    }
    let new_cursor = text[..range.start].chars().count() + value.chars().count();
    text.replace_range(range, value);
    set_cursor(ctx, id, new_cursor);
}
fn set_cursor(ctx: &egui::Context, id: Id, new_cursor: usize) {
    let mut state = TextEdit::load_state(ctx, id).unwrap_or_default();
    state
        .cursor
        .set_char_range(Some(CCursorRange::one(CCursor::new(new_cursor))));
    state.store(ctx, id);
    ctx.memory_mut(|m| m.request_focus(id));
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::core_client::CoreBridge;
    #[test]
    fn chat_clock_and_day_follow_local_midnight() {
        use chrono::TimeZone;
        let midnight = Local
            .with_ymd_and_hms(2024, 12, 10, 0, 0, 0)
            .single()
            .unwrap();
        let before = midnight.timestamp() - 1;
        assert_eq!(clock_label(before), "23:59");
        assert_eq!(clock_label(midnight.timestamp()), "00:00");
        assert_ne!(local_day(before), local_day(midnight.timestamp()));
        assert_eq!(day_label(Local::now().timestamp()), "今天");
        assert_eq!(local_day(i64::MAX), None);
        assert_eq!(clock_label(i64::MIN), "--:--");
    }

    fn account(id: i64, username: &str, status: PresenceStatus) -> AccountPublic {
        AccountPublic {
            id,
            username: username.to_owned(),
            display_name: username.to_uppercase(),
            status,
            status_note: String::new(),
            created_at: 0,
        }
    }
    pub(in crate::app) fn fixture() -> (AccountPublic, LocalStateResponse, SharedUiData) {
        let me = account(1, "myself", PresenceStatus::Online);
        let bot = account(2, "agent", PresenceStatus::Busy);
        let room = RoomSummary {
            id: 42,
            name: "群聊".to_owned(),
            created_by: 1,
            created_at: 0,
            unread_count: 1,
            unread_mentions: 1,
            members: vec![me.clone(), bot],
            last_message: None,
            last_read_msg_id: Some(0),
            cleared_through_msg_id: 0,
            github_repo: None,
        };
        let state = LocalStateResponse {
            server_url: "http://localhost:8080".to_owned(),
            server_version: None,
            server_reachable: true,
            require_invite_code: false,
            ui_account: Some(me.clone()),
            ui_connected: true,
            rooms: vec![room],
            managed_accounts: vec![],
            managed_clients: vec![],
            plugins: vec![],
        };
        let msg = ChatMessage {
            id: 7,
            room_id: 42,
            sender_id: 2,
            sender_username: "agent".to_owned(),
            sender_display_name: "AGENT".to_owned(),
            content: "@myself 中文消息\n```rust\nlet x = 42;\n```".to_owned(),
            mention_all: false,
            mentions: vec!["myself".to_owned()],
            github_repo: None,
            created_at: 0,
        };
        let mut snap = SharedUiData {
            active_room_id: Some(42),
            ..Default::default()
        };
        snap.room_messages.insert(42, vec![msg]);
        snap.first_unread.insert(42, 7);
        (me, state, snap)
    }
    fn key(key: egui::Key, mods: egui::Modifiers) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed: true,
            repeat: false,
            modifiers: mods,
        }
    }
    pub(in crate::app) fn painted(output: &egui::FullOutput, label: &str) -> Option<Rect> {
        output.shapes.iter().rev().find_map(|s| match &s.shape {
            egui::Shape::Text(txt) if txt.galley.text() == label => {
                let rect = txt.galley.rect.translate(txt.pos.to_vec2());
                assert!(
                    s.clip_rect.expand(1.5).contains_rect(rect),
                    "{label} clipped: {rect:?} inside {:?}",
                    s.clip_rect
                );
                Some(rect)
            }
            _ => None,
        })
    }
    #[test]
    fn workspace_paints_columns_and_new_message_marker_in_both_themes() {
        let (me, state, mut snap) = fixture();
        let messages = snap.room_messages.get_mut(&42).unwrap();
        let mut history = messages[0].clone();
        history.id = 6;
        history.content = "```markdown\n## 历史标题\n```".to_owned();
        messages[0]
            .content
            .push_str("\n```markdown\n**最新进度**\n```");
        messages.insert(0, history);
        let mut app = ChatDesktopApp::with_bridge(CoreBridge::disconnected());
        app.show_members = true;
        let ctx = egui::Context::default();
        theme::install(&ctx);
        for (width, theme) in [
            (1180.0, egui::Theme::Light),
            (1180.0, egui::Theme::Dark),
            (860.0, egui::Theme::Light),
        ] {
            ctx.set_theme(theme);
            let mut frame = || {
                ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(
                            egui::Pos2::ZERO,
                            vec2(width, 600.0),
                        )),
                        ..Default::default()
                    },
                    |ui| app.render_workspace(ui, &ctx, &snap, &state, &me),
                )
            };
            frame();
            let output = frame();
            let sidebar = painted(&output, "本机 AI 进程").unwrap();
            assert!(painted(&output, "状态备注，回车保存").is_none());
            let search = painted(&output, "搜索群聊").unwrap();
            assert!(search.top() < 120.);
            let head = painted(&output, "群聊").unwrap();
            let new = painted(&output, "新消息").unwrap();
            let code = painted(&output, "let x = 42;").unwrap();
            let history = painted(&output, "历史标题").unwrap();
            let recent = painted(&output, "最新进度").unwrap();
            assert!(history.bottom() < new.top() && new.bottom() < recent.top());
            let send = painted(&output, "发送").unwrap();
            assert!(
                sidebar.right() < head.left()
                    && head.bottom() < new.top()
                    && new.bottom() < code.top()
                    && code.bottom() < send.top()
            );
            assert_eq!(painted(&output, "退出群聊").is_some(), width >= 900.0);
            assert!(painted(&output, "提及你").is_some());
            assert!(!ctx
                .tessellate(output.shapes, output.pixels_per_point)
                .is_empty());
        }
    }
    #[test]
    fn mixed_message_renders_explicit_markdown_and_copies_its_source() {
        let (me, _, snap) = fixture();
        let mut msg = snap.room_messages[&42][0].clone();
        let source = "## 进度\r\n\r\n**已完成**";
        msg.content =
            format!("**原样**\r\n```markdown\r\n{source}\r\n```\r\n```rust\n**原样代码**\n```");
        let ctx = egui::Context::default();
        let frame = |events| {
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(410.0, 460.0))),
                    events,
                    ..Default::default()
                },
                |ui| {
                    message_body(ui, &msg, &me, &Default::default());
                },
            )
        };
        frame(vec![]);
        let output = frame(vec![]);
        for text in ["**原样**", "进度", "已完成", "**原样代码**"] {
            assert!(painted(&output, text).is_some(), "missing {text}");
        }
        for (label, expected) in [("复制 Markdown", source), ("复制", "**原样代码**")] {
            let pos = painted(&output, label).unwrap().center();
            let click = |pressed| {
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::default(),
                    },
                ]
            };
            frame(click(true));
            let released = frame(click(false));
            assert!(released.platform_output.commands.iter().any(|cmd| {
                matches!(cmd, egui::OutputCommand::CopyText(value) if value == expected)
            }));
        }
    }
    #[test]
    fn composer_confirms_mentions_preserves_ime_and_sends_only_after_commit() {
        let (me, state, _) = fixture();
        let room = &state.rooms[0];
        let ctx = egui::Context::default();
        let mut app = ChatDesktopApp::with_bridge(CoreBridge::disconnected());
        let id = editor_id(me.id, room.id);
        let scope = (me.id, room.id);
        let frame = |app: &mut ChatDesktopApp, events: Vec<egui::Event>| {
            let events = events
                .into_iter()
                .flat_map(|event| {
                    let mut release = event.clone();
                    if let egui::Event::Key { pressed, .. } = &mut release {
                        *pressed = false;
                        vec![event, release]
                    } else {
                        vec![event]
                    }
                })
                .collect();
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(510.0, 320.0))),
                    events,
                    ..Default::default()
                },
                |ui| {
                    app.compose(ui, room, &me, 45.0);
                },
            )
        };
        frame(&mut app, vec![]);
        app.composer_drafts.insert(scope, "前文 @".into());
        set_cursor(&ctx, id, 4);
        frame(&mut app, vec![]);
        frame(
            &mut app,
            vec![
                key(egui::Key::ArrowDown, egui::Modifiers::NONE),
                key(egui::Key::Enter, egui::Modifiers::NONE),
            ],
        );
        assert_eq!(app.composer_drafts[&scope], "前文 @agent ");
        frame(
            &mut app,
            vec![key(egui::Key::Enter, egui::Modifiers::SHIFT)],
        );
        assert_eq!(app.composer_drafts[&scope], "前文 @agent \n");
        app.composer_ime_active = true;
        frame(&mut app, vec![key(egui::Key::Enter, egui::Modifiers::NONE)]);
        assert!(!app.composer_drafts[&scope].is_empty());
        frame(
            &mut app,
            vec![
                egui::Event::Ime(egui::ImeEvent::Commit("文".to_owned())),
                key(egui::Key::Enter, egui::Modifiers::NONE),
            ],
        );
        assert!(!app.composer_drafts[&scope].is_empty());
        frame(&mut app, vec![key(egui::Key::Enter, egui::Modifiers::NONE)]);
        assert!(app.composer_drafts[&scope].is_empty());
        frame(&mut app, vec![egui::Event::Text("@ag".into())]);
        frame(&mut app, vec![key(egui::Key::Tab, egui::Modifiers::NONE)]);
        assert_eq!(app.composer_drafts[&scope], "@agent ");
        frame(&mut app, vec![egui::Event::Text("@".into())]);
        frame(
            &mut app,
            vec![key(egui::Key::Escape, egui::Modifiers::NONE)],
        );
        assert!(ctx.memory(|m| m.has_focus(id)));
        frame(&mut app, vec![key(egui::Key::Enter, egui::Modifiers::NONE)]);
        assert!(app.composer_drafts[&scope].is_empty());
    }
}
