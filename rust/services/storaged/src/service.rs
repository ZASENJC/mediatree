//! Command dispatch, batching, and the lease choreography.
//!
//! This is where 03-contracts.md §4's three rules are actually enforced:
//!
//! 1. **Dispatch by a closed registry.** [`Service::dispatch`] resolves the name
//!    with [`storage_api::CommandName::parse`], so an unregistered name is a
//!    `400 unknown_command` before any transaction opens. It then validates the
//!    lease shape ([`storage_api::CmdRequest::validate_lease`]) — a scoped command
//!    without a fence never reaches the writer.
//! 2. **Batches are one owner and one transaction per chunk.**
//!    [`Service::batch`] rejects a mixed-owner batch up front, then runs the
//!    entries in chunks of [`storage_api::DEFAULT_BATCH_CHUNK`] (200), each chunk
//!    one `BEGIN IMMEDIATE` transaction. A failure in any chunk rolls that chunk
//!    back and stops the batch, so the caller gets "the first N*200 entries are
//!    durable, this one failed" rather than a partial success it cannot see.
//! 3. **The fence is authorized inside the write lock.** Every command body runs
//!    through [`Service::write_locked`], which opens the transaction, *then* calls
//!    [`crate::lease::LeaseRegistry::authorize`]. Because the immediate
//!    transaction already holds the write lock, no second writer can pass the same
//!    check concurrently. That ordering is the whole content of "并发写入串行化"
//!    plus "旧代次写入必须被拒绝".
//!
//! # Why leases live in this struct and not in the database
//!
//! They are process state, and red line 4 permits a pure cache in the module
//! struct precisely because losing it is safe. A storaged restart stops every
//! client it could be fencing (the host supervises storaged as a core service,
//! `04-hot-swap.md` §1: core services only ever restart), so an empty registry at
//! boot cannot admit a stale writer — the stale writer is gone too.

use std::sync::{Arc, Mutex};

use crate::log;
use storage_api::{
    BatchRequest, CmdRequest, CmdResponse, CommandName, ErrorCode, Fence, LeaseGrant,
    RestoreReport, RestoreRequest, Scope, SnapshotReport, SnapshotRequest, StoragedError,
    DEFAULT_BATCH_CHUNK,
};

use crate::admin::Admin;
use crate::catalog::{self, CatalogOutcome};
use crate::commands::{self, ProgressOutcome, UpsertItem};
use crate::lease::{Acquired, LeaseRegistry, SharedLeases};
use crate::writer::Writer;

/// Which lease operation a dispatch performed, for the HTTP layer's logging.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaseAction {
    /// `lease.acquire`
    Acquired,
    /// `lease.renew`
    Renewed,
    /// `lease.release`
    Released,
    /// A scoped write that was authorized.
    Authorized,
    /// No lease involved.
    None,
}

/// How the service is configured.
#[derive(Debug, Clone)]
pub struct ServiceConfig {
    /// Entries per transaction in a batch (03 §4: default 200).
    pub batch_chunk: usize,
    /// Default lease TTL, in milliseconds.
    pub lease_ttl_ms: u64,
}

impl Default for ServiceConfig {
    fn default() -> Self {
        Self {
            batch_chunk: DEFAULT_BATCH_CHUNK,
            lease_ttl_ms: crate::DEFAULT_TTL_MS,
        }
    }
}

/// The storaged service: one writer, one lease registry, one dispatch table.
///
/// The outer `Mutex` serializes whole operations, not only transactions. Two
/// reasons:
///
/// * `admin.restore` must not interleave with a command that has already opened a
///   transaction; the writer's own mutex would deadlock (it is not re-entrant).
/// * Batching returns partial progress, so the "which chunk failed" answer has to
///   be computed while no other command can advance the same rows.
///
/// A `std::sync::Mutex` is correct here because every command body is synchronous:
/// `dispatch` and `batch` never `.await` while holding it, and the HTTP layer runs
/// them inside `block_in_place`. Holding a std mutex across an await would be a
/// clippy error for good reason, and this design avoids the situation entirely
/// rather than relying on the lint.
#[derive(Debug)]
pub struct Service {
    config: ServiceConfig,
    operation: Mutex<()>,
    leases: SharedLeases,
    admin: Arc<Admin>,
    counters: crate::log::Counters,
}

impl Service {
    /// Builds a service around an opened writer.
    #[must_use]
    pub fn new(writer: Writer, config: ServiceConfig) -> Self {
        Self {
            config,
            operation: Mutex::new(()),
            leases: LeaseRegistry::shared(),
            admin: Arc::new(Admin::new(writer)),
            counters: crate::log::Counters::default(),
        }
    }

    /// The writer.
    #[must_use]
    pub fn writer(&self) -> &Writer {
        self.admin.writer()
    }

    /// The lease registry, for diagnostics and tests.
    #[must_use]
    pub fn leases(&self) -> &SharedLeases {
        &self.leases
    }

    /// The configuration.
    #[must_use]
    pub fn config(&self) -> &ServiceConfig {
        &self.config
    }

    /// The counters `/internal/metrics` reports.
    #[must_use]
    pub fn counters(&self) -> &crate::log::Counters {
        &self.counters
    }

    /// Locks the registry, recovering from poisoning.
    ///
    /// A panic while holding this lock can only come from a bug in lease
    /// arithmetic (all the fallible parts return `Result`), and the state it
    /// guards is a plain map that a panic cannot leave half-updated. Refusing all
    /// later writes would turn one bug into permanently dead storage.
    fn leases_guard(&self) -> std::sync::MutexGuard<'_, LeaseRegistry> {
        self.leases
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Runs `body` while holding the operation lock.
    fn with_operation<T>(
        &self,
        body: impl FnOnce() -> Result<T, StoragedError>,
    ) -> Result<T, StoragedError> {
        let _guard = self
            .operation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        body()
    }

    /// Dispatches one command (`POST /cmd/<name>`).
    ///
    /// # Errors
    ///
    /// [`ErrorCode::UnknownCommand`], [`ErrorCode::NotImplemented`], the lease
    /// errors, or whatever the command body returns.
    pub fn dispatch(&self, name: &str, request: &CmdRequest) -> Result<CmdResponse, StoragedError> {
        let command = CommandName::parse(name)?;
        if !command.spec().implemented {
            return Err(StoragedError::new(
                ErrorCode::NotImplemented,
                format!(
                    "`{}` belongs to the {} column group and is not implemented by D3",
                    command.as_str(),
                    command.owner()
                ),
            )
            .with_hint("the owning card lands the body; the registry entry reserves the name"));
        }
        request.validate_lease(command)?;
        // PBKDF2 runs here, before any transaction opens (`03 §4` keeps write
        // transactions short; DIFF-008 bans long work inside one).
        let request = self.hash_passwords(command, request)?;

        match command {
            // The two admin commands take the global maintenance lease *themselves*
            // (see `LeaseRequirement::Internal`): the request carries no scope and no
            // fence, so there is no client-held lock a module could keep forever.
            // They are handled below by `snapshot()` / `restore()`, each of which
            // wraps the real work in `take_maintenance_lease` / `release_maintenance_lease`.
            CommandName::LeaseAcquire => self.lease_acquire(&request.args),
            CommandName::LeaseRenew => self.lease_renew(&request.args),
            CommandName::LeaseRelease => self.lease_release(&request.args),
            CommandName::AdminSnapshot => self.snapshot(&request),
            CommandName::AdminRestore => self.restore(&request),
            CommandName::AdminMigrate => self.migrate(&request),
            _ => self.run_write(command, &request),
        }
    }

    /// Replaces clear-text passwords with their stored hashes, outside any transaction.
    ///
    /// Two commands carry one (`catalog.library_passwords.set`, `catalog.setup.save`);
    /// everything else is returned unchanged. See [`catalog::hash_passwords`].
    fn hash_passwords(
        &self,
        command: CommandName,
        request: &CmdRequest,
    ) -> Result<CmdRequest, StoragedError> {
        let args = catalog::hash_passwords(command, &request.args)?;
        Ok(CmdRequest {
            scope: request.scope.clone(),
            fence: request.fence,
            args,
        })
    }

    /// Dispatches a `POST /batch` body.
    ///
    /// Returns one [`CmdResponse`] per entry, in order. On failure the error
    /// carries the index of the entry that failed, because "element 137 of your
    /// batch was rejected" is the only actionable form of that message.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::MixedOwnerBatch`], any per-entry error (with the index in the
    /// hint), or a transaction failure.
    pub fn batch(&self, request: &BatchRequest) -> Result<Vec<CmdResponse>, StoragedError> {
        if request.is_empty() {
            return Ok(Vec::new());
        }
        let _owner = request.owner()?;

        // Every entry must be dispatchable on its own; checking this first means a
        // typo in entry 900 does not leave 800 entries committed.
        let mut resolved = Vec::with_capacity(request.len());
        for (index, entry) in request.entries.iter().enumerate() {
            let command = entry.command()?;
            if !command.spec().implemented {
                return Err(StoragedError::new(
                    ErrorCode::NotImplemented,
                    format!(
                        "batch entry {index}: `{}` is not implemented",
                        command.as_str()
                    ),
                ));
            }
            entry
                .as_request()
                .validate_lease(command)
                .map_err(|error| StoragedError {
                    hint: Some(format!("batch entry {index}")),
                    ..error
                })?;
            // Same pre-hash as the single-command path, so a batched password write
            // does not run PBKDF2 under the write lock either.
            let request = self
                .hash_passwords(command, &entry.as_request())
                .map_err(|error| StoragedError {
                    hint: Some(format!("batch entry {index}")),
                    ..error
                })?;
            resolved.push((index, command, request));
        }

        // A batch may mix fenced and unfenced commands (same owner), so each chunk
        // authorizes its own fences. Lease commands inside a batch would make the
        // chunk's fence state depend on its position; they are rejected outright
        // rather than half-supported.
        if let Some((index, command, _)) = resolved.iter().find(|(_, command, _)| {
            matches!(
                command,
                CommandName::LeaseAcquire
                    | CommandName::LeaseRenew
                    | CommandName::LeaseRelease
                    | CommandName::AdminSnapshot
                    | CommandName::AdminRestore
                    | CommandName::AdminMigrate
            )
        }) {
            return Err(StoragedError::new(
                ErrorCode::InvalidArguments,
                format!(
                    "batch entry {index}: `{}` is not allowed inside a batch",
                    command.as_str()
                ),
            )
            .with_hint("send lease and admin commands through POST /cmd/<name>"));
        }

        let chunk = self.config.batch_chunk.max(1);
        let mut responses = Vec::with_capacity(request.len());
        for group in request.entries.chunks(chunk) {
            let offset = responses.len();
            let mut group_responses = Vec::with_capacity(group.len());
            self.with_operation(|| {
                let prepared: Vec<(CommandName, CmdRequest, usize)> = group
                    .iter()
                    .enumerate()
                    .map(|(position, _entry)| {
                        let index = offset + position;
                        (resolved[index].1, resolved[index].2.clone(), index)
                    })
                    .collect();
                self.run_batch_chunk(&prepared, &mut group_responses)
            })?;
            responses.extend(group_responses);
        }
        crate::log::debug(
            "batch committed",
            &[
                ("entries", serde_json::json!(responses.len())),
                ("chunk", serde_json::json!(chunk)),
            ],
        );
        Ok(responses)
    }

    /// Runs one chunk of a batch inside one transaction.
    fn run_batch_chunk(
        &self,
        prepared: &[(CommandName, CmdRequest, usize)],
        out: &mut Vec<CmdResponse>,
    ) -> Result<(), StoragedError> {
        let lease_registry = self.leases.clone();
        self.writer().immediate(|transaction, _info| {
            // Authorize every fenced entry after the immediate transaction opened,
            // so the fence check and the writes share one lock acquisition.
            let mut fences = Vec::with_capacity(prepared.len());
            {
                let mut leases = lease_registry
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                for (command, request, index) in prepared {
                    if command.requires_lease() {
                        let scope = request.typed_scope()?.ok_or_else(|| {
                            StoragedError::new(
                                ErrorCode::ScopeRequired,
                                format!("batch entry {index} requires a scope"),
                            )
                        })?;
                        let fence = request.fence.ok_or_else(|| {
                            StoragedError::new(
                                ErrorCode::FenceRequired,
                                format!("batch entry {index} requires a fence"),
                            )
                        })?;
                        leases.authorize(&scope, fence)?;
                        fences.push(Some(fence));
                    } else {
                        fences.push(None);
                    }
                }
            }

            for ((command, request, index), fence) in prepared.iter().zip(fences.iter()) {
                let response = match command {
                    CommandName::ScanUpsertMovies => {
                        self.upsert_movies(transaction, &request.args, *index)?
                    }
                    CommandName::CatalogTagsAdd => {
                        self.tags_add(transaction, &request.args, *index)?
                    }
                    CommandName::CatalogTagsRemove => {
                        self.tags_remove(transaction, &request.args, *index)?
                    }
                    CommandName::UserStateSaveProgressWithWatched => {
                        self.save_progress(transaction, &request.args, *index)?
                    }
                    CommandName::ScanCleanupMissing => {
                        self.cleanup_missing(transaction, &request.args, *index)?
                    }
                    other => match self.catalog_command(*other, transaction, &request.args)? {
                        Some(response) => response,
                        None => {
                            // Unreachable: the pre-pass rejects everything without a
                            // body. Kept as a rejection rather than a panic so a future
                            // registry entry that forgets to extend both matches is a
                            // 500 with a message, not a crash.
                            return Err(StoragedError::new(
                                ErrorCode::NotImplemented,
                                format!("`{}` has no batch body", other.as_str()),
                            ));
                        }
                    },
                };
                out.push(response.clone().with_optional_fence(*fence));
            }
            Ok(())
        })
    }

    /// Runs one non-lease, non-admin command as its own transaction.
    fn run_write(
        &self,
        command: CommandName,
        request: &CmdRequest,
    ) -> Result<CmdResponse, StoragedError> {
        self.with_operation(|| {
            if command.requires_lease() {
                let scope = request.typed_scope()?.ok_or_else(|| {
                    StoragedError::new(ErrorCode::ScopeRequired, "a scoped command needs a scope")
                })?;
                let fence = request.fence.ok_or_else(|| {
                    StoragedError::new(ErrorCode::FenceRequired, "a scoped command needs a fence")
                })?;
                let leases = self.leases.clone();
                self.writer().immediate(|transaction, _info| {
                    // Authorize inside the transaction, under its write lock.
                    {
                        let mut registry = leases
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        registry.authorize(&scope, fence)?;
                    }
                    let response = self.run_body(command, transaction, &request.args)?;
                    Ok(response.with_fence(fence))
                })
            } else {
                self.writer().immediate(|transaction, _info| {
                    self.run_body(command, transaction, &request.args)
                })
            }
        })
    }

    fn run_body(
        &self,
        command: CommandName,
        transaction: &rusqlite::Transaction<'_>,
        args: &serde_json::Value,
    ) -> Result<CmdResponse, StoragedError> {
        match command {
            CommandName::ScanUpsertMovies => self.upsert_movies(transaction, args, 0),
            CommandName::CatalogTagsAdd => self.tags_add(transaction, args, 0),
            CommandName::CatalogTagsRemove => self.tags_remove(transaction, args, 0),
            CommandName::UserStateSaveProgressWithWatched => {
                self.save_progress(transaction, args, 0)
            }
            CommandName::ScanCleanupMissing => self.cleanup_missing(transaction, args, 0),
            other => {
                // Every catalog entry of 03 §4.2 has a body (D3b). A name that falls
                // through here is either an E10/E11 reservation (`501` via
                // `implemented: false`, caught in `dispatch`) or a registry entry
                // somebody forgot to route.
                if let Some(response) = self.catalog_command(command, transaction, args)? {
                    return Ok(response);
                }
                Err(StoragedError::new(
                    ErrorCode::NotImplemented,
                    format!("`{}` has no body", other.as_str()),
                ))
            }
        }
    }

    /// Runs one of the fourteen `catalog` write commands (D3b).
    ///
    /// Returns `None` when `command` is not one of them, so the caller keeps the
    /// "registry entry without a body" error in one place. Splitting it out of
    /// [`Service::run_body`] keeps that function's match short enough to read against
    /// `03 §4.2`'s table.
    ///
    /// # Errors
    ///
    /// Whatever the command body returns.
    fn catalog_command(
        &self,
        command: CommandName,
        transaction: &rusqlite::Transaction<'_>,
        args: &serde_json::Value,
    ) -> Result<Option<CmdResponse>, StoragedError> {
        let outcome: CatalogOutcome = match command {
            CommandName::CatalogSetupSave => {
                #[derive(serde::Deserialize)]
                struct Args {
                    #[serde(default)]
                    libraries: Vec<serde_json::Value>,
                    /// Only logged: `config.json` belongs to the host (05 §3).
                    #[serde(default)]
                    #[allow(dead_code)]
                    tmdb_access_token: Option<String>,
                }
                let parsed = parse_args::<Args>(command, args)?;
                let mut libraries = Vec::with_capacity(parsed.libraries.len());
                for (index, entry) in parsed.libraries.iter().enumerate() {
                    libraries.push(catalog::SetupLibrary::parse(index, entry)?);
                }
                let availability = catalog::scraper_availability(transaction)?;
                catalog::setup_save(transaction, &libraries, &availability)?
            }
            CommandName::CatalogLibrarySettingsSave => {
                #[derive(serde::Deserialize)]
                struct Args {
                    media_root: String,
                    #[serde(default)]
                    scraper: Option<String>,
                    #[serde(default = "default_tmdb_key")]
                    tmdb_key: serde_json::Value,
                    #[serde(default)]
                    password_hash: Option<String>,
                    #[serde(default = "default_enabled")]
                    enabled: serde_json::Value,
                }
                // Python's `data.get(key, default)`: the default applies to an **absent**
                // key only, and a present `null` is bound as SQL `NULL`.
                fn default_tmdb_key() -> serde_json::Value {
                    serde_json::Value::String(String::new())
                }
                fn default_enabled() -> serde_json::Value {
                    serde_json::Value::Number(1.into())
                }
                let parsed = parse_args::<Args>(command, args)?;
                let availability = catalog::scraper_availability(transaction)?;
                catalog::library_settings_save(
                    transaction,
                    &catalog::LibrarySettingsArgs {
                        media_root: parsed.media_root,
                        scraper: parsed.scraper,
                        tmdb_key: parsed.tmdb_key,
                        // `data.get("password_hash") or None`.
                        password_hash: parsed.password_hash.filter(|hash| !hash.is_empty()),
                        enabled: parsed.enabled,
                    },
                    &availability,
                )?
            }
            CommandName::CatalogLibraryPasswordsSet => {
                #[derive(serde::Deserialize)]
                struct Args {
                    media_root: String,
                    /// Already hashed by [`catalog::hash_passwords`] before the
                    /// transaction opened: 100 000 PBKDF2 iterations are long work and
                    /// `03 §4` keeps write transactions short. `null` means "delete the
                    /// row" (`database.py:1252-1259`).
                    #[serde(default)]
                    password_hash: Option<String>,
                }
                let parsed = parse_args::<Args>(command, args)?;
                catalog::library_passwords_set(
                    transaction,
                    &parsed.media_root,
                    parsed.password_hash.as_deref(),
                )?
            }
            CommandName::CatalogFolderEdit => {
                #[derive(serde::Deserialize)]
                struct Args {
                    folder_levels: String,
                    media_root: String,
                    #[serde(default = "default_fields")]
                    fields: serde_json::Value,
                    #[serde(default)]
                    include_specials: bool,
                }
                fn default_fields() -> serde_json::Value {
                    serde_json::json!({})
                }
                let parsed = parse_args::<Args>(command, args)?;
                let fields = catalog::FolderEditFields::parse(&parsed.fields)?;
                catalog::folder_edit(
                    transaction,
                    &parsed.folder_levels,
                    &parsed.media_root,
                    &fields,
                    parsed.include_specials,
                )?
            }
            CommandName::CatalogFolderDelete => {
                #[derive(serde::Deserialize)]
                struct Args {
                    folder_levels: String,
                    media_root: String,
                    /// DIFF-030's exception: absent means "delete the whole directory",
                    /// which includes its specials.
                    #[serde(default = "default_true")]
                    include_specials: bool,
                }
                fn default_true() -> bool {
                    true
                }
                let parsed = parse_args::<Args>(command, args)?;
                catalog::folder_delete(
                    transaction,
                    &parsed.folder_levels,
                    &parsed.media_root,
                    parsed.include_specials,
                )?
            }
            CommandName::CatalogFolderSetWatched => {
                #[derive(serde::Deserialize)]
                struct Args {
                    folder_levels: String,
                    #[serde(default)]
                    media_root: String,
                    #[serde(default = "default_watched")]
                    tag: String,
                    #[serde(default = "default_true")]
                    add: bool,
                    #[serde(default)]
                    include_specials: bool,
                }
                fn default_watched() -> String {
                    "watched".to_owned()
                }
                fn default_true() -> bool {
                    true
                }
                let parsed = parse_args::<Args>(command, args)?;
                catalog::folder_set_watched(
                    transaction,
                    &parsed.folder_levels,
                    &parsed.media_root,
                    &parsed.tag,
                    parsed.add,
                    parsed.include_specials,
                )?
            }
            CommandName::CatalogFolderSpecialsSet => {
                #[derive(serde::Deserialize)]
                struct Args {
                    media_root: String,
                    folder_levels: String,
                    #[serde(default)]
                    show_specials: bool,
                }
                let parsed = parse_args::<Args>(command, args)?;
                catalog::folder_specials_set(
                    transaction,
                    &parsed.media_root,
                    &parsed.folder_levels,
                    parsed.show_specials,
                )?
            }
            CommandName::CatalogMovieEdit => {
                #[derive(serde::Deserialize)]
                struct Args {
                    movie_id: i64,
                    #[serde(default)]
                    fields: serde_json::Map<String, serde_json::Value>,
                }
                let parsed = parse_args::<Args>(command, args)?;
                catalog::movie_edit(transaction, parsed.movie_id, &parsed.fields)?
            }
            CommandName::CatalogMovieDelete => {
                #[derive(serde::Deserialize)]
                struct Args {
                    movie_id: i64,
                }
                let parsed = parse_args::<Args>(command, args)?;
                catalog::movie_delete(transaction, parsed.movie_id)?
            }
            CommandName::CatalogCategoriesCreate => {
                #[derive(serde::Deserialize)]
                struct Args {
                    name: String,
                    #[serde(default = "default_movie_ids")]
                    movie_ids: serde_json::Value,
                }
                fn default_movie_ids() -> serde_json::Value {
                    serde_json::json!([])
                }
                let parsed = parse_args::<Args>(command, args)?;
                catalog::categories_save(transaction, None, &parsed.name, &parsed.movie_ids)?
            }
            CommandName::CatalogCategoriesUpdate => {
                #[derive(serde::Deserialize)]
                struct Args {
                    id: i64,
                    name: String,
                    #[serde(default = "default_movie_ids")]
                    movie_ids: serde_json::Value,
                }
                fn default_movie_ids() -> serde_json::Value {
                    serde_json::json!([])
                }
                let parsed = parse_args::<Args>(command, args)?;
                catalog::categories_save(
                    transaction,
                    Some(parsed.id),
                    &parsed.name,
                    &parsed.movie_ids,
                )?
            }
            CommandName::CatalogCategoriesDelete => {
                #[derive(serde::Deserialize)]
                struct Args {
                    id: i64,
                }
                let parsed = parse_args::<Args>(command, args)?;
                catalog::categories_delete(transaction, parsed.id)?
            }
            CommandName::CatalogReviewApprove => {
                #[derive(serde::Deserialize)]
                struct Args {
                    movie_id: i64,
                    #[serde(default)]
                    include_specials: bool,
                }
                let parsed = parse_args::<Args>(command, args)?;
                catalog::review_approve(transaction, parsed.movie_id, parsed.include_specials)?
            }
            CommandName::CatalogReviewClear => {
                #[derive(serde::Deserialize)]
                struct Args {
                    #[serde(default)]
                    include_specials: bool,
                }
                let parsed = parse_args::<Args>(command, args)?;
                catalog::review_clear(transaction, parsed.include_specials)?
            }
            _ => return Ok(None),
        };
        Ok(Some(
            CmdResponse::new(command, outcome.result).with_rows(outcome.rows.unwrap_or(0)),
        ))
    }

    // --- command bodies --------------------------------------------------- //

    /// `scan.upsert_movies {items[]}` -> `{movie_ids[], effects[]}`.
    fn upsert_movies(
        &self,
        transaction: &rusqlite::Transaction<'_>,
        args: &serde_json::Value,
        _index: usize,
    ) -> Result<CmdResponse, StoragedError> {
        #[derive(serde::Deserialize)]
        struct Args {
            items: Vec<UpsertItem>,
        }
        let parsed: Args = serde_json::from_value(args.clone()).map_err(|error| {
            StoragedError::new(
                ErrorCode::InvalidArguments,
                format!("scan.upsert_movies: {error}"),
            )
        })?;
        let mut ids = Vec::with_capacity(parsed.items.len());
        let mut effects = Vec::with_capacity(parsed.items.len());
        for item in &parsed.items {
            let outcome = commands::upsert_movie(transaction, item)?;
            ids.push(outcome.movie_id);
            effects.push(outcome.effect.as_str());
        }
        let result = serde_json::json!({
            "movie_ids": ids,
            "effects": effects,
        });
        Ok(CmdResponse::new(CommandName::ScanUpsertMovies, result).with_rows(ids.len() as u64))
    }

    /// `scan.cleanup_missing {media_root, ids[], guard_report}` -> `{removed}`.
    fn cleanup_missing(
        &self,
        transaction: &rusqlite::Transaction<'_>,
        args: &serde_json::Value,
        _index: usize,
    ) -> Result<CmdResponse, StoragedError> {
        #[derive(serde::Deserialize)]
        struct Args {
            media_root: String,
            ids: Vec<i64>,
            #[serde(default)]
            guard_report: Option<serde_json::Value>,
        }
        let parsed: Args = serde_json::from_value(args.clone()).map_err(|error| {
            StoragedError::new(
                ErrorCode::InvalidArguments,
                format!("scan.cleanup_missing: {error}"),
            )
        })?;
        let removed = commands::cleanup_missing(transaction, &parsed.ids)?;
        // `03 §4.2`: "storaged 记录 guard_report 作为审计". Logged rather than
        // stored: `05-data-compat.md` §1 forbids new tables in `browser.db`, and the
        // audit trail's home is `runtime.db`, which is the host's (C6).
        log::info(
            "scan.cleanup_missing executed",
            &[
                ("media_root", serde_json::json!(parsed.media_root)),
                ("requested", serde_json::json!(parsed.ids.len())),
                ("removed", serde_json::json!(removed)),
                (
                    "guard_report",
                    parsed
                        .guard_report
                        .clone()
                        .unwrap_or(serde_json::Value::Null),
                ),
            ],
        );
        Ok(CmdResponse::new(
            CommandName::ScanCleanupMissing,
            serde_json::json!({ "removed": removed }),
        )
        .with_rows(removed))
    }

    /// `catalog.tags.add {movie_id, tag}` -> `{added}`.
    fn tags_add(
        &self,
        transaction: &rusqlite::Transaction<'_>,
        args: &serde_json::Value,
        _index: usize,
    ) -> Result<CmdResponse, StoragedError> {
        #[derive(serde::Deserialize)]
        struct Args {
            movie_id: i64,
            tag: String,
        }
        let parsed: Args = serde_json::from_value(args.clone()).map_err(|error| {
            StoragedError::new(
                ErrorCode::InvalidArguments,
                format!("catalog.tags.add: {error}"),
            )
        })?;
        if parsed.tag.is_empty() {
            return Err(StoragedError::new(
                ErrorCode::InvalidArguments,
                "catalog.tags.add: `tag` is required",
            ));
        }
        let added = commands::tags_add(transaction, parsed.movie_id, &parsed.tag)?;
        Ok(CmdResponse::new(
            CommandName::CatalogTagsAdd,
            serde_json::json!({ "added": added }),
        )
        .with_rows(u64::from(added)))
    }

    /// `catalog.tags.remove {movie_id, tag}` -> `{removed}`.
    fn tags_remove(
        &self,
        transaction: &rusqlite::Transaction<'_>,
        args: &serde_json::Value,
        _index: usize,
    ) -> Result<CmdResponse, StoragedError> {
        #[derive(serde::Deserialize)]
        struct Args {
            movie_id: i64,
            tag: String,
        }
        let parsed: Args = serde_json::from_value(args.clone()).map_err(|error| {
            StoragedError::new(
                ErrorCode::InvalidArguments,
                format!("catalog.tags.remove: {error}"),
            )
        })?;
        let removed = commands::tags_remove(transaction, parsed.movie_id, &parsed.tag)?;
        Ok(CmdResponse::new(
            CommandName::CatalogTagsRemove,
            serde_json::json!({ "removed": removed }),
        )
        .with_rows(removed))
    }

    /// `user_state.save_progress_with_watched` (CCR-003) — the `save_progress` dict.
    fn save_progress(
        &self,
        transaction: &rusqlite::Transaction<'_>,
        args: &serde_json::Value,
        _index: usize,
    ) -> Result<CmdResponse, StoragedError> {
        #[derive(serde::Deserialize)]
        struct Args {
            movie_id: i64,
            #[serde(default)]
            position: f64,
            #[serde(default)]
            duration: Option<f64>,
            /// Accepted for frontend compatibility and ignored (DIFF-022).
            #[serde(default)]
            #[allow(dead_code)]
            stopped: Option<bool>,
        }
        let parsed: Args = serde_json::from_value(args.clone()).map_err(|error| {
            StoragedError::new(
                ErrorCode::InvalidArguments,
                format!("user_state.save_progress_with_watched: {error}"),
            )
        })?;
        let outcome: ProgressOutcome = commands::save_progress(
            transaction,
            parsed.movie_id,
            parsed.position,
            parsed.duration,
        )?;
        // `Value` is `mt-store`'s Python-shaped JSON model; serialize it through
        // `py_json_dumps` so the float formatting matches `json.dumps` exactly.
        let text = mt_store::py_json_dumps(&outcome.to_value());
        let value: serde_json::Value = serde_json::from_str(&text).map_err(|error| {
            StoragedError::new(
                ErrorCode::Sqlite,
                format!("serializing the progress result failed: {error}"),
            )
        })?;
        Ok(CmdResponse::new(
            CommandName::UserStateSaveProgressWithWatched,
            value,
        ))
    }

    // --- leases ----------------------------------------------------------- //

    /// `lease.acquire {scope, holder, ttl_ms}` -> `{fence, expires_at_ms}`.
    fn lease_acquire(&self, args: &serde_json::Value) -> Result<CmdResponse, StoragedError> {
        #[derive(serde::Deserialize)]
        struct Args {
            scope: String,
            holder: String,
            #[serde(default = "default_ttl")]
            ttl_ms: u64,
        }
        fn default_ttl() -> u64 {
            crate::DEFAULT_TTL_MS
        }
        let parsed: Args = serde_json::from_value(args.clone()).map_err(|error| {
            StoragedError::new(
                ErrorCode::InvalidArguments,
                format!("lease.acquire: {error}"),
            )
        })?;
        let scope = Scope::parse(&parsed.scope)?;
        let acquired: Acquired =
            self.leases_guard()
                .acquire(&scope, &parsed.holder, parsed.ttl_ms)?;
        let level_message = if acquired.took_over {
            "lease acquired by taking over an expired holder"
        } else {
            "lease acquired"
        };
        let fields = [
            ("scope", serde_json::json!(scope.as_str())),
            ("holder", serde_json::json!(parsed.holder)),
            ("fence", serde_json::json!(acquired.grant.fence.value())),
        ];
        if acquired.took_over {
            log::warn(level_message, &fields);
        } else {
            log::info(level_message, &fields);
        }
        let LeaseGrant {
            scope: granted_scope,
            fence,
            expires_at_ms,
            took_over,
        } = acquired.grant;
        Ok(CmdResponse::new(
            CommandName::LeaseAcquire,
            serde_json::json!({
                "scope": granted_scope,
                "fence": fence.value(),
                "expires_at_ms": expires_at_ms,
                "took_over": took_over,
            }),
        )
        .with_fence(fence))
    }

    /// `lease.renew {scope, fence, ttl_ms}` -> `{expires_at_ms}`.
    fn lease_renew(&self, args: &serde_json::Value) -> Result<CmdResponse, StoragedError> {
        #[derive(serde::Deserialize)]
        struct Args {
            scope: String,
            fence: u64,
            #[serde(default = "default_ttl")]
            ttl_ms: u64,
        }
        fn default_ttl() -> u64 {
            crate::DEFAULT_TTL_MS
        }
        let parsed: Args = serde_json::from_value(args.clone()).map_err(|error| {
            StoragedError::new(ErrorCode::InvalidArguments, format!("lease.renew: {error}"))
        })?;
        let scope = Scope::parse(&parsed.scope)?;
        let expires = self
            .leases_guard()
            .renew(&scope, Fence::new(parsed.fence), parsed.ttl_ms)?;
        Ok(CmdResponse::new(
            CommandName::LeaseRenew,
            serde_json::json!({ "expires_at_ms": expires }),
        ))
    }

    /// `lease.release {scope, fence}` -> `{}`.
    fn lease_release(&self, args: &serde_json::Value) -> Result<CmdResponse, StoragedError> {
        #[derive(serde::Deserialize)]
        struct Args {
            scope: String,
            fence: u64,
        }
        let parsed: Args = serde_json::from_value(args.clone()).map_err(|error| {
            StoragedError::new(
                ErrorCode::InvalidArguments,
                format!("lease.release: {error}"),
            )
        })?;
        let scope = Scope::parse(&parsed.scope)?;
        self.leases_guard()
            .release(&scope, Fence::new(parsed.fence))?;
        log::info(
            "lease released",
            &[("scope", serde_json::json!(scope.as_str()))],
        );
        Ok(CmdResponse::new(
            CommandName::LeaseRelease,
            serde_json::json!({}),
        ))
    }

    // --- admin ------------------------------------------------------------ //

    /// `admin.snapshot` — takes the maintenance lease for the duration.
    fn snapshot(&self, request: &CmdRequest) -> Result<CmdResponse, StoragedError> {
        let parsed: SnapshotRequest =
            serde_json::from_value(request.args.clone()).map_err(|error| {
                StoragedError::new(
                    ErrorCode::InvalidArguments,
                    format!("admin.snapshot: {error}"),
                )
            })?;
        let fence = self.take_maintenance_lease("admin.snapshot")?;
        let report: SnapshotReport = self.admin.snapshot(&parsed)?;
        self.release_maintenance_lease(fence);
        log::info(
            "snapshot completed",
            &[
                ("path", serde_json::json!(report.path)),
                ("bytes", serde_json::json!(report.bytes)),
                ("movies", serde_json::json!(report.counts.movies)),
                ("categories", serde_json::json!(report.counts.categories)),
                ("user_data", serde_json::json!(report.counts.user_data)),
                ("tags", serde_json::json!(report.counts.tags)),
            ],
        );
        let value = serde_json::to_value(&report).map_err(|error| {
            StoragedError::new(
                ErrorCode::Sqlite,
                format!("serializing the snapshot report: {error}"),
            )
        })?;
        Ok(CmdResponse::new(CommandName::AdminSnapshot, value).with_fence(fence))
    }

    /// `admin.restore` — takes the maintenance lease for the duration.
    ///
    /// On a rejected candidate the lease is released and the error propagates, so
    /// the application resumes immediately; on success the new database is live
    /// before the lease is released.
    fn restore(&self, request: &CmdRequest) -> Result<CmdResponse, StoragedError> {
        let parsed: RestoreRequest =
            serde_json::from_value(request.args.clone()).map_err(|error| {
                StoragedError::new(
                    ErrorCode::InvalidArguments,
                    format!("admin.restore: {error}"),
                )
            })?;
        let fence = self.take_maintenance_lease("admin.restore")?;
        let result = self.admin.restore(&parsed);
        self.release_maintenance_lease(fence);
        let report: RestoreReport = result?;
        log::info(
            "restore completed",
            &[
                ("path", serde_json::json!(report.path)),
                ("bytes", serde_json::json!(report.bytes)),
                ("removed_wal", serde_json::json!(report.removed_wal)),
                ("removed_shm", serde_json::json!(report.removed_shm)),
            ],
        );
        let value = serde_json::to_value(&report).map_err(|error| {
            StoragedError::new(
                ErrorCode::Sqlite,
                format!("serializing the restore report: {error}"),
            )
        })?;
        Ok(CmdResponse::new(CommandName::AdminRestore, value).with_fence(fence))
    }

    /// `admin.migrate` — idempotent schema migration.
    fn migrate(&self, _request: &CmdRequest) -> Result<CmdResponse, StoragedError> {
        let report = self.with_operation(|| self.writer().migrate())?;
        Ok(CmdResponse::new(
            CommandName::AdminMigrate,
            serde_json::json!({
                "applied": report.applied,
                "tolerated": report.tolerated,
                "schema_script": report.schema_script,
            }),
        ))
    }

    /// Acquires the `admin:maintenance` lease on the service's own behalf.
    fn take_maintenance_lease(&self, holder: &str) -> Result<Fence, StoragedError> {
        let scope = Scope::maintenance();
        let acquired = self
            .leases_guard()
            .acquire(&scope, holder, crate::MAX_TTL_MS)?;
        Ok(acquired.grant.fence)
    }

    fn release_maintenance_lease(&self, fence: Fence) {
        let scope = Scope::maintenance();
        if let Err(error) = self.leases_guard().release(&scope, fence) {
            // Releasing a lease we hold cannot fail logically; if it does, the
            // maintenance window would block every writer until the TTL expires,
            // so it must be loud.
            log::warn(
                "releasing the maintenance lease failed; writes stay paused until the TTL expires",
                &[("error", serde_json::json!(error.to_string()))],
            );
        }
    }

    /// `admin.snapshot` without the command envelope.
    ///
    /// The host's backup module calls the HTTP route; tests and the host's own
    /// startup diagnostics call this directly. Both reach the same
    /// [`crate::admin::Admin::snapshot`], including the maintenance lease and the
    /// verification, so there is no second, less careful path.
    ///
    /// # Errors
    ///
    /// Whatever [`crate::admin::Admin::snapshot`] returns.
    pub fn snapshot_report(
        &self,
        request: &SnapshotRequest,
    ) -> Result<SnapshotReport, StoragedError> {
        let fence = self.take_maintenance_lease("admin.snapshot")?;
        let result = self.admin.snapshot(request);
        self.release_maintenance_lease(fence);
        result
    }

    /// `admin.restore` without the command envelope.
    ///
    /// # Errors
    ///
    /// Whatever [`crate::admin::Admin::restore`] returns.
    pub fn admin_report(&self, request: &RestoreRequest) -> Result<RestoreReport, StoragedError> {
        let fence = self.take_maintenance_lease("admin.restore")?;
        let result = self.admin.restore(request);
        self.release_maintenance_lease(fence);
        result
    }

    /// How many entries one batch transaction carries.
    #[must_use]
    pub fn batch_chunk(&self) -> usize {
        self.config.batch_chunk.max(1)
    }
}

/// Deserialises one command's arguments, naming the command in the error.
///
/// A shape mismatch is [`ErrorCode::InvalidArguments`] (`400`) and never a panic: the
/// caller is another process, and the whole point of the envelope is that a version
/// skew must be diagnosable from the error body.
///
/// # Errors
///
/// [`ErrorCode::InvalidArguments`] when `args` is not the shape `T` declares.
fn parse_args<T: serde::de::DeserializeOwned>(
    command: CommandName,
    args: &serde_json::Value,
) -> Result<T, StoragedError> {
    serde_json::from_value(args.clone()).map_err(|error| {
        StoragedError::new(
            ErrorCode::InvalidArguments,
            format!("{}: {error}", command.as_str()),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_matches_the_contract() {
        let config = ServiceConfig::default();
        // 03 §4: "默认 200 条一批".
        assert_eq!(config.batch_chunk, 200);
    }

    #[test]
    fn row_effect_round_trips_through_the_wire_name() {
        use storage_api::RowEffect;
        for effect in [
            RowEffect::Inserted,
            RowEffect::Updated,
            RowEffect::Deleted,
            RowEffect::Unchanged,
        ] {
            let json = serde_json::to_string(&effect).expect("serialize");
            assert_eq!(json, format!("\"{}\"", effect.as_str()));
        }
    }
}
