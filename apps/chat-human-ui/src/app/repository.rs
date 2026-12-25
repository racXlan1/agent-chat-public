mod dialogs;
pub(super) mod links;
mod panel;
#[cfg(test)]
mod tests;

use super::{theme, AccountPublic, RoomSummary};
use crate::core_client::CoreBridge;
use crate::github::{Client, Comment, Detail, Error, Item, Kind, Page, State};
use egui::{Context, Ui};
use links::Reference;
use std::collections::VecDeque;
use tokio::sync::oneshot;
use zeroize::Zeroizing;

#[derive(Clone, PartialEq, Eq)]
struct User {
    server: String,
    account: i64,
    username: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dialog {
    Clear(i64),
    Bind,
    Unbind,
    Authorize,
}

enum Loaded {
    Items(u32, Page<Item>),
    Detail(Box<Detail>),
    Comments(u32, Page<Comment>),
    Checked(crate::github::Repository),
    Authorized(Client),
}

#[derive(Default)]
struct Overview {
    private: Option<bool>,
    totals: [Option<u64>; 2],
}

struct List {
    kind: Kind,
    filter: Option<State>,
    query: String,
    items: Vec<Item>,
    page: u32,
    total: Option<u64>,
    more: bool,
    search_after: Option<f64>,
}

impl Default for List {
    fn default() -> Self {
        Self {
            kind: Kind::Issue,
            filter: None,
            query: String::new(),
            items: Vec::new(),
            page: 0,
            total: None,
            more: false,
            search_after: None,
        }
    }
}

#[derive(Default)]
pub(super) struct Repository {
    user: Option<User>,
    room_id: i64,
    bound: Option<String>,
    pub(super) open: bool,
    dialog: Option<Dialog>,
    address: String,
    checked: Option<crate::github::Repository>,
    token: Zeroizing<String>,
    return_to_bind: bool,
    client: Option<Client>,
    pending: Option<oneshot::Receiver<Result<Loaded, Error>>>,
    // A dismissed failure still blocks automatic refetch until an explicit retry.
    error: Option<Error>,
    show_failure: bool,
    form_error: Option<String>,
    overview: Overview,
    summary_request: Option<oneshot::Receiver<Overview>>,
    requested_summary: bool,
    // Only items explicitly visited in this user/room scope are retained after navigation.
    recent: VecDeque<(Reference, Item)>,
    list: List,
    selected: Option<Reference>,
    related: Vec<Reference>,
    detail: Option<Box<Detail>>,
    comment_page: u32,
    quote: Option<String>,
}

impl Repository {
    pub(super) fn sync(&mut self, server: &str, me: &AccountPublic, room: Option<&RoomSummary>) {
        let user = User {
            server: server.to_owned(),
            account: me.id,
            username: me.username.clone(),
        };
        let room_id = room.map_or(0, |r| r.id);
        let repo = room.and_then(|r| r.github_repo.as_ref());
        let same_user = self.user.as_ref() == Some(&user);
        if !same_user || self.room_id != room_id || self.bound.as_ref() != repo {
            let open = same_user && self.room_id == room_id && self.open;
            let client = if same_user { self.client.take() } else { None };
            // Dropping the receiver also cancels any pending read for the old scope.
            *self = Self {
                user: Some(user),
                room_id,
                bound: repo.cloned(),
                open,
                client,
                ..Self::default()
            };
        }
        self.poll();
    }

    fn poll(&mut self) {
        if let Some(rx) = &mut self.summary_request {
            match rx.try_recv() {
                Ok(summary) => {
                    self.overview.private = summary.private;
                    for (current, incoming) in self.overview.totals.iter_mut().zip(summary.totals) {
                        *current = current.or(incoming);
                    }
                    self.summary_request = None;
                }
                Err(oneshot::error::TryRecvError::Empty) => (),
                Err(_) => self.summary_request = None,
            }
        }
        let Some(rx) = &mut self.pending else {
            return;
        };
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(oneshot::error::TryRecvError::Empty) => return,
            Err(_) => Err(Error::Other("GitHub 请求已中断".into())),
        };
        self.pending = None;
        match result {
            Err(err) => self.failed(err),
            Ok(Loaded::Items(page, data)) => {
                self.list.items.extend(data.items);
                self.list.page = page;
                self.list.total = data.total;
                if self.list.query.trim().is_empty() && self.list.filter.is_none() {
                    self.overview.totals[usize::from(self.list.kind == Kind::Pull)] = data.total;
                }
                self.list.more = data.more;
            }
            Ok(Loaded::Detail(detail)) => {
                if let Some(target) = self.selected.clone() {
                    if detail.item.number != target.number {
                        return;
                    }
                    if self.is_bound(&target) && self.list.kind != detail.item.kind {
                        self.list = List {
                            kind: detail.item.kind,
                            ..List::default()
                        };
                    }
                    self.related = related_refs(&detail.item.body, &target);
                    self.recent
                        .retain(|(previous, _)| !same_ref(previous, &target));
                    self.recent.push_front((target, detail.item.clone()));
                    self.recent.truncate(24);
                }
                self.comment_page = 1;
                self.detail = Some(detail);
            }
            Ok(Loaded::Comments(page, data)) => {
                if let Some(detail) = self.detail.as_mut() {
                    self.comment_page = page;
                    detail.comments.extend(data.items);
                    detail.more_comments = data.more;
                }
            }
            Ok(Loaded::Checked(repo)) => self.checked = Some(repo),
            Ok(Loaded::Authorized(client)) => {
                self.client = Some(client);
                self.finish_dialog();
                self.reset_access();
            }
        }
    }

    fn failed(&mut self, err: Error) {
        if matches!(self.dialog, Some(Dialog::Bind | Dialog::Authorize)) {
            self.form_error = Some(err.to_string());
        } else {
            if matches!(
                err,
                Error::Unauthorized | Error::Forbidden | Error::NotFound
            ) {
                self.reset_access();
            }
            self.error = Some(err);
            self.show_failure = true;
        }
    }

    fn reset_access(&mut self) {
        self.recent.clear();
        self.clear_overview();
        self.refresh();
    }

    fn clear_overview(&mut self) {
        self.requested_summary = false;
        self.overview = Overview::default();
        self.summary_request = None;
    }

    fn is_bound(&self, target: &Reference) -> bool {
        self.bound
            .as_ref()
            .is_some_and(|repo| repo.eq_ignore_ascii_case(&target.repo))
    }

    pub(in crate::app) fn cached_item(&self, target: &Reference) -> Option<&Item> {
        if self.selected.as_ref().is_some_and(|s| same_ref(s, target)) {
            if let Some(detail) = &self.detail {
                return Some(&detail.item);
            }
        }
        if self.is_bound(target) {
            if let Some(item) = self
                .list
                .items
                .iter()
                .find(|item| item.number == target.number)
            {
                return Some(item);
            }
        }
        self.recent
            .iter()
            .find(|(r, _)| same_ref(r, target))
            .map(|(_, item)| item)
    }

    fn init_client(&mut self) -> Result<Client, Error> {
        if let Some(client) = &self.client {
            return Ok(client.clone());
        }
        let user = self.user.as_ref().expect("workspace user");
        let client = Client::new(&user.server, &format!("{}:{}", user.account, user.username))?;
        self.client = Some(client.clone());
        Ok(client)
    }

    fn request<F, Fut>(&mut self, ctx: &Context, bridge: &CoreBridge, run: F)
    where
        F: FnOnce(Client) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<Loaded, Error>> + Send + 'static,
    {
        self.form_error = None;
        if self.dialog.is_none() {
            self.error = None;
            self.show_failure = false;
        }
        let Some(worker) = &bridge.worker else {
            return;
        };
        let client = match self.init_client() {
            Ok(c) => c,
            Err(e) => {
                self.failed(e);
                return;
            }
        };
        let (mut tx, rx) = oneshot::channel();
        self.pending = Some(rx);
        let ctx = ctx.clone();
        worker.spawn(async move {
            tokio::select! {
                _ = tx.closed() => (),
                result = run(client) => {
                    let _ = tx.send(result);
                    ctx.request_repaint();
                }
            }
        });
    }

    fn fetch_list(&mut self, ctx: &Context, bridge: &CoreBridge) {
        let Some(repo) = self.bound.clone() else {
            return;
        };
        let List {
            kind, filter, page, ..
        } = self.list;
        let page = page + 1;
        let query = self.list.query.trim().to_owned();
        self.request(ctx, bridge, move |client| async move {
            client
                .list(&repo, kind, filter, &query, page)
                .await
                .map(|data| Loaded::Items(page, data))
        });
    }

    // Start only after the bound repo's list has successfully loaded. A missing
    // badge or lock should neither block reading the list nor trigger retries.
    fn fetch_overview(&mut self, ctx: &Context, bridge: &CoreBridge) {
        if self.requested_summary || self.list.page == 0 || self.dialog.is_some() {
            return;
        }
        let (Some(repo), Some(worker), Some(client)) =
            (self.bound.clone(), &bridge.worker, self.client.clone())
        else {
            return;
        };
        let [issues, pulls] = self.overview.totals;
        let (mut tx, rx) = oneshot::channel();
        self.requested_summary = true;
        self.summary_request = Some(rx);
        let ctx = ctx.clone();
        worker.spawn(async move {
            let count = |kind, known: Option<u64>| {
                let client = &client;
                let repo = &repo;
                async move {
                    if known.is_some() {
                        return known;
                    }
                    client.count(repo, kind).await.ok().flatten()
                }
            };
            let overview = async {
                tokio::join!(
                    client.repository(&repo),
                    count(Kind::Issue, issues),
                    count(Kind::Pull, pulls)
                )
            };
            tokio::select! {
                _ = tx.closed() => (),
                (info, issues, pulls) = overview => {
                    let _ = tx.send(Overview {
                        private: info.ok().map(|r| r.private),
                        totals: [issues, pulls],
                    });
                    ctx.request_repaint();
                }
            }
        });
    }

    fn fetch_detail(&mut self, ctx: &Context, bridge: &CoreBridge, target: Reference) {
        self.request(ctx, bridge, move |client| async move {
            let detail = client.detail(&target.repo, target.number).await?;
            Ok(Loaded::Detail(Box::new(detail)))
        });
    }

    fn fetch_comments(&mut self, ctx: &Context, bridge: &CoreBridge) {
        let Some(target) = self.selected.clone() else {
            return;
        };
        let page = self.comment_page + 1;
        self.request(ctx, bridge, move |client| async move {
            client
                .comments(&target.repo, target.number, page)
                .await
                .map(|data| Loaded::Comments(page, data))
        });
    }

    pub(super) fn view_list(&mut self) {
        self.open = true;
        self.pending = None;
        self.error = None;
        self.show_failure = false;
        self.selected = None;
        self.related.clear();
        self.detail = None;
    }

    pub(super) fn view_item(&mut self, reference: Reference) {
        self.view_list();
        self.selected = Some(reference);
    }

    pub(super) fn close(&mut self) {
        self.open = false;
        self.pending = None;
        if self.summary_request.take().is_some() {
            self.requested_summary = false;
        }
    }

    pub(in crate::app) fn has_dialog(&self) -> bool {
        self.dialog.is_some() || self.show_failure
    }

    pub(in crate::app) fn back_or_close(&mut self) {
        if self.selected.is_some() && self.bound.is_some() {
            self.view_list();
        } else {
            self.close();
        }
    }

    fn refresh(&mut self) {
        self.pending = None;
        self.error = None;
        self.show_failure = false;
        self.list.items.clear();
        self.list.page = 0;
        self.list.total = None;
        self.list.more = false;
        self.list.search_after = None;
        self.related.clear();
        self.detail = None;
    }

    pub(super) fn take_quote(&mut self) -> Option<String> {
        self.quote.take()
    }

    fn authorized(&self) -> bool {
        self.client.as_ref().is_some_and(Client::authenticated)
    }

    pub(super) fn menu(&mut self, ui: &mut Ui, owner: bool, through: i64) {
        ui.set_min_width(188.);
        ui.separator();
        if (self.bound.is_some() || !owner)
            && theme::menu_item(ui, theme::Icon::Github, "查看 GitHub 仓库").clicked()
        {
            self.view_list();
            ui.close();
        }
        self.settings(ui, owner);
        ui.separator();
        if ui
            .add_enabled_ui(through > 0, |ui| {
                theme::menu_item(ui, theme::Icon::Trash, "清空我的聊天记录")
            })
            .inner
            .clicked()
        {
            self.dialog = Some(Dialog::Clear(through));
            ui.close();
        }
    }

    fn settings(&mut self, ui: &mut Ui, owner: bool) {
        ui.set_min_width(188.);
        if owner {
            let text = if self.bound.is_some() {
                "更换仓库"
            } else {
                "绑定 GitHub 仓库"
            };
            let icon = if self.bound.is_some() {
                theme::Icon::Refresh
            } else {
                theme::Icon::Link
            };
            if theme::menu_item(ui, icon, text).clicked() {
                self.show_dialog(Dialog::Bind);
                ui.close();
            }
            if self.bound.is_some()
                && theme::menu_item(ui, theme::Icon::Unlink, "解除仓库绑定").clicked()
            {
                self.show_dialog(Dialog::Unbind);
                ui.close();
            }
        }
        if theme::menu_item(ui, theme::Icon::Shield, "我的 GitHub 授权").clicked() {
            self.show_dialog(Dialog::Authorize);
            ui.close();
        }
    }

    pub(in crate::app) fn manage_authorization(&mut self) {
        self.show_dialog(Dialog::Authorize);
    }

    fn show_dialog(&mut self, dialog: Dialog) {
        self.pending = None;
        self.show_failure = false;
        self.form_error = None;
        self.checked = None;
        self.return_to_bind = dialog == Dialog::Authorize && self.dialog == Some(Dialog::Bind);
        if !self.return_to_bind {
            self.address.clear();
        }
        self.token = Zeroizing::default();
        self.dialog = Some(dialog);
    }

    fn finish_dialog(&mut self) {
        self.form_error = None;
        self.token = Zeroizing::default();
        self.dialog = std::mem::take(&mut self.return_to_bind).then_some(Dialog::Bind);
    }
}

fn same_ref(a: &Reference, b: &Reference) -> bool {
    a.number == b.number && a.repo.eq_ignore_ascii_case(&b.repo)
}

// These references are mentions in the description, not server-confirmed
// GitHub relationships. Resolve only when clicked, and ignore code examples.
fn related_refs(body: &str, target: &Reference) -> Vec<Reference> {
    use pulldown_cmark::{Event, Parser, Tag, TagEnd};
    let mut related = Vec::new();
    let mut skip = false;
    for event in Parser::new(body) {
        let mut refs = Vec::new();
        match event {
            Event::Start(Tag::Link { dest_url, .. }) => {
                skip = true;
                if let Some(url) = links::from_url(&dest_url) {
                    refs.push((0..0, url));
                }
            }
            Event::Start(Tag::CodeBlock(_)) => skip = true,
            Event::End(TagEnd::CodeBlock | TagEnd::Link) => skip = false,
            Event::Text(text) if !skip => links::append(
                &mut Default::default(),
                &mut refs,
                &text,
                Default::default(),
                Some(&target.repo),
                egui::Color32::WHITE,
            ),
            _ => continue,
        }
        for (_, entry) in refs {
            if !same_ref(target, &entry) && !related.iter().any(|r| same_ref(r, &entry)) {
                related.push(entry);
                if related.len() == 3 {
                    return related;
                }
            }
        }
    }
    related
}
