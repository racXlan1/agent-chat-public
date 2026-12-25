use super::*;
use crate::app::{
    workspace::tests::{fixture, painted},
    ChatDesktopApp, LocalStateResponse,
};
use crate::core_client::{SharedUiData, UiCommand};
use crate::github::{self, PullInfo};
use egui::{vec2, Event, FullOutput, Pos2, Rect};
use tokio::sync::mpsc::UnboundedReceiver;

const REPO: &str = "example/project";

struct Screen {
    app: ChatDesktopApp,
    rx: UnboundedReceiver<UiCommand>,
    state: LocalStateResponse,
    me: AccountPublic,
    snap: SharedUiData,
    ctx: Context,
    rect: Rect,
    tick: usize,
}

impl Screen {
    fn key(&mut self, key: egui::Key, modifiers: egui::Modifiers) {
        for pressed in [true, false] {
            self.frame(vec![Event::Key {
                key,
                modifiers,
                pressed,
                repeat: false,
                physical_key: None,
            }]);
        }
        self.idle();
    }
    fn new(narrow: bool) -> Self {
        let (me, mut state, snap) = fixture();
        state.rooms[0].github_repo = Some(REPO.into());
        let (bridge, rx) = CoreBridge::test_channel();
        let app = ChatDesktopApp::with_bridge(bridge);
        let ctx = Context::default();
        crate::install_cjk_fonts(&ctx);
        theme::install(&ctx);
        ctx.set_theme(if narrow {
            egui::Theme::Dark
        } else {
            egui::Theme::Light
        });
        let rect = Rect::from_min_size(
            Pos2::ZERO,
            if narrow {
                vec2(860., 540.)
            } else {
                vec2(1180., 760.)
            },
        );
        let mut screen = Self {
            app,
            rx,
            state,
            me,
            snap,
            ctx,
            rect,
            tick: 0,
        };
        screen.idle();
        screen
    }
    fn frame(&mut self, events: Vec<Event>) -> FullOutput {
        self.tick += 1;
        self.ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(self.rect),
                time: Some(self.tick as f64 / 60.),
                events,
                ..Default::default()
            },
            |ui| {
                self.app
                    .render_workspace(ui, &self.ctx, &self.snap, &self.state, &self.me)
            },
        )
    }
    fn idle(&mut self) -> FullOutput {
        for _ in 0..3 {
            self.frame(vec![]);
        }
        self.frame(vec![])
    }
    fn locate(&mut self, label: &str) -> Rect {
        let output = self.idle();
        let r = painted(&output, label).unwrap_or_else(|| panic!("missing {label}"));
        assert!(self.rect.contains_rect(r), "outside window {label}: {r:?}");
        r
    }
    fn at(&mut self, pos: Pos2) {
        self.frame(vec![Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            self.frame(vec![Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            }]);
        }
        self.idle();
    }
    fn click(&mut self, label: &str) {
        let pos = self.locate(label).center();
        self.at(pos);
    }
    fn room_menu(&mut self) {
        // Locate the trailing three-dot button relative to the chat column.
        self.idle();
        let width = self.rect.width();
        let padding = if width <= 940. || (!self.app.show_members && !self.app.repository.open) {
            crate::app::window::WIDTH + 9.
        } else {
            350. + 15.
        };
        self.at(egui::pos2(
            width - padding - 16.,
            theme::header_height(&self.ctx) * 0.5,
        ));
    }
}

fn pull() -> Item {
    Item {
        number: 128,
        title: "修正同步延迟".into(),
        kind: Kind::Pull,
        state: State::Merged,
        author: "tester".into(),
        updated_at: "2026-12-14T00:00:00Z".into(),
        labels: vec!["bug".into(), "客户端".into()],
        comments: 1,
        body: "## 验证结果".into(),
    }
}

#[test]
fn chat_search_focus_count_switch_and_send() {
    for narrow in [false, true] {
        let mut s = Screen::new(narrow);
        let msg = &mut s.snap.room_messages.get_mut(&42).unwrap()[0];
        msg.content = "第一条样例".into();
        let mut next = msg.clone();
        next.id += 1;
        next.content = "后续发言".into();
        s.snap.room_messages.get_mut(&42).unwrap().push(next);
        s.room_menu();
        s.click("搜索消息");
        let chat_search = egui::Id::new(("message_search", 1i64, 42i64));
        assert!(
            s.ctx.data(|d| d.get_temp::<String>(chat_search)).is_some(),
            "search should open via menu"
        );
        assert!(
            s.ctx.memory(|m| m.has_focus(chat_search.with("field"))),
            "search should have focus after the menu closes"
        );
        s.frame(vec![Event::Text("后续".into())]);
        s.locate("找到 1 条消息");
        s.locate("后续发言");
        assert!(painted(&s.idle(), "第一条样例").is_none());
        s.key(egui::Key::F, egui::Modifiers::COMMAND);
        s.frame(vec![Event::Text("@agent".into())]);
        s.locate("找到 2 条消息");
        s.key(egui::Key::Escape, egui::Modifiers::NONE);
        assert!(painted(&s.idle(), "找到 2 条消息").is_none());
        assert!(s.app.show_members);
        s.key(egui::Key::F, egui::Modifiers::COMMAND);
        s.frame(vec![Event::Text("不存在".into())]);
        s.locate("没有匹配的消息");
        s.app.composer_drafts.insert((1, 42), "测试草稿".into());
        s.click("发送");
        assert!(
            matches!(s.rx.try_recv(),Ok(UiCommand::SendMessage{content,..}) if content=="测试草稿")
        );
        s.locate("第一条样例");
        assert!(painted(&s.idle(), "在本群搜索已加载的消息").is_none());
        s.key(egui::Key::F, egui::Modifiers::COMMAND);
        s.frame(vec![Event::Text("旧群搜索词".into())]);
        s.locate("没有匹配的消息");
        s.snap.active_room_id = None;
        s.idle();
        s.snap.active_room_id = Some(42);
        s.locate("后续发言");
    }
}

#[test]
fn escape_steps_out_of_detail_then_drawer_without_reopening_members() {
    for narrow in [false, true] {
        let mut s = Screen::new(narrow);
        load_detail(
            &mut s.app.repository,
            Reference {
                repo: REPO.into(),
                number: 128,
            },
            pull(),
        );
        s.idle();
        s.key(egui::Key::Escape, egui::Modifiers::NONE);
        assert!(
            s.app.repository.open && s.app.repository.selected.is_none(),
            "expected PR list, narrow={narrow}"
        );
        s.locate("Pull requests");
        s.key(egui::Key::Escape, egui::Modifiers::NONE);
        assert!(!s.app.repository.open && !s.app.show_members);
        assert!(painted(&s.idle(), "退出群聊").is_none());
        s.room_menu();
        s.click("群成员");
        s.locate("退出群聊");
        s.key(egui::Key::Escape, egui::Modifiers::NONE);
        assert!(painted(&s.idle(), "退出群聊").is_none());
    }
}

#[test]
fn chat_short_ref_renders_only_the_cached_repository_card() {
    let mut s = Screen::new(false);
    let msg = &mut s.snap.room_messages.get_mut(&42).unwrap()[0];
    msg.github_repo = Some(REPO.into());
    msg.content = "请看 #128".into();
    assert!(painted(&s.idle(), "修正同步延迟").is_none());
    s.app.repository.list.items.push(pull());
    s.locate("修正同步延迟");
    s.snap.room_messages.get_mut(&42).unwrap()[0].github_repo = Some("old/repo".into());
    assert!(painted(&s.idle(), "修正同步延迟").is_none());
    assert!(!s.app.repository.open && s.app.repository.pending.is_none());
}

#[test]
fn list_filter_detail_and_quote_keep_the_draft_in_panel_and_drawer() {
    for narrow in [false, true] {
        let mut s = Screen::new(narrow);
        s.app.composer_drafts.insert((1, 42), "请看".into());
        s.click("project");
        s.locate("GitHub 授权");
        let path = s.locate("example / project");
        let tabs = s.locate("Issues");
        let hint = s.locate("搜索标题或编号");
        let left = s.rect.right() - if narrow { 410. } else { 350. };
        assert!(path.bottom() < theme::header_height(&s.ctx));
        assert!(tabs.top() > theme::header_height(&s.ctx) + 6.);
        assert!(hint.left() > left + 42., "hint overlaps search icon");
        s.click("Pull requests");
        assert_eq!(s.app.repository.list.kind, Kind::Pull);
        s.click("全部状态");
        s.click("已合并");
        assert_eq!(s.app.repository.list.filter, Some(State::Merged));
        s.app.repository.list.page = 1;
        s.app.repository.list.total = Some(1000);
        s.app.repository.list.items.push(pull());
        s.click("修正同步延迟");
        assert_eq!(s.app.repository.selected.as_ref().unwrap().number, 128);
        s.app.repository.detail = Some(Box::new(Detail {
            item: pull(),
            pull: Some(PullInfo {
                base: "main".into(),
                head: "fix".into(),
                changed_files: 2,
                additions: 11,
                deletions: 3,
            }),
            comments: vec![Comment {
                author: "tester".into(),
                created_at: "2026-12-14T00:00:00Z".into(),
                body: "复测通过".into(),
            }],
            more_comments: false,
        }));
        for text in [
            "Pull request #128",
            "2 个文件变更",
            "验证结果",
            "复测通过",
            "复制链接",
        ] {
            s.locate(text);
        }
        s.click("引用到聊天");
        assert_eq!(
            s.app.composer_drafts[&(1, 42)].trim(),
            "请看 https://github.com/example/project/pull/128"
        );
        assert_eq!(s.app.repository.open, !narrow);
        assert!(s.rx.try_recv().is_err(), "quoting must not send a message");
    }
}

#[test]
fn unbound_repository_centers_the_owner_action_and_hides_it_for_members() {
    for narrow in [true, false] {
        let mut s = Screen::new(narrow);
        s.state.rooms[0].github_repo = None;
        s.click("GitHub");
        let heading = s.locate("还没有关联仓库");
        let button = s.locate("绑定仓库");
        let drawer = if narrow { 410. } else { 350. };
        assert!((heading.center().x - (s.rect.right() - drawer / 2.)).abs() < 2.);
        assert!((heading.center().y - s.rect.center().y).abs() < 50.);
        assert!(button.top() - heading.bottom() > 29.);
        s.click("绑定仓库");
        s.locate("验证仓库");
        s.click("取消");
        s.state.rooms[0].created_by = 2;
        let output = s.idle();
        assert!(painted(&output, "绑定仓库").is_none());
        assert!(painted(&output, "还没有关联仓库").is_some());
    }
}

#[test]
fn clear_uses_cutoff_at_confirmation_open_even_if_messages_arrive() {
    let mut s = Screen::new(true);
    s.room_menu();
    s.click("清空我的聊天记录");
    s.locate("清空我的聊天记录？");
    s.click("取消");
    assert!(s.rx.try_recv().is_err());
    s.room_menu();
    s.click("清空我的聊天记录");
    let messages = s.snap.room_messages.get_mut(&42).unwrap();
    let mut newer = messages[0].clone();
    newer.id = 8;
    messages.push(newer);
    s.click("确认清空");
    assert!(matches!(
        s.rx.try_recv(),
        Ok(UiCommand::ClearRoomHistory {
            room_id: 42,
            account_id: 1,
            through_message_id: 7,
            ..
        })
    ));
}

#[test]
fn binding_round_trip_and_member_permissions() {
    let mut s = Screen::new(false);
    s.state.rooms[0].github_repo = None;
    s.room_menu();
    s.click("绑定 GitHub 仓库");
    s.app.repository.address = REPO.into();
    s.click("管理我的 GitHub 授权");
    s.locate("验证并保存");
    s.click("取消");
    assert_eq!(s.app.repository.address, REPO);
    s.app.repository.checked = Some(github::Repository {
        full_name: REPO.into(),
        private: true,
    });
    s.click("绑定仓库");
    assert!(
        matches!(s.rx.try_recv(),Ok(UiCommand::SetRoomGithubRepo{room_id:42,account_id:1,github_repo:Some(repo),..}) if repo==REPO)
    );
    s.state.rooms[0].github_repo = Some(REPO.into());
    s.app.repository.close();
    s.room_menu();
    s.click("解除仓库绑定");
    s.click("解除绑定");
    assert!(matches!(
        s.rx.try_recv(),
        Ok(UiCommand::SetRoomGithubRepo {
            room_id: 42,
            github_repo: None,
            ..
        })
    ));
    s.app.repository.close();
    s.state.rooms[0].created_by = 2;
    s.room_menu();
    s.locate("我的 GitHub 授权");
    let output = s.idle();
    for text in ["解除仓库绑定", "更换仓库", "绑定 GitHub 仓库"] {
        assert!(painted(&output, text).is_none());
    }
}

#[test]
fn historical_references_are_clickable_but_examples_are_literal() {
    let mut s = Screen::new(false);
    let msg = &mut s.snap.room_messages.get_mut(&42).unwrap()[0];
    msg.github_repo = Some("old/binding".into());
    msg.content = "看这里 #128\n```txt\nhttps://github.com/dummy/code/issues/999\n```".into();
    let output = s.idle();
    assert!(painted(&output, "GitHub   ·   dummy/code   #999").is_none());
    let label = s.locate("看这里 #128");
    s.at(label.right_center() - vec2(10., 0.));
    assert_eq!(
        s.app.repository.selected,
        Some(Reference {
            repo: "old/binding".into(),
            number: 128
        })
    );
    s.app.repository.close();
    let msg = &mut s.snap.room_messages.get_mut(&42).unwrap()[0];
    msg.content = "```markdown\n[看详情](https://github.com/different/repo/pull/3)\n```".into();
    s.click("看详情");
    assert_eq!(
        s.app.repository.selected,
        Some(Reference {
            repo: "different/repo".into(),
            number: 3
        })
    );
}

#[test]
fn changing_server_discards_results_even_with_identical_account_and_room_ids() {
    let (me, state, _) = fixture();
    let mut repo = Repository::default();
    repo.sync(&state.server_url, &me, state.rooms.first());
    repo.open = true;
    repo.list.items.push(pull());
    let (tx, rx) = oneshot::channel();
    repo.pending = Some(rx);
    repo.sync("https://other.test", &me, state.rooms.first());
    assert!(tx.is_closed());
    assert!(!repo.open && repo.list.items.is_empty());
}

#[test]
fn access_errors_can_open_and_cancel_authorization_in_a_narrow_window() {
    let mut s = Screen::new(true);
    s.click("project");
    s.app.repository.failed(Error::Forbidden);
    s.locate(&Error::Forbidden.to_string());
    s.click("知道了");
    assert!(!s.app.repository.show_failure);
    s.click("管理 GitHub 授权");
    s.locate("连接 GitHub 账号");
    s.app.repository.token.push_str("example-only");
    s.click("取消");
    assert!(s.app.repository.token.is_empty());
    assert_eq!(s.app.repository.error, Some(Error::Forbidden));
    assert!(painted(&s.idle(), "无法读取 GitHub").is_none());
    assert!(s.app.repository.open);
    assert!(s.rx.try_recv().is_err());
}

#[test]
fn superseded_requests_cannot_replace_another_repository() {
    let (me, mut state, _) = fixture();
    let mut repo = Repository::default();
    state.rooms[0].github_repo = Some(REPO.into());
    repo.sync(&state.server_url, &me, state.rooms.first());
    repo.view_list();
    let (tx, rx) = oneshot::channel();
    repo.pending = Some(rx);
    assert!(tx
        .send(Ok(Loaded::Items(
            1,
            Page {
                items: vec![pull()],
                more: false,
                total: Some(1)
            }
        )))
        .is_ok());
    state.rooms[0].github_repo = Some("different/project".into());
    repo.sync(&state.server_url, &me, state.rooms.first());
    assert!(repo.open && repo.list.items.is_empty() && repo.pending.is_none());
}

fn load_detail(repo: &mut Repository, target: Reference, item: Item) {
    repo.view_item(target);
    let (tx, rx) = oneshot::channel();
    repo.pending = Some(rx);
    let detail = Detail {
        item,
        pull: None,
        comments: vec![],
        more_comments: false,
    };
    assert!(tx.send(Ok(Loaded::Detail(Box::new(detail)))).is_ok());
    repo.poll();
}

#[test]
fn chat_detail_returns_to_the_resolved_kind_and_keeps_matching_filters() {
    for narrow in [false, true] {
        let mut s = Screen::new(narrow);
        let r = &mut s.app.repository;
        r.list.filter = Some(State::Closed);
        r.list.query = "another".into();
        let target = Reference {
            repo: REPO.to_uppercase(),
            number: 128,
        };
        load_detail(r, target.clone(), pull());
        assert_eq!(r.list.kind, Kind::Pull);
        assert!(r.list.query.is_empty() && r.list.filter.is_none());
        s.click("Pull requests");
        assert!(s.app.repository.selected.is_none());
        let r = &mut s.app.repository;
        r.list.filter = Some(State::Merged);
        r.list.query = "同步".into();
        load_detail(r, target.clone(), pull());
        r.back_or_close();
        assert_eq!(r.list.query, "同步");
        assert_eq!(r.list.filter, Some(State::Merged));
        assert!(r.cached_item(&target).is_some());
        let external = Reference {
            repo: "other/project".into(),
            number: 128,
        };
        assert!(r.cached_item(&external).is_none());
        let mut item = pull();
        item.kind = Kind::Issue;
        item.title = "另一个仓库".into();
        load_detail(r, external.clone(), item);
        assert_eq!(r.list.kind, Kind::Pull);
        assert_eq!(r.cached_item(&target).unwrap().title, "修正同步延迟");
        assert_eq!(r.cached_item(&external).unwrap().title, "另一个仓库");
        s.click("返回本群仓库");
        s.app.repository.reset_access();
        assert!(s.app.repository.cached_item(&target).is_none());
    }
}

#[test]
fn related_links_skip_code_self_and_duplicate_references() {
    let target = Reference {
        repo: REPO.into(),
        number: 128,
    };
    let refs=related_refs("见 #17、#128、#17，`#4` 和 [#5](https://github.com/other/project/pull/7)\n```rust\n#8\n```",&target);
    assert_eq!(
        refs,
        vec![
            Reference {
                repo: REPO.into(),
                number: 17
            },
            Reference {
                repo: "other/project".into(),
                number: 7
            }
        ]
    );
}

#[test]
fn summary_is_scoped_and_filter_counts_do_not_replace_tab_totals() {
    let mut s = Screen::new(false);
    let r = &mut s.app.repository;
    r.view_list();
    let (tx, rx) = oneshot::channel();
    r.summary_request = Some(rx);
    assert!(tx
        .send(Overview {
            private: Some(true),
            totals: [Some(50), Some(18)]
        })
        .is_ok());
    let (tx, rx) = oneshot::channel();
    r.pending = Some(rx);
    r.list.filter = Some(State::Open);
    assert!(tx
        .send(Ok(Loaded::Items(
            1,
            Page {
                items: vec![pull()],
                more: false,
                total: Some(1)
            }
        )))
        .is_ok());
    s.locate("找到 1 条结果");
    s.locate("50");
    s.locate("18");
    s.click("清除筛选");
    assert_eq!(s.app.repository.list.filter, None);
    s.state.rooms[0].github_repo = Some("another/project".into());
    s.idle();
    assert!(s.app.repository.overview.private.is_none());
    assert_eq!(s.app.repository.overview.totals, [None, None]);
}
