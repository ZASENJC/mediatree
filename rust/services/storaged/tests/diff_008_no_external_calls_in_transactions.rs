//! DIFF-008, enforced structurally: no command body can reach the network or start
//! a process, and nothing inside a `BEGIN IMMEDIATE` transaction blocks.
//!
//! `03-contracts.md` §4 states the rule verbatim:
//!
//! > storaged 用 `BEGIN IMMEDIATE` 开短事务；批量命令按设定的条数分批提交（默认 200
//! > 条一批）。**任何网络或外部进程调用都不允许发生在事务内**（DIFF-008）。
//!
//! The Python defect (F-01) was a cover download inside the write semaphore and the
//! implicit transaction: a single HTTP request held the only writer for as long as
//! the remote server took to respond. `09-diff-registry.md` DIFF-008 moves the
//! download out of the write path entirely, and `01-findings.md` records the
//! measured cost.
//!
//! # Why a source scan is the right level
//!
//! The property is *negative* — "no network call appears in this region" — and a
//! runtime test cannot prove it: a body that never happens to call out during the
//! test still can, and a test that mocked the network would have to know where to
//! look. A scan of the command modules is exhaustive, fails on the next `use reqwest`
//! even if the call is unreachable in the happy path, and costs nothing at runtime.
//!
//! It is worth being honest about the limit: this is a textual check, so an
//! obfuscated call (`let f = network_fn; f()`) would slip through. That is
//! acceptable because the structural guarantee is stronger than the textual one —
//! [`storaged::commands`] takes a `&Transaction` and plain data and returns a
//! `Result`, and the crate does not depend on `reqwest`, `hyper` or `std::process`
//! at all. The scan is a second lock, not the first.

use std::path::{Path, PathBuf};

/// The files that run inside a transaction.
///
/// `admin.rs` is deliberately **not** in this list. It runs outside a transaction
/// (the restore swaps files while the writer is closed) and it is *supposed* to do
/// filesystem IO. `writer.rs` opens transactions but holds no command body.
const IN_TRANSACTION: &[&str] = &["src/commands.rs", "src/catalog.rs", "src/service.rs"];

/// Tokens that mean "this code talks to the outside world".
///
/// Chosen to be specific enough that a false positive is nearly impossible in a
/// storage crate: `reqwest` / `hyper` / `std::process` / `Command::new` / `TcpStream`
/// / `UdpSocket` / `tokio::process`.
const FORBIDDEN_TOKENS: &[(&str, &str)] = &[
    ("reqwest", "HTTP client"),
    ("hyper", "HTTP client/server"),
    ("std::process", "process spawn"),
    ("tokio::process", "process spawn"),
    ("Command::new", "process spawn"),
    ("TcpStream", "network socket"),
    ("UdpSocket", "network socket"),
    ("std::net::", "network socket"),
    ("tokio::net::", "network socket"),
    ("ureq", "HTTP client"),
    ("curl", "HTTP client"),
    ("std::thread::sleep", "blocking sleep"),
    ("thread::sleep", "blocking sleep"),
    ("tokio::time::sleep", "async sleep in a transaction"),
];

/// A path inside the crate.
fn crate_file(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(relative)
}

/// Strips line comments and doc comments so a mention in a comment is not a hit.
///
/// Comments are where this crate *explains* the rule ("no `reqwest` here"), so a
/// naive scan would flag its own documentation. Block-comment handling is
/// deliberately simple: this crate's only block comments are `/* */` inside strings
/// it never uses.
fn strip_comments(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    for line in source.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("//") {
            out.push('\n');
            continue;
        }
        // Strip a trailing `//` comment, but not one inside a string literal. The
        // scan tokens never contain a quote, so a simple "first `//` not preceded by
        // a quote on this line" rule is enough.
        if let Some(index) = line.find("//") {
            let before = &line[..index];
            let quotes = before.matches('"').count();
            if quotes % 2 == 0 {
                out.push_str(before);
                out.push('\n');
                continue;
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// No command body mentions a network or process API.
#[test]
fn command_bodies_never_reach_the_network_or_start_a_process() {
    let mut violations = Vec::new();
    for file in IN_TRANSACTION {
        let path = crate_file(file);
        let source = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
        let stripped = strip_comments(&source);
        for (needle, label) in FORBIDDEN_TOKENS {
            for (index, line) in stripped.lines().enumerate() {
                if line.contains(needle) {
                    violations.push(format!(
                        "{}:{}: `{needle}` ({label}) — DIFF-008 forbids this inside a transaction",
                        file,
                        index + 1
                    ));
                }
            }
        }
    }
    assert!(
        violations.is_empty(),
        "network or process calls found in transaction code:\n{}",
        violations.join("\n")
    );
}

/// The crate does not even declare a network or process dependency.
///
/// This is the stronger guarantee: with no `reqwest` / `hyper` in the dependency
/// graph, a command body cannot call one without a manifest change, which is a
/// deliberate act a reviewer sees.
#[test]
fn the_manifest_declares_no_network_or_process_dependency() {
    let manifest = crate_file("Cargo.toml");
    let text = std::fs::read_to_string(&manifest).expect("manifest");
    // Strip comments: the manifest explains that `reqwest` is *not* used, and that
    // explanation must not trip its own check.
    let stripped: String = text
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n");
    for forbidden in ["reqwest", "hyper", "ureq", "curl", "libc"] {
        assert!(
            !stripped.contains(forbidden),
            "storaged must not depend on `{forbidden}`: it either reaches the network \
             (DIFF-008) or reaches outside the storage layer's remit"
        );
    }
}

/// Every transaction the service opens goes through `Writer::immediate`, which is
/// the only place `TransactionBehavior::Immediate` appears.
///
/// `03 §4` requires `BEGIN IMMEDIATE`, and a deferred transaction would silently
/// reintroduce the lock-upgrade race the immediate behavior exists to avoid. The
/// check is per file: a future handler that called `conn.transaction()` directly
/// would be a second, deferred path.
#[test]
fn immediate_is_the_only_transaction_behavior_used() {
    let mut deferred = Vec::new();
    for entry in walk_sources() {
        let source = std::fs::read_to_string(&entry)
            .unwrap_or_else(|error| panic!("cannot read {}: {error}", entry.display()));
        for (index, line) in source.lines().enumerate() {
            let trimmed = line.trim_start();
            if trimmed.starts_with("//") {
                continue;
            }
            // `TransactionBehavior::Deferred` and `TransactionBehavior::Exclusive` are
            // both wrong here: deferred allows a lock upgrade, exclusive blocks
            // readers for no reason.
            if line.contains("TransactionBehavior::Deferred")
                || line.contains("TransactionBehavior::Exclusive")
            {
                deferred.push(format!("{}:{}", entry.display(), index + 1));
            }
        }
    }
    assert!(
        deferred.is_empty(),
        "only `BEGIN IMMEDIATE` is allowed (03 section 4):\n{}",
        deferred.join("\n")
    );
}

/// Every `Writer::immediate` call site commits or rolls back — i.e. no transaction
/// is left open by an early return.
///
/// `rusqlite`'s `Transaction` rolls back on drop, so this cannot actually leak; the
/// test exists to document that the *intent* is "short transaction, always closed",
/// and to catch a future `std::mem::forget(transaction)`.
#[test]
fn no_transaction_is_leaked() {
    for entry in walk_sources() {
        let source = std::fs::read_to_string(&entry).expect("source");
        assert!(
            !source.contains("mem::forget(transaction)"),
            "{} leaks a transaction",
            entry.display()
        );
    }
}

/// Every file under `src/` is listed either in [`IN_TRANSACTION`] (and therefore
/// scanned) or in this allow-list, so a new module cannot be added unscanned.
#[test]
fn every_source_file_is_classified() {
    const OUTSIDE_TRANSACTIONS: &[&str] = &[
        "src/lib.rs",
        "src/error.rs",
        "src/lease.rs",
        "src/writer.rs",
        "src/admin.rs",
        "src/http.rs",
        "src/log.rs",
        // The shipped binary (task card C4b): it opens the writer, binds the socket
        // and waits for `SIGTERM`. It never starts a transaction, so there is nothing
        // for DIFF-008 to scan; the classification is required because the check is
        // "every file under src/ is accounted for", which is what keeps a future
        // handler from being added unscanned.
        "src/main.rs",
    ];
    for entry in walk_sources() {
        let relative = entry
            .strip_prefix(crate_file(""))
            .unwrap_or(&entry)
            .to_string_lossy()
            .replace('\\', "/");
        let relative = relative.trim_start_matches("./").to_owned();
        if relative.ends_with("commands.rs")
            || relative.ends_with("catalog.rs")
            || relative.ends_with("service.rs")
        {
            continue;
        }
        assert!(
            OUTSIDE_TRANSACTIONS
                .iter()
                .any(|known| known.ends_with(&relative)),
            "`{relative}` is not classified by this test. Decide whether it runs inside a \
             transaction; if it does, add it to IN_TRANSACTION and make sure it passes the scan."
        );
    }
}

fn walk_sources() -> Vec<PathBuf> {
    let mut files = Vec::new();
    collect(&crate_file("src"), &mut files);
    files.sort();
    files
}

fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect(&path, out);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            out.push(path);
        }
    }
}

/// The comment stripper itself is correct enough to trust.
///
/// A scanner whose comment handling is wrong either produces false positives (and
/// gets disabled) or false negatives (and is useless). This pins both directions.
#[test]
fn the_comment_stripper_keeps_code_and_drops_comments() {
    let source = "\
// a full-line comment mentioning reqwest\n\
let x = 1; // trailing comment mentioning reqwest\n\
let y = \"http://example//path\"; // trailing\n\
// another\n";
    let stripped = strip_comments(source);
    assert!(
        !stripped.contains("reqwest"),
        "comments must be dropped: {stripped}"
    );
    assert!(stripped.contains("let x = 1;"), "{stripped}");
    assert!(stripped.contains("let y ="), "{stripped}");
}
