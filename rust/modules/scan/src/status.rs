//! `/api/scan/status`: a library's scan and the scraping after it as one state, as Python did.

use std::collections::HashMap;
use std::time::Duration;

use jiff::Timestamp;
use sdk::{ClientError, Task, TaskQuery, TaskState};
use serde_json::{json, Map, Value};

use crate::jobs::{is_finished, KIND};
use crate::service::Scan;

const METADATA: &str = "metadata";
const SCOPE: &str = "library:";
/// How long scraping may take to start after a scan before the scan counts as all there was.
const HANDOVER: Duration = Duration::from_secs(30);
/// Enough for the latest task of every library.
const RECENT: u32 = 200;

/// What is known about one library.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct Latest<'a> {
    pub scan: Option<&'a Task>,
    pub scrape: Option<&'a Task>,
    /// Whether the metadata module can take over after a scan.
    pub can_scrape: bool,
    /// Whether the library's scraper is `none`.
    pub scraping_disabled: bool,
}

pub(crate) async fn one_library(scan: &Scan, media_root: &str) -> Result<Value, ClientError> {
    let scope = Some(format!("{SCOPE}{media_root}"));
    let (scans, scrapes) = tasks(scan, scope, 1).await?;
    let latest = Latest {
        scan: scans.first(),
        scrape: scrapes.first(),
        ..Latest::default()
    };
    if latest.scan.is_none() && latest.scrape.is_none() {
        return Ok(json!({
            "media_root": media_root,
            "status": "not_found",
            "done": 0,
            "total": 0,
        }));
    }
    Ok(describe(scan, media_root, latest, can_scrape(scan).await).await)
}

pub(crate) async fn all_libraries(scan: &Scan) -> Result<Value, ClientError> {
    let (scans, scrapes) = tasks(scan, None, RECENT).await?;
    let mut libraries: HashMap<&str, Latest<'_>> = HashMap::new();
    for task in &scans {
        if let Some(media_root) = task.scope.strip_prefix(SCOPE) {
            let latest = libraries.entry(media_root).or_default();
            latest.scan = latest.scan.or(Some(task));
        }
    }
    for task in &scrapes {
        if let Some(media_root) = task.scope.strip_prefix(SCOPE) {
            let latest = libraries.entry(media_root).or_default();
            latest.scrape = latest.scrape.or(Some(task));
        }
    }
    let can_scrape = !libraries.is_empty() && can_scrape(scan).await;
    let mut roots = Map::new();
    for (media_root, latest) in libraries {
        let state = describe(scan, media_root, latest, can_scrape).await;
        roots.insert(media_root.to_owned(), state);
    }
    Ok(json!({ "roots": roots }))
}

async fn can_scrape(scan: &Scan) -> bool {
    scan.platform
        .capabilities()
        .is_available("metadata@1")
        .await
}

/// Scan and scrape tasks, newest first.
async fn tasks(
    scan: &Scan,
    scope: Option<String>,
    limit: u32,
) -> Result<(Vec<Task>, Vec<Task>), ClientError> {
    let query = |kind: &str| TaskQuery {
        kind: Some(kind.to_owned()),
        scope: scope.clone(),
        limit: Some(limit),
        ..TaskQuery::default()
    };
    let scrapes = TaskQuery {
        owner: Some(METADATA.to_owned()),
        ..query("scrape")
    };
    let (tasks, scans) = (scan.platform.tasks(), query(KIND));
    tokio::try_join!(tasks.list(&scans), tasks.list(&scrapes))
}

async fn describe(
    scan: &Scan,
    media_root: &str,
    mut latest: Latest<'_>,
    can_scrape: bool,
) -> Value {
    latest.can_scrape = can_scrape;
    let settings = scan.settings(media_root).await.unwrap_or_else(|error| {
        tracing::warn!(%error, "cannot read the settings of {media_root}");
        None
    });
    latest.scraping_disabled = settings.is_some_and(|library| library.scraper == "none");
    state(media_root, latest, Timestamp::now())
}

pub(crate) fn state(media_root: &str, latest: Latest<'_>, now: Timestamp) -> Value {
    let mut state = json!({
        "media_root": media_root,
        "status": "",
        "done": 0,
        "total": 0,
        "success": 0,
        "failed": 0,
        "skipped": 0,
        "active_concurrency": 0,
        "trigger": null,
    });
    let is_live = |task: &Task| !is_finished(task.state);
    // A finished scrape belongs to the scan only if it started later.
    let scrape = latest.scrape.filter(|scrape| {
        let created = |task: &Task| task.created_at.as_str().map(str::to_owned);
        let is_later = |scan: &Task| created(scrape) >= created(scan);
        is_live(scrape) || latest.scan.is_none_or(is_later)
    });
    let status = match (scrape, latest.scan) {
        // A scan waits for the scraping that is under way.
        (Some(scrape), _) if is_live(scrape) => "scraping",
        (_, Some(scan)) if is_live(scan) => "scanning",
        (Some(scrape), _) => scrape.state.as_str(),
        (None, _) => after_scan(&latest, now),
    };
    let progress = scrape.filter(|_| status != "scanning");
    for (key, value) in progress
        .and_then(|task| task.progress.as_object())
        .into_iter()
        .flatten()
    {
        state[key] = value.clone();
    }
    state["status"] = status.into();
    if status == "done" && scrape.is_none() && !latest.can_scrape {
        state["metadata_unavailable"] = true.into();
    }
    let trigger = latest.scan.or(scrape).map(|task| task.trigger.as_str());
    state["trigger"] = trigger.into();
    if let Some(reason) = latest
        .scan
        .and_then(|scan| scan.result.get("cleanup_skipped"))
    {
        state["cleanup_skipped"] = reason.clone();
    }
    if status == "failed" {
        let failed = scrape.or(latest.scan);
        state["error"] = failed.map_or(Value::Null, |task| task.error.clone());
    }
    state
}

/// The state of a finished scan that no scraping has followed yet.
fn after_scan(latest: &Latest<'_>, now: Timestamp) -> &'static str {
    let Some(scan) = latest.scan else {
        return "done";
    };
    if scan.state != TaskState::Done {
        return scan.state.as_str();
    }
    if latest.scraping_disabled {
        return "disabled";
    }
    let finished: Option<Timestamp> = scan.finished_at.as_str().and_then(|time| time.parse().ok());
    let handing_over = finished
        .and_then(|finished| Duration::try_from(now.duration_since(finished)).ok())
        .is_some_and(|passed| passed < HANDOVER);
    if latest.can_scrape && handing_over {
        "scanned"
    } else {
        "done"
    }
}
