//! The closed command registry (03-contracts.md section 4.2).
//!
//! Argument and result fields are listed in this crate's README.

use crate::error::{ErrorCode, StoragedError};

/// The module id allowed to call a command.
pub type Owner = &'static str;

/// Whether a command needs a lease, and who holds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaseRequirement {
    /// No lease; `scope` and `fence` must be absent.
    None,
    /// The request carries `scope` and `fence`.
    Scope,
    /// storaged takes the global maintenance lease itself. The caller never holds it,
    /// so no module can pause every writer indefinitely.
    Internal,
}

/// Everything storaged needs to know about one command before it runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandSpec {
    /// The wire name (`"scan.upsert_movies"`).
    pub name: &'static str,
    /// The module that may call it.
    pub owner: Owner,
    /// The lease the request must carry.
    pub lease: LeaseRequirement,
    /// Whether storaged has a body for it; every v1 command does.
    pub implemented: bool,
}

macro_rules! registry {
    ($($(#[$doc:meta])* $variant:ident = $name:literal, $owner:literal, $lease:ident;)+) => {
        /// Every command in the v1 registry.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum CommandName {
            $($(#[$doc])* #[doc = concat!("`", $name, "`")] $variant,)+
        }

        /// The full v1 registry, in declaration order.
        pub const COMMANDS: &[CommandName] = &[$(CommandName::$variant,)+];

        impl CommandName {
            /// The registry entry for this command.
            #[must_use]
            pub fn spec(self) -> CommandSpec {
                match self {
                    $(CommandName::$variant => CommandSpec {
                        name: $name,
                        owner: $owner,
                        lease: LeaseRequirement::$lease,
                        implemented: true,
                    },)+
                }
            }
        }
    };
}

registry! {
    LeaseAcquire = "lease.acquire", "storaged", None;
    LeaseRenew = "lease.renew", "storaged", None;
    LeaseRelease = "lease.release", "storaged", None;

    ScanUpsertMovies = "scan.upsert_movies", "scan", Scope;
    ScanCleanupMissing = "scan.cleanup_missing", "scan", Scope;
    ScanRegisterLibraries = "scan.register_libraries", "scan", None;

    MetadataApplyScraped = "metadata.apply_scraped", "metadata", Scope;
    MetadataMatchEpisodes = "metadata.match_episodes", "metadata", Scope;
    MetadataMarkPendingReview = "metadata.mark_pending_review", "metadata", Scope;
    MetadataClearScraped = "metadata.clear_scraped", "metadata", Scope;
    MetadataApplyMovie = "metadata.apply_movie", "metadata", None;
    MetadataPluginsUpsert = "metadata.plugins.upsert", "metadata", None;
    MetadataPluginsSyncBuiltin = "metadata.plugins.sync_builtin", "metadata", None;
    MetadataPluginsSetEnabled = "metadata.plugins.set_enabled", "metadata", None;
    MetadataPluginsRecordError = "metadata.plugins.record_error", "metadata", None;
    MetadataPluginsDelete = "metadata.plugins.delete", "metadata", None;

    ArtworkSetCoverLocal = "artwork.set_cover_local", "artwork", None;
    ArtworkSetMovieCover = "artwork.set_movie_cover", "artwork", None;
    ArtworkSetFolderCover = "artwork.set_folder_cover", "artwork", None;
    ArtworkSetFolderBackdrop = "artwork.set_folder_backdrop", "artwork", None;

    CatalogSetupSave = "catalog.setup.save", "catalog", None;
    CatalogLibrarySettingsSave = "catalog.library_settings.save", "catalog", None;
    CatalogLibraryPasswordsSet = "catalog.library_passwords.set", "catalog", None;
    CatalogLibraryPasswordsUpgrade = "catalog.library_passwords.upgrade", "catalog", None;
    CatalogFolderEdit = "catalog.folder.edit", "catalog", None;
    CatalogFolderDelete = "catalog.folder.delete", "catalog", Scope;
    CatalogFolderSetWatched = "catalog.folder.set_watched", "catalog", None;
    CatalogFolderSpecialsSet = "catalog.folder_specials.set", "catalog", None;
    CatalogMovieEdit = "catalog.movie.edit", "catalog", None;
    CatalogMovieDelete = "catalog.movie.delete", "catalog", None;
    CatalogTagsAdd = "catalog.tags.add", "catalog", None;
    CatalogTagsRemove = "catalog.tags.remove", "catalog", None;
    CatalogCategoriesCreate = "catalog.categories.create", "catalog", None;
    CatalogCategoriesUpdate = "catalog.categories.update", "catalog", None;
    CatalogCategoriesDelete = "catalog.categories.delete", "catalog", None;
    CatalogReviewApprove = "catalog.review.approve", "catalog", None;
    CatalogReviewClear = "catalog.review.clear", "catalog", None;

    UserStateSaveProgressWithWatched =
        "user_state.save_progress_with_watched", "user-state", None;

    AdminSnapshot = "admin.snapshot", "backup", Internal;
    AdminRestore = "admin.restore", "backup", Internal;
    AdminMigrate = "admin.migrate", "host", None;
}

impl CommandName {
    /// The wire name, identical to the `POST /cmd/<name>` path segment.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        self.spec().name
    }

    /// The module allowed to call this command.
    #[must_use]
    pub fn owner(self) -> Owner {
        self.spec().owner
    }

    /// Whether the request must carry `scope` and `fence`.
    #[must_use]
    pub fn requires_lease(self) -> bool {
        self.spec().lease == LeaseRequirement::Scope
    }

    /// Whether storaged takes the global maintenance lease for this command.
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
            })
    }
}
