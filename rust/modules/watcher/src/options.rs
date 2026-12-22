//! The `FILE_WATCHER_*` variables, read as `auto_scrape.py` reads them.

use std::path::Path;
use std::time::Duration;

const DEFAULT_DELAY_MS: u64 = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Options {
    pub enabled: bool,
    /// Wait for the kernel to report changes instead of looking for them all the time.
    pub native: bool,
    pub poll_delay: Duration,
}

impl Options {
    pub(crate) fn from_env() -> Self {
        // Changes made on the host side of a bind mount may never reach a container.
        let in_container = Path::new("/.dockerenv").exists();
        Self::new(|name| std::env::var(name).ok(), in_container)
    }

    fn new(variable: impl Fn(&str) -> Option<String>, in_container: bool) -> Self {
        let word = |name| variable(name).unwrap_or_default().trim().to_lowercase();
        let native = match word("FILE_WATCHER_FORCE_POLLING").as_str() {
            "1" | "true" | "yes" | "on" => false,
            "0" | "false" | "no" | "off" | "auto" => true,
            _ => !in_container,
        };
        let delay = word("FILE_WATCHER_POLL_DELAY_MS").parse().unwrap_or(0);
        Self {
            enabled: !["0", "false", "no"].contains(&word("FILE_WATCHER_ENABLED").as_str()),
            native,
            poll_delay: Duration::from_millis(if delay > 0 { delay } else { DEFAULT_DELAY_MS }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(name: &str, value: &str, in_container: bool) -> Options {
        Options::new(
            |wanted| (wanted == name).then(|| value.to_owned()),
            in_container,
        )
    }

    #[test]
    fn variables_are_read_as_in_python() {
        for (value, outside, inside) in [
            ("1", false, false),
            (" Yes ", false, false),
            ("off", true, true),
            ("auto", true, true),
            ("", true, false),
            ("maybe", true, false),
        ] {
            let native = |inside| options("FILE_WATCHER_FORCE_POLLING", value, inside).native;
            assert_eq!((native(false), native(true)), (outside, inside), "{value}");
        }
        for (value, delay) in [
            ("250", 250),
            ("0", 1000),
            ("-5", 1000),
            ("x", 1000),
            ("", 1000),
        ] {
            let options = options("FILE_WATCHER_POLL_DELAY_MS", value, true);
            assert_eq!(options.poll_delay, Duration::from_millis(delay), "{value}");
        }
        for (value, enabled) in [("False", false), ("0", false), ("", true), ("true", true)] {
            assert_eq!(
                options("FILE_WATCHER_ENABLED", value, true).enabled,
                enabled
            );
        }
    }
}
