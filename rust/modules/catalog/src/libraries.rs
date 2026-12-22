use std::path::{Component, Path, PathBuf};

/// 媒体根目录下的库（`settings.get_all_media_roots`）。
#[derive(Debug, Default)]
pub struct Libraries {
    /// 每个库的路径，保留配置里的写法，已排序。
    pub roots: Vec<String>,
    /// 媒体根目录。
    pub base: String,
    working_dir: PathBuf,
}

impl Libraries {
    /// 列出 `base` 下的非隐藏目录；`base` 不存在时为空。
    pub fn discover(base: String, working_dir: PathBuf) -> Self {
        let entries = std::fs::read_dir(&base).into_iter().flatten().flatten();
        let mut roots: Vec<String> = entries
            .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
            .filter(|entry| entry.path().is_dir())
            .map(|entry| entry.path().to_string_lossy().into_owned())
            .collect();
        roots.sort();
        Self {
            roots,
            base,
            working_dir,
        }
    }

    /// `settings.canonical_media_root`：字面相同优先，其次解析后相同，最后看是不是同一个目录。
    ///
    /// 字面相同必须最先判断，相对路径的库才能保持相对写法。
    pub fn canonical(&self, requested: &str) -> Option<String> {
        let requested = requested.trim();
        if requested.is_empty() {
            return None;
        }
        let resolved = self.resolve(requested);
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

    /// `Path(raw).expanduser().resolve()`，路径可以不存在。
    fn resolve(&self, raw: &str) -> PathBuf {
        let home = || std::env::var_os("HOME").map(PathBuf::from);
        let expanded = match raw.strip_prefix('~') {
            Some("") => home(),
            Some(rest) => rest
                .strip_prefix('/')
                .and_then(|rest| Some(home()?.join(rest))),
            None => None,
        };
        let path = self
            .working_dir
            .join(expanded.unwrap_or_else(|| PathBuf::from(raw)));
        std::fs::canonicalize(&path).unwrap_or_else(|_| normalise(&path))
    }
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

/// `Path(root).name`，没有名字时用原文。
pub fn display_name(root: &str) -> String {
    Path::new(root).file_name().map_or_else(
        || root.to_owned(),
        |name| name.to_string_lossy().into_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn libraries(roots: &[&str]) -> Libraries {
        Libraries {
            roots: roots.iter().map(|root| (*root).to_owned()).collect(),
            base: "/media".to_owned(),
            working_dir: PathBuf::from("/"),
        }
    }

    #[test]
    fn discovery_skips_files_and_hidden_directories() {
        let temp = tempfile::tempdir().unwrap();
        for name in ["b", "a", ".hidden"] {
            std::fs::create_dir(temp.path().join(name)).unwrap();
        }
        std::fs::write(temp.path().join("file"), b"x").unwrap();
        let base = temp.path().to_string_lossy().into_owned();
        let found = Libraries::discover(base.clone(), PathBuf::from("/"));
        assert_eq!(found.roots, [format!("{base}/a"), format!("{base}/b")]);
        let missing = Libraries::discover("/definitely/not/here".to_owned(), PathBuf::from("/"));
        assert!(missing.roots.is_empty());
    }

    #[test]
    fn a_library_is_found_by_text_then_by_path_then_by_directory() {
        let relative = libraries(&["fixtures/media"]);
        assert_eq!(
            relative.canonical("fixtures/media").as_deref(),
            Some("fixtures/media")
        );
        let known = libraries(&["/media/library"]);
        for spelling in ["/media/library/", "/media//library", "/media/x/../library"] {
            assert_eq!(
                known.canonical(spelling).as_deref(),
                Some("/media/library"),
                "{spelling}"
            );
        }
        assert_eq!(known.canonical("/media/other"), None);
        assert_eq!(known.canonical("  "), None);

        let temp = tempfile::tempdir().unwrap();
        let (real, link) = (temp.path().join("real"), temp.path().join("link"));
        std::fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let linked = libraries(&[&link.to_string_lossy()]);
        assert_eq!(
            linked.canonical(&real.to_string_lossy()),
            Some(link.to_string_lossy().into_owned())
        );
    }

    #[test]
    fn without_known_libraries_the_request_is_kept() {
        let none = libraries(&[]);
        assert_eq!(none.canonical("/nowhere").as_deref(), Some("/nowhere"));
    }

    #[test]
    fn names_follow_python_path_name() {
        assert_eq!(display_name("/media/library/"), "library");
        assert_eq!(display_name("/"), "/");
    }
}
