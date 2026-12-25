use super::*;
use crate::app::{workspace::tests::fixture, ChatDesktopApp};
use crate::core_client::CoreBridge;
use egui::{pos2, Event, Pos2, RawInput, ViewportId};

fn primary(pos: Pos2, pressed: bool) -> Event {
    Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    }
}

#[test]
fn close_from_login_no_room_or_chat_preserves_core_by_default() {
    use crate::app::workspace::tests::painted;
    use eframe::App;
    for (login, active_room) in [(true, false), (false, false), (false, true)] {
        let ctx = Context::default();
        theme::install(&ctx);
        let (_, mut state, mut snap) = fixture();
        if login {
            state.ui_account = None;
        }
        if !active_room {
            snap.active_room_id = None;
        }
        state.rooms[0].cleared_through_msg_id = 7;
        snap.room_messages.insert(42, vec![]);
        snap.state = Some(state);
        let (bridge, mut rx) = CoreBridge::test_channel();
        *bridge.shared.lock().unwrap() = snap;
        let mut app = ChatDesktopApp::with_bridge(bridge);
        let mut native = eframe::Frame::_new_kittest();
        let mut frame = |events| {
            ctx.run_ui(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(860., 540.))),
                    events,
                    ..Default::default()
                },
                |ui| app.ui(ui, &mut native),
            )
        };
        for _ in 0..4 {
            frame(vec![]);
        }
        let page = frame(vec![]);
        assert!(painted(&page, "关闭提示").is_none());
        if active_room {
            assert!(painted(&page, "群聊").unwrap().top() < 22.);
            assert!(painted(&page, "已清空我的聊天记录").is_some());
        }
        let pos = pos2(
            860. - 22.,
            if active_room {
                theme::header_height(&ctx) / 2.
            } else {
                20.
            },
        );
        frame(vec![Event::PointerMoved(pos), primary(pos, true)]);
        let request = frame(vec![primary(pos, false)]);
        assert!(!request.viewport_output[&ViewportId::ROOT]
            .commands
            .contains(&ViewportCommand::Close));
        for _ in 0..4 {
            frame(vec![]);
        }
        let modal = frame(vec![]);
        assert!(painted(&modal, "关闭 AgentChat 窗口？").is_some());
        let button = painted(&modal, "关闭窗口").unwrap().center();
        frame(vec![Event::PointerMoved(button), primary(button, true)]);
        let confirmed = frame(vec![primary(button, false)]);
        assert!(confirmed.viewport_output[&ViewportId::ROOT]
            .commands
            .contains(&ViewportCommand::Close));
        assert!(rx.try_recv().is_err());
    }
}

#[test]
fn caption_buttons_and_title_work_with_each_drawer() {
    for (width, members, repo) in [
        (1180., true, false),
        (1180., false, false),
        (1180., false, true),
        (860., false, true),
    ] {
        let (me, state, snap) = fixture();
        let ctx = Context::default();
        let mut app = ChatDesktopApp::with_bridge(CoreBridge::disconnected());
        app.show_members = members;
        let mut tick = 0;
        let mut frame = |events, maximized, open| {
            if open {
                app.repository.view_list();
            }
            tick += 1;
            let mut input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 540.))),
                time: Some(tick as f64 / 60.),
                events,
                ..Default::default()
            };
            input
                .viewports
                .get_mut(&ViewportId::ROOT)
                .unwrap()
                .maximized = Some(maximized);
            let output = ctx.run_ui(input, |ui| {
                app.render_workspace(ui, &ctx, &snap, &state, &me);
                resize_edges(&ctx);
            });
            output.viewport_output[&ViewportId::ROOT].commands.clone()
        };
        frame(vec![], false, false);
        frame(vec![], false, repo);
        for _ in 0..4 {
            frame(vec![], false, false);
        }
        let y = theme::header_height(&ctx) * 0.5;
        let mut click = |x, maximized| {
            let pos = pos2(width - x, y);
            frame(vec![Event::PointerMoved(pos)], maximized, false);
            frame(vec![primary(pos, true)], maximized, false);
            frame(vec![primary(pos, false)], maximized, false)
        };
        assert!(
            click(88., false).contains(&ViewportCommand::Minimized(true)),
            "minimize {width} members={members} repo={repo}"
        );
        assert!(click(55., false).contains(&ViewportCommand::Maximized(true)));
        assert!(click(55., true).contains(&ViewportCommand::Maximized(false)));
        assert!(!take_close(&ctx));
        click(22., false);
        assert!(take_close(&ctx));
        assert!(!take_close(&ctx));

        // Compact repository drawers take input on the modal layer.
        let title = pos2(if width < 940. { 530. } else { 300. }, y);
        // Isolate this gesture from egui's 600 ms triple-click window.
        for _ in 0..40 {
            frame(vec![], false, false);
        }
        frame(
            vec![Event::PointerMoved(title), primary(title, true)],
            false,
            false,
        );
        frame(vec![primary(title, false)], false, false);
        frame(vec![primary(title, true)], false, false);
        let double = frame(vec![primary(title, false)], false, false);
        assert!(
            double.contains(&ViewportCommand::Maximized(true)),
            "double click {width} members={members} repo={repo}"
        );
        frame(
            vec![Event::PointerMoved(title), primary(title, true)],
            false,
            false,
        );
        let cmd = frame(
            vec![Event::PointerMoved(title + vec2(20., 0.))],
            false,
            false,
        );
        assert!(
            cmd.contains(&ViewportCommand::StartDrag),
            "drag {width} members={members} repo={repo}"
        );
    }
}

#[test]
fn borders_resize_on_press_only_and_never_when_maximized() {
    use ResizeDirection::*;
    for (x, y, dir) in [
        (1., 1., NorthWest),
        (1., 300., West),
        (1., 539., SouthWest),
        (400., 1., North),
        (400., 539., South),
        (859., 1., NorthEast),
        (859., 300., East),
        (859., 539., SouthEast),
    ] {
        let pos = pos2(x, y);
        let ctx = Context::default();
        let frame = |events, maximized| {
            let mut input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(860., 540.))),
                events,
                ..Default::default()
            };
            input
                .viewports
                .get_mut(&ViewportId::ROOT)
                .unwrap()
                .maximized = Some(maximized);
            let output = ctx.run_ui(input, |_| resize_edges(&ctx));
            output.viewport_output[&ViewportId::ROOT].commands.clone()
        };
        let press = || vec![Event::PointerMoved(pos), primary(pos, true)];
        assert!(frame(press(), false).contains(&ViewportCommand::BeginResize(dir)));
        assert!(!frame(vec![Event::PointerMoved(pos)], false)
            .contains(&ViewportCommand::BeginResize(dir)));
        frame(vec![primary(pos, false)], false);
        assert!(!frame(press(), true).contains(&ViewportCommand::BeginResize(dir)));
    }
}
