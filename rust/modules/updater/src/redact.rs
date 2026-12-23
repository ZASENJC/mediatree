//! 日志脱敏。这里的输出只用于显示，绝不能交给 shell 执行。

use std::sync::LazyLock;

use regex::{Captures, Regex};

const SENSITIVE: [&str; 7] = [
    "PASS",
    "TOKEN",
    "SECRET",
    "API_KEY",
    "ACCESS_KEY",
    "PRIVATE_KEY",
    "AUTH",
];
const KEPT_LINES: usize = 120;

static ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"\b([A-Za-z_][A-Za-z0-9_]*)=(['"]?)[^'"\s,;]+['"]?"#).expect("a valid pattern")
});

fn is_sensitive(key: &str) -> bool {
    let key = key.to_uppercase();
    SENSITIVE.iter().any(|marker| key.contains(marker))
}

/// 去掉一行文字里 `KEY=值` 形式的凭据。
pub fn text(line: &str) -> String {
    ASSIGNMENT
        .replace_all(line, |found: &Captures<'_>| {
            let (key, quote) = (&found[1], &found[2]);
            if is_sensitive(key) {
                format!("{key}={quote}***{quote}")
            } else {
                found[0].to_owned()
            }
        })
        .into_owned()
}

fn argument(argument: &str) -> String {
    match argument.split_once('=') {
        Some((key, value)) if is_sensitive(key) && !value.is_empty() => format!("{key}=***"),
        _ => argument.to_owned(),
    }
}

pub fn command(arguments: &[String]) -> String {
    let shown: Vec<_> = arguments
        .iter()
        .map(|part| quote(&argument(part)))
        .collect();
    shown.join(" ")
}

/// 助手容器的命令。最后一个参数是带有真实环境变量的脚本，整个换成占位符。
pub fn helper_command(arguments: &[String]) -> String {
    match arguments {
        [before @ .., _] if before.last().is_some_and(|flag| flag == "-c") => {
            let mut shown = before.to_vec();
            shown.push("<helper script>".to_owned());
            command(&shown)
        }
        _ => command(arguments),
    }
}

/// 状态文件里保存的日志：最后 120 行。
pub fn log_tail(lines: &[String]) -> Vec<String> {
    let start = lines.len().saturating_sub(KEPT_LINES);
    lines[start..].iter().map(|line| text(line)).collect()
}

/// 与 Python `shlex.quote` 相同。
pub fn quote(text: &str) -> String {
    let safe = |byte: u8| byte.is_ascii_alphanumeric() || b"@%+=:,./-_".contains(&byte);
    if !text.is_empty() && text.bytes().all(safe) {
        text.to_owned()
    } else {
        format!("'{}'", text.replace('\'', r#"'"'"'"#))
    }
}
