//! Which categories a movie is in. A category stores its movies as a JSON list of ids, so
//! this reads all lists once per command.

use std::collections::HashSet;

use mt_store::{parse_json, py_json_dumps_ascii, Value as PyValue};
use rusqlite::{Connection, Transaction};
use serde_json::{json, Value as Json};
use storage_api::StoragedError;

use super::removed::{insert, read_rows};
use super::{optional, run};
use crate::removed::Columns;

pub(super) struct Memberships {
    categories: Vec<Category>,
    /// The highest id this database has ever given to a category.
    last_id: i64,
}

struct Category {
    id: i64,
    /// `id`, `name` and `created_at`.
    row: Columns,
    members: Vec<PyValue>,
    ids: HashSet<i64>,
    is_changed: bool,
}

impl Memberships {
    /// A category whose list is damaged is left alone.
    pub(super) fn read(conn: &Connection) -> Result<Self, StoragedError> {
        let sql = "SELECT id, name, created_at, movie_ids FROM categories ORDER BY id";
        let rows = read_rows(conn, sql, [])?.into_iter();
        let categories = rows.filter_map(|mut row| {
            let members = row.shift_remove("movie_ids");
            let members = members.as_ref().and_then(Json::as_str).map(parse_json);
            let (Some(Ok(PyValue::Array(members))), Some(id)) = (members, row["id"].as_i64())
            else {
                return None;
            };
            Some(Category {
                id,
                row,
                ids: members.iter().filter_map(member_id).collect(),
                members,
                is_changed: false,
            })
        });
        let last_id = "SELECT seq FROM sqlite_sequence WHERE name='categories'";
        Ok(Self {
            categories: categories.collect(),
            last_id: optional(conn.query_row(last_id, [], |row| row.get(0)))?.unwrap_or(0),
        })
    }

    pub(super) fn of(&self, movie: i64) -> Vec<Columns> {
        let own = self.categories.iter();
        let own = own.filter(|category| category.ids.contains(&movie));
        own.map(|category| category.row.clone()).collect()
    }

    /// Puts a movie into exactly the `saved` categories. `is_new_id` means that its old id is
    /// another movie's, so this is not the database it was removed from.
    pub(super) fn assign(
        &mut self,
        tx: &Transaction<'_>,
        movie: i64,
        saved: &[Columns],
        is_new_id: bool,
    ) -> Result<(), StoragedError> {
        let mut wanted = HashSet::new();
        for row in saved {
            if let Some(category) = self.find(row) {
                wanted.insert(category.id);
            } else if is_new_id || !self.was_deleted(row) {
                wanted.insert(self.create(tx, row)?);
            }
        }
        for category in &mut self.categories {
            let is_wanted = wanted.contains(&category.id);
            if is_wanted == category.ids.contains(&movie) {
                continue;
            }
            if is_wanted {
                category.ids.insert(movie);
                category.members.push(PyValue::Int(movie));
            } else {
                category.ids.remove(&movie);
                let members = &mut category.members;
                members.retain(|member| member_id(member) != Some(movie));
            }
            category.is_changed = true;
        }
        Ok(())
    }

    /// Puts a movie into the categories of another one of this database as well.
    pub(super) fn share(&mut self, from: i64, to: i64) {
        for category in &mut self.categories {
            if category.ids.contains(&from) && category.ids.insert(to) {
                category.members.push(PyValue::Int(to));
                category.is_changed = true;
            }
        }
    }

    /// The same category, renamed or not, or else the one with its name: in another database
    /// the id means something else.
    fn find(&self, row: &Columns) -> Option<&Category> {
        let has = |names: &'static [&str]| {
            move |category: &&Category| names.iter().all(|name| category.row[*name] == row[*name])
        };
        let mut categories = self.categories.iter();
        let same = categories.clone().find(has(&["id", "created_at"]));
        same.or_else(|| categories.find(has(&["name"])))
    }

    /// An id that was given out and is free belongs to a category the user has deleted.
    fn was_deleted(&self, row: &Columns) -> bool {
        let id = row["id"].as_i64().unwrap_or_default();
        id <= self.last_id && !self.categories.iter().any(|category| category.id == id)
    }

    fn create(&mut self, tx: &Transaction<'_>, row: &Columns) -> Result<i64, StoragedError> {
        let mut row = row.clone();
        row.shift_remove("id");
        let id = insert(tx, "categories", row.clone())?;
        row.insert("id".to_owned(), json!(id));
        self.last_id = self.last_id.max(id);
        self.categories.push(Category {
            id,
            row,
            members: Vec::new(),
            ids: HashSet::new(),
            is_changed: false,
        });
        Ok(id)
    }

    pub(super) fn write(self, tx: &Transaction<'_>) -> Result<(), StoragedError> {
        for category in self.categories.into_iter().filter(|own| own.is_changed) {
            let members = py_json_dumps_ascii(&PyValue::Array(category.members));
            run(
                tx,
                "UPDATE categories SET movie_ids=? WHERE id=?",
                rusqlite::params![members, category.id],
            )?;
        }
        Ok(())
    }
}

fn member_id(member: &PyValue) -> Option<i64> {
    match member {
        PyValue::Int(id) => Some(*id),
        PyValue::String(id) => id.parse().ok(),
        _ => None,
    }
}
