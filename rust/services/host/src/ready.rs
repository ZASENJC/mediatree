//! `mt-host ready [模块…]`: whether everything works that belongs to the running version,
//! apart from the modules named, and whether the image is complete.
//!
//! The updater asks this with `docker exec` before it deletes the old container. The script
//! that asks is the one of the version being replaced, so the exit statuses and the two
//! lines of output may never change. A version without this command answers 1.

use std::path::Path;
use std::time::Duration;

use crate::hotswap::process::internal_call;
use crate::launcher::releases::absent_files;
use crate::run_dir;
use crate::supervisor::HostPaths;
use crate::trial::{list, Missing, Readiness, Trouble};

const WORKS: u8 = 0;
/// Something is still starting.
const WAITING: u8 = 3;
/// Something was given up, or is not there at all.
const FAILED: u8 = 4;
/// The library is brought back to the state before an unfinished restore, for however long
/// that takes.
const RESTORING: u8 = 5;

const TIMEOUT: Duration = Duration::from_secs(5);

/// The exit status and the text to print: the ids of all that does not work on the first
/// line, the reasons for the status on the second. An incomplete image has no id, because
/// it cannot be left out.
///
/// # Errors
///
/// An operator-facing reason when no host answers.
pub async fn run(
    run_root: Option<&Path>,
    image: &Path,
    ignored: &[&str],
) -> Result<(u8, String), String> {
    for root in run_dir::candidates(run_root, &run_dir::shared()) {
        let socket = HostPaths::for_data_dir(Path::new("/"))
            .with_run_root(&root)
            .host_socket;
        let answer = internal_call(&socket, "GET", "/internal/ready", None, "", None, TIMEOUT);
        let answer = answer.await.ok();
        let answer = answer.and_then(|answer| serde_json::from_slice(&answer.body).ok());
        if let Some(readiness) = answer {
            return Ok(judge(readiness, &absent_files(image), ignored));
        }
    }
    Err("没有正在运行的 MediaTree 服务".to_string())
}

fn judge(readiness: Readiness, absent: &[String], ignored: &[&str]) -> (u8, String) {
    let mut missing: Vec<Missing> = readiness
        .missing
        .into_iter()
        .filter(|part| !ignored.contains(&part.id.as_str()))
        .collect();
    let status = if readiness.restoring {
        RESTORING
    } else if !absent.is_empty() {
        FAILED
    } else if missing.is_empty() {
        WORKS
    } else if missing.iter().all(|part| part.trouble == Trouble::Waiting) {
        WAITING
    } else {
        FAILED
    };
    let ids: Vec<&str> = missing.iter().map(|part| part.id.as_str()).collect();
    let ids = ids.join(" ");
    if status == FAILED {
        // The others may only wait for these.
        missing.retain(|part| part.trouble != Trouble::Waiting);
    }
    let mut reasons = list(&missing);
    if let [first, ..] = absent {
        let count = absent.len();
        reasons = format!("镜像不完整，缺少 {count} 个文件，例如 {first}。{reasons}");
    }
    // The reasons quote what programs reported, which may contain anything.
    let reasons = reasons.replace(char::is_control, " ");
    (status, format!("{ids}\n{reasons}\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn judged(restoring: bool, missing: &[(&str, &str)], ignored: &[&str]) -> (u8, String) {
        judge(readiness(restoring, missing), &[], ignored)
    }

    fn readiness(restoring: bool, missing: &[(&str, &str)]) -> Readiness {
        let missing: Vec<_> = missing
            .iter()
            .map(|(id, trouble)| json!({ "id": id, "trouble": trouble, "reason": "a\nb" }))
            .collect();
        let readiness = json!({ "restoring": restoring, "missing": missing });
        serde_json::from_value(readiness).expect("answer")
    }

    #[test]
    fn the_status_tells_whether_waiting_can_help() {
        let scan = ("scan", "waiting");
        let gateway = ("gateway", "failing");
        assert_eq!(judged(false, &[], &[]), (0, "\n\n".to_string()));
        assert_eq!(
            judged(false, &[scan], &[]),
            (3, "scan\nscan 没有就绪：a b\n".to_string())
        );
        assert_eq!(
            judged(false, &[scan, gateway], &[]),
            (4, "scan gateway\ngateway 反复启动失败：a b\n".to_string())
        );
        assert_eq!(judged(false, &[("scan", "unusable")], &[]).0, 4);
        assert_eq!(judged(true, &[scan, gateway], &["scan", "gateway"]).0, 5);
    }

    /// DIFF-138
    #[test]
    fn an_incomplete_image_does_not_work() {
        let absent = ["a/1".to_string(), "b/2".to_string()];
        let text = "\n镜像不完整，缺少 2 个文件，例如 a/1。\n".to_string();
        assert_eq!(judge(readiness(false, &[]), &absent, &[]), (4, text));
        let scan = readiness(false, &[("scan", "waiting")]);
        let (status, text) = judge(scan, &absent, &[]);
        assert_eq!((status, text.lines().next()), (4, Some("scan")));
        assert_eq!(judge(readiness(true, &[]), &absent, &[]).0, 5);
    }

    #[test]
    fn what_did_not_work_before_is_left_out() {
        let missing = [("scan", "failing"), ("catalog", "waiting")];
        let (status, text) = judged(false, &missing, &["scan"]);
        assert_eq!((status, text.contains("scan")), (3, false));
        assert_eq!(judged(false, &missing, &["scan", "catalog"]).0, 0);
    }
}
