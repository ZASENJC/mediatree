//! `/api/scan/log`: the end of the log, on request only the lines about one library.

use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use serde_json::{json, Value};

/// The host starts a new file at 2 MB, so reading all of it is fine.
pub(crate) fn read(data_dir: &Path, media_root: &str, lines: i64) -> Value {
    let text = match fs::read(data_dir.join("logs/mediatree.log")) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return json!({ "lines": [], "total": 0 });
        }
        Err(error) => {
            tracing::error!(%error, "cannot read the log file");
            return json!({ "lines": [], "total": 0, "error": "Failed to read scan log" });
        }
    };
    let all: Vec<_> = text.lines().collect();
    let name = Path::new(media_root).file_name().unwrap_or_default();
    let name = name.to_string_lossy();
    let shown: Vec<_> = all
        .iter()
        .filter(|line| line.contains(&*name))
        .map(|line| line.trim_end())
        .collect();
    json!({ "lines": shown[tail_start(shown.len(), lines)..], "total": all.len() })
}

/// Where Python's `[-lines:]` starts: 0 means everything, a negative number skips that many.
fn tail_start(len: usize, lines: i64) -> usize {
    let count = usize::try_from(lines.unsigned_abs()).unwrap_or(usize::MAX);
    match lines {
        0 => 0,
        1.. => len.saturating_sub(count),
        _ => count.min(len),
    }
}
