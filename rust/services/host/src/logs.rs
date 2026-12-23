//! `data/logs/mediatree.log`: what the host and its children say, in the format, under the
//! names and with the limits of Python's `RotatingFileHandler`.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

const FILE: &str = "mediatree.log";
/// Before the file is rotated.
const MAX_BYTES: u64 = 2 * 1024 * 1024;
/// `mediatree.log.1` is the most recent of these.
const BACKUPS: usize = 3;
/// Longer messages are cut, in bytes.
pub(crate) const MAX_MESSAGE: usize = 16 * 1024;

/// The levels of Python's `logging`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[allow(missing_docs)]
pub enum LogLevel {
    Debug,
    Info,
    Warning,
    Error,
    Critical,
}

impl LogLevel {
    fn as_str(self) -> &'static str {
        match self {
            Self::Debug => "DEBUG",
            Self::Info => "INFO",
            Self::Warning => "WARNING",
            Self::Error => "ERROR",
            Self::Critical => "CRITICAL",
        }
    }

    /// The level a child names, in its own spelling.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_uppercase().as_str() {
            "DEBUG" | "TRACE" => Some(Self::Debug),
            "INFO" | "NOTICE" => Some(Self::Info),
            "WARNING" | "WARN" => Some(Self::Warning),
            "ERROR" => Some(Self::Error),
            "CRITICAL" | "FATAL" => Some(Self::Critical),
            _ => None,
        }
    }
}

/// `2026-10-21 08:00:00,123`, in UTC: the standard library does not know the time zone.
pub(crate) fn format_asctime(unix_seconds: i64, millis: u32) -> String {
    let (year, month, day) = civil_from_days(unix_seconds.div_euclid(86_400));
    let second = unix_seconds.rem_euclid(86_400);
    let (hour, minute, second) = (second / 3600, second / 60 % 60, second % 60);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02},{millis:03}")
}

/// Year, month and day of a day since 1970-01-01, by Howard Hinnant's `civil_from_days`.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    // Years start on 1 March, so that a leap day is the last day of its year.
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// The rotating file.
#[derive(Debug)]
pub struct LogFile {
    path: PathBuf,
    file: File,
    size: u64,
    max_bytes: u64,
}

impl LogFile {
    /// Opens the log of `data_dir`, after what earlier runs wrote.
    ///
    /// # Errors
    ///
    /// The directory or the file could not be created.
    pub fn open(data_dir: impl AsRef<Path>) -> io::Result<Self> {
        Self::open_with(data_dir.as_ref(), MAX_BYTES)
    }

    fn open_with(data_dir: &Path, max_bytes: u64) -> io::Result<Self> {
        let dir = data_dir.join("logs");
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(FILE);
        let file = append(&path)?;
        let size = file.metadata()?.len();
        Ok(Self {
            path,
            file,
            size,
            max_bytes,
        })
    }

    /// The current file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Appends a line. One that is longer than a whole file is still written.
    fn write_line(&mut self, line: &str) -> io::Result<()> {
        let line = format!("{line}\n");
        let length = line.len() as u64;
        if self.size > 0 && self.size + length >= self.max_bytes {
            self.rotate()?;
        }
        self.file.write_all(line.as_bytes())?;
        self.size += length;
        Ok(())
    }

    fn rotate(&mut self) -> io::Result<()> {
        for number in (1..BACKUPS).rev() {
            rename(&self.backup(number), &self.backup(number + 1))?;
        }
        rename(&self.path, &self.backup(1))?;
        self.file = append(&self.path)?;
        self.size = 0;
        Ok(())
    }

    fn backup(&self, number: usize) -> PathBuf {
        self.path.with_file_name(format!("{FILE}.{number}"))
    }
}

fn append(path: &Path) -> io::Result<File> {
    OpenOptions::new().create(true).append(true).open(path)
}

/// Replaces `to`. That `from` is missing is fine.
fn rename(from: &Path, to: &Path) -> io::Result<()> {
    match std::fs::rename(from, to) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Writes a line to the container's log. A closed stderr must not stop the host.
pub(crate) fn say(text: &str) {
    let _ = writeln!(std::io::stderr().lock(), "{text}");
}

/// Writes a message of the host itself, to the file and to the container's log.
pub fn note(log: &std::sync::Mutex<LogFile>, level: LogLevel, message: &str) {
    write_child(Some(log), "host", ChildStream::Stdout, level, message);
}

/// Writes a line of `source`, which is `<module>@<generation>` for a child.
pub(crate) fn write_child(
    log: Option<&std::sync::Mutex<LogFile>>,
    source: &str,
    stream: ChildStream,
    level: LogLevel,
    message: &str,
) {
    let message = &one_line(message);
    say(&format!("{source}: {message}"));
    let Some(log) = log else { return };
    let now = crate::ids::now_ms();
    let millis = u32::try_from(now.rem_euclid(1000)).unwrap_or_default();
    let asctime = format_asctime(now.div_euclid(1000), millis);
    let line = format_child_line(&asctime, source, stream, level, message);
    let _ = crate::http::lock(log).write_line(&line);
}

/// Escapes what would end the line or steer a terminal, and cuts the result: a plugin
/// chooses its messages, and must not be able to write a line in another's name.
fn one_line(message: &str) -> String {
    let steers =
        |c: char| c.is_control() || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    let mut line = String::with_capacity(message.len().min(MAX_MESSAGE));
    for c in message.chars() {
        if line.len() >= MAX_MESSAGE {
            line.push('…');
            break;
        }
        if steers(c) {
            line.extend(c.escape_default());
        } else {
            line.push(c);
        }
    }
    line
}

/// Which stream a child line arrived on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChildStream {
    Stdout,
    Stderr,
}

/// Renders a line of `source`. One on stderr that does not say it is an error is marked,
/// so that a panic is easy to find.
fn format_child_line(
    asctime: &str,
    source: &str,
    stream: ChildStream,
    level: LogLevel,
    message: &str,
) -> String {
    let marked = stream == ChildStream::Stderr && level < LogLevel::Error;
    let mark = if marked { " [stderr]" } else { "" };
    format!("{asctime} [{}] {source}: {message}{mark}", level.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn a_message_stays_on_one_line_of_bounded_length() {
        let dir = TempDir::new().expect("tempdir");
        let log = std::sync::Mutex::new(LogFile::open(dir.path()).expect("log"));
        let write = |message: &str| {
            let stream = ChildStream::Stdout;
            write_child(Some(&log), "plugin-x@1", stream, LogLevel::Info, message);
        };
        write("ok\r\n2026-12-22 08:00:00,000 [ERROR] mediatree: 假的\u{1b}[2K\u{85}\u{2028}末尾");
        write(&"\u{1}".repeat(MAX_MESSAGE));
        let text = std::fs::read_to_string(crate::http::lock(&log).path()).expect("read");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "{text}");
        let expected = "[INFO] plugin-x@1: ok\\r\\n2026-12-22 08:00:00,000 [ERROR] mediatree: \
                        假的\\u{1b}[2K\\u{85}\\u{2028}末尾";
        assert!(lines[0].ends_with(expected), "{}", lines[0]);
        assert!(!text.contains('\u{1b}'));
        assert!(lines[1].len() < MAX_MESSAGE + 100, "{}", lines[1].len());
    }

    #[test]
    fn times_look_like_pythons() {
        for (second, millis, expected) in [
            (0, 0, "1970-01-01 00:00:00,000"),
            (1_000_000_000, 7, "2001-09-09 01:46:40,007"),
            (1_709_164_800, 0, "2024-02-29 00:00:00,000"),
            (1_792_569_600, 123, "2026-10-21 08:00:00,123"),
            (1_798_761_599, 999, "2026-12-31 23:59:59,999"),
        ] {
            assert_eq!(format_asctime(second, millis), expected);
        }
    }

    #[test]
    fn levels_are_understood_in_the_spelling_of_the_child() {
        assert_eq!(LogLevel::parse("warn"), Some(LogLevel::Warning));
        assert_eq!(LogLevel::parse("WARNING"), Some(LogLevel::Warning));
        assert_eq!(LogLevel::parse("fatal"), Some(LogLevel::Critical));
        assert_eq!(LogLevel::parse("trace"), Some(LogLevel::Debug));
        assert_eq!(LogLevel::parse("nonsense"), None);
    }

    #[test]
    fn a_full_file_is_moved_on_and_three_of_them_are_kept() {
        let dir = TempDir::new().expect("tempdir");
        let open = || LogFile::open_with(dir.path(), 6).expect("open");
        let mut log = open();
        for line in ["one", "a line longer than a file", "two", "three", "4"] {
            log.write_line(line).expect("write");
        }
        // Another start goes on where the last one ended.
        let mut log = open();
        for line in ["5", "six"] {
            log.write_line(line).expect("write");
        }
        let read = |name: &str| std::fs::read_to_string(dir.path().join("logs").join(name)).ok();
        assert_eq!(read("mediatree.log").as_deref(), Some("six\n"));
        assert_eq!(read("mediatree.log.1").as_deref(), Some("4\n5\n"));
        assert_eq!(read("mediatree.log.2").as_deref(), Some("three\n"));
        assert_eq!(read("mediatree.log.3").as_deref(), Some("two\n"));
        assert_eq!(read("mediatree.log.4"), None);
    }

    #[test]
    fn child_lines_carry_their_source_and_stream() {
        let line = |stream, level| format_child_line("t", "catalog@7", stream, level, "x");
        let plain = line(ChildStream::Stdout, LogLevel::Info);
        assert_eq!(plain, "t [INFO] catalog@7: x");
        let marked = line(ChildStream::Stderr, LogLevel::Info);
        assert_eq!(marked, "t [INFO] catalog@7: x [stderr]");
        let error = line(ChildStream::Stderr, LogLevel::Error);
        assert_eq!(error, "t [ERROR] catalog@7: x");
    }
}
