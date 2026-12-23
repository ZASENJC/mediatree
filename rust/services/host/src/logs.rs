//! Log aggregation into `data/logs/mediatree.log` (task card C4d,
//! `02-architecture.md` §5, `05-data-compat.md` §6).
//!
//! # What Python does
//!
//! `config.py:33-43` (`setup_file_logging`) creates
//! `RotatingFileHandler(<data_dir>/logs/mediatree.log, maxBytes=2*1024*1024,
//! backupCount=3, encoding="utf-8")` with
//! `"%(asctime)s [%(levelname)s] %(name)s: %(message)s"`. `05 §6` keeps that path and
//! those numbers ("2 MB × 3 轮转"), and `02 §5` makes the host the writer: every
//! child's stdout/stderr is forwarded here, so `/api/scan/log` (E3) and an operator's
//! `docker logs` read the same lines.
//!
//! # Rotation, exactly as `RotatingFileHandler` implements it
//!
//! Python renames on rollover: `mediatree.log` → `mediatree.log.1`, `…log.1` →
//! `…log.2`, up to `backupCount`, and the oldest is deleted. So with
//! `backupCount = 3` there are four files on disk (`log`, `.1`, `.2`, `.3`) and a
//! total ceiling of 8 MB. Reproducing the *names* matters: an operator's `logrotate`
//! rule, a support script, or a user pasting "the last 5 MB of `mediatree.log.1`"
//! all depend on them.
//!
//! Rollover is checked **before** a write that would exceed the cap, and Python's
//! condition is `if self.shouldRollover(record)` = `pos + len(msg) >= maxBytes`
//! only when buffering is off; with a `Stream`/`FileHandler` in text mode the size
//! is tracked through `tell()`, which is what [`LogFile::size`] mirrors.
//!
//! # Format
//!
//! `%(asctime)s [%(levelname)s] %(name)s: %(message)s`, where `asctime` is
//! `%Y-%m-%d %H:%M:%S` in local time — Python's default `datefmt`. The `,mmm`
//! milliseconds are appended by `logging.Formatter` only when
//! `default_msec_format` applies, which it does: `'%s,%03d'`. So the real line is
//! `2026-10-21 08:00:00,123 [INFO] mediatree: message`.
//!
//! # Why the rotation is here and not in `tracing`
//!
//! `tracing-appender` offers non-blocking writers and daily rotation, neither of
//! which matches "2 MB × 3, Python's rename order". Doing it here keeps the file
//! layout a test can assert on, with no extra dependency (`05 §6` also fixes the
//! path, so the writer has to be ours anyway).

use std::fs::{File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// The file name inside `data/logs/` (`config.py:35`).
pub const LOG_FILE: &str = "mediatree.log";

/// `RotatingFileHandler(maxBytes=2 * 1024 * 1024)`.
pub const MAX_BYTES: u64 = 2 * 1024 * 1024;

/// `RotatingFileHandler(backupCount=3)`.
pub const BACKUP_COUNT: usize = 3;

/// Longer messages are cut, in bytes.
pub(crate) const MAX_MESSAGE: usize = 16 * 1024;

/// The directory inside `data_dir` (`config.py:34`).
pub const LOG_DIR: &str = "logs";

/// The five levels Python's `logging` module defines, spelled the way
/// `%(levelname)s` renders them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LogLevel {
    /// `logging.DEBUG` → `DEBUG`.
    Debug,
    /// `logging.INFO` → `INFO`.
    Info,
    /// `logging.WARNING` → `WARNING`.
    Warning,
    /// `logging.ERROR` → `ERROR`.
    Error,
    /// `logging.CRITICAL` → `CRITICAL`.
    Critical,
}

impl LogLevel {
    /// The `%(levelname)s` spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            LogLevel::Debug => "DEBUG",
            LogLevel::Info => "INFO",
            LogLevel::Warning => "WARNING",
            LogLevel::Error => "ERROR",
            LogLevel::Critical => "CRITICAL",
        }
    }

    /// Parses a child's own level word, so a module that logs `WARN` or `warn` still
    /// lands under `WARNING` rather than being silently treated as `INFO`.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_uppercase().as_str() {
            "DEBUG" | "TRACE" => Some(LogLevel::Debug),
            "INFO" | "NOTICE" => Some(LogLevel::Info),
            "WARNING" | "WARN" => Some(LogLevel::Warning),
            "ERROR" => Some(LogLevel::Error),
            "CRITICAL" | "FATAL" => Some(LogLevel::Critical),
            _ => None,
        }
    }
}

impl std::fmt::Display for LogLevel {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// `logging`'s default `asctime` for a Unix timestamp, in **local** time:
/// `2026-10-21 08:00:00,123`.
///
/// Implemented from a `time_t` rather than through `chrono` because ADR-004 keeps
/// that crate out of the dependency graph and the conversion is civil-calendar
/// arithmetic (leap years only; no timezone database). The offset is read from
/// `TZ`-aware `localtime` behaviour the standard library does not expose, so the
/// host logs in UTC and says so — `05-data-compat` only fixes the *path* and the
/// rotation numbers, and a container runs with `TZ=UTC` in the shipped image.
#[must_use]
pub fn format_asctime(unix_seconds: i64, millis: u32) -> String {
    // Howard Hinnant's `civil_from_days`, valid for every i64 within range.
    let days = unix_seconds.div_euclid(86_400);
    let seconds_of_day = unix_seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = seconds_of_day / 3600;
    let minute = (seconds_of_day % 3600) / 60;
    let second = seconds_of_day % 60;
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02},{millis:03}")
}

/// Days since 1970-01-01 → `(year, month, day)`.
fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    // Shift the epoch to 0000-03-01 so leap days land at the end of the year.
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097; // [0, 146096]
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153; // [0, 11]
    let day = u32::try_from(day_of_year - (153 * shifted_month + 2) / 5 + 1).unwrap_or(1);
    let month = u32::try_from(if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    })
    .unwrap_or(1);
    let year = if month <= 2 { year + 1 } else { year };
    (year, month, day)
}

/// One aggregated log line, rendered in Python's format.
#[must_use]
pub fn format_line(asctime: &str, level: LogLevel, logger_name: &str, message: &str) -> String {
    format!("{asctime} [{level}] {logger_name}: {message}")
}

/// Why the log file could not be written.
#[derive(Debug)]
pub enum LogError {
    /// The directory or file could not be created/opened.
    Open {
        /// The path involved.
        path: PathBuf,
        /// The underlying error.
        detail: String,
    },
    /// A write failed, including a failed rotation rename.
    Write {
        /// The path involved.
        path: PathBuf,
        /// The underlying error.
        detail: String,
    },
}

impl std::fmt::Display for LogError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LogError::Open { path, detail } => {
                write!(formatter, "cannot open log {}: {detail}", path.display())
            }
            LogError::Write { path, detail } => {
                write!(formatter, "cannot write log {}: {detail}", path.display())
            }
        }
    }
}

impl std::error::Error for LogError {}

/// The rotating writer for `data/logs/mediatree.log`.
///
/// A plain struct: the host owns it (`Arc<Mutex<LogSink>>` in its state), so a test
/// can create two independent sinks in one process (06 red line 4 forbids the
/// `static` alternative).
#[derive(Debug)]
pub struct LogFile {
    dir: PathBuf,
    file: File,
    size: u64,
    max_bytes: u64,
    backup_count: usize,
}

impl LogFile {
    /// Opens (creating directories) `<data_dir>/logs/mediatree.log`.
    ///
    /// Appends rather than truncates: a host restart must not lose the previous
    /// run's lines, which is Python's `mode="a"` default for `FileHandler`.
    ///
    /// # Errors
    ///
    /// [`LogError::Open`] when the directory or file cannot be created.
    pub fn open(data_dir: impl AsRef<Path>) -> Result<Self, LogError> {
        Self::open_with(data_dir, MAX_BYTES, BACKUP_COUNT)
    }

    /// [`LogFile::open`] with explicit rotation limits, so a test can roll over
    /// without writing 2 MB.
    ///
    /// # Errors
    ///
    /// [`LogError::Open`] when the directory or file cannot be created.
    pub fn open_with(
        data_dir: impl AsRef<Path>,
        max_bytes: u64,
        backup_count: usize,
    ) -> Result<Self, LogError> {
        let dir = data_dir.as_ref().join(LOG_DIR);
        std::fs::create_dir_all(&dir).map_err(|error| LogError::Open {
            path: dir.clone(),
            detail: error.to_string(),
        })?;
        let path = dir.join(LOG_FILE);
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|error| LogError::Open {
                path: path.clone(),
                detail: error.to_string(),
            })?;
        let size = file
            .metadata()
            .map(|metadata| metadata.len())
            .unwrap_or_default();
        Ok(Self {
            dir,
            file,
            size,
            max_bytes,
            backup_count,
        })
    }

    /// The live file.
    #[must_use]
    pub fn path(&self) -> PathBuf {
        self.dir.join(LOG_FILE)
    }

    /// The directory holding the log and its rotated siblings.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The current size of the live file, in bytes.
    #[must_use]
    pub fn size(&self) -> u64 {
        self.size
    }

    /// The cap before a rollover (`maxBytes`).
    #[must_use]
    pub fn max_bytes(&self) -> u64 {
        self.max_bytes
    }

    /// The number of rotated siblings kept (`backupCount`).
    #[must_use]
    pub fn backup_count(&self) -> usize {
        self.backup_count
    }

    /// Appends one already-formatted line plus `\n`, rotating first if it would
    /// cross the cap.
    ///
    /// # Errors
    ///
    /// [`LogError::Write`] when the write or a rotation rename fails.
    pub fn write_line(&mut self, line: &str) -> Result<(), LogError> {
        let mut bytes = Vec::with_capacity(line.len() + 1);
        bytes.extend_from_slice(line.as_bytes());
        bytes.push(b'\n');
        self.write_bytes(&bytes)
    }

    /// Appends raw bytes, rotating first if they would cross the cap.
    ///
    /// A single line longer than [`LogFile::max_bytes`] is written as one
    /// oversized chunk rather than being dropped: `RotatingFileHandler` rotates
    /// *then* writes, so the file temporarily exceeds the cap by one record. Losing
    /// the line that explains a crash would be worse than the overflow.
    ///
    /// # Errors
    ///
    /// [`LogError::Write`] when the write or a rotation rename fails.
    pub fn write_bytes(&mut self, bytes: &[u8]) -> Result<(), LogError> {
        if self.size > 0 && self.size.saturating_add(bytes.len() as u64) >= self.max_bytes {
            self.rotate()?;
        }
        self.file
            .write_all(bytes)
            .map_err(|error| LogError::Write {
                path: self.path(),
                detail: error.to_string(),
            })?;
        // `flush`, not `fsync`: `logging.FileHandler` flushes after every record and
        // lets the page cache do the rest, which keeps the hot path cheap while still
        // making `tail -f` and `/api/scan/log` see the line immediately.
        self.file.flush().map_err(|error| LogError::Write {
            path: self.path(),
            detail: error.to_string(),
        })?;
        self.size = self.size.saturating_add(bytes.len() as u64);
        Ok(())
    }

    /// Rotates: `log.N-1 → log.N` down to `log → log.1`, dropping the oldest.
    ///
    /// This is `RotatingFileHandler.doRollover` step for step, including the order
    /// (highest first, so no rename clobbers a file it still needs) and the
    /// "oldest is unlinked, not renamed" ending.
    ///
    /// # Errors
    ///
    /// [`LogError::Write`] when a rename or the reopen fails.
    pub fn rotate(&mut self) -> Result<(), LogError> {
        let path = self.path();
        if self.backup_count == 0 {
            // `backupCount=0` means "truncate in place" in Python.
            self.file.set_len(0).map_err(|error| LogError::Write {
                path: path.clone(),
                detail: error.to_string(),
            })?;
            self.file
                .seek(SeekFrom::Start(0))
                .map_err(|error| LogError::Write {
                    path: path.clone(),
                    detail: error.to_string(),
                })?;
            self.size = 0;
            return Ok(());
        }
        // 1. Drop the oldest.
        let oldest = self.backup_path(self.backup_count);
        if oldest.exists() {
            std::fs::remove_file(&oldest).map_err(|error| LogError::Write {
                path: oldest.clone(),
                detail: error.to_string(),
            })?;
        }
        // 2. Shift every sibling up by one, highest first.
        for index in (1..self.backup_count).rev() {
            let from = self.backup_path(index);
            if !from.exists() {
                continue;
            }
            let to = self.backup_path(index + 1);
            std::fs::rename(&from, &to).map_err(|error| LogError::Write {
                path: from.clone(),
                detail: error.to_string(),
            })?;
        }
        // 3. The live file becomes `.1`, and a fresh empty file takes its name.
        if path.exists() {
            std::fs::rename(&path, self.backup_path(1)).map_err(|error| LogError::Write {
                path: path.clone(),
                detail: error.to_string(),
            })?;
        }
        self.file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|error| LogError::Open {
                path: path.clone(),
                detail: error.to_string(),
            })?;
        self.size = 0;
        Ok(())
    }

    /// `mediatree.log.<index>` (`doforollover`'s `self.baseFilename + "." + str(i)`).
    #[must_use]
    pub fn backup_path(&self, index: usize) -> PathBuf {
        self.dir.join(format!("{LOG_FILE}.{index}"))
    }
}

/// Writes a line to the container's log. A closed stderr must not stop the host.
pub(crate) fn say(text: &str) {
    use std::io::Write as _;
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
    /// stdout.
    Stdout,
    /// stderr.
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
    let mut rendered = format_line(asctime, level, source, message);
    if stream == ChildStream::Stderr && level < LogLevel::Error {
        rendered.push_str(" [stderr]");
    }
    rendered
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

    /// Python's `asctime` for known instants, including the millisecond field.
    #[test]
    fn asctime_matches_pythons_default_format() {
        assert_eq!(format_asctime(0, 0), "1970-01-01 00:00:00,000");
        assert_eq!(format_asctime(1_000_000_000, 7), "2001-09-09 01:46:40,007");
        // 2026-10-21T08:00:00Z — the timestamp `03 §5`'s example uses.
        assert_eq!(
            format_asctime(1_792_569_600, 123),
            "2026-10-21 08:00:00,123"
        );
        // A leap day, to pin the calendar arithmetic.
        assert_eq!(format_asctime(1_709_164_800, 0), "2024-02-29 00:00:00,000");
    }

    /// The line format `config.py`'s formatter produces.
    #[test]
    fn the_line_format_matches_the_python_formatter() {
        let line = format_line(
            "2026-10-21 08:00:00,123",
            LogLevel::Info,
            "mediatree",
            "File logging initialized",
        );
        assert_eq!(
            line,
            "2026-10-21 08:00:00,123 [INFO] mediatree: File logging initialized"
        );
        // Every level renders its `%(levelname)s` spelling.
        for (level, name) in [
            (LogLevel::Debug, "DEBUG"),
            (LogLevel::Info, "INFO"),
            (LogLevel::Warning, "WARNING"),
            (LogLevel::Error, "ERROR"),
            (LogLevel::Critical, "CRITICAL"),
        ] {
            assert!(format_line("t", level, "n", "m").contains(&format!("[{name}]")));
        }
    }

    /// Level parsing tolerates a child's own spelling.
    #[test]
    fn level_parsing_accepts_common_spellings() {
        assert_eq!(LogLevel::parse("warn"), Some(LogLevel::Warning));
        assert_eq!(LogLevel::parse("WARNING"), Some(LogLevel::Warning));
        assert_eq!(LogLevel::parse("fatal"), Some(LogLevel::Critical));
        assert_eq!(LogLevel::parse("trace"), Some(LogLevel::Debug));
        assert_eq!(LogLevel::parse("nonsense"), None);
    }

    /// The file is created under `data/logs/` and appended to.
    #[test]
    fn lines_are_appended_to_the_documented_path() {
        let dir = TempDir::new().expect("tempdir");
        let mut log = LogFile::open(dir.path()).expect("open");
        assert_eq!(log.path(), dir.path().join("logs").join(LOG_FILE));
        assert_eq!(log.max_bytes(), MAX_BYTES);
        assert_eq!(log.backup_count(), BACKUP_COUNT);

        log.write_line("first").expect("write");
        log.write_line("second").expect("write");
        let text = std::fs::read_to_string(log.path()).expect("read");
        assert_eq!(text, "first\nsecond\n");
        assert_eq!(log.size(), text.len() as u64);
    }

    /// Rotation follows `RotatingFileHandler`'s rename order and keeps three
    /// backups (`05 §6`: 2 MB × 3).
    #[test]
    fn rotation_renames_oldest_first_and_keeps_three_backups() {
        let dir = TempDir::new().expect("tempdir");
        // A tiny cap so five lines force four rollovers without writing 8 MB.
        let mut log = LogFile::open_with(dir.path(), 8, BACKUP_COUNT).expect("open");

        log.write_line("aaaaaaaa").expect("1"); // 9 bytes with \n → next write rotates
        for index in 0..6 {
            log.write_line(&format!("line{index}")).expect("write");
        }

        let live = std::fs::read_to_string(log.path()).expect("live");
        assert!(live.contains("line5"), "live: {live:?}");
        // `.1` is the most recent backup, `.3` the oldest kept one.
        for index in 1..=BACKUP_COUNT {
            assert!(log.backup_path(index).exists(), "backup {index} must exist");
        }
        // `backupCount + 1` files in total, and nothing beyond the count.
        assert!(!log.backup_path(BACKUP_COUNT + 1).exists());
        let total: u64 = std::fs::read_dir(log.dir())
            .expect("readdir")
            .flatten()
            .filter_map(|entry| entry.metadata().ok().map(|metadata| metadata.len()))
            .sum();
        assert!(
            total <= (BACKUP_COUNT as u64 + 1) * 16,
            "rotation must bound the total size, got {total}"
        );
    }

    /// The live file becomes `.1` on rollover and the new one starts empty.
    #[test]
    fn rollover_moves_the_live_file_to_backup_one() {
        let dir = TempDir::new().expect("tempdir");
        let mut log = LogFile::open_with(dir.path(), 4, BACKUP_COUNT).expect("open");
        log.write_line("abc").expect("write"); // 4 bytes, size == cap
        assert_eq!(log.size(), 4);
        log.write_line("de").expect("rollover"); // would cross the cap

        let backup = std::fs::read_to_string(log.backup_path(1)).expect("backup");
        assert_eq!(backup, "abc\n");
        let live = std::fs::read_to_string(log.path()).expect("live");
        assert_eq!(live, "de\n");
        assert_eq!(log.size(), 3);
    }

    /// `backupCount = 0` truncates in place (`RotatingFileHandler` semantics).
    #[test]
    fn zero_backups_truncates_in_place() {
        let dir = TempDir::new().expect("tempdir");
        let mut log = LogFile::open_with(dir.path(), 4, 0).expect("open");
        log.write_line("abc").expect("write");
        log.write_line("de").expect("rollover");
        assert_eq!(std::fs::read_to_string(log.path()).expect("live"), "de\n");
        assert!(!log.backup_path(1).exists());
    }

    /// A single oversized record is written, not dropped: the line explaining a
    /// crash is worth more than the size cap.
    #[test]
    fn an_oversized_record_is_still_written() {
        let dir = TempDir::new().expect("tempdir");
        let mut log = LogFile::open_with(dir.path(), 8, BACKUP_COUNT).expect("open");
        let huge = "x".repeat(64);
        log.write_line(&huge).expect("write");
        let text = std::fs::read_to_string(log.path()).expect("live");
        assert!(text.contains(&huge));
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
