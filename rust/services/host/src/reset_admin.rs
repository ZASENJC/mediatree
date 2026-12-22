//! `mt-host reset-admin [用户名]`: the way back in when the administrator is lost.

use std::io::{BufRead, IsTerminal, Write};
use std::os::unix::fs::MetadataExt;

use rustix::termios::{tcgetattr, tcsetattr, LocalModes, OptionalActions};

use crate::bootstrap::BootstrapConfig;
use crate::config::{Config, ConfigFile};

const MIN_PASSWORD_CHARS: usize = 8;

/// Asks for whatever `name` and standard input do not provide, then replaces the account
/// in `config.json`. Returns the text to show the operator.
///
/// # Errors
///
/// An operator-facing reason; nothing was changed.
pub fn run(name: Option<&str>, paths: &BootstrapConfig) -> Result<String, String> {
    let stdin = std::io::stdin();
    let interactive = stdin.is_terminal();
    let mut config = ConfigFile::load_with(paths.config_path(), paths.environment.clone())
        .map_err(|error| error.message())?;
    let current = match config.config().auth_user.trim() {
        "" => "admin".to_string(),
        name => name.to_string(),
    };
    let mut lines = stdin.lock();
    let name = match name {
        Some(name) => name.to_string(),
        None if interactive => {
            prompt(&format!("管理员用户名 [{current}]："))?;
            read_line(&mut lines)?
        }
        None => String::new(),
    };
    let password = if interactive {
        prompt("新密码（至少 8 个字符，直接回车则自动生成）：")?;
        without_echo(|| read_line(&mut lines))?
    } else {
        read_line(&mut lines)?
    };
    let name = match name.trim() {
        "" => current,
        name => name.to_string(),
    };
    apply(&mut config, name, &password)
}

/// Stores the account; an empty password is replaced by a generated one, which is
/// part of the returned text.
fn apply(config: &mut ConfigFile, name: String, password: &str) -> Result<String, String> {
    let generated = password.is_empty().then(generate).transpose()?;
    let password = generated.as_deref().unwrap_or(password);
    if password.chars().count() < MIN_PASSWORD_CHARS {
        return Err(format!(
            "密码至少需要 {MIN_PASSWORD_CHARS} 个字符，未做任何修改"
        ));
    }
    let next = Config {
        auth_user: name.clone(),
        auth_password_hash: mt_auth::password::hash_password(password),
        ..config.config().clone()
    };
    config.update(next).map_err(|error| error.message())?;
    hand_over(config);
    let mut text = format!("管理员 {name} 的密码已重置。\n");
    if let Some(generated) = &generated {
        text.push_str(&format!("新密码：{generated}\n"));
    }
    text.push_str("请立即重启容器使其生效；重启之前不要在网页里修改设置。");
    Ok(text)
}

/// `docker exec -u root` must not leave a file the service cannot read.
fn hand_over(config: &ConfigFile) {
    let Some(directory) = config.path().parent() else {
        return;
    };
    if let (Ok(owner), Ok(file)) = (directory.metadata(), config.path().metadata()) {
        if owner.uid() != file.uid() && file.uid() == 0 {
            let _ = std::os::unix::fs::chown(config.path(), Some(owner.uid()), Some(owner.gid()));
        }
    }
}

/// 20 characters without look-alikes, about 99 bits.
fn generate() -> Result<String, String> {
    const ALPHABET: &[u8; 32] = b"abcdefghijkmnpqrstuvwxyz23456789";
    let mut random = [0u8; 20];
    mt_auth::getrandom::fill(&mut random)
        .map_err(|error| format!("无法从系统读取随机数：{error}"))?;
    let letter = |byte: &u8| ALPHABET[usize::from(byte & 31)] as char;
    Ok(random.iter().map(letter).collect())
}

fn prompt(text: &str) -> Result<(), String> {
    let mut stderr = std::io::stderr();
    stderr
        .write_all(text.as_bytes())
        .and_then(|()| stderr.flush())
        .map_err(|error| format!("无法写终端：{error}"))
}

fn read_line(lines: &mut impl BufRead) -> Result<String, String> {
    let mut line = String::new();
    lines
        .read_line(&mut line)
        .map_err(|error| format!("无法读取输入：{error}"))?;
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}

fn without_echo<T>(read: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    let stdin = std::io::stdin();
    let failed = |error| format!("无法关闭终端回显：{error}");
    let before = tcgetattr(&stdin).map_err(failed)?;
    let mut hidden = before.clone();
    hidden.local_modes.remove(LocalModes::ECHO);
    tcsetattr(&stdin, OptionalActions::Flush, &hidden).map_err(failed)?;
    let result = read();
    let _ = tcsetattr(&stdin, OptionalActions::Now, &before);
    eprintln!();
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AuthState;
    use mt_auth::password::verify_password;

    #[test]
    fn a_lost_administrator_gets_a_generated_password_and_keeps_the_settings() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.json");
        std::fs::write(&path, r#"{"scrape_global_concurrency": 5}"#).expect("write");
        let mut config = ConfigFile::load(&path).expect("load");
        let text = apply(&mut config, "admin".to_string(), "").expect("reset");
        let password = text
            .lines()
            .find_map(|line| line.strip_prefix("新密码："))
            .expect("the generated password is shown");
        let stored = ConfigFile::load(&path).expect("reload");
        assert_eq!(AuthState::of(&stored, true), AuthState::Configured);
        assert_eq!(stored.config().scrape_global_concurrency, 5);
        assert!(verify_password(password, &stored.config().auth_password_hash).valid);
    }

    #[test]
    fn a_given_password_is_checked_and_not_repeated() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut config = ConfigFile::load(dir.path().join("config.json")).expect("load");
        let error = apply(&mut config, "admin".to_string(), "short").expect_err("too short");
        assert!(!error.contains("short"));
        assert!(!config.path().exists());
        let text = apply(&mut config, "admin".to_string(), "long-enough").expect("reset");
        assert!(!text.contains("long-enough"), "{text}");
    }
}
