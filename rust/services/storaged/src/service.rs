//! Command dispatch: who may run what, under which lease, in which transaction.

use std::sync::{Mutex, MutexGuard, TryLockError};

use serde_json::{json, Value as Json};
use storage_api::{
    BatchRequest, CmdRequest, CmdResponse, CommandName, ErrorCode, Fence, LeaseRelease,
    LeaseRequirement, RestoreReport, RestoreRequest, Scope, SnapshotReport, SnapshotRequest,
    StoragedError, DEFAULT_BATCH_CHUNK,
};

use crate::admin;
use crate::auth::Caller;
use crate::commands::{self, library, Audit, Context};
use crate::lease::{LeaseRegistry, DEFAULT_TTL_MS};
use crate::log;
use crate::removed::Archive;
use crate::writer::Writer;

/// Deployment settings.
#[derive(Debug, Clone)]
pub struct ServiceConfig {
    /// Batch entries committed per transaction.
    pub batch_chunk: usize,
    /// `ENABLE_BUILTIN_SCRAPER_PLUGINS`.
    pub builtin_scrapers: bool,
    /// How much space the removed movies may take.
    pub max_removed_bytes: u64,
}

impl Default for ServiceConfig {
    fn default() -> Self {
        Self {
            batch_chunk: DEFAULT_BATCH_CHUNK,
            builtin_scrapers: true,
            max_removed_bytes: 512 * 1024 * 1024,
        }
    }
}

/// Everything a write has to be consistent with. One lock guards it from the lease check
/// to the commit, so a lease cannot change hands in between.
#[derive(Debug)]
struct Gate {
    leases: LeaseRegistry,
    maintenance: Option<&'static str>,
    archive: Archive,
}

/// The single writer's command surface.
#[derive(Debug)]
pub struct Service {
    config: ServiceConfig,
    gate: Mutex<Gate>,
    writer: Writer,
    /// Held by a running snapshot or restore.
    copying: Mutex<()>,
    counters: log::Counters,
}

/// A validated command waiting for its transaction.
struct Prepared {
    command: CommandName,
    lease: Option<(Scope, Fence)>,
    args: Json,
}

impl Service {
    /// Builds the service around an open writer.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::Io`] when the system has no randomness for the fence base.
    pub fn new(writer: Writer, config: ServiceConfig) -> Result<Self, StoragedError> {
        let archive = Archive::new(writer.data_dir(), config.max_removed_bytes);
        Ok(Self {
            config,
            gate: Mutex::new(Gate {
                leases: LeaseRegistry::new()?,
                maintenance: None,
                archive,
            }),
            writer,
            copying: Mutex::new(()),
            counters: log::Counters::default(),
        })
    }

    /// The writer, for tests and diagnostics.
    #[must_use]
    pub fn writer(&self) -> &Writer {
        &self.writer
    }

    /// Request counters for the metrics endpoint.
    #[must_use]
    pub fn counters(&self) -> &log::Counters {
        &self.counters
    }

    /// The settings this service runs with.
    #[must_use]
    pub fn config(&self) -> &ServiceConfig {
        &self.config
    }

    /// The number of leases in the table.
    #[must_use]
    pub fn lease_count(&self) -> usize {
        self.gate().leases.len()
    }

    fn gate(&self) -> MutexGuard<'_, Gate> {
        // The table stays valid if a holder panicked: every change to it is one step.
        self.gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Runs one command for an in-process caller.
    ///
    /// # Errors
    ///
    /// Whatever the command reports; nothing was written then.
    pub fn dispatch(&self, name: &str, request: &CmdRequest) -> Result<CmdResponse, StoragedError> {
        self.dispatch_as(None, name, request)
    }

    /// Runs one command for a verified process.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::OwnerMismatch`], or whatever the command reports.
    pub fn dispatch_as(
        &self,
        caller: Option<&Caller>,
        name: &str,
        request: &CmdRequest,
    ) -> Result<CmdResponse, StoragedError> {
        let command = CommandName::parse(name)?;
        if let Some(caller) = caller {
            caller.authorize(command)?;
        }
        request.validate_lease(command)?;
        let args = &request.args;
        match command {
            CommandName::LeaseAcquire => self.lease_acquire(caller, args),
            CommandName::LeaseRenew => self.lease_renew(caller, args),
            CommandName::LeaseRelease => self.lease_release(caller, args),
            CommandName::AdminSnapshot => self.snapshot(args),
            CommandName::AdminRestore => self.restore(args),
            CommandName::AdminMigrate => self.migrate(),
            _ => {
                let prepared = Prepared::new(command, request)?;
                let mut responses = self
                    .write(caller, &[prepared])
                    .map_err(|(error, _)| error)?;
                Ok(responses.swap_remove(0))
            }
        }
    }

    /// Runs a batch for an in-process caller.
    ///
    /// # Errors
    ///
    /// Same as [`Service::batch_as`].
    pub fn batch(&self, request: &BatchRequest) -> Result<Vec<CmdResponse>, StoragedError> {
        self.batch_as(None, request)
    }

    /// Runs a batch of one module's commands, `batch_chunk` entries per transaction.
    ///
    /// # Errors
    ///
    /// Everything that can be checked up front is, before the first write. When a later
    /// chunk still fails, `committed` in the error counts the leading entries that are
    /// already stored and must not be sent again.
    pub fn batch_as(
        &self,
        caller: Option<&Caller>,
        request: &BatchRequest,
    ) -> Result<Vec<CmdResponse>, StoragedError> {
        request.owner()?;
        let mut prepared = Vec::with_capacity(request.len());
        for (index, entry) in request.entries.iter().enumerate() {
            let entry = prepare_entry(caller, entry).map_err(|error| at_entry(error, index))?;
            prepared.push(entry);
        }
        let mut responses = Vec::with_capacity(prepared.len());
        for chunk in prepared.chunks(self.config.batch_chunk.max(1)) {
            let committed = responses.len();
            match self.write(caller, chunk) {
                Ok(done) => responses.extend(done),
                Err((error, position)) => {
                    let mut error = at_entry(error, committed + position);
                    error.committed = Some(committed as u64);
                    return Err(error);
                }
            }
        }
        Ok(responses)
    }

    /// Runs `entries` in one transaction. On failure nothing is stored, and the error
    /// comes with the position of the entry that caused it.
    fn write(
        &self,
        caller: Option<&Caller>,
        entries: &[Prepared],
    ) -> Result<Vec<CmdResponse>, (StoragedError, usize)> {
        let mut position = 0;
        let mut audits: Vec<Audit> = Vec::new();
        let mut archived = Vec::new();
        let mut gate = self.gate();
        let uses_archive = entries.iter().any(|entry| {
            use CommandName as C;
            matches!(entry.command, C::ScanRemoveMovies | C::ScanRestoreMovies)
        });
        let result = gate.check_open().and_then(|()| {
            for (index, entry) in entries.iter().enumerate() {
                position = index;
                if let Some((scope, fence)) = &entry.lease {
                    gate.leases.authorize(scope, *fence, caller)?;
                }
            }
            self.writer
                .inspect(|conn| gate.archive.prepare(conn, uses_archive))?;
            self.writer.immediate(|tx| {
                let mut responses = Vec::with_capacity(entries.len());
                let mut restored = Vec::new();
                for (index, entry) in entries.iter().enumerate() {
                    position = index;
                    let context = Context {
                        scope: entry.lease.as_ref().map(|(scope, _)| scope),
                        builtin_scrapers: self.config.builtin_scrapers,
                        archive: &gate.archive,
                    };
                    let outcome = commands::execute(tx, entry.command, &entry.args, context)?;
                    audits.extend(outcome.audit);
                    restored.extend(outcome.restored);
                    archived.extend(outcome.archived);
                    responses.push(
                        CmdResponse::new(entry.command, outcome.result)
                            .with_rows(outcome.rows)
                            .with_optional_fence(entry.lease.as_ref().map(|(_, fence)| *fence)),
                    );
                }
                if !restored.is_empty() {
                    gate.archive.note_restored(tx, &restored)?;
                }
                Ok(responses)
            })
        });
        if result.is_ok() && uses_archive {
            // If this fails, the next write checks the files again.
            let _ = self.writer.inspect(|conn| {
                gate.archive.finish(conn, &archived);
                Ok(())
            });
        }
        drop(gate);
        let responses = result.map_err(|error| (error, position))?;
        for audit in &audits {
            log::info(audit.message, &audit.fields);
        }
        Ok(responses)
    }

    fn lease_acquire(
        &self,
        caller: Option<&Caller>,
        args: &Json,
    ) -> Result<CmdResponse, StoragedError> {
        #[derive(serde::Deserialize)]
        struct Args {
            scope: String,
            #[serde(default)]
            holder: String,
            #[serde(default = "default_ttl")]
            ttl_ms: u64,
        }
        let args: Args = commands::parse(CommandName::LeaseAcquire, args)?;
        let scope = Scope::parse(&args.scope)?;
        let holder = match caller {
            Some(caller) => caller.clone(),
            None => Caller::parse(&args.holder)
                .ok_or_else(|| commands::invalid("`holder` must be `<module>@<generation>`"))?,
        };
        let grant = {
            let mut gate = self.gate();
            gate.check_open()?;
            gate.leases.acquire(&scope, &holder, args.ttl_ms)?
        };
        let fields = [
            ("scope", json!(grant.scope)),
            ("holder", json!(holder.to_string())),
            ("took_over", json!(grant.took_over)),
        ];
        log::debug("lease acquired", &fields);
        let fence = grant.fence;
        Ok(CmdResponse::new(CommandName::LeaseAcquire, json!(grant)).with_fence(fence))
    }

    fn lease_renew(
        &self,
        caller: Option<&Caller>,
        args: &Json,
    ) -> Result<CmdResponse, StoragedError> {
        #[derive(serde::Deserialize)]
        struct Args {
            scope: String,
            fence: Fence,
            #[serde(default = "default_ttl")]
            ttl_ms: u64,
        }
        let args: Args = commands::parse(CommandName::LeaseRenew, args)?;
        let scope = Scope::parse(&args.scope)?;
        let expires_at_ms = self
            .gate()
            .leases
            .renew(&scope, args.fence, caller, args.ttl_ms)?;
        Ok(CmdResponse::new(
            CommandName::LeaseRenew,
            json!({ "expires_at_ms": expires_at_ms }),
        ))
    }

    fn lease_release(
        &self,
        caller: Option<&Caller>,
        args: &Json,
    ) -> Result<CmdResponse, StoragedError> {
        let args: LeaseRelease = commands::parse(CommandName::LeaseRelease, args)?;
        let scope = Scope::parse(&args.scope)?;
        self.gate().leases.release(&scope, args.fence, caller)?;
        Ok(CmdResponse::new(CommandName::LeaseRelease, json!({})))
    }

    fn snapshot(&self, args: &Json) -> Result<CmdResponse, StoragedError> {
        let request: SnapshotRequest = commands::parse(CommandName::AdminSnapshot, args)?;
        let report = self.snapshot_report(&request)?;
        Ok(CmdResponse::new(CommandName::AdminSnapshot, json!(report)))
    }

    /// Takes a snapshot and returns the typed report.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::MaintenanceInProgress`] next to another snapshot or restore, or the
    /// reason nothing was written; an existing backup stays as it was.
    pub fn snapshot_report(
        &self,
        request: &SnapshotRequest,
    ) -> Result<SnapshotReport, StoragedError> {
        let _copying = self.begin_copy()?;
        let report = admin::snapshot(&self.writer, request)?;
        log::info(
            "snapshot completed",
            &[
                ("path", json!(report.path)),
                ("bytes", json!(report.bytes)),
                ("counts", json!(report.counts)),
            ],
        );
        Ok(report)
    }

    fn restore(&self, args: &Json) -> Result<CmdResponse, StoragedError> {
        let request: RestoreRequest = commands::parse(CommandName::AdminRestore, args)?;
        let report = self.restore_report(&request)?;
        Ok(CmdResponse::new(CommandName::AdminRestore, json!(report)))
    }

    /// Restores a database and returns the typed report. Every lease ends with it.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::RestoreRejected`] for an unusable source, or the reason the old
    /// database is still in place.
    pub fn restore_report(&self, request: &RestoreRequest) -> Result<RestoreReport, StoragedError> {
        self.restore_step_by_step(request, &|_| Ok(()))
    }

    /// Writes stay paused from the first look at the source to the commit, so none can be
    /// confirmed and then replaced.
    pub(crate) fn restore_step_by_step(
        &self,
        request: &RestoreRequest,
        reached: admin::Reached<'_>,
    ) -> Result<RestoreReport, StoragedError> {
        let _copying = self.begin_copy()?;
        let _maintenance = self.begin_maintenance("admin.restore")?;
        let restored = admin::restore(&self.writer, request, reached);
        self.gate().archive.doubt();
        let report = restored?;
        self.gate().leases.revoke_all();
        log::info(
            "restore completed",
            &[
                ("path", json!(report.path)),
                ("bytes", json!(report.bytes)),
                ("damaged_path", json!(report.damaged_path)),
            ],
        );
        Ok(report)
    }

    /// `admin.migrate`: the schema, then DIFF-009's one-time cleanup, which waits until a
    /// library is configured. The host records it as done only when `ran` is true.
    fn migrate(&self) -> Result<CmdResponse, StoragedError> {
        let gate = self.gate();
        gate.check_open()?;
        let schema = self.writer().migrate()?;
        let (ran, removed) = self.writer().immediate(commands::scan::remove_rootless)?;
        drop(gate);
        Ok(CmdResponse::new(
            CommandName::AdminMigrate,
            json!({
                "applied": schema.applied,
                "tolerated": schema.tolerated,
                "schema_script": schema.schema_script,
                "media_root_cleanup": { "ran": ran, "removed": removed },
            }),
        ))
    }

    fn begin_copy(&self) -> Result<MutexGuard<'_, ()>, StoragedError> {
        match self.copying.try_lock() {
            Ok(guard) => Ok(guard),
            Err(TryLockError::Poisoned(poisoned)) => Ok(poisoned.into_inner()),
            Err(TryLockError::WouldBlock) => Err(StoragedError::new(
                ErrorCode::MaintenanceInProgress,
                "another snapshot or restore is running",
            )),
        }
    }

    /// Closes the gate until the guard drops. Waiting for it lets running transactions
    /// finish; every later write is refused at once instead of queueing.
    fn begin_maintenance(&self, what: &'static str) -> Result<Maintenance<'_>, StoragedError> {
        let mut gate = self.gate();
        gate.check_open()?;
        gate.maintenance = Some(what);
        Ok(Maintenance { service: self })
    }
}

fn default_ttl() -> u64 {
    DEFAULT_TTL_MS
}

impl Gate {
    fn check_open(&self) -> Result<(), StoragedError> {
        match self.maintenance {
            None => Ok(()),
            Some(what) => Err(StoragedError::new(
                ErrorCode::MaintenanceInProgress,
                format!("`{what}` is running, writes are paused"),
            )
            .with_hint("retry shortly")),
        }
    }
}

struct Maintenance<'a> {
    service: &'a Service,
}

impl Drop for Maintenance<'_> {
    fn drop(&mut self) {
        self.service.gate().maintenance = None;
    }
}

impl Prepared {
    fn new(command: CommandName, request: &CmdRequest) -> Result<Self, StoragedError> {
        request.validate_lease(command)?;
        Ok(Self {
            command,
            lease: request.typed_scope()?.zip(request.fence),
            args: library::hash_passwords(command, &request.args)?,
        })
    }
}

fn prepare_entry(
    caller: Option<&Caller>,
    entry: &storage_api::BatchEntry,
) -> Result<Prepared, StoragedError> {
    let command = entry.command()?;
    let outside_transactions = command.owner() == "storaged"
        || command.spec().lease == LeaseRequirement::Internal
        || command == CommandName::AdminMigrate;
    if outside_transactions {
        return Err(commands::invalid(format!(
            "`{}` is not allowed inside a batch",
            command.as_str()
        )));
    }
    if let Some(caller) = caller {
        caller.authorize(command)?;
    }
    Prepared::new(command, &entry.as_request())
}

fn at_entry(mut error: StoragedError, index: usize) -> StoragedError {
    error.message = format!("batch entry {index}: {}", error.message);
    error
}
