//! `metadata.plugins.*`: every write of `scraper_plugins.py`.

use mt_store::pyjson::Value as PyValue;
use mt_store::queries::ScraperAvailability;
use rusqlite::Transaction;
use serde_json::json;
use storage_api::args::{
    PluginManifest, PluginRecordError, PluginSetEnabled, PluginSyncBuiltin, PluginUpsert,
};
use storage_api::{ErrorCode, StoragedError};

use super::{optional, run, Context, Outcome};
use crate::error::query_error;

/// `metadata.plugins.upsert`. A row already marked deleted stays deleted, as in Python.
pub fn upsert(tx: &Transaction<'_>, args: &PluginUpsert) -> Result<Outcome, StoragedError> {
    let manifest = &args.manifest;
    let rows = run(
        tx,
        "INSERT INTO scraper_plugins (\
           name, version, label, description, supported_media_types, \
           entrypoint, class_name, installed_path, enabled, builtin, error) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 0, ?) \
         ON CONFLICT(name) DO UPDATE SET \
           version=excluded.version, label=excluded.label, description=excluded.description, \
           supported_media_types=excluded.supported_media_types, \
           entrypoint=excluded.entrypoint, class_name=excluded.class_name, \
           installed_path=excluded.installed_path, enabled=excluded.enabled, \
           builtin=0, error=excluded.error, updated_at=datetime('now')",
        rusqlite::params![
            manifest.name,
            manifest.version,
            manifest.label,
            manifest.description,
            media_types(manifest),
            manifest.entrypoint,
            manifest.class_name,
            args.installed_path,
            args.enabled,
            args.error,
        ],
    )?;
    Ok(Outcome::new(json!({ "name": manifest.name }), rows))
}

fn media_types(manifest: &PluginManifest) -> String {
    let types = manifest.supported_media_types.iter();
    mt_store::py_json_dumps_ascii(&PyValue::array(
        types.map(|kind| PyValue::from(kind.as_str())),
    ))
}

/// `metadata.plugins.sync_builtin`: adds missing rows and refreshes changed ones, never
/// touching the enabled and deleted flags the user set.
pub fn sync_builtin(
    tx: &Transaction<'_>,
    args: &PluginSyncBuiltin,
    ctx: Context<'_>,
) -> Result<Outcome, StoragedError> {
    let mut changed = 0;
    if ctx.builtin_scrapers {
        for manifest in &args.manifests {
            changed += sync_one(tx, manifest)?;
        }
    }
    Ok(Outcome::new(json!({ "changed": changed }), changed))
}

fn sync_one(tx: &Transaction<'_>, manifest: &PluginManifest) -> Result<u64, StoragedError> {
    let installed_path = format!("builtin/{}", manifest.name);
    let types = media_types(manifest);
    let values = [
        manifest.version.as_str(),
        manifest.label.as_str(),
        manifest.description.as_str(),
        types.as_str(),
        manifest.entrypoint.as_str(),
        manifest.class_name.as_str(),
        installed_path.as_str(),
        manifest.name.as_str(),
    ];
    let exists: Option<i64> = optional(tx.query_row(
        "SELECT 1 FROM scraper_plugins WHERE name=?",
        [&manifest.name],
        |row| row.get(0),
    ))?;
    if exists.is_none() {
        return run(
            tx,
            "INSERT INTO scraper_plugins (\
               version, label, description, supported_media_types, \
               entrypoint, class_name, installed_path, name, enabled, builtin, deleted, error) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, 1, 1, 0, '')",
            values,
        );
    }
    run(
        tx,
        "UPDATE scraper_plugins SET version=?1, label=?2, description=?3, \
           supported_media_types=?4, entrypoint=?5, class_name=?6, installed_path=?7, \
           updated_at=datetime('now') \
         WHERE name=?8 AND builtin=1 AND NOT (\
           COALESCE(version,'')=?1 AND COALESCE(label,'')=?2 AND COALESCE(description,'')=?3 \
           AND COALESCE(supported_media_types,'')=?4 AND COALESCE(entrypoint,'')=?5 \
           AND COALESCE(class_name,'')=?6 AND COALESCE(installed_path,'')=?7)",
        values,
    )
}

/// `metadata.plugins.set_enabled`. The caller has already loaded an uploaded plugin
/// successfully before enabling it.
pub fn set_enabled(
    tx: &Transaction<'_>,
    args: &PluginSetEnabled,
) -> Result<Outcome, StoragedError> {
    let updated = run(
        tx,
        "UPDATE scraper_plugins \
         SET enabled=?1, error=CASE WHEN ?1 THEN '' ELSE COALESCE(error, '') END, \
             updated_at=datetime('now') \
         WHERE name=?2 AND COALESCE(deleted, 0)=0",
        rusqlite::params![args.enabled, args.name],
    )?;
    if updated == 0 {
        return Err(plugin_not_found());
    }
    Ok(Outcome::updated(updated))
}

/// `metadata.plugins.record_error`.
pub fn record_error(
    tx: &Transaction<'_>,
    args: &PluginRecordError,
) -> Result<Outcome, StoragedError> {
    let updated = run(
        tx,
        "UPDATE scraper_plugins SET error=?, updated_at=datetime('now') WHERE name=?",
        [&args.error, &args.name],
    )?;
    Ok(Outcome::updated(updated))
}

/// `metadata.plugins.delete`: hides a built-in and moves its libraries to the default
/// scraper, or removes an uploaded plugin no library uses. The caller deletes the files.
pub fn delete(
    tx: &Transaction<'_>,
    name: &str,
    ctx: Context<'_>,
) -> Result<Outcome, StoragedError> {
    let row: Option<(Option<String>, Option<i64>)> = optional(tx.query_row(
        "SELECT installed_path, builtin FROM scraper_plugins \
         WHERE name=? AND COALESCE(deleted, 0)=0",
        [name],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ))?;
    let Some((installed_path, builtin)) = row else {
        return Err(plugin_not_found());
    };
    if builtin.unwrap_or(0) != 0 {
        let fallback = ScraperAvailability::load(tx, ctx.builtin_scrapers)
            .map_err(query_error)?
            .default_excluding(Some(name));
        run(
            tx,
            "UPDATE scraper_plugins SET enabled=0, deleted=1, updated_at=datetime('now') \
             WHERE name=?",
            [name],
        )?;
        let libraries = run(
            tx,
            "UPDATE library_settings SET scraper=? WHERE scraper=?",
            [fallback.as_str(), name],
        )?;
        return Ok(Outcome::new(
            json!({ "builtin": true, "fallback": fallback, "libraries": libraries }),
            1,
        ));
    }
    let used: Option<i64> = optional(tx.query_row(
        "SELECT 1 FROM library_settings WHERE scraper=? LIMIT 1",
        [name],
        |row| row.get(0),
    ))?;
    if used.is_some() {
        return Err(StoragedError::new(
            ErrorCode::Conflict,
            "Plugin is used by a library",
        ));
    }
    run(tx, "DELETE FROM scraper_plugins WHERE name=?", [name])?;
    Ok(Outcome::new(
        json!({ "builtin": false, "installed_path": installed_path }),
        1,
    ))
}

fn plugin_not_found() -> StoragedError {
    StoragedError::new(ErrorCode::NotFound, "Plugin not found")
}
