use super::*;

pub(super) fn id(account: i64, room: i64) -> Id {
    Id::new(("message_search", account, room))
}

pub(super) fn active(ctx: &egui::Context, id: Id) -> bool {
    ctx.data(|d| d.get_temp::<String>(id).is_some())
}

pub(super) fn open(ctx: &egui::Context, id: Id) {
    ctx.data_mut(|d| {
        d.get_temp_mut_or_default::<String>(id);
        d.insert_temp(id.with("focus"), true);
    });
    ctx.request_repaint();
}

pub(super) fn close(ctx: &egui::Context, id: Id) {
    ctx.data_mut(|d| {
        d.remove::<String>(id);
        d.remove::<bool>(id.with("focus"));
    });
    ctx.memory_mut(|m| m.surrender_focus(id.with("field")));
}

pub(super) fn toggle(ctx: &egui::Context, id: Id) {
    if active(ctx, id) {
        close(ctx, id);
    } else {
        open(ctx, id);
    }
}

/// Keep search local to the active room's loaded history. Selecting all on
/// Ctrl+F makes repeated searches work without clearing the field manually.
pub(super) fn field(ui: &mut Ui, id: Id) -> (String, bool) {
    let Some(mut value) = ui.data(|d| d.get_temp::<String>(id)) else {
        return Default::default();
    };
    let t = theme::palette(ui.ctx());
    let mut changed = false;
    let mut close_clicked = false;
    Frame::NONE
        .inner_margin(Margin::symmetric(15, 8))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 7.;
                let field_id = id.with("field");
                let focus =
                    ui.data_mut(|d| d.remove_temp::<bool>(id.with("focus")).unwrap_or_default());
                if focus {
                    let mut state = TextEdit::load_state(ui.ctx(), field_id).unwrap_or_default();
                    state.cursor.set_char_range(Some(CCursorRange::two(
                        CCursor::new(0),
                        CCursor::new(value.chars().count()),
                    )));
                    state.store(ui.ctx(), field_id);
                    ui.memory_mut(|m| m.request_focus(field_id));
                }
                let res = ui.add(
                    TextEdit::singleline(&mut value)
                        .id(field_id)
                        .margin(Margin {
                            left: 34,
                            right: 8,
                            top: 8,
                            bottom: 8,
                        })
                        .desired_width((ui.available_width() - 39.).max(40.))
                        .background_color(t.surface)
                        .hint_text("在本群搜索已加载的消息"),
                );
                changed = res.changed();
                if focus {
                    res.request_focus();
                }
                paint_icon(
                    ui.painter(),
                    Icon::Search,
                    res.rect.left_center() + vec2(17., 0.),
                    t.faint,
                );
                if res.has_focus() {
                    theme::focus_ring(ui.painter(), res.rect, 8);
                }
                close_clicked = icon_button(ui, Icon::Close, "关闭搜索 (Esc)").clicked();
            });
        });
    if close_clicked {
        close(ui.ctx(), id);
        return Default::default();
    }
    let needle = value.trim().to_lowercase();
    ui.data_mut(|d| d.insert_temp(id, value));
    (needle, changed)
}

pub(super) fn matches(msg: &ChatMessage, needle: &str) -> bool {
    msg.content.to_lowercase().contains(needle)
        || msg.sender_display_name.to_lowercase().contains(needle)
        || msg.sender_username.to_lowercase().contains(
            needle
                .strip_prefix('@')
                .filter(|s| !s.is_empty())
                .unwrap_or(needle),
        )
}
