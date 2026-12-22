//! The module: which libraries are watched.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use mt_localmeta::library_roots;
use mt_store::queries::watcher::registered_libraries;
use sdk::{
    web, Database, DatabaseError, EventType, Module, ModuleManifest, ModuleRoutes, Platform,
};
use tokio::sync::Notify;
use tokio::task::{AbortHandle, JoinSet};

use crate::library::{Greeting, WatchedLibrary};
use crate::options::Options;

/// How often to look for new libraries; events tell about changed settings at once.
const REFRESH: Duration = Duration::from_secs(10);

pub struct Watcher {
    manifest: ModuleManifest,
    platform: Platform,
    database: Database,
    options: Options,
    refresh: Notify,
}

impl Watcher {
    pub fn new(platform: Platform) -> Result<Self, String> {
        let manifest = ModuleManifest::from_json(include_str!("../module.json"))
            .map_err(|error| error.to_string())?;
        let database =
            Database::open(platform.context(), &manifest).map_err(|error| error.to_string())?;
        Ok(Self {
            manifest,
            platform,
            database,
            options: Options::from_env(),
            refresh: Notify::new(),
        })
    }

    async fn follow_libraries(self: Arc<Self>) {
        let mut watched = Watched::default();
        // A replaced generation may have missed something; before the first, there was a scan.
        let mut is_first = self.platform.context().generation <= 1;
        loop {
            match self.libraries(&watched).await {
                Ok(libraries) => {
                    watched.keep_only(&libraries);
                    for (media_root, is_registered) in libraries {
                        if watched.libraries.contains_key(&media_root) {
                            continue;
                        }
                        let greeting = match (is_registered, is_first) {
                            (false, _) => Greeting::Registered,
                            (true, false) => Greeting::Changed,
                            (true, true) => Greeting::None,
                        };
                        let platform = self.platform.clone();
                        let library =
                            WatchedLibrary::new(platform, self.options, &media_root, greeting);
                        watched.add(library, media_root, is_registered);
                    }
                    is_first = false;
                }
                Err(error) => tracing::warn!(%error, "cannot read the library settings"),
            }
            tokio::select! {
                () = self.platform.handle().stopping() => break,
                () = self.refresh.notified() => {}
                () = tokio::time::sleep(REFRESH) => {}
            }
        }
        while watched.tasks.join_next().await.is_some() {}
    }

    /// The libraries to watch, and whether they are registered. None before the setup wizard.
    async fn libraries(&self, watched: &Watched) -> Result<HashMap<String, bool>, DatabaseError> {
        let registered = self
            .database
            .read(|store| registered_libraries(store.connection()))
            .await?;
        if registered.is_empty() {
            return Ok(HashMap::new());
        }
        let config = self.platform.config().snapshot();
        let configured = config.string("media_root").filter(|dir| !dir.is_empty());
        let media_dir = configured
            .map(PathBuf::from)
            .or_else(|| self.platform.context().media_root.clone())
            .unwrap_or_default();
        let mut roots: HashSet<_> = web::blocking(move || library_roots(&media_dir))
            .await
            .into_iter()
            .collect();
        // A library whose folder went away is still watched, so that its return is noticed.
        roots.extend(watched.libraries.keys().cloned());
        let mut libraries = HashMap::new();
        for library in registered {
            let media_root = library.media_root.trim_end_matches('/');
            if roots.remove(media_root) && library.enabled {
                libraries.insert(media_root.to_owned(), true);
            }
        }
        libraries.extend(roots.into_iter().map(|media_root| (media_root, false)));
        Ok(libraries)
    }
}

impl Module for Watcher {
    fn manifest(&self) -> &ModuleManifest {
        &self.manifest
    }

    fn routes(self: Arc<Self>) -> ModuleRoutes {
        ModuleRoutes::new()
    }

    fn start(self: Arc<Self>) {
        if !self.options.enabled {
            tracing::info!("File watcher is disabled");
            return;
        }
        let watcher = Arc::clone(&self);
        self.platform.events().subscribe(
            &[
                EventType::LibrarySettingsChanged,
                EventType::SetupCompleted,
                EventType::DatabaseRestored,
            ],
            move |_| {
                watcher.refresh.notify_one();
                std::future::ready(Ok::<_, String>(()))
            },
        );
        tokio::spawn(self.follow_libraries());
    }
}

#[derive(Default)]
struct Watched {
    tasks: JoinSet<()>,
    libraries: HashMap<String, Handle>,
}

struct Handle {
    task: AbortHandle,
    is_registered: bool,
}

impl Watched {
    fn add(&mut self, library: WatchedLibrary, media_root: String, is_registered: bool) {
        let task = self.tasks.spawn(library.watch());
        let handle = Handle {
            task,
            is_registered,
        };
        self.libraries.insert(media_root, handle);
    }

    /// Stops watching all other libraries, and those that a restored database forgot.
    fn keep_only(&mut self, wanted: &HashMap<String, bool>) {
        self.libraries.retain(|media_root, library| {
            let is_registered = wanted.get(media_root).copied();
            let is_wanted = is_registered.is_some_and(|now| now || !library.is_registered);
            library.is_registered = is_registered.unwrap_or(false);
            if !is_wanted {
                tracing::info!("No longer watching {media_root}");
                library.task.abort();
            }
            is_wanted
        });
    }
}
