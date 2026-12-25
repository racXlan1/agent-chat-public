use serde::{Deserialize, Serialize};

// Existing manifests target the Core plugin interface independently of the app release.
const CORE_PLUGIN_API: semver::Version = semver::Version::new(0, 2, 0);

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Transport {
    #[default]
    Command,
    ConversationWait,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SessionFormat {
    #[default]
    Opaque,
    Uuid,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct PluginPermissions {
    pub run: Vec<String>,
    pub read: Vec<String>,
    pub write: Vec<String>,
    pub net: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Detect {
    pub programs: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Wake {
    bound: Vec<String>,
    unbound: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct McpTarget {
    pub file: String,
    pub key: String,
    #[serde(default)]
    pub client: String,
    #[serde(default)]
    pub url_field: Option<String>,
    #[serde(default)]
    pub http_type: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SkillTarget {
    pub file: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Plugin {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub publisher: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub core: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub permissions: PluginPermissions,
    #[serde(default)]
    pub transport: Transport,
    #[serde(default)]
    pub session_format: SessionFormat,
    #[serde(default)]
    pub detect: Detect,
    #[serde(default)]
    pub program: String,
    #[serde(default)]
    pub entry: String,
    #[serde(default, skip_serializing)]
    wake: Wake,
    #[serde(skip_deserializing)]
    pub bound_args: Vec<String>,
    #[serde(skip_deserializing)]
    pub unbound_args: Vec<String>,
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub ready_prompt: String,
    #[serde(default)]
    pub wake_prompt: String,
    #[serde(default)]
    pub armed_prompt: String,
    pub mcp: Option<McpTarget>,
    pub skill: Option<SkillTarget>,
    #[serde(skip_deserializing)]
    pub official: bool,
    #[serde(skip_deserializing)]
    pub enabled: bool,
    #[serde(skip_deserializing)]
    pub installed: bool,
    #[serde(skip_deserializing)]
    pub fingerprint: String,
}

impl Plugin {
    pub fn active(&self) -> bool {
        self.enabled && self.installed
    }

    pub(super) fn parse(manifest: &[u8]) -> Result<Self, String> {
        let mut p: Self = toml::from_str(
            std::str::from_utf8(manifest).map_err(|_| "plugin.toml 需要 UTF-8 编码")?,
        )
        .map_err(|e| format!("plugin.toml 格式错误：{e}"))?;
        if !valid_id(&p.id) || p.name.trim().is_empty() {
            return Err("插件需要有效的 id（小写字母、数字、短横线）和名称".into());
        }
        semver::Version::parse(&p.version).map_err(|e| format!("无效的插件版本：{e}"))?;
        if !p.core.is_empty() {
            let requirement = semver::VersionReq::parse(&p.core)
                .map_err(|e| format!("无效的 Core 版本要求：{e}"))?;
            let current = CORE_PLUGIN_API;
            if !requirement.matches(&current) {
                return Err(format!("插件需要 Core API {}，当前接口版本为 {current}", p.core));
            }
        }
        if p.capabilities.iter().any(|value| value == "inconv") {
            p.transport = Transport::ConversationWait;
        }
        if !p.entry.is_empty() {
            if !valid_relative_asset(&p.entry)
                || matches!(p.entry.as_str(), "plugin.toml" | "skill/SKILL.md")
            {
                return Err("插件 entry 需要是包内适配器的相对路径".into());
            }
        } else if p.transport == Transport::Command {
            if p.program.is_empty() {
                p.program = p.detect.programs.first().cloned().unwrap_or_default();
            }
            if p.program.trim().is_empty() {
                return Err("命令插件须指定 program 或 detect.programs".into());
            }
            if p.wake.bound.is_empty() && p.wake.unbound.is_empty() {
                return Err("命令插件须提供 wake.bound 或 wake.unbound".into());
            }
            if !p.wake.bound.is_empty() && !p.wake.bound.iter().any(|a| a == "{session_id}") {
                return Err("wake.bound 必须包含独立的 {session_id} 参数".into());
            }
            for args in [&p.wake.bound, &p.wake.unbound] {
                if !args.is_empty() && !args.iter().any(|a| a.contains("{prompt}")) {
                    return Err("唤醒参数必须包含 {prompt}".into());
                }
            }
        }
        if p.transport == Transport::ConversationWait && !p.entry.is_empty() {
            return Err("会话内等待插件无需启动 entry 进程".into());
        }
        p.bound_args = std::mem::take(&mut p.wake.bound);
        p.unbound_args = std::mem::take(&mut p.wake.unbound);
        // The installation dialog must include what the package actually requests, even if
        // its author omitted an implied permission from the human-readable list.
        let mut declare = |target: String, write: bool| {
            let list = if write {
                &mut p.permissions.write
            } else {
                &mut p.permissions.run
            };
            if !target.is_empty() && !list.contains(&target) {
                list.push(target);
            }
        };
        if p.transport == Transport::Command {
            declare(
                if p.entry.is_empty() {
                    p.program.clone()
                } else {
                    p.entry.clone()
                },
                false,
            );
        }
        if let Some(mcp) = &p.mcp {
            declare(format!("{}#{}", mcp.file, mcp.key), true);
        }
        if let Some(skill) = &p.skill {
            declare(skill.file.clone(), true);
        }
        Ok(p)
    }
}

pub(super) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 80
        && id.as_bytes()[0].is_ascii_alphanumeric()
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !reserved_name(id)
}

fn reserved_name(component: &str) -> bool {
    let stem = component
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    matches!(
        stem.as_str(),
        "con" | "nul" | "aux" | "prn" | "conin$" | "conout$"
    ) || (stem.starts_with("com") || stem.starts_with("lpt"))
        && stem.len() == 4
        && stem.as_bytes()[3].is_ascii_digit()
}

pub(crate) fn valid_relative_asset(path: &str) -> bool {
    path.split('/').all(|s| {
        !s.is_empty()
            && s != "."
            && s != ".."
            && !s.ends_with(['.', ' '])
            && !reserved_name(s)
            && !s
                .chars()
                .any(|c| c.is_control() || "<>:\"\\|?*".contains(c))
    })
}

/// Replace fields in the original template once. Data inserted into one field remains literal.
pub fn render(template: &str, vars: &[(&str, &str)]) -> String {
    let mut parts = template.split('{');
    let mut output = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        if let Some((field, tail)) = part.split_once('}') {
            if let Some((_, value)) = vars.iter().find(|(k, _)| *k == field) {
                output.push_str(value);
                output.push_str(tail);
                continue;
            }
        }
        output.push('{');
        output.push_str(part);
    }
    output
}
