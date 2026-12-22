//! The `tasks` table.

use rusqlite::{params, OptionalExtension, Row, ToSql};
use serde_json::Value;

use super::{RuntimeDb, RuntimeDbError};
use crate::tasks::{Task, TaskFilter, TaskState};

pub(super) const SCHEMA: &str = r"
CREATE TABLE IF NOT EXISTS tasks (
    id                TEXT PRIMARY KEY,
    kind              TEXT NOT NULL,
    scope             TEXT NOT NULL,
    owner             TEXT NOT NULL,
    cause             TEXT NOT NULL,
    state             TEXT NOT NULL,
    cancel_requested  INTEGER NOT NULL,
    progress          TEXT,
    checkpoint        TEXT,
    payload           TEXT,
    result            TEXT,
    error             TEXT,
    created_at        TEXT NOT NULL,
    updated_at        TEXT NOT NULL,
    finished_at       TEXT
);
CREATE UNIQUE INDEX IF NOT EXISTS tasks_unfinished ON tasks (kind, scope)
    WHERE finished_at IS NULL;
";

const COLUMNS: &str = "id, kind, scope, owner, cause, state, cancel_requested, progress, \
                       checkpoint, payload, result, error, created_at, updated_at, finished_at";

impl RuntimeDb {
    /// Inserts or replaces a task.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError::Sqlite`]; a second unfinished task for the same kind and scope
    /// is one of them.
    pub fn save_task(&self, task: &Task) -> Result<(), RuntimeDbError> {
        let sql = format!(
            "INSERT INTO tasks ({COLUMNS})
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
             ON CONFLICT(id) DO UPDATE SET
                 state = excluded.state,
                 cancel_requested = excluded.cancel_requested,
                 progress = excluded.progress,
                 checkpoint = excluded.checkpoint,
                 result = excluded.result,
                 error = excluded.error,
                 updated_at = excluded.updated_at,
                 finished_at = excluded.finished_at"
        );
        let json = |value: &Value| (!value.is_null()).then(|| value.to_string());
        self.conn.prepare_cached(&sql)?.execute(params![
            task.id,
            task.kind,
            task.scope,
            task.owner,
            task.trigger,
            task.state.as_str(),
            task.cancel_requested,
            json(&task.progress),
            json(&task.checkpoint),
            json(&task.payload),
            json(&task.result),
            json(&task.error),
            task.created_at,
            task.updated_at,
            task.finished_at,
        ])?;
        Ok(())
    }

    /// One task.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError::Sqlite`] on a rejected statement.
    pub fn task(&self, id: &str) -> Result<Option<Task>, RuntimeDbError> {
        let sql = format!("SELECT {COLUMNS} FROM tasks WHERE id = ?1");
        Ok(self
            .conn
            .query_row(&sql, params![id], read_task)
            .optional()?)
    }

    /// The tasks `filter` selects, newest first.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError::Sqlite`] on a rejected statement.
    pub fn tasks(&self, filter: &TaskFilter) -> Result<Vec<Task>, RuntimeDbError> {
        let state = filter.state.map(TaskState::as_str);
        let mut sql = format!("SELECT {COLUMNS} FROM tasks WHERE 1 = 1");
        let mut values: Vec<&dyn ToSql> = Vec::new();
        for (column, value) in [
            ("kind", &filter.kind),
            ("scope", &filter.scope),
            ("owner", &filter.owner),
        ] {
            if let Some(value) = value {
                values.push(value);
                sql.push_str(&format!(" AND {column} = ?{}", values.len()));
            }
        }
        if let Some(state) = &state {
            values.push(state);
            sql.push_str(&format!(" AND state = ?{}", values.len()));
        }
        if filter.active {
            sql.push_str(" AND finished_at IS NULL");
        }
        values.push(&filter.limit);
        sql.push_str(&format!(" ORDER BY rowid DESC LIMIT ?{}", values.len()));
        let mut statement = self.conn.prepare(&sql)?;
        let rows = statement.query_map(values.as_slice(), read_task)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Forgets tasks that finished before `cutoff`, except the `keep` newest ones.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError::Sqlite`] on a rejected statement.
    pub fn prune_tasks(&self, cutoff: &str, keep: u32) -> Result<usize, RuntimeDbError> {
        Ok(self.conn.execute(
            "DELETE FROM tasks WHERE finished_at < ?1
             AND rowid NOT IN (SELECT rowid FROM tasks ORDER BY rowid DESC LIMIT ?2)",
            params![cutoff, keep],
        )?)
    }
}

fn read_task(row: &Row<'_>) -> rusqlite::Result<Task> {
    let state: String = row.get(5)?;
    // Unreadable JSON can only come from outside; the task itself must stay visible.
    let json = |index| -> rusqlite::Result<Value> {
        let text: Option<String> = row.get(index)?;
        Ok(text
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default())
    };
    Ok(Task {
        id: row.get(0)?,
        kind: row.get(1)?,
        scope: row.get(2)?,
        owner: row.get(3)?,
        trigger: row.get(4)?,
        state: TaskState::parse(&state).unwrap_or(TaskState::Failed),
        cancel_requested: row.get(6)?,
        progress: json(7)?,
        checkpoint: json(8)?,
        payload: json(9)?,
        result: json(10)?,
        error: json(11)?,
        created_at: row.get(12)?,
        updated_at: row.get(13)?,
        finished_at: row.get(14)?,
    })
}
