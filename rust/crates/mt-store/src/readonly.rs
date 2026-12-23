//! Read-only connections with a manifest-driven SQLite authorizer (ADR-006).
//!
//! `docs/rust-refactor/03-contracts.md` §4.3 is the normative text:
//!
//! > `mt-store::open_readonly(manifest)` opens the database with
//! > `SQLITE_OPEN_READ_ONLY`, sets `busy_timeout=5000` and `query_only=1`, and
//! > installs an authorizer that allows only `SQLITE_READ` (table and column
//! > declared in the manifest), `SQLITE_SELECT` and `SQLITE_FUNCTION`. Everything
//! > else is denied, and an unauthorised read must **raise**, not return an empty
//! > result.
//!
//! Three properties are load-bearing and each has a test:
//!
//! 1. **Denial is an error, not an empty set.** SQLite's authorizer makes the
//!    `prepare` of an unauthorised statement fail with
//!    `SQLITE_AUTH`/`SQLITE_AUTHORIZATION_FOR_STATEMENT_DENIED` ("access to
//!    movies.title is prohibited"). Because the check runs at prepare time there
//!    is no way for a query to degrade into "no rows".
//! 2. **The allow-list is per column, not per table.** `movies` in the manifest
//!    with only `["id", "code"]` does not let a query read `movies.title`.
//! 3. **`SELECT *` cannot be sneak-used.** SQLite reports the whole-table read as
//!    a `Read` with an **empty** column name when the statement is
//!    `SELECT count(*) FROM movies` (no column is referenced) — but for
//!    `SELECT * FROM movies` it reports one `Read` per column, so a wildcard
//!    grant in the manifest is the only way to read every column. The empty
//!    column name is granted **only** for tables the manifest mentions at all,
//!    which is what keeps `SELECT count(*) FROM secrets` denied.
//!
//! The connection is also `query_only=1`, so even a query that the authorizer
//! would let through cannot write: `query_only` rejects writes with
//! `SQLITE_READONLY` before the authorizer is even consulted. Two independent
//! locks, because the authorizer's job is "which data", `query_only`'s job is
//! "never write".

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::{Connection, OpenFlags};

/// How long SQLite waits for a lock before returning `SQLITE_BUSY`.
///
/// `database.py:80` sets the same value on the single writer connection; the
/// reader must match it or a reader can fail spuriously while a write
/// transaction commits.
pub const BUSY_TIMEOUT_MS: u32 = 5000;

/// The tables and columns a module is allowed to read.
///
/// Built from a module manifest's `storage.read` block
/// (`docs/rust-refactor/03-contracts.md` §2): a map of table name to the list of
/// columns, where `["*"]` means "every column of that table".
///
/// An empty [`ReadGrant`] denies every read — the safe default for a typo in a
/// manifest.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReadGrant {
    tables: BTreeMap<String, ColumnPolicy>,
}

/// Whether a table grant covers every column or an explicit list.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ColumnPolicy {
    /// `["*"]` — every column, including ones added by a future migration.
    All,
    /// An explicit column list.
    Columns(BTreeSet<String>),
}

impl ReadGrant {
    /// Builds a grant from `(table, columns)` pairs, the shape of a manifest's
    /// `storage.read` entry.
    ///
    /// A `["*"]` element anywhere in the column list turns the table into an
    /// all-columns grant, matching how the manifest is documented ("`*` 表示全部").
    #[must_use]
    pub fn new<I, T, C>(tables: I) -> Self
    where
        I: IntoIterator<Item = (T, C)>,
        T: Into<String>,
        C: IntoIterator<Item = String>,
    {
        let mut grant = ReadGrant::default();
        for (table, columns) in tables {
            grant.insert(table, columns);
        }
        grant
    }

    /// Adds one table to the grant, merging with an existing entry.
    pub fn insert<I, T>(&mut self, table: T, columns: I)
    where
        T: Into<String>,
        I: IntoIterator<Item = String>,
    {
        let table = table.into();
        let columns: Vec<String> = columns.into_iter().collect();
        let wants_all = columns.iter().any(|column| column == "*");
        match self.tables.get_mut(&table) {
            Some(ColumnPolicy::All) => {}
            Some(ColumnPolicy::Columns(set)) => {
                if wants_all {
                    self.tables.insert(table.clone(), ColumnPolicy::All);
                } else {
                    set.extend(columns);
                }
            }
            None => {
                let policy = if wants_all {
                    ColumnPolicy::All
                } else {
                    ColumnPolicy::Columns(columns.into_iter().collect())
                };
                self.tables.insert(table, policy);
            }
        }
    }

    /// Grants every column of every listed table.
    #[must_use]
    pub fn all_tables<I, T>(tables: I) -> Self
    where
        I: IntoIterator<Item = T>,
        T: Into<String>,
    {
        let mut grant = ReadGrant::default();
        for table in tables {
            grant.insert(table, ["*".to_owned()]);
        }
        grant
    }

    /// Whether `table` is mentioned at all (used for the whole-table `Read` that
    /// SQLite reports for `count(*)`).
    #[must_use]
    pub fn mentions_table(&self, table: &str) -> bool {
        self.tables.contains_key(table)
    }

    /// Whether reading `column` from `table` is allowed.
    ///
    /// An empty `column` is the whole-table form SQLite uses when a statement
    /// touches a table without naming a column (`SELECT count(*) FROM movies`).
    /// It is allowed only for tables the manifest mentions, whatever the column
    /// policy is — otherwise every `count(*)` would need a literal `*` grant.
    #[must_use]
    pub fn allows(&self, table: &str, column: &str) -> bool {
        let Some(policy) = self.tables.get(table) else {
            return false;
        };
        if column.is_empty() {
            return true;
        }
        match policy {
            ColumnPolicy::All => true,
            ColumnPolicy::Columns(columns) => columns.contains(column),
        }
    }

    /// The tables this grant mentions, in sorted order. Used by diagnostics and
    /// by the acceptance tests.
    #[must_use]
    pub fn tables(&self) -> Vec<&str> {
        self.tables.keys().map(String::as_str).collect()
    }
}

/// Whether SQLite says that the file itself is damaged, so that trying again cannot help.
#[must_use]
pub fn is_damaged(error: &rusqlite::Error) -> bool {
    use rusqlite::ErrorCode::{DatabaseCorrupt, NotADatabase};
    matches!(
        error.sqlite_error_code(),
        Some(DatabaseCorrupt | NotADatabase)
    )
}

/// Why a statement was rejected by the authorizer.
///
/// Kept so the error message can name the table and column instead of surfacing
/// SQLite's bare "not authorized" — a module that forgot a column in its
/// manifest needs to see which one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeniedBy {
    /// `SQLITE_READ` of a table or column outside the grant.
    Read {
        /// Table the statement tried to read.
        table: String,
        /// Column, or the empty string for a whole-table read.
        column: String,
    },
    /// Any action other than `SQLITE_READ`, `SQLITE_SELECT` and
    /// `SQLITE_FUNCTION`.
    Action {
        /// `Debug` form of the rejected [`AuthAction`] (for example `Delete`).
        action: String,
        /// Argument of the action when it names something (`Delete { table }`).
        target: Option<String>,
    },
}

impl DeniedBy {
    /// Human-readable one-liner for logs and for the `SQLITE_AUTH` error the
    /// caller sees ("read of column `movies.path` is prohibited").
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            DeniedBy::Read { table, column } if column.is_empty() => {
                format!("read of table `{table}`")
            }
            DeniedBy::Read { table, column } => format!("read of column `{table}.{column}`"),
            DeniedBy::Action { action, target } => match target {
                Some(target) => format!("statement action `{action}` on `{target}`"),
                None => format!("statement action `{action}`"),
            },
        }
    }
}

/// Errors from [`open_readonly`].
#[derive(Debug)]
pub enum OpenError {
    /// The database could not be opened, or a `PRAGMA` failed.
    Sqlite(rusqlite::Error),
    /// `PRAGMA query_only` did not read back as 1. Should be impossible; treated
    /// as an error rather than silently shipping a writable "read-only" handle.
    NotQueryOnly,
    /// The path does not exist. Checked first so the error names the path
    /// instead of SQLite's "unable to open database file".
    Missing {
        /// The path that was requested.
        path: String,
    },
}

impl std::fmt::Display for OpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OpenError::Sqlite(error) => write!(f, "read-only open failed: {error}"),
            OpenError::Missing { path } => write!(
                f,
                "read-only open failed: database file does not exist: {path}"
            ),
            OpenError::NotQueryOnly => {
                write!(
                    f,
                    "read-only open failed: PRAGMA query_only did not take effect"
                )
            }
        }
    }
}

impl std::error::Error for OpenError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            OpenError::Sqlite(error) => Some(error),
            OpenError::Missing { .. } | OpenError::NotQueryOnly => None,
        }
    }
}

impl From<rusqlite::Error> for OpenError {
    fn from(error: rusqlite::Error) -> Self {
        OpenError::Sqlite(error)
    }
}

/// A read-only connection plus the grant that guards it.
///
/// Deref-free on purpose: the authorizer references the grant, so handing out the
/// raw [`Connection`] separately would let a caller detach the guard.
pub struct ReadOnlyStore {
    conn: Connection,
    grant: ReadGrant,
    denied: std::sync::Arc<std::sync::Mutex<Vec<DeniedBy>>>,
    busy_timeout_ms: u32,
}

impl std::fmt::Debug for ReadOnlyStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReadOnlyStore")
            .field("tables", &self.grant.tables())
            .finish_non_exhaustive()
    }
}

impl ReadOnlyStore {
    /// The guarded connection. Every statement prepared through it passes the
    /// authorizer.
    #[must_use]
    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    /// The grant installed on the connection.
    #[must_use]
    pub fn grant(&self) -> &ReadGrant {
        &self.grant
    }

    /// The `busy_timeout` value the connection was opened with.
    ///
    /// Read back before the authorizer is installed and cached here, because
    /// after that a `PRAGMA` query is a denied action (which is the intended
    /// behaviour, and why this accessor exists at all).
    #[must_use]
    pub fn busy_timeout_ms(&self) -> u32 {
        self.busy_timeout_ms
    }

    /// Every denied attempt, in order.
    ///
    /// A rejected `prepare` returns `SQLITE_AUTH` to the caller; SQLite does not
    /// hand the reason back, so the authorizer records it here. This is what lets
    /// the D2 acceptance test print *which* table was refused instead of a bare
    /// "not authorized".
    #[must_use]
    pub fn denials(&self) -> Vec<DeniedBy> {
        self.denied
            .lock()
            .map(|denials| denials.clone())
            .unwrap_or_default()
    }

    /// Clears the recorded denials.
    pub fn clear_denials(&self) {
        if let Ok(mut denials) = self.denied.lock() {
            denials.clear();
        }
    }
}

/// Opens `path` read-only and installs `grant`'s authorizer.
///
/// Sets, in this order (the order matters: `query_only` must be set *before* the
/// authorizer, because changing a pragma is itself an authorizable action):
///
/// 1. `SQLITE_OPEN_READ_ONLY` + `SQLITE_OPEN_NO_MUTEX` at open time,
/// 2. `PRAGMA busy_timeout = 5000`,
/// 3. `PRAGMA query_only = 1`,
/// 4. the authorizer.
///
/// `journal_mode` is deliberately **not** set: the database is already in WAL
/// (the Python writer sets it once and it persists in the file header), and
/// `PRAGMA journal_mode = WAL` on a read-only connection fails with
/// `SQLITE_READONLY` because it can require writing the header. WAL readers get
/// snapshot isolation for free, which is exactly what §4.3 asks for.
///
/// # Errors
///
/// [`OpenError::Missing`] when the file does not exist (a read-only SQLite open
/// would otherwise *create* nothing but report a confusing `SQLITE_CANTOPEN`),
/// [`OpenError::Sqlite`] for any other failure.
pub fn open_readonly(path: &std::path::Path, grant: ReadGrant) -> Result<ReadOnlyStore, OpenError> {
    if !path.exists() {
        return Err(OpenError::Missing {
            path: path.display().to_string(),
        });
    }

    let mut conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;

    conn.pragma_update(None, "busy_timeout", BUSY_TIMEOUT_MS)?;
    conn.pragma_update(None, "query_only", "ON")?;

    // The pragmas are read back *before* the authorizer exists: afterwards,
    // `PRAGMA busy_timeout` is itself a denied action (`Pragma`), which is
    // exactly what §4.3 requires — the connection may only run SELECTs.
    let busy_timeout_ms: u32 = conn.pragma_query_value(None, "busy_timeout", |row| row.get(0))?;
    let query_only: i64 = conn.pragma_query_value(None, "query_only", |row| row.get(0))?;
    if query_only != 1 {
        return Err(OpenError::NotQueryOnly);
    }

    let denied = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = std::sync::Arc::clone(&denied);
    let guard = grant.clone();
    // `authorizer` takes a `'static` closure, so the grant is moved in by value
    // (cloned above) rather than borrowed from `grant`. `ReadGrant` is small
    // (a handful of table names) and cloned once per connection.
    conn.authorizer(Some(move |ctx: AuthContext<'_>| {
        let decision = authorize(&guard, ctx.action);
        if let Err(reason) = &decision {
            if let Ok(mut denials) = recorded.lock() {
                denials.push(reason.clone());
            }
        }
        match decision {
            Ok(()) => Authorization::Allow,
            Err(_) => Authorization::Deny,
        }
    }))?;

    Ok(ReadOnlyStore {
        conn,
        grant,
        denied,
        busy_timeout_ms,
    })
}

/// The authorizer policy, extracted so it can be unit-tested without a database.
///
/// Exactly three actions are allowed:
///
/// - `Select` (the statement is a `SELECT`),
/// - `Read` when the grant covers `table`/`column`,
/// - `Function` (scalar and aggregate functions such as `count`, `like`,
///   `datetime`).
///
/// Everything else — `Insert`, `Update`, `Delete`, `Pragma`, `Attach`,
/// `Transaction`, `CreateTable`, `Recursive` (CTEs are not needed by the
/// catalog queries and a `WITH RECURSIVE` could otherwise walk `sqlite_master`)
/// — is denied.
fn authorize(grant: &ReadGrant, action: AuthAction<'_>) -> Result<(), DeniedBy> {
    match action {
        AuthAction::Select => Ok(()),
        AuthAction::Read {
            table_name,
            column_name,
        } => {
            if grant.allows(table_name, column_name) {
                Ok(())
            } else {
                Err(DeniedBy::Read {
                    table: table_name.to_owned(),
                    column: column_name.to_owned(),
                })
            }
        }
        AuthAction::Function { .. } => Ok(()),
        other => Err(DeniedBy::Action {
            action: action_name(&other),
            target: action_target(&other),
        }),
    }
}

fn action_name(action: &AuthAction<'_>) -> String {
    match action {
        AuthAction::Unknown { code, .. } => format!("Unknown({code})"),
        other => {
            // `Debug` is `VariantName { … }`; keep only the variant name so the
            // recorded reason stays stable across rusqlite versions.
            let debug = format!("{other:?}");
            debug
                .split([' ', '{'])
                .next()
                .unwrap_or("Unknown")
                .to_owned()
        }
    }
}

fn action_target(action: &AuthAction<'_>) -> Option<String> {
    match action {
        AuthAction::Delete { table_name }
        | AuthAction::Insert { table_name }
        | AuthAction::CreateTable { table_name }
        | AuthAction::DropTable { table_name }
        | AuthAction::Analyze { table_name } => Some((*table_name).to_owned()),
        AuthAction::Update {
            table_name,
            column_name,
        } => Some(format!("{table_name}.{column_name}")),
        AuthAction::Pragma { pragma_name, .. } => Some((*pragma_name).to_owned()),
        AuthAction::Attach { filename } => Some((*filename).to_owned()),
        AuthAction::Detach { database_name } => Some((*database_name).to_owned()),
        AuthAction::AlterTable { table_name, .. } => Some((*table_name).to_owned()),
        AuthAction::Reindex { index_name } => Some((*index_name).to_owned()),
        AuthAction::CreateIndex {
            table_name: _,
            index_name: _,
        } => None,
        AuthAction::CreateTrigger {
            table_name: _,
            trigger_name: _,
        } => None,
        AuthAction::CreateTempIndex {
            table_name: _,
            index_name: _,
        } => None,
        AuthAction::CreateTempTrigger {
            table_name: _,
            trigger_name: _,
        } => None,
        AuthAction::CreateView { view_name }
        | AuthAction::DropView { view_name }
        | AuthAction::CreateTempView { view_name }
        | AuthAction::DropTempView { view_name } => Some((*view_name).to_owned()),
        AuthAction::DropTrigger { trigger_name, .. }
        | AuthAction::DropTempTrigger { trigger_name, .. } => Some((*trigger_name).to_owned()),
        AuthAction::DropIndex { index_name, .. } | AuthAction::DropTempIndex { index_name, .. } => {
            Some((*index_name).to_owned())
        }
        AuthAction::Function { function_name } => Some((*function_name).to_owned()),
        AuthAction::Transaction { operation } => Some(format!("{operation:?}")),
        AuthAction::Savepoint { savepoint_name, .. } => Some((*savepoint_name).to_owned()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grant() -> ReadGrant {
        ReadGrant::new([
            (
                "movies",
                vec!["id".to_owned(), "code".to_owned(), "title".to_owned()],
            ),
            ("tags", vec!["*".to_owned()]),
        ])
    }

    #[test]
    fn read_grant_is_per_column() {
        let grant = grant();
        assert!(grant.allows("movies", "id"));
        assert!(grant.allows("movies", "code"));
        assert!(!grant.allows("movies", "path"), "not in the column list");
        assert!(!grant.allows("user_data", "played"), "table not granted");
        assert!(!grant.allows("movies.title", "x"), "table names are exact");
    }

    #[test]
    fn star_column_grants_the_whole_table() {
        let grant = grant();
        assert!(grant.allows("tags", "created_at"));
        assert!(grant.allows("tags", "anything_added_later"));
    }

    #[test]
    fn whole_table_read_needs_only_the_table() {
        // SQLite reports `count(*)` as a Read with an empty column name.
        let grant = grant();
        assert!(grant.allows("movies", ""));
        assert!(!grant.allows("user_data", ""));
    }

    #[test]
    fn empty_grant_denies_everything() {
        let grant = ReadGrant::default();
        assert!(!grant.allows("movies", "id"));
        assert!(!grant.allows("movies", ""));
    }

    #[test]
    fn insert_merges_and_promotes_to_all() {
        let mut grant = ReadGrant::default();
        grant.insert("movies", vec!["id".to_owned()]);
        grant.insert("movies", vec!["code".to_owned()]);
        assert!(grant.allows("movies", "id"));
        assert!(grant.allows("movies", "code"));
        assert!(!grant.allows("movies", "title"));
        grant.insert("movies", vec!["*".to_owned()]);
        assert!(grant.allows("movies", "title"));
    }

    #[test]
    fn only_select_read_and_function_are_allowed() {
        let grant = grant();
        assert!(authorize(&grant, AuthAction::Select).is_ok());
        assert!(authorize(
            &grant,
            AuthAction::Read {
                table_name: "movies",
                column_name: "id"
            }
        )
        .is_ok());
        assert!(authorize(
            &grant,
            AuthAction::Function {
                function_name: "count"
            }
        )
        .is_ok());

        let denied = authorize(
            &grant,
            AuthAction::Read {
                table_name: "movies",
                column_name: "path",
            },
        )
        .expect_err("path is not granted");
        assert_eq!(
            denied,
            DeniedBy::Read {
                table: "movies".to_owned(),
                column: "path".to_owned()
            }
        );

        for action in [
            AuthAction::Delete {
                table_name: "movies",
            },
            AuthAction::Insert {
                table_name: "movies",
            },
            AuthAction::Update {
                table_name: "movies",
                column_name: "title",
            },
            AuthAction::Pragma {
                pragma_name: "query_only",
                pragma_value: Some("0"),
            },
            AuthAction::Attach {
                filename: "/tmp/other.db",
            },
            AuthAction::Recursive,
        ] {
            assert!(authorize(&grant, action).is_err(), "{action:?}");
        }
    }

    #[test]
    fn denial_describes_the_refused_target() {
        assert_eq!(
            DeniedBy::Read {
                table: "movies".to_owned(),
                column: "path".to_owned()
            }
            .describe(),
            "read of column `movies.path`"
        );
        assert_eq!(
            DeniedBy::Read {
                table: "secrets".to_owned(),
                column: String::new()
            }
            .describe(),
            "read of table `secrets`"
        );
        assert_eq!(
            DeniedBy::Action {
                action: "Delete".to_owned(),
                target: Some("movies".to_owned())
            }
            .describe(),
            "statement action `Delete` on `movies`"
        );
    }
}
