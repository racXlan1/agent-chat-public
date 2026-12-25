use super::*;
use crate::app::workspace::tests::{fixture, painted};
use egui::{Event, FullOutput, Key, Pos2, RawInput, Rect};

fn frame(
    repo: &mut Repository,
    ctx: &Context,
    bridge: &CoreBridge,
    room: Option<&RoomSummary>,
    events: Vec<Event>,
) -> FullOutput {
    ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(860., 540.))),
            events,
            ..Default::default()
        },
        |_| match room {
            Some(room) => repo.dialog(ctx, bridge, room),
            None => repo.authorization_dialog(ctx, bridge),
        },
    )
}

fn key(key: Key) -> Event {
    Event::Key {
        key,
        physical_key: Some(key),
        pressed: true,
        repeat: false,
        modifiers: Default::default(),
    }
}

#[test]
fn authorization_without_a_selected_room_is_local_and_escape_discards_the_token() {
    let (me, state, _) = fixture();
    let (bridge, mut rx) = CoreBridge::test_channel();
    let ctx = Context::default();
    let mut repo = Repository::default();
    repo.sync(&state.server_url, &me, None);
    repo.manage_authorization();
    for _ in 0..4 {
        frame(&mut repo, &ctx, &bridge, None, vec![]);
    }
    let output = frame(
        &mut repo,
        &ctx,
        &bridge,
        None,
        vec![Event::Text("example-token".into())],
    );
    assert_eq!(&**repo.token, "example-token");
    assert!(painted(&output, "example-token").is_none());
    assert!(painted(&output, "验证并保存").is_some());
    frame(&mut repo, &ctx, &bridge, None, vec![key(Key::Escape)]);
    assert!(repo.dialog.is_none() && repo.token.is_empty());
    assert!(repo.pending.is_none() && rx.try_recv().is_err());
}

#[test]
fn address_preview_is_local_and_editing_cancels_validation() {
    let (me, state, _) = fixture();
    let room = state.rooms.first();
    let (bridge, mut rx) = CoreBridge::test_channel();
    let ctx = Context::default();
    crate::install_cjk_fonts(&ctx);
    let mut repo = Repository::default();
    repo.sync(&state.server_url, &me, room);
    repo.show_dialog(Dialog::Bind);
    for _ in 0..4 {
        frame(&mut repo, &ctx, &bridge, room, vec![]);
    }
    frame(
        &mut repo,
        &ctx,
        &bridge,
        room,
        vec![Event::Text("https://github.com/owner/demo".into())],
    );
    let output = frame(&mut repo, &ctx, &bridge, room, vec![]);
    assert!(painted(&output, "owner/demo").is_some());
    assert!(repo.pending.is_none() && repo.checked.is_none());
    let (tx, result) = tokio::sync::oneshot::channel();
    repo.pending = Some(result);
    frame(
        &mut repo,
        &ctx,
        &bridge,
        room,
        vec![Event::Text("-new".into())],
    );
    assert!(tx.is_closed());
    repo.checked = Some(crate::github::Repository {
        full_name: "owner/demo-new".into(),
        private: true,
    });
    frame(
        &mut repo,
        &ctx,
        &bridge,
        room,
        vec![Event::Text("-2".into())],
    );
    assert!(repo.checked.is_none());
    repo.form_error = Some("没有访问权限。".repeat(160));
    let output = frame(&mut repo, &ctx, &bridge, room, vec![]);
    assert!(painted(&output, "取消").unwrap().bottom() <= 540.);
    assert!(painted(&output, "验证仓库").unwrap().bottom() <= 540.);
    assert!(rx.try_recv().is_err());
}

#[test]
fn destructive_action_defaults_to_cancel() {
    let (me, state, _) = fixture();
    let (bridge, mut rx) = CoreBridge::test_channel();
    let ctx = Context::default();
    let room = state.rooms.first();
    let mut repo = Repository::default();
    repo.sync(&state.server_url, &me, room);
    repo.show_dialog(Dialog::Clear(7));
    for _ in 0..4 {
        frame(&mut repo, &ctx, &bridge, room, vec![]);
    }
    frame(&mut repo, &ctx, &bridge, room, vec![key(Key::Enter)]);
    assert!(repo.dialog.is_none());
    assert!(rx.try_recv().is_err());
}

#[test]
fn stale_validation_and_losing_ownership_cannot_change_the_binding() {
    let (me, mut state, _) = fixture();
    let (bridge, mut rx) = CoreBridge::test_channel();
    let ctx = Context::default();
    let mut repo = Repository::default();
    repo.sync(&state.server_url, &me, state.rooms.first());
    repo.show_dialog(Dialog::Bind);
    repo.address = "demo/new".into();
    repo.checked = Some(crate::github::Repository {
        full_name: "demo/old".into(),
        private: true,
    });
    repo.submit(&ctx, &bridge, Dialog::Bind);
    assert!(repo.checked.is_none() && repo.form_error.is_some());
    assert!(repo.dialog == Some(Dialog::Bind));
    let (tx, result) = tokio::sync::oneshot::channel();
    repo.pending = Some(result);
    state.rooms[0].created_by = me.id + 1;
    frame(&mut repo, &ctx, &bridge, state.rooms.first(), vec![]);
    assert!(tx.is_closed() && repo.dialog.is_none());
    assert!(rx.try_recv().is_err());
}
