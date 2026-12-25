use super::*;
use crate::core_client::CoreBridge;
use egui::{Event, FullOutput, Modifiers, MouseWheelUnit, OutputCommand, PointerButton};

const ROWS: usize = 96;

fn message_text(index: usize) -> String {
    format!("row {index:03} 选择并复制这一条消息")
}

struct Timeline {
    app: ChatDesktopApp,
    ctx: egui::Context,
    me: AccountPublic,
    state: LocalStateResponse,
    snap: SharedUiData,
    frame_number: usize,
}

impl Timeline {
    fn new() -> Self {
        let (me, state, mut snap) = super::tests::fixture();
        let template = snap.room_messages[&42][0].clone();
        snap.first_unread.clear();
        let messages = (0..ROWS)
            .map(|index| ChatMessage {
                id: index as i64 + 1,
                content: message_text(index),
                mentions: vec![],
                ..template.clone()
            })
            .collect();
        snap.room_messages.insert(42, messages);
        let ctx = egui::Context::default();
        theme::install(&ctx);
        Self {
            app: ChatDesktopApp::with_bridge(CoreBridge::disconnected()),
            ctx,
            me,
            state,
            snap,
            frame_number: 0,
        }
    }

    fn frame(&mut self, events: Vec<Event>) -> FullOutput {
        self.frame_number += 1;
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1024., 570.))),
            time: Some(self.frame_number as f64 / 60.0),
            events,
            ..Default::default()
        };
        self.ctx.run_ui(input, |ui| {
            self.app
                .render_workspace(ui, &self.ctx, &self.snap, &self.state, &self.me)
        })
    }

    fn idle(&mut self, count: usize) -> FullOutput {
        for _ in 1..count {
            self.frame(vec![]);
        }
        self.frame(vec![])
    }

    fn wheel(&mut self, lines: f32, ticks: usize) -> FullOutput {
        for _ in 0..ticks {
            self.frame(vec![Event::MouseWheel {
                unit: MouseWheelUnit::Line,
                delta: vec2(0., lines),
                phase: egui::TouchPhase::Move,
                modifiers: Modifiers::NONE,
            }]);
        }
        self.idle(25)
    }
}

struct Row {
    index: usize,
    rect: Rect,
    viewport: Rect,
    background: Option<Color32>,
    background_bounds: Rect,
}

fn row_index(text: &str) -> Option<usize> {
    text.strip_prefix("row ")?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

fn visible_rows(output: &FullOutput) -> Vec<Row> {
    let mut rows = Vec::new();
    for shape in &output.shapes {
        let egui::Shape::Text(text) = &shape.shape else {
            continue;
        };
        for (line, row) in text.galley.text().lines().zip(&text.galley.rows) {
            let Some(index) = row_index(line) else {
                continue;
            };
            let rect = row.rect().translate(text.pos.to_vec2());
            if shape.clip_rect.contains_rect(rect) {
                rows.push(Row {
                    index,
                    rect,
                    viewport: shape.clip_rect,
                    background_bounds: row
                        .visuals
                        .mesh
                        .vertices
                        .iter()
                        .filter(|v| v.uv == egui::epaint::WHITE_UV)
                        .fold(Rect::NOTHING, |rect, v| rect.union(Rect::from_pos(v.pos)))
                        .translate(rect.min.to_vec2()),
                    background: row
                        .visuals
                        .mesh
                        .vertices
                        .iter()
                        .rev()
                        .find(|v| v.uv == egui::epaint::WHITE_UV)
                        .map(|v| v.color),
                });
            }
        }
    }
    rows
}

fn middle_row(output: &FullOutput) -> Row {
    let mut rows = visible_rows(output);
    assert!(rows.len() > 3);
    rows.remove(rows.len() / 2)
}

fn button(pos: egui::Pos2, pressed: bool) -> Event {
    Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    }
}

fn start_selection(timeline: &mut Timeline, pos: egui::Pos2) {
    timeline.frame(vec![Event::PointerMoved(pos)]);
    timeline.frame(vec![button(pos, true)]);
    timeline.frame(vec![Event::PointerMoved(pos - vec2(15., 0.))]);
}

fn clipboard_text(output: &FullOutput) -> &str {
    output
        .platform_output
        .commands
        .iter()
        .find_map(|cmd| match cmd {
            OutputCommand::CopyText(text) => Some(text.as_str()),
            _ => None,
        })
        .expect("Ctrl+C on the released selection should copy text")
}

#[test]
fn held_wheel_scrolls_both_directions_and_copies_the_offscreen_anchor() {
    check_cross_screen_copy(Timeline::new());
}

#[test]
fn timeline_scrollbar_remains_visible_while_selecting() {
    fn painted_thumb(frame: &FullOutput, viewport: Rect) -> (Rect, u8) {
        frame
            .shapes
            .iter()
            .find_map(|shape| {
                let egui::Shape::Rect(painted) = &shape.shape else {
                    return None;
                };
                let rect = painted.rect;
                ((rect.right() - viewport.right()).abs() < 12.0
                    && (1.0..=16.0).contains(&rect.width())
                    && (16.0..viewport.height() * 0.9).contains(&rect.height())
                    && viewport.y_range().contains(rect.center().y))
                .then_some((rect, painted.fill.a()))
            })
            .expect("painted vertical thumb at the right edge of the timeline")
    }

    let mut timeline = Timeline::new();
    let row = middle_row(&timeline.idle(5));
    let start = row.rect.center();
    timeline.frame(vec![Event::PointerMoved(start)]);
    let (normal, normal_alpha) = painted_thumb(&timeline.idle(20), row.viewport);
    start_selection(&mut timeline, start);
    let (held, held_alpha) = painted_thumb(&timeline.frame(vec![]), row.viewport);
    assert!(
        held.width() >= 5.0 && held_alpha >= 150,
        "stationary drag thumb: {held:?}, alpha {held_alpha}"
    );
    for _ in 0..45 {
        assert_eq!(
            painted_thumb(&timeline.frame(vec![]), row.viewport),
            (held, held_alpha)
        );
    }

    let (scrolled, alpha) = painted_thumb(&timeline.wheel(1.0, 6), row.viewport);
    assert!(scrolled.top() < held.top() && scrolled.width() == held.width() && alpha == held_alpha);
    let edge = egui::pos2(start.x, row.viewport.bottom() - 1.0);
    timeline.frame(vec![Event::PointerMoved(edge)]);
    let (at_edge, alpha) = painted_thumb(&timeline.idle(12), row.viewport);
    assert!(
        at_edge.top() > scrolled.top() && at_edge.width() == held.width() && alpha == held_alpha
    );
    timeline.frame(vec![button(start - vec2(15.0, 0.0), false)]);
    let (released, released_alpha) = painted_thumb(&timeline.idle(30), row.viewport);
    assert_eq!(
        (released.width(), released_alpha),
        (normal.width(), normal_alpha)
    );
    assert!(released.width() < held.width() || released_alpha < held_alpha);
}

#[test]
fn copies_across_screens_within_a_single_fenced_code_block() {
    let mut timeline = Timeline::new();
    let messages = timeline.snap.room_messages.get_mut(&42).unwrap();
    let lines: Vec<_> = messages.iter().map(|m| m.content.as_str()).collect();
    let code = format!("```text\n{}\n```", lines.join("\n"));
    messages.truncate(1);
    messages[0].content = code;
    check_cross_screen_copy(timeline);
}

fn check_cross_screen_copy(mut timeline: Timeline) {
    let start_frame = timeline.idle(5);
    let anchor = middle_row(&start_frame);
    let anchor_pos = egui::pos2(anchor.rect.right() - 0.1, anchor.rect.center().y);
    start_selection(&mut timeline, anchor_pos);

    let above = timeline.wheel(1., 18);
    let upper = middle_row(&above).index;
    assert!(
        upper < anchor.index,
        "the wheel should reveal earlier messages during selection"
    );
    assert!(
        visible_rows(&above).iter().all(|r| r.index < anchor.index),
        "the selection anchor should be offscreen"
    );
    let below = timeline.wheel(-1., 3);
    let end = middle_row(&below);
    assert!(
        upper < end.index && end.index < anchor.index,
        "the wheel must also scroll down"
    );
    let end_pos = egui::pos2(end.rect.left() + 0.1, end.rect.center().y);
    timeline.frame(vec![Event::PointerMoved(end_pos)]);
    timeline.frame(vec![button(end_pos, false)]);
    let copied_frame = timeline.frame(vec![Event::Copy]);
    let highlight = timeline.ctx.global_style().visuals.selection.bg_fill;
    for row in visible_rows(&copied_frame) {
        assert_eq!(
            row.background == Some(highlight),
            (end.index..=anchor.index).contains(&row.index),
            "highlight on row {}",
            row.index
        );
    }
    let copied = clipboard_text(&copied_frame);
    let expected: Vec<String> = (end.index..=anchor.index).map(message_text).collect();
    assert_eq!(copied, expected.join("\n"));
}

#[test]
fn held_selection_scrolls_at_either_edge_and_stops_in_the_middle_or_on_release() {
    let mut timeline = Timeline::new();
    let base = timeline.idle(5);
    let bottom_row = middle_row(&base);
    timeline.frame(vec![Event::PointerMoved(bottom_row.rect.center())]);
    let middle = timeline.wheel(1., 12);
    let row = middle_row(&middle);
    assert!(
        row.index < bottom_row.index,
        "ordinary wheel scrolling should still work"
    );
    start_selection(&mut timeline, row.rect.center());

    let upper_edge = egui::pos2(row.rect.center().x, row.viewport.top() + 1.);
    let lower_edge = egui::pos2(upper_edge.x, row.viewport.bottom() + 7.);
    timeline.frame(vec![Event::PointerMoved(upper_edge)]);
    let upper = middle_row(&timeline.idle(24));
    assert!(
        upper.index < row.index,
        "stationary pointer at the upper edge should scroll up"
    );
    timeline.frame(vec![Event::PointerMoved(row.rect.center())]);
    let paused = middle_row(&timeline.idle(3));
    let still = middle_row(&timeline.idle(15));
    assert_eq!(
        (paused.index, paused.rect.top()),
        (still.index, still.rect.top())
    );

    timeline.frame(vec![Event::PointerMoved(lower_edge)]);
    let held = timeline.idle(24);
    let lower = middle_row(&held);
    assert!(
        lower.index > still.index,
        "stationary pointer at the lower edge should scroll down"
    );
    let held_rows = visible_rows(&held);
    let last = held_rows.last().unwrap().index;
    assert!(held_rows.first().unwrap().index < row.index && row.index < last);
    let highlight = timeline.ctx.global_style().visuals.selection.bg_fill;
    for visible in held_rows {
        assert_eq!(
            visible.background == Some(highlight),
            visible.index >= row.index,
            "held selection after crossing the anchor at {}: row {}",
            row.index,
            visible.index
        );
        if visible.index == row.index {
            assert!(
                (visible.background_bounds.left() - row.rect.center().x).abs() < 8.0
                    && (visible.background_bounds.right() - visible.rect.right()).abs() < 1.0,
                "anchor row should be selected from its original character to the end"
            );
        } else if visible.index > row.index && visible.index < last {
            assert!(
                (visible.background_bounds.width() - visible.rect.width()).abs() < 1.0,
                "every character on an intermediate row should be highlighted"
            );
        }
    }
    let release = timeline.frame(vec![button(lower_edge, false)]);
    let last_visible = visible_rows(&release).last().unwrap().index;
    assert!(
        last_visible + 2 < ROWS,
        "later messages must still be offscreen"
    );
    let copy = timeline.frame(vec![Event::Copy]);
    let last_copied = row_index(clipboard_text(&copy).trim_end().lines().last().unwrap()).unwrap();
    assert!(
        last_copied.abs_diff(last_visible) <= 1,
        "selection ending over the composer should reach the visible edge: copied {last_copied}, viewport ends at {last_visible}"
    );
    let released = middle_row(&timeline.idle(3));
    let final_row = middle_row(&timeline.idle(15));
    assert_eq!(
        (released.index, released.rect.top()),
        (final_row.index, final_row.rect.top())
    );
}
