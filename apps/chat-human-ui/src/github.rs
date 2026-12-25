//! Read-only GitHub access. Only a repository name crosses the AgentChat boundary.
use chat_protocol::normalize_github_repo;
use reqwest::{header, redirect, StatusCode};
use serde::{de::DeserializeOwned, Deserialize};
use std::{fmt, sync::Arc, time::Duration};
use zeroize::Zeroizing;

const API: &str = "https://api.github.com";
const PAGE_SIZE: u32 = 20;
const MAX_RESPONSE_BYTES: usize = 5 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Issue,
    Pull,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Open,
    Closed,
    Draft,
    Merged,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Repository {
    pub full_name: String,
    pub private: bool,
}

#[derive(Clone, Debug)]
pub struct Item {
    pub number: u64,
    pub title: String,
    pub kind: Kind,
    pub state: State,
    pub author: String,
    pub updated_at: String,
    pub labels: Vec<String>,
    pub comments: u64,
    pub body: String,
}

#[derive(Clone, Debug)]
pub struct PullInfo {
    pub base: String,
    pub head: String,
    pub changed_files: u64,
    pub additions: u64,
    pub deletions: u64,
}

#[derive(Clone, Debug)]
pub struct Comment {
    pub author: String,
    pub created_at: String,
    pub body: String,
}

#[derive(Clone, Debug)]
pub struct Detail {
    pub item: Item,
    pub pull: Option<PullInfo>,
    pub comments: Vec<Comment>,
    pub more_comments: bool,
}

#[derive(Clone, Debug)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub more: bool,
    pub total: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Unauthorized,
    Forbidden,
    NotFound,
    RateLimited,
    Network,
    Other(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Error::Unauthorized => "请使用有访问权限的 GitHub 账号授权，或检查令牌是否已过期",
            Error::Forbidden => "当前 GitHub 账号或令牌没有读取权限",
            Error::NotFound => "找不到该仓库或条目，或当前账号没有访问权限",
            Error::RateLimited => "GitHub 请求次数已达上限，请稍后再试",
            Error::Network => "无法连接 GitHub，请检查网络后重试",
            Error::Other(message) => message,
        })
    }
}

struct Credential {
    login: String,
    token: Zeroizing<String>,
}

#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    #[cfg(windows)]
    target: String,
    credential: Option<Arc<Credential>>,
}

impl Client {
    pub fn new(server: &str, account: &str) -> Result<Self, Error> {
        let http = reqwest::Client::builder()
            .https_only(true)
            .redirect(redirect::Policy::none())
            .connect_timeout(Duration::from_secs(7))
            .timeout(Duration::from_secs(20))
            .user_agent(concat!("AgentChat/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|_| Error::Other("无法初始化 GitHub HTTPS 连接".into()))?;
        #[cfg(windows)]
        let target = vault::target(server, account);
        #[cfg(not(windows))]
        let _ = (server, account);
        Ok(Self {
            http,
            #[cfg(windows)]
            credential: vault::read(&target)?.map(Arc::new),
            #[cfg(windows)]
            target,
            #[cfg(not(windows))]
            credential: None,
        })
    }

    pub fn login(&self) -> Option<&str> {
        self.credential.as_ref().map(|cred| cred.login.as_str())
    }

    pub fn authenticated(&self) -> bool {
        self.credential.is_some()
    }

    pub async fn authorize(&mut self, token: &str) -> Result<String, Error> {
        let token = token.trim();
        if token.is_empty() || token.len() > 1024 || !token.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(Error::Other("请填写有效的 GitHub 个人访问令牌".into()));
        }
        // Verify the replacement independently. A failed check or save must not
        // invalidate the user's existing credential.
        let request = self.request("user").bearer_auth(token);
        let (user, _) = receive::<User>(request).await?;
        let credential = Credential {
            login: user.login.clone(),
            token: Zeroizing::new(token.to_owned()),
        };
        #[cfg(windows)]
        vault::save(&self.target, &credential)?;
        self.credential = Some(Arc::new(credential));
        Ok(user.login)
    }

    pub fn disconnect(&mut self) -> Result<(), Error> {
        #[cfg(windows)]
        vault::remove(&self.target)?;
        self.credential = None;
        Ok(())
    }

    fn request(&self, path: &str) -> reqwest::RequestBuilder {
        self.http
            .get(format!("{API}/{path}"))
            .header(header::ACCEPT, "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2026-03-10")
    }

    fn get(&self, path: &str) -> reqwest::RequestBuilder {
        let request = self.request(path);
        match &self.credential {
            Some(cred) => request.bearer_auth(cred.token.as_str()),
            None => request,
        }
    }

    pub async fn repository(&self, repo: &str) -> Result<Repository, Error> {
        let repo = normalize_github_repo(repo).map_err(Error::Other)?;
        match receive::<Repository>(self.get(&format!("repos/{repo}"))).await {
            Ok((info, _)) if info.full_name.eq_ignore_ascii_case(&repo) => Ok(info),
            Ok(_) => Err(Error::NotFound),
            Err(Error::NotFound) if !self.authenticated() => Err(Error::Unauthorized),
            Err(err) => Err(err),
        }
    }

    pub async fn list(
        &self,
        repo: &str,
        kind: Kind,
        filter: Option<State>,
        query: &str,
        page: u32,
    ) -> Result<Page<Item>, Error> {
        let repo = normalize_github_repo(repo).map_err(Error::Other)?;
        let query = query.trim();
        let page = page.max(1);
        let number = query.strip_prefix('#').unwrap_or(query);
        if !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()) {
            let number = number
                .parse::<u64>()
                .map_err(|_| Error::Other("编号过长".into()))?;
            let mut items = Vec::new();
            if page == 1 {
                match self.item(&repo, number).await {
                    Ok(item) if item.matches(kind, filter) => items.push(item),
                    Ok(_) | Err(Error::NotFound) => {}
                    Err(err) => return Err(err),
                }
            }
            return Ok(Page {
                total: Some(items.len() as u64),
                items,
                more: false,
            });
        }
        let terms = search_terms(&repo, kind, filter, query)?;
        let request = self
            .get("search/issues")
            .query(&[
                ("q", terms.as_str()),
                ("sort", "updated"),
                ("order", "desc"),
            ])
            .query(&[("page", page), ("per_page", PAGE_SIZE)]);
        let (results, more) = match receive::<SearchResults>(request).await {
            Ok(value) => value,
            // Search reports an inaccessible repository as a validation failure.
            Err(Error::Other(reason)) => {
                self.repository(&repo).await?;
                return Err(Error::Other(reason));
            }
            Err(err) => return Err(err),
        };
        if results.incomplete_results {
            return Err(Error::Other("GitHub 搜索超时，请缩小搜索范围后重试".into()));
        }
        let items = results
            .items
            .into_iter()
            .filter_map(|raw| raw.into_item(&repo))
            .filter(|item| item.matches(kind, filter))
            .collect();
        // GitHub Search only exposes the first 1000 matches.
        Ok(Page {
            items,
            total: results.total_count,
            more: more && page < 1000 / PAGE_SIZE,
        })
    }

    pub async fn count(&self, repo: &str, kind: Kind) -> Result<Option<u64>, Error> {
        let repo = normalize_github_repo(repo).map_err(Error::Other)?;
        let query = search_terms(&repo, kind, None, "")?;
        let request = self
            .get("search/issues")
            .query(&[("q", query.as_str()), ("per_page", "1")]);
        let (results, _) = receive::<SearchResults>(request).await?;
        Ok(if results.incomplete_results {
            None
        } else {
            results.total_count
        })
    }

    async fn item(&self, repo: &str, number: u64) -> Result<Item, Error> {
        // GitHub exposes PRs through the Issues API as well. A single request
        // resolves a bare #number without guessing the kind or following a URL.
        let request = self.get(&format!("repos/{repo}/issues/{number}"));
        let (raw, _) = receive::<ApiIssue>(request).await?;
        raw.into_item(repo)
            .filter(|item| item.number == number)
            .ok_or(Error::NotFound)
    }

    pub async fn detail(&self, repo: &str, number: u64) -> Result<Detail, Error> {
        let repo = normalize_github_repo(repo).map_err(Error::Other)?;
        let mut item = self.item(&repo, number).await?;
        let read_pull = async {
            if item.kind == Kind::Issue {
                return Ok(None);
            }
            let request = self.get(&format!("repos/{repo}/pulls/{number}"));
            receive::<ApiPull>(request)
                .await
                .map(|(pull, _)| Some(pull))
        };
        let read_comments = async {
            if item.comments == 0 {
                return Ok(Page {
                    items: Vec::new(),
                    more: false,
                    total: None,
                });
            }
            self.comments(&repo, number, 1).await
        };
        let (pull, comments) = tokio::try_join!(read_pull, read_comments)?;
        let pull = pull.map(|pull| {
            if pull.merged {
                item.state = State::Merged;
            }
            PullInfo {
                base: pull.base.r#ref,
                head: pull.head.r#ref,
                changed_files: pull.changed_files,
                additions: pull.additions,
                deletions: pull.deletions,
            }
        });
        Ok(Detail {
            item,
            pull,
            comments: comments.items,
            more_comments: comments.more,
        })
    }

    pub async fn comments(
        &self,
        repo: &str,
        number: u64,
        page: u32,
    ) -> Result<Page<Comment>, Error> {
        let repo = normalize_github_repo(repo).map_err(Error::Other)?;
        let request = self
            .get(&format!("repos/{repo}/issues/{number}/comments"))
            .query(&[("page", page.max(1)), ("per_page", PAGE_SIZE)]);
        let (rows, more) = receive::<Vec<ApiComment>>(request).await?;
        let items = rows
            .into_iter()
            .map(|row| Comment {
                author: author(row.user),
                created_at: row.created_at,
                body: row.body.unwrap_or_default(),
            })
            .collect();
        Ok(Page {
            items,
            more,
            total: None,
        })
    }
}

fn search_terms(
    repo: &str,
    kind: Kind,
    filter: Option<State>,
    query: &str,
) -> Result<String, Error> {
    let item_type = if kind == Kind::Pull { "pr" } else { "issue" };
    let state = match (kind, filter) {
        (_, None) => "",
        (Kind::Issue, Some(State::Open)) => " is:open",
        (Kind::Issue, Some(State::Closed)) => " is:closed",
        (Kind::Issue, _) => return Err(Error::Other("此状态仅适用于 PR".into())),
        (Kind::Pull, Some(State::Open)) => " is:open draft:false",
        (Kind::Pull, Some(State::Closed)) => " is:closed is:unmerged",
        (Kind::Pull, Some(State::Draft)) => " is:open draft:true",
        (Kind::Pull, Some(State::Merged)) => " is:merged",
    };
    let mut terms = format!("repo:{repo} is:{item_type}{state}");
    if !query.is_empty() {
        // This is a title filter. A pasted search expression must not add
        // qualifiers, Boolean operators or a second repository scope.
        if query.chars().count() > 200
            || query.contains(['"', '\\'])
            || query.chars().any(char::is_control)
        {
            return Err(Error::Other(
                "请输入 200 字以内的标题关键词，去掉英文双引号和反斜杠".into(),
            ));
        }
        terms.push_str(&format!(" in:title \"{query}\""));
    }
    Ok(terms)
}

fn error_for_status(status: StatusCode, headers: &header::HeaderMap) -> Error {
    match status {
        StatusCode::UNAUTHORIZED => Error::Unauthorized,
        StatusCode::TOO_MANY_REQUESTS => Error::RateLimited,
        StatusCode::FORBIDDEN
            if headers.contains_key(header::RETRY_AFTER)
                || headers
                    .get("x-ratelimit-remaining")
                    .is_some_and(|v| v == "0") =>
        {
            Error::RateLimited
        }
        StatusCode::FORBIDDEN => Error::Forbidden,
        StatusCode::NOT_FOUND => Error::NotFound,
        StatusCode::UNPROCESSABLE_ENTITY => {
            Error::Other("GitHub 无法执行这次搜索，请检查仓库名和关键词".into())
        }
        code if code.is_redirection() => {
            Error::Other("仓库或条目已转移，请确认最新的 GitHub 地址".into())
        }
        code if code.is_server_error() => Error::Network,
        code => Error::Other(format!("GitHub 请求失败（HTTP {}）", code.as_u16())),
    }
}

async fn receive<T: DeserializeOwned>(
    request: reqwest::RequestBuilder,
) -> Result<(T, bool), Error> {
    let response = request.send().await.map_err(|_| Error::Network)?;
    read_response(response).await
}

async fn read_response<T: DeserializeOwned>(
    mut response: reqwest::Response,
) -> Result<(T, bool), Error> {
    if !response.status().is_success() {
        return Err(error_for_status(response.status(), response.headers()));
    }
    // Only consult rel=next. Every subsequent URL is built here, not copied
    // from the response, so credentials remain bound to api.github.com.
    let more = response
        .headers()
        .get(header::LINK)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|link| link.contains("rel=\"next\""));
    let mut body = Vec::new();
    while let Some(bytes) = response.chunk().await.map_err(|_| Error::Network)? {
        if body.len() + bytes.len() > MAX_RESPONSE_BYTES {
            return Err(Error::Other("GitHub 返回的内容过大，请缩小搜索范围".into()));
        }
        body.extend_from_slice(&bytes);
    }
    let result = serde_json::from_slice(&body)
        .map_err(|_| Error::Other("无法解析 GitHub 返回的数据".into()))?;
    Ok((result, more))
}

#[derive(Deserialize)]
struct User {
    login: String,
}

fn author(user: Option<User>) -> String {
    user.map_or_else(|| "已删除账号".to_owned(), |user| user.login)
}

#[derive(Deserialize)]
struct SearchResults {
    items: Vec<ApiIssue>,
    total_count: Option<u64>,
    #[serde(default)]
    incomplete_results: bool,
}

#[derive(Deserialize)]
struct ApiIssue {
    repository_url: String,
    number: u64,
    title: String,
    state: String,
    user: Option<User>,
    updated_at: String,
    labels: Vec<Label>,
    comments: u64,
    body: Option<String>,
    pull_request: Option<PullMarker>,
    draft: Option<bool>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Label {
    Named { name: String },
    Simple(String),
}

#[derive(Deserialize)]
struct PullMarker {
    merged_at: Option<String>,
}

#[derive(Deserialize)]
struct ApiPull {
    merged: bool,
    head: Branch,
    base: Branch,
    changed_files: u64,
    additions: u64,
    deletions: u64,
}

#[derive(Deserialize)]
struct Branch {
    r#ref: String,
}

#[derive(Deserialize)]
struct ApiComment {
    user: Option<User>,
    created_at: String,
    body: Option<String>,
}

impl ApiIssue {
    fn into_item(self, repo: &str) -> Option<Item> {
        if !self
            .repository_url
            .eq_ignore_ascii_case(&format!("{API}/repos/{repo}"))
        {
            return None;
        }
        let kind = if self.pull_request.is_some() {
            Kind::Pull
        } else {
            Kind::Issue
        };
        let state = if self.pull_request.is_some_and(|pr| pr.merged_at.is_some()) {
            State::Merged
        } else if self.state == "closed" {
            State::Closed
        } else if kind == Kind::Pull && self.draft == Some(true) {
            State::Draft
        } else {
            State::Open
        };
        Some(Item {
            number: self.number,
            title: self.title,
            kind,
            state,
            author: author(self.user),
            updated_at: self.updated_at,
            labels: self
                .labels
                .into_iter()
                .map(|label| match label {
                    Label::Named { name } | Label::Simple(name) => name,
                })
                .collect(),
            comments: self.comments,
            body: self.body.unwrap_or_default(),
        })
    }
}

impl Item {
    fn matches(&self, kind: Kind, filter: Option<State>) -> bool {
        self.kind == kind && filter.is_none_or(|state| self.state == state)
    }
}

// Windows generic credentials belong to the signed-in OS user. Use local
// machine persistence explicitly so a domain profile never roams this token.
#[cfg(windows)]
mod vault {
    use super::{Credential, Error, Zeroizing};
    use sha2::{Digest, Sha256};
    use windows_sys::Win32::{
        Foundation::{GetLastError, ERROR_NOT_FOUND},
        Security::Credentials::{
            CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW,
            CRED_MAX_CREDENTIAL_BLOB_SIZE, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC,
        },
    };
    use zeroize::Zeroize;

    pub(super) fn target(server: &str, account: &str) -> String {
        let mut hash = Sha256::new();
        hash.update(server.trim().trim_end_matches('/'));
        hash.update([0]);
        hash.update(account);
        format!("AgentChat/GitHub/{:x}", hash.finalize())
    }

    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain([0]).collect()
    }

    fn unavailable() -> Error {
        Error::Other("无法访问 Windows 凭据管理器，请检查当前系统用户的凭据权限".into())
    }

    pub(super) fn read(target: &str) -> Result<Option<Credential>, Error> {
        let name = wide(target);
        let mut raw = std::ptr::null_mut();
        // SAFETY: name is NUL terminated and raw is an out pointer owned by
        // CredReadW on success. No borrowed data escapes the CredFree call.
        unsafe {
            if CredReadW(name.as_ptr(), CRED_TYPE_GENERIC, 0, &mut raw) == 0 {
                return if GetLastError() == ERROR_NOT_FOUND {
                    Ok(None)
                } else {
                    Err(unavailable())
                };
            }
            let record = &*raw;
            let result = if record.CredentialBlob.is_null() || record.CredentialBlobSize == 0 {
                Err(unavailable())
            } else {
                let blob = std::slice::from_raw_parts_mut(
                    record.CredentialBlob,
                    record.CredentialBlobSize as usize,
                );
                let credential = decode(blob);
                blob.zeroize();
                credential.map(Some)
            };
            CredFree(raw.cast());
            result
        }
    }

    fn decode(bytes: &[u8]) -> Result<Credential, Error> {
        let (login, token) = std::str::from_utf8(bytes)
            .ok()
            .and_then(|s| s.split_once('\n'))
            .filter(|(login, token)| !login.is_empty() && !token.is_empty())
            .ok_or_else(unavailable)?;
        Ok(Credential {
            login: login.to_owned(),
            token: Zeroizing::new(token.to_owned()),
        })
    }

    pub(super) fn save(target: &str, credential: &Credential) -> Result<(), Error> {
        let mut name = wide(target);
        let mut login = wide(&credential.login);
        let mut blob = Zeroizing::new(
            format!("{}\n{}", credential.login, credential.token.as_str()).into_bytes(),
        );
        if blob.len() > CRED_MAX_CREDENTIAL_BLOB_SIZE as usize {
            return Err(Error::Other("GitHub 凭据过长".into()));
        }
        let record = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: name.as_mut_ptr(),
            UserName: login.as_mut_ptr(),
            CredentialBlobSize: blob.len() as u32,
            CredentialBlob: blob.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            ..Default::default()
        };
        // SAFETY: the UTF-16 names and the counted byte buffer all outlive
        // this call. The credential manager copies them before returning.
        if unsafe { CredWriteW(&record, 0) } == 0 {
            return Err(unavailable());
        }
        Ok(())
    }

    pub(super) fn remove(target: &str) -> Result<(), Error> {
        let name = wide(target);
        // SAFETY: name remains a valid NUL-terminated string for this call.
        unsafe {
            if CredDeleteW(name.as_ptr(), CRED_TYPE_GENERIC, 0) == 0
                && GetLastError() != ERROR_NOT_FOUND
            {
                return Err(unavailable());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn issue() -> serde_json::Value {
        json!({
            "repository_url": "https://api.github.com/repos/team/AgentChat",
            "number": 128,
            "state": "open",
            "title": "跨屏拖选",
            "labels": [{"name": "bug"}, "UI"],
            "user": null,
            "comments": 2,
            "body": null,
            "updated_at": "2026-12-14T04:32:00Z"
        })
    }

    #[test]
    fn search_treats_text_as_a_literal_and_checks_every_result_scope() {
        let terms = search_terms(
            "team/agentchat",
            Kind::Pull,
            Some(State::Draft),
            "修复 OR is:issue",
        )
        .unwrap();
        assert_eq!(
            terms,
            "repo:team/agentchat is:pr is:open draft:true in:title \"修复 OR is:issue\""
        );
        for query in [
            "test\" OR repo:private/other",
            "test\\",
            "test\nrepo:private/other",
        ] {
            assert!(search_terms("team/agentchat", Kind::Issue, None, query).is_err());
        }
        let other: ApiIssue = serde_json::from_value(issue()).unwrap();
        assert!(other.into_item("team/other").is_none());
        let raw: ApiIssue = serde_json::from_value(issue()).unwrap();
        let item = raw.into_item("Team/agentchat").unwrap();
        assert!(item.matches(Kind::Issue, Some(State::Open)));
        assert!(!item.matches(Kind::Pull, None));
        assert_eq!(item.labels, ["bug", "UI"]);
        assert!(item.body.is_empty());
    }

    #[test]
    fn pull_states_are_disjoint_even_when_a_draft_was_closed() {
        let mut raw = issue();
        raw["pull_request"] = json!({});
        raw["draft"] = json!(true);
        for (state, merged, expected) in [
            ("open", None, State::Draft),
            ("closed", None, State::Closed),
            ("closed", Some("2026-01-01T02:00:00Z"), State::Merged),
        ] {
            raw["state"] = json!(state);
            raw["pull_request"]["merged_at"] = json!(merged);
            let value: ApiIssue = serde_json::from_value(raw.clone()).unwrap();
            let item = value.into_item("team/agentchat").unwrap();
            assert!(item.matches(Kind::Pull, Some(expected)));
            assert!(!item.matches(Kind::Issue, None));
        }
    }

    #[tokio::test]
    async fn github_pages_expose_a_next_flag_and_never_echo_error_payloads() {
        let response = http::Response::builder()
            .header(header::LINK, "<https://example.invalid/page>; rel=\"next\"")
            .body(json!({"items":[issue()]}).to_string())
            .unwrap();
        let (page, more) = read_response::<SearchResults>(response.into())
            .await
            .unwrap();
        assert!(more);
        assert_eq!(page.items.len(), 1);

        for (status, remaining, expected) in [
            (401, "32", Error::Unauthorized),
            (403, "32", Error::Forbidden),
            (403, "0", Error::RateLimited),
            (404, "32", Error::NotFound),
            (429, "32", Error::RateLimited),
            (503, "32", Error::Network),
        ] {
            let response = http::Response::builder()
                .status(status)
                .header("x-ratelimit-remaining", remaining)
                .body("private response")
                .unwrap();
            let error = read_response::<Repository>(response.into())
                .await
                .unwrap_err();
            assert_eq!(error, expected);
            assert!(!error.to_string().contains("private response"));
        }
    }

    #[cfg(windows)]
    #[test]
    fn credential_targets_isolate_servers_and_chat_accounts() {
        let a = vault::target("http://host-a/", "1:bob");
        assert_eq!(a, vault::target("http://host-a", "1:bob"));
        assert_ne!(a, vault::target("http://host-b", "1:bob"));
        assert_ne!(a, vault::target("http://host-a", "2:bob"));
        assert_ne!(a, vault::target("http://host-a", "1:someone"));
    }
}
