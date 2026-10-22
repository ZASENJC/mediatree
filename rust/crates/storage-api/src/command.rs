//! The command registry (03-contracts.md §4.2) and the transport envelopes.
//!
//! The registry is a closed list on purpose. `docs/rust-refactor/03-contracts.md`
//! §2 makes `storage.commands` ("允许调用的 storaged 命令名前缀") part of the
//! module manifest, so storaged has to know, per name, which column group owns it
//! and whether it needs a lease. An unknown name is a `400`, not a fallback.
//!
//! # Commands that exist in the contract but not yet in code
//!
//! §4.2 is explicitly "v1 草案，D3 / E 车道细化": the command list is filled in
//! by the card that needs each entry. [`CommandSpec::implemented`] therefore has
//! three honest states — implemented here, reserved for the owning E card, and
//! not part of v1 at all (which is an error). A reserved name answers
//! `501 not_implemented` instead of `400 unknown_command`, because the difference
//! matters to the caller: one means "your contract version is old", the other
//! means "this card has not landed yet".
//!
//! # D3b landed the fourteen `catalog` write commands
//!
//! `03 §4.2` lists fourteen catalog commands beyond `catalog.tags.add` /
//! `.remove`. E1b implemented the module half (route, validation, wire shape,
//! lease choreography) and recorded the gap in
//! `docs/rust-refactor/lanes/E/E1b.md` §5; D3b is the card that supplies the
//! bodies, so all sixteen `catalog` entries are now `implemented: true`. The
//! remaining `false` entries are the `metadata.*` / `artwork.*` commands owned by
//! E10 / E11, which is why the flag still exists.
//!
//! Two of those fourteen carry a `content_role` filter that Python does not
//! have, because DIFF-019 / DIFF-030 are approved fixes: the caller passes
//! `include_specials`, and storaged applies
//! `COALESCE(content_role, 'main') != 'special'` when it is `false`. The flag is
//! part of the *command arguments*, not of this registry: whether a particular
//! call should skip specials is a property of the operation, not of the command
//! name.

use serde::{Deserialize, Serialize};

use crate::error::{ErrorCode, StoragedError};
use crate::lease::{Fence, Scope};

/// Every command name in the v1 registry.
///
/// The list mixes D3's own commands (`lease.*`, `admin.*`) with the entries of
/// 03 §4.2 that D3 can implement without depending on an E card's spec. The rest
/// of §4.2 is listed as reserved so that the registry is the single place a
/// reader can check "does this command exist".
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CommandName {
    // --- §4.1 leases (D3) -------------------------------------------------
    /// `lease.acquire {scope, holder, ttl_ms}` → `{fence}`.
    LeaseAcquire,
    /// `lease.renew {scope, fence, ttl_ms}` → `{expires_at_ms}`.
    LeaseRenew,
    /// `lease.release {scope, fence}` → `{}`.
    LeaseRelease,

    // --- writes D3 implements so fencing is testable against real rows ---
    /// `scan.upsert_movies {items[]}` → `{movie_ids[]}`; fenced (03 §4.2).
    ScanUpsertMovies,
    /// `scan.cleanup_missing {media_root, ids[], guard_report}` → `{removed}`;
    /// fenced (03 §4.2).
    ScanCleanupMissing,
    /// `catalog.tags.add {movie_id, tag}` → `{added}`; unfenced (03 §4.2).
    CatalogTagsAdd,
    /// `catalog.tags.remove {movie_id, tag}` → `{removed}`; unfenced (03 §4.2).
    CatalogTagsRemove,

    // --- the other fourteen catalog writes (D3b) --------------------------
    /// `catalog.setup.save {libraries[], tmdb_access_token}` → the stored library
    /// rows; unfenced, owner catalog.
    CatalogSetupSave,
    /// `catalog.library_settings.save {media_root, scraper, tmdb_key,
    /// password_hash, enabled}` → `{}`; unfenced, owner catalog.
    CatalogLibrarySettingsSave,
    /// `catalog.library_passwords.set {media_root, password}` → `{stored}`;
    /// unfenced, owner catalog. The password travels in clear text because
    /// hashing is the storage layer's policy (`mt-auth`'s format).
    CatalogLibraryPasswordsSet,
    /// `catalog.folder.edit {folder_levels, media_root, fields, include_specials}`
    /// → `{updated}`; unfenced, owner catalog. **DIFF-030** when
    /// `include_specials == false`.
    CatalogFolderEdit,
    /// `catalog.folder.set_watched {folder_levels, media_root, tag, add,
    /// include_specials}` → `{updated}`; unfenced, owner catalog.
    CatalogFolderSetWatched,
    /// `catalog.folder_specials.set {media_root, folder_levels, show_specials}`
    /// → `{show_specials}`; unfenced, owner catalog.
    CatalogFolderSpecialsSet,
    /// `catalog.movie.edit {movie_id, fields}` → `{updated}`; unfenced, owner
    /// catalog.
    CatalogMovieEdit,
    /// `catalog.movie.delete {movie_id}` → `{deleted}`; unfenced, owner catalog.
    CatalogMovieDelete,
    /// `catalog.categories.create {name, movie_ids}` → `{id}`; unfenced, owner
    /// catalog.
    CatalogCategoriesCreate,
    /// `catalog.categories.update {id, name, movie_ids}` → `{updated}`;
    /// unfenced, owner catalog.
    CatalogCategoriesUpdate,
    /// `catalog.categories.delete {id}` → `{deleted}`; unfenced, owner catalog.
    CatalogCategoriesDelete,
    /// `catalog.review.approve {movie_id, include_specials}` → `{updated}`;
    /// unfenced, owner catalog. **DIFF-019** when `include_specials == false`.
    CatalogReviewApprove,
    /// `catalog.review.clear {include_specials}` → `{updated}`; unfenced, owner
    /// catalog. **DIFF-019**: Python has no `WHERE` at all.
    CatalogReviewClear,

    /// `user_state.save_progress_with_watched {movie_id, position, duration}`
    /// → the `save_progress` result dict; unfenced, single transaction, CCR-003.
    UserStateSaveProgressWithWatched,

    // --- administrative commands (D3) ------------------------------------
    /// `admin.snapshot {dest}` → a consistency snapshot; maintenance lease
    /// (DIFF-002).
    AdminSnapshot,
    /// `admin.restore {src}` → verification + atomic swap; maintenance lease
    /// (DIFF-007 / DIFF-067).
    AdminRestore,
    /// `admin.migrate` → apply the idempotent schema migration; no lease.
    AdminMigrate,

    // --- reserved: §4.2 entries owned by an E card ------------------------
    /// `metadata.apply_scraped`; fenced, owner metadata (E10).
    MetadataApplyScraped,
    /// `metadata.match_episodes`; fenced, owner metadata (E10).
    MetadataMatchEpisodes,
    /// `metadata.mark_pending_review`; fenced, owner metadata (E10).
    MetadataMarkPendingReview,
    /// `metadata.clear_scraped`; fenced, owner metadata (E10).
    MetadataClearScraped,
    /// `metadata.apply_movie`; unfenced, owner metadata (E10).
    MetadataApplyMovie,
    /// `artwork.set_cover_local`; unfenced, owner artwork (E11).
    ArtworkSetCoverLocal,
    /// `artwork.set_folder_cover`; unfenced, owner artwork (E11).
    ArtworkSetFolderCover,
    /// `artwork.set_folder_backdrop`; unfenced, owner artwork (E11).
    ArtworkSetFolderBackdrop,
    /// `catalog.folder.delete {folder_levels, media_root, include_specials}` →
    /// `{deleted}`; **fenced**, the one catalog command §4.2 marks as needing a
    /// lease (E1b / D3b).
    CatalogFolderDelete,
}

/// Which column group owns a command (ADR-006: "每条命令都属于某个列组").
///
/// The value is the module id from `02-architecture.md` §2.2, so it can be
/// compared directly with the `X-MT-Module` header storaged receives.
pub type Owner = &'static str;

/// Whether a command needs a lease, and who holds it.
///
/// The three variants exist because 03 §4.2 uses the phrase "全局维护租约" for
/// `admin.snapshot` / `admin.restore` without saying who holds it, and the two
/// readings differ in a way that matters for security:
///
/// * If the **caller** had to hold `admin:maintenance`, a module could take that
///   lease and then never release it, pausing every write in the system
///   indefinitely — a denial of service available to any module with the internal
///   token, for a lock it does not actually need.
/// * If the **service** takes it for the duration of the call, the pause is bounded
///   by the call itself, which is exactly DIFF-007's "全局维护租约 → 暂停写入 → … →
///   恢复写入". Nothing else is claimed, so nothing else can be abused.
///
/// [`LeaseRequirement::Internal`] is the second reading, and it is what storaged
/// implements: the request carries no `scope` and no `fence`, and the service
/// acquires the maintenance lease itself around the operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaseRequirement {
    /// No lease at all (§4.2 "否").
    None,
    /// The command carries `scope` and `fence`; §4.1 requires both.
    Scope,
    /// The service acquires the global maintenance lease itself for the duration
    /// of the call; the request carries neither field (DIFF-002 / DIFF-007).
    Internal,
}

/// Everything storaged needs to know about one command before it runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandSpec {
    /// The wire name (`"scan.upsert_movies"`).
    pub name: &'static str,
    /// The column group that may call it.
    pub owner: Owner,
    /// The lease the request must carry.
    pub lease: LeaseRequirement,
    /// `true` when this card implements the body; `false` means reserved by the
    /// owning E card and answered with `501 not_implemented`.
    pub implemented: bool,
}

impl CommandName {
    /// The wire name, identical to the `POST /cmd/<name>` path segment.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        self.spec().name
    }

    /// The registry entry for this command.
    #[must_use]
    pub fn spec(self) -> CommandSpec {
        use CommandName::*;
        use LeaseRequirement::{Internal, None as NoLease, Scope as Scoped};
        let (name, owner, lease, implemented) = match self {
            LeaseAcquire => ("lease.acquire", "storaged", NoLease, true),
            LeaseRenew => ("lease.renew", "storaged", NoLease, true),
            LeaseRelease => ("lease.release", "storaged", NoLease, true),
            ScanUpsertMovies => ("scan.upsert_movies", "scan", Scoped, true),
            ScanCleanupMissing => ("scan.cleanup_missing", "scan", Scoped, true),
            CatalogTagsAdd => ("catalog.tags.add", "catalog", NoLease, true),
            CatalogTagsRemove => ("catalog.tags.remove", "catalog", NoLease, true),
            CatalogSetupSave => ("catalog.setup.save", "catalog", NoLease, true),
            CatalogLibrarySettingsSave => {
                ("catalog.library_settings.save", "catalog", NoLease, true)
            }
            CatalogLibraryPasswordsSet => {
                ("catalog.library_passwords.set", "catalog", NoLease, true)
            }
            CatalogFolderEdit => ("catalog.folder.edit", "catalog", NoLease, true),
            CatalogFolderSetWatched => ("catalog.folder.set_watched", "catalog", NoLease, true),
            CatalogFolderSpecialsSet => ("catalog.folder_specials.set", "catalog", NoLease, true),
            CatalogMovieEdit => ("catalog.movie.edit", "catalog", NoLease, true),
            CatalogMovieDelete => ("catalog.movie.delete", "catalog", NoLease, true),
            CatalogCategoriesCreate => ("catalog.categories.create", "catalog", NoLease, true),
            CatalogCategoriesUpdate => ("catalog.categories.update", "catalog", NoLease, true),
            CatalogCategoriesDelete => ("catalog.categories.delete", "catalog", NoLease, true),
            CatalogReviewApprove => ("catalog.review.approve", "catalog", NoLease, true),
            CatalogReviewClear => ("catalog.review.clear", "catalog", NoLease, true),
            UserStateSaveProgressWithWatched => (
                "user_state.save_progress_with_watched",
                "user-state",
                NoLease,
                true,
            ),
            AdminSnapshot => ("admin.snapshot", "backup", Internal, true),
            AdminRestore => ("admin.restore", "backup", Internal, true),
            AdminMigrate => ("admin.migrate", "host", NoLease, true),
            MetadataApplyScraped => ("metadata.apply_scraped", "metadata", Scoped, false),
            MetadataMatchEpisodes => ("metadata.match_episodes", "metadata", Scoped, false),
            MetadataMarkPendingReview => {
                ("metadata.mark_pending_review", "metadata", Scoped, false)
            }
            MetadataClearScraped => ("metadata.clear_scraped", "metadata", Scoped, false),
            MetadataApplyMovie => ("metadata.apply_movie", "metadata", NoLease, false),
            ArtworkSetCoverLocal => ("artwork.set_cover_local", "artwork", NoLease, false),
            ArtworkSetFolderCover => ("artwork.set_folder_cover", "artwork", NoLease, false),
            ArtworkSetFolderBackdrop => ("artwork.set_folder_backdrop", "artwork", NoLease, false),
            CatalogFolderDelete => ("catalog.folder.delete", "catalog", Scoped, true),
        };
        CommandSpec {
            name,
            owner,
            lease,
            implemented,
        }
    }

    /// The column group allowed to call this command.
    #[must_use]
    pub fn owner(self) -> Owner {
        self.spec().owner
    }

    /// Whether §4.1 requires this command's *request* to carry `scope` and `fence`.
    ///
    /// `false` for [`LeaseRequirement::Internal`]: the service takes the
    /// maintenance lease itself, so the wire request has neither field.
    #[must_use]
    pub fn requires_lease(self) -> bool {
        self.spec().lease == LeaseRequirement::Scope
    }

    /// Whether the service acquires the global maintenance lease for this command.
    #[must_use]
    pub fn takes_maintenance_lease(self) -> bool {
        self.spec().lease == LeaseRequirement::Internal
    }

    /// Looks a command up by its wire name.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::UnknownCommand`] when the name is not in the v1 registry.
    pub fn parse(name: &str) -> Result<Self, StoragedError> {
        COMMANDS
            .iter()
            .find(|command| command.as_str() == name)
            .copied()
            .ok_or_else(|| {
                StoragedError::new(
                    ErrorCode::UnknownCommand,
                    format!("unknown storaged command `{name}`"),
                )
                .with_hint("see docs/rust-refactor/03-contracts.md section 4.2 for the v1 registry")
            })
    }
}

/// The full v1 registry, in declaration order.
pub const COMMANDS: &[CommandName] = {
    use CommandName::*;
    &[
        LeaseAcquire,
        LeaseRenew,
        LeaseRelease,
        ScanUpsertMovies,
        ScanCleanupMissing,
        CatalogTagsAdd,
        CatalogTagsRemove,
        CatalogSetupSave,
        CatalogLibrarySettingsSave,
        CatalogLibraryPasswordsSet,
        CatalogFolderEdit,
        CatalogFolderDelete,
        CatalogFolderSetWatched,
        CatalogFolderSpecialsSet,
        CatalogMovieEdit,
        CatalogMovieDelete,
        CatalogCategoriesCreate,
        CatalogCategoriesUpdate,
        CatalogCategoriesDelete,
        CatalogReviewApprove,
        CatalogReviewClear,
        UserStateSaveProgressWithWatched,
        AdminSnapshot,
        AdminRestore,
        AdminMigrate,
        MetadataApplyScraped,
        MetadataMatchEpisodes,
        MetadataMarkPendingReview,
        MetadataClearScraped,
        MetadataApplyMovie,
        ArtworkSetCoverLocal,
        ArtworkSetFolderCover,
        ArtworkSetFolderBackdrop,
    ]
};

/// `POST /cmd/<name>` body.
///
/// The envelope is explicit rather than implicit: `scope` and `fence` are named
/// fields, not query parameters and not fields merged into the command's own
/// arguments. 03 §4.1 makes carrying a fence mandatory for scoped commands, and
/// a shape where the fence could be mistaken for a command argument is exactly
/// how that requirement gets lost.
///
/// Unfenced commands omit both fields; sending them anyway is a
/// [`ErrorCode::UnexpectedFence`] so a stale client cannot believe it wrote
/// under a lease it never took.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CmdRequest {
    /// The lease scope, present exactly when the command requires one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// The fence, present exactly when the command requires one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fence: Option<Fence>,
    /// The command's own arguments; `{}` when the command takes none.
    #[serde(default)]
    pub args: serde_json::Value,
}

impl CmdRequest {
    /// Builds an unfenced request.
    #[must_use]
    pub fn unfenced(args: serde_json::Value) -> Self {
        Self {
            scope: None,
            fence: None,
            args,
        }
    }

    /// Builds a fenced request, which §4.1 requires for every scoped command.
    #[must_use]
    pub fn fenced(scope: Scope, fence: Fence, args: serde_json::Value) -> Self {
        Self {
            scope: Some(scope.into_string()),
            fence: Some(fence),
            args,
        }
    }

    /// Checks this request against the command's lease requirement.
    ///
    /// This is the client-side half of the fence rule; storaged runs the same
    /// check server-side, because a request that skips the SDK must still be
    /// rejected. Missing scope and missing fence are separate errors: they mean
    /// different client bugs and the detail text says which one it was.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::FenceRequired`], [`ErrorCode::ScopeRequired`] or
    /// [`ErrorCode::UnexpectedFence`].
    pub fn validate_lease(&self, command: CommandName) -> Result<(), StoragedError> {
        let requires = command.requires_lease();
        if requires && self.scope.is_none() {
            return Err(StoragedError::new(
                ErrorCode::ScopeRequired,
                format!(
                    "`{}` is a scoped command: `scope` is required (03 section 4.1)",
                    command.as_str()
                ),
            ));
        }
        if requires && self.fence.is_none() {
            return Err(StoragedError::new(
                ErrorCode::FenceRequired,
                format!(
                    "`{}` is a scoped command: `fence` is required (03 section 4.1)",
                    command.as_str()
                ),
            )
            .with_hint("acquire a lease first; a missing fence is never defaulted to 0"));
        }
        if !requires && (self.scope.is_some() || self.fence.is_some()) {
            return Err(StoragedError::new(
                ErrorCode::UnexpectedFence,
                format!(
                    "`{}` does not take a lease, but the request carried scope/fence",
                    command.as_str()
                ),
            ));
        }
        Ok(())
    }

    /// The scope as a typed [`Scope`], when present.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::InvalidScope`] when the string is not a legal scope.
    pub fn typed_scope(&self) -> Result<Option<Scope>, StoragedError> {
        self.scope.as_deref().map(Scope::parse).transpose()
    }
}

/// One entry of a `POST /batch` body.
///
/// A batch entry names its own command because 03 §4 says the body *is* the
/// array of commands; there is no outer `name` to inherit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BatchEntry {
    /// The command name.
    pub name: String,
    /// Lease scope (§4.1), required for scoped commands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// Fence (§4.1), required for scoped commands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fence: Option<Fence>,
    /// The command's arguments.
    #[serde(default)]
    pub args: serde_json::Value,
}

impl BatchEntry {
    /// The resolved command name.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::UnknownCommand`] for a name outside the registry.
    pub fn command(&self) -> Result<CommandName, StoragedError> {
        CommandName::parse(&self.name)
    }

    /// The lease fields as a [`CmdRequest`], so one validator serves both shapes.
    #[must_use]
    pub fn as_request(&self) -> CmdRequest {
        CmdRequest {
            scope: self.scope.clone(),
            fence: self.fence,
            args: self.args.clone(),
        }
    }
}

/// `POST /batch` body: an array of commands in one transaction.
///
/// Deserializes from a bare JSON array (the shape 03 §4 describes) and, because
/// it is a newtype over `Vec`, from nothing else. An object body is a `400`:
/// silently accepting `{"entries": …}` as well would leave two client shapes in
/// the wild that the contract never mentions.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct BatchRequest {
    /// The entries, in execution order.
    pub entries: Vec<BatchEntry>,
}

impl BatchRequest {
    /// Builds a batch from entries.
    #[must_use]
    pub fn new(entries: Vec<BatchEntry>) -> Self {
        Self { entries }
    }

    /// The number of entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the batch is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The single owner shared by every entry, or an error.
    ///
    /// 03 §4.2 assigns each command to one column group and says only that
    /// group's module may call it. Allowing a mixed batch would mean one
    /// transaction writing two groups' columns, which is precisely the coupling
    /// ADR-006 exists to prevent — so it is rejected before anything runs.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::UnknownCommand`], or [`ErrorCode::MixedOwnerBatch`] when two
    /// owners appear.
    pub fn owner(&self) -> Result<Owner, StoragedError> {
        let mut owner: Option<Owner> = None;
        for entry in &self.entries {
            let command = entry.command()?;
            match owner {
                None => owner = Some(command.owner()),
                Some(existing) if existing == command.owner() => {}
                Some(existing) => {
                    return Err(StoragedError::new(
                        ErrorCode::MixedOwnerBatch,
                        format!(
                            "batch mixes owners `{existing}` and `{}` (`{}`); one transaction may only \
                             write one column group (ADR-006)",
                            command.owner(),
                            command.as_str()
                        ),
                    ));
                }
            }
        }
        Ok(owner.unwrap_or("storaged"))
    }
}

/// One row's outcome inside a command's response.
///
/// Upserts need to say *what happened* rather than only *which id*: E4's
/// checkpoint recovery (07-workstreams.md E4 "检查点恢复不重复落库") needs to
/// distinguish an insert from an update, and the golden expectation for a
/// rescan is "the id did not change".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RowEffect {
    /// The row did not exist and was inserted.
    Inserted,
    /// The row existed and was updated.
    Updated,
    /// The row was deleted.
    Deleted,
    /// Nothing changed (e.g. an idempotent insert, or an absent id).
    Unchanged,
}

impl RowEffect {
    /// The wire form, matching the serde representation.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            RowEffect::Inserted => "inserted",
            RowEffect::Updated => "updated",
            RowEffect::Deleted => "deleted",
            RowEffect::Unchanged => "unchanged",
        }
    }
}

/// `POST /cmd/<name>` and each `POST /batch` entry response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CmdResponse {
    /// The command that ran.
    pub name: String,
    /// The command's result payload.
    pub result: serde_json::Value,
    /// Rows touched, when the command can report it cheaply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rows: Option<u64>,
    /// The fence the write ran under, echoed so a client can detect a lease that
    /// changed between two commands of its own sequence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fence: Option<Fence>,
}

impl CmdResponse {
    /// A response with no row count and no fence (the unfenced commands).
    #[must_use]
    pub fn new(name: CommandName, result: serde_json::Value) -> Self {
        Self {
            name: name.as_str().to_owned(),
            result,
            rows: None,
            fence: None,
        }
    }

    /// Attaches a row count.
    #[must_use]
    pub fn with_rows(mut self, rows: u64) -> Self {
        self.rows = Some(rows);
        self
    }

    /// Attaches the fence the write ran under.
    #[must_use]
    pub fn with_fence(mut self, fence: Fence) -> Self {
        self.fence = Some(fence);
        self
    }

    /// Attaches the fence when there is one.
    ///
    /// A batch mixes fenced and unfenced commands of the same owner, so the
    /// response builder cannot assume either shape; `None` means "this entry ran
    /// without a lease", which is legal for `catalog.tags.*`.
    #[must_use]
    pub fn with_optional_fence(mut self, fence: Option<Fence>) -> Self {
        self.fence = fence;
        self
    }
}
