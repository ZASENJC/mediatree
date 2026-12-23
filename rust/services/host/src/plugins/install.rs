//! Taking over an uploaded plugin that the metadata module has unpacked.

use std::path::{Path, PathBuf};
use std::time::Duration;

use mt_fs::Contained;
use mt_proc::{ProcError, Spec};

use crate::application::subdirectories;

use super::{
    document, program, Choice, Document, PluginError, PluginStatus, Plugins, REPLACED, STAGING,
};

const CHECK_TIMEOUT: Duration = Duration::from_secs(60);
/// The address space of a component is reserved, not used, so only data counts.
const CHECK_DATA_KIB: u32 = 1024 * 1024;

impl Plugins {
    /// Installs the plugin in `data/plugins/.staging/<staged>` as `name`, in the version its
    /// `plugin.json` states, after a trial start. It is then switched off, also if an
    /// earlier version was running: the user decides about the new one. The staged
    /// directory is gone afterwards either way.
    ///
    /// # Errors
    ///
    /// [`PluginError`]; the earlier version is kept and goes on running.
    pub async fn install(&self, name: &str, staged: &str) -> Result<PluginStatus, PluginError> {
        if !is_file_name(staged) {
            return Err(PluginError::Invalid("暂存目录的名字不对".to_string()));
        }
        let staged = self.installed.join(STAGING).join(staged);
        let installed = self.adopt(name, &staged).await;
        let _ = std::fs::remove_dir_all(&staged);
        installed
    }

    async fn adopt(&self, name: &str, staged: &Path) -> Result<PluginStatus, PluginError> {
        if !std::fs::symlink_metadata(staged).is_ok_and(|found| found.is_dir()) {
            return Err(PluginError::NotFound("找不到已解包的插件".to_string()));
        }
        let invalid = |reason: String| PluginError::Invalid(format!("插件 {name} 无效：{reason}"));
        if !super::is_plugin_name(name) || name == super::RESERVED {
            return Err(invalid("名字只能用小写字母、数字和下划线".to_string()));
        }
        if self.application.plugins_dir().join(name).exists() {
            return Err(invalid("与内置插件重名".to_string()));
        }
        let Document { version, entry, .. } = document(name, staged).map_err(invalid)?;
        if !is_file_name(&version) {
            return Err(invalid(format!("版本号 {version:?} 不能用")));
        }
        let wasm = program(staged, &entry).map_err(invalid)?;
        self.try_out(staged, &wasm).await.map_err(invalid)?;

        let mut choices = self.choices.lock().await;
        let choice = Choice {
            enabled: false,
            version: Some(version.clone()),
        };
        // Before the files change, so that an interruption cannot leave the new one running.
        let earlier = choices.insert(name.to_string(), choice);
        let installed = self.remember(&choices).and_then(|()| {
            put_in_place(staged, &self.installed.join(name), &version)
                .map_err(|error| PluginError::Failed(format!("无法安装插件 {name}：{error}")))
        });
        if let Err(error) = installed {
            choices.remove(name);
            choices.extend(earlier.map(|earlier| (name.to_string(), earlier)));
            let _ = self.remember(&choices);
            return Err(error);
        }
        self.end(name).await;
        Ok(self.describe(&self.package(name)?, &choices).await)
    }

    /// Lets the runner compile and instantiate the plugin, apart from the host's own
    /// environment and with limited time and memory.
    async fn try_out(&self, dir: &Path, wasm: &Contained) -> Result<(), String> {
        let runner = self.application.plugin_runner();
        if !runner.is_file() {
            return Err("应用里缺少运行插件的程序 mt-plugin-runner".to_string());
        }
        let limited = format!("ulimit -d {CHECK_DATA_KIB} && exec \"$0\" \"$@\"");
        let runner = runner.to_string_lossy();
        let manifest = dir.join("plugin.json");
        let manifest = manifest.to_string_lossy();
        let wasm = wasm.as_path().to_string_lossy();
        let clean = ["-i", "RUST_LOG=off", "MT_NET_OFFLINE=1"];
        let shell = ["/bin/sh", "-c", &limited, &runner];
        let check = ["--self-check", "--manifest", &manifest, "--wasm", &wasm];
        let arguments = [&clean[..], &shell, &check].concat();
        let spec = Spec::new("/usr/bin/env", arguments)
            .with_timeout(Some(CHECK_TIMEOUT))
            .with_stderr_limit(4096);
        match self.checks.run(spec).await {
            Ok(output) if output.success() => Ok(()),
            // Users see this, and the place of the upload means nothing to them.
            Ok(output) => {
                Err(reason(output.stderr.as_str()).replace(&format!("{}/", dir.display()), ""))
            }
            Err(ProcError::Timeout { .. }) => Err("试运行超时".to_string()),
            Err(error) => Err(format!("无法检查插件：{error}")),
        }
    }

    /// Tidies up after an interrupted upload or installation. A version that was being
    /// replaced comes back if the new one had not taken its place yet.
    pub(super) fn recover(&self) {
        let _ = std::fs::remove_dir_all(self.installed.join(STAGING));
        for name in subdirectories(&self.installed) {
            let versions = self.installed.join(&name);
            let replaced = versions.join(REPLACED);
            let Ok(Document { version, .. }) = document(&name, &replaced) else {
                continue;
            };
            let target = versions.join(&version);
            if is_file_name(&version) && !target.exists() {
                let _ = std::fs::rename(&replaced, &target);
            } else {
                let _ = std::fs::remove_dir_all(&replaced);
            }
        }
    }
}

/// The runner's own words, without its name in front.
fn reason(output: &str) -> String {
    let mut lines = output.lines().rev();
    let said = lines.find_map(|line| line.strip_prefix("plugin-runner: "));
    said.unwrap_or("试运行时异常退出，可能是占用内存过多")
        .to_string()
}

/// Moves `staged` to `<versions>/<version>`, replacing what is there.
fn put_in_place(staged: &Path, versions: &Path, version: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(versions)?;
    let target = versions.join(version);
    let replaced: PathBuf = versions.join(REPLACED);
    let _ = std::fs::remove_dir_all(&replaced);
    let replacing = target.exists();
    if replacing {
        std::fs::rename(&target, &replaced)?;
    }
    let moved = std::fs::rename(staged, &target);
    if moved.is_err() && replacing {
        std::fs::rename(&replaced, &target)?;
    }
    let _ = std::fs::remove_dir_all(&replaced);
    moved
}

/// One visible path segment.
fn is_file_name(name: &str) -> bool {
    name.len() <= 64
        && name.starts_with(|first: char| first.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b'+'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_earlier_version_comes_back_when_it_cannot_be_replaced() {
        let dir = tempfile::tempdir().expect("tempdir");
        let versions = dir.path().join("demo");
        std::fs::create_dir_all(versions.join("1.0.0")).expect("mkdir");
        std::fs::write(versions.join("1.0.0/plugin.json"), "old").expect("write");
        let read = || std::fs::read_to_string(versions.join("1.0.0/plugin.json")).expect("read");

        let staged = dir.path().join("staged");
        put_in_place(&staged, &versions, "1.0.0").expect_err("nothing to move");
        assert_eq!(read(), "old");
        assert!(!versions.join(REPLACED).exists());

        std::fs::create_dir(&staged).expect("mkdir");
        std::fs::write(staged.join("plugin.json"), "new").expect("write");
        put_in_place(&staged, &versions, "1.0.0").expect("replaced");
        assert_eq!(read(), "new");
        assert!(!versions.join(REPLACED).exists());
    }
}
