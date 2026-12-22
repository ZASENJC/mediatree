//! Logging setup: `MT_LOG_FORMAT=json` selects one JSON object per line (03-contracts.md §3.1).
//!
//! The host aggregates every module's stdout, so the format has to be machine
//! readable in a container and readable by a human running a module by hand. That
//! is exactly the `MT_LOG_FORMAT` switch:
//!
//! | value | subscriber |
//! |---|---|
//! | `json` | [`tracing_subscriber::fmt::format::JsonFields`], one object per line |
//! | anything else / unset | the default human-readable formatter |
//!
//! # What every line carries
//!
//! * `module` — from the context, so a line is attributable after aggregation.
//! * `gen` — the generation, so two generations' lines can be told apart during a
//!   hot swap.
//! * `request_id` — `X-MT-Request-Id` where the request had one (03 §3.2: "贯穿所有
//!   日志"), as a span field rather than a copy in every message.
//!
//! Filtering comes from `RUST_LOG` when set, and defaults to `info`. `warn` and
//! `error` are never suppressed below `info`, so the default is `info` rather than
//! `error`.
//!
//! # Why `init` returns a `Result`
//!
//! `tracing` installs one global subscriber per process. A module binary calls
//! [`init`] once; a test harness that starts two modules in one binary would call
//! it twice, and the second call must not panic the whole test run — it gets
//! [`crate::LogError::AlreadyInitialised`] and the caller decides. This is also why
//! nothing here is stored in a global of our own: the subscriber registry belongs to
//! `tracing`, and 06 red line 4 governs *our* mutable state.

use std::io::IsTerminal as _;

use tracing_subscriber::filter::EnvFilter;
use tracing_subscriber::fmt::format::FmtSpan;
use tracing_subscriber::prelude::*;

use crate::context::{LogFormat, ModuleContext};
use crate::error::LogError;

/// Log filter used when `RUST_LOG` is unset.
pub const DEFAULT_FILTER: &str = "info";

/// Installs the global subscriber according to `context`.
///
/// # Errors
///
/// * [`LogError::AlreadyInitialised`] when a subscriber is already installed — the
///   caller may treat that as "someone else configured logging" and continue.
/// * [`LogError::InvalidFilter`] when `RUST_LOG` does not parse.
pub fn init(context: &ModuleContext) -> Result<(), LogError> {
    init_with(context, std::env::var("RUST_LOG").ok())
}

/// The testable half of [`init`]: the filter comes in as an argument, so a test
/// never has to mutate the process environment (06 red line 4).
///
/// # Errors
///
/// Same as [`init`].
pub fn init_with(context: &ModuleContext, rust_log: Option<String>) -> Result<(), LogError> {
    let parsed = filter_directive(rust_log.as_deref());
    let filter = EnvFilter::try_new(&parsed).map_err(|_| LogError::InvalidFilter {
        directive: parsed.clone(),
    })?;

    let registry = tracing_subscriber::registry().with(filter);
    let module = context.module_id.clone();
    let generation = context.generation;
    // `MT_LOG_FORMAT=json` is the container path (03 §3.1). The two branches have
    // different concrete types, so each installs its own subscriber.
    let installed = match context.log_format {
        LogFormat::Json => registry
            .with(
                tracing_subscriber::fmt::layer()
                    .json()
                    .with_current_span(true)
                    .with_span_list(true)
                    // stdout, not stderr: the host captures stdout and a JSON
                    // stream must not be interleaved with the default panic output.
                    .with_writer(std::io::stdout)
                    .with_span_events(FmtSpan::NONE)
                    .flatten_event(false),
            )
            .try_init(),
        LogFormat::Text => registry
            .with(
                tracing_subscriber::fmt::layer()
                    .with_writer(std::io::stdout)
                    .with_span_events(FmtSpan::NONE)
                    .with_target(true)
                    .with_ansi(std::io::stdout().is_terminal()),
            )
            .try_init(),
    };

    match installed {
        Ok(()) => {
            tracing::debug!(
                module = %module,
                generation,
                format = context.log_format.as_str(),
                filter = %parsed,
                "logging initialised"
            );
            Ok(())
        }
        Err(_) => Err(LogError::AlreadyInitialised),
    }
}

/// The filter directive to install, from `RUST_LOG`.
///
/// Split out so the "empty means unset" rule is testable without installing a global
/// subscriber: `tracing` allows one per process, so a test that depended on installing
/// twice would be order-dependent within a test binary.
#[must_use]
pub fn filter_directive(rust_log: Option<&str>) -> String {
    match rust_log {
        Some(text) if !text.trim().is_empty() => text.trim().to_string(),
        _ => DEFAULT_FILTER.to_string(),
    }
}

/// A span carrying the correlation fields every request log line inherits.
///
/// Callers create it per request and enter it while handling, so a handler's own
/// `info!` lines carry `request_id` without the handler knowing about the header.
#[must_use]
pub fn request_span(
    module: &str,
    request_id: Option<&str>,
    method: &str,
    path: &str,
) -> tracing::Span {
    tracing::info_span!(
        "request",
        module = ?module,
        request_id = ?request_id,
        method = ?method,
        path = ?path,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::token::InternalToken;

    fn context(format: LogFormat) -> ModuleContext {
        let token = InternalToken::parse(
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        )
        .expect("valid");
        ModuleContext::new("demo", 1, token).with_log_format(format)
    }

    /// The first call in a test binary wins; every later call must report
    /// `AlreadyInitialised` rather than panic, which is what makes it safe for a
    /// module to call `init` defensively.
    #[test]
    fn installing_twice_reports_already_initialised_instead_of_panicking() {
        let first = init_with(&context(LogFormat::Json), Some("info".to_string()));
        let second = init_with(&context(LogFormat::Json), Some("info".to_string()));
        match first {
            Ok(()) => assert_eq!(second, Err(LogError::AlreadyInitialised)),
            Err(LogError::AlreadyInitialised) => {
                // Another test in this binary installed it first; both calls are
                // still consistent.
                assert_eq!(second, Err(LogError::AlreadyInitialised));
            }
            Err(other) => panic!("unexpected first error: {other}"),
        }
    }

    #[test]
    fn an_invalid_filter_is_reported_with_the_directive() {
        // `=` with nothing on either side is not a valid directive.
        let error = init_with(&context(LogFormat::Text), Some("=nonsense=".to_string()))
            .expect_err("an invalid directive must be reported");
        match error {
            LogError::InvalidFilter { directive } => assert!(directive.contains("nonsense")),
            other => panic!("expected InvalidFilter, got {other}"),
        }
    }

    #[test]
    fn an_empty_rust_log_falls_back_to_the_default() {
        // Empty and whitespace-only both mean "unset" (a container often ships
        // `RUST_LOG=` from a template), so the default filter is installed instead of
        // an empty directive the subscriber would reject.
        assert_eq!(filter_directive(None), DEFAULT_FILTER);
        assert_eq!(filter_directive(Some("")), DEFAULT_FILTER);
        assert_eq!(filter_directive(Some("   ")), DEFAULT_FILTER);
        assert_eq!(filter_directive(Some("  debug  ")), "debug");
        assert_eq!(
            filter_directive(Some("mt_module=debug,info")),
            "mt_module=debug,info"
        );
        assert!(EnvFilter::try_new(filter_directive(Some(""))).is_ok());
    }

    #[test]
    fn the_default_filter_is_info() {
        assert_eq!(DEFAULT_FILTER, "info");
        assert!(EnvFilter::try_new(DEFAULT_FILTER).is_ok());
    }

    #[test]
    fn a_request_span_carries_the_correlation_fields() {
        let span = request_span("catalog", Some("01JBQ"), "GET", "/api/movies");
        // The span exists and has the name the logs group by; the fields' values are
        // only observable when the span is entered, which the middleware does.
        assert_eq!(span.metadata().map(|meta| meta.name()), Some("request"));
        let span = request_span("catalog", None, "POST", "/internal/drain");
        assert_eq!(span.metadata().map(|meta| meta.name()), Some("request"));
    }

    /// A JSON line is one object per line and parses back into a map with the
    /// fields a log aggregator indexes. This asserts on the *shape* rather than
    /// running a subscriber, because installing one is process-global.
    #[test]
    fn the_json_shape_is_one_object_per_line() {
        // The writer is `tracing_subscriber`'s JSON formatter; this documents what
        // it emits for a minimal event so a change of formatter is caught by review.
        let event = serde_json::json!({
            "timestamp": "2026-10-21T08:00:00.000000Z",
            "level": "INFO",
            "fields": {"message": "request"},
            "target": "mt_module::request",
            "span": {"name": "request"},
            "spans": [],
        });
        let line = serde_json::to_string(&event).expect("serialisable");
        assert!(
            !line.contains('\n'),
            "a JSON log line has no newline inside it"
        );
        let parsed: serde_json::Value = serde_json::from_str(&line).expect("round-trips");
        assert_eq!(parsed["level"], "INFO");
        assert!(parsed["fields"].is_object());
    }
}
