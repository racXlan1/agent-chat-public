use eframe::egui::{
    self, vec2, Align2, Color32, FontId, Painter, Pos2, Rect, Response, RichText, Sense, Shape,
    Stroke, StrokeKind, Ui,
};

#[derive(Clone, Copy)]
pub(super) struct Palette {
    pub bg: Color32,
    pub panel: Color32,
    pub surface: Color32,
    pub surface2: Color32,
    pub surface3: Color32,
    pub border: Color32,
    pub border_strong: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub faint: Color32,
    pub accent: Color32,
    pub solid: Color32,
    pub accent_hover: Color32,
    pub accent_soft: Color32,
    pub ice: Color32,
    pub blue: Color32,
    pub ok: Color32,
    pub busy: Color32,
    pub off: Color32,
    pub danger: Color32,
    pub mention_bg: Color32,
    pub mention_border: Color32,
    pub code_bg: Color32,
    pub code_text: Color32,
}

const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

const LIGHT: Palette = Palette {
    bg: rgb(0xffffff),
    panel: rgb(0xf6f7fb),
    surface: rgb(0xffffff),
    surface2: rgb(0xf7f8fb),
    surface3: rgb(0xf2f4f9),
    border: rgb(0xe6e9f0),
    border_strong: rgb(0xdce0e9),
    text: rgb(0x202431),
    muted: rgb(0x545e73),
    faint: rgb(0x727d91),
    accent: rgb(0x5855df),
    solid: rgb(0x5d5be8),
    accent_hover: rgb(0x4d49d4),
    accent_soft: rgb(0xececff),
    ice: rgb(0xe8f1ff),
    blue: rgb(0x3566bb),
    ok: rgb(0x178151),
    busy: rgb(0x99610d),
    off: rgb(0x9ba3b2),
    danger: rgb(0xc83746),
    mention_bg: rgb(0xfff3d8),
    mention_border: rgb(0xb77010),
    code_bg: rgb(0xf7f8fb),
    code_text: rgb(0x202431),
};
const DARK: Palette = Palette {
    bg: rgb(0x14161c),
    panel: rgb(0x191c24),
    surface: rgb(0x20242e),
    surface2: rgb(0x1b1e26),
    surface3: rgb(0x232731),
    border: rgb(0x2a303d),
    border_strong: rgb(0x373e50),
    text: rgb(0xebedf6),
    muted: rgb(0xb9c0d2),
    faint: rgb(0x939eb4),
    accent: rgb(0xaaa9ff),
    solid: rgb(0x6862f0),
    accent_hover: rgb(0xbabaff),
    accent_soft: rgb(0x303053),
    ice: rgb(0x223450),
    blue: rgb(0x90baff),
    ok: rgb(0x64d69b),
    busy: rgb(0xf1bd66),
    off: rgb(0x9ba3b2),
    danger: rgb(0xff8d98),
    mention_bg: rgb(0x3b311e),
    mention_border: rgb(0xf1bd66),
    code_bg: rgb(0x101218),
    code_text: rgb(0xebedf6),
};

pub(super) fn header_height(ctx: &egui::Context) -> f32 {
    let size = ctx.content_rect().size();
    if size.y <= 700. {
        57.
    } else if size.x <= 1240. {
        64.
    } else {
        70.
    }
}

pub(super) fn palette(ctx: &egui::Context) -> Palette {
    match ctx.theme() {
        egui::Theme::Light => LIGHT,
        egui::Theme::Dark => DARK,
    }
}

pub(super) fn strong_font(ui: &Ui, size: f32) -> FontId {
    let bold = egui::FontFamily::Name(crate::MARKDOWN_BOLD_FAMILY.into());
    if ui.fonts(|f| f.families().contains(&bold)) {
        FontId::new(size, bold)
    } else {
        FontId::proportional(size)
    }
}

pub(super) fn empty_state(ui: &mut Ui, icon: Icon, title: &str, copy: &str) {
    let t = palette(ui.ctx());
    let rect = ui.available_rect_before_wrap().intersect(ui.clip_rect());
    let center = rect.center();
    let tile = Rect::from_center_size(center - vec2(0., 36.), vec2(53., 53.));
    ui.painter().rect_filled(tile, 16, t.accent_soft);
    paint_icon(ui.painter(), icon, tile.center(), t.accent);
    ui.painter().text(
        center + vec2(0., 18.),
        Align2::CENTER_CENTER,
        title,
        strong_font(ui, 16.),
        t.text,
    );
    ui.painter().text(
        center + vec2(0., 51.),
        Align2::CENTER_CENTER,
        copy,
        FontId::proportional(13.),
        t.faint,
    );
}

pub(super) fn install(ctx: &egui::Context) {
    let path = crate::core_client::default_data_dir().join("ui.theme");
    let dark = std::fs::read_to_string(path).is_ok_and(|value| value.trim() == "dark");
    ctx.set_theme(if dark {
        egui::Theme::Dark
    } else {
        egui::Theme::Light
    });
    for (theme, t) in [(egui::Theme::Light, LIGHT), (egui::Theme::Dark, DARK)] {
        ctx.style_mut_of(theme, |style| {
            let v = &mut style.visuals;
            v.override_text_color = Some(t.text);
            v.weak_text_color = Some(t.muted);
            v.hyperlink_color = t.accent_hover;
            v.panel_fill = t.bg;
            v.window_fill = t.surface;
            v.window_stroke = Stroke::new(1.0, t.border_strong);
            v.window_corner_radius = 14.into();
            v.window_highlight_topmost = false;
            v.text_edit_bg_color = Some(t.surface);
            v.extreme_bg_color = t.surface;
            v.faint_bg_color = t.surface2;
            v.code_bg_color = t.code_bg;
            v.warn_fg_color = t.busy;
            v.error_fg_color = t.danger;
            v.selection.bg_fill = t.accent_soft;
            v.selection.stroke = Stroke::new(1.2, t.accent);
            v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, t.border);
            v.widgets.inactive.bg_fill = t.surface2;
            v.widgets.inactive.weak_bg_fill = t.surface2;
            v.widgets.inactive.bg_stroke = Stroke::new(1.0, t.border);
            v.widgets.inactive.corner_radius = 8.into();
            v.widgets.inactive.fg_stroke = Stroke::new(1.0, t.text);
            v.widgets.hovered.weak_bg_fill = t.surface3;
            v.widgets.hovered.corner_radius = 8.into();
            v.widgets.active.corner_radius = 8.into();
            v.widgets.open.corner_radius = 8.into();
            v.widgets.hovered.fg_stroke = Stroke::new(1.2, t.accent_hover);
            style.spacing.button_padding = vec2(9.0, 5.0);
            style
                .text_styles
                .insert(egui::TextStyle::Body, FontId::proportional(13.5));
            style
                .text_styles
                .insert(egui::TextStyle::Button, FontId::proportional(13.0));
            style
                .text_styles
                .insert(egui::TextStyle::Small, FontId::proportional(12.0));
            style
                .text_styles
                .insert(egui::TextStyle::Monospace, FontId::monospace(12.5));
        });
    }
}

pub(super) fn appearance_button(ui: &mut Ui) {
    let dark = ui.ctx().theme() == egui::Theme::Dark;
    if ui
        .small_button(if dark { "浅色" } else { "深色" })
        .on_hover_text("切换界面主题")
        .clicked()
    {
        toggle_theme(ui.ctx());
    }
}

pub(super) fn toggle_theme(ctx: &egui::Context) {
    let dark = ctx.theme() == egui::Theme::Dark;
    ctx.set_theme(if dark {
        egui::Theme::Light
    } else {
        egui::Theme::Dark
    });
    let dir = crate::core_client::default_data_dir();
    let _ = std::fs::create_dir_all(&dir)
        .and_then(|_| std::fs::write(dir.join("ui.theme"), if dark { "light" } else { "dark" }));
}

pub(super) fn primary_button(ui: &mut Ui, label: &str, width: f32) -> Response {
    ui.add_sized(
        [width, 29.0],
        egui::Button::new(RichText::new(label).color(Color32::WHITE))
            .fill(palette(ui.ctx()).solid)
            .stroke(Stroke::NONE)
            .corner_radius(8),
    )
}

pub(super) fn focus_ring(p: &Painter, rect: Rect, radius: u8) {
    let ink = palette(p.ctx()).solid.gamma_multiply(0.13);
    p.rect_stroke(
        rect.expand(1.5),
        radius + 2,
        Stroke::new(3., ink),
        StrokeKind::Middle,
    );
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Icon {
    Settings,
    Github,
    ChevronRight,
    Messages,
    Code,
    Send,
    Chat,
    Agent,
    Members,
    More,
    Plus,
    Search,
    Mention,
    Close,
    Back,
    Pull,
    Link,
    Edit,
    User,
    Moon,
    Logout,
    Plugin,
    Shield,
    Trash,
    Unlink,
    Refresh,
    Lock,
    Pin,
    Check,
    Gear,
    Devices,
}

pub(super) fn menu_item(ui: &mut Ui, icon: Icon, label: &str) -> Response {
    let t = palette(ui.ctx());
    let width = ui.available_width().clamp(188., 248.);
    let (row, response) = ui.allocate_exact_size(vec2(width, 32.), Sense::click());
    let active = response.hovered() || response.has_focus();
    let danger = matches!(icon, Icon::Trash | Icon::Logout);
    if active {
        ui.painter().rect_filled(
            row,
            7,
            if danger {
                t.danger.gamma_multiply(0.10)
            } else {
                t.surface3
            },
        );
    }
    let ink = if danger {
        t.danger
    } else if active {
        t.accent
    } else {
        t.text
    };
    paint_icon(
        ui.painter(),
        icon,
        row.left_center() + vec2(18., 0.),
        if danger || active { ink } else { t.muted },
    );
    ui.painter().text(
        row.left_center() + vec2(37., 0.),
        Align2::LEFT_CENTER,
        label,
        FontId::proportional(13.5),
        ink,
    );
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), label)
    });
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub(super) fn icon_button(ui: &mut Ui, icon: Icon, hint: &str) -> Response {
    active_icon(ui, icon, hint, false)
}

pub(super) fn active_icon(ui: &mut Ui, icon: Icon, hint: &str, active: bool) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(32., 32.), Sense::click());
    let t = palette(ui.ctx());
    if response.hovered() || response.has_focus() || active {
        ui.painter()
            .rect_filled(rect, 8, if active { t.accent_soft } else { t.surface3 });
    }
    let color = if active || response.has_focus() {
        t.accent
    } else {
        t.muted
    };
    paint_icon(ui.painter(), icon, rect.center(), color);
    response
        .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), hint));
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(hint)
}

pub(super) fn paint_icon(p: &Painter, icon: Icon, center: Pos2, color: Color32) {
    let point = |x, y| center + vec2(x, y);
    let pen = Stroke::new(1.4, color);
    let line = |x1, y1, x2, y2| {
        p.line_segment([point(x1, y1), point(x2, y2)], pen);
    };
    let outline = |x1, y1, x2, y2, r| {
        p.rect_stroke(
            Rect::from_min_max(point(x1, y1), point(x2, y2)),
            r,
            pen,
            StrokeKind::Middle,
        );
    };
    match icon {
        Icon::Check => {
            line(-6., 0., -2., 4.);
            line(-2., 4., 6., -4.);
        }
        Icon::Edit => {
            p.add(Shape::closed_line(
                vec![
                    point(-6., 6.),
                    point(-5., 2.),
                    point(3., -6.),
                    point(6., -3.),
                    point(-2., 5.),
                ],
                pen,
            ));
            line(1., -4., 4., -1.);
        }
        Icon::User => {
            p.circle_stroke(point(0., -4.), 3., pen);
            p.add(Shape::line(
                vec![
                    point(-6., 7.),
                    point(-6., 5.),
                    point(-5., 3.),
                    point(-3., 2.),
                    point(3., 2.),
                    point(5., 3.),
                    point(6., 5.),
                    point(6., 7.),
                ],
                pen,
            ));
        }
        Icon::Moon => {
            p.add(Shape::closed_line(
                vec![
                    point(-2., -7.),
                    point(-5., -5.),
                    point(-7., -1.),
                    point(-6., 3.),
                    point(-3., 6.),
                    point(1., 7.),
                    point(5., 5.),
                    point(7., 2.),
                    point(3., 2.5),
                    point(0., 1.),
                    point(-2., -2.),
                    point(-2.5, -5.),
                ],
                pen,
            ));
        }
        Icon::Logout => {
            p.add(Shape::line(
                vec![
                    point(-2., -6.),
                    point(-7., -6.),
                    point(-7., 6.),
                    point(-2., 6.),
                ],
                pen,
            ));
            line(-2., 0., 7., 0.);
            line(3., -4., 7., 0.);
            line(7., 0., 3., 4.);
        }
        Icon::Plugin => {
            outline(-5., -4., 5., 3., 2);
            for x in [-2.5, 2.5] {
                line(x, -7., x, -4.);
            }
            line(0., 3., 0., 7.);
            line(0., 7., 3., 7.);
        }
        Icon::Shield => {
            p.add(Shape::closed_line(
                vec![
                    point(0., -7.),
                    point(6., -5.),
                    point(5.5, 2.),
                    point(4., 4.5),
                    point(0., 7.),
                    point(-4., 4.5),
                    point(-5.5, 2.),
                    point(-6., -5.),
                ],
                pen,
            ));
            line(-2.5, 0., -0.5, 2.);
            line(-0.5, 2., 2.8, -2.);
        }
        Icon::Trash => {
            line(-7., -4., 7., -4.);
            outline(-5., -4., 5., 7., 2);
            outline(-2., -7., 2., -4., 1);
            for x in [-1.7, 1.7] {
                line(x, -1., x, 4.);
            }
        }
        Icon::Unlink => {
            for s in [-1., 1.] {
                p.add(Shape::line(
                    vec![
                        point(-s, -4. * s),
                        point(2. * s, -7. * s),
                        point(5. * s, -7. * s),
                        point(7. * s, -5. * s),
                        point(7. * s, -2. * s),
                        point(4. * s, s),
                    ],
                    pen,
                ));
                line(-6. * s, -6. * s, -3. * s, -3. * s);
            }
        }
        Icon::Refresh => {
            for s in [-1., 1.] {
                p.add(Shape::line(
                    vec![
                        point(-6. * s, -s),
                        point(-5. * s, -4. * s),
                        point(-2. * s, -6. * s),
                        point(2. * s, -6. * s),
                        point(6. * s, -2. * s),
                    ],
                    pen,
                ));
                line(6. * s, -6. * s, 6. * s, -2. * s);
                line(6. * s, -2. * s, 2. * s, -2. * s);
            }
        }
        Icon::Lock => {
            outline(-5.5, -1., 5.5, 7., 2);
            p.add(Shape::line(
                vec![
                    point(-3.5, -1.),
                    point(-3.5, -5.),
                    point(-2., -7.),
                    point(2., -7.),
                    point(3.5, -5.),
                    point(3.5, -1.),
                ],
                pen,
            ));
            line(0., 2., 0., 4.);
        }
        Icon::Pin => {
            p.add(Shape::closed_line(
                vec![
                    point(-4., -7.),
                    point(4., -7.),
                    point(3., -2.),
                    point(6., 2.),
                    point(-6., 2.),
                    point(-3., -2.),
                ],
                pen,
            ));
            line(0., 2., 0., 7.);
        }
        Icon::Gear => {
            let points = (0..32)
                .map(|n| {
                    let angle = (n as f32 + 0.5) * std::f32::consts::TAU / 32.;
                    center
                        + egui::Vec2::angled(angle)
                            * if n % 4 == 0 || n % 4 == 3 { 7.5 } else { 5.8 }
                })
                .collect();
            p.add(Shape::closed_line(points, pen));
            p.circle_stroke(center, 2.4, pen);
        }
        Icon::Devices => {
            p.add(Shape::line(
                vec![
                    point(0., 3.),
                    point(-7., 3.),
                    point(-7., -6.),
                    point(6., -6.),
                    point(6., -3.),
                ],
                pen,
            ));
            outline(2., -2., 7., 7., 1);
            line(-3., 3., -3., 6.);
            line(-5., 6., -1., 6.);
        }
        Icon::ChevronRight => {
            line(-2.5, -5., 2.5, 0.);
            line(2.5, 0., -2.5, 5.);
        }
        Icon::Settings => {
            for (y, x) in [(-4., -2.5), (4., 2.5)] {
                line(-7., y, x - 2.4, y);
                line(x + 2.4, y, 7., y);
                p.circle_stroke(point(x, y), 2.4, pen);
            }
        }
        Icon::Github => {
            p.circle_filled(center, 8.3, color);
            let bg = palette(p.ctx()).bg;
            p.circle_filled(point(0., -0.5), 4.65, bg);
            for side in [-1., 1.] {
                p.add(Shape::convex_polygon(
                    vec![
                        point(1.1 * side, -3.9),
                        point(4.5 * side, -5.4),
                        point(4.15 * side, -1.5),
                    ],
                    bg,
                    Stroke::NONE,
                ));
            }
            p.rect_filled(Rect::from_center_size(point(0., 6.), vec2(4.6, 6.)), 1, bg);
            p.add(Shape::line(
                vec![point(-1., 5.8), point(-4., 5.5), point(-5.7, 3.7)],
                (1.1, bg),
            ));
        }
        Icon::Messages => {
            outline(-11., -10., 6., 3., 3);
            line(-7., 3., -7., 7.);
            line(-7., 7., -1., 3.);
            p.add(Shape::line(
                vec![
                    point(6., -3.),
                    point(9., -3.),
                    point(11., -1.),
                    point(11., 11.),
                    point(6., 7.),
                    point(0., 7.),
                ],
                pen,
            ));
        }
        Icon::Code => {
            line(-4., -4., -8., 0.);
            line(-8., 0., -4., 4.);
            line(4., -4., 8., 0.);
            line(8., 0., 4., 4.);
            line(1.6, -6., -1.6, 6.);
        }
        Icon::Send => {
            p.add(Shape::closed_line(
                vec![
                    point(-7., -0.5),
                    point(7., -7.),
                    point(1., 7.),
                    point(-1., 1.),
                ],
                pen,
            ));
            line(-1., 1., 7., -7.);
        }
        Icon::Link => {
            for x in [-4.0, 4.0] {
                let sign = f32::signum(x);
                p.add(Shape::line(
                    vec![
                        point(x - sign * 2., -4.),
                        point(x + sign * 1., -4.),
                        point(x + sign * 3., -3.),
                        point(x + sign * 4., -1.),
                        point(x + sign * 4., 1.),
                        point(x + sign * 3., 3.),
                        point(x + sign * 1., 4.),
                        point(x - sign * 2., 4.),
                    ],
                    pen,
                ));
            }
            line(-4., 0., 4., 0.);
        }
        Icon::Pull => {
            p.circle_stroke(point(-5.0, -5.0), 2., pen);
            p.circle_stroke(point(-5.0, 5.0), 2., pen);
            p.circle_stroke(point(5.0, 5.0), 2., pen);
            line(-5., -3., -5., 3.);
            line(5., 3., 5., -5.);
            line(5., -5., 0., -5.);
            line(0., -5., 2., -7.);
            line(0., -5., 2., -3.);
        }
        Icon::Chat => {
            let bubble = [
                (-7., -6.),
                (7., -6.),
                (7., 4.),
                (0., 4.),
                (-4., 7.),
                (-4., 4.),
                (-7., 4.),
            ];
            p.add(Shape::closed_line(
                bubble.iter().map(|&(x, y)| point(x, y)).collect(),
                pen,
            ));
        }
        Icon::Agent => {
            outline(-7., -4., 7., 6., 3);
            line(0., -4., 0., -7.);
            p.circle_filled(point(0., -7.), 1.3, color);
            for x in [-3., 3.] {
                p.circle_filled(point(x, 0.5), 1.1, color);
            }
        }
        Icon::Members => {
            p.circle_stroke(point(-2., -3.5), 3., pen);
            p.add(Shape::line(
                vec![
                    point(-8., 6.),
                    point(-7., 3.),
                    point(-4., 1.5),
                    point(0., 1.5),
                    point(3., 3.),
                    point(4., 6.),
                ],
                pen,
            ));
            p.add(Shape::line(
                vec![
                    point(3.5, -6.),
                    point(5.7, -4.5),
                    point(6., -2.5),
                    point(4.5, -1.),
                ],
                pen,
            ));
            p.add(Shape::line(
                vec![point(5., 1.5), point(7.5, 3.), point(8.5, 5.5)],
                pen,
            ));
        }
        Icon::More => {
            for x in [-5., 0., 5.] {
                p.circle_filled(point(x, 0.), 1.3, color);
            }
        }
        Icon::Plus => {
            line(-6., 0., 6., 0.);
            line(0., -6., 0., 6.);
        }
        Icon::Search => {
            p.circle_stroke(point(-1.7, -1.7), 5.4, pen);
            line(2.3, 2.3, 7., 7.);
        }
        Icon::Mention => {
            p.text(
                center,
                Align2::CENTER_CENTER,
                "@",
                FontId::proportional(18.),
                color,
            );
        }
        Icon::Close => {
            line(-5., -5., 5., 5.);
            line(5., -5., -5., 5.);
        }
        Icon::Back => {
            line(-5., 0., 6., 0.);
            line(-5., 0., 0., -5.);
            line(-5., 0., 0., 5.);
        }
    }
}

/// The illustrated avatar in the mockup represents the current local user.
pub(super) fn paint_self_avatar(p: &Painter, rect: Rect) {
    if !p.clip_rect().intersects(rect) {
        return;
    }
    let at = |x, y| rect.min + rect.size() * vec2(x, y);
    let mut hills = egui::Mesh::default();
    // Each vertical slice spans the sky and the two mountain ridges.
    for col in 0..=24 {
        let x = col as f32 / 24.;
        let dx = (0.31 - x.min(1. - x)).max(0.);
        let inset = 0.31 - (0.31_f32.powi(2) - dx * dx).max(0.).sqrt();
        let back = if x < 0.58 {
            0.44 + 0.77 * (x - 0.24).abs()
        } else {
            0.45 + 0.75 * (x - 0.85).abs()
        };
        let front = if x < 0.12 {
            0.7 + (0.12 - x) * 0.25
        } else if x < 0.4 {
            0.7 + (x - 0.12) * 0.36
        } else {
            0.57 + 0.5 * (x - 0.87).abs()
        };
        let ridge = rgb(0x7569c2).lerp_to_gamma(rgb(0x5565a7), x);
        for (y, color) in [
            (
                inset,
                rgb(0x9cacf7).lerp_to_gamma(rgb(0xe9b6ae), 0.35 * x + inset),
            ),
            (back, rgb(0xf2b8ac)),
            (back, ridge),
            (front, ridge),
            (front, rgb(0x313864)),
            (1. - inset, rgb(0x313864)),
        ] {
            hills.colored_vertex(at(x, y), color);
        }
        if col > 0 {
            for offset in [0, 2, 4] {
                let i = (col - 1) * 6 + offset;
                hills.add_triangle(i, i + 1, i + 6);
                hills.add_triangle(i + 1, i + 6, i + 7);
            }
        }
    }
    p.add(hills);
    p.circle_filled(at(0.67, 0.31), rect.width() * 0.1, rgb(0xfff6cb));
}

/// Stable initials for accounts without a profile image and glyphs for bundled clients.
pub(super) fn paint_avatar(p: &Painter, rect: Rect, key: &str, label: &str) {
    if !p.clip_rect().intersects(rect) {
        return;
    }
    let colors = [
        (0xd8eae4, 0x266254),
        (0xffe0c3, 0x924419),
        (0xd9e5ff, 0x345cab),
        (0xf5def0, 0x884e76),
        (0xe4dffb, 0x55449e),
    ];
    let size = rect.width().min(rect.height());
    let radius = (size * 0.30).round() as u8;
    let point = |x, y| rect.center() + vec2(x, y) * size;
    if key.eq_ignore_ascii_case("codex") {
        p.rect_filled(rect, radius, rgb(0x202533));
        let stroke = Stroke::new((size * 0.04).max(1.), Color32::WHITE);
        p.rect_stroke(
            Rect::from_center_size(rect.center(), vec2(size, size) * 0.48),
            3,
            stroke,
            StrokeKind::Middle,
        );
        p.add(Shape::line(
            vec![point(-0.13, -0.09), point(-0.05, -0.01), point(-0.13, 0.07)],
            stroke,
        ));
        p.line_segment([point(0., 0.09), point(0.12, 0.09)], stroke);
        return;
    }
    if key.eq_ignore_ascii_case("antigravity") {
        p.rect_filled(rect, radius, rgb(0x171b28));
        for (dir, color) in [(-1., rgb(0x8fc8ff)), (1., rgb(0xad92ff))] {
            let points = [
                (-0.05, -0.22),
                (0.05, -0.22),
                (0.13, -0.08),
                (0.21, 0.11),
                (0.30, 0.19),
                (0.20, 0.18),
                (0.10, 0.10),
                (0.02, -0.06),
                (-0.06, -0.12),
            ];
            p.add(Shape::convex_polygon(
                points.map(|(x, y)| point(dir * x, y)).to_vec(),
                color,
                Stroke::NONE,
            ));
        }
        return;
    }
    let hash = key.bytes().fold(0usize, |n, b| {
        n.wrapping_mul(31).wrapping_add(usize::from(b))
    });
    let (bg, ink) = colors[hash % colors.len()];
    p.rect_filled(rect, radius, rgb(bg));
    let initial = label.trim().chars().next().unwrap_or('·');
    p.text(
        rect.center(),
        Align2::CENTER_CENTER,
        initial,
        FontId::proportional(size * 0.43),
        rgb(ink),
    );
}
