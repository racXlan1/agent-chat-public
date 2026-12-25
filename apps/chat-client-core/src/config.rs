use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use chat_protocol::{LocalRuntimeInfo, PushFilter};
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoreConfigFile {
    #[serde(default = "default_server_url")]
    pub server_url: String,
    #[serde(default = "default_local_bind")]
    pub local_bind: String,
    #[serde(default)]
    pub ui_active_account: Option<String>,
    #[serde(default)]
    pub clients: BTreeMap<String, ClientProcessConfig>,
    #[serde(default)]
    pub accounts: BTreeMap<String, StoredAccountConfig>,
    /// Unselected services retain their own credentials, roles and CLI sessions.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub server_profiles: BTreeMap<String, ServerProfile>,
    /// Existing installations keep their original inbox directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inbox_namespace: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ServerProfile {
    pub ui_active_account: Option<String>,
    pub clients: BTreeMap<String, ClientProcessConfig>,
    pub accounts: BTreeMap<String, StoredAccountConfig>,
    pub inbox_namespace: Option<u64>,
}

impl Default for CoreConfigFile {
    fn default() -> Self {
        Self {
            server_url: default_server_url(),
            local_bind: default_local_bind(),
            ui_active_account: None,
            clients: BTreeMap::new(),
            accounts: BTreeMap::new(),
            server_profiles: BTreeMap::new(),
            inbox_namespace: None,
        }
    }
}

fn default_server_url() -> String {
    env::var("CHAT_SERVER_URL").unwrap_or_else(|_| "http://127.0.0.1:8080".to_string())
}

fn default_local_bind() -> String {
    env::var("CHAT_CORE_BIND").unwrap_or_else(|_| "127.0.0.1:18080".to_string())
}

fn default_true() -> bool {
    true
}

/// Configuration for a local Agent host process (e.g. `codex`, `antigravity`),
/// which may simultaneously own multiple role accounts.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ClientProcessConfig {
    #[serde(default, rename = "plugin", alias = "plugin_id", skip_serializing_if = "Option::is_none")]
    pub plugin_id: Option<String>,
    #[serde(default)]
    pub default_account: Option<String>,
    #[serde(default)]
    pub workdir: String,
    #[serde(default)]
    pub wake_program: String,
    #[serde(default)]
    pub wake_args: Vec<String>,
}

/// Configuration for an individual account managed by `chat-client-core`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredAccountConfig {
    pub username: String,
    pub token: String,
    #[serde(default)]
    pub owner_client: Option<String>,
    #[serde(default = "default_true")]
    pub push_notifications: bool,
    #[serde(default)]
    pub push_filter: PushFilter,
    /// Explicit external conversation for this role, shared across its rooms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bound_session_id: Option<String>,
    /// Per-room CLI session resume IDs (`room_id_str -> cli_session_id`), isolated per role account.
    #[serde(default)]
    pub room_sessions: BTreeMap<String, String>,
}

pub fn default_data_dir() -> PathBuf {
    if let Ok(custom) = env::var("AGENT_CHAT_HOME") {
        if !custom.trim().is_empty() {
            return PathBuf::from(custom.trim());
        }
    }
    let home = env::var("USERPROFILE")
        .or_else(|_| env::var("HOME"))
        .unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home).join(".agent-chat")
}

impl CoreConfigFile {
    pub fn inbox_data_dir(&self, base: &Path) -> PathBuf {
        self.inbox_namespace.map_or_else(
            || base.to_owned(),
            |id| base.join("servers").join(format!("{id:016x}")),
        )
    }

    pub fn select_server(&mut self, url: &str) {
        if self.server_url == url {
            return;
        }
        let old = ServerProfile {
            ui_active_account: self.ui_active_account.take(),
            clients: std::mem::take(&mut self.clients),
            accounts: std::mem::take(&mut self.accounts),
            inbox_namespace: self.inbox_namespace,
        };
        self.server_profiles.insert(self.server_url.clone(), old);
        let selected = self
            .server_profiles
            .remove(url)
            .unwrap_or_else(|| ServerProfile {
                // TOML integers are signed 64-bit values.
                inbox_namespace: Some(OsRng.next_u64() >> 1),
                ..ServerProfile::default()
            });
        self.ui_active_account = selected.ui_active_account;
        self.accounts = selected.accounts;
        self.clients = selected.clients;
        self.inbox_namespace = selected.inbox_namespace;
        self.server_url = url.to_owned();
    }

    pub fn load_from_dir(data_dir: &Path) -> Self {
        let path = data_dir.join("core.toml");
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(mut parsed) = toml::from_str::<Self>(&raw) {
                parsed.server_url = parsed.server_url.trim().trim_end_matches('/').to_string();
                return parsed;
            }
        }
        Self::default()
    }

    pub fn save_to_dir(&self, data_dir: &Path) -> Result<(), String> {
        fs::create_dir_all(data_dir)
            .map_err(|e| format!("create data dir {:?} failed: {e}", data_dir))?;
        let raw = toml::to_string_pretty(self)
            .map_err(|e| format!("serialize core.toml failed: {e}"))?;
        let tmp = data_dir.join("core.toml.tmp");
        let dst = data_dir.join("core.toml");
        fs::write(&tmp, raw).map_err(|e| format!("write core.toml.tmp failed: {e}"))?;
        fs::rename(&tmp, &dst).or_else(|_| {
            fs::copy(&tmp, &dst)?;
            let _ = fs::remove_file(&tmp);
            Ok::<(), std::io::Error>(())
        }).map_err(|e| format!("commit core.toml failed: {e}"))?;
        Ok(())
    }
}

pub fn write_runtime_file(data_dir: &Path, local_bind: &str, secret: &str) -> Result<PathBuf, String> {
    fs::create_dir_all(data_dir)
        .map_err(|e| format!("create data dir {:?} failed: {e}", data_dir))?;
    let info = LocalRuntimeInfo {
        pid: std::process::id(),
        local_bind: local_bind.to_string(),
        local_secret: secret.to_string(),
    };
    let path = data_dir.join("core.runtime.json");
    let raw = serde_json::to_string_pretty(&info).map_err(|e| e.to_string())?;
    fs::write(&path, raw).map_err(|e| format!("write core.runtime.json failed: {e}"))?;
    Ok(path)
}

pub fn read_runtime_file(data_dir: &Path) -> Option<LocalRuntimeInfo> {
    let raw = fs::read_to_string(data_dir.join("core.runtime.json")).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn load_or_create_local_secret(data_dir: &Path) -> String {
    let secret_path = data_dir.join("local.secret");
    if let Ok(existing) = fs::read_to_string(&secret_path) {
        let trimmed = existing.trim();
        if trimmed.starts_with("sec_") && trimmed.len() >= 24 {
            return trimmed.to_string();
        }
    }
    let fresh = generate_local_secret();
    let _ = fs::create_dir_all(data_dir);
    let _ = fs::write(&secret_path, &fresh);
    fresh
}

pub fn generate_local_secret() -> String {
    let mut bytes = [0u8; 24];
    OsRng.fill_bytes(&mut bytes);
    let mut s = String::with_capacity(52);
    s.push_str("sec_");
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}
