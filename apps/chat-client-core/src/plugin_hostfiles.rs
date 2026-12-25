//! Optional host integration writes. Receipts contain only the entry we created and
//! the hash of our skill, never a copy of the host's other configuration or secrets.
use crate::config::generate_local_secret;
use crate::plugins::{valid_relative_asset, Plugin};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

#[derive(Default, Serialize, Deserialize)]
struct Receipt {
    mcp: Option<McpWrite>,
    skill: Option<SkillWrite>,
}

#[derive(Serialize, Deserialize)]
struct McpWrite {
    file: String,
    key: String,
    entry: BTreeMap<String, String>,
    created_file: bool,
    created_group: bool,
}

#[derive(Serialize, Deserialize)]
struct SkillWrite {
    file: String,
    digest: String,
}

pub(crate) fn apply(
    data_dir: &Path,
    p: &Plugin,
    local_bind: &str,
    install: bool,
    mcp: bool,
    skill: bool,
) -> Result<(), String> {
    if !mcp && !skill {
        return Ok(());
    }
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .ok_or("无法确定宿主配置目录")?;
    let home = PathBuf::from(home);
    edit(&home, data_dir, p, local_bind, install, mcp, skill)
}

fn edit(
    home: &Path,
    data_dir: &Path,
    p: &Plugin,
    bind: &str,
    install: bool,
    mcp: bool,
    skill: bool,
) -> Result<(), String> {
    let home = home.canonicalize().map_err(|e| e.to_string())?;
    let receipt_file = data_dir
        .join("plugin-hostfiles")
        .join(format!("{}.json", p.id));
    let mut plan = FilePlan::default();
    let old = plan.content(&receipt_file)?;
    let mut receipt: Receipt = match old.as_deref() {
        Some(bytes) => serde_json::from_slice(bytes).map_err(|_| "无法解析插件外部写入记录")?,
        None => Receipt::default(),
    };

    if mcp {
        let mut wanted = None;
        if let Some(target) = p.mcp.as_ref().filter(|_| install) {
            let addr: SocketAddr = bind.parse().map_err(|_| "Core 绑定地址无效")?;
            let client = if target.client.is_empty() {
                &p.id
            } else {
                &target.client
            };
            if !client
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
            {
                return Err("MCP 客户端 ID 无效".into());
            }
            let host = if addr.ip().is_loopback() {
                addr.to_string()
            } else {
                format!("127.0.0.1:{}", addr.port())
            };
            let field = target.url_field.as_deref().unwrap_or("url");
            if !matches!(field, "serverUrl" | "url") {
                return Err("MCP 地址字段无效".into());
            }
            let mut entry = BTreeMap::from([(
                field.to_owned(),
                format!("http://{host}/mcp?client={client}"),
            )]);
            if target.http_type {
                entry.insert("type".into(), "http".into());
            }
            wanted = Some(McpWrite {
                file: target.file.clone(),
                key: target.key.clone(),
                entry,
                created_file: false,
                created_group: false,
            });
        }
        if let Some(prev) = receipt.mcp.take() {
            let (path, group, name) = mcp_location(&home, &prev)?;
            let (original, mut doc) = Document::load(&plan, &path)?;
            if doc.has(group, name, &prev.entry)? == EntryState::Identical {
                if wanted.as_ref().is_some_and(|w| {
                    w.file == prev.file && w.key == prev.key && w.entry == prev.entry
                }) {
                    receipt.mcp = Some(prev);
                    wanted = None;
                } else {
                    doc.remove(group, name, prev.created_group);
                    let mut next = Some(doc.bytes()?);
                    if prev.created_file && doc.empty() {
                        next = None;
                    }
                    plan.stage(path, original, next);
                }
            }
            // When the user has edited a previously owned entry, leave it intact.
        }
        if let Some(mut write) = wanted {
            let (path, group, name) = mcp_location(&home, &write)?;
            let (original, mut doc) = Document::load(&plan, &path)?;
            match doc.has(group, name, &write.entry)? {
                EntryState::Different => {
                    return Err(
                        "宿主已存在不同的同名 MCP 项，未覆盖，请保留该项或关闭自动写入".into(),
                    )
                }
                EntryState::Identical => {} // A pre-existing user's entry never becomes ours.
                EntryState::Missing => {
                    // Older clients used an underscore; keep a user's existing connection
                    // instead of adding a second server that routes to the same AgentChat Core.
                    let alias = if name == "agent-chat" {
                        "agent_chat"
                    } else {
                        "agent-chat"
                    };
                    if doc.has(group, alias, &write.entry)? != EntryState::Missing {
                        return Err(format!(
                            "宿主已配置 {group}.{alias}，请保留此配置或关闭自动写入"
                        ));
                    }
                    let created_group = doc.add(group, name, &write.entry)?;
                    write.created_file = original.is_none();
                    write.created_group = created_group;
                    plan.stage(path, original, Some(doc.bytes()?));
                    receipt.mcp = Some(write);
                }
            }
        }
    }
    if skill {
        let wanted = p
            .skill
            .as_ref()
            .filter(|_| install)
            .map(|s| s.file.as_str());
        if let Some(prev) = receipt.skill.take() {
            let path = skill_location(&home, &prev.file)?;
            let original = plan.content(&path)?;
            if original
                .as_deref()
                .is_some_and(|b| digest(b) == prev.digest)
            {
                plan.stage(path, original, None);
            }
        }
        if let Some(dest) = wanted {
            let path = skill_location(&home, dest)?;
            let bytes = crate::plugins::approved_skill(&data_dir.join("plugins").join(&p.id), p)?;
            let original = plan.content(&path)?;
            match original.as_deref() {
                Some(old) if old == bytes => {}
                Some(_) => {
                    return Err("宿主已有不同的群聊技能，已保留；可关闭自动复制 Skill".into())
                }
                None => {
                    receipt.skill = Some(SkillWrite {
                        file: dest.to_owned(),
                        digest: digest(&bytes),
                    });
                    plan.stage(path, original, Some(bytes));
                }
            }
        }
    }
    let next = if receipt.mcp.is_some() || receipt.skill.is_some() {
        Some(serde_json::to_vec_pretty(&receipt).map_err(|e| e.to_string())?)
    } else {
        None
    };
    plan.stage(receipt_file, old, next);
    plan.commit()
}

fn digest(data: &[u8]) -> String {
    use sha2::Digest;
    format!("{:x}", sha2::Sha256::digest(data))
}

fn home_path(home: &Path, raw: &str) -> Result<PathBuf, String> {
    let relative = raw.strip_prefix("~/").ok_or("宿主写入仅支持 ~/ 下的配置")?;
    if !relative.starts_with('.') || !valid_relative_asset(relative) {
        return Err("宿主配置路径无效".into());
    }
    let mut dest = home.to_owned();
    for part in relative.split('/') {
        dest.push(part);
        match fs::symlink_metadata(&dest) {
            Ok(meta) => {
                #[cfg(windows)]
                let is_link = {
                    use std::os::windows::fs::MetadataExt;
                    meta.file_attributes() & 0x400 != 0
                };
                #[cfg(not(windows))]
                let is_link = meta.file_type().is_symlink();
                if is_link {
                    return Err("宿主写入路径不能包含符号链接或重解析点".into());
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(dest)
}

fn mcp_location<'a>(home: &Path, w: &'a McpWrite) -> Result<(PathBuf, &'a str, &'a str), String> {
    let path = home_path(home, &w.file)?;
    let (group, name) = w.key.split_once('.').ok_or("MCP key 格式无效")?;
    if !matches!(name, "agent-chat" | "agent_chat")
        || !matches!(
            (group, path.extension().and_then(|e| e.to_str())),
            ("mcp_servers", Some("toml")) | ("mcpServers", Some("json"))
        )
    {
        return Err("仅支持 TOML mcp_servers 或 JSON mcpServers 中的 agent-chat 项".into());
    }
    Ok((path, group, name))
}

fn skill_location(home: &Path, raw: &str) -> Result<PathBuf, String> {
    if !raw.ends_with("/skills/agent-chat/SKILL.md") {
        return Err("Skill 必须安装到 skills/agent-chat/SKILL.md".into());
    }
    home_path(home, raw)
}

#[derive(PartialEq)]
enum EntryState {
    Missing,
    Identical,
    Different,
}

enum Document {
    Json(serde_json::Value),
    Toml(toml_edit::DocumentMut),
}

impl Document {
    fn load(plan: &FilePlan, path: &Path) -> Result<(Option<Vec<u8>>, Self), String> {
        let original = plan.content(path)?;
        let text = std::str::from_utf8(original.as_deref().unwrap_or_default())
            .map_err(|_| "宿主配置不是 UTF-8")?;
        let doc = if path.extension().is_some_and(|s| s == "json") {
            let json = if original.is_none() {
                serde_json::json!({})
            } else {
                serde_json::from_str(text).map_err(|_| "宿主 JSON 配置无法解析，已保留原文")?
            };
            if !json.is_object() {
                return Err("宿主配置需要 JSON 对象".into());
            }
            Self::Json(json)
        } else {
            Self::Toml(
                text.parse()
                    .map_err(|_| "宿主 TOML 配置无法解析，已保留原文")?,
            )
        };
        Ok((original, doc))
    }
    fn has(
        &self,
        group: &str,
        name: &str,
        entry: &BTreeMap<String, String>,
    ) -> Result<EntryState, String> {
        let same = match self {
            Self::Json(j) => {
                let Some(g) = j.get(group) else {
                    return Ok(EntryState::Missing);
                };
                let Some(v) = g.as_object().ok_or("宿主 MCP 配置需要对象")?.get(name)
                else {
                    return Ok(EntryState::Missing);
                };
                serde_json::to_value(entry).unwrap() == *v
            }
            Self::Toml(t) => {
                let Some(g) = t.get(group) else {
                    return Ok(EntryState::Missing);
                };
                let Some(v) = g.as_table_like().ok_or("宿主 MCP 配置需要表")?.get(name)
                else {
                    return Ok(EntryState::Missing);
                };
                v.as_table_like().is_some_and(|tab| {
                    tab.len() == entry.len()
                        && entry
                            .iter()
                            .all(|(k, v)| tab.get(k).and_then(|i| i.as_str()) == Some(v))
                })
            }
        };
        Ok(if same {
            EntryState::Identical
        } else {
            EntryState::Different
        })
    }
    fn add(
        &mut self,
        group: &str,
        name: &str,
        entry: &BTreeMap<String, String>,
    ) -> Result<bool, String> {
        match self {
            Self::Json(j) => {
                let absent = j.get(group).is_none();
                j.as_object_mut()
                    .unwrap()
                    .entry(group)
                    .or_insert_with(|| serde_json::json!({}))
                    .as_object_mut()
                    .ok_or("宿主 MCP 配置需要对象")?
                    .insert(name.into(), serde_json::to_value(entry).unwrap());
                Ok(absent)
            }
            Self::Toml(t) => {
                let absent = t.get(group).is_none();
                let mut tab = toml_edit::Table::new();
                for (k, v) in entry {
                    tab[k] = toml_edit::value(v.as_str());
                }
                if absent {
                    t[group] = toml_edit::Item::Table(toml_edit::Table::new());
                }
                let inline = t[group].is_inline_table();
                let container = t[group].as_table_like_mut().ok_or("宿主 MCP 配置需要表")?;
                if inline {
                    container.insert(
                        name,
                        toml_edit::Item::Value(toml_edit::Value::InlineTable(
                            tab.into_inline_table(),
                        )),
                    );
                } else {
                    container.insert(name, toml_edit::Item::Table(tab));
                }
                Ok(absent)
            }
        }
    }
    fn remove(&mut self, group: &str, name: &str, del_group: bool) {
        match self {
            Self::Json(j) => {
                let tab = j[group].as_object_mut().unwrap();
                tab.remove(name);
                if del_group && tab.is_empty() {
                    j.as_object_mut().unwrap().remove(group);
                }
            }
            Self::Toml(t) => {
                let tab = t[group].as_table_like_mut().unwrap();
                tab.remove(name);
                if del_group && tab.is_empty() {
                    t.remove(group);
                }
            }
        }
    }
    fn empty(&self) -> bool {
        match self {
            Self::Json(j) => j.as_object().unwrap().is_empty(),
            Self::Toml(t) => t.is_empty() && t.to_string().trim().is_empty(),
        }
    }
    fn bytes(&self) -> Result<Vec<u8>, String> {
        match self {
            Self::Json(j) => {
                let mut bytes = serde_json::to_vec_pretty(j).map_err(|e| e.to_string())?;
                bytes.push(b'\n');
                Ok(bytes)
            }
            Self::Toml(t) => Ok(t.to_string().into_bytes()),
        }
    }
}

struct FileChange {
    path: PathBuf,
    before: Option<Vec<u8>>,
    after: Option<Vec<u8>>,
}
#[derive(Default)]
struct FilePlan(Vec<FileChange>);

impl FilePlan {
    fn content(&self, path: &Path) -> Result<Option<Vec<u8>>, String> {
        match self.0.iter().find(|c| c.path == path) {
            Some(c) => Ok(c.after.clone()),
            None => read_optional(path),
        }
    }
    fn stage(&mut self, path: PathBuf, before: Option<Vec<u8>>, after: Option<Vec<u8>>) {
        if let Some(c) = self.0.iter_mut().find(|c| c.path == path) {
            c.after = after;
        } else {
            self.0.push(FileChange {
                path,
                before,
                after,
            });
        }
    }
    fn commit(self) -> Result<(), String> {
        let changes: Vec<_> = self.0.into_iter().filter(|c| c.before != c.after).collect();
        for (i, c) in changes.iter().enumerate() {
            if let Err(e) = replace(&c.path, &c.before, &c.after) {
                for prev in changes[..i].iter().rev() {
                    replace(&prev.path, &prev.after, &prev.before)
                        .map_err(|rb| format!("宿主配置操作失败（{e}），回滚失败：{rb}"))?;
                }
                return Err(e);
            }
        }
        Ok(())
    }
}

fn read_optional(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match fs::read(path) {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

fn replace(path: &Path, expected: &Option<Vec<u8>>, value: &Option<Vec<u8>>) -> Result<(), String> {
    if &read_optional(path)? != expected {
        return Err(format!("{} 已被并发修改，请重试", path.display()));
    }
    let Some(bytes) = value else {
        return fs::remove_file(path).map_err(|e| e.to_string());
    };
    let dir = path.parent().ok_or("无效路径")?;
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let tmp = dir.join(format!(".agent-chat-{}.tmp", generate_local_secret()));
    let result = (|| -> io::Result<()> {
        let mut opts = fs::OpenOptions::new();
        opts.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        if let Ok(m) = fs::metadata(path) {
            f.set_permissions(m.permissions())?;
        }
        f.write_all(bytes)?;
        drop(f);
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result.map_err(|e| format!("更新 {} 失败：{e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::PluginRegistry;

    struct Fixture {
        dir: PathBuf,
        data: PathBuf,
        plugin: Plugin,
    }

    impl Fixture {
        fn new(id: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("hostfiles-{}", generate_local_secret()));
            let data = dir.join("core");
            let registry = PluginRegistry::load(&data);
            Self {
                dir,
                data,
                plugin: registry.get(id).unwrap().clone(),
            }
        }
        fn apply(&self, install: bool, mcp: bool, skill: bool) -> Result<(), String> {
            edit(
                &self.dir,
                &self.data,
                &self.plugin,
                "127.0.0.1:12345",
                install,
                mcp,
                skill,
            )
        }
        fn setup(&self, name: &str, bytes: &[u8]) -> PathBuf {
            let path = self.dir.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, bytes).unwrap();
            path
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn hostfiles_install_is_idempotent_and_uninstall_preserves_existing_config() {
        let f = Fixture::new("openai-codex");
        let original=b"# local comment\nmodel = 'local'\n[mcp_servers.example]\nurl = 'http://localhost:80'\n";
        let path = f.setup(".codex/config.toml", original);
        f.apply(true, true, true).unwrap();
        let after = fs::read_to_string(&path).unwrap();
        assert!(after.contains("# local comment") && after.contains("mcp?client=codex"));
        let skill = f.dir.join(".codex/skills/agent-chat/SKILL.md");
        assert!(skill.exists());
        f.apply(true, true, true).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), after);
        f.apply(false, true, true).unwrap();
        assert_eq!(fs::read(&path).unwrap(), original);
        assert!(!skill.exists());
    }

    #[test]
    fn planning_conflict_leaves_all_targets_untouched_and_retain_user_edits() {
        let f = Fixture::new("openai-codex");
        let skill = f.setup(".codex/skills/agent-chat/SKILL.md", b"my old skill");
        let config = f.dir.join(".codex/config.toml");
        assert!(f.apply(true, true, true).is_err());
        assert!(!config.exists());
        assert_eq!(fs::read(&skill).unwrap(), b"my old skill");
        f.apply(true, true, false).unwrap();
        fs::write(
            &config,
            "[mcp_servers.agent-chat]\nurl = 'https://user.example'\n",
        )
        .unwrap();
        f.apply(false, true, true).unwrap();
        assert!(fs::read_to_string(config).unwrap().contains("user.example"));
        assert_eq!(fs::read(skill).unwrap(), b"my old skill");
    }

    #[test]
    fn json_targets_preserve_other_hosts_and_only_remove_requested_items() {
        let f = Fixture::new("anthropic-claude");
        let path = f.setup(
            ".claude.json",
            br#"{"settings":{"theme":"light"},"mcpServers":{"other":{"command":"test"}}}"#,
        );
        let original: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        f.apply(true, true, true).unwrap();
        let current: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(current["mcpServers"]["agent-chat"]["type"], "http");
        f.apply(false, false, true).unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&fs::read(&path).unwrap()).unwrap(),
            current
        );
        f.apply(false, true, true).unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&fs::read(path).unwrap()).unwrap(),
            original
        );
    }

    #[test]
    fn owned_writes_cannot_escape_home_or_modify_unrelated_mcp_keys() {
        let mut f = Fixture::new("openai-codex");
        f.plugin.mcp.as_mut().unwrap().file = "~/.codex/../../escape.toml".into();
        assert!(f.apply(true, true, false).is_err());
        f.plugin.mcp.as_mut().unwrap().file = "~/.codex/config.toml".into();
        f.plugin.mcp.as_mut().unwrap().key = "mcp_servers.existing".into();
        assert!(f.apply(true, true, false).is_err());
        assert!(!f.dir.join(".codex/config.toml").exists());
    }
}
