//! `data/logs/mediatree.log`: what the host and its children say, in the format, under the
//! names and with the limits of Python's `RotatingFileHandler`.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use jiff::tz::TimeZone;
use jiff::Timestamp;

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

/// The zone of `TZ` or else of `/etc/localtime`, which is also the one of folder times.
/// `None` when neither names one that the system knows; times are in UTC then.
pub(crate) fn local_zone() -> Option<TimeZone> {
    TimeZone::try_system().ok()
}

/// Python's `%(asctime)s`: `2026-10-21 08:00:00,123`.
fn format_asctime(unix_ms: i64, zone: &TimeZone) -> String {
    let time = Timestamp::from_millisecond(unix_ms).unwrap_or_default();
    let time = zone.to_datetime(time);
    time.strftime("%Y-%m-%d %H:%M:%S,%3f").to_string()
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

/// Writes a message of the host itself where there is no file to write to.
pub fn say(level: LogLevel, message: &str) {
    write_child(None, "host", ChildStream::Stdout, level, message);
}

/// Writes a message of the host itself, to the file and to the container's log.
pub fn note(log: &std::sync::Mutex<LogFile>, level: LogLevel, message: &str) {
    write_child(Some(log), "host", ChildStream::Stdout, level, message);
}

/// Writes a line of `source`, which is `<module>@<generation>` for a child, to `log` and to
/// the container's log.
pub(crate) fn write_child(
    log: Option<&std::sync::Mutex<LogFile>>,
    source: &str,
    stream: ChildStream,
    level: LogLevel,
    message: &str,
) {
    let message = &one_line(message);
    let zone = local_zone().unwrap_or(TimeZone::UTC);
    let asctime = format_asctime(crate::ids::now_ms(), &zone);
    let line = format_child_line(&asctime, source, stream, level, message);
    // A closed stderr must not stop the host.
    let _ = writeln!(io::stderr().lock(), "{line}");
    if let Some(log) = log {
        let _ = crate::http::lock(log).write_line(&line);
    }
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
        let paris = "CET-1CEST,M3.5.0,M10.5.0/3";
        for (zone, unix_ms, expected) in [
            ("UTC0", 0, "1970-01-01 00:00:00,000"),
            ("UTC0", 1_000_000_000_007, "2001-09-09 01:46:40,007"),
            ("UTC0", 1_798_761_599_999, "2026-12-31 23:59:59,999"),
            ("CST-8", 1_798_761_599_999, "2027-01-01 07:59:59,999"),
            // The clock goes back at 01:00 UTC.
            (paris, 1_792_889_999_120, "2026-10-25 02:59:59,120"),
            (paris, 1_792_890_000_000, "2026-10-25 02:00:00,000"),
        ] {
            let zone = TimeZone::posix(zone).expect("zone");
            assert_eq!(format_asctime(unix_ms, &zone), expected);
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
