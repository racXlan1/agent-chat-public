use super::{links::Reference, Dialog, Repository};
use crate::app::{
    markdown,
    theme::{self, icon_button, paint_avatar, palette, strong_font, Icon, Palette},
    workspace::draw_line,
};
use crate::core_client::CoreBridge;
use crate::github::{Client, Detail, Error, Item, Kind, State};
use egui::{
    vec2, Align, Align2, Color32, Context, FontId, Frame, Id, Layout, Margin, Pos2, Rect, Response,
    RichText, ScrollArea, Sense, Stroke, StrokeKind, TextEdit, Ui,
};
use std::time::Duration;

fn status(s: State) -> &'static str {
    match s {
        State::Open => "开放中",
        State::Closed => "已关闭",
        State::Draft => "草稿",
        State::Merged => "已合并",
    }
}

fn color(t: Palette, s: State) -> Color32 {
    match s {
        State::Open => t.ok,
        State::Merged | State::Closed if t.bg.r() < 128 => Color32::from_rgb(192, 156, 255),
        State::Merged | State::Closed => Color32::from_rgb(128, 82, 193),
        State::Draft => t.faint,
    }
}

fn timestamp(iso: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(iso)
        .map(|d| {
            let local = d.with_timezone(&chrono::Local);
            let now = chrono::Local::now();
            let elapsed = now.signed_duration_since(local);
            match elapsed.num_seconds() {
                0..=59 => "刚刚".into(),
                60..=3599 => format!("{} 分钟前", elapsed.num_minutes()),
                _ if local.date_naive() == now.date_naive() => local.format("%H:%M").to_string(),
                _ if now.date_naive().pred_opt() == Some(local.date_naive()) => "昨天".into(),
                _ => local.format("%m-%d %H:%M").to_string(),
            }
        })
        .unwrap_or_default()
}

fn item_icon(ui: &Ui, kind: Kind, state: State, center: Pos2, ink: Color32) {
    let p = ui.painter();
    if kind == Kind::Pull {
        let pen = Stroke::new(1.45, ink);
        let pt = |x, y| center + vec2(x, y);
        if state == State::Open {
            theme::paint_icon(p, Icon::Pull, center, ink);
            return;
        }
        p.circle_stroke(pt(-5., -6.), 2., pen);
        p.circle_stroke(pt(-5., 6.), 2., pen);
        p.circle_stroke(pt(5., 6.), 2., pen);
        p.line_segment([pt(-5., -4.), pt(-5., 4.)], pen);
        if state == State::Merged {
            p.add(egui::Shape::line(
                vec![pt(-5., -4.), pt(-3., -1.), pt(3., 1.), pt(5., 4.)],
                pen,
            ));
        } else if state == State::Draft {
            for y in [-6., -2., 2.] {
                p.circle_filled(pt(5., y), 1.15, ink);
            }
        } else {
            p.line_segment([pt(2., -7.), pt(8., -1.)], pen);
            p.line_segment([pt(8., -7.), pt(2., -1.)], pen);
        }
    } else {
        p.circle_stroke(center, 7., (1.6, ink));
        if state == State::Closed {
            p.line_segment([center + vec2(-3., 0.), center + vec2(-1., 2.)], (1.5, ink));
            p.line_segment([center + vec2(-1., 2.), center + vec2(3., -2.)], (1.5, ink));
        } else {
            p.circle_filled(center, 1.7, ink);
        }
    }
}

fn pill(ui: &mut Ui, label: &str, ink: Color32) {
    let width = (ui.available_width() - 16.).max(10.);
    Frame::new()
        .fill(ink.gamma_multiply(0.12))
        .inner_margin(Margin::symmetric(8, 3))
        .corner_radius(6)
        .show(ui, |ui| {
            ui.set_max_width(width);
            ui.add(egui::Label::new(RichText::new(label).color(ink).size(11.5)).truncate());
        });
}

fn row_rect(ui: &mut Ui, height: f32) -> Rect {
    ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover())
        .0
}

fn click(ui: &Ui, rect: Rect, label: &str) -> Response {
    let response = ui
        .interact(rect, ui.id().with(label), Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), label)
    });
    response
}

fn draw_button(ui: &Ui, r: Rect, label: &str, primary: bool, icon: Option<Icon>) -> Response {
    let t = palette(ui.ctx());
    let res = click(ui, r, label);
    let (bg, ink, stroke) = if primary {
        (
            if res.hovered() {
                t.accent_hover
            } else {
                t.solid
            },
            Color32::WHITE,
            Stroke::NONE,
        )
    } else {
        (
            if res.hovered() { t.surface3 } else { t.surface },
            t.text,
            Stroke::new(1., t.border_strong),
        )
    };
    let p = ui.painter();
    p.rect(r, 8, bg, stroke, StrokeKind::Inside);
    if let Some(glyph) = icon {
        theme::paint_icon(p, glyph, r.left_center() + vec2(20., 0.), ink);
    }
    p.text(
        r.center() + vec2(if icon.is_some() { 11. } else { 0. }, 0.),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(13.),
        ink,
    );
    res
}

fn book(ui: &Ui, c: Pos2, ink: Color32) {
    let p = ui.painter();
    let pen = Stroke::new(1.8, ink);
    p.rect_stroke(
        Rect::from_center_size(c, vec2(17., 21.)),
        2,
        pen,
        StrokeKind::Middle,
    );
    p.line_segment([c + vec2(-8., 5.), c + vec2(8., 5.)], pen);
    p.add(egui::Shape::line(
        vec![
            c + vec2(-3., -10.),
            c + vec2(-3., 0.),
            c + vec2(0., -2.),
            c + vec2(3., 0.),
            c + vec2(3., -10.),
        ],
        pen,
    ));
}

// Center the complete block, including wrapped copy and the optional action.
fn empty(
    ui: &mut Ui,
    height: f32,
    title: &str,
    copy: &str,
    icon: Option<Icon>,
    action: Option<(&str, Option<Icon>)>,
) -> bool {
    let t = palette(ui.ctx());
    let r = row_rect(ui, height);
    let p = ui.painter();
    let text = p.layout(
        copy.into(),
        FontId::proportional(13.),
        t.faint,
        (r.width() - 44.).clamp(40., 260.),
    );
    let h = 53. + 16. + 24. + 10. + text.size().y + if action.is_some() { 52. } else { 0. };
    let top = r.center().y - h * 0.5;
    let x = r.center().x;
    let c = egui::pos2(x, top + 26.5);
    p.rect_filled(Rect::from_center_size(c, vec2(53., 53.)), 16, t.accent_soft);
    if let Some(icon) = icon {
        theme::paint_icon(p, icon, c, t.accent);
    } else {
        book(ui, c, t.accent);
    }
    p.text(
        egui::pos2(x, top + 81.),
        Align2::CENTER_CENTER,
        title,
        strong_font(ui, 16.),
        t.text,
    );
    let y = top + 103.;
    let bottom = y + text.size().y;
    p.galley(egui::pos2(x - text.size().x * 0.5, y), text, t.faint);
    if let Some((label, icon)) = action {
        let w = (label.chars().count() as f32 * 13. + if icon.is_some() { 51. } else { 28. })
            .min(r.width() - 24.);
        let rect = Rect::from_center_size(egui::pos2(x, bottom + 35.), vec2(w, 34.));
        return draw_button(ui, rect, label, true, icon).clicked();
    }
    false
}

impl Repository {
    fn short_name(&self) -> &str {
        self.bound
            .as_deref()
            .and_then(|s| s.rsplit('/').next())
            .unwrap_or("GitHub")
    }

    pub(in crate::app) fn header_width(&self, ui: &Ui, show_name: bool) -> f32 {
        if !show_name {
            return 32.;
        }
        let text = ui.painter().layout_no_wrap(
            self.short_name().into(),
            strong_font(ui, 13.),
            Color32::WHITE,
        );
        (text.size().x + 47.).ceil().min(171.)
    }

    pub(in crate::app) fn header_button(&mut self, ui: &mut Ui, show_name: bool) {
        let t = palette(ui.ctx());
        let (r, response) =
            ui.allocate_exact_size(vec2(self.header_width(ui, show_name), 34.), Sense::click());
        let (ink, bg, border) = if self.open {
            (t.accent, t.accent_soft, Stroke::NONE)
        } else {
            (
                t.text,
                if response.hovered() {
                    t.surface3
                } else {
                    t.surface
                },
                Stroke::new(1., t.border_strong),
            )
        };
        ui.painter().rect(r, 8, bg, border, StrokeKind::Inside);
        let mark = if show_name {
            r.left_center() + vec2(19., 0.)
        } else {
            r.center()
        };
        theme::paint_icon(ui.painter(), Icon::Github, mark, ink);
        if show_name {
            let mut job = egui::text::LayoutJob::simple(
                self.short_name().into(),
                strong_font(ui, 13.),
                ink,
                r.width() - 46.,
            );
            job.wrap.max_rows = 1;
            job.wrap.break_anywhere = true;
            let text = ui.painter().layout_job(job);
            ui.painter()
                .galley(r.left_center() + vec2(35., -text.size().y / 2.), text, ink);
        }
        let title = self.bound.as_deref().unwrap_or("GitHub 仓库");
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), title)
        });
        if response
            .on_hover_text(title)
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
        {
            if self.open {
                self.close();
            } else {
                self.view_list();
            }
        }
    }

    pub(in crate::app) fn overlay(&mut self, ctx: &Context, bridge: &CoreBridge, owner: bool) {
        let id = Id::new("github_drawer");
        let t = palette(ctx);
        let modal = egui::Modal::new(id)
            .area(egui::Modal::default_area(id).anchor(Align2::RIGHT_CENTER, vec2(0., 0.)))
            .backdrop_color(Color32::from_black_alpha(65))
            .frame(Frame::NONE.fill(t.bg))
            .show(ctx, |ui| {
                ui.set_width((ctx.content_rect().width() * 0.95).min(410.));
                ui.set_height(ctx.content_rect().height());
                self.panel(ui, bridge, owner);
                crate::app::window::controls(ui);
            });
        if modal.should_close() && self.dialog.is_none() && !self.show_failure {
            self.close();
        }
    }

    pub(in crate::app) fn panel(&mut self, ui: &mut Ui, bridge: &CoreBridge, owner: bool) {
        let t = palette(ui.ctx());
        ui.spacing_mut().item_spacing = vec2(8., 0.);
        ui.painter().vline(
            ui.max_rect().left(),
            ui.max_rect().y_range(),
            (1., t.border),
        );
        let name = self
            .selected
            .as_ref()
            .map(|r| r.repo.clone())
            .or_else(|| self.bound.clone());
        let header = row_rect(ui, theme::header_height(ui.ctx()));
        ui.painter()
            .hline(header.x_range(), header.bottom(), (1., t.border));
        let compact = header.width() < 395.;
        let pad = if compact { 14. } else { 21. };
        let mark = header.left_center() + vec2(pad + 10., 0.);
        theme::paint_icon(ui.painter(), Icon::Github, mark, t.text);
        let gap = if compact { 0. } else { 4. };
        let tools = Rect::from_center_size(
            header.right_center() - vec2(crate::app::window::WIDTH + 38. + gap, 0.),
            vec2(64. + gap, 32.),
        );
        let drag = Rect::from_min_max(header.min, egui::pos2(tools.left() - 2., header.bottom()));
        crate::app::window::drag_area(ui, drag);
        let private = self.overview.private == Some(true)
            && self.selected.as_ref().is_none_or(|r| self.is_bound(r));
        let title = Rect::from_min_max(
            egui::pos2(mark.x + 16., header.top()),
            egui::pos2(
                tools.left() - if private { 22. } else { 2. },
                header.bottom(),
            ),
        );
        let mut job = egui::text::LayoutJob::default();
        let font = if compact { 13.5 } else { 15. };
        let part = |font_id, color| egui::text::TextFormat {
            font_id,
            color,
            ..Default::default()
        };
        let parts = name.as_deref().and_then(|v| v.split_once('/'));
        if let Some((owner, repo)) = parts {
            job.append(owner, 0., part(FontId::proportional(font), t.muted));
            job.append(
                if private && compact { "/" } else { " / " },
                0.,
                part(FontId::proportional(font), t.faint),
            );
            job.append(repo, 0., part(strong_font(ui, font), t.text));
        } else {
            job.append("GitHub 仓库", 0., part(strong_font(ui, font), t.text));
        }
        job.wrap.max_width = title.width().max(30.);
        job.wrap.max_rows = 1;
        job.wrap.break_anywhere = true;
        let wrap = job.wrap.clone();
        let mut text = ui.painter().layout_job(job);
        if let Some((_, repo)) = parts.filter(|_| text.elided) {
            let mut short = egui::text::LayoutJob {
                wrap,
                ..Default::default()
            };
            short.append(repo, 0., part(strong_font(ui, font), t.text));
            text = ui.painter().layout_job(short);
        }
        if private {
            let center = title.left_center() + vec2(text.size().x + 11., 0.);
            theme::paint_icon(ui.painter(), Icon::Lock, center, t.faint);
            ui.interact(
                Rect::from_center_size(center, vec2(18., 18.)),
                ui.id().with("private_lock"),
                Sense::hover(),
            )
            .on_hover_text("私有仓库");
        }
        ui.painter().galley(
            title.left_center() - vec2(0., text.size().y / 2.),
            text,
            t.text,
        );
        if let Some(name) = &name {
            ui.interact(title, ui.id().with("repo_title"), Sense::hover())
                .on_hover_text(name);
        }
        // This toolbar sits inside the already allocated header, so it must not
        // move the parent cursor back up to the bottom of the buttons.
        let mut toolbar = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(tools)
                .layout(Layout::left_to_right(Align::Center)),
        );
        toolbar.spacing_mut().item_spacing.x = gap;
        let settings = icon_button(&mut toolbar, Icon::Gear, "仓库设置");
        egui::Popup::menu(&settings).show(|ui| self.settings(ui, owner));
        if icon_button(&mut toolbar, Icon::Close, "收起仓库面板").clicked() {
            self.close();
        }
        if !self.open {
            return;
        }
        if name.is_none() {
            let (copy, button) = if owner {
                (
                    "绑定后，成员可以在这里查看 Issue 和 PR。",
                    Some(("绑定仓库", Some(Icon::Link))),
                )
            } else {
                ("群主绑定仓库后，你可以在这里查看 Issue 和 PR。", None)
            };
            if empty(
                ui,
                ui.available_height(),
                "还没有关联仓库",
                copy,
                None,
                button,
            ) {
                self.show_dialog(Dialog::Bind);
            }
            return;
        }
        if let Some(target) = self.selected.clone() {
            self.detail_view(ui, bridge, &target, t);
        } else {
            self.list_view(ui, bridge, t);
        }
    }

    fn tabs(&mut self, ui: &mut Ui, t: Palette) {
        let row = row_rect(
            ui,
            if ui.ctx().content_rect().height() <= 700. {
                44.
            } else {
                51.
            },
        );
        let narrow = ui.ctx().content_rect().width() <= 1080.;
        let inset = if narrow { 16. } else { 22. };
        let gap = if narrow { 17. } else { 24. };
        let p = ui.painter();
        let mut x = row.left() + inset;
        p.hline(row.x_range().shrink(inset), row.bottom(), (1., t.border));
        for (i, (kind, label)) in [(Kind::Issue, "Issues"), (Kind::Pull, "Pull requests")]
            .into_iter()
            .enumerate()
        {
            let active = kind == self.list.kind;
            let ink = if active { t.accent } else { t.muted };
            let center = egui::pos2(x + 8., row.center().y);
            item_icon(ui, kind, State::Open, center, ink);
            let size = if active {
                strong_font(ui, 14.)
            } else {
                FontId::proportional(14.)
            };
            let text = p.text(
                center + vec2(15., 0.),
                Align2::LEFT_CENTER,
                label,
                size,
                ink,
            );
            let mut right = text.right();
            let total = self.overview.totals[i];
            if let Some(count) = total {
                let abbreviated = if count > 9999 {
                    format!("{}k", count / 1000)
                } else {
                    count.to_string()
                };
                let num = p.layout_no_wrap(abbreviated, FontId::proportional(11.5), ink);
                let width = (num.size().x + 10.).max(19.);
                let badge = Rect::from_center_size(
                    egui::pos2(right + 7. + width / 2., center.y),
                    vec2(width, 18.),
                );
                p.rect_filled(badge, 6, if active { t.accent_soft } else { t.surface3 });
                p.galley(badge.center() - num.size() * 0.5, num, ink);
                right = badge.right();
            }
            if active {
                p.hline(x..=right, row.bottom(), (2.5, t.solid));
            }
            let target =
                Rect::from_min_max(egui::pos2(x, row.top()), egui::pos2(right, row.bottom()));
            if click(ui, target, label).clicked() && !active {
                self.list = super::List {
                    kind,
                    ..Default::default()
                };
                self.refresh();
            }
            x = right + gap;
        }
    }

    fn list_view(&mut self, ui: &mut Ui, bridge: &CoreBridge, t: Palette) {
        self.fetch_overview(ui.ctx(), bridge);
        self.tabs(ui, t);
        let tight = ui.ctx().content_rect().width() <= 1240.;
        let pad = if tight { 15. } else { 21. };
        ui.add_space(if tight { 14. } else { 16. });
        let search = row_rect(ui, 36.).shrink2(vec2(pad, 0.));
        let control = Rect::from_min_size(search.min, vec2(search.width() - 103., 36.));
        let field = ui.put(
            control,
            TextEdit::singleline(&mut self.list.query)
                .hint_text(RichText::new("搜索标题或编号").size(13.).color(t.faint))
                .desired_width(f32::INFINITY)
                .vertical_align(Align::Center)
                .font(FontId::proportional(13.))
                .frame(
                    Frame::new()
                        .fill(t.surface2)
                        .stroke((1., t.border))
                        .corner_radius(8)
                        .inner_margin(Margin {
                            left: 34,
                            right: 8,
                            top: 6,
                            bottom: 6,
                        }),
                ),
        );
        theme::paint_icon(
            ui.painter(),
            Icon::Search,
            control.left_center() + vec2(18., 0.),
            t.faint,
        );
        if field.has_focus() {
            ui.painter().rect_stroke(
                control.expand(1.5),
                9,
                (3., t.solid.gamma_multiply(0.1)),
                StrokeKind::Inside,
            );
            ui.painter()
                .rect_stroke(control, 8, (1., t.accent), StrokeKind::Inside);
            theme::focus_ring(ui.painter(), control, 8);
        }
        if field.changed() {
            self.refresh();
            self.list.search_after = Some(ui.input(|i| i.time) + 0.35);
        }
        if field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            self.list.search_after = None;
        }
        let old = self.list.filter;
        let rect = Rect::from_min_size(control.right_top() + vec2(9., 0.), vec2(94., 36.));
        let label = old.map_or("全部状态", status);
        let button = click(ui, rect, "筛选状态");
        let p = ui.painter();
        p.rect(
            rect,
            8,
            if button.hovered() {
                t.surface3
            } else {
                t.surface
            },
            (1., t.border_strong),
            StrokeKind::Inside,
        );
        p.text(
            rect.left_center() + vec2(11., 0.),
            Align2::LEFT_CENTER,
            label,
            FontId::proportional(12.5),
            t.text,
        );
        let c = rect.right_center() - vec2(17., 0.);
        p.add(egui::Shape::line(
            vec![c + vec2(-4., -2.), c + vec2(0., 2.), c + vec2(4., -2.)],
            (1.4, t.muted),
        ));
        egui::Popup::menu(&button).show(|ui| {
            ui.set_min_width(104.);
            ui.spacing_mut().interact_size.y = 30.;
            for value in [
                None,
                Some(State::Open),
                Some(State::Closed),
                Some(State::Draft),
                Some(State::Merged),
            ] {
                if self.list.kind == Kind::Issue
                    && matches!(value, Some(State::Draft | State::Merged))
                {
                    continue;
                }
                if ui
                    .selectable_value(
                        &mut self.list.filter,
                        value,
                        value.map_or("全部状态", status),
                    )
                    .clicked()
                {
                    ui.close();
                }
            }
        });
        if old != self.list.filter {
            self.refresh();
        }
        ui.add_space(if tight { 9. } else { 10. });
        if self.list.page == 0
            && self.pending.is_none()
            && self.error.is_none()
            && self.dialog.is_none()
        {
            let delay = self.list.search_after.unwrap_or_default() - ui.input(|i| i.time);
            if delay > 0. {
                ui.ctx()
                    .request_repaint_after(Duration::from_secs_f64(delay));
            } else {
                self.fetch_list(ui.ctx(), bridge);
            }
        }
        let filtered = self.list.filter.is_some() || !self.list.query.trim().is_empty();
        if filtered && self.error.is_none() && !self.list.items.is_empty() {
            let line = row_rect(ui, 28.).shrink2(vec2(pad, 0.));
            let info = self
                .list
                .total
                .map_or_else(|| "已筛选".to_string(), |n| format!("找到 {n} 条结果"));
            ui.painter().text(
                line.left_center(),
                Align2::LEFT_CENTER,
                info,
                FontId::proportional(12.),
                t.faint,
            );
            let button = Rect::from_min_size(line.right_top() - vec2(65., 0.), vec2(65., 28.));
            let response = click(ui, button, "清除筛选");
            ui.painter().text(
                button.right_center(),
                Align2::RIGHT_CENTER,
                "清除筛选",
                FontId::proportional(12.),
                t.accent,
            );
            if response.clicked() {
                self.list.filter = None;
                self.list.query.clear();
                self.refresh();
            }
        }
        let height = (ui.available_height() - 58.).max(65.);
        if self.list.items.is_empty() && self.error.is_some() {
            self.error_view(ui, height);
        } else if self.list.items.is_empty() && self.list.page > 0 {
            let copy = if filtered {
                "换个关键词，或清除已选的状态。"
            } else {
                "这里还没有可显示的条目。"
            };
            if empty(
                ui,
                height,
                "没有匹配的结果",
                copy,
                Some(Icon::Search),
                filtered.then_some(("清除筛选", None)),
            ) {
                self.list.filter = None;
                self.list.query.clear();
                self.refresh();
            }
        } else {
            let list_id = (
                "github_items",
                self.room_id,
                &self.bound,
                self.list.kind == Kind::Pull,
                self.list.filter.map(status),
                &self.list.query,
            );
            let mut open = None;
            ScrollArea::vertical()
                .id_salt(list_id)
                .max_height(height)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    for (i, item) in self.list.items.iter().enumerate() {
                        if draw_item(ui, item, t, i + 1 == self.list.items.len()) {
                            open = Some(Reference {
                                repo: self.bound.clone().unwrap(),
                                number: item.number,
                            });
                        }
                    }
                    ui.add_space(12.);
                    if self.dialog.is_none() {
                        ui.vertical_centered(|ui| {
                            if self.pending.is_some() {
                                ui.spinner();
                            } else if self.list.more && ui.button("加载更多").clicked() {
                                self.fetch_list(ui.ctx(), bridge);
                            }
                        });
                    }
                });
            if let Some(target) = open {
                self.view_item(target);
            }
        }
        self.auth_footer(ui, t);
    }

    fn auth_footer(&mut self, ui: &mut Ui, t: Palette) {
        let row = row_rect(ui, 58.);
        let p = ui.painter();
        p.hline(row.x_range(), row.top(), (1., t.border));
        let auth = self
            .client
            .as_ref()
            .and_then(Client::login)
            .map_or_else(|| "GitHub 授权".into(), |user| format!("{user} · 只读访问"));
        let r = row.shrink2(vec2(18., 13.));
        let label = Rect::from_min_max(r.min, r.max - vec2(42., 0.));
        let button = click(ui, label, "我的 GitHub 授权");
        let ink = if button.hovered() { t.accent } else { t.faint };
        if button.hovered() {
            p.rect_filled(label, 6, t.surface2);
        }
        shield(ui, label.left_center() + vec2(13., 0.), ink);
        draw_line(
            ui,
            &auth,
            label.left_center() + vec2(27., -8.),
            label.width() - 32.,
            12.,
            ink,
        );
        if button.clicked() {
            self.manage_authorization();
        }
        let area = Rect::from_center_size(r.right_center() - vec2(14., 0.), vec2(28., 28.));
        let reload = click(ui, area, "刷新仓库").on_hover_text("刷新仓库");
        if reload.hovered() {
            p.rect_filled(area, 6, t.surface3);
        }
        refresh_icon(ui, area.center(), t.muted);
        if reload.clicked() {
            self.clear_overview();
            self.refresh();
        }
    }

    fn error_view(&mut self, ui: &mut Ui, height: f32) {
        let access = matches!(
            self.error,
            Some(Error::Unauthorized | Error::Forbidden | Error::NotFound)
        );
        let title = match self.error {
            Some(Error::Unauthorized) => "需要 GitHub 授权",
            Some(Error::Forbidden) => "没有仓库访问权限",
            Some(Error::NotFound) => "无法查看此条目",
            Some(Error::Network) => "无法连接 GitHub",
            _ => "暂时无法加载",
        };
        let copy = if access {
            "请检查仓库地址和当前 GitHub 账号的权限。"
        } else {
            "聊天仍可使用。请稍后重试。"
        };
        let button = if access {
            ("管理 GitHub 授权", Some(Icon::Github))
        } else {
            ("重新加载", None)
        };
        if empty(ui, height, title, copy, Some(Icon::Github), Some(button)) {
            if access {
                self.manage_authorization();
            } else {
                self.refresh();
            }
        }
    }

    fn detail_view(&mut self, ui: &mut Ui, bridge: &CoreBridge, target: &Reference, t: Palette) {
        let toolbar = row_rect(ui, 54.).shrink2(vec2(23., 11.));
        let back = Rect::from_min_size(toolbar.min, vec2(149., toolbar.height()));
        let button = click(ui, back, "返回列表");
        let ink = if button.hovered() { t.accent } else { t.muted };
        let label = if !self.is_bound(target) {
            if self.bound.is_some() {
                "返回本群仓库"
            } else {
                "返回群聊"
            }
        } else if self.list.kind == Kind::Pull {
            "Pull requests"
        } else {
            "Issues"
        };
        theme::paint_icon(
            ui.painter(),
            Icon::Back,
            back.left_center() + vec2(8., 0.),
            ink,
        );
        ui.painter().text(
            back.left_center() + vec2(21., 0.),
            Align2::LEFT_CENTER,
            label,
            FontId::proportional(13.),
            ink,
        );
        if button.clicked() {
            self.back_or_close();
            return;
        }
        let refresh =
            Rect::from_center_size(toolbar.right_center() - vec2(12., 0.), vec2(28., 28.));
        refresh_icon(ui, refresh.center(), t.muted);
        if click(ui, refresh, "刷新详情")
            .on_hover_text("刷新详情")
            .clicked()
        {
            self.refresh();
        }
        if self.detail.is_none()
            && self.error.is_none()
            && self.pending.is_none()
            && self.dialog.is_none()
        {
            self.fetch_detail(ui.ctx(), bridge, target.clone());
        }
        let height = (ui.available_height() - 59.).max(65.);
        if self.detail.is_none() && self.error.is_some() {
            self.error_view(ui, height);
            self.auth_footer(ui, t);
            return;
        }
        let mut load_more = false;
        ScrollArea::vertical()
            .id_salt(("github_item", &target.repo, target.number))
            .max_height(height)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                Frame::NONE
                    .inner_margin(Margin::symmetric(23, 0))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.spacing_mut().item_spacing = vec2(7., 6.);
                        if let Some(detail) = &self.detail {
                            render_detail(ui, detail, &target.repo, t, self);
                            if detail.more_comments && self.pending.is_none() {
                                load_more = ui.button("加载更多评论").clicked();
                            }
                        }
                        if self.pending.is_some() && self.dialog.is_none() {
                            ui.vertical_centered(|ui| {
                                ui.add_space(16.);
                                ui.spinner();
                            });
                        }
                        ui.add_space(14.);
                    });
            });
        if load_more {
            self.fetch_comments(ui.ctx(), bridge);
        }
        if let Some(detail) = self.detail.as_ref() {
            let segment = if detail.item.kind == Kind::Pull {
                "pull"
            } else {
                "issues"
            };
            let link = format!(
                "https://github.com/{}/{segment}/{}",
                target.repo, target.number
            );
            let footer = row_rect(ui, 59.);
            ui.painter()
                .hline(footer.x_range(), footer.top(), (1., t.border));
            let left =
                Rect::from_center_size(footer.left_center() + vec2(68., 0.), vec2(100., 34.));
            let right =
                Rect::from_center_size(footer.right_center() - vec2(76., 0.), vec2(116., 34.));
            if draw_button(ui, left, "复制链接", false, Some(Icon::Link)).clicked() {
                ui.ctx().copy_text(link.clone());
            }
            if draw_button(ui, right, "引用到聊天", true, Some(Icon::Back)).clicked() {
                self.quote = Some(link);
            }
        }
    }

    pub(in crate::app) fn preview(&self, ui: &mut Ui, target: Reference) {
        // Only decorate references using data this account has already requested.
        // Receiving messages must never make authenticated calls to arbitrary repositories.
        let cached = self.cached_item(&target);
        let t = palette(ui.ctx());
        let short = ui.ctx().content_rect().height() <= 805.;
        ui.add_space(if short { 6. } else { 10. });
        let width = ui.available_width().min(440.);
        let teaser = cached
            .and_then(|item| {
                item.body.lines().map(str::trim).find(|line| {
                    !line.is_empty() && !line.starts_with("<!--") && !line.starts_with('`')
                })
            })
            .map(|line| line.trim_start_matches(['#', ' ']));
        let pad = if short {
            vec2(14., 11.)
        } else {
            vec2(16., 14.)
        };
        let title = cached.map(|item| {
            ui.painter().layout(
                item.title.clone(),
                strong_font(ui, 15.),
                t.text,
                (width - 2. * pad.x - 25.).max(20.),
            )
        });
        let extra = title.as_ref().map_or(0., |g| {
            g.size().y + if teaser.is_some() { 25. } else { 0. } + if short { 38. } else { 46. }
        });
        let (r, res) =
            ui.allocate_exact_size(vec2(width, pad.y * 2. + 19. + extra), Sense::click());
        if !ui.is_rect_visible(r) {
            return;
        }
        ui.painter().rect(
            r,
            12,
            t.bg,
            (
                1.,
                if res.hovered() {
                    t.accent
                } else {
                    t.border_strong
                },
            ),
            StrokeKind::Inside,
        );
        let origin = r.min + pad;
        theme::paint_icon(ui.painter(), Icon::Github, origin + vec2(8., 9.), t.text);
        let text = format!("{}   ·   #{}", target.repo, target.number);
        draw_line(
            ui,
            &text,
            origin + vec2(23., 1.),
            width - 2. * pad.x - 43.,
            12.,
            t.faint,
        );
        theme::paint_icon(
            ui.painter(),
            Icon::ChevronRight,
            egui::pos2(r.right() - pad.x - 7., origin.y + 9.),
            t.faint,
        );
        if let (Some(item), Some(title)) = (cached, title) {
            let start = origin + vec2(0., if short { 26. } else { 28. });
            item_icon(
                ui,
                item.kind,
                item.state,
                start + vec2(8., 10.),
                color(t, item.state),
            );
            let below = start + vec2(0., title.size().y + 5.);
            ui.painter().galley(start + vec2(25., 0.), title, t.text);
            if let Some(brief) = teaser {
                draw_line(ui, brief, below, width - 2. * pad.x, 13., t.muted);
            }
            let row = r.left_bottom() + vec2(pad.x, -pad.y - 21.);
            draw_tags(ui, item, row, r.right() - 71., t);
            comment_count(ui, item, r.right_bottom() - vec2(pad.x, pad.y + 10.), t);
        }
        if res
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
        {
            target.open(ui.ctx());
        }
    }
}

fn draw_item(ui: &mut Ui, item: &Item, t: Palette, last: bool) -> bool {
    let width = ui.ctx().content_rect().width();
    let mut pad = if width <= 1240. {
        vec2(7., 14.)
    } else if width >= 1500. {
        vec2(12., 18.)
    } else {
        vec2(12., 16.)
    };
    if ui.ctx().content_rect().height() <= 700. {
        pad.y = 12.;
    }
    let w = ui.available_width();
    let body = (w - 18. - 2. * pad.x - 27.).max(25.);
    let title = ui.painter().layout(
        item.title.clone(),
        strong_font(ui, 14.),
        Color32::PLACEHOLDER,
        body,
    );
    let h = 2. * pad.y + title.size().y.max(22.) + 54.;
    let (r, res) = ui.allocate_exact_size(vec2(w, h), Sense::click());
    if ui.is_rect_visible(r) {
        let p = ui.painter();
        let r = r.shrink2(vec2(9., 0.));
        let hover = res.hovered() || res.has_focus();
        if hover {
            p.rect_filled(r, 9, t.solid.gamma_multiply(0.08));
        }
        if !last {
            p.hline(r.x_range().shrink(13.), r.bottom(), (1., t.border));
        }
        let pos = r.min + pad;
        let origin = pos + vec2(27., 0.);
        item_icon(
            ui,
            item.kind,
            item.state,
            pos + vec2(8., 11.),
            color(t, item.state),
        );
        let meta = origin + vec2(0., title.size().y.max(22.) + 6.);
        p.galley(origin, title, if hover { t.accent } else { t.text });
        let text = format!(
            "#{}  ·  {}  ·  {}",
            item.number,
            item.author,
            timestamp(&item.updated_at)
        );
        draw_line(ui, &text, meta, body, 12., t.faint);
        comment_count(ui, item, r.right_bottom() - vec2(pad.x, pad.y + 10.), t);
        draw_tags(ui, item, meta + vec2(0., 27.), r.right() - pad.x - 52., t);
    }
    let hint = format!("{} · {}", status(item.state), item.title);
    res.on_hover_text(hint)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}

pub(super) fn shield(ui: &Ui, c: Pos2, ink: Color32) {
    let p = ui.painter();
    let pen = Stroke::new(1.4, ink);
    let pt = |x, y| c + vec2(x, y);
    p.add(egui::Shape::closed_line(
        vec![
            pt(0., -7.),
            pt(6., -4.5),
            pt(6., 0.),
            pt(4.5, 4.),
            pt(0., 7.),
            pt(-4.5, 4.),
            pt(-6., 0.),
            pt(-6., -4.5),
        ],
        pen,
    ));
    p.add(egui::Shape::line(
        vec![pt(-2.5, 0.), pt(-0.5, 2.), pt(3., -2.)],
        pen,
    ));
}

fn refresh_icon(ui: &Ui, c: Pos2, ink: Color32) {
    let mut points = Vec::new();
    for i in 0..=18 {
        let a = std::f32::consts::PI * (0.1 + 1.66 * i as f32 / 18.);
        points.push(c + vec2(a.cos(), a.sin()) * 6.);
    }
    let pen = Stroke::new(1.4, ink);
    ui.painter().add(egui::Shape::line(points, pen));
    ui.painter().add(egui::Shape::line(
        vec![c + vec2(5., -8.), c + vec2(5., -4.), c + vec2(1., -4.)],
        pen,
    ));
}

fn comment_count(ui: &Ui, item: &Item, pos: egui::Pos2, t: Palette) {
    let p = ui.painter();
    let count = p.text(
        pos,
        Align2::RIGHT_CENTER,
        item.comments.to_string(),
        FontId::proportional(11.5),
        t.muted,
    );
    theme::paint_icon(p, Icon::Chat, count.left_center() - vec2(13., 0.), t.faint);
}

fn tag_color(t: Palette, name: &str) -> Color32 {
    match name.to_lowercase().as_str() {
        "bug" | "缺陷" => t.danger,
        "documentation" | "文档" => t.busy,
        "enhancement" | "增强" | "插件" => color(t, State::Merged),
        "消息同步" | "体验优化" => t.ok,
        "桌面端" | "ui" | "core" | "客户端" => t.blue,
        _ => t.accent,
    }
}

fn draw_tags(ui: &Ui, item: &Item, origin: egui::Pos2, right: f32, t: Palette) {
    let p = ui.painter();
    let mut x = origin.x;
    for text in &item.labels {
        let ink = tag_color(t, text);
        let galaxy = p.layout_no_wrap(text.clone(), FontId::proportional(11.5), ink);
        let width = galaxy.size().x + 13.;
        if x + width > right {
            continue;
        }
        let tag = Rect::from_min_size(egui::pos2(x, origin.y), vec2(width, 21.));
        p.rect_filled(tag, 5, ink.gamma_multiply(0.11));
        p.galley(tag.center() - galaxy.size() * 0.5, galaxy, ink);
        x += width + 5.;
    }
}

fn render_detail(ui: &mut Ui, detail: &Detail, repo: &str, t: Palette, repository: &Repository) {
    let item = &detail.item;
    let compact = ui.ctx().content_rect().height() < 680.;
    ui.horizontal(|ui| {
        pill(ui, status(item.state), color(t, item.state));
        let kind = if item.kind == Kind::Pull {
            "Pull request"
        } else {
            "Issue"
        };
        ui.label(
            RichText::new(format!("{kind} #{}", item.number))
                .color(t.faint)
                .size(13.),
        );
    });
    if !compact {
        ui.add_space(4.);
    }
    ui.add(
        egui::Label::new(
            RichText::new(&item.title)
                .font(strong_font(ui, 20.))
                .color(t.text),
        )
        .wrap(),
    );
    if !compact {
        ui.add_space(4.);
    }
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(23., 23.), Sense::hover());
        paint_avatar(ui.painter(), rect, &item.author, &item.author);
        author(ui, &item.author, &item.updated_at, t);
    });
    if let Some(pull) = &detail.pull {
        if !compact {
            ui.add_space(9.);
        }
        ui.horizontal_wrapped(|ui| {
            let branch = |ui: &mut Ui, name: &str| {
                ui.add(
                    egui::Label::new(
                        RichText::new(name)
                            .monospace()
                            .size(12.)
                            .color(t.accent)
                            .background_color(t.accent_soft),
                    )
                    .wrap(),
                );
            };
            branch(ui, &pull.base);
            ui.weak("←");
            branch(ui, &pull.head);
        });
        if !compact {
            ui.add_space(4.);
        }
        ui.horizontal_wrapped(|ui| {
            ui.weak(format!("{} 个文件变更", pull.changed_files));
            ui.colored_label(t.ok, format!("+{}", pull.additions));
            ui.colored_label(t.danger, format!("−{}", pull.deletions));
        });
    }
    if !compact {
        ui.add_space(12.);
    }
    if item.body.trim().is_empty() {
        ui.weak("暂无描述");
    } else {
        markdown::show_in_room(ui, &item.body, Some(repo));
    }
    if !repository.related.is_empty() {
        ui.add_space(6.);
        for target in &repository.related {
            let cached = repository.cached_item(target);
            let reference = if target.repo.eq_ignore_ascii_case(repo) {
                format!("#{}", target.number)
            } else {
                format!("{}#{}", target.repo, target.number)
            };
            ui.horizontal(|ui| {
                ui.weak("文中引用");
                if let Some(item) = cached {
                    let (r, _) = ui.allocate_exact_size(vec2(16., 18.), Sense::hover());
                    item_icon(ui, item.kind, item.state, r.center(), color(t, item.state));
                }
                let link = cached.map_or_else(
                    || reference.clone(),
                    |it| format!("{reference}  {}", it.title),
                );
                if ui
                    .add(
                        egui::Label::new(RichText::new(link).size(13.).color(t.accent))
                            .truncate()
                            .sense(Sense::click()),
                    )
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text(format!("{}#{}", target.repo, target.number))
                    .clicked()
                {
                    target.open(ui.ctx());
                }
            });
        }
    }
    if !item.labels.is_empty() {
        if !compact {
            ui.add_space(10.);
        }
        ui.horizontal_wrapped(|ui| {
            for label in &item.labels {
                pill(ui, label, tag_color(t, label));
            }
        });
    }
    if !compact {
        ui.add_space(14.);
    }
    ui.separator();
    if !compact {
        ui.add_space(10.);
    }
    ui.horizontal(|ui| {
        ui.label(
            RichText::new("评论")
                .font(strong_font(ui, 15.))
                .color(t.text),
        );
        pill(ui, &item.comments.to_string(), t.muted);
    });
    if detail.comments.is_empty() {
        ui.weak("还没有评论");
    }
    for comment in &detail.comments {
        if !compact {
            ui.add_space(10.);
        }
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 10.;
            let (rect, _) = ui.allocate_exact_size(vec2(28., 28.), Sense::hover());
            paint_avatar(ui.painter(), rect, &comment.author, &comment.author);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing = vec2(7., 4.);
                ui.horizontal(|ui| author(ui, &comment.author, &comment.created_at, t));
                markdown::show_in_room(ui, &comment.body, Some(repo));
            });
        });
    }
}

fn author(ui: &mut Ui, name: &str, date: &str, t: Palette) {
    ui.allocate_ui(vec2((ui.available_width() - 88.).max(30.), 18.), |ui| {
        ui.add(
            egui::Label::new(
                RichText::new(name)
                    .font(strong_font(ui, 12.5))
                    .color(t.text),
            )
            .truncate(),
        );
    });
    ui.label(RichText::new(timestamp(date)).size(12.5).color(t.faint));
}
