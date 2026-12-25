mod auth;
mod dialogs;
mod feedback;
mod markdown;
mod message_blocks;
mod plugins;
mod repository;
mod theme;
mod window;
mod workspace;

use std::collections::{BTreeMap, BTreeSet};

use chat_protocol::{
    AccountPublic, ChatMessage, LocalStateResponse, ManagedClientInfo, RoomSummary,
};
use eframe::egui;

use crate::core_client::{CoreBridge, SharedUiData, UiCommand};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AuthTab {
    Login,
    Register,
}

#[derive(Default, Clone)]
struct ClientWakeForm {
    plugin_id: String,
    workdir: String,
    wake_program: String,
    wake_args: Vec<String>,
}

pub struct ChatDesktopApp {
    bridge: CoreBridge,

    // Server config & Auth forms
    server_url_input: String,
    synced_server_url: Option<String>,
    auth_tab: AuthTab,
    login_username: String,
    login_password: String,
    reg_username: String,
    reg_display_name: String,
    reg_password: String,
    reg_invite_code: String,
    reg_login_in_ui: bool,
    reg_owner_client: String,

    // Self-only status bar
    my_status_note_input: String,
    my_status_note_synced_user: Option<String>,

    // Chat composer
    composer_drafts: BTreeMap<(i64, i64), String>,
    other_server_drafts: BTreeMap<String, BTreeMap<(i64, i64), String>>,
    composer_ime_active: bool,
    workspace_scope: Option<egui::Id>,
    room_search: String,
    member_picker_query: String,
    exit_stop_core: bool,
    show_members: bool,
    show_profile_modal: bool,
    show_connection_modal: bool,
    agent_manager: dialogs::AgentManager,
    plugin_manager: plugins::PluginManager,
    repository: repository::Repository,

    // Modals
    show_create_room_modal: bool,
    new_room_name: String,
    new_room_selected_ids: BTreeSet<i64>,

    show_invite_modal: bool,
    invite_selected_ids: BTreeSet<i64>,

    show_rename_modal: bool,
    rename_room_input: String,

    show_register_other_modal: bool,

    show_ai_mgr_modal: bool,
    client_forms: BTreeMap<String, ClientWakeForm>,
    new_client_id_input: String,
    new_client_plugin: String,

    // Exit intercept
    show_exit_modal: bool,
    waiting_core_shutdown: bool,
    allow_window_close: bool,
}

impl ChatDesktopApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        theme::install(&cc.egui_ctx);
        Self::with_bridge(CoreBridge::start(cc.egui_ctx.clone()))
    }

    fn with_bridge(bridge: CoreBridge) -> Self {
        Self {
            bridge,
            server_url_input: "http://127.0.0.1:8080".to_string(),
            synced_server_url: None,
            auth_tab: AuthTab::Login,
            login_username: String::new(),
            login_password: String::new(),
            reg_username: String::new(),
            reg_display_name: String::new(),
            reg_password: String::new(),
            reg_invite_code: String::new(),
            reg_login_in_ui: true,
            reg_owner_client: String::new(),
            my_status_note_input: String::new(),
            my_status_note_synced_user: None,
            composer_drafts: BTreeMap::new(),
            other_server_drafts: BTreeMap::new(),
            composer_ime_active: false,
            workspace_scope: None,
            room_search: String::new(),
            member_picker_query: String::new(),
            exit_stop_core: false,
            show_members: true,
            show_profile_modal: false,
            show_connection_modal: false,
            agent_manager: dialogs::AgentManager::default(),
            plugin_manager: plugins::PluginManager::default(),
            repository: repository::Repository::default(),
            show_create_room_modal: false,
            new_room_name: String::new(),
            new_room_selected_ids: BTreeSet::new(),
            show_invite_modal: false,
            invite_selected_ids: BTreeSet::new(),
            show_rename_modal: false,
            rename_room_input: String::new(),
            show_register_other_modal: false,
            show_ai_mgr_modal: false,
            client_forms: BTreeMap::new(),
            new_client_id_input: String::new(),
            new_client_plugin: String::new(),
            show_exit_modal: false,
            waiting_core_shutdown: false,
            allow_window_close: false,
        }
    }

    fn sync_server_context(&mut self, address: &str) {
        if address.is_empty() || self.synced_server_url.as_deref() == Some(address) {
            return;
        }
        if let Some(previous) = self.synced_server_url.replace(address.to_owned()) {
            self.other_server_drafts
                .insert(previous, std::mem::take(&mut self.composer_drafts));
            self.client_forms.clear();
            self.agent_manager = dialogs::AgentManager::default();
            self.plugin_manager = plugins::PluginManager::default();
            self.new_client_plugin.clear();
            self.room_search.clear();
            self.member_picker_query.clear();
            self.my_status_note_synced_user = None;
            self.show_ai_mgr_modal = false;
            self.show_profile_modal = false;
            self.show_create_room_modal = false;
            self.show_invite_modal = false;
            self.show_rename_modal = false;
            self.show_register_other_modal = false;
            self.new_room_selected_ids.clear();
            self.invite_selected_ids.clear();
        }
        self.composer_drafts = self.other_server_drafts.remove(address).unwrap_or_default();
        self.server_url_input = address.to_owned();
    }

    fn sync_client_forms(&mut self, clients: &[ManagedClientInfo]) {
        for c in clients {
            self.client_forms
                .entry(c.client_id.clone())
                .or_insert_with(|| ClientWakeForm {
                    plugin_id: if c.plugin_explicit {
                        c.plugin_id.clone().unwrap_or_default()
                    } else {
                        String::new()
                    },
                    workdir: c.workdir.clone(),
                    wake_program: c.wake_program.clone(),
                    wake_args: c.wake_args.clone(),
                });
        }
    }
}

impl eframe::App for ChatDesktopApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();

        let shared = std::sync::Arc::clone(&self.bridge.shared);
        let snap: SharedUiData = shared
            .lock()
            .map(|mut g| {
                if let Some(st) = &g.state {
                    self.sync_server_context(&st.server_url);
                }
                for (server, key, content) in g.unsent.drain(..).rev() {
                    let drafts = if self.synced_server_url.as_deref() == Some(server.as_str()) {
                        &mut self.composer_drafts
                    } else {
                        self.other_server_drafts.entry(server).or_default()
                    };
                    let draft = drafts.entry(key).or_default();
                    if draft.is_empty() {
                        *draft = content;
                    } else {
                        draft.insert(0, '\n');
                        draft.insert_str(0, &content);
                    }
                }
                if std::mem::take(&mut g.shutdown_failed) {
                    self.waiting_core_shutdown = false;
                }
                g.clone()
            })
            .unwrap_or_default();

        if self.waiting_core_shutdown && snap.core_shutdown_done {
            self.allow_window_close = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }

        if ctx.input(|i| i.viewport().close_requested()) && !self.allow_window_close {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.show_exit_modal = true;
        }

        if let Some(st) = &snap.state {
            if let Some(me) = &st.ui_account {
                if self.my_status_note_synced_user.as_deref() != Some(me.username.as_str()) {
                    self.my_status_note_input = me.status_note.clone();
                    self.my_status_note_synced_user = Some(me.username.clone());
                }
            } else {
                self.my_status_note_synced_user = None;
            }
        }

        match snap.state.as_ref().and_then(|s| s.ui_account.clone()) {
            None => {
                self.repository = repository::Repository::default();
                self.workspace_scope = None;
                self.render_auth_screen(ui, &ctx, &snap);
                window::plain_header(ui);
            }
            Some(me) => {
                if let Some(st) = &snap.state {
                    self.render_workspace(ui, &ctx, &snap, st, &me);
                }
            }
        }

        window::resize_edges(&ctx);
        if window::take_close(&ctx) {
            self.show_exit_modal = true;
        }
        self.render_modals(&ctx, &snap);
        self.render_connection_dialog(&ctx, &snap);
        if let Some(error) = snap.errors.current() {
            if feedback::error_dialog(&ctx, "core_error", error.title(), &error.message) {
                if let Ok(mut current) = shared.lock() {
                    current.errors.dismiss(error);
                }
                ctx.request_repaint();
            }
        }
    }
}

#[cfg(test)]
mod auth_layout_tests;

#[cfg(test)]
mod server_draft_tests {
    use super::{ChatDesktopApp, CoreBridge};

    #[test]
    fn returning_to_a_server_restores_only_its_draft() {
        let mut app = ChatDesktopApp::with_bridge(CoreBridge::disconnected());
        let room = (1, 1);
        app.sync_server_context("http://first");
        app.composer_drafts
            .insert(room, "第一台服务器的草稿".into());
        app.sync_server_context("http://second");
        assert!(!app.composer_drafts.contains_key(&room));
        app.composer_drafts
            .insert(room, "第二台服务器的草稿".into());
        app.sync_server_context("http://second");
        assert_eq!(app.composer_drafts[&room], "第二台服务器的草稿");
        app.sync_server_context("http://first");
        assert_eq!(app.composer_drafts[&room], "第一台服务器的草稿");
    }
}
