//! `mt-fs`: path containment, symlink-escape rejection, atomic writes.
//!
//! The three Python helpers this replaces each re-implemented "is this path inside
//! that directory?", and the one that got it wrong (the updater's tar extraction)
//! is a recorded security defect. So the API is built around a value that cannot be
//! obtained without passing the check: [`Root`] resolves, [`Contained`] carries the
//! proof, and [`archive::extract`] validates an entire archive before it writes a
//! single byte.
//!
//! ```
//! use mt_fs::Root;
//!
//! let dir = std::env::temp_dir();
//! let root = Root::new(&dir).unwrap();
//! // Inside: fine.
//! assert!(root.resolve_for_create("ok.txt").is_ok());
//! // Above the root: refused, textually, before any filesystem call.
//! assert!(root.resolve_for_create("../ok.txt").is_err());
//! ```

#![forbid(unsafe_code)]

pub mod archive;
pub mod path;

pub use archive::{
    extract, extract_file, resolve_link_target, validate_all, validate_member, writable_mode,
    ArchiveError, ExtractReport, Limits, ValidatedMember,
};
pub use path::{
    clean_untrusted, read_capped, write_atomic, write_atomic_with, Contained, PathError, Root,
};
