use super::{dialogs::show_dialog, theme};
use egui::{vec2, Align, Context, Layout, RichText, Sense};

fn explanation(message: &str) -> Option<&'static str> {
    if message.starts_with("connect ") || message.starts_with("http1 handshake failed") {
        Some("无法建立连接，请检查服务是否启动、地址和端口是否正确。")
    } else if message.starts_with("invalid URL") || message.starts_with("missing host") {
        Some("请检查服务器地址，填写完整的主机名和端口。")
    } else if message.starts_with("only http://") {
        Some("当前服务器地址仅支持以 http:// 开头。")
    } else if message.starts_with("failed to parse JSON response") {
        Some("返回的数据格式异常，请检查服务地址和版本。")
    } else if message.starts_with("send request failed")
        || message.starts_with("read response body failed")
    {
        Some("连接已中断，请检查网络后重试。")
    } else {
        None
    }
}

pub(super) fn error_dialog(ctx: &Context, id: &str, title: &str, detail: &str) -> bool {
    let t = theme::palette(ctx);
    let mut done = false;
    let closed = show_dialog(ctx, id, title, 380., |ui| {
        let description = explanation(detail);
        ui.horizontal_top(|ui| {
            let (rect, _) = ui.allocate_exact_size(vec2(20., 20.), Sense::hover());
            let p = ui.painter();
            let c = rect.center();
            p.circle_stroke(c, 8., (1.5, t.danger));
            p.line_segment([c - vec2(0., 4.), c + vec2(0., 1.)], (1.8, t.danger));
            p.circle_filled(c + vec2(0., 4.), 1., t.danger);
            ui.add(egui::Label::new(RichText::new(description.unwrap_or(detail)).size(14.)).wrap());
        });
        if description.is_some() {
            ui.add(egui::Label::new(RichText::new(detail).size(12.).color(t.muted)).wrap());
        }
        ui.add_space(9.);
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                done = theme::primary_button(ui, "知道了", 84.).clicked();
                if ui.button("复制错误信息").clicked() {
                    ctx.copy_text(format!("{title}\n{detail}"));
                }
            });
        });
    });
    closed || done
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, FullOutput, OutputCommand, PointerButton, Pos2, Rect};

    fn locate(output: &FullOutput, label: &str) -> Pos2 {
        output
            .shapes
            .iter()
            .find_map(|s| {
                if let egui::Shape::Text(text) = &s.shape {
                    if text.galley.text() == label {
                        let rect = text.galley.rect.translate(text.pos.to_vec2());
                        assert!(s.clip_rect.expand(1.5).contains_rect(rect));
                        return Some(rect.center());
                    }
                }
                None
            })
            .unwrap_or_else(|| panic!("missing {label}"))
    }

    #[test]
    fn error_dialog_supports_copy_and_dismissal_without_resizing_the_workspace() {
        let ctx = Context::default();
        theme::install(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(860., 540.));
        let frame = |events| {
            let mut closed = false;
            let output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ui| {
                    assert_eq!(ui.max_rect(), screen);
                    closed = error_dialog(
                        &ctx,
                        "test_error",
                        "连接服务器失败",
                        "connect localhost failed",
                    );
                    assert_eq!(ui.max_rect(), screen);
                },
            );
            (output, closed)
        };
        for _ in 0..5 {
            frame(vec![]);
        }
        let (output, _) = frame(vec![]);
        locate(&output, "连接服务器失败");
        locate(&output, "connect localhost failed");
        let click = |label| {
            let pos = locate(&output, label);
            let pointer = |pressed| Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            };
            frame(vec![Event::PointerMoved(pos)]);
            frame(vec![pointer(true)]);
            frame(vec![pointer(false)])
        };
        let (copied, closed) = click("复制错误信息");
        assert!(!closed);
        assert!(copied.platform_output.commands.iter().any(|c|
            matches!(c, OutputCommand::CopyText(value) if value=="连接服务器失败\nconnect localhost failed")));
        assert!(click("知道了").1);
    }
}
