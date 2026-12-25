//! Local Agent host adapters. Discovery only reads metadata; a package never runs during
//! preview, installation or Core startup.
mod manifest;
mod package;

pub(crate) use manifest::valid_relative_asset;
pub use manifest::{
    render, Detect, McpTarget, Plugin, PluginPermissions, SessionFormat, SkillTarget, Transport,
};
use package::Package;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::config::{generate_local_secret, ClientProcessConfig};

const CODEX: &str = "openai-codex";
const ANTIGRAVITY: &str = "google-antigravity";
const CLAUDE: &str = "anthropic-claude";
const BUILTINS: [&str; 3] = [
    include_str!("../plugins/codex.toml"),
    include_str!("../plugins/antigravity.toml"),
    include_str!("../plugins/claude.toml"),
];

fn builtin(id: &str) -> Option<Package> {
    let text = match id {
        CODEX => BUILTINS[0],
        ANTIGRAVITY => BUILTINS[1],
        CLAUDE => BUILTINS[2],
        _ => return None,
    };
    let mut pkg = Package::builtin(text);
    pkg.plugin.official = true;
    Some(pkg)
}

#[derive(Clone, Serialize, Deserialize)]
struct Receipt {
    fingerprint: String,
    official: bool,
    installed: bool,
    enabled: bool,
}

impl Receipt {
    fn from_plugin(p: &Plugin) -> Self {
        Self {
            fingerprint: p.fingerprint.clone(),
            official: p.official,
            installed: p.installed,
            enabled: p.enabled,
        }
    }
}

pub struct PluginRegistry {
    root: PathBuf,
    plugins: BTreeMap<String, Plugin>,
    receipts: BTreeMap<String, Receipt>,
    state_error: Option<String>,
}

pub(crate) fn approved_skill(dir: &Path, p: &Plugin) -> Result<Vec<u8>, String> {
    Package::from_path(dir)?.skill_bytes(&p.fingerprint)
}

impl PluginRegistry {
    pub fn load(data_dir: &Path) -> Self {
        let root = data_dir.join("plugins");
        let mut registry = Self {
            root,
            plugins: BTreeMap::new(),
            receipts: BTreeMap::new(),
            state_error: None,
        };
        match fs::read_to_string(registry.root.join(".state.toml")) {
            Ok(text) => match toml::from_str(&text) {
                Ok(receipts) => registry.receipts = receipts,
                Err(e) => registry.state_error = Some(format!("插件状态文件格式错误：{e}")),
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => registry.state_error = Some(format!("无法读取插件状态：{e}")),
        }
        if let Some(reason) = &registry.state_error {
            eprintln!("[chat-client-core] {reason}");
        }
        for manifest in BUILTINS {
            let mut bundle = Package::builtin(manifest);
            let id = bundle.plugin.id.clone();
            let dir = registry.plugin_dir(&id);
            if registry.state_error.is_none()
                && !registry.receipts.contains_key(&id)
                && !dir.exists()
            {
                bundle.plugin.official = true;
                if let Err(e) = registry.commit_package(bundle, true) {
                    eprintln!("[chat-client-core] 安装内置插件 {id} 失败：{e}");
                } else {
                    continue;
                }
                bundle = Package::builtin(manifest);
            }
            // Keep the official slot visible if its installed copy is damaged. Its roles
            // must not silently fall back to a different executable.
            bundle.plugin.official = true;
            registry.plugins.insert(id, bundle.plugin);
        }
        let mut dirs: Vec<String> = registry.receipts.keys().cloned().collect();
        if let Ok(entries) = fs::read_dir(&registry.root) {
            dirs.extend(
                entries
                    .flatten()
                    .filter_map(|e| e.file_name().into_string().ok())
                    .filter(|id| manifest::valid_id(id)),
            );
        }
        dirs.sort();
        dirs.dedup();
        for id in dirs {
            if !manifest::valid_id(&id) {
                continue;
            }
            let receipt = registry.receipts.get(&id);
            if receipt.is_some_and(|r| !r.installed) && builtin(&id).is_some() {
                // Restoring an official ID always uses the distribution bundled with Core.
                // Show those exact permissions and host destinations before confirmation.
                continue;
            }
            let live = registry.plugin_dir(&id);
            let saved = registry.removed_dir(&id);
            let dir = if live.is_dir() { live } else { saved };
            let mut package = match Package::from_path(&dir) {
                Ok(p) if p.plugin.id == id => p,
                _ => {
                    eprintln!("[chat-client-core] 插件 {id} 的文件缺失或无效");
                    continue;
                }
            };
            if let Some(r) = receipt.filter(|r| r.fingerprint == package.plugin.fingerprint) {
                package.plugin.official = r.official;
                package.plugin.installed = r.installed && dir == registry.plugin_dir(&id);
                package.plugin.enabled = package.plugin.installed && r.enabled;
                if r.official && package.plugin.installed {
                    if let Some(new) =
                        builtin(&id).filter(|b| b.plugin.fingerprint != r.fingerprint)
                    {
                        if let Err(e) = registry.commit_package(new, r.enabled) {
                            eprintln!("[chat-client-core] 更新内置插件 {id} 失败：{e}");
                        } else {
                            continue;
                        }
                    }
                }
            }
            registry.plugins.insert(id, package.plugin);
        }
        registry
    }

    pub fn get(&self, id: &str) -> Option<&Plugin> {
        self.plugins.get(id)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Plugin> {
        self.plugins.values()
    }

    pub fn plugin_dir(&self, id: &str) -> PathBuf {
        self.root.join(id)
    }

    fn removed_dir(&self, id: &str) -> PathBuf {
        self.root.join(".removed").join(id)
    }

    /// Only built-in legacy profiles are inferred. A local override of an official slot
    /// must be explicitly approved before it can use that slot's previous bindings.
    pub fn resolve(&self, client_id: &str, cfg: &ClientProcessConfig) -> Option<&Plugin> {
        if let Some(id) = cfg.plugin_id.as_deref() {
            return self.get(id);
        }
        let name = cfg
            .wake_program
            .trim()
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or_default();
        let codex = ["codex", "codex.exe", "codex.cmd", "codex.bat"];
        let claude = ["claude", "claude.exe", "claude.cmd", "claude.bat"];
        let id = if codex.iter().any(|v| name.eq_ignore_ascii_case(v)) {
            CODEX
        } else if claude.iter().any(|v| name.eq_ignore_ascii_case(v)) {
            CLAUDE
        } else if name.is_empty() && client_id.eq_ignore_ascii_case("antigravity") {
            ANTIGRAVITY
        } else {
            return None;
        };
        self.get(id)
    }

    pub fn preview(&self, path: &Path) -> Result<Plugin, String> {
        Ok(Package::from_path(path)?.plugin)
    }

    pub fn install(&mut self, path: &Path, fingerprint: &str) -> Result<(), String> {
        let mut package = Package::from_path(path)?;
        if package.plugin.fingerprint != fingerprint {
            return Err("插件包已改变，请重新预览并确认权限".into());
        }
        let canonical = path.canonicalize().map_err(|e| e.to_string())?;
        let dest = self.plugin_dir(&package.plugin.id);
        if let Ok(live) = dest.canonicalize() {
            if canonical == live || canonical == live.join("plugin.toml") {
                // The user may author a plugin directly in plugins/<id>. Approving it
                // must leave its adjacent source files in place.
                if !package.owns_entire_directory(&live) {
                    return Err(
                        "此目录还含开发源文件，请从插件管理目录外导入，以便保留完整源码".into(),
                    );
                }
                package.plugin.installed = true;
                package.plugin.enabled = true;
                self.save(&package.plugin)?;
                self.plugins
                    .insert(package.plugin.id.clone(), package.plugin);
                return Ok(());
            }
            if canonical.starts_with(&live) {
                return Err("请从待替换的插件目录外选择源包".into());
            }
        }
        self.commit_package(package, true)
    }

    fn commit_package(&mut self, mut package: Package, enabled: bool) -> Result<(), String> {
        self.check_state()?;
        let id = package.plugin.id.clone();
        let dest = self.plugin_dir(&id);
        let archived = self.removed_dir(&id);
        fs::create_dir_all(&self.root).map_err(|e| e.to_string())?;
        let stage = self
            .root
            .join(format!(".install-{}", generate_local_secret()));
        let backup = self
            .root
            .join(format!(".previous-{}", generate_local_secret()));
        if let Err(e) = package.extract(&stage) {
            let _ = fs::remove_dir_all(stage);
            return Err(format!("暂存插件 {id} 失败：{e}"));
        }
        let had_old = dest.exists();
        if had_old {
            if let Err(e) = fs::rename(&dest, &backup) {
                let _ = fs::remove_dir_all(&stage);
                return Err(format!("无法替换插件 {id}：{e}"));
            }
        }
        package.plugin.installed = true;
        package.plugin.enabled = enabled;
        if let Err(e) = fs::rename(&stage, &dest) {
            if had_old {
                fs::rename(&backup, &dest)
                    .map_err(|restore| format!("恢复 {id} 失败：{restore}"))?;
            }
            let _ = fs::remove_dir_all(&stage);
            return Err(format!("安装插件 {id} 失败：{e}"));
        }
        if let Err(e) = self.save(&package.plugin) {
            fs::rename(&dest, &stage).map_err(|restore| format!("撤销 {id} 失败：{restore}"))?;
            if had_old {
                fs::rename(&backup, &dest)
                    .map_err(|restore| format!("恢复 {id} 失败：{restore}"))?;
            }
            let _ = fs::remove_dir_all(&stage);
            return Err(e);
        }
        if had_old {
            Self::discard_clean_copy(&backup);
        }
        if archived.exists() {
            let previous = self
                .root
                .join(format!(".previous-{}", generate_local_secret()));
            if fs::rename(&archived, &previous).is_ok() {
                Self::discard_clean_copy(&previous);
            }
        }
        self.plugins.insert(id, package.plugin);
        Ok(())
    }

    fn discard_clean_copy(path: &Path) {
        if Package::from_path(path).is_ok_and(|pkg| pkg.owns_entire_directory(path)) {
            let _ = fs::remove_dir_all(path);
        } else {
            eprintln!(
                "[chat-client-core] 已保留含额外文件的原目录 {}",
                path.display()
            );
        }
    }

    pub fn set_enabled(&mut self, id: &str, enabled: bool) -> Result<(), String> {
        let mut plugin = self
            .get(id)
            .filter(|p| p.installed)
            .ok_or("插件未安装")?
            .clone();
        if enabled {
            let package = Package::from_path(&self.plugin_dir(id))?;
            if package.plugin.fingerprint != plugin.fingerprint {
                return Err("插件文件已变更，请重新预览并确认权限".into());
            }
        }
        if plugin.enabled == enabled {
            return Ok(());
        }
        plugin.enabled = enabled;
        self.save(&plugin)?;
        self.plugins.insert(id.to_owned(), plugin);
        Ok(())
    }

    pub fn uninstall(&mut self, id: &str) -> Result<(), String> {
        let mut plugin = self
            .get(id)
            .filter(|p| p.installed)
            .ok_or("插件未安装")?
            .clone();
        self.check_state()?;
        let src = self.plugin_dir(id);
        let cached = self.removed_dir(id);
        fs::create_dir_all(cached.parent().unwrap()).map_err(|e| e.to_string())?;
        fs::rename(&src, &cached).map_err(|e| format!("卸载插件失败：{e}"))?;
        plugin.enabled = false;
        plugin.installed = false;
        if let Err(e) = self.save(&plugin) {
            fs::rename(&cached, &src).map_err(|restore| format!("恢复插件目录失败：{restore}"))?;
            return Err(e);
        }
        let available = builtin(id).map(|b| b.plugin).unwrap_or(plugin);
        self.plugins.insert(id.to_owned(), available);
        Ok(())
    }

    pub fn restore(&mut self, id: &str) -> Result<(), String> {
        let old = self.get(id).ok_or("未知插件")?.clone();
        if old.installed {
            return self.set_enabled(id, true);
        }
        if let Some(official) = builtin(id) {
            return self.commit_package(official, true);
        }
        if !self.receipts.contains_key(id) || self.receipts[id].fingerprint != old.fingerprint {
            return Err("请先导入插件并确认权限".into());
        }
        let cached = self.removed_dir(id);
        let mut pkg = Package::from_path(&cached)?;
        if pkg.plugin.id != id || pkg.plugin.fingerprint != old.fingerprint {
            return Err("插件文件已改变，请重新预览并确认权限".into());
        }
        pkg.plugin.official = old.official;
        pkg.plugin.installed = true;
        pkg.plugin.enabled = true;
        let dest = self.plugin_dir(id);
        self.check_state()?;
        fs::rename(&cached, &dest).map_err(|e| format!("恢复插件目录失败：{e}"))?;
        if let Err(e) = self.save(&pkg.plugin) {
            fs::rename(&dest, &cached).map_err(|rb| format!("恢复失败（{e}），回滚失败：{rb}"))?;
            return Err(e);
        }
        self.plugins.insert(id.to_owned(), pkg.plugin);
        Ok(())
    }

    fn check_state(&self) -> Result<(), String> {
        if let Some(error) = &self.state_error {
            Err(error.clone())
        } else {
            Ok(())
        }
    }

    fn save(&mut self, plugin: &Plugin) -> Result<(), String> {
        self.check_state()?;
        let mut receipts = self.receipts.clone();
        receipts.insert(plugin.id.clone(), Receipt::from_plugin(plugin));
        let bytes = toml::to_string(&receipts).map_err(|e| e.to_string())?;
        let temp = self
            .root
            .join(format!(".state-{}", generate_local_secret()));
        fs::write(&temp, bytes).map_err(|e| e.to_string())?;
        if let Err(e) = fs::rename(&temp, self.root.join(".state.toml")) {
            let _ = fs::remove_file(temp);
            return Err(format!("保存插件状态失败：{e}"));
        }
        self.receipts = receipts;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    struct Temp(PathBuf);

    impl Temp {
        fn new() -> Self {
            let dir = std::env::temp_dir()
                .join(format!("agent-chat-plugins-{}", generate_local_secret()));
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const EXAMPLE: &str = r#"
id = "echo-host"
name = "Echo"
version = "1.0.0"
program = "echo"
prompt = "handle {notifications_json}"
[wake]
bound = ["{session_id}", "{prompt}"]
unbound = ["{prompt}"]
"#;

    #[test]
    fn local_archive_uses_same_install_lifecycle_as_official_plugins() {
        let temp = Temp::new();
        let home = temp.0.join("core");
        let mut registry = PluginRegistry::load(&home);
        assert_eq!(
            registry.iter().filter(|p| p.official && p.active()).count(),
            3
        );
        let archive = temp.0.join("echo.acplugin");
        {
            let mut writer = zip::ZipWriter::new(fs::File::create_new(&archive).unwrap());
            writer
                .start_file("plugin.toml", zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(EXAMPLE.as_bytes()).unwrap();
            writer.finish().unwrap();
        }
        let p = registry.preview(&archive).unwrap();
        assert!(!p.official && !p.active());
        assert!(p.permissions.run.contains(&"echo".to_string()));
        assert!(registry.install(&archive, "different-preview").is_err());
        registry.install(&archive, &p.fingerprint).unwrap();
        let mut cfg = ClientProcessConfig {
            wake_program: "echo".into(),
            ..Default::default()
        };
        assert!(registry.resolve("echo-host", &cfg).is_none());
        cfg.plugin_id = Some(p.id.clone());
        assert!(registry.resolve("", &cfg).unwrap().active());
        registry.set_enabled(&p.id, false).unwrap();
        let mut registry = PluginRegistry::load(&home);
        assert!(!registry.resolve("", &cfg).unwrap().active());
        registry.uninstall(&p.id).unwrap();
        assert!(!registry.plugin_dir(&p.id).exists());
        assert!(archive.is_file());
        let mut registry = PluginRegistry::load(&home);
        assert!(!registry.get(&p.id).unwrap().installed);
        registry.restore(&p.id).unwrap();
        assert!(registry.get(&p.id).unwrap().active());
        assert_eq!(
            registry.get(&p.id).unwrap().bound_args,
            ["{session_id}", "{prompt}"]
        );
    }

    #[test]
    fn changing_content_requires_a_new_preview_and_never_impersonates_an_official_plugin() {
        let temp = Temp::new();
        let home = temp.0.join("core");
        let mut registry = PluginRegistry::load(&home);
        let source = temp.0.join("custom");
        fs::create_dir(&source).unwrap();
        let file = source.join("plugin.toml");
        let custom = EXAMPLE.replace("echo-host", CODEX);
        fs::write(&file, &custom).unwrap();
        let first = registry.preview(&source).unwrap();
        fs::write(&file, custom.replace("handle ", "read ")).unwrap();
        assert!(registry.install(&source, &first.fingerprint).is_err());
        assert!(registry.get(CODEX).unwrap().official);
        let second = registry.preview(&file).unwrap();
        registry.install(&file, &second.fingerprint).unwrap();
        let mut registry = PluginRegistry::load(&home);
        let p = registry.get(CODEX).unwrap();
        assert!(!p.official && p.active());
        assert!(file.is_file());
        fs::write(registry.plugin_dir(CODEX).join("plugin.toml"), custom).unwrap();
        assert!(!PluginRegistry::load(&home).get(CODEX).unwrap().active());
        registry.uninstall(CODEX).unwrap();
        assert!(registry.get(CODEX).unwrap().official);
        let mut registry = PluginRegistry::load(&home);
        assert!(registry.get(CODEX).unwrap().official);
        registry.restore(CODEX).unwrap();
        let restored = registry.get(CODEX).unwrap();
        assert!(restored.official && restored.active());
        assert_ne!(restored.fingerprint, second.fingerprint);
    }

    #[test]
    fn unsafe_assets_bad_bindings_and_incompatible_core_versions_are_rejected() {
        let temp = Temp::new();
        let file = temp.0.join("plugin.toml");
        for prefix in [
            "entry = '../other.exe'",
            "entry = 'C:/other.exe'",
            "entry = 'adapter/NUL'",
            "core = '>9'",
        ] {
            fs::write(&file, format!("{prefix}\n{EXAMPLE}")).unwrap();
            assert!(Package::from_path(&file).is_err());
        }
        fs::write(&file, EXAMPLE.replace("{session_id}", "fixed-id")).unwrap();
        assert!(Package::from_path(&file).is_err());
        assert_eq!(
            render("{x} {y} {unknown}", &[("x", "{y}"), ("y", "done")]),
            "{y} done {unknown}"
        );
    }

    #[test]
    fn in_place_import_preserves_source_and_restore_keeps_adjacent_files() {
        let temp=Temp::new();
        let mut registry=PluginRegistry::load(&temp.0);
        let source=registry.plugin_dir("echo-host");
        fs::create_dir(&source).unwrap();
        let manifest=source.join("plugin.toml");
        fs::write(&manifest,EXAMPLE).unwrap();
        let preview=registry.preview(&source).unwrap();
        fs::write(source.join("notes.md"),"retain").unwrap();
        assert!(registry.install(&manifest,&preview.fingerprint).is_err());
        assert_eq!(fs::read_to_string(source.join("notes.md")).unwrap(),"retain");
        fs::remove_file(source.join("notes.md")).unwrap();
        registry.install(&manifest,&preview.fingerprint).unwrap();
        fs::write(source.join("notes.md"),"retain").unwrap();
        registry.uninstall("echo-host").unwrap();
        registry.restore("echo-host").unwrap();
        assert_eq!(fs::read_to_string(source.join("notes.md")).unwrap(),"retain");
    }
}
