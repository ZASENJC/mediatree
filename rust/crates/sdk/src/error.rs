//! Errors the SDK can return when it refuses to start or when logging cannot be
//! configured.
//!
//! # Why not `anyhow`
//!
//! A module binary maps these to an exit status and a log line; there is no caller
//! that needs to downcast to a concrete cause. A closed enum keeps the failure
//! modes enumerable for the reviewer, following the same rule C2 used for
//! `ManifestError`. Every variant carries the text the operator needs to act on,
//! because 06 red line 9 wants the Chinese user-facing strings preserved and this
//! crate has no user-facing strings at all — these are all operator-facing.

use std::fmt;

/// Why a module could not be mounted.
///
/// A mount error means the process must not start: 03 §1's guarantee is that a
/// misdeclared module is not reachable, and a partial mount would break it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MountError {
    /// The module's registered routes and its manifest disagree.
    ///
    /// `problems` lists every difference found (missing handlers, extra handlers,
    /// method/path mismatches), so one build reports all of them.
    RouteSetMismatch {
        /// Module id, for the log line.
        module: String,
        /// One human-readable line per difference.
        problems: Vec<String>,
    },
    /// The same route id was registered twice.
    DuplicateRouteId {
        /// Module id, for the log line.
        module: String,
        /// The duplicated id.
        id: String,
    },
    /// The manifest failed [`contracts::manifest::ModuleManifest::validate`].
    InvalidManifest {
        /// Module id, when it could be read at all.
        module: String,
        /// The validator's message.
        reason: String,
    },
    /// A `native-module` / `core-service` manifest with no routes cannot be
    /// mounted: there is nothing to serve and the gateway would never route here.
    NoRoutes {
        /// Module id.
        module: String,
    },
    /// A `/internal/*` path collided with a business route. The internal namespace
    /// is reserved (03 §3.3) and a module may not shadow it.
    ReservedPath {
        /// The offending path.
        path: String,
    },
}

impl MountError {
    /// The machine-readable code, used in the log line and in tests.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            MountError::RouteSetMismatch { .. } => "route_set_mismatch",
            MountError::DuplicateRouteId { .. } => "duplicate_route_id",
            MountError::InvalidManifest { .. } => "invalid_manifest",
            MountError::NoRoutes { .. } => "no_routes",
            MountError::ReservedPath { .. } => "reserved_path",
        }
    }
}

impl fmt::Display for MountError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MountError::RouteSetMismatch { module, problems } => {
                write!(
                    formatter,
                    "module `{module}` cannot be mounted: its registered routes and its manifest \
                     disagree (03-contracts.md section 1 forbids a module adding a route or changing \
                     one). {}. Refusing to start rather than serving a partial route table.",
                    problems.join("; ")
                )
            }
            MountError::DuplicateRouteId { module, id } => write!(
                formatter,
                "module `{module}` registered route id `{id}` twice; route ids are the manifest's \
                 primary key (03-contracts.md section 2)"
            ),
            MountError::InvalidManifest { module, reason } => write!(
                formatter,
                "module `{module}` has an invalid manifest.json: {reason} (03-contracts.md section 2)"
            ),
            MountError::NoRoutes { module } => write!(
                formatter,
                "module `{module}` declared no routes, so there is nothing to mount; a \
                 native-module owns at least one row of contracts/routes.yaml (03-contracts.md \
                 section 2)"
            ),
            MountError::ReservedPath { path } => write!(
                formatter,
                "`{path}` is inside the reserved `/internal/` namespace, which the SDK owns (03 \
                 section 3.3); a module may not register a handler there"
            ),
        }
    }
}

impl std::error::Error for MountError {}

/// Why the standalone runner stopped.
///
/// Only two outcomes are expected: a clean drain-triggered shutdown, or a socket
/// error. Everything else is a bug and should panic rather than be mapped here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServeError {
    /// The socket could not be bound or removed.
    Socket {
        /// Path that failed.
        path: String,
        /// The OS error, rendered.
        reason: String,
    },
    /// A listener `accept` failed. axum retries transient errors itself, so this is
    /// reported rather than swallowed.
    Accept {
        /// The OS error, rendered.
        reason: String,
    },
}

impl ServeError {
    /// The machine-readable code.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            ServeError::Socket { .. } => "socket",
            ServeError::Accept { .. } => "accept",
        }
    }
}

impl fmt::Display for ServeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ServeError::Socket { path, reason } => {
                write!(
                    formatter,
                    "cannot bind the module socket `{path}`: {reason}"
                )
            }
            ServeError::Accept { reason } => {
                write!(formatter, "the module socket stopped accepting: {reason}")
            }
        }
    }
}

impl std::error::Error for ServeError {}

/// Why the tracing subscriber could not be installed.
///
/// Installing twice in one process is a programming error (a module binary calls
/// [`crate::logging::init`] once), but the SDK does not own `main`, so it reports
/// instead of panicking. The second call returning
/// [`LogError::AlreadyInitialised`] is what makes the in-process test harness safe
/// to run many modules in one binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogError {
    /// A global subscriber is already installed.
    AlreadyInitialised,
    /// A filter directive from `RUST_LOG` was invalid.
    InvalidFilter {
        /// The directive that failed to parse.
        directive: String,
    },
}

impl fmt::Display for LogError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LogError::AlreadyInitialised => {
                formatter.write_str("a tracing subscriber is already installed in this process")
            }
            LogError::InvalidFilter { directive } => write!(
                formatter,
                "RUST_LOG directive `{directive}` is not a valid filter"
            ),
        }
    }
}

impl std::error::Error for LogError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_error_has_a_stable_code() {
        assert_eq!(
            MountError::RouteSetMismatch {
                module: "demo".into(),
                problems: vec!["x".into()]
            }
            .code(),
            "route_set_mismatch"
        );
        assert_eq!(
            MountError::DuplicateRouteId {
                module: "demo".into(),
                id: "a".into()
            }
            .code(),
            "duplicate_route_id"
        );
        assert_eq!(
            MountError::InvalidManifest {
                module: "demo".into(),
                reason: "bad".into()
            }
            .code(),
            "invalid_manifest"
        );
        assert_eq!(
            MountError::NoRoutes {
                module: "demo".into()
            }
            .code(),
            "no_routes"
        );
        assert_eq!(
            MountError::ReservedPath {
                path: "/internal/x".into()
            }
            .code(),
            "reserved_path"
        );
        assert_eq!(
            ServeError::Socket {
                path: "/run/x".into(),
                reason: "e".into()
            }
            .code(),
            "socket"
        );
        assert_eq!(ServeError::Accept { reason: "e".into() }.code(), "accept");
    }

    #[test]
    fn messages_name_the_rule_and_the_offender() {
        let error = MountError::RouteSetMismatch {
            module: "catalog".into(),
            problems: vec!["registered but not declared: catalog.secret".into()],
        };
        let text = error.to_string();
        assert!(text.contains("catalog"), "{text}");
        assert!(text.contains("catalog.secret"), "{text}");
        assert!(text.contains("03-contracts.md section 1"), "{text}");
        assert!(text.contains("Refusing to start"), "{text}");

        let error = MountError::NoRoutes {
            module: "catalog".into(),
        };
        assert!(error.to_string().contains("section 2"), "{error}");

        let error = MountError::ReservedPath {
            path: "/internal/health".into(),
        };
        assert!(error.to_string().contains("section 3.3"), "{error}");
    }

    #[test]
    fn log_errors_explain_themselves() {
        assert!(LogError::AlreadyInitialised.to_string().contains("already"));
        assert!(LogError::InvalidFilter {
            directive: "nope=xyz".into()
        }
        .to_string()
        .contains("nope=xyz"));
    }
}
