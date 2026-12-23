use std::fmt::Write as _;

use tracing::Level;

const MAX_LINES: u32 = 200;
const MAX_BYTES: usize = 64 * 1024;
const MAX_LINE_CHARS: usize = 2000;

/// What one call has logged. Past the limits its lines are only counted, and the count is
/// logged when the call ends.
#[derive(Debug)]
pub struct CallLog {
    plugin: String,
    lines: u32,
    bytes: usize,
    omitted: u64,
}

impl CallLog {
    pub fn new(plugin: String) -> Self {
        Self {
            plugin,
            lines: 0,
            bytes: 0,
            omitted: 0,
        }
    }

    /// Writes a line of the plugin's own.
    pub fn plugin_line(&mut self, level: u8, message: &str) {
        let enabled = match level {
            0 => tracing::enabled!(Level::TRACE),
            1 => tracing::enabled!(Level::DEBUG),
            2 => tracing::enabled!(Level::INFO),
            3 => tracing::enabled!(Level::WARN),
            _ => tracing::enabled!(Level::ERROR),
        };
        if !enabled {
            return;
        }
        let message = one_line(message);
        if !self.admit(message.len()) {
            return;
        }
        let plugin = &self.plugin;
        match level {
            0 => tracing::trace!(%plugin, "{message}"),
            1 => tracing::debug!(%plugin, "{message}"),
            2 => tracing::info!(%plugin, "{message}"),
            3 => tracing::warn!(%plugin, "{message}"),
            _ => tracing::error!(%plugin, "{message}"),
        }
    }

    /// Whether the call may log another line of `bytes`; if not, the line counts as omitted.
    pub fn admit(&mut self, bytes: usize) -> bool {
        // Once a line was left out, so are all later ones, or the log would have gaps.
        let fits = self.omitted == 0
            && self.lines < MAX_LINES
            && self.bytes.saturating_add(bytes) <= MAX_BYTES;
        if fits {
            self.lines += 1;
            self.bytes += bytes;
        } else {
            self.omitted += 1;
        }
        fits
    }

    pub fn is_full(&self) -> bool {
        self.omitted > 0 || self.lines >= MAX_LINES
    }
}

impl Drop for CallLog {
    fn drop(&mut self) {
        if self.omitted > 0 {
            let (plugin, omitted) = (&self.plugin, self.omitted);
            tracing::warn!(%plugin, "插件日志过多，已省略 {omitted} 条");
        }
    }
}

/// Escapes what could end the line or drive a terminal, so a plugin cannot forge an entry.
#[must_use]
pub fn one_line(message: &str) -> String {
    let mut line = String::new();
    for character in message.chars().take(MAX_LINE_CHARS) {
        if character.is_control() || matches!(character, '\u{2028}' | '\u{2029}') {
            let _ = write!(line, "{}", character.escape_default());
        } else {
            line.push(character);
        }
    }
    line
}

#[cfg(test)]
pub mod tests {
    use std::io::{self, Write};
    use std::sync::{Arc, Mutex};

    use super::*;

    /// What `work` logs, as one entry per line.
    pub fn logged(work: impl FnOnce()) -> String {
        #[derive(Clone, Default)]
        struct Written(Arc<Mutex<Vec<u8>>>);
        impl Write for Written {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.0.lock().unwrap().write(bytes)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let written = Written::default();
        let writer = written.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_ansi(false)
            .without_time()
            .finish();
        tracing::subscriber::with_default(subscriber, work);
        let bytes = written.0.lock().unwrap().clone();
        String::from_utf8(bytes).unwrap()
    }

    #[test]
    fn a_line_cannot_forge_another_entry() {
        let written = logged(|| {
            let forged = "real\nERROR forged\r\u{1b}[31m\u{9b}\u{2028}中文 \"x\" \\n";
            CallLog::new("p".to_string()).plugin_line(4, forged);
        });
        assert_eq!(written.lines().count(), 1, "{written}");
        let expected = r#"real\nERROR forged\r\u{1b}[31m\u{9b}\u{2028}中文 "x" \n"#;
        assert!(written.contains(expected), "{written}");
    }

    #[test]
    fn lines_past_the_limit_are_counted_once() {
        let written = logged(|| {
            let mut log = CallLog::new("p".to_string());
            for number in 0..u64::from(MAX_LINES) + 300 {
                log.plugin_line(2, &format!("line {number}"));
            }
        });
        let lines: Vec<_> = written.lines().collect();
        assert_eq!(lines.len(), MAX_LINES as usize + 1);
        assert!(
            lines[lines.len() - 1].contains("已省略 300 条"),
            "{lines:?}"
        );
    }

    #[test]
    fn long_lines_reach_the_byte_limit_first() {
        let written = logged(|| {
            let mut log = CallLog::new("p".to_string());
            for _ in 0..100 {
                log.plugin_line(4, &"\u{1}".repeat(MAX_LINE_CHARS * 10));
            }
        });
        assert!(written.len() < MAX_BYTES + 10_000, "{}", written.len());
        assert!(written.contains("已省略"), "{written}");
    }

    #[test]
    fn a_level_that_is_not_shown_uses_nothing_up() {
        let written = logged(|| {
            let mut log = CallLog::new("p".to_string());
            for _ in 0..1000 {
                log.plugin_line(0, "trace");
            }
            log.plugin_line(4, "error");
        });
        assert_eq!(written.lines().count(), 1, "{written}");
    }
}
