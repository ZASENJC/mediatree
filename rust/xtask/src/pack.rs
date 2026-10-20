//! `bundle` and `sign`: placeholders with a real argument contract.
//!
//! Both subcommands exist in C1 so that `cargo xtask bundle` / `sign` compile and
//! give an actionable message instead of `error: no such subcommand`. The real
//! behaviour belongs to **G1** (multi-arch image build) and **G3** (application
//! package build, per-module sha256, ed25519 signature), which also need:
//!
//!   * the private signing key (local only, or a CI secret - never in the repo),
//!   * the module manifests of `03-contracts.md` section 2,
//!   * JCS canonicalisation for the signature payload.
//!
//! The argument parsing below is written now so those two cards fill in the body
//! rather than redesigning the CLI: a card that changes a flag has to update this
//! file and the caller in `scripts/` together.

use std::path::Path;

use crate::support::{Finding, Report};

/// Exit code for "not implemented yet". Distinct from 0 (success) and 1
/// (findings), so a script can tell a placeholder from a real failure.
pub const NOT_IMPLEMENTED_EXIT: i32 = 3;

/// `cargo xtask bundle --out <dir> [--modules <dir>]`
pub fn bundle(out: Option<&Path>) -> Report {
    let mut report = Report::new("bundle");
    match out {
        Some(dir) => report.note(format!("requested output directory: {}", dir.display())),
        None => report.note("no --out given (G3 will require one)"),
    }
    report.note("required inputs not available yet: module.json manifests (C2) and the per-module sha256 list (G3)");
    report.push(Finding::global(
        "未实现：xtask bundle 属于 G3（应用包构建、按模块写 sha256、ed25519 签名）与 G1（多架构镜像）。\
         现在只校验参数并给出提示；请按 docs/rust-refactor/07-workstreams.md 的 G1 / G3 任务卡实现后再调用。",
    ));
    report
}

/// `cargo xtask sign --bundle <dir> [--key-id <id>]`
pub fn sign(bundle_dir: Option<&Path>, key_id: Option<&str>) -> Report {
    let mut report = Report::new("sign");
    match bundle_dir {
        Some(dir) => {
            let exists = dir.is_dir();
            report.note(format!(
                "bundle directory: {} (exists: {exists})",
                dir.display()
            ));
            if !exists {
                report.push(Finding::in_file(dir, "bundle directory does not exist"));
            }
        }
        None => report.note("no --bundle given (G3 will require one)"),
    }
    match key_id {
        Some(id) => report.note(format!("key id: {id}")),
        None => {
            report.note("no --key-id given; the release default is `mediatree-release-1` (03 §2)")
        }
    }
    report.note(
        "signing key is intentionally absent: private keys live only on the release machine or in a CI secret \
         (06 red line 10 - no card may create or read credentials)",
    );
    report.push(Finding::global(
        "未实现：xtask sign 属于 G3（ed25519 签名，签名对象是去掉 signature 字段后按 JCS 规范化的 JSON）。\
         现在只校验参数并给出提示；请按 docs/rust-refactor/07-workstreams.md 的 G3 任务卡实现后再调用。",
    ));
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundle_is_a_placeholder_with_a_chinese_message() {
        let report = bundle(Some(Path::new("dist")));
        assert_eq!(report.name, "bundle");
        assert!(!report.is_ok());
        assert!(report.findings[0].message.contains("未实现"));
        assert!(report.findings[0].message.contains("G3"));
    }

    #[test]
    fn sign_reports_a_missing_bundle_directory() {
        let report = sign(Some(Path::new("/nonexistent/mediatree-bundle")), None);
        assert!(report
            .findings
            .iter()
            .any(|finding| finding.message.contains("does not exist")));
        assert!(report
            .findings
            .iter()
            .any(|finding| finding.message.contains("G3")));
    }
}
