use super::{AuthTab, ChatDesktopApp, CoreBridge, LocalStateResponse, SharedUiData};
use eframe::egui::{self, Event, FullOutput, Pos2, Rect, Shape};

fn visible_text(output: &FullOutput, label: &str) -> Rect {
    // The login tab and submit button have the same name. The submit button is painted last.
    for clipped in output.shapes.iter().rev() {
        if let Shape::Text(text) = &clipped.shape {
            if text.galley.text() == label {
                let rect = text.galley.rect.translate(text.pos.to_vec2());
                assert!(
                    clipped.clip_rect.expand(1.0).contains_rect(rect),
                    "{label:?} at {rect:?} is clipped by {:?}",
                    clipped.clip_rect,
                );
                return rect;
            }
        }
    }
    panic!("{label:?} was not painted");
}

fn assert_rows(output: &FullOutput, labels: &[&str]) {
    for pair in labels.windows(2) {
        let upper = visible_text(output, pair[0]);
        let lower = visible_text(output, pair[1]);
        assert!(
            upper.bottom() <= lower.top(),
            "{pair:?} overlap: {upper:?}, {lower:?}"
        );
    }
}

fn assert_columns(output: &FullOutput, labels: [&str; 2]) {
    let left = visible_text(output, labels[0]);
    let right = visible_text(output, labels[1]);
    assert!(
        left.right() < right.left(),
        "{labels:?} overlap horizontally"
    );
    assert!(
        left.top() < right.bottom() && right.top() < left.bottom(),
        "{labels:?} fall on different rows"
    );
}

fn fixture(tab: AuthTab) -> (ChatDesktopApp, SharedUiData) {
    let mut app = ChatDesktopApp::with_bridge(CoreBridge::disconnected());
    app.auth_tab = tab;
    app.login_username = "login-user".into();
    app.login_password = "secret".into();
    app.reg_username = "new-user".into();
    app.reg_display_name = "Display Name".into();
    app.reg_invite_code = "team".into();
    let mut snap = SharedUiData::default();
    snap.core_connected = true;
    snap.core_bind = "127.0.0.1:18080".into();
    snap.state = Some(LocalStateResponse {
        server_url: app.server_url_input.clone(),
        server_reachable: true,
        server_version: Some("0.1.0".into()),
        require_invite_code: true,
        ui_account: None,
        ui_connected: false,
        rooms: vec![],
        managed_accounts: vec![],
        managed_clients: vec![],
        plugins: vec![],
    });
    (app, snap)
}

fn check_form(tab: AuthTab, size: egui::Vec2, theme: egui::Theme) {
    let ctx = egui::Context::default();
    super::theme::install(&ctx);
    ctx.set_theme(theme);
    let (mut app, snap) = fixture(tab);
    let screen = Rect::from_min_size(Pos2::ZERO, size);
    let pointer = egui::pos2(size.x * 0.75, size.y * 0.5);
    let mut frame = |events| {
        let output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                events,
                ..Default::default()
            },
            |ui| {
                app.render_auth_screen(ui, &ctx, &snap);
                super::window::plain_header(ui);
            },
        );
        // Check every animation frame as registration scrolls past the window buttons.
        for shape in &output.shapes {
            if let Shape::Text(text) = &shape.shape {
                let rect = text
                    .galley
                    .rect
                    .translate(text.pos.to_vec2())
                    .intersect(shape.clip_rect);
                assert!(
                    !rect.is_positive() || rect.top() >= 36.,
                    "text in caption: {:?}",
                    text.galley.text()
                );
            }
        }
        output
    };
    frame(vec![]);
    let top = frame(vec![Event::PointerMoved(pointer)]);
    let brand = visible_text(&top, "AgentChat");
    let title = visible_text(&top, "欢迎回来");
    assert!(brand.right() < size.x * 0.44 && title.left() > size.x * 0.44);
    assert_rows(
        &top,
        &[
            "AgentChat",
            "自托管 · 局域网 · 零云端依赖",
            "平等账户",
            "每个账号一个通知暂存区",
            "本地 MCP 接入",
            "本地 Core 已就绪 · 127.0.0.1:18080",
            "Agent 管理",
        ],
    );
    assert_rows(
        &top,
        &[
            "欢迎回来",
            "登录后即可加入你的团队群聊",
            "服务器地址",
            "http://127.0.0.1:8080",
            "连接正常 · 服务端 v0.1.0 · 注册需团队口令",
            "注册新账号",
        ],
    );
    assert_columns(&top, ["http://127.0.0.1:8080", "测试连接"]);
    assert_columns(
        &top,
        [
            "欢迎回来",
            if theme == egui::Theme::Light {
                "深色"
            } else {
                "浅色"
            },
        ],
    );
    match tab {
        AuthTab::Login => assert_rows(
            &top,
            &["注册新账号", "账号", "login-user", "密码", "••••••", "登录"],
        ),
        AuthTab::Register => {
            assert_rows(&top, &["注册新账号", "账号句柄", "new-user", "密码"]);
            assert_columns(&top, ["账号句柄", "显示昵称"]);
            assert_columns(&top, ["new-user", "Display Name"]);
            frame(vec![Event::MouseWheel {
                unit: egui::MouseWheelUnit::Page,
                delta: egui::vec2(0.0, -2.0),
                phase: egui::TouchPhase::Move,
                modifiers: egui::Modifiers::default(),
            }]);
            for _ in 0..30 {
                frame(vec![]);
            }
            assert_rows(
                &frame(vec![]),
                &["团队口令（必填）", "••••", "注册后登录桌面端", "注册并登录"],
            );
        }
    }
}

#[test]
fn login_columns_and_fields_fit_the_window_in_both_themes() {
    for size in [egui::vec2(1180.0, 760.0), egui::vec2(860.0, 540.0)] {
        for theme in [egui::Theme::Light, egui::Theme::Dark] {
            check_form(AuthTab::Login, size, theme);
        }
    }
}

#[test]
fn registration_columns_fit_and_submit_is_reachable() {
    for size in [egui::vec2(1180.0, 760.0), egui::vec2(860.0, 540.0)] {
        for theme in [egui::Theme::Light, egui::Theme::Dark] {
            check_form(AuthTab::Register, size, theme);
        }
    }
}

#[test]
fn pending_address_survives_rerenders_and_the_connection_dialog_reflects_it() {
    let (mut app, snap) = fixture(AuthTab::Login);
    app.server_url_input = "http://192.0.2.9:8080".into();
    let ctx = egui::Context::default();
    let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(860.0, 540.0));
    let mut render = |open: bool| {
        app.show_connection_modal = open;
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                app.render_auth_screen(ui, &ctx, &snap);
                app.render_connection_dialog(&ctx, &snap);
            },
        )
    };
    render(false);
    let page = render(false);
    assert_rows(
        &page,
        &["服务器地址", "http://192.0.2.9:8080", "待测试当前地址"],
    );
    for _ in 0..8 {
        render(true);
    }
    let dialog = render(true);
    assert_rows(
        &dialog,
        &[
            "连接设置",
            "中心服务器地址",
            "http://192.0.2.9:8080",
            "待测试当前地址",
            "保存并连接",
        ],
    );
}
