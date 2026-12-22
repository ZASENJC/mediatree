use std::borrow::Cow;
use std::sync::LazyLock;

use regex::{Captures, Regex};

static CUE_START: LazyLock<Regex> =
    LazyLock::new(|| compile(r"(?m)^(\d{2}:\d{2}:\d{2}),(\d{1,3})"));
static CUE_END: LazyLock<Regex> = LazyLock::new(|| compile(r"(-->\s*\d{2}:\d{2}:\d{2}),(\d{1,3})"));
static STYLES: LazyLock<Regex> = LazyLock::new(|| compile(r"\{\\[^}]*\}|<font[^>]*>|</font>"));

fn compile(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a valid built-in pattern")
}

/// SRT 的时间逗号改成点，去掉内联样式。
pub(crate) fn from_srt(text: &str) -> String {
    let dotted = |captures: &Captures<'_>| format!("{}.{:0<3}", &captures[1], &captures[2]);
    let text = CUE_START.replace_all(text, dotted);
    let text = CUE_END.replace_all(&text, dotted);
    clean(&text)
}

/// 去掉 `{\…}` 与 `<font>`，并保证有文件头。
pub(crate) fn clean(text: &str) -> String {
    with_header(STYLES.replace_all(text, ""))
}

pub(crate) fn with_header(text: Cow<'_, str>) -> String {
    let body = text.trim_start_matches('\u{feff}');
    if body.starts_with("WEBVTT") {
        body.to_owned()
    } else {
        format!("WEBVTT\n\n{body}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 期望值来自 `subtitle_conversion.json` 的 `pure_functions`。
    #[test]
    fn matches_the_python_functions() {
        assert_eq!(with_header("hello\n".into()), "WEBVTT\n\nhello\n");
        assert_eq!(with_header("\u{feff}hi\n".into()), "WEBVTT\n\nhi\n");
        assert_eq!(with_header("WEBVTT\n\nhi\n".into()), "WEBVTT\n\nhi\n");
        assert_eq!(
            clean("{\\i1}斜体{\\i0} <font color=\"red\">x</font>"),
            "WEBVTT\n\n斜体 x"
        );
    }

    #[test]
    fn only_cue_times_are_rewritten() {
        let srt = "1\n00:00:01,5 --> 00:00:02,25\n在 00:00:01,500 停\n";
        let vtt = "WEBVTT\n\n1\n00:00:01.500 --> 00:00:02.250\n在 00:00:01,500 停\n";
        assert_eq!(from_srt(srt), vtt);
    }
}
