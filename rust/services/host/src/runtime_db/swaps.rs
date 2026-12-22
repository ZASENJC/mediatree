//! Hot-swap attempts and versions that must not be tried again.

use rusqlite::{params, OptionalExtension};

use super::{generation_param, RuntimeDb, RuntimeDbError};

/// How a hot-swap attempt ended, as `hot_swaps.outcome` spells it.
///
/// `04 §2` gives three refusals and one success, and the difference between them is what
/// an operator has to act on, so each gets its own spelling rather than a boolean.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwapOutcome {
    /// All eight steps completed: the new generation serves and the old one drained.
    Activated,
    /// Step 2 refused the package; the staging directory was deleted.
    Refused,
    /// Step 3 or 4 failed; the new process was ended and the route table never moved.
    LaunchFailed,
    /// Step 5 completed but the new generation crashed inside the 60 s window, so the
    /// previous one was put back (`04 §2` row 3).
    RolledBack,
}

impl SwapOutcome {
    /// The `hot_swaps.outcome` spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            SwapOutcome::Activated => "activated",
            SwapOutcome::Refused => "refused",
            SwapOutcome::LaunchFailed => "launch_failed",
            SwapOutcome::RolledBack => "rolled_back",
        }
    }

    /// Parse the spelling back.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "activated" => Some(SwapOutcome::Activated),
            "refused" => Some(SwapOutcome::Refused),
            "launch_failed" => Some(SwapOutcome::LaunchFailed),
            "rolled_back" => Some(SwapOutcome::RolledBack),
            _ => None,
        }
    }
}

/// One `hot_swaps` row: an activation attempt and how it ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwapRecord {
    /// Auto-assigned id, monotone in attempt order.
    pub id: i64,
    /// Module id.
    pub module: String,
    /// The generation being replaced, when there was one.
    pub from_generation: Option<u64>,
    /// The generation the attempt would have installed (or did install).
    pub to_generation: u64,
    /// The package's `version` (ADR-009: the app-package version).
    pub version: String,
    /// The staging directory's hash (`02 §5`'s `<sha>`).
    pub package_sha256: String,
    /// How it ended.
    pub outcome: SwapOutcome,
    /// The Chinese reason, for every outcome except `activated`.
    pub reason: Option<String>,
    /// Formatted creation timestamp.
    pub created_at: String,
}

/// One `bad_versions` row: a version `04 §2` row 3 says not to try again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadVersion {
    /// Module id.
    pub module: String,
    /// The version that crashlooped after a swap.
    pub version: String,
    /// Why it was marked.
    pub reason: String,
    /// When.
    pub marked_at: String,
}

impl RuntimeDb {
    /// Appends one activation attempt.
    ///
    /// Every attempt is recorded, including the refusals: `04 §2` requires the update
    /// status to show *why* a package was refused, and the row is what survives the
    /// restart that a user's next attempt will involve.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError::Sqlite`] on a rejected statement.
    #[allow(clippy::too_many_arguments)]
    pub fn record_swap(
        &self,
        module: &str,
        from_generation: Option<u64>,
        to_generation: u64,
        version: &str,
        package_sha256: &str,
        outcome: SwapOutcome,
        reason: Option<&str>,
    ) -> Result<i64, RuntimeDbError> {
        self.conn.execute(
            "INSERT INTO hot_swaps
                 (module, from_generation, to_generation, version, package_sha256, outcome, reason)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                module,
                from_generation.map(generation_param),
                generation_param(to_generation),
                version,
                package_sha256,
                outcome.as_str(),
                reason,
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Every activation attempt, newest first.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError::Sqlite`] on a rejected statement or an unknown `outcome`
    /// spelling — the latter is an error rather than a skipped row, because a row this
    /// build cannot read is a version skew a reader has to see.
    pub fn swaps(&self) -> Result<Vec<SwapRecord>, RuntimeDbError> {
        let mut statement = self.conn.prepare(
            "SELECT id, module, from_generation, to_generation, version, package_sha256,
                    outcome, reason, created_at
             FROM hot_swaps ORDER BY id DESC",
        )?;
        let rows = statement.query_map([], |row| {
            let outcome: String = row.get(6)?;
            let Some(outcome) = SwapOutcome::parse(&outcome) else {
                return Err(rusqlite::Error::FromSqlConversionFailure(
                    6,
                    rusqlite::types::Type::Text,
                    Box::new(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("unknown swap outcome `{outcome}`"),
                    )),
                ));
            };
            Ok(SwapRecord {
                id: row.get(0)?,
                module: row.get(1)?,
                from_generation: row
                    .get::<_, Option<i64>>(2)?
                    .map(|value| u64::try_from(value.max(0)).unwrap_or(u64::MAX)),
                to_generation: u64::try_from(row.get::<_, i64>(3)?.max(0)).unwrap_or(u64::MAX),
                version: row.get(4)?,
                package_sha256: row.get(5)?,
                outcome,
                reason: row.get(7)?,
                created_at: row.get(8)?,
            })
        })?;
        let mut records = Vec::new();
        for row in rows {
            records.push(row?);
        }
        Ok(records)
    }

    /// The last attempt for `module`, if any.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError::Sqlite`] on a rejected statement.
    pub fn last_swap(&self, module: &str) -> Result<Option<SwapRecord>, RuntimeDbError> {
        Ok(self
            .swaps()?
            .into_iter()
            .find(|record| record.module == module))
    }

    /// Marks `(module, version)` as bad (`04 §2` row 3: "把新版本标记为"坏版本"，之后不再
    /// 自动尝试").
    ///
    /// Idempotent: a second mark keeps the first reason, because the first crash is the
    /// informative one.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError::Sqlite`] on a rejected statement.
    pub fn mark_bad_version(
        &self,
        module: &str,
        version: &str,
        reason: &str,
    ) -> Result<(), RuntimeDbError> {
        self.conn.execute(
            "INSERT INTO bad_versions (module, version, reason)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(module, version) DO NOTHING",
            params![module, version, reason],
        )?;
        Ok(())
    }

    /// Every bad version, sorted by module then version.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError::Sqlite`] on a rejected statement.
    pub fn bad_versions(&self) -> Result<Vec<BadVersion>, RuntimeDbError> {
        let mut statement = self.conn.prepare(
            "SELECT module, version, reason, marked_at FROM bad_versions ORDER BY module, version",
        )?;
        let rows = statement.query_map([], |row| {
            Ok(BadVersion {
                module: row.get(0)?,
                version: row.get(1)?,
                reason: row.get(2)?,
                marked_at: row.get(3)?,
            })
        })?;
        let mut records = Vec::new();
        for row in rows {
            records.push(row?);
        }
        Ok(records)
    }

    /// Whether `(module, version)` is marked bad.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError::Sqlite`] on a rejected statement.
    pub fn is_bad_version(&self, module: &str, version: &str) -> Result<bool, RuntimeDbError> {
        let found: Option<i64> = self
            .conn
            .query_row(
                "SELECT 1 FROM bad_versions WHERE module = ?1 AND version = ?2",
                params![module, version],
                |row| row.get(0),
            )
            .optional()?;
        Ok(found.is_some())
    }
}
