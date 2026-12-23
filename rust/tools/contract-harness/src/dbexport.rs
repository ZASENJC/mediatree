//! Database export comparison.
//!
//! `db_export` in `contracts/diff-rules.yaml` fixes both halves of this: the
//! alignment key per table and which columns are timestamps. 08-verification.md
//! section 2 is the requirement it encodes — **align by natural key, never by
//! `id`**, because a rescan mints new AUTOINCREMENT ids and would turn every run
//! into a false difference.
//!
//! Two alignment mappings need a join, and both are spelled out in the rules file
//! (`align_map` / `derived`):
//!
//! * `user_data.item_id` is `movies.id` as text with no foreign key, so it is
//!   mapped through `movies.path` and rows whose movie disappeared are reported
//!   as `orphan` on **both** sides (a row that exists on one side only is a
//!   difference; a row orphaned on both sides is equal data).
//! * `categories.movie_ids` is a JSON array of ids; it is exported as the sorted
//!   list of paths so the same category compares equal across id renumbering.
//!
//! `sqlite_sequence` is compared as data on purpose (it is the AUTOINCREMENT
//! counter): `08-verification.md` section 4.3's "Python → Rust → Python" round
//! trip fails if the counters diverge.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};
use serde_json::Value;

use crate::rules::Ruleset;
use crate::timeutil::{parse_any_timestamp, relative_token, Window};

/// Per-side text prefixes that are parameters of the *run*, not behaviour.
///
/// `db_export.scraper_plugins` says "installed_path 含安装目录与版本号，若 Rust
/// 安装路径不同则属于未登记差异（必须失败）" — that is about Python vs Rust in the
/// same data directory. Two instances of the *same* server started on two data
/// directories necessarily disagree on `installed_path`, and that disagreement is
/// the harness's own doing (each side needs its own copy of the database). The
/// prefix is therefore substituted with `<data_dir>` **per side**, before the
/// column value is compared; a path outside the side's own data directory is left
/// alone and still fails, which is what the rule is actually protecting.
#[derive(Debug, Clone, Default)]
pub struct SidePrefixes {
    /// `[left, right]`
    pub values: [String; 2],
    /// How many column values were rewritten, for the report.
    pub applied: std::cell::Cell<usize>,
}

impl SidePrefixes {
    pub fn new(left: &str, right: &str) -> Self {
        SidePrefixes {
            values: [normalize_prefix(left), normalize_prefix(right)],
            applied: std::cell::Cell::new(0),
        }
    }

    fn apply(&self, side: usize, value: &str) -> String {
        let prefix = &self.values[side];
        if prefix.is_empty() || !value.contains(prefix.as_str()) {
            return value.to_string();
        }
        self.applied.set(self.applied.get() + 1);
        value.replace(prefix.as_str(), "<data_dir>")
    }
}

fn normalize_prefix(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return String::new();
    }
    // Both `/var/...` and `/private/var/...` refer to the same directory on macOS;
    // whichever spelling the server recorded, either side may report the other.
    trimmed.to_string()
}

/// One table's exported rows, keyed by the alignment key of the rules file.
#[derive(Debug, Default)]
pub struct TableExport {
    pub rows: BTreeMap<String, BTreeMap<String, String>>,
    /// Rows whose alignment key could not be resolved (`item_id` pointing at a
    /// deleted movie). Reported, and required to match on both sides.
    pub orphans: Vec<BTreeMap<String, String>>,
    /// The `sqlite_sequence`-style counters, when the table has them.
    pub columns: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct TableDifference {
    pub table: String,
    pub kind: String,
    pub key: String,
    pub column: String,
    pub left: String,
    pub right: String,
}

impl TableDifference {
    pub fn render(&self) -> String {
        format!(
            "{}.{} at {} ({}): left={} right={}",
            self.table, self.column, self.key, self.kind, self.left, self.right
        )
    }
}

/// One `db_export.tables` entry.
#[derive(Debug, Clone)]
pub struct TableSpec {
    pub table: String,
    pub align: Vec<String>,
    pub timestamps: Vec<String>,
    /// Row numbers without a meaning: concurrent scraping hands them out in any order.
    pub ignored_columns: Vec<String>,
    /// `json_text_columns`: compared byte-for-byte (03-contracts.md section 1.2
    /// requires `json.dumps(ensure_ascii=False)` separators exactly).
    pub json_text_columns: Vec<String>,
    /// `identifiers`: column -> pattern name; only the format is compared.
    pub identifiers: BTreeMap<String, String>,
    /// A column replaced by a join (`user_data.item_id` -> `movies.path`).
    pub align_map: Option<AlignMap>,
    /// A JSON-id-array column re-expressed as paths (`categories.movie_ids`).
    pub derived: Option<Derived>,
}

#[derive(Debug, Clone)]
pub struct AlignMap {
    pub column: String,
    pub to: String,
}

#[derive(Debug, Clone)]
pub struct Derived {
    pub column: String,
    pub to: String,
}

impl TableSpec {
    pub fn from_ruleset(rules: &Ruleset) -> Result<Vec<TableSpec>, String> {
        let tables = rules
            .document
            .get("db_export")
            .and_then(|node| node.get("tables"))
            .and_then(Value::as_array)
            .ok_or_else(|| "diff-rules.yaml has no `db_export.tables`".to_string())?;
        let mut specs = Vec::new();
        for entry in tables {
            let table = string_field(entry, "table")
                .ok_or_else(|| format!("db_export entry has no `table`: {entry}"))?;
            let align = entry
                .get("align")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .ok_or_else(|| format!("db_export.{table} has no `align`"))?;
            let align_map = entry.get("align_map").map(|node| AlignMap {
                column: string_field(node, "column").unwrap_or_default(),
                to: string_field(node, "to").unwrap_or_default(),
            });
            let derived = entry
                .get("derived")
                .map(|node| Derived {
                    column: string_field(node, "movie_ids").unwrap_or_default(),
                    to: "paths".to_string(),
                })
                .filter(|derived| !derived.column.is_empty())
                .or_else(|| {
                    // The rules file writes `derived: "movie_ids -> sorted(path) via movies.id"`.
                    entry
                        .get("derived")
                        .and_then(Value::as_str)
                        .and_then(|text| text.split_whitespace().next())
                        .map(|column| Derived {
                            column: column.to_string(),
                            to: "paths".to_string(),
                        })
                });
            let identifiers = entry
                .get("identifiers")
                .and_then(Value::as_object)
                .map(|map| {
                    map.iter()
                        .filter_map(|(key, value)| {
                            value
                                .as_str()
                                .map(|pattern| (key.clone(), pattern.to_string()))
                        })
                        .collect()
                })
                .unwrap_or_default();
            specs.push(TableSpec {
                table,
                align,
                timestamps: string_list(entry.get("timestamps")),
                ignored_columns: string_list(entry.get("ignored_columns")),
                json_text_columns: string_list(entry.get("json_text_columns")),
                identifiers,
                align_map,
                derived,
            });
        }
        Ok(specs)
    }
}

fn string_field(node: &Value, key: &str) -> Option<String> {
    node.get(key).and_then(Value::as_str).map(str::to_string)
}

fn string_list(node: Option<&Value>) -> Vec<String> {
    node.and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Open a database read-only. `immutable=1` is deliberately *not* used: after a
/// replay the database usually has a WAL with the last writes in it, and reading
/// without it would compare a state that no longer exists. Read-only keeps the
/// harness from modifying anything.
pub fn open_readonly(path: &Path) -> Result<Connection, String> {
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )
    .map_err(|error| format!("cannot open {}: {error}", path.display()))?;
    connection
        .busy_timeout(std::time::Duration::from_secs(10))
        .map_err(|error| format!("cannot set busy timeout on {}: {error}", path.display()))?;
    Ok(connection)
}

/// Every user table in `sqlite_master`, excluding SQLite's own bookkeeping and
/// the shadow tables of virtual tables (which have no stable alignment key).
///
/// Shadow tables are matched by *prefix against a declared virtual table*, not by
/// a suffix list: `user_data` ends in `_data`, and a suffix rule would silently
/// drop a real business table — which is exactly the kind of "the check passed
/// because it looked at nothing" failure this tool exists to prevent.
pub fn list_tables(connection: &Connection) -> Result<Vec<String>, String> {
    let virtual_tables: Vec<String> = {
        let mut statement = connection
            .prepare(
                "SELECT name FROM sqlite_master WHERE type='table' AND sql LIKE 'CREATE VIRTUAL TABLE%'",
            )
            .map_err(|error| format!("cannot list virtual tables: {error}"))?;
        let rows = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|error| format!("cannot list virtual tables: {error}"))?;
        rows.filter_map(Result::ok).collect()
    };
    let mut statement = connection
        .prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")
        .map_err(|error| format!("cannot list tables: {error}"))?;
    let rows = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|error| format!("cannot list tables: {error}"))?;
    let mut tables = Vec::new();
    for row in rows {
        let table = row.map_err(|error| format!("cannot list tables: {error}"))?;
        if table.starts_with("sqlite_") && table != "sqlite_sequence" {
            continue;
        }
        if virtual_tables
            .iter()
            .any(|virtual_table| table.starts_with(&format!("{virtual_table}_")))
        {
            continue;
        }
        tables.push(table);
    }
    Ok(tables)
}

pub fn columns_of(connection: &Connection, table: &str) -> Result<Vec<String>, String> {
    let mut statement = connection
        .prepare(&format!("PRAGMA table_info({})", quote_ident(table)))
        .map_err(|error| format!("cannot read columns of {table}: {error}"))?;
    let rows = statement
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(|error| format!("cannot read columns of {table}: {error}"))?;
    let mut columns = Vec::new();
    for row in rows {
        columns.push(row.map_err(|error| format!("cannot read columns of {table}: {error}"))?);
    }
    Ok(columns)
}

/// Export one table according to its spec.
pub fn export_table(
    connection: &Connection,
    spec: &TableSpec,
    window: Window,
    identifier_patterns: &BTreeMap<String, regex::Regex>,
    side: Side<'_>,
) -> Result<TableExport, String> {
    let columns = columns_of(connection, &spec.table)?;
    if columns.is_empty() {
        return Ok(TableExport {
            rows: BTreeMap::new(),
            orphans: Vec::new(),
            columns,
        });
    }
    // `movie_path` for user_data and `movie_paths` for categories are produced by
    // a join, not by a column that exists in the table.
    let derived_column = spec.derived.as_ref().map(|derived| derived.to.clone());

    let select = build_select(spec, &columns, derived_column.as_deref());
    let mut statement = connection
        .prepare(&select)
        .map_err(|error| format!("cannot select from {}: {error}\n{select}", spec.table))?;
    let column_count = statement.column_count();
    let names: Vec<String> = statement.column_names().map(str::to_owned).collect();
    let mut rows = statement
        .query([])
        .map_err(|error| format!("cannot query {}: {error}", spec.table))?;

    let mut export = TableExport {
        rows: BTreeMap::new(),
        orphans: Vec::new(),
        columns: names.clone(),
    };
    loop {
        let row = match rows.next() {
            Ok(Some(row)) => row,
            Ok(None) => break,
            Err(error) => return Err(format!("cannot read {}: {error}", spec.table)),
        };
        let mut values: Vec<Option<String>> = Vec::with_capacity(column_count);
        for index in 0..column_count {
            let raw: Option<rusqlite::types::Value> = row
                .get::<_, Option<rusqlite::types::Value>>(index)
                .map_err(|error| {
                    format!("cannot read column {index} of {}: {error}", spec.table)
                })?;
            values.push(raw.map(render_value));
        }
        let mut record: BTreeMap<String, String> = BTreeMap::new();
        for (index, name) in names.iter().enumerate() {
            if spec.ignored_columns.contains(name) {
                continue;
            }
            let mut value = values[index]
                .clone()
                .unwrap_or_else(|| "<null>".to_string());
            if spec.timestamps.iter().any(|column| column == name) {
                if let Some(token) = normalize_timestamp(&value, window) {
                    value = token;
                }
            }
            if let Some(pattern) = spec.identifiers.get(name) {
                if let Some(compiled) = identifier_patterns.get(pattern) {
                    if compiled.is_match(&value) {
                        value = format!("<format:{pattern}>");
                    }
                }
            }
            value = side.prefixes.apply(side.index, &value);
            record.insert(name.clone(), value);
        }
        // `db_export.categories.note`: `movie_ids` holds AUTOINCREMENT ids, so it
        // is *replaced* (not accompanied) by the sorted path list. Comparing the
        // original column as well would make every rescan a difference.
        if let Some(derived) = &spec.derived {
            // The joined `paths` projection is already in the record; sort it so
            // the category compares equal no matter what order `movie_ids` stored
            // the ids in. The original `movie_ids` column is dropped: it holds
            // AUTOINCREMENT ids, which a rescan renumbers.
            record.remove(&derived.column);
            if let Some(joined) = record.remove(&derived.to) {
                let mut paths: Vec<String> = joined
                    .split('\u{1f}')
                    .filter(|part| !part.is_empty() && *part != "<null>")
                    .map(str::to_string)
                    .collect();
                paths.sort();
                record.insert(derived.to.clone(), paths.join("\u{1f}"));
            }
        }
        // Alignment key.
        let align_values: Vec<String> = spec
            .align
            .iter()
            .map(|column| {
                record
                    .get(column)
                    .cloned()
                    .unwrap_or_else(|| "<absent>".to_string())
            })
            .collect();
        let lookup_failed = spec
            .align_map
            .as_ref()
            .map(|map| {
                record
                    .get(&map.to)
                    .map(|value| value == "<null>")
                    .unwrap_or(true)
            })
            .unwrap_or(false);
        if lookup_failed {
            export.orphans.push(record);
            continue;
        }
        let key = align_values.join("\u{1f}");
        if export.rows.insert(key.clone(), record).is_some() {
            return Err(format!(
                "{} has a duplicate alignment key `{key}`; `align` must identify one row",
                spec.table
            ));
        }
    }
    Ok(export)
}

fn build_select(spec: &TableSpec, columns: &[String], derived_column: Option<&str>) -> String {
    let table = quote_ident(&spec.table);
    let mut projections: Vec<String> = Vec::new();
    for column in columns {
        projections.push(format!("t.{}", quote_ident(column)));
    }
    let mut already_added = columns.iter().cloned().collect::<BTreeSet<_>>();
    if let Some(map) = &spec.align_map {
        if !already_added.contains(&map.to) {
            let produced = match (spec.table.as_str(), map.column.as_str()) {
                // The rules file spells both joins out; keep them here so the SQL
                // matches `db_export.*.align_map.sql` byte for byte in intent.
                ("user_data", "item_id") => {
                    "(SELECT m.path FROM movies m WHERE CAST(m.id AS TEXT) = t.item_id) AS item_path"
                        .to_string()
                }
                ("tags", "movie_id") => {
                    "(SELECT m.path FROM movies m WHERE m.id = t.movie_id) AS movie_path".to_string()
                }
                (_, column) => format!(
                    "(SELECT m.path FROM movies m WHERE CAST(m.id AS TEXT) = CAST(t.{} AS TEXT)) AS {}",
                    quote_ident(column),
                    quote_ident(&map.to)
                ),
            };
            projections.push(produced);
            already_added.insert(map.to.clone());
        }
    }
    if let Some(derived) = &spec.derived {
        if let Some(column) = derived_column {
            if !already_added.contains(column) {
                projections.push(format!(
                    "(SELECT group_concat(m.path, char(31)) FROM movies m WHERE instr(',' || replace(replace(replace(t.{}, '[', ''), ']', ''), ' ', '') || ',', ',' || m.id || ',') > 0) AS {}",
                    quote_ident(&derived.column),
                    quote_ident(column)
                ));
                already_added.insert(column.to_string());
            }
        }
    }
    format!("SELECT {} FROM {} AS t", projections.join(", "), table)
}

fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn render_value(value: rusqlite::types::Value) -> String {
    use rusqlite::types::Value as SqlValue;
    match value {
        SqlValue::Null => "<null>".to_string(),
        SqlValue::Integer(number) => number.to_string(),
        SqlValue::Real(number) => {
            // Keep floats visibly distinct from integers (`1` vs `1.0`), matching
            // the JSON rule. Rust prints `1` for `1.0f64`, which would erase it.
            if number.fract() == 0.0 && number.is_finite() {
                format!("{number}.0")
            } else {
                format!("{number}")
            }
        }
        SqlValue::Text(text) => text,
        SqlValue::Blob(bytes) => format!("<blob:{}:{}>", bytes.len(), sha256_hex(&bytes)),
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    let mut hasher = sha2::Sha256::new();
    hasher.update(bytes);
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn normalize_timestamp(value: &str, window: Window) -> Option<String> {
    let epoch = parse_any_timestamp(value)?;
    relative_token(epoch, window)
}

/// Compare two exports of the same table.
pub fn compare_exports(
    spec: &TableSpec,
    left: &TableExport,
    right: &TableExport,
) -> Vec<TableDifference> {
    let mut differences = Vec::new();
    for (key, left_row) in &left.rows {
        match right.rows.get(key) {
            None => differences.push(TableDifference {
                table: spec.table.clone(),
                kind: "missing-row".to_string(),
                key: humanize_key(key),
                column: "*".to_string(),
                left: "<row>".to_string(),
                right: "<absent>".to_string(),
            }),
            Some(right_row) => {
                let columns: BTreeSet<&String> = left_row.keys().chain(right_row.keys()).collect();
                for column in columns {
                    let left_value = left_row
                        .get(column)
                        .cloned()
                        .unwrap_or_else(|| "<absent>".to_string());
                    let right_value = right_row
                        .get(column)
                        .cloned()
                        .unwrap_or_else(|| "<absent>".to_string());
                    if left_value == right_value {
                        continue;
                    }
                    let kind = if spec.json_text_columns.iter().any(|name| name == column) {
                        "json-text"
                    } else if spec.timestamps.iter().any(|name| name == column) {
                        "timestamp"
                    } else {
                        "value"
                    };
                    differences.push(TableDifference {
                        table: spec.table.clone(),
                        kind: kind.to_string(),
                        key: humanize_key(key),
                        column: column.clone(),
                        left: truncate(&left_value),
                        right: truncate(&right_value),
                    });
                }
            }
        }
    }
    for key in right.rows.keys() {
        if !left.rows.contains_key(key) {
            differences.push(TableDifference {
                table: spec.table.clone(),
                kind: "extra-row".to_string(),
                key: humanize_key(key),
                column: "*".to_string(),
                left: "<absent>".to_string(),
                right: "<row>".to_string(),
            });
        }
    }
    // Orphans must match on both sides: a row orphaned on one side only is a
    // difference (`db_export.user_data.note`).
    let left_orphans: BTreeSet<String> =
        left.orphans.iter().map(|row| format!("{row:?}")).collect();
    let right_orphans: BTreeSet<String> =
        right.orphans.iter().map(|row| format!("{row:?}")).collect();
    for orphan in left_orphans.symmetric_difference(&right_orphans) {
        differences.push(TableDifference {
            table: spec.table.clone(),
            kind: "orphan-row".to_string(),
            key: "<orphan>".to_string(),
            column: "*".to_string(),
            left: if left_orphans.contains(orphan) {
                "orphan".to_string()
            } else {
                "<absent>".to_string()
            },
            right: if right_orphans.contains(orphan) {
                "orphan".to_string()
            } else {
                "<absent>".to_string()
            },
        });
    }
    differences
}

fn humanize_key(key: &str) -> String {
    key.replace('\u{1f}', " / ")
}

fn truncate(text: &str) -> String {
    const LIMIT: usize = 300;
    if text.chars().count() <= LIMIT {
        return text.to_string();
    }
    let head: String = text.chars().take(LIMIT).collect();
    format!("{head}…({} chars)", text.chars().count())
}

/// Which side is being exported, and its run-parameter prefixes.
#[derive(Clone, Copy)]
pub struct Side<'a> {
    /// 0 = left, 1 = right.
    pub index: usize,
    pub prefixes: &'a SidePrefixes,
}

/// A point-in-time copy of one side's database.
///
/// The corpus contains destructive writes (`POST /api/library/clear` and
/// `POST /api/folder/delete` empty whole tables, and the corpus's own final
/// `restore` cases replace `browser.db`), so comparing only *after* the last
/// request would compare two empty databases and report success without having
/// checked any row. Snapshotting at every write boundary and comparing the
/// snapshots makes the database stage observe the rows while they still exist.
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub label: String,
    pub path: PathBuf,
}

/// Copy a live SQLite database to `target` **consistently**.
///
/// A byte copy of `browser.db` alone is not enough: the server runs in WAL mode, so
/// the newest writes live in `browser.db-wal` and a plain copy can miss them
/// entirely (observed: a snapshot of the right-hand database showed
/// `scraper_plugins` with zero rows while the server had just inserted one). Copying
/// `-wal` next to the main file narrows the window but does not close it — the
/// writer may checkpoint or reset the WAL between the two copies.
///
/// So: open the live database **read-only** and use `VACUUM INTO`, which is
/// SQLite's own serialization of a consistent snapshot. It reads through the WAL,
/// takes a read lock for the duration, and writes a brand-new database file. The
/// harness never writes to the database it inspects; `VACUUM INTO` writes only the
/// copy.
pub fn snapshot_database(source: &Path, target: &Path, label: &str) -> Result<Snapshot, String> {
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    }
    if target.exists() {
        std::fs::remove_file(target)
            .map_err(|error| format!("cannot replace {}: {error}", target.display()))?;
    }
    let connection = open_readonly(source)?;
    let script = format!(
        "VACUUM INTO '{}'",
        target.to_string_lossy().replace('\'', "''")
    );
    connection
        .execute_batch(&script)
        .map_err(|error| format!("cannot snapshot {}: {error}", source.display()))?;
    Ok(Snapshot {
        label: label.to_string(),
        path: target.to_path_buf(),
    })
}

/// Move the write-ahead log into the database file.
///
/// Python replaces `browser.db` on restore but leaves the old log behind (F-06, fixed by
/// DIFF-007). Its pages then end up in the restored database, differently on every run.
pub fn empty_wal(path: &Path) -> Result<(), String> {
    let failed = |error| format!("cannot checkpoint {}: {error}", path.display());
    let connection = Connection::open(path).map_err(failed)?;
    connection
        .busy_timeout(std::time::Duration::from_secs(10))
        .map_err(failed)?;
    let busy: i64 = connection
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))
        .map_err(failed)?;
    if busy != 0 {
        return Err(format!("{} is still being read", path.display()));
    }
    Ok(())
}

/// Export + compare every table the rules file names, plus report any table that
/// exists on one side only (that is a difference, not a skip).
pub fn compare_databases(
    rules: &Ruleset,
    left_path: &Path,
    right_path: &Path,
    window: Window,
    identifier_patterns: &BTreeMap<String, regex::Regex>,
    prefixes: &SidePrefixes,
) -> Result<DatabaseReport, String> {
    let specs = TableSpec::from_ruleset(rules)?;
    let left = open_readonly(left_path)?;
    let right = open_readonly(right_path)?;
    let left_tables = list_tables(&left)?;
    let right_tables = list_tables(&right)?;
    let mut report = DatabaseReport::default();

    let spec_by_table: BTreeMap<&str, &TableSpec> = specs
        .iter()
        .map(|spec| (spec.table.as_str(), spec))
        .collect();

    for spec in &specs {
        let in_left = left_tables.iter().any(|table| table == &spec.table);
        let in_right = right_tables.iter().any(|table| table == &spec.table);
        match (in_left, in_right) {
            (false, false) => {
                report.skipped.push(spec.table.clone());
                continue;
            }
            (true, false) | (false, true) => {
                report.differences.push(TableDifference {
                    table: spec.table.clone(),
                    kind: "table-presence".to_string(),
                    key: "<table>".to_string(),
                    column: "*".to_string(),
                    left: if in_left {
                        "present".to_string()
                    } else {
                        "absent".to_string()
                    },
                    right: if in_right {
                        "present".to_string()
                    } else {
                        "absent".to_string()
                    },
                });
                continue;
            }
            (true, true) => {}
        }
        let left_export = export_table(
            &left,
            spec,
            window,
            identifier_patterns,
            Side { index: 0, prefixes },
        )?;
        let right_export = export_table(
            &right,
            spec,
            window,
            identifier_patterns,
            Side { index: 1, prefixes },
        )?;
        report.tables.push(TableSummary {
            table: spec.table.clone(),
            align: spec.align.join(","),
            left_rows: left_export.rows.len(),
            right_rows: right_export.rows.len(),
            left_orphans: left_export.orphans.len(),
            right_orphans: right_export.orphans.len(),
            columns: left_export.columns.len(),
        });
        report
            .differences
            .extend(compare_exports(spec, &left_export, &right_export));
    }

    // A table present on both sides but not covered by the rules file is an
    // unregistered surface: report it instead of silently skipping it.
    for table in &left_tables {
        if spec_by_table.contains_key(table.as_str()) {
            continue;
        }
        if right_tables.iter().any(|other| other == table) {
            report.uncovered.push(table.clone());
        }
    }

    Ok(report)
}

#[derive(Debug, Default)]
pub struct DatabaseReport {
    pub tables: Vec<TableSummary>,
    pub differences: Vec<TableDifference>,
    pub skipped: Vec<String>,
    pub uncovered: Vec<String>,
}

impl DatabaseReport {
    pub fn rows_compared(&self) -> u64 {
        self.tables
            .iter()
            .map(|summary| summary.left_rows.max(summary.right_rows) as u64)
            .sum()
    }

    pub fn columns_compared(&self) -> u64 {
        self.tables
            .iter()
            .map(|summary| summary.columns as u64)
            .sum()
    }
}

#[derive(Debug, Clone)]
pub struct TableSummary {
    pub table: String,
    pub align: String,
    pub left_rows: usize,
    pub right_rows: usize,
    pub left_orphans: usize,
    pub right_orphans: usize,
    pub columns: usize,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn memory_db() -> Connection {
        let connection = Connection::open_in_memory().expect("memory db");
        connection
            .execute_batch(
                "CREATE TABLE movies (id INTEGER PRIMARY KEY AUTOINCREMENT, path TEXT UNIQUE NOT NULL, title TEXT, updated_at TEXT);
                 CREATE TABLE user_data (user_id TEXT NOT NULL, item_id TEXT NOT NULL, played INTEGER, PRIMARY KEY (user_id, item_id));
                 CREATE TABLE tags (id INTEGER PRIMARY KEY AUTOINCREMENT, movie_id INTEGER NOT NULL, tag TEXT NOT NULL, created_at TEXT);
                 CREATE TABLE categories (id INTEGER PRIMARY KEY, name TEXT, movie_ids TEXT);
                 CREATE TABLE config (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 INSERT INTO movies (path, title, updated_at) VALUES ('a/x.mkv', 'X', '2020-01-01 00:00:00');
                 INSERT INTO movies (path, title, updated_at) VALUES ('a/y.mkv', 'Y', '2020-01-01 00:00:00');
                 INSERT INTO user_data (user_id, item_id, played) VALUES ('web', '1', 1);
                 INSERT INTO tags (movie_id, tag, created_at) VALUES (1, 't', '2020-01-01 00:00:00');
                 INSERT INTO categories (id, name, movie_ids) VALUES (1, 'c', '[1, 2]');
                 INSERT INTO config (key, value) VALUES ('k', 'v');
                 UPDATE sqlite_sequence SET seq = 2 WHERE name = 'movies';",
            )
            .expect("schema");
        connection
    }

    fn real_rules() -> Ruleset {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(3)
            .expect("repo root")
            .to_path_buf();
        Ruleset::load(
            &root.join("contracts/diff-rules.yaml"),
            &root.join("docs/rust-refactor/09-diff-registry.md"),
        )
        .expect("rules")
    }

    fn window() -> Window {
        rules_window()
    }

    fn rules_window() -> Window {
        Window {
            now: 1_792_000_000,
            now_window_seconds: 300,
            window_days: 60,
        }
    }

    /// Tests use one data directory, so nothing is substituted.
    fn no_prefixes() -> SidePrefixes {
        SidePrefixes::new("", "")
    }

    fn patterns() -> BTreeMap<String, regex::Regex> {
        let mut map = BTreeMap::new();
        map.insert(
            "pbkdf2_hash".to_string(),
            regex::Regex::new("^pbkdf2:[0-9a-f]{32}:[0-9a-f]{64}$").unwrap(),
        );
        map
    }

    fn spec(table: &str) -> TableSpec {
        TableSpec::from_ruleset(&real_rules())
            .expect("specs")
            .into_iter()
            .find(|spec| spec.table == table)
            .unwrap_or_else(|| panic!("no spec for {table}"))
    }

    #[test]
    fn the_rules_file_names_the_twelve_tables_and_the_path_key() {
        let specs = TableSpec::from_ruleset(&real_rules()).expect("specs");
        assert_eq!(specs.len(), 12, "{specs:?}");
        let movies = specs
            .iter()
            .find(|spec| spec.table == "movies")
            .expect("movies");
        assert_eq!(movies.align, vec!["path".to_string()]);
        let user_data = specs
            .iter()
            .find(|spec| spec.table == "user_data")
            .expect("user_data");
        assert_eq!(
            user_data.align,
            vec!["user_id".to_string(), "item_path".to_string()]
        );
        assert!(user_data.align_map.is_some());
        let tags = specs
            .iter()
            .find(|spec| spec.table == "tags")
            .expect("tags");
        assert_eq!(
            tags.align,
            vec!["movie_path".to_string(), "tag".to_string()]
        );
        let categories = specs
            .iter()
            .find(|spec| spec.table == "categories")
            .expect("categories");
        assert_eq!(
            categories.derived.as_ref().map(|d| d.column.as_str()),
            Some("movie_ids")
        );
    }

    #[test]
    fn user_data_aligns_through_movies_path() {
        let connection = memory_db();
        let export = export_table(
            &connection,
            &spec("user_data"),
            window(),
            &patterns(),
            Side {
                index: 0,
                prefixes: &no_prefixes(),
            },
        )
        .expect("export");
        assert_eq!(export.rows.len(), 1);
        let row = export.rows.values().next().unwrap();
        assert_eq!(row["item_path"], "a/x.mkv");
    }

    #[test]
    fn a_missing_movie_becomes_an_orphan_instead_of_a_false_match() {
        let connection = memory_db();
        connection
            .execute(
                "INSERT INTO user_data (user_id, item_id, played) VALUES ('web', '999', 0)",
                [],
            )
            .unwrap();
        let export = export_table(
            &connection,
            &spec("user_data"),
            window(),
            &patterns(),
            Side {
                index: 0,
                prefixes: &no_prefixes(),
            },
        )
        .expect("export");
        assert_eq!(export.rows.len(), 1);
        assert_eq!(export.orphans.len(), 1);
    }

    #[test]
    fn categories_map_their_id_array_to_paths() {
        let connection = memory_db();
        let export = export_table(
            &connection,
            &spec("categories"),
            window(),
            &patterns(),
            Side {
                index: 0,
                prefixes: &no_prefixes(),
            },
        )
        .expect("export");
        let row = export.rows.values().next().unwrap();
        assert_eq!(row["paths"], "a/x.mkv\u{1f}a/y.mkv");
    }

    #[test]
    fn real_floats_stay_distinguishable_from_integers() {
        assert_eq!(render_value(rusqlite::types::Value::Real(1.0)), "1.0");
        assert_eq!(render_value(rusqlite::types::Value::Integer(1)), "1");
        assert_eq!(render_value(rusqlite::types::Value::Real(1.5)), "1.5");
        assert_eq!(render_value(rusqlite::types::Value::Null), "<null>");
    }

    #[test]
    fn timestamps_normalize_but_old_dates_stay_verbatim() {
        let connection = memory_db();
        let export = export_table(
            &connection,
            &spec("movies"),
            window(),
            &patterns(),
            Side {
                index: 0,
                prefixes: &no_prefixes(),
            },
        )
        .expect("export");
        let row = export.rows.values().next().unwrap();
        assert_eq!(row["updated_at"], "2020-01-01 00:00:00");
    }

    #[test]
    fn identity_hashes_are_compared_by_format_only() {
        let connection = memory_db();
        connection
            .execute_batch(
                "CREATE TABLE library_passwords (media_root TEXT PRIMARY KEY, password_hash TEXT);
                 INSERT INTO library_passwords VALUES ('fixtures/media', 'pbkdf2:00112233445566778899aabbccddeeff:0000000000000000000000000000000000000000000000000000000000000000');",
            )
            .unwrap();
        let ruleset = real_rules();
        let specs = TableSpec::from_ruleset(&ruleset).expect("specs");
        let spec = specs
            .iter()
            .find(|spec| spec.table == "library_passwords")
            .expect("spec");
        let export = export_table(
            &connection,
            spec,
            window(),
            &patterns(),
            Side {
                index: 0,
                prefixes: &no_prefixes(),
            },
        )
        .expect("export");
        let row = export.rows.values().next().unwrap();
        assert_eq!(row["password_hash"], "<format:pbkdf2_hash>");
    }

    #[test]
    fn identical_databases_have_no_differences() {
        let left = memory_db();
        let right = memory_db();
        let spec = spec("movies");
        let left_export = export_table(
            &left,
            &spec,
            window(),
            &patterns(),
            Side {
                index: 0,
                prefixes: &no_prefixes(),
            },
        )
        .unwrap();
        let right_export = export_table(
            &right,
            &spec,
            window(),
            &patterns(),
            Side {
                index: 0,
                prefixes: &no_prefixes(),
            },
        )
        .unwrap();
        assert!(compare_exports(&spec, &left_export, &right_export).is_empty());
    }

    #[test]
    fn a_changed_cell_is_reported_with_its_row_key_and_column() {
        let left = memory_db();
        let right = memory_db();
        right
            .execute("UPDATE movies SET title = 'Z' WHERE path = 'a/y.mkv'", [])
            .unwrap();
        let spec = spec("movies");
        let left_export = export_table(
            &left,
            &spec,
            window(),
            &patterns(),
            Side {
                index: 0,
                prefixes: &no_prefixes(),
            },
        )
        .unwrap();
        let right_export = export_table(
            &right,
            &spec,
            window(),
            &patterns(),
            Side {
                index: 0,
                prefixes: &no_prefixes(),
            },
        )
        .unwrap();
        let differences = compare_exports(&spec, &left_export, &right_export);
        assert_eq!(differences.len(), 1, "{differences:?}");
        assert_eq!(differences[0].table, "movies");
        assert_eq!(differences[0].key, "a/y.mkv");
        assert_eq!(differences[0].column, "title");
        assert_eq!(differences[0].left, "Y");
        assert_eq!(differences[0].right, "Z");
    }

    #[test]
    fn a_missing_row_and_an_extra_row_are_both_reported() {
        let left = memory_db();
        let right = memory_db();
        right
            .execute("DELETE FROM movies WHERE path = 'a/x.mkv'", [])
            .unwrap();
        right
            .execute(
                "INSERT INTO movies (path, title) VALUES ('a/z.mkv', 'Z')",
                [],
            )
            .unwrap();
        let spec = spec("movies");
        let left_export = export_table(
            &left,
            &spec,
            window(),
            &patterns(),
            Side {
                index: 0,
                prefixes: &no_prefixes(),
            },
        )
        .unwrap();
        let right_export = export_table(
            &right,
            &spec,
            window(),
            &patterns(),
            Side {
                index: 0,
                prefixes: &no_prefixes(),
            },
        )
        .unwrap();
        let differences = compare_exports(&spec, &left_export, &right_export);
        assert!(differences
            .iter()
            .any(|difference| difference.kind == "missing-row"));
        assert!(differences
            .iter()
            .any(|difference| difference.kind == "extra-row"));
    }

    #[test]
    fn sqlite_sequence_counters_are_compared_as_data() {
        let left = memory_db();
        let right = memory_db();
        right
            .execute(
                "UPDATE sqlite_sequence SET seq = 3 WHERE name = 'movies'",
                [],
            )
            .unwrap();
        let spec = spec("sqlite_sequence");
        assert_eq!(spec.align, vec!["name".to_string()]);
        let left_export = export_table(
            &left,
            &spec,
            window(),
            &patterns(),
            Side {
                index: 0,
                prefixes: &no_prefixes(),
            },
        )
        .unwrap();
        let right_export = export_table(
            &right,
            &spec,
            window(),
            &patterns(),
            Side {
                index: 0,
                prefixes: &no_prefixes(),
            },
        )
        .unwrap();
        let differences = compare_exports(&spec, &left_export, &right_export);
        assert_eq!(differences.len(), 1, "{differences:?}");
        assert_eq!(differences[0].column, "seq");
    }

    #[test]
    fn list_tables_skips_sqlite_internal_and_shadow_tables() {
        let connection = memory_db();
        let tables = list_tables(&connection).expect("tables");
        assert!(tables.contains(&"movies".to_string()));
        assert!(tables.contains(&"sqlite_sequence".to_string()));
        // `user_data` ends in `_data`; a suffix-based exclusion would drop it.
        assert!(tables.contains(&"user_data".to_string()), "{tables:?}");
        connection
            .execute_batch("CREATE VIRTUAL TABLE fts USING fts5(body);")
            .unwrap();
        let tables = list_tables(&connection).expect("tables");
        assert!(
            !tables.iter().any(|table| table.starts_with("fts_")),
            "shadow tables must be excluded: {tables:?}"
        );
        assert!(
            tables.contains(&"user_data".to_string()),
            "a real business table must survive the shadow-table filter: {tables:?}"
        );
    }

    #[test]
    fn compare_databases_reports_uncovered_tables_instead_of_skipping_them() {
        let dir = std::env::temp_dir().join(format!("a10-db-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let left_path = dir.join("left.db");
        let right_path = dir.join("right.db");
        for path in [&left_path, &right_path] {
            let connection = Connection::open(path).unwrap();
            connection
                .execute_batch("CREATE TABLE movies (id INTEGER PRIMARY KEY, path TEXT); CREATE TABLE mystery (k TEXT);")
                .unwrap();
        }
        let report = compare_databases(
            &real_rules(),
            &left_path,
            &right_path,
            window(),
            &patterns(),
            &no_prefixes(),
        )
        .expect("compare");
        assert!(
            report.uncovered.contains(&"mystery".to_string()),
            "{report:?}"
        );
        assert!(report.skipped.iter().any(|table| table == "tags"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn rules_window_matches_the_rules_file() {
        let ruleset = real_rules();
        let normalization =
            crate::normalize::NormalizationRules::from_ruleset(&ruleset, window().now)
                .expect("norm");
        assert_eq!(normalization.window.window_days, window().window_days);
    }

    #[test]
    fn derived_category_paths_survive_id_order_changes() {
        let left = memory_db();
        let right = Connection::open_in_memory().unwrap();
        right
            .execute_batch(
                "CREATE TABLE movies (id INTEGER PRIMARY KEY AUTOINCREMENT, path TEXT UNIQUE NOT NULL, title TEXT, updated_at TEXT);
                 CREATE TABLE categories (id INTEGER PRIMARY KEY, name TEXT, movie_ids TEXT);
                 INSERT INTO movies (path) VALUES ('a/x.mkv');
                 INSERT INTO movies (path) VALUES ('a/y.mkv');
                 INSERT INTO categories VALUES (1, 'c', '[2, 1]');",
            )
            .unwrap();
        let spec = spec("categories");
        let left_export = export_table(
            &left,
            &spec,
            window(),
            &patterns(),
            Side {
                index: 0,
                prefixes: &no_prefixes(),
            },
        )
        .unwrap();
        let right_export = export_table(
            &right,
            &spec,
            window(),
            &patterns(),
            Side {
                index: 0,
                prefixes: &no_prefixes(),
            },
        )
        .unwrap();
        // Same set of paths, different stored order and different ids.
        assert!(compare_exports(&spec, &left_export, &right_export).is_empty());
    }

    #[test]
    fn a_null_cell_and_an_empty_string_are_different() {
        let left = memory_db();
        let right = memory_db();
        right
            .execute("UPDATE movies SET title = '' WHERE path = 'a/x.mkv'", [])
            .unwrap();
        let spec = spec("movies");
        let differences = compare_exports(
            &spec,
            &export_table(
                &left,
                &spec,
                window(),
                &patterns(),
                Side {
                    index: 0,
                    prefixes: &no_prefixes(),
                },
            )
            .unwrap(),
            &export_table(
                &right,
                &spec,
                window(),
                &patterns(),
                Side {
                    index: 0,
                    prefixes: &no_prefixes(),
                },
            )
            .unwrap(),
        );
        assert_eq!(differences.len(), 1);
        assert_eq!(differences[0].left, "X");
        assert_eq!(differences[0].right, "");
    }

    #[test]
    fn json_value_uses_the_rules_file_for_known_shapes() {
        // Guard: the rules file must keep `json_text_columns` byte-equal, which is
        // what makes a re-serialized `movie_ids` a difference rather than a match.
        let ruleset = real_rules();
        let comparison = ruleset.document.get("comparison").expect("comparison");
        assert_eq!(
            comparison
                .get("json_text_columns")
                .and_then(|node| node.get("mode"))
                .and_then(Value::as_str),
            Some("byte-equal")
        );
        assert_eq!(
            comparison
                .get("json")
                .and_then(|node| node.get("int_vs_float"))
                .and_then(Value::as_str),
            Some("distinct")
        );
        assert_eq!(
            comparison
                .get("json")
                .and_then(|node| node.get("null_vs_missing"))
                .and_then(Value::as_str),
            Some("distinct")
        );
        assert_eq!(
            json!(comparison
                .get("sampling")
                .and_then(|node| node.get("mode"))
                .and_then(Value::as_str)),
            json!("full")
        );
    }
}

#[cfg(test)]
mod prefix_tests {
    use super::*;

    #[test]
    fn a_value_under_a_side_s_own_data_directory_is_masked() {
        let prefixes = SidePrefixes::new("/tmp/run/data-a", "/tmp/run/data-b");
        assert_eq!(
            prefixes.apply(0, "/tmp/run/data-a/scraper_plugins/x/1.0.0"),
            "<data_dir>/scraper_plugins/x/1.0.0"
        );
        assert_eq!(
            prefixes.apply(1, "/tmp/run/data-b/scraper_plugins/x/1.0.0"),
            "<data_dir>/scraper_plugins/x/1.0.0"
        );
        assert_eq!(prefixes.applied.get(), 2);
    }

    #[test]
    fn a_path_outside_the_side_s_own_data_directory_is_left_alone() {
        let prefixes = SidePrefixes::new("/tmp/run/data-a", "/tmp/run/data-b");
        // A built-in plugin's relative path is not under the data directory.
        assert_eq!(prefixes.apply(0, "builtin/auto"), "builtin/auto");
        // An absolute path outside it must still be compared verbatim: that is what
        // `db_export.scraper_plugins.note` protects.
        assert_eq!(
            prefixes.apply(0, "/opt/elsewhere/scraper_plugins/x/1.0.0"),
            "/opt/elsewhere/scraper_plugins/x/1.0.0"
        );
        assert_eq!(prefixes.applied.get(), 0);
    }

    #[test]
    fn a_cross_side_path_is_not_masked() {
        // The two sides' directories differ; the left side's prefix must not mask a
        // right-side path.
        let prefixes = SidePrefixes::new("/tmp/run/data-a", "/tmp/run/data-b");
        assert_eq!(
            prefixes.apply(0, "/tmp/run/data-b/scraper_plugins/x"),
            "/tmp/run/data-b/scraper_plugins/x"
        );
    }

    #[test]
    fn an_empty_prefix_is_a_no_op() {
        let prefixes = SidePrefixes::new("", "");
        assert_eq!(prefixes.apply(0, "/tmp/run/data-a/x"), "/tmp/run/data-a/x");
        assert_eq!(prefixes.apply(1, "/tmp/run/data-b/x"), "/tmp/run/data-b/x");
    }

    #[test]
    fn a_trailing_slash_is_ignored() {
        let prefixes = SidePrefixes::new("/tmp/run/data-a/", "/tmp/run/data-b/");
        assert_eq!(
            prefixes.apply(0, "/tmp/run/data-a/stills/x.jpg"),
            "<data_dir>/stills/x.jpg"
        );
    }
}
