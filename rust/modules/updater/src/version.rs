//! 版本比较，以及当前安装的是什么版本。

use std::path::{Path, PathBuf};

use serde::Serialize;

pub const UNKNOWN: &str = "unknown";

/// 版本号的前三段，按十进制解析（DIFF-056）；段数不同时按 Python 元组比较，`1.1` 小于 `1.1.0`。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Weight(Vec<u64>);

impl Weight {
    pub fn of(version: &str) -> Self {
        let core = bare(version.trim()).split('-').next().unwrap_or_default();
        let parsed = core.split('.').take(3).map(str::parse);
        Self(
            parsed
                .collect::<Result<_, _>>()
                .unwrap_or_else(|_| vec![0; 3]),
        )
    }

    /// 解析不出来的版本，不能拿来判断新旧。
    pub fn is_unknown(&self) -> bool {
        self.0 == [0, 0, 0]
    }
}

/// 去掉开头的 `v`。
pub fn bare(version: &str) -> &str {
    version.trim_start_matches(['v', 'V'])
}

/// `version` 比镜像内置的 `image` 旧时，为什么不能换过去：host 总是运行较新的一个（DIFF-142）。
pub fn older_than_image(version: &str, image: &str) -> Option<String> {
    (Weight::of(image) > Weight::of(version)).then(|| {
        format!(
            "{version} 比镜像内置的 {image} 旧，换过去之后运行的仍是 {image}。\
             要使用 {version}，请把 Docker 镜像换成 {version} 或更早的版本。"
        )
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Source {
    Base,
    AppPackage,
    DockerImage,
}

/// 当前运行的版本和镜像内置的版本。
#[derive(Debug, Clone)]
pub struct Installed {
    pub runtime: String,
    pub base: String,
    pub source: Source,
}

impl Installed {
    /// 用户看到的版本：两者中较新的。
    pub fn effective(&self) -> &str {
        if self.image_is_newer() {
            &self.base
        } else {
            &self.runtime
        }
    }

    fn image_is_newer(&self) -> bool {
        Weight::of(&self.base) > Weight::of(&self.runtime)
    }

    pub fn overlay_active(&self) -> bool {
        self.source == Source::AppPackage
    }

    pub fn overlay_is_outdated(&self) -> bool {
        self.overlay_active() && self.image_is_newer()
    }

    pub fn note(&self) -> String {
        let (effective, runtime, base) = (self.effective(), &self.runtime, &self.base);
        let done = format!("当前已更新到 {effective}。");
        if self.overlay_is_outdated() {
            format!("{done}运行中的应用包仍是 {runtime}，镜像内置版本是 {base}。")
        } else if effective == UNKNOWN || (self.overlay_active() && base == UNKNOWN) {
            String::new()
        } else if self.overlay_active() && Weight::of(runtime) > Weight::of(base) {
            format!("{done}镜像内置版本为 {base}。")
        } else {
            done
        }
    }
}

/// 从哪里读版本。环境变量与 host 用的相同。
#[derive(Debug, Clone)]
pub struct Locations {
    pub app: PathBuf,
    pub base: PathBuf,
    pub version_file: Option<PathBuf>,
    /// `MEDIATREE_APP_SOURCE`。
    pub source: Option<String>,
}

impl Locations {
    pub fn installed(&self, releases: &Path) -> Installed {
        let (app, base) = (self.app.join("VERSION"), self.base.join("VERSION"));
        let file = self.version_file.as_deref();
        let source = match self.source.as_deref() {
            Some("base") => Source::Base,
            Some("app-package") => Source::AppPackage,
            Some("docker-image") => Source::DockerImage,
            _ if app.exists() && self.app.starts_with(releases) => Source::AppPackage,
            _ => Source::Base,
        };
        Installed {
            runtime: first_version([Some(&app), file, Some(&base)]),
            base: first_version([Some(&base), file, None]),
            source,
        }
    }
}

fn first_version(files: [Option<&Path>; 3]) -> String {
    files
        .into_iter()
        .flatten()
        .filter_map(read)
        .next()
        .unwrap_or_else(|| UNKNOWN.to_owned())
}

pub fn read(file: &Path) -> Option<String> {
    let text = std::fs::read_to_string(file).ok()?;
    let version = text.trim();
    (!version.is_empty()).then(|| version.to_owned())
}
