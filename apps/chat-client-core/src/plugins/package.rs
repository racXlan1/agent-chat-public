use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read, Write};
use std::path::Path;

use sha2::{Digest, Sha256};

use super::Plugin;

const MANIFEST_LIMIT: usize = 256 * 1024;
const SKILL_LIMIT: usize = 1024 * 1024;
const ENTRY_LIMIT: usize = 64 * 1024 * 1024;
const SKILL: &str = "skill/SKILL.md";

pub(super) struct Package {
    pub plugin: Plugin,
    files: BTreeMap<String, Vec<u8>>,
}

impl Package {
    pub fn skill_bytes(mut self, fingerprint: &str) -> Result<Vec<u8>, String> {
        if self.plugin.fingerprint != fingerprint {
            return Err("插件内容已变，请重新确认权限".into());
        }
        self.files
            .remove(SKILL)
            .ok_or_else(|| "缺少 skill/SKILL.md".into())
    }
    /// The registry may find user-authored source files next to a dropped-in manifest.
    /// Only a clean extracted package can be discarded when restoring/updating a slot.
    pub fn owns_entire_directory(&self, dir: &Path) -> bool {
        let mut pending = vec![dir.to_owned()];
        while let Some(path) = pending.pop() {
            let Ok(entries) = fs::read_dir(&path) else {
                return false;
            };
            for entry in entries {
                let Ok(entry) = entry else { return false };
                let path = entry.path();
                let Ok(relative) = path.strip_prefix(dir) else {
                    return false;
                };
                let Ok(meta) = fs::symlink_metadata(&path) else {
                    return false;
                };
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    if meta.file_attributes() & 0x400 != 0 {
                        return false;
                    }
                }
                let relative = relative.to_string_lossy().replace('\\', "/");
                if meta.is_file() && self.files.contains_key(&relative) {
                    continue;
                }
                if meta.is_dir()
                    && self
                        .files
                        .keys()
                        .any(|f| f.starts_with(&format!("{relative}/")))
                {
                    pending.push(path);
                } else {
                    return false;
                }
            }
        }
        true
    }

    pub fn builtin(manifest: &str) -> Self {
        Self::read(|name, _, _| {
            Ok(Some(match name {
                "plugin.toml" => manifest.as_bytes().to_vec(),
                SKILL => include_bytes!("../../../../skills/agent-chat/SKILL.md").to_vec(),
                _ => unreachable!("unexpected bundled file"),
            }))
        })
        .expect("bundled plugin metadata must be valid")
    }

    pub fn from_path(source: &Path) -> Result<Self, String> {
        if source.is_dir() {
            return Self::directory(source);
        }
        if source.file_name().is_some_and(|name| name == "plugin.toml") {
            return Self::directory(source.parent().unwrap_or_else(|| Path::new(".")));
        }
        if source
            .extension()
            .and_then(|s| s.to_str())
            .is_none_or(|s| !s.eq_ignore_ascii_case("acplugin"))
        {
            return Err("请选择含有 plugin.toml 的目录或 .acplugin 包".into());
        }
        let file = fs::File::open(source).map_err(|e| format!("打开插件包失败：{e}"))?;
        let mut archive =
            zip::ZipArchive::new(file).map_err(|e| format!("读取 .acplugin ZIP 失败：{e}"))?;
        Self::read(|name, limit, optional| {
            let entry = match archive.by_name(name) {
                Ok(entry) => entry,
                Err(zip::result::ZipError::FileNotFound) if optional => return Ok(None),
                Err(e) => return Err(format!("读取插件文件 {name} 失败：{e}")),
            };
            if entry.is_dir() || entry.is_symlink() || entry.size() > limit as u64 {
                return Err(format!("无效或过大的包内文件：{name}"));
            }
            read_limited(entry, limit)
                .map(Some)
                .map_err(|e| format!("读取 {name} 失败：{e}"))
        })
    }

    fn directory(source: &Path) -> Result<Self, String> {
        let root = fs::canonicalize(source).map_err(|e| format!("找不到插件目录：{e}"))?;
        Self::read(|name, limit, optional| {
            let file = root.join(name);
            let resolved = match fs::canonicalize(&file) {
                Err(e) if e.kind() == io::ErrorKind::NotFound && optional => return Ok(None),
                Err(e) => return Err(format!("找不到 {name}：{e}")),
                Ok(p) => p,
            };
            if !resolved.starts_with(&root) || !resolved.is_file() {
                return Err(format!("插件文件必须位于包内：{name}"));
            }
            let input = fs::File::open(&resolved).map_err(|e| format!("打开 {name} 失败：{e}"))?;
            read_limited(input, limit)
                .map(Some)
                .map_err(|e| format!("读取 {name} 失败：{e}"))
        })
    }

    fn read(
        mut read: impl FnMut(&str, usize, bool) -> Result<Option<Vec<u8>>, String>,
    ) -> Result<Self, String> {
        let manifest = read("plugin.toml", MANIFEST_LIMIT, false)?.ok_or("缺少 plugin.toml")?;
        let mut plugin = Plugin::parse(&manifest)?;
        let mut files = BTreeMap::from([("plugin.toml".to_owned(), manifest)]);
        if !plugin.entry.is_empty() {
            let bytes = read(&plugin.entry, ENTRY_LIMIT, false)?.ok_or("缺少 entry 适配器")?;
            files.insert(plugin.entry.clone(), bytes);
        }
        if let Some(bytes) = read(SKILL, SKILL_LIMIT, plugin.skill.is_none())? {
            std::str::from_utf8(&bytes).map_err(|_| "技能文件必须是 UTF-8")?;
            files.insert(SKILL.into(), bytes);
        }
        let mut hash = Sha256::new();
        for (name, bytes) in &files {
            hash.update((name.len() as u64).to_le_bytes());
            hash.update(name.as_bytes());
            hash.update((bytes.len() as u64).to_le_bytes());
            hash.update(bytes);
        }
        plugin.fingerprint = format!("{:x}", hash.finalize());
        Ok(Self { plugin, files })
    }

    /// The caller owns a new empty staging directory. Only the declared adapter, skill and
    /// manifest enter it; ZIP path names never drive filesystem extraction.
    pub fn extract(&self, dest: &Path) -> Result<(), String> {
        fs::create_dir(dest).map_err(|e| e.to_string())?;
        for (name, bytes) in &self.files {
            let path = dest.join(name);
            fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
            let mut file = fs::File::create_new(&path).map_err(|e| e.to_string())?;
            file.write_all(bytes).map_err(|e| e.to_string())?;
            #[cfg(unix)]
            if name == &self.plugin.entry {
                use std::os::unix::fs::PermissionsExt;
                file.set_permissions(fs::Permissions::from_mode(0o700))
                    .map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    }
}

fn read_limited(reader: impl Read, limit: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "超过单文件大小限制",
        ))
    } else {
        Ok(bytes)
    }
}
