//! GitHub 上的发布，以及每个版本能不能用应用包更新。

use bytes::Bytes;
use futures_util::future::join_all;
use mt_net::NetError;
use serde::Serialize;
use serde_json::Value;

use crate::packages::BASE_API;
use crate::remote::Remote;
use crate::version::{bare, older_than_image, Weight};

pub const API: &str = "https://api.github.com/repos/ZASENJC/mediatree/releases";
const ACCEPT: (&str, &str) = ("accept", "application/vnd.github.v3+json");
const MOST_RELEASES: usize = 30;

/// 本机的应用包平台名。
pub const PLATFORM: &str = if cfg!(target_arch = "aarch64") {
    "linux-arm64"
} else {
    "linux-amd64"
};

/// 更新的两种方式。首个 Rust 版本不做热替换（DIFF-057 的 A 档，ROADMAP R-2）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(serde::Deserialize))]
#[serde(rename_all = "kebab-case")]
pub enum Tier {
    /// B 档：安装应用包后重启服务。
    AppPackage,
    /// C 档：要换整个镜像。
    DockerImageRequired,
}

/// 返回给界面的一个版本。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(serde::Deserialize))]
pub struct VersionEntry {
    pub version: String,
    pub display_version: String,
    pub published_at: String,
    pub html_url: String,
    pub source: String,
    pub update_type: Tier,
    pub size: u64,
    pub requires_image_update: bool,
    pub required_image_version: String,
    pub reason: String,
}

#[derive(Debug, Clone)]
pub struct Release {
    pub entry: VersionEntry,
    pub package: Option<Package>,
    /// 清单没有读到，不能断定这个版本需要换镜像。
    pub unreachable: bool,
}

/// 本机平台的应用包。
#[derive(Debug, Clone)]
pub struct Package {
    pub archive_url: String,
    pub sha256: String,
    pub size: u64,
    /// 清单的原始字节，签名对它计算。
    pub manifest: Bytes,
    pub manifest_version: String,
    pub signature_url: Option<String>,
}

/// 全部发布，新的在前，已经标出要先换镜像的版本。
pub async fn fetch(remote: &Remote, base_version: &str) -> Result<Vec<Release>, NetError> {
    let listed = remote.json(API, &[ACCEPT]).await?;
    let listed = listed
        .as_array()
        .ok_or_else(|| NetError::Upstream("GitHub 返回的版本列表格式不对".to_owned()))?;
    let releases = listed.iter().take(MOST_RELEASES).map(|release| async {
        let manifest = match Assets::of(release).manifest() {
            Some(url) => Some(remote.get(url, &[("accept", "application/json")]).await),
            None => None,
        };
        let manifest = manifest.map(|fetched| fetched.map_err(|error| error.to_string()));
        describe(release, manifest)
    });
    let mut releases = join_all(releases).await;
    releases.sort_by_key(|release| std::cmp::Reverse(Weight::of(&release.entry.version)));
    require_images(&mut releases, base_version);
    Ok(releases)
}

/// 某个版本完整的更新日志，找不到时为空。
pub async fn changelog(remote: &Remote, version: &str) -> String {
    let tag = version.trim();
    let other = if tag.to_lowercase().starts_with('v') {
        bare(tag).to_owned()
    } else {
        format!("v{tag}")
    };
    for candidate in [tag, &other] {
        if tag.is_empty() {
            break;
        }
        let url = format!("{API}/tags/{}", sdk::web::percent_encode(candidate));
        match remote.json(&url, &[ACCEPT]).await {
            Ok(release) => return text(&release, "body").trim().to_owned(),
            Err(error) => tracing::warn!(%error, candidate, "cannot fetch the release notes"),
        }
    }
    String::new()
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

/// 一个发布附带的文件。
struct Assets<'a> {
    files: &'a [Value],
    version: &'a str,
}

impl<'a> Assets<'a> {
    fn of(release: &'a Value) -> Self {
        Self {
            files: release["assets"].as_array().map_or(&[], Vec::as_slice),
            version: bare(text(release, "tag_name")),
        }
    }

    fn named(&self, name: &str) -> Option<&'a str> {
        let file = self.files.iter().find(|file| text(file, "name") == name)?;
        Some(text(file, "browser_download_url")).filter(|url| !url.is_empty())
    }

    /// 先找名字完全相符的，再退而求其次找后缀相符的。
    fn manifest(&self) -> Option<&'a str> {
        let suffix = ".manifest.json";
        let version = self.version;
        self.named(&format!("mediatree-app-{version}{suffix}"))
            .or_else(|| self.named(&format!("mediatree-app-v{version}{suffix}")))
            .or_else(|| {
                let names = self.files.iter().map(|file| text(file, "name"));
                self.named(names.into_iter().find(|name| name.ends_with(suffix))?)
            })
    }

    fn archive_size(&self) -> u64 {
        let archive = |file: &&Value| text(file, "name").ends_with(".tar.gz");
        let archive = self.files.iter().find(archive);
        archive.map_or(0, |file| file["size"].as_u64().unwrap_or(0))
    }

    fn signature(&self) -> Option<&'a str> {
        let url = self.manifest()?;
        let manifest = self
            .files
            .iter()
            .find(|file| text(file, "browser_download_url") == url)?;
        self.named(&format!("{}.sig", text(manifest, "name")))
    }
}

/// `manifest` 是清单内容或读取失败的原因；没有清单文件时为 `None`。
pub fn describe(release: &Value, manifest: Option<Result<Bytes, String>>) -> Release {
    let tag = text(release, "tag_name");
    let assets = Assets::of(release);
    let unreachable = matches!(manifest, Some(Err(_)));
    let mut size = assets.archive_size();
    let (package, reason) = match manifest {
        None => (
            None,
            "此版本没有应用包产物，请使用完整镜像更新。".to_owned(),
        ),
        Some(Err(error)) => (None, format!("应用包 manifest 读取失败: {error}")),
        Some(Ok(raw)) => match serde_json::from_slice(&raw) {
            Ok(manifest) => {
                size = archive_size(&manifest).unwrap_or(size);
                inspect(raw, &manifest, &assets)
            }
            Err(_) => (None, "应用包 manifest 读取失败: 不是有效的 JSON".to_owned()),
        },
    };
    let requires_image = package.is_none();
    Release {
        entry: VersionEntry {
            version: bare(tag).to_owned(),
            display_version: tag.to_owned(),
            published_at: text(release, "published_at").to_owned(),
            html_url: text(release, "html_url").to_owned(),
            source: "github-release".to_owned(),
            update_type: if requires_image {
                Tier::DockerImageRequired
            } else {
                Tier::AppPackage
            },
            size,
            requires_image_update: requires_image,
            required_image_version: String::new(),
            reason,
        },
        package,
        unreachable,
    }
}

/// 本机平台的应用包大小；清单没有分平台时用顶层的。
fn archive_size(manifest: &Value) -> Option<u64> {
    let sizes = [&manifest["archives"][PLATFORM]["size"], &manifest["size"]];
    sizes
        .into_iter()
        .filter_map(Value::as_u64)
        .find(|size| *size > 0)
}

/// 清单里本机能用的应用包，以及给用户看的说明。
fn inspect(raw: Bytes, manifest: &Value, assets: &Assets<'_>) -> (Option<Package>, String) {
    let refuse = |reason: &str| (None, reason.to_owned());
    if !matches!(
        manifest["requires_image_update"],
        Value::Null | Value::Bool(false)
    ) {
        return refuse(text(manifest, "reason"));
    }
    let base_api = &manifest["base_api"];
    if !base_api.is_null() && base_api.as_u64().is_none_or(|needed| needed > BASE_API) {
        return refuse("该应用包需要更新的基础镜像版本，请使用完整镜像更新。");
    }
    let Some(archives) = manifest["archives"].as_object() else {
        return refuse("该版本的应用包格式不适用于当前程序，请使用完整镜像更新。");
    };
    let Some(archive) = archives.get(PLATFORM) else {
        return refuse(&format!(
            "该版本没有适用于 {PLATFORM} 的应用包，请使用完整镜像更新。"
        ));
    };
    let Some(archive_url) = assets.named(text(archive, "archive")) else {
        return refuse("release 中缺少应用包 tar.gz，请使用完整镜像更新。");
    };
    let package = Package {
        archive_url: archive_url.to_owned(),
        sha256: text(archive, "sha256").to_lowercase(),
        size: archive["size"].as_u64().unwrap_or(0),
        manifest: raw,
        manifest_version: text(manifest, "version").to_owned(),
        signature_url: assets.signature().map(str::to_owned),
    };
    (Some(package), text(manifest, "reason").to_owned())
}

/// 从镜像内置版本升级时会跨过“必须换镜像”的版本，就要先换镜像。
fn require_images(releases: &mut [Release], base_version: &str) {
    let mut entries: Vec<_> = releases
        .iter()
        .map(|release| release.entry.clone())
        .collect();
    apply_image_gate(&mut entries, base_version);
    refuse_older(&mut entries, base_version);
    for (release, entry) in releases.iter_mut().zip(entries) {
        if entry.requires_image_update {
            release.package = None;
        }
        release.entry = entry;
    }
}

/// 比镜像旧的版本只能通过换镜像使用。
fn refuse_older(entries: &mut [VersionEntry], base_version: &str) {
    for entry in entries {
        if entry.requires_image_update {
            continue;
        }
        if let Some(reason) = older_than_image(&entry.version, base_version) {
            entry.reason = reason;
            entry.requires_image_update = true;
            entry.update_type = Tier::DockerImageRequired;
        }
    }
}

pub fn apply_image_gate(entries: &mut [VersionEntry], base_version: &str) {
    let base = Weight::of(base_version);
    let image_only: Vec<_> = entries
        .iter()
        .filter(|entry| entry.requires_image_update)
        .map(|entry| (Weight::of(&entry.version), entry.clone()))
        .filter(|(version, _)| *version > base)
        .collect();
    for entry in entries
        .iter_mut()
        .filter(|entry| !entry.requires_image_update)
    {
        let target = Weight::of(&entry.version);
        let mut blocking: Option<&(Weight, VersionEntry)> = None;
        for candidate in image_only.iter().filter(|(version, _)| *version <= target) {
            if blocking.is_none_or(|found| candidate.0 > found.0) {
                blocking = Some(candidate);
            }
        }
        let Some((_, blocking)) = blocking else {
            continue;
        };
        let mut reason = format!(
            "从当前镜像内置版本 {base_version} 升级到 {} 会跨过需要完整镜像更新的 {}，请先执行完整镜像更新。",
            entry.display_version, blocking.display_version
        );
        if !blocking.reason.is_empty() {
            reason = format!("{reason} {}", blocking.reason);
        }
        entry.reason = reason;
        entry.requires_image_update = true;
        entry.update_type = Tier::DockerImageRequired;
        entry.required_image_version.clone_from(&blocking.version);
    }
}
