//! 路径安全：限定根目录、原子写入、归档解包。用法与约束见 README。

#![forbid(unsafe_code)]

pub mod archive;
mod path;
mod write;

pub use archive::zip::extract_zip;
pub use archive::{extract_archive, extract_file, ArchiveError, ExtractReport, Limits};
pub use path::{clean_untrusted, read_capped, Contained, PathError, Root};
pub use write::{write_atomic, write_atomic_with};
