//! Library roots, their canonicalisation, and the "is this library usable?" gate.
//!
//! Python derives the root list from the filesystem rather than the database
//! (`config.py:114`): every real, non-dot directory under `settings.media_root` is
//! a library. Three behaviours follow from that and they are **not** symmetric:
//!
//! * `/api/folders` takes `media_root` straight to the query — an unknown root
//!   answers `{"tree": []}`, never an error (`folder_tree_missing_root.json`);
//! * `/api/folder/specials` runs `_require_enabled_media_root` first, which
//!   answers `400 media_root required`, `404 media_root not found` or
//!   `400 media_root disabled`;
//! * `/api/media-roots` and `/api/setup/status` publish the list itself.
//!
//! The card keeps the filesystem walk in [`discover_library_roots`] and passes the
//! resulting list around as plain strings. That is what makes the DIFF-021 folder
//! tree testable without creating `/media/library` on the build machine: a test
//! supplies the two roots the golden database was generated with.

use std::path::{Component, Path, PathBuf};

/// `settings.get_all_media_roots()` (`config.py:114-122`).
///
/// Returns `[]` when the base is missing or is not a directory, skips hidden
/// names, and sorts by path (Python sorts `Path` objects, which compares their
/// string form).
#[must_use]
pub fn discover_library_roots(base: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(base) else {
        return Vec::new();
    };
    if !base.is_dir() {
        return Vec::new();
    }
    let mut roots: Vec<String> = entries
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| !name.starts_with('.'))
        .map(|name| base.join(name).to_string_lossy().into_owned())
        .collect();
    roots.sort();
    roots
}

/// Why a `media_root` cannot be used by a route that requires an enabled library.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaRootError {
    /// `media_root` was empty (`400 media_root required`).
    Required,
    /// The root is not one of the known libraries (`404 media_root not found`).
    NotFound,
    /// The library's `library_settings.enabled` is `0` (`400 media_root disabled`).
    Disabled,
}

impl MediaRootError {
    /// The status and detail text Python raises for this case.
    #[must_use]
    pub fn status_and_detail(self) -> (u16, &'static str) {
        match self {
            MediaRootError::Required => (400, "media_root required"),
            MediaRootError::NotFound => (404, "media_root not found"),
            MediaRootError::Disabled => (400, "media_root disabled"),
        }
    }
}

/// `settings.canonical_media_root()` (`config.py:124-155`).
///
/// The order is Python's:
///
/// 1. the requested string is already one of the roots → keep it verbatim (this
///    is what keeps the relative `fixtures/media` in the A6 corpus relative);
/// 2. the *resolved* form is one of the roots → return that root;
/// 3. the normalised forms compare equal → return the root;
/// 4. same file on disk (symlink/alias) → return the root.
///
/// Step 1 matters: `str(Path(root))` in Python never strips a trailing slash or a
/// relative prefix, so an exact string match must win before any resolution.
///
/// `cwd` is passed in rather than read from the process, so a test gets the same
/// answer on every machine (06 red line 4).
#[must_use]
pub fn canonical_media_root(requested: &str, roots: &[String], cwd: &Path) -> Option<String> {
    let requested = requested.trim();
    if requested.is_empty() {
        return None;
    }
    if roots.is_empty() {
        // Python returns the resolved path when it exists, else the raw string.
        let resolved = resolve_path(requested, cwd);
        return Some(if resolved.is_dir() {
            resolved.to_string_lossy().into_owned()
        } else {
            requested.to_owned()
        });
    }
    if roots.iter().any(|root| root == requested) {
        return Some(requested.to_owned());
    }
    let resolved = resolve_path(requested, cwd);
    let resolved_text = resolved.to_string_lossy().into_owned();
    if roots.iter().any(|root| root == &resolved_text) {
        return Some(resolved_text);
    }
    let normalised = normalise_normcase(&resolved_text);
    if let Some(root) = roots
        .iter()
        .find(|root| normalise_normcase(root) == normalised)
    {
        return Some(root.clone());
    }
    // Step 4: the same directory reached through a symlink or another spelling.
    // `Path::canonicalize` is the closest std equivalent of `os.path.samefile`
    // (it resolves the final component too, which `samefile` also does).
    let canonical = std::fs::canonicalize(&resolved).ok();
    if let Some(canonical) = canonical {
        for root in roots {
            if std::fs::canonicalize(root)
                .map(|candidate| candidate == canonical)
                .unwrap_or(false)
            {
                return Some(root.clone());
            }
        }
    }
    None
}

/// `Path(raw).expanduser().resolve()` without requiring the path to exist.
fn resolve_path(raw: &str, cwd: &Path) -> PathBuf {
    let expanded = expand_user(raw);
    let path = Path::new(&expanded);
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    };
    // `resolve()` resolves symlinks of the parts that exist and normalises the
    // rest; `canonicalize` fails outright when the path is missing, so it is only
    // the first choice.
    std::fs::canonicalize(&absolute).unwrap_or_else(|_| normalise_lexically(&absolute))
}

/// `Path.expanduser()` for the one form that matters here (`~` and `~/…`).
fn expand_user(raw: &str) -> String {
    if raw == "~" {
        return std::env::var("HOME").unwrap_or_else(|_| raw.to_owned());
    }
    match raw.strip_prefix("~/") {
        Some(rest) => match std::env::var("HOME") {
            Ok(home) => format!("{home}/{rest}"),
            Err(_) => raw.to_owned(),
        },
        None => raw.to_owned(),
    }
}

/// Lexical `..` / `.` removal without touching the filesystem.
fn normalise_lexically(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// `os.path.normcase(os.path.normpath(...))`.
///
/// On POSIX `normcase` is the identity, and `normpath` collapses `//` and `..`.
/// Reproducing the POSIX half is enough for the containers this ships in; the
/// Windows half would need `to_ascii_lowercase`, which is deliberately *not* done
/// because the module never runs there (03 §2 platform list).
fn normalise_normcase(raw: &str) -> String {
    let mut out = String::new();
    let mut previous_was_separator = false;
    for character in raw.chars() {
        if character == '/' {
            if !previous_was_separator {
                out.push('/');
            }
            previous_was_separator = true;
        } else {
            out.push(character);
            previous_was_separator = false;
        }
    }
    // Collapse a trailing slash except for the root itself.
    if out.len() > 1 && out.ends_with('/') {
        out.pop();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_match_wins_before_resolution() {
        let roots = vec!["fixtures/media".to_owned(), "fixtures/db".to_owned()];
        assert_eq!(
            canonical_media_root("fixtures/media", &roots, Path::new("/nonexistent")),
            Some("fixtures/media".to_owned())
        );
    }

    #[test]
    fn unknown_root_is_none() {
        let roots = vec!["/media/library".to_owned()];
        assert_eq!(
            canonical_media_root("/media/other", &roots, Path::new("/")),
            None
        );
    }

    #[test]
    fn empty_root_list_passes_the_request_through() {
        let roots: Vec<String> = Vec::new();
        assert_eq!(
            canonical_media_root("/nowhere", &roots, Path::new("/")),
            Some("/nowhere".to_owned())
        );
    }

    #[test]
    fn trailing_slash_still_matches() {
        let roots = vec!["/media/library".to_owned()];
        assert_eq!(
            canonical_media_root("/media/library/", &roots, Path::new("/")),
            Some("/media/library".to_owned())
        );
    }

    #[test]
    fn empty_request_is_none() {
        let roots = vec!["/media/library".to_owned()];
        assert_eq!(canonical_media_root("   ", &roots, Path::new("/")), None);
    }

    #[test]
    fn error_texts_match_python() {
        assert_eq!(
            MediaRootError::Required.status_and_detail(),
            (400, "media_root required")
        );
        assert_eq!(
            MediaRootError::NotFound.status_and_detail(),
            (404, "media_root not found")
        );
        assert_eq!(
            MediaRootError::Disabled.status_and_detail(),
            (400, "media_root disabled")
        );
    }

    #[test]
    fn discovery_skips_missing_base_and_hidden_dirs() {
        assert!(discover_library_roots(Path::new("/definitely/not/here")).is_empty());
        let temp = tempfile::tempdir().expect("temp dir");
        std::fs::create_dir(temp.path().join("b")).expect("mkdir");
        std::fs::create_dir(temp.path().join("a")).expect("mkdir");
        std::fs::create_dir(temp.path().join(".hidden")).expect("mkdir");
        std::fs::write(temp.path().join("file"), b"x").expect("write");
        let roots = discover_library_roots(temp.path());
        let names: Vec<String> = roots
            .iter()
            .map(|root| {
                Path::new(root)
                    .file_name()
                    .expect("a name")
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(names, ["a", "b"]);
    }
}
