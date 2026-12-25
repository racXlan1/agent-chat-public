use crate::app::repository::links;
use egui::{
    emath::TSTransform, response::Flags, text_selection::LabelSelectionState, Context, CursorIcon,
    Id, Label, OpenUrl, Pos2, Rect, Response, Sense, Stroke, Ui, WidgetInfo, WidgetText,
    WidgetType,
};

fn source_id(ctx: &Context) -> Id {
    Id::new(("timeline_selection_source", ctx.viewport_id()))
}

#[derive(Clone, Copy)]
struct EdgeSelection {
    id: Id,
    pointer: Pos2,
    projected: Pos2,
}

#[derive(Clone, Default)]
struct DragLayout {
    timeline: Option<Id>,
    origin: Pos2,
    labels: Vec<(Id, Rect)>,
    edge: Option<EdgeSelection>,
    copy_bottom: Option<f32>,
    copy_offset: f32,
    next_message: bool,
}

pub(super) fn begin_pass(ui: &Ui, viewport: Rect) {
    let key = source_id(ui.ctx());
    let origin = ui.min_rect().min;
    let pointer = ui.ctx().pointer_interact_pos();
    let pointer = pointer.filter(|p| {
        let local = *p - origin.to_vec2();
        viewport.x_range().contains(local.x)
            && !viewport.y_range().contains(local.y)
            && source_response(ui.ctx()).is_some_and(|r| {
                r.dragged_by(egui::PointerButton::Primary)
                    || r.drag_stopped_by(egui::PointerButton::Primary)
            })
    });
    // Content-relative label locations survive scrolling. Choose a single edge
    // target before painting any selection, including when a drag reverses direction.
    ui.data_mut(|d| {
        let layout = d.get_temp_mut_or_default::<DragLayout>(key.with("layout"));
        layout.timeline = Some(ui.stack().id);
        layout.copy_bottom = None;
        layout.copy_offset = 0.;
        layout.edge = pointer.and_then(|pointer| {
            let projected = viewport.clamp(pointer - origin.to_vec2());
            let (id, _) = layout
                .labels
                .iter()
                .filter_map(|(id, rect)| {
                    let visible = viewport.intersect(*rect);
                    visible
                        .is_positive()
                        .then(|| (*id, visible.distance_sq_to_pos(projected)))
                })
                .min_by(|a, b| a.1.total_cmp(&b.1))?;
            Some(EdgeSelection {
                id,
                pointer,
                projected: projected + origin.to_vec2(),
            })
        });
        layout.origin = origin;
        layout.labels.clear();
    });
}

pub(super) fn begin_message_copy(ui: &Ui) {
    let key = source_id(ui.ctx()).with("layout");
    ui.data_mut(|d| d.get_temp_mut_or_default::<DragLayout>(key).next_message = true);
}

// egui guesses paragraph breaks from the gap between selected labels. Collapse
// only the visual gap occupied by sender headers, never blank lines in the text.
fn copy_offset(ui: &Ui, top: f32, height: f32) -> f32 {
    let key = source_id(ui.ctx()).with("layout");
    ui.data_mut(|d| {
        let layout = d.get_temp_mut_or_default::<DragLayout>(key);
        if !ui.stack().iter().any(|s| Some(s.id) == layout.timeline) {
            return 0.;
        }
        if std::mem::take(&mut layout.next_message) {
            if let Some(bottom) = layout.copy_bottom {
                layout.copy_offset += (top - bottom - 1.).max(0.);
            }
        }
        layout.copy_bottom = Some(top + height);
        layout.copy_offset
    })
}

pub(super) fn dragging(ctx: &Context) -> bool {
    ctx.input(|i| i.pointer.primary_down())
        && source_response(ctx).is_some_and(|response| response.is_pointer_button_down_on())
}

fn source_response(ctx: &Context) -> Option<Response> {
    let key = source_id(ctx);
    ctx.data(|data| data.get_temp::<Id>(key))
        .and_then(|id| ctx.read_response(id))
}

pub(in crate::app) fn show(ui: &mut Ui, label: Label) -> Response {
    render(ui, label, false, &[])
}

pub(in crate::app) fn with_refs(
    ui: &mut Ui,
    job: egui::text::LayoutJob,
    links: &[links::Span],
) -> Response {
    render(ui, Label::new(job).wrap(), false, links)
}

pub(in crate::app) fn link(ui: &mut Ui, text: impl Into<WidgetText>, url: &str) -> Response {
    let response = render(ui, Label::new(text).sense(Sense::click()), true, &[]);
    let new_tab = response.clicked_with_open_in_background();
    if new_tab || response.clicked() {
        if let Some(target) = links::from_url(url) {
            target.open(ui.ctx());
        } else {
            ui.open_url(OpenUrl {
                url: url.to_owned(),
                new_tab,
            });
        }
    }
    if ui.style().url_in_tooltip {
        response.on_hover_text(url)
    } else {
        response
    }
}

fn render(ui: &mut Ui, label: Label, is_link: bool, links: &[links::Span]) -> Response {
    let (pos, galley, response) = label.layout_in_ui(ui);
    let kind = if is_link {
        WidgetType::Link
    } else {
        WidgetType::Label
    };
    response.widget_info(|| WidgetInfo::labeled(kind, ui.is_enabled(), galley.text()));
    let visible = ui.is_rect_visible(response.rect);
    let selectable = ui.style().interaction.selectable_labels;
    if visible
        && selectable
        && response.is_pointer_button_down_on()
        && ui.input(|i| i.pointer.primary_pressed())
    {
        let key = source_id(ui.ctx());
        ui.data_mut(|data| {
            let layout = data.get_temp_mut_or_default::<DragLayout>(key.with("layout"));
            if ui.stack().iter().any(|s| Some(s.id) == layout.timeline) {
                data.insert_temp(key, response.id);
            }
        });
    }

    let edge =
        if selectable && ui.input(|i| i.pointer.primary_down() || i.pointer.primary_released()) {
            let key = source_id(ui.ctx()).with("layout");
            let mut rect = response.rect;
            rect.min.x = rect.min.x.max(ui.clip_rect().min.x);
            rect.max.x = rect.max.x.min(ui.clip_rect().max.x);
            ui.data_mut(|d| {
                let layout = d.get_temp_mut_or_default::<DragLayout>(key);
                if !ui.stack().iter().any(|s| Some(s.id) == layout.timeline) {
                    return None;
                }
                layout
                    .labels
                    .push((response.id, rect.translate(-layout.origin.to_vec2())));
                layout.edge.filter(|edge| visible && edge.id == response.id)
            })
        } else {
            None
        };

    // egui clears a selection when either endpoint is missing for a frame.
    // Include clipped labels while selecting so the anchor and everything between
    // the endpoints are also available when Ctrl+C arrives after release.
    if !visible
        && !(selectable
            && ui
                .ctx()
                .plugin::<LabelSelectionState>()
                .lock()
                .has_selection())
    {
        return response;
    }
    let over_ref = links::hit(&response, pos, &galley, links);
    let color = if is_link {
        ui.visuals().hyperlink_color
    } else {
        ui.visuals().text_color()
    };
    let underline = if is_link && (response.hovered() || response.has_focus()) {
        Stroke::new(ui.style().interact(&response).fg_stroke.width, color)
    } else if !is_link && (response.highlighted() || response.has_focus()) {
        Stroke::new(1.0, color)
    } else {
        Stroke::NONE
    };
    if selectable {
        // The native selector also checks the clipped galley's horizontal range
        // for drag targets. An empty clip keeps offscreen rows out of hit testing.
        let clip = ui.clip_rect();
        if !visible {
            ui.set_clip_rect(Rect::NOTHING);
        }
        // The user may reverse direction by moving directly from above the anchor
        // into the composer. No label actually contains that pointer. Feed the
        // closest visible label a hit for selection only, clamping to the edge
        // so even a single multi-screen paragraph stops at its visible line.
        let mut selection_response = response.clone();
        let mut restore_transform = None;
        if let Some(edge) = edge {
            selection_response.flags.insert(Flags::CONTAINS_POINTER);
            if galley.cursor_from_pos(edge.pointer - pos)
                != galley.cursor_from_pos(edge.projected - pos)
            {
                // Map just this selection hit back to the visible row. The painter
                // still emits the galley at its original position.
                let ctx = ui.ctx();
                let old = ctx
                    .layer_transform_to_global(ui.layer_id())
                    .unwrap_or_default();
                ctx.set_transform_layer(
                    ui.layer_id(),
                    TSTransform::from_translation(edge.pointer - edge.projected) * old,
                );
                restore_transform = Some(old);
            }
        } else if ui.input(|i| i.events.contains(&egui::Event::Copy)) {
            let offset = copy_offset(ui, pos.y, galley.size().y);
            if offset > 0. {
                let ctx = ui.ctx();
                let old = ctx
                    .layer_transform_to_global(ui.layer_id())
                    .unwrap_or_default();
                ctx.set_transform_layer(
                    ui.layer_id(),
                    old * TSTransform::from_translation(egui::vec2(0., -offset)),
                );
                restore_transform = Some(old);
            }
        }
        LabelSelectionState::label_text_selection(
            ui,
            &selection_response,
            pos,
            galley,
            color,
            underline,
        );
        if let Some(old) = restore_transform {
            ui.ctx().set_transform_layer(ui.layer_id(), old);
        }
        if !visible {
            ui.set_clip_rect(clip);
        }
    } else {
        ui.painter()
            .add(egui::epaint::TextShape::new(pos, galley, color).with_underline(underline));
    }
    if (is_link || over_ref) && response.hovered() {
        ui.set_cursor_icon(CursorIcon::PointingHand);
    }
    response
}
