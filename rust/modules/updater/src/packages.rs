//! `data/releases/` 与 `data/updates/`：已安装的应用包、指针和清理。
//!
//! `current` 决定下次启动用哪个版本，改写它是一次更新唯一的提交点。

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use mt_fs::Root;
use regex::Regex;
use rustix::fs::{renameat_with, RenameFlags, CWD};
use rustix::io::Errno;
use serde_json::Value;

use crate::releases::PLATFORM;
use crate::version::{self, bare, older_than_image};

/// 本程序的镜像提供的运行环境版本。
pub const BASE_API: u64 = 2;
/// `previous` 指向镜像内置版本时的值。
pub const BASE: &str = "__base__";
const STAGING: &str = ".staging";
/// host 写在 `releases/` 里的文件：启动失败而被退回的版本，以及正在尝试启动的版本。
const FAILED: &str = "failed";
const STARTING: &str = "starting";
/// 比 host 的 5 分钟长一些。新版本有正当理由忙着时，host 会更新记录的修改时间。
const TRIAL_LIMIT: Duration = Duration::from_secs(6 * 60);

static NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^v?[0-9]+(?:\.[0-9]+){1,3}(?:[-_][A-Za-z0-9][A-Za-z0-9._-]*)?$")
        .expect("a valid pattern")
});

#[derive(Debug, Clone)]
pub struct Packages {
    pub releases: PathBuf,
    pub updates: PathBuf,
    pub base: PathBuf,
}

/// 清理掉的目录和压缩包。
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Removed {
    pub release_dirs: Vec<String>,
    pub archives: Vec<String>,
}

impl Packages {
    pub fn new(data: &Path, base: PathBuf) -> Self {
        Self {
            releases: data.join("releases"),
            updates: data.join("updates"),
            base,
        }
    }

    pub fn prepare(&self) -> io::Result<()> {
        fs::create_dir_all(&self.releases)?;
        fs::create_dir_all(&self.updates)
    }

    pub fn staging(&self, version: &str) -> PathBuf {
        self.releases.join(format!("{version}{STAGING}"))
    }

    pub fn archive(&self, version: &str) -> PathBuf {
        self.updates.join(format!("mediatree-app-{version}.tar.gz"))
    }

    /// `current` 或 `previous` 的内容，没有时为空。
    pub fn pointer(&self, name: &str) -> String {
        version::read(&self.releases.join(name)).unwrap_or_default()
    }

    /// 写临时文件再改名：断电后要么是旧值，要么是新值。
    pub fn point(&self, name: &str, value: &str) -> io::Result<()> {
        let root = Root::new(&self.releases).map_err(io::Error::other)?;
        let target = root.resolve_for_create(name).map_err(io::Error::other)?;
        mt_fs::write_atomic_with(&target, 0o644, |file| {
            io::Write::write_all(file, format!("{}\n", value.trim()).as_bytes())
        })
    }

    fn installed(&self, version: &str) -> bool {
        is_name(version) && is_usable(&self.releases.join(version))
    }

    /// 上一个版本还在，却不能换回去的原因。
    pub fn rollback_note(&self) -> Option<String> {
        let previous = self.pointer("previous");
        let note = older_than_image(&previous, &self.base_version());
        note.filter(|_| self.installed(&previous))
    }

    /// 能回滚到的版本：[`BASE`] 或一个已安装的、不比镜像旧的版本，以及它的版本号。
    pub fn rollback_target(&self) -> Option<(String, String)> {
        let previous = self.pointer("previous");
        if previous == BASE {
            return is_usable(&self.base).then(|| (previous, self.base_version()));
        }
        let usable = self.installed(&previous) && self.rollback_note().is_none();
        usable.then(|| (previous.clone(), previous))
    }

    pub fn base_version(&self) -> String {
        version::read(&self.base.join("VERSION"))
            .map_or_else(String::new, |version| bare(&version).to_owned())
    }

    /// 不能用、已被 host 自动退回的版本和原因：文件的第一行和第二行。
    /// 镜像后来换成了更新的，或者运行的就是它，就不用再提了。
    pub fn taken_back(&self, running: &str) -> Option<(String, String)> {
        let text = fs::read_to_string(self.releases.join(FAILED)).ok()?;
        let mut lines = text.lines().map(|line| line.trim().to_owned());
        let version = lines.next().filter(|version| !version.is_empty())?;
        let outdated = older_than_image(&version, &self.base_version()).is_some();
        let reason = lines.next().unwrap_or_default();
        (version != running && !outdated).then_some((version, reason))
    }

    /// host 是否还没有确认 `version` 能正常工作。它确认之后写 `<版本> ok`；磁盘写满时写不进去，
    /// 那么过了它的时限还没有退回，就是确认了。
    pub fn is_on_trial(&self, version: &str) -> bool {
        let file = self.releases.join(STARTING);
        let record = fs::read_to_string(&file).unwrap_or_default();
        let mut words = record.split_whitespace();
        let changed = fs::metadata(&file).and_then(|found| found.modified());
        let age = changed.ok().and_then(|at| at.elapsed().ok());
        words.next() == Some(version)
            && words.next() != Some("ok")
            && age.is_none_or(|age| age < TRIAL_LIMIT)
    }

    /// 换版本之前清掉上一次的启动记录，让 host 重新计数。
    fn forget_attempts(&self) -> io::Result<()> {
        for name in [FAILED, STARTING] {
            remove_file(&self.releases.join(name))?;
        }
        Ok(())
    }

    /// 启用已经解包到暂存目录的版本。`from_base` 表示正在运行的是镜像内置版本，
    /// 这时 `current` 可能还指向一个更旧的应用包。
    pub fn activate(&self, version: &str, from_base: bool) -> io::Result<()> {
        self.activate_with(version, from_base, &|directory| {
            Ok(rustix::fs::syncfs(fs::File::open(directory)?)?)
        })
    }

    /// `sync` 把目录所在的磁盘落盘。
    pub fn activate_with(
        &self,
        version: &str,
        from_base: bool,
        sync: &dyn Fn(&Path) -> io::Result<()>,
    ) -> io::Result<()> {
        let staging = self.staging(version);
        // 先落盘再改名和改指针，否则断电后指针可能指向空文件。
        sync(&staging)?;
        let replaced = self.move_in(version)?;
        sync(&self.releases)?;
        let current = self.pointer("current");
        if from_base {
            self.point("previous", BASE)?;
        } else if current != version && self.installed(&current) {
            self.point("previous", &current)?;
        }
        self.forget_attempts()?;
        self.point("current", version)?;
        // 改名落盘之后才能删。删不干净也不算失败，以后清理时再删。
        if let Some(Err(error)) = replaced.map(fs::remove_dir_all) {
            tracing::warn!(%error, version, "cannot remove the replaced copy of a version");
        }
        Ok(())
    }

    /// 同一版本重装时新旧目录原子地互换，中断后 `current` 指向的始终是完整的一份。
    /// 返回换下的旧目录。
    fn move_in(&self, version: &str) -> io::Result<Option<PathBuf>> {
        let (staging, target) = (self.staging(version), self.releases.join(version));
        if !target.exists() {
            return fs::rename(staging, target).map(|()| None);
        }
        match renameat_with(CWD, &staging, CWD, &target, RenameFlags::EXCHANGE) {
            Ok(()) => Ok(Some(staging)),
            // 个别文件系统不支持互换。
            Err(Errno::INVAL | Errno::NOSYS | Errno::NOTSUP) => {
                self.move_in_twice(version).map(Some)
            }
            Err(error) => Err(error.into()),
        }
    }

    /// 分两次改名，返回旧目录的新位置。断在中间时这个版本暂时不存在，host 会用上一个版本；
    /// 先删旧目录的话，断电后剩下的残缺目录可能仍被当成能用的。
    pub fn move_in_twice(&self, version: &str) -> io::Result<PathBuf> {
        let (staging, target) = (self.staging(version), self.releases.join(version));
        // 这个名字也会被当作暂存目录清理。
        let replaced = self.staging(&format!("{version}-old"));
        match fs::remove_dir_all(&replaced) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => fs::rename(&target, &replaced)?,
        }
        if let Err(error) = fs::rename(staging, &target) {
            fs::rename(&replaced, &target)?;
            return Err(error);
        }
        Ok(replaced)
    }

    /// 切换到 [`Self::rollback_target`]。`from_base` 同 [`Self::activate`]。
    pub fn switch_back(&self, target: &str, from_base: bool) -> io::Result<()> {
        let current = self.pointer("current");
        if from_base {
            self.point("previous", BASE)?;
        } else if !current.is_empty() {
            self.point("previous", &current)?;
        }
        self.forget_attempts()?;
        if target == BASE {
            remove_file(&self.releases.join("current"))
        } else {
            self.point("current", target)
        }
    }

    /// 更新成功后只留下正在运行、当前和上一个版本。
    pub fn clean(&self, running: &str) -> Removed {
        let previous = self.pointer("previous");
        let mut kept = vec![
            bare(running.trim()).to_owned(),
            bare(&self.pointer("current")).to_owned(),
        ];
        if self.installed(&previous) {
            kept.push(bare(&previous).to_owned());
        }
        let is_kept = |version: &str| kept.iter().any(|it| it == bare(version));
        let mut removed = Removed::default();
        for (name, path) in entries(&self.releases) {
            let staged = name.strip_suffix(STAGING);
            let stale = staged.is_some() || !is_kept(&name);
            if path.is_dir() && is_name(staged.unwrap_or(&name)) && stale {
                removed
                    .release_dirs
                    .extend(fs::remove_dir_all(&path).is_ok().then_some(name));
            }
        }
        for (name, path) in entries(&self.updates) {
            let version = name
                .strip_prefix("mediatree-app-")
                .and_then(|rest| rest.strip_suffix(".tar.gz"));
            if version.is_some_and(|version| !is_kept(version)) {
                removed
                    .archives
                    .extend(fs::remove_file(&path).is_ok().then_some(name));
            }
        }
        removed.release_dirs.sort();
        removed.archives.sort();
        removed
    }

    /// 删除中断的安装留下的暂存目录。
    pub fn discard_staging(&self) {
        for (name, path) in entries(&self.releases) {
            if name.strip_suffix(STAGING).is_some_and(is_name) {
                let _ = fs::remove_dir_all(path);
            }
        }
    }
}

fn remove_file(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

fn entries(directory: &Path) -> Vec<(String, PathBuf)> {
    let entries = fs::read_dir(directory).into_iter().flatten().flatten();
    entries
        .filter_map(|entry| Some((entry.file_name().into_string().ok()?, entry.path())))
        .collect()
}

/// 应用包目录名只能是版本号，因此不会与指针文件或其他目录混淆。
pub fn is_name(name: &str) -> bool {
    NAME.is_match(name)
}

/// 能启动的应用目录，规则见 `05-data-compat.md` §7。旧的 Python 应用包不算。
pub fn is_usable(directory: &Path) -> bool {
    let present = |name: &str| directory.join(name).is_file();
    let manifest = fs::read(directory.join("manifest.json")).unwrap_or_default();
    let manifest: Value = serde_json::from_slice(&manifest).unwrap_or_default();
    present("bin/mt-host")
        && present("frontend/dist/index.html")
        && present("VERSION")
        && manifest["platform"] == PLATFORM
        && manifest["base_api"]
            .as_u64()
            .is_some_and(|it| it <= BASE_API)
}
