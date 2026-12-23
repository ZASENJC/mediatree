mod cleanup;
mod golden;
mod home;
mod keeping;
mod listing;
mod log;
mod offline;
mod patience;
mod random;
mod renames;
mod run;
mod status;

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

fn golden_file(name: &str) -> Value {
    let path = repo().join("fixtures/golden/scan").join(name);
    serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
}

fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}

fn touch(root: &Path, name: &str) {
    let path = root.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, b"").unwrap();
}
