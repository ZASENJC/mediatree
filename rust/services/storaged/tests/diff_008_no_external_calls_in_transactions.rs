//! DIFF-008: nothing in this process waits for the network or another program, so no
//! transaction can.

use std::path::{Path, PathBuf};

const FORBIDDEN: [&str; 10] = [
    "reqwest",
    "hyper",
    "ureq",
    "curl",
    "process::Command",
    "Command::new",
    "TcpStream",
    "UdpSocket",
    "std::net",
    "tokio::net",
];

/// These listen on the socket and never open a transaction.
const LISTENERS: [&str; 2] = ["http.rs", "main.rs"];

fn crate_path(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(relative)
}

fn sources(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, found);
        } else {
            found.push(path);
        }
    }
}

fn code(path: &Path) -> String {
    let source = std::fs::read_to_string(path).unwrap();
    let comment = |line: &&str| !line.trim_start().starts_with("//");
    source
        .lines()
        .filter(comment)
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn no_command_reaches_the_network_or_starts_a_process() {
    let mut files = Vec::new();
    sources(&crate_path("src"), &mut files);
    assert!(files.len() > 10);
    for file in files {
        if LISTENERS.iter().any(|name| file.ends_with(name)) {
            continue;
        }
        let code = code(&file);
        for token in FORBIDDEN {
            assert!(!code.contains(token), "{} uses `{token}`", file.display());
        }
    }
}

#[test]
fn every_write_transaction_is_immediate() {
    let mut files = Vec::new();
    sources(&crate_path("src"), &mut files);
    for file in files {
        let code = code(&file);
        for token in [
            "TransactionBehavior::Deferred",
            "TransactionBehavior::Exclusive",
        ] {
            assert!(!code.contains(token), "{} uses `{token}`", file.display());
        }
    }
}

#[test]
fn the_manifest_has_no_client_dependency() {
    let manifest = std::fs::read_to_string(crate_path("Cargo.toml")).unwrap();
    for name in ["reqwest", "hyper", "ureq", "curl", "mt-net", "mt-proc"] {
        let declared = |line: &str| line.starts_with(name);
        assert!(
            !manifest.lines().any(declared),
            "storaged depends on {name}"
        );
    }
}
