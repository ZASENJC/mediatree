//! `data/releases/`: the installed application packages, which one is to run, and how its
//! first start went.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::logs::{say, LogLevel};
use crate::version::weight;

const CURRENT: &str = "current";
const PREVIOUS: &str = "previous";
/// The version that did not work, and on a second line why. The updater reports it to the
/// user, and deletes the file when the user chooses a version.
const FAILED: &str = "failed";
/// `<version> <attempts>` while a version has yet to prove itself, then `<version> ok`.
/// While an attempt is under way, the machine's boot ID follows. Deleted by the updater
/// together with [`FAILED`].
const STARTING: &str = "starting";
const WORKS: &str = "ok";
/// How the updater names the application of the image in [`PREVIOUS`].
const BASE: &str = "__base__";
/// Changes whenever the machine starts, but not with the container.
const BOOT_ID: &str = "/proc/sys/kernel/random/boot_id";
/// A version that has not worked after this many starts is given up.
pub(crate) const ATTEMPTS: u32 = 3;

/// The runtime environment this image offers. A package that needs a newer one is not started.
const BASE_API: u64 = 2;
const MANIFEST: &str = "manifest.json";
const PROGRAM: &str = "bin/mt-host";
/// Without them an application is not started.
const NEEDED: [&str; 3] = [PROGRAM, "VERSION", "frontend/dist/index.html"];
const PLATFORM: &str = if cfg!(target_arch = "aarch64") {
    "linux-arm64"
} else {
    "linux-amd64"
};

/// The application to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Choice {
    pub(crate) dir: PathBuf,
    /// The name of the package; `None` for the application of the image.
    pub(crate) package: Option<String>,
}

/// How the first start of a version is going.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Progress {
    /// Started this many times, never successfully.
    Attempts(u32),
    /// It has worked before, so later trouble is no reason to leave it, unless its files are
    /// damaged.
    Works,
}

#[derive(Debug, Clone)]
pub(crate) struct Releases {
    dir: PathBuf,
    base: PathBuf,
    /// Empty where the system has none.
    boot: String,
    /// What the disk refused to record, so that a full one cannot cause endless attempts.
    unrecorded: Option<(String, Progress)>,
    unrecorded_failures: Vec<String>,
}

impl Releases {
    pub(crate) fn new(data_dir: &Path, base: &Path) -> Self {
        Self {
            dir: data_dir.join("releases"),
            base: base.to_path_buf(),
            boot: first_line(Path::new(BOOT_ID)),
            unrecorded: None,
            unrecorded_failures: Vec::new(),
        }
    }

    /// The rules of `docker/entrypoint.sh`: `current`, else `previous`, which then becomes
    /// `current`, else the image. A newer image is preferred to either. Unlike there, the
    /// image also runs when there is no `current` at all (DIFF-127): that is how the updater
    /// and [`Self::give_up`] go back to it, while `previous` still names what was left.
    pub(crate) fn choose(&self) -> Choice {
        let base = Choice {
            dir: self.base.clone(),
            package: None,
        };
        if self.is_missing(CURRENT) {
            return base;
        }
        let base_version = first_line(&self.base.join("VERSION"));
        for pointer in [CURRENT, PREVIOUS] {
            let name = self.read(pointer);
            if !self.may_run(&name) {
                continue;
            }
            let dir = self.dir.join(&name);
            let version = first_line(&dir.join("VERSION"));
            if !base_version.is_empty() && weight(&base_version) > weight(&version) {
                return base;
            }
            let is_current = pointer == CURRENT || self.write(CURRENT, &name);
            // After falling back to it, what is left to go back to is the image.
            if is_current && self.read(PREVIOUS) == name {
                self.write(PREVIOUS, BASE);
            }
            return Choice {
                dir,
                package: Some(name),
            };
        }
        base
    }

    /// Whether `name` is an installed package for this image that has not been given up.
    fn may_run(&self, name: &str) -> bool {
        is_version_name(name)
            && !self.has_failed(name)
            && !self.is_exhausted(name)
            && is_application(&self.dir.join(name))
    }

    fn has_failed(&self, name: &str) -> bool {
        self.read(FAILED) == name || self.unrecorded_failures.iter().any(|failed| failed == name)
    }

    fn is_exhausted(&self, name: &str) -> bool {
        matches!(self.progress(name), Progress::Attempts(ATTEMPTS..))
    }

    /// The version in use, if it has had all its attempts and nothing followed from it yet.
    pub(crate) fn exhausted(&self) -> Option<String> {
        let current = self.read(CURRENT);
        (self.is_exhausted(&current) && !self.has_failed(&current)).then_some(current)
    }

    /// The version in use and its first damaged file, if that keeps it from being chosen.
    /// A package without the program is one for the Python image.
    pub(crate) fn unreadable(&self) -> Option<(String, &'static str)> {
        let current = self.read(CURRENT);
        if !is_version_name(&current) || self.has_failed(&current) {
            return None;
        }
        let dir = self.dir.join(&current);
        let is_there = |file: &&str| dir.join(file).is_file();
        if !is_there(&PROGRAM) {
            return None;
        }
        let file = if manifest(&dir).is_object() {
            NEEDED.into_iter().find(|file| !is_there(file))?
        } else {
            MANIFEST
        };
        Some((current, file))
    }

    pub(crate) fn progress(&self, package: &str) -> Progress {
        let record = std::fs::read_to_string(self.dir.join(STARTING)).unwrap_or_default();
        let record: Vec<&str> = record.split_whitespace().collect();
        let recorded: u32 = match record[..] {
            [name, WORKS] if name == package => return Progress::Works,
            [name, attempts] if name == package => attempts.parse().unwrap_or_default(),
            [name, attempts, boot] if name == package => {
                let attempts: u32 = attempts.parse().unwrap_or_default();
                // The version did not end by itself: the machine stopped under it.
                attempts.saturating_sub(u32::from(boot != self.boot))
            }
            _ => 0,
        };
        match &self.unrecorded {
            Some((name, progress)) if name == package => *progress,
            _ => Progress::Attempts(recorded),
        }
    }

    /// Counts a start that is about to happen. Its end is to be [recorded](Self::record).
    pub(crate) fn begin(&mut self, package: &str, attempt: u32) {
        let text = format!("{attempt} {}", self.boot);
        self.write_progress(package, Progress::Attempts(attempt), &text);
    }

    /// Whether it could be written down. It counts for this process either way.
    pub(crate) fn record(&mut self, package: &str, progress: Progress) -> bool {
        let text = match progress {
            Progress::Attempts(attempts) => attempts.to_string(),
            Progress::Works => WORKS.to_string(),
        };
        self.write_progress(package, progress, &text)
    }

    /// Changes nothing but the time of the record, see [`Self::last_sign`].
    pub(crate) fn touch(&self) {
        let record = std::fs::read_to_string(self.dir.join(STARTING)).unwrap_or_default();
        self.write(STARTING, record.trim());
    }

    fn write_progress(&mut self, package: &str, progress: Progress, text: &str) -> bool {
        let written = self.write(STARTING, &format!("{package} {text}"));
        self.unrecorded = (!written).then(|| (package.to_string(), progress));
        written
    }

    pub(crate) fn is_writable(&self) -> bool {
        // Not the record itself: the version may be writing that at this moment.
        let probe = "starting.probe";
        let writable = self.write(probe, "");
        let _ = std::fs::remove_file(self.dir.join(probe));
        writable
    }

    /// When the record last changed. A version that is busy for a good reason touches it.
    pub(crate) fn last_sign(&self) -> Option<SystemTime> {
        let record = std::fs::metadata(self.dir.join(STARTING)).ok()?;
        record.modified().ok()
    }

    /// Leaves `package` for good. The next choice is `previous`, or the image.
    pub(crate) fn give_up(&mut self, package: &str, reason: &str) {
        self.record(package, Progress::Attempts(ATTEMPTS));
        // Only the first failure is reported: that is the version the user asked for, and
        // what is fallen back to may fail as well.
        if self.read(FAILED).is_empty() && !self.write(FAILED, &format!("{package}\n{reason}")) {
            self.unrecorded_failures.push(package.to_string());
        }
        let previous = self.read(PREVIOUS);
        if self.may_run(&previous) {
            self.write(CURRENT, &previous);
        } else if let Err(error) = std::fs::remove_file(self.dir.join(CURRENT)) {
            if error.kind() != std::io::ErrorKind::NotFound {
                say(
                    LogLevel::Error,
                    &format!("无法删除 releases/{CURRENT}：{error}"),
                );
            }
        }
    }

    /// A file that is there but cannot be read is not missing.
    fn is_missing(&self, name: &str) -> bool {
        let found = std::fs::symlink_metadata(self.dir.join(name));
        found.is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    }

    fn read(&self, name: &str) -> String {
        first_line(&self.dir.join(name))
    }

    /// Whether it worked. A lost record must not keep the application from starting.
    fn write(&self, name: &str, text: &str) -> bool {
        let written = mt_fs::Root::new(&self.dir)
            .and_then(|root| root.resolve_for_create(name))
            .map_err(|error| error.to_string())
            .and_then(|file| {
                let text = format!("{text}\n");
                mt_fs::write_atomic(&file, text.as_bytes()).map_err(|error| error.to_string())
            });
        if let Err(error) = &written {
            say(
                LogLevel::Error,
                &format!("无法写入 releases/{name}：{error}"),
            );
        }
        written.is_ok()
    }
}

/// The first line without any white space; empty when there is no such file.
fn first_line(path: &Path) -> String {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let line = text.lines().next().unwrap_or_default();
    line.split_whitespace().collect()
}

/// `v1.2`, `1.2.03`, `1.2.3-beta.1`: what the updater installs. Anything else could lead
/// out of the directory.
fn is_version_name(name: &str) -> bool {
    let name = name.strip_prefix('v').unwrap_or(name);
    let (numbers, suffix) = match name.find(['-', '_']) {
        Some(at) => (&name[..at], Some(&name[at + 1..])),
        None => (name, None),
    };
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    let allowed = |byte: u8| byte.is_ascii_alphanumeric() || b"._-".contains(&byte);
    (2..=4).contains(&numbers.split('.').count())
        && numbers.split('.').all(digits)
        && suffix.is_none_or(|suffix| {
            suffix.starts_with(|first: char| first.is_ascii_alphanumeric())
                && suffix.bytes().all(allowed)
        })
}

fn manifest(dir: &Path) -> Value {
    let manifest = std::fs::read(dir.join(MANIFEST)).unwrap_or_default();
    serde_json::from_slice(&manifest).unwrap_or_default()
}

/// The first file of the application in `dir` that is not what its manifest says. Reads all
/// of them, which takes a moment.
pub(crate) fn damaged_file(dir: &Path) -> Option<String> {
    let manifest = manifest(dir);
    let mut files = manifest["files"].as_object()?.iter();
    let damaged = files.find(|(name, expected)| {
        let actual = sha256(&dir.join(name)).ok();
        actual.as_deref() != expected.as_str()
    });
    damaged.map(|(name, _)| name.clone())
}

/// The files that the manifest of the application in `dir` names, but that are not there.
pub(crate) fn absent_files(dir: &Path) -> Vec<String> {
    let manifest = manifest(dir);
    let files = manifest["files"].as_object().into_iter().flatten();
    files
        .filter(|(name, _)| !dir.join(name).is_file())
        .map(|(name, _)| name.clone())
        .collect()
}

fn sha256(file: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(file)?;
    let mut hash = Sha256::new();
    let mut part = vec![0; 1 << 16];
    loop {
        match file.read(&mut part)? {
            0 => return Ok(format!("{:x}", hash.finalize())),
            read => hash.update(&part[..read]),
        }
    }
}

/// Whether `dir` holds an application this image can start. A Python package is none.
fn is_application(dir: &Path) -> bool {
    let manifest = manifest(dir);
    NEEDED.iter().all(|file| dir.join(file).is_file())
        && manifest["platform"] == PLATFORM
        && manifest["base_api"]
            .as_u64()
            .is_some_and(|needed| needed <= BASE_API)
}

#[cfg(test)]
mod tests;
