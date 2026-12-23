//! 用户上传的插件包：解包和校验清单（DIFF-014、DIFF-120）。

use std::collections::BTreeSet;
use std::io::{self, Cursor};
use std::path::{Path, PathBuf};

use mt_fs::{extract_zip, read_capped, ArchiveError, Limits, Root};
use sdk::web::Failure;
use serde_json::Value;
use storage_api::args::PluginManifest;
use tempfile::TempDir;

use crate::builtin::BUILTINS;
use crate::manual::refused;
use crate::plugin::{plain_text, TMDB};
use crate::scrapers::{MOVIE_SEARCH, TV_SEARCH};

pub const MAX_ARCHIVE: usize = 16 * 1024 * 1024;
const LIMITS: Limits = Limits {
    max_members: 32,
    max_total_bytes: 64 * 1024 * 1024,
    max_member_bytes: 64 * 1024 * 1024,
};
const MAX_MANIFEST: usize = 1024 * 1024;
/// 能运行的插件接口版本。
const WIT: &str = "mediatree:scraper@1";
/// `data/plugins/` 下的目录名：缓存归各插件进程，其他是不能让用户占用的刮削器名。
const RESERVED: [&str; 4] = ["cache", TMDB, TV_SEARCH, MOVIE_SEARCH];

/// 解包并校验过、还没有安装的插件。丢弃时删掉暂存目录。
pub struct Staged {
    pub manifest: PluginManifest,
    directory: TempDir,
}

impl Staged {
    /// 暂存目录的名字，交给 host 安装。
    #[must_use]
    pub fn name(&self) -> String {
        let name = self.directory.path().file_name().unwrap_or_default();
        name.to_string_lossy().into_owned()
    }
}

/// 检查上传的文件，解到 `plugins/.staging/` 下新建的目录里。
pub fn unpack(plugins: &Path, file_name: &str, content: &[u8]) -> Result<Staged, Failure> {
    let extension = Path::new(file_name).extension().unwrap_or_default();
    if !extension.eq_ignore_ascii_case("zip") {
        return Err(refused("Only .zip scraper plugins are supported"));
    }
    if content.is_empty() {
        return Err(refused("Plugin archive is empty"));
    }
    if content.len() > MAX_ARCHIVE {
        return Err(too_large());
    }
    let directory = stage(plugins).map_err(|error| {
        tracing::error!(%error, "the plugin staging directory cannot be created");
        Failure::text(500, "无法保存插件，请检查数据目录的剩余空间和写入权限")
    })?;
    let root = Root::new(directory.path()).map_err(|_| Failure::internal())?;
    extract_zip(&mut Cursor::new(content), &root, LIMITS).map_err(archive_failure)?;
    let manifest = root.resolve_existing("plugin.json");
    let manifest = manifest.map_err(|_| refused("plugin.json required"))?;
    let text = read_capped(&manifest, MAX_MANIFEST).unwrap_or_default();
    let raw: Value = serde_json::from_slice(&text).map_err(|_| refused("Invalid plugin.json"))?;
    let manifest = validate(&raw)?;
    let entry = root.resolve_existing(&manifest.entrypoint);
    if entry.and_then(|entry| Ok(entry.open()?)).is_err() {
        return Err(refused("Plugin entrypoint not found"));
    }
    Ok(Staged {
        manifest,
        directory,
    })
}

fn stage(plugins: &Path) -> io::Result<TempDir> {
    let staging = plugins.join(".staging");
    std::fs::create_dir_all(&staging)?;
    tempfile::Builder::new()
        .prefix("upload-")
        .tempdir_in(staging)
}

pub fn too_large() -> Failure {
    let limit = MAX_ARCHIVE / 1024 / 1024;
    Failure::text(413, format!("插件包不能超过 {limit} MB"))
}

fn archive_failure(error: ArchiveError) -> Failure {
    let detail = match error {
        ArchiveError::TooLarge { limit, .. } => {
            let limit = limit / 1024 / 1024;
            return Failure::text(413, format!("插件包解压后不能超过 {limit} MB"));
        }
        ArchiveError::TooManyMembers { .. } => "Plugin archive has too many files",
        ArchiveError::PathEscape { .. } | ArchiveError::SymlinkEscape { .. } => {
            "Invalid plugin archive path"
        }
        ArchiveError::ForbiddenMemberType { .. } => "Unsupported plugin archive member type",
        ArchiveError::Duplicate => "Duplicate plugin archive path",
        ArchiveError::Encrypted { .. } => "插件包不能加密",
        error => {
            tracing::info!(%error, "an uploaded plugin archive is not usable");
            "Invalid zip archive"
        }
    };
    refused(detail)
}

/// 清单里给用户看和存进数据库的部分。权限和资源上限由 host 与插件进程检查。
fn validate(raw: &Value) -> Result<PluginManifest, Failure> {
    let Value::Object(fields) = raw else {
        return Err(refused("plugin.json must be an object"));
    };
    let text = |key: &str| raw[key].as_str().map(str::trim).unwrap_or_default();
    if !fields.contains_key("entry") && text("entrypoint").ends_with(".py") {
        return Err(refused(
            "这是旧的 Python 插件，不能安装，请向插件作者索取 Wasm 新版本",
        ));
    }
    let name = text("id");
    if !is_name(name) {
        return Err(refused("Invalid plugin name"));
    }
    if is_reserved(name) {
        return Err(refused("Plugin name is reserved"));
    }
    let version = text("version");
    if !is_version(version) {
        return Err(refused("Invalid plugin version"));
    }
    let label = plain_text(text("label"), 96);
    if label.is_empty() {
        return Err(refused("Plugin label required"));
    }
    if raw["schema"] != 1 || text("kind") != "wasm-plugin" {
        return Err(refused(
            "plugin.json 的 schema 必须是 1，kind 必须是 wasm-plugin",
        ));
    }
    match text("wit") {
        WIT => {}
        "" => return Err(refused(format!("plugin.json 缺少 wit，应当是 {WIT}"))),
        other => {
            let other = plain_text(other, 64);
            return Err(refused(format!(
                "这个插件使用接口 {other}，需要更新版本的 MediaTree"
            )));
        }
    }
    let entry = text("entry");
    if Path::new(entry)
        .extension()
        .is_none_or(|kind| kind != "wasm")
    {
        return Err(refused("Invalid plugin entrypoint"));
    }
    let supported_media_types = media_types(&raw["supported_media_types"]);
    if supported_media_types.is_empty() {
        return Err(refused("supported_media_types required"));
    }
    Ok(PluginManifest {
        name: name.to_owned(),
        version: version.to_owned(),
        label,
        description: plain_text(text("description"), 512),
        supported_media_types,
        entrypoint: entry.to_owned(),
        class_name: String::new(),
    })
}

/// `^[a-z][a-z0-9_]{2,63}$`
fn is_name(name: &str) -> bool {
    let is_valid = |byte: u8| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'_');
    (3..=64).contains(&name.len())
        && name.starts_with(|first: char| first.is_ascii_lowercase())
        && name.bytes().all(is_valid)
}

fn is_reserved(name: &str) -> bool {
    RESERVED.contains(&name) || BUILTINS.iter().any(|builtin| builtin.name == name)
}

/// `^[A-Za-z0-9][A-Za-z0-9._+-]{0,63}$`
fn is_version(version: &str) -> bool {
    let is_valid = |byte: u8| byte.is_ascii_alphanumeric() || b"._+-".contains(&byte);
    version.len() <= 64
        && version.starts_with(|first: char| first.is_ascii_alphanumeric())
        && version.bytes().all(is_valid)
}

/// 清单或数据库里的媒体类型，小写、去重、按字母排序。不认识的写法丢掉。
#[must_use]
pub fn media_types(value: &Value) -> Vec<String> {
    let is_valid = |byte: u8| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-');
    let types = value.as_array().into_iter().flatten();
    let types = types.filter_map(|item| Some(item.as_str()?.trim().to_lowercase()));
    let types: BTreeSet<String> = types
        .filter(|kind| (1..=32).contains(&kind.len()) && kind.bytes().all(is_valid))
        .collect();
    types.into_iter().collect()
}

/// 已安装的插件声明要访问的网站，按字母排序。读不了清单时是 `None`。
pub fn net_hosts(plugins: &Path, name: &str, version: &str) -> Option<Vec<String>> {
    // 数据库可能来自备份。
    if !is_name(name) || !is_version(version) {
        return None;
    }
    let root = Root::new(plugins.join(name).join(version)).ok()?;
    let manifest = root.resolve_existing("plugin.json").ok()?;
    let manifest: Value =
        serde_json::from_slice(&read_capped(&manifest, MAX_MANIFEST).ok()?).ok()?;
    let hosts = manifest["permissions"]["net"].as_array();
    let hosts = hosts.into_iter().flatten().filter_map(Value::as_str);
    let hosts: BTreeSet<String> = hosts.map(str::to_owned).collect();
    Some(hosts.into_iter().collect())
}

/// 删掉插件的目录；`keep` 是要留下的版本。
pub fn remove(plugins: &Path, name: &str, keep: Option<&str>) -> io::Result<()> {
    // 数据库可能来自备份。旧的 Python 插件也可能叫 `cache`。
    if !is_name(name) || is_reserved(name) {
        return Ok(());
    }
    let directory: PathBuf = plugins.join(name);
    let Some(keep) = keep else {
        return match std::fs::remove_dir_all(directory) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        };
    };
    for entry in std::fs::read_dir(directory)? {
        let entry = entry?;
        if entry.file_name() != keep && entry.file_type()?.is_dir() {
            std::fs::remove_dir_all(entry.path())?;
        }
    }
    Ok(())
}
