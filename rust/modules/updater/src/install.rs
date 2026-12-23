//! 应用包更新：核对签名、下载、核对摘要、解包、检查内容，最后改写 `current`。
//!
//! 改写 `current` 之前的任何失败或中断都不影响正在使用的版本。

use std::path::Path;
use std::time::Duration;

use mt_fs::{ArchiveError, Limits, Root};
use sdk::web::blocking;
use serde_json::Value;

use crate::download::download;
use crate::packages::{is_name, is_usable, Packages};
use crate::refusal::Refusal;
use crate::releases::{self, Package, PLATFORM};
use crate::remote::Remote;
use crate::signature::Keys;
use crate::status::{Board, Change, APP_PACKAGE};
use crate::version::{self, bare, older_than_image, Installed, Source};

const ACTION: &str = "安装应用包";

/// 一次应用包更新用到的东西。
#[derive(Debug)]
pub struct Installer<'a> {
    pub remote: &'a Remote,
    pub board: &'a Board,
    pub keys: &'a Path,
    pub installed: Installed,
    /// 下载重试的基本间隔。
    pub pause: Duration,
}

impl Installer<'_> {
    /// 装好 `version` 并让它在下次启动时生效。
    pub async fn install(&self, version: &str) -> Result<(), Refusal> {
        if let Some(reason) = older_than_image(version, &self.installed.base) {
            return Err(Refusal::new(400, reason));
        }
        let package = self.find(version).await?;
        let result = self.fetch_and_activate(version, package).await;
        if let Err(refusal) = &result {
            tracing::error!(
                version,
                reason = refusal.message,
                "the app package update failed"
            );
            let staging = self.packages().staging(version);
            let _ = blocking(move || std::fs::remove_dir_all(staging)).await;
            self.report("error", version, (0, 0), &refusal.message);
        }
        result
    }

    fn packages(&self) -> &Packages {
        &self.board.packages
    }

    fn report(&self, status: &str, version: &str, progress: (u64, u64), message: &str) {
        self.board.write(Change {
            status,
            version,
            progress,
            message,
            update_type: APP_PACKAGE,
            logs: None,
        });
    }

    /// 上游不可达、没有这个版本、需要换镜像是三种不同的回答（DIFF-053）。
    async fn find(&self, version: &str) -> Result<Package, Refusal> {
        let releases = releases::fetch(self.remote, &self.installed.base)
            .await
            .map_err(|error| Refusal::upstream("读取 GitHub 版本信息", &error))?;
        let release = releases
            .into_iter()
            .find(|release| release.entry.version == version && is_name(version))
            .ok_or_else(|| Refusal::new(409, format!("未找到版本 {version} 的 release。")))?;
        release.package.ok_or_else(|| {
            let status = if release.unreachable { 502 } else { 409 };
            let reason = match release.entry.reason.as_str() {
                "" => "该版本需要完整镜像更新。",
                reason => reason,
            };
            Refusal::new(status, reason)
        })
    }

    async fn fetch_and_activate(&self, version: &str, package: Package) -> Result<(), Refusal> {
        self.verify_manifest(version, &package).await?;
        let packages = self.packages().clone();
        packages
            .prepare()
            .map_err(|error| Refusal::io(ACTION, &error))?;
        let (archive, size) = (packages.archive(version), package.size);
        let downloading = "正在下载应用包...";
        self.report("downloading", version, (0, size), downloading);
        let progress = |done| self.report("downloading", version, (done, size), downloading);
        let url = &package.archive_url;
        let fetched = download(self.remote, url, size, &archive, self.pause, progress).await;
        let sha256 = match fetched {
            Ok(sha256) => sha256,
            Err(refusal) => {
                // 下了一半的文件没有用，磁盘写满时尤其要还回去。
                let _ = blocking(move || std::fs::remove_file(archive)).await;
                return Err(refusal);
            }
        };
        self.report("verifying", version, (size, size), "正在校验应用包...");
        if sha256 != package.sha256 {
            return Err(Refusal::new(500, "应用包 sha256 校验失败。"));
        }
        self.report("installing", version, (0, 0), "正在安装应用包...");
        let version = version.to_owned();
        let from_base = self.installed.source == Source::Base;
        blocking(move || {
            unpack(&packages, &version)?;
            check(&packages.staging(&version), &version)?;
            packages
                .activate(&version, from_base)
                .map_err(|error| Refusal::io(ACTION, &error))
        })
        .await
    }

    /// 先核对签名，再相信清单里的任何内容。
    async fn verify_manifest(&self, version: &str, package: &Package) -> Result<(), Refusal> {
        let keys = Keys::load(self.keys).map_err(|error| Refusal::io("读取签名公钥", &error))?;
        if keys.is_empty() {
            tracing::warn!("this image has no release keys; the package signature is not checked");
        } else {
            let url = package
                .signature_url
                .as_deref()
                .ok_or_else(|| Refusal::new(500, "该版本的应用包没有签名，已停止更新。"))?;
            let signature = self
                .remote
                .get(url, &[])
                .await
                .map_err(|error| Refusal::upstream("下载应用包签名", &error))?;
            keys.verify(&package.manifest, &String::from_utf8_lossy(&signature))?;
        }
        // 否则旧版本的清单连同它的有效签名可以冒充新版本。
        if bare(&package.manifest_version) != version {
            let found = &package.manifest_version;
            let message = format!("应用包清单的版本不匹配: {found} != {version}");
            return Err(Refusal::new(500, message));
        }
        if package.sha256.len() != 64 || package.size == 0 {
            return Err(Refusal::new(500, "应用包清单不完整，已停止更新。"));
        }
        Ok(())
    }
}

fn unpack(packages: &Packages, version: &str) -> Result<(), Refusal> {
    let failed = |error| Refusal::io(ACTION, &error);
    let staging = packages.staging(version);
    match std::fs::remove_dir_all(&staging) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(failed(error)),
        _ => {}
    }
    std::fs::create_dir_all(&staging).map_err(failed)?;
    let root = Root::new(&staging).map_err(|error| failed(std::io::Error::other(error)))?;
    let unpacked = mt_fs::extract_file(packages.archive(version), &root, Limits::default());
    unpacked.map(drop).map_err(|error| match error {
        ArchiveError::Io(error) => failed(error),
        ArchiveError::PathEscape { name, .. } | ArchiveError::SymlinkEscape { name, .. } => {
            Refusal::new(
                500,
                format!("Archive member escapes target directory: {name}"),
            )
        }
        ArchiveError::ForbiddenMemberType { name, .. } => {
            Refusal::new(500, format!("Archive member type is not allowed: {name}"))
        }
        error => {
            tracing::error!(%error, "refused an app package");
            Refusal::new(500, "应用包内容超出允许的大小或数量，已停止更新。")
        }
    })
}

/// 解包后的目录必须能在本机启动，而且正是要装的版本。
fn check(directory: &Path, version: &str) -> Result<(), Refusal> {
    if !is_usable(directory) {
        return Err(Refusal::new(
            500,
            "应用包结构无效，缺少 bin/mt-host、frontend/dist/index.html、VERSION 或适用的 manifest.json。",
        ));
    }
    let found = version::read(&directory.join("VERSION")).unwrap_or_default();
    if bare(&found) != version {
        let found = bare(&found);
        return Err(Refusal::new(
            500,
            format!("应用包版本不匹配: {found} != {version}"),
        ));
    }
    let manifest = std::fs::read(directory.join("manifest.json")).unwrap_or_default();
    let manifest: Value = serde_json::from_slice(&manifest).unwrap_or_default();
    let platform = manifest["platform"].as_str().unwrap_or_default();
    if platform != PLATFORM {
        return Err(Refusal::new(
            500,
            format!("应用包平台不匹配: {platform} != {PLATFORM}"),
        ));
    }
    Ok(())
}
