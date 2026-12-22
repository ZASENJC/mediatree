//! Watching one library.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use contracts::events::FsChangedData;
use sdk::{web, ClientError, EventType, Platform};
use serde_json::json;

use crate::options::Options;
use crate::tree::Tree;
use crate::wake::{Wake, QUIET};

/// Changes are reported once nothing more happens, but at the latest after this time.
const DEBOUNCE: Duration = Duration::from_secs(15);
/// The scan looks at the whole library anyway; the paths are only there to be read by people.
const MAX_PATHS: usize = 100;

/// What to report as soon as the library's present state is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Greeting {
    None,
    /// The library was switched on or came back, or the process was replaced: anything may
    /// have changed.
    Changed,
    /// The library has no settings yet.
    Registered,
}

pub(crate) struct WatchedLibrary {
    platform: Platform,
    options: Options,
    media_root: String,
    wake: Wake,
    /// The last known state; `None` until the library could be read.
    tree: Option<Arc<Tree>>,
    is_offline: bool,
    news: Option<News>,
    greeting: Greeting,
}

/// Changes nobody has been told about yet.
struct News {
    since: Instant,
    paths: BTreeSet<String>,
}

impl WatchedLibrary {
    pub(crate) fn new(
        platform: Platform,
        options: Options,
        media_root: &str,
        greeting: Greeting,
    ) -> Self {
        Self {
            platform,
            options,
            media_root: media_root.to_owned(),
            wake: Wake::new(options.native, options.poll_delay),
            tree: None,
            is_offline: false,
            news: None,
            greeting,
        }
    }

    /// Runs until the process stops.
    pub(crate) async fn watch(mut self) {
        loop {
            let started = Instant::now();
            let is_quiet = !self.look().await;
            let look = started.elapsed();
            self.wake.check(self.options.poll_delay);
            self.report(is_quiet).await;
            let pause = async {
                if self.news.is_some() || self.greeting != Greeting::None {
                    tokio::time::sleep(QUIET.max(look)).await;
                } else {
                    self.wake.next(look).await;
                }
            };
            let lifecycle = self.platform.handle();
            tokio::select! {
                () = lifecycle.stopping() => {
                    self.report(true).await;
                    return;
                }
                () = pause => {}
            }
        }
    }

    /// Compares the library with its last known state; `true` when something changed.
    async fn look(&mut self) -> bool {
        let (root, previous) = (PathBuf::from(&self.media_root), self.tree.clone());
        let wake = self.wake.clone();
        let tree = web::blocking(move || {
            Tree::read(&root, previous.as_deref(), &mut |folder| wake.enter(folder))
        })
        .await;
        let known = self.tree.as_ref();
        let reason = match &tree {
            Err(error) => Some(error.to_string()),
            // An unmounted file system leaves an empty folder behind.
            Ok(tree) if tree.is_empty() && known.is_some_and(|known| !known.is_empty()) => {
                Some("it is empty all of a sudden".to_owned())
            }
            Ok(_) => None,
        };
        let (Ok(tree), None) = (tree, &reason) else {
            if !self.is_offline {
                tracing::warn!(
                    "Media root {} is unavailable: {}. Waiting for it to come back",
                    self.media_root,
                    reason.unwrap_or_default()
                );
            }
            self.is_offline = true;
            return false;
        };
        let mut changes = BTreeSet::new();
        match known {
            Some(known) => tree.changes_since(known, &mut changes),
            None => tracing::info!("Watching {} ({} folders)", self.media_root, tree.folders()),
        }
        if std::mem::take(&mut self.is_offline) {
            tracing::info!("Media root {} is available again", self.media_root);
            // Scans may have failed or seen only a part of it meanwhile.
            if self.greeting == Greeting::None {
                self.greeting = Greeting::Changed;
            }
        }
        self.tree = Some(Arc::new(tree));
        let has_changed = !changes.is_empty();
        if has_changed {
            let news = self.news.get_or_insert_with(|| News {
                since: Instant::now(),
                paths: BTreeSet::new(),
            });
            news.paths.append(&mut changes);
        }
        has_changed
    }

    /// Publishes what is due. After a failure it stays due.
    async fn report(&mut self, is_quiet: bool) {
        if self.is_offline || self.tree.is_none() {
            return;
        }
        let is_due = |news: &News| is_quiet || news.since.elapsed() >= DEBOUNCE;
        if self.greeting == Greeting::None && !self.news.as_ref().is_some_and(is_due) {
            return;
        }
        match self.publish().await {
            Ok(()) => {
                self.greeting = Greeting::None;
                self.news = None;
            }
            Err(error) => {
                tracing::warn!(%error, "cannot report changes in {} yet", self.media_root);
            }
        }
    }

    async fn publish(&self) -> Result<(), ClientError> {
        let events = self.platform.events();
        let key = format!("library:{}", self.media_root);
        if self.greeting == Greeting::Registered {
            let data = json!({ "media_root": self.media_root });
            events
                .publish(EventType::LibraryRegistered, key, data)
                .await?;
            return Ok(());
        }
        let paths = self.news.as_ref().map(|news| &news.paths);
        let found = paths.map_or(0, BTreeSet::len);
        let data = FsChangedData {
            media_root: self.media_root.clone(),
            paths: paths
                .into_iter()
                .flatten()
                .take(MAX_PATHS)
                .cloned()
                .collect(),
            coalesced: found > MAX_PATHS || self.greeting == Greeting::Changed,
        };
        events.publish(EventType::FsChanged, key, data).await?;
        tracing::info!(
            "Watcher detected changes in {}: paths={found}",
            self.media_root
        );
        Ok(())
    }
}
