//! Native window operations share the active page's header; no extra title strip.
use super::theme;
#[cfg(test)]
mod tests;
use egui::{
    vec2, Color32, Context, CursorIcon, Id, PointerButton, Rect, ResizeDirection, Sense, Stroke,
    StrokeKind, Ui, ViewportCommand,
};

pub(super) const WIDTH: f32 = 108.0;
const EDGE: f32 = 5.0;

fn maximized(ctx: &Context) -> bool {
    ctx.input(|i| i.viewport().maximized.unwrap_or(false))
}

fn toggle_size(ctx: &Context) {
    ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized(ctx)));
}

pub(super) fn drag_area(ui: &Ui, mut rect: Rect) {
    rect.min.y = rect.min.y.max(EDGE);
    let response = ui.interact(rect, ui.id().with("window_drag"), Sense::click_and_drag());
    if response.double_clicked_by(PointerButton::Primary) {
        toggle_size(ui.ctx());
    } else if response.drag_started_by(PointerButton::Primary) {
        ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
    }
}

pub(super) fn plain_header(ui: &Ui) {
    let mut rect = ui.max_rect().intersect(ui.ctx().content_rect());
    rect.max.x -= WIDTH;
    rect.max.y = rect.min.y + 34.;
    drag_area(ui, rect);
    controls_at(ui, 20.);
}

pub(super) fn take_close(ctx: &Context) -> bool {
    ctx.data_mut(|d| {
        d.remove_temp::<bool>(Id::new("request_window_close"))
            .unwrap_or_default()
    })
}

pub(super) fn controls(ui: &Ui) {
    controls_at(ui, theme::header_height(ui.ctx()) * 0.5);
}

fn controls_at(ui: &Ui, y: f32) {
    let ctx = ui.ctx();
    let t = theme::palette(ctx);
    let top = ctx.content_rect().right_top();
    let origin = top + vec2(-WIDTH, y);
    let is_max = maximized(ctx);
    let p = ui.painter();
    p.vline(origin.x, origin.y - 9.0..=origin.y + 9.0, (1., t.border));
    for (index, label) in ["最小化", if is_max { "还原" } else { "最大化" }, "关闭窗口"]
        .into_iter()
        .enumerate()
    {
        let center = origin + vec2(20.0 + index as f32 * 33., 0.);
        let r = Rect::from_center_size(center, vec2(31., 30.));
        let button = ui
            .interact(r, ui.id().with(("caption_button", index)), Sense::click())
            .on_hover_text(label);
        button.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label));
        let mut ink = t.muted;
        if button.hovered() || button.has_focus() {
            let bg = if index == 2 {
                Color32::from_rgb(211, 49, 65)
            } else {
                t.surface3
            };
            p.rect_filled(r, 7, bg);
            ink = if index == 2 { Color32::WHITE } else { t.text };
        }
        let stroke = Stroke::new(1.2, ink);
        let line = |x, y| p.line_segment([center - vec2(x, y), center + vec2(x, y)], stroke);
        match index {
            0 => {
                line(5., 0.);
            }
            1 => {
                if is_max {
                    p.add(egui::Shape::line(
                        vec![
                            center + vec2(-2., -3.),
                            center + vec2(-2., -5.),
                            center + vec2(5., -5.),
                            center + vec2(5., 2.),
                            center + vec2(3., 2.),
                        ],
                        stroke,
                    ));
                }
                let rect = if is_max {
                    Rect::from_center_size(center + vec2(-1., 1.), vec2(8., 8.))
                } else {
                    Rect::from_center_size(center, vec2(10., 10.))
                };
                p.rect_stroke(rect, 1, stroke, StrokeKind::Middle);
            }
            _ => {
                line(4.7, 4.7);
                line(4.7, -4.7);
            }
        }
        if button.clicked() {
            match index {
                0 => ctx.send_viewport_cmd(ViewportCommand::Minimized(true)),
                1 => toggle_size(ctx),
                _ => {
                    ctx.data_mut(|d| d.insert_temp(Id::new("request_window_close"), true));
                }
            }
        }
    }
}

fn resize_target(bounds: Rect, point: egui::Pos2) -> Option<(ResizeDirection, CursorIcon)> {
    use ResizeDirection::*;
    if !bounds.contains(point) {
        return None;
    }
    let near = |v, lo, hi| {
        if v < lo + EDGE {
            -1
        } else if v > hi - EDGE {
            1
        } else {
            0
        }
    };
    Some(
        match (
            near(point.x, bounds.left(), bounds.right()),
            near(point.y, bounds.top(), bounds.bottom()),
        ) {
            (-1, -1) => (NorthWest, CursorIcon::ResizeNorthWest),
            (1, -1) => (NorthEast, CursorIcon::ResizeNorthEast),
            (-1, 1) => (SouthWest, CursorIcon::ResizeSouthWest),
            (1, 1) => (SouthEast, CursorIcon::ResizeSouthEast),
            (-1, 0) => (West, CursorIcon::ResizeWest),
            (1, 0) => (East, CursorIcon::ResizeEast),
            (0, -1) => (North, CursorIcon::ResizeNorth),
            (0, 1) => (South, CursorIcon::ResizeSouth),
            _ => return None,
        },
    )
}

pub(super) fn resize_edges(ctx: &Context) {
    if maximized(ctx)
        || egui::Popup::is_any_open(ctx)
        || ctx.memory(|m| m.top_modal_layer().is_some())
    {
        return;
    }
    // A drag that began inside a text label must stay a selection even at an edge.
    let (pos, down, pressed) = ctx.input(|i| {
        (
            i.pointer.hover_pos(),
            i.pointer.any_down(),
            i.pointer.primary_pressed(),
        )
    });
    if down && !pressed {
        return;
    }
    if let Some((dir, cursor)) = pos.and_then(|p| resize_target(ctx.content_rect(), p)) {
        ctx.set_cursor_icon(cursor);
        if pressed {
            ctx.send_viewport_cmd(ViewportCommand::BeginResize(dir));
        }
    }
}
