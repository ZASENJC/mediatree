//! 媒体库：媒体根目录下的每个非隐藏目录是一个库。用法见 `README.md`。
//!
//! 不缓存。新挂载的目录不会产生任何事件，缓存会让它一直不出现；Python 也是每次重新列目录。

use std::path::{absolute, Component, Path, PathBuf};

use mt_store::queries::{get_library_settings, ScraperAvailability};

use crate::platform::{Database, Platform};
use crate::web::{self, Failure};

const DEFAULT_MEDIA_ROOT: &str = "/media";

/// 媒体根目录：先取 host 配置的 `media_root`（清单 `config_keys` 要包含它），再取 `MT_MEDIA_ROOT`。
///
/// 环境变量只能是绝对路径；部署用相对路径时，数据库里的库也是相对写法，只有配置保留了它。
#[must_use]
pub fn media_root(platform: &Platform) -> String {
    let config = platform.config().snapshot();
    let configured = config.string("media_root").filter(|path| !path.is_empty());
    let from_env = || {
        let path = platform.context().media_root.as_ref()?;
        Some(path.to_string_lossy().into_owned())
    };
    configured
        .map(str::to_owned)
        .or_else(from_env)
        .unwrap_or_else(|| DEFAULT_MEDIA_ROOT.to_owned())
}

/// 某一刻的媒体库列表（`settings.get_all_media_roots`）。
#[derive(Debug, Clone)]
pub struct Libraries {
    base: String,
    roots: Vec<String>,
}

impl Libraries {
    /// 列出当前的媒体库；媒体根目录读不到时为空。
    pub async fn discover(platform: &Platform) -> Self {
        let base = media_root(platform);
        let (libraries, unusable) = web::blocking(move || Self::list(base)).await;
        for path in unusable {
            if platform.first_report(&path) {
                tracing::warn!(?path, "目录名不是 UTF-8，不当作媒体库");
            }
        }
        libraries
    }

    /// 媒体库，以及目录名不是 UTF-8 的目录：转换后的路径在磁盘上不存在，也存不进数据库。
    fn list(base: String) -> (Self, Vec<PathBuf>) {
        let entries = std::fs::read_dir(&base).into_iter().flatten().flatten();
        let (mut roots, mut unusable) = (Vec::new(), Vec::new());
        for entry in entries {
            let path = entry.path();
            if entry.file_name().to_string_lossy().starts_with('.') || !path.is_dir() {
                continue;
            }
            match path.into_os_string().into_string() {
                Ok(path) => roots.push(path),
                Err(path) => unusable.push(path.into()),
            }
        }
        roots.sort();
        (Self { base, roots }, unusable)
    }

    /// 媒体根目录，保留配置里的写法。
    #[must_use]
    pub fn base(&self) -> &str {
        &self.base
    }

    /// 每个库的路径，已排序；相对路径的媒体根目录得到相对路径的库。
    #[must_use]
    pub fn roots(&self) -> &[String] {
        &self.roots
    }

    /// 请求所指的库在列表里的写法（`settings.canonical_media_root`），没有这个库时是 `None`。
    ///
    /// 列表为空时任何路径都接受，与 Python 相同。
    pub async fn canonical(&self, requested: &str) -> Option<String> {
        let (libraries, requested) = (self.clone(), requested.to_owned());
        web::blocking(move || libraries.find(&requested)).await
    }

    /// 字面相同优先，其次解析后相同，最后看是不是同一个目录。
    ///
    /// 字面相同必须最先判断，相对路径的库才能保持相对写法。
    fn find(&self, requested: &str) -> Option<String> {
        let requested = requested.trim();
        if requested.is_empty() {
            return None;
        }
        let resolved = resolve(requested);
        if self.roots.is_empty() {
            return Some(if resolved.is_dir() {
                resolved.to_string_lossy().into_owned()
            } else {
                requested.to_owned()
            });
        }
        let known = |wanted: &str| self.roots.iter().find(|root| *root == wanted).cloned();
        known(requested)
            .or_else(|| known(&resolved.to_string_lossy()))
            .or_else(|| {
                let same = |root: &&String| normalise(Path::new(root)) == normalise(&resolved);
                self.roots.iter().find(same).cloned()
            })
            .or_else(|| {
                let target = std::fs::canonicalize(&resolved).ok()?;
                let same = |root: &&String| {
                    std::fs::canonicalize(root).is_ok_and(|candidate| candidate == target)
                };
                self.roots.iter().find(same).cloned()
            })
    }
}

/// 请求里的媒体库必须存在并且启用（`_require_enabled_media_root`），返回它的规范写法。
///
/// 空值 400、未知 404、停用 400。清单的 `storage.read` 要包含 `library_settings`。
pub async fn enabled_library(
    platform: &Platform,
    database: &Database,
    requested: &str,
) -> Result<String, Failure> {
    if requested.is_empty() {
        return Err(Failure::text(400, "media_root required"));
    }
    let libraries = Libraries::discover(platform).await;
    let canonical = libraries.canonical(requested).await;
    if !libraries.roots.is_empty() && canonical.is_none() {
        tracing::warn!(media_root = requested, "请求了未知的媒体库");
        return Err(Failure::text(404, "media_root not found"));
    }
    let media_root = canonical.unwrap_or_else(|| requested.to_owned());
    let wanted = media_root.clone();
    let settings = database
        .read(move |store| {
            let scrapers = ScraperAvailability::default();
            get_library_settings(store.connection(), &wanted, &scrapers)
        })
        .await?;
    if settings.is_some_and(|row| row.integer("enabled") == Some(0)) {
        tracing::warn!(media_root, "请求了已停用的媒体库");
        return Err(Failure::text(400, "media_root disabled"));
    }
    Ok(media_root)
}

/// `Path(raw).expanduser().resolve()`，路径可以不存在。
fn resolve(raw: &str) -> PathBuf {
    let home = || std::env::var_os("HOME").map(PathBuf::from);
    let expanded = match raw.strip_prefix('~') {
        Some("") => home(),
        Some(rest) => rest
            .strip_prefix('/')
            .and_then(|rest| Some(home()?.join(rest))),
        None => None,
    };
    let path = expanded.unwrap_or_else(|| PathBuf::from(raw));
    std::fs::canonicalize(&path)
        .unwrap_or_else(|_| normalise(&absolute(&path).unwrap_or_else(|_| path.clone())))
}

/// 只按字面去掉 `.`、`..` 和多余的斜杠。
fn normalise(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn libraries(roots: &[&str]) -> Libraries {
        Libraries {
            base: "/media".to_owned(),
            roots: roots.iter().map(|root| (*root).to_owned()).collect(),
        }
    }

    #[test]
    fn listing_skips_files_and_hidden_directories() {
        let temp = tempfile::tempdir().unwrap();
        for name in ["b", "a", ".hidden"] {
            std::fs::create_dir(temp.path().join(name)).unwrap();
        }
        std::fs::write(temp.path().join("file"), b"x").unwrap();
        let base = temp.path().to_string_lossy().into_owned();
        let (found, _) = Libraries::list(base.clone());
        assert_eq!(found.roots, [format!("{base}/a"), format!("{base}/b")]);
        let (missing, _) = Libraries::list("/definitely/not/here".to_owned());
        assert!(missing.roots.is_empty());
    }

    #[test]
    fn a_library_is_found_by_text_then_by_path_then_by_directory() {
        let relative = libraries(&["fixtures/media"]);
        assert_eq!(
            relative.find("fixtures/media").as_deref(),
            Some("fixtures/media")
        );
        let known = libraries(&["/media/library"]);
        for spelling in ["/media/library/", "/media//library", "/media/x/../library"] {
            assert_eq!(
                known.find(spelling).as_deref(),
                Some("/media/library"),
                "{spelling}"
            );
        }
        assert_eq!(known.find("/media/other"), None);
        assert_eq!(known.find("  "), None);

        let temp = tempfile::tempdir().unwrap();
        let (real, link) = (temp.path().join("real"), temp.path().join("link"));
        std::fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let linked = libraries(&[&link.to_string_lossy()]);
        assert_eq!(
            linked.find(&real.to_string_lossy()),
            Some(link.to_string_lossy().into_owned())
        );
    }

    #[test]
    fn without_known_libraries_the_request_is_kept() {
        let none = libraries(&[]);
        assert_eq!(none.find("/nowhere").as_deref(), Some("/nowhere"));
    }
}
