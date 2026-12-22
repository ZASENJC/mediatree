//! Scans that nobody asked for by hand.

use std::sync::Arc;

use sdk::{CommandName, EventEnvelope, EventType};
use serde_json::Value;
use storage_api::args::RegisterLibraries;

use crate::jobs::ScanError;
use crate::service::Scan;

impl Scan {
    pub(crate) fn subscribe(self: &Arc<Self>) {
        let events = self.platform.events();
        let scan = Arc::clone(self);
        events.subscribe(
            &[EventType::SystemStarted, EventType::SetupCompleted],
            move |event| {
                let scan = Arc::clone(&scan);
                async move {
                    scan.startup_scan(event)
                        .await
                        .map_err(|error| error.cause())
                }
            },
        );
        let scan = Arc::clone(self);
        events.subscribe(&[EventType::DatabaseRestored], move |_| {
            scan.jobs.database_restored();
            std::future::ready(Ok::<_, String>(()))
        });
        let scan = Arc::clone(self);
        events.subscribe(
            &[EventType::LibraryRegistered, EventType::FsChanged],
            move |event| {
                let scan = Arc::clone(&scan);
                async move {
                    scan.library_changed(event)
                        .await
                        .map_err(|error| error.cause())
                }
            },
        );
    }

    /// Registers new libraries and scans all of them (Python: `run_startup_scan`).
    async fn startup_scan(self: &Arc<Self>, event: EventEnvelope) -> Result<(), ScanError> {
        if event.kind == EventType::SystemStarted {
            let config = self.platform.config().snapshot();
            if config.boolean("scan_on_startup") == Some(false) {
                return Ok(());
            }
        }
        if !self.is_set_up().await? {
            tracing::info!("Startup scan skipped: setup has not been completed");
            return Ok(());
        }
        let roots = self.library_roots().await;
        self.register(&roots).await?;
        for media_root in &roots {
            self.request_scan(media_root, "startup")
                .await
                .map_err(ScanError::Host)?;
        }
        Ok(())
    }

    async fn library_changed(self: &Arc<Self>, event: EventEnvelope) -> Result<(), ScanError> {
        let Some(media_root) = event.data.get("media_root").and_then(Value::as_str) else {
            tracing::error!(kind = %event.kind, "an event names no library");
            return Ok(());
        };
        if event.kind == EventType::LibraryRegistered {
            self.register(&[media_root.to_owned()]).await?;
        }
        // The library may have been switched off since the event was published.
        let settings = self.settings(media_root).await?;
        if settings.is_some_and(|settings| settings.enabled) {
            self.request_scan(media_root, "watcher")
                .await
                .map_err(ScanError::Host)?;
        }
        Ok(())
    }

    async fn register(&self, media_roots: &[String]) -> Result<(), ScanError> {
        let args = RegisterLibraries {
            media_roots: media_roots.to_vec(),
        };
        let name = CommandName::ScanRegisterLibraries.as_str();
        let answer = self.platform.storage().command(name, args).await?;
        let registered = answer.result["registered"].as_array();
        for root in registered.into_iter().flatten().filter_map(Value::as_str) {
            tracing::info!("Auto-registered new media root: {root}");
        }
        Ok(())
    }
}
