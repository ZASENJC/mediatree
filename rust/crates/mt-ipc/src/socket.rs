//! Unix domain socket endpoints.
//!
//! 03-contracts.md section 3.1 fixes the address shape:
//! `/run/mediatree/<id>/<gen>.sock`, directory mode `0700`. Two properties matter
//! and neither is checked by `PathBuf::from`:
//!
//! * **The path must be absolute and already clean.** A relative path would resolve
//!   against whatever the process's working directory happens to be, so two
//!   processes started from different directories would not find each other. A path
//!   containing `..` would let a module id escape the run directory.
//! * **The path must fit `sockaddr_un`.** Linux allows 108 bytes including the NUL;
//!   macOS 104. Overrunning it truncates silently in some libc versions, which turns
//!   a bind failure into a bind *somewhere else*. [`MAX_ENDPOINT_BYTES`] is the
//!   conservative limit and the error is explicit.

use std::io;
use std::path::{Component, Path, PathBuf};

/// Largest socket path we accept: macOS's `sun_path` is 104 bytes including the
/// terminating NUL, so 103 usable. Using the smaller of the two platforms keeps a
/// path that works on a developer's Mac working in the Linux image.
pub const MAX_ENDPOINT_BYTES: usize = 103;

/// Where `/run/mediatree` lives (03 section 3.1).
pub const RUN_ROOT: &str = "/run/mediatree";

/// Why a socket operation failed.
#[derive(Debug)]
pub enum IpcError {
    /// The endpoint path is not usable (relative, contains `..`, too long).
    BadEndpoint {
        /// The offending path.
        path: String,
        /// Why it was rejected.
        reason: &'static str,
    },
    /// This platform has no Unix domain sockets.
    Unsupported,
    /// Connecting failed.
    Connect(io::Error),
    /// The peer closed or the socket broke mid-request.
    Io(io::Error),
    /// The peer sent something that is not a valid HTTP request.
    Malformed(String),
    /// The request or response exceeded a size limit.
    TooLarge {
        /// What was too large.
        what: &'static str,
        /// The limit that was hit.
        limit: usize,
    },
}

impl std::fmt::Display for IpcError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadEndpoint { path, reason } => {
                write!(
                    formatter,
                    "socket endpoint {path:?} is not usable: {reason}"
                )
            }
            Self::Unsupported => write!(formatter, "Unix domain sockets are not available here"),
            Self::Connect(error) => write!(formatter, "cannot connect: {error}"),
            Self::Io(error) => write!(formatter, "socket i/o error: {error}"),
            Self::Malformed(reason) => write!(formatter, "malformed message: {reason}"),
            Self::TooLarge { what, limit } => write!(formatter, "{what} exceeds {limit} bytes"),
        }
    }
}

impl std::error::Error for IpcError {}

impl From<io::Error> for IpcError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// A validated Unix socket path.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Endpoint {
    path: PathBuf,
}

impl Endpoint {
    /// Validate an existing path string.
    pub fn new(path: impl AsRef<Path>) -> Result<Self, IpcError> {
        let path = path.as_ref();
        let rendered = path.display().to_string();
        let bad = |reason: &'static str| IpcError::BadEndpoint {
            path: rendered.clone(),
            reason,
        };

        if !path.is_absolute() {
            return Err(bad("the path must be absolute"));
        }
        for component in path.components() {
            match component {
                Component::Normal(_) | Component::RootDir => {}
                // `Component::CurDir` never appears here: `Path::components` already
                // collapses `.` segments, so `/run/./x.sock` *is* `/run/x.sock` and
                // needs no separate rejection.
                Component::CurDir => {}
                Component::ParentDir => return Err(bad("the path must not contain '..'")),
                Component::Prefix(_) => return Err(bad("the path must not have a prefix")),
            }
        }
        if rendered.len() > MAX_ENDPOINT_BYTES {
            return Err(bad("the path is longer than sockaddr_un allows"));
        }
        Ok(Self {
            path: path.to_path_buf(),
        })
    }

    /// `/run/mediatree/<id>/<generation>.sock`, the layout from 03 section 3.1.
    ///
    /// `id` is validated with the same rules as a module id in the manifest: ASCII
    /// letters, digits, `-` and `_`, first character a letter. Without that check an
    /// id of `../../etc` would escape the run directory even though [`Endpoint::new`]
    /// refuses `..` - because it would be joined *after* validation.
    pub fn module_socket(module_id: &str, generation: u64) -> Result<Self, IpcError> {
        let bad_id = |reason: &'static str| IpcError::BadEndpoint {
            path: module_id.to_string(),
            reason,
        };
        if module_id.is_empty() {
            return Err(bad_id("module id is empty"));
        }
        let mut chars = module_id.chars();
        let first = chars.next().expect("checked non-empty");
        if !first.is_ascii_alphabetic() {
            return Err(bad_id("module id must start with an ASCII letter"));
        }
        if !module_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err(bad_id(
                "module id may only contain ASCII letters, digits, '-' and '_'",
            ));
        }
        Self::new(format!("{RUN_ROOT}/{module_id}/{generation}.sock"))
    }

    /// The path in a form `UnixListener::bind` accepts.
    #[must_use]
    pub fn as_path(&self) -> &Path {
        &self.path
    }

    /// Display form, for log lines and error messages.
    #[must_use]
    pub fn display(&self) -> String {
        self.path.display().to_string()
    }
}

impl std::fmt::Display for Endpoint {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.display())
    }
}

/// A connected Unix socket, boxed so the rest of the crate does not have to be
/// `cfg(unix)`-aware.
#[cfg(unix)]
pub type IpcStream = std::os::unix::net::UnixStream;

/// Placeholder so the public type exists on non-Unix platforms.
#[cfg(not(unix))]
pub struct IpcStream;

/// Connect to a module's socket.
///
/// The socket is set to a write/read timeout by the caller through [`IpcStream`]'s
/// own setters; nothing here blocks forever on a peer that accepted and went quiet,
/// because [`client::InternalClient`] applies its own deadlines.
pub fn connect(endpoint: &Endpoint) -> Result<IpcStream, IpcError> {
    #[cfg(unix)]
    {
        std::os::unix::net::UnixStream::connect(endpoint.as_path()).map_err(IpcError::Connect)
    }
    #[cfg(not(unix))]
    {
        let _ = endpoint;
        Err(IpcError::Unsupported)
    }
}

/// Is this platform able to use Unix domain sockets?
#[must_use]
pub const fn supported() -> bool {
    cfg!(unix)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_documented_layout_is_built() {
        let endpoint = Endpoint::module_socket("catalog", 3).unwrap();
        assert_eq!(
            endpoint.as_path(),
            Path::new("/run/mediatree/catalog/3.sock")
        );
    }

    #[test]
    fn a_traversal_or_absolute_module_id_is_refused() {
        // `/run/mediatree/<id>` is joined after validation, so the id itself has to
        // be checked: `../../etc` would otherwise produce `/run/etc/3.sock`.
        for id in ["../escape", "..", "a/b", "/abs", "", "1catalog", "cat log"] {
            let error = Endpoint::module_socket(id, 1).unwrap_err();
            assert!(
                matches!(error, IpcError::BadEndpoint { .. }),
                "{id:?} gave {error:?}"
            );
        }
    }

    #[test]
    fn endpoint_validation_rejects_relative_and_traversal_paths() {
        assert!(Endpoint::new("/run/mediatree/x/1.sock").is_ok());
        // `.` segments are collapsed by `Path::components`, so they are accepted and
        // mean the same thing. `..` is the one that has to be refused.
        assert_eq!(
            Endpoint::new("/run/./x.sock").unwrap().as_path(),
            Path::new("/run/./x.sock")
        );
        for path in ["run/mediatree/x.sock", "/run/../etc/x.sock", "../x.sock"] {
            let error = Endpoint::new(path).unwrap_err();
            assert!(
                matches!(error, IpcError::BadEndpoint { .. }),
                "{path:?} gave {error:?}"
            );
        }
    }

    #[test]
    fn an_overlong_endpoint_is_refused_not_truncated() {
        let long = format!("/run/mediatree/{}.sock", "a".repeat(MAX_ENDPOINT_BYTES));
        let error = Endpoint::new(&long).unwrap_err();
        match error {
            IpcError::BadEndpoint { reason, .. } => {
                assert!(reason.contains("sockaddr_un"), "{reason}")
            }
            other => panic!("expected BadEndpoint, got {other:?}"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_real_socket_round_trips() {
        let dir = std::env::temp_dir().join(format!("mt-ipc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("probe.sock");
        let _ = std::fs::remove_file(&path);
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let endpoint = Endpoint::new(&path).unwrap();

        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            use std::io::Write;
            stream.write_all(b"hello").unwrap();
        });

        let mut stream = connect(&endpoint).unwrap();
        use std::io::Read;
        let mut buffer = String::new();
        stream.read_to_string(&mut buffer).unwrap();
        handle.join().unwrap();
        assert_eq!(buffer, "hello");
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn connecting_to_a_missing_socket_is_an_error_not_a_panic() {
        let endpoint = Endpoint::new("/tmp/mediatree-definitely-absent.sock").unwrap();
        assert!(matches!(connect(&endpoint), Err(IpcError::Connect(_))));
    }
}
