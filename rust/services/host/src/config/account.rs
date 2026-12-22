//! Whether an administrator exists, and whether first-run setup may be offered.

use std::path::Path;

use super::ConfigFile;

/// `auth_state` of CCR-009 §3.1. `locked` never occurs here: the host refuses to start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthState {
    /// `config.json` holds a name and a password hash.
    Configured,
    /// The account comes from the environment.
    Env,
    /// There was an administrator once; setup must stay closed.
    Lost,
    /// A brand-new instance.
    Setup,
}

impl AuthState {
    /// Decides from the configuration and from whether this data directory was ever used.
    #[must_use]
    pub fn of(config: &ConfigFile, had_admin: bool) -> Self {
        let settings = config.config();
        let has_password =
            config.environment.has_auth_pass || !settings.auth_password_hash.is_empty();
        if config.account_on_disk {
            AuthState::Configured
        } else if !settings.auth_user.is_empty() && has_password {
            AuthState::Env
        } else if had_admin {
            AuthState::Lost
        } else {
            AuthState::Setup
        }
    }

    /// The wire spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            AuthState::Configured => "configured",
            AuthState::Env => "env",
            AuthState::Lost => "lost",
            AuthState::Setup => "setup",
        }
    }
}

/// Whether `browser.db` already holds libraries or films.
///
/// A database that exists but cannot be read counts as used: reopening setup on a
/// damaged installation would hand it to the first visitor.
#[must_use]
pub fn browser_db_has_library(path: &Path) -> bool {
    use mt_store::readonly::{open_readonly, ReadGrant};
    if !path.exists() {
        return false;
    }
    let grant = ReadGrant::all_tables(["library_settings", "movies", "sqlite_master"]);
    let Ok(store) = open_readonly(path, grant) else {
        return true;
    };
    let count = |sql: &str| {
        store
            .connection()
            .query_row(sql, [], |row| row.get::<_, i64>(0))
    };
    ["library_settings", "movies"].iter().any(|table| {
        let exists = format!("SELECT COUNT(*) FROM sqlite_master WHERE name = '{table}'");
        match count(&exists) {
            Ok(0) => false,
            Ok(_) => count(&format!("SELECT EXISTS (SELECT 1 FROM {table})")) != Ok(0),
            Err(_) => true,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Environment;
    use rusqlite::Connection;

    fn variables(pairs: &[(&str, &str)]) -> Environment {
        let owned = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string()));
        Environment::from_variables(owned).expect("environment")
    }

    #[test]
    fn the_first_matching_state_wins() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.json");
        let state = |file: Option<&str>, environment: &[(&str, &str)], had_admin| {
            let _ = std::fs::remove_file(&path);
            if let Some(file) = file {
                std::fs::write(&path, file).expect("write");
            }
            let config = ConfigFile::load_with(&path, variables(environment)).expect("load");
            AuthState::of(&config, had_admin).as_str()
        };
        let account = r#"{"auth_user": "a", "auth_password_hash": "h"}"#;
        let env = [("AUTH_USER", "a"), ("AUTH_PASS", "p")];
        assert_eq!(state(Some(account), &env, true), "configured");
        assert_eq!(state(None, &env, true), "env");
        assert_eq!(state(None, &env[..1], false), "setup");
        // Python combines a persisted name with the password from the environment.
        assert_eq!(
            state(Some(r#"{"auth_user": "a"}"#), &env[1..], false),
            "env"
        );
        let emptied = r#"{"auth_user": "", "auth_password_hash": ""}"#;
        assert_eq!(state(Some(emptied), &[], true), "lost");
        assert_eq!(state(None, &[], true), "lost");
        assert_eq!(state(None, &[], false), "setup");
    }

    #[test]
    fn a_used_or_unreadable_library_database_counts_as_evidence() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("browser.db");
        assert!(!browser_db_has_library(&path), "no database yet");

        let writer = Connection::open(&path).expect("open");
        assert!(!browser_db_has_library(&path), "no tables yet");
        mt_store::migrate::migrate(&writer).expect("schema");
        assert!(!browser_db_has_library(&path), "empty tables");
        writer
            .execute_batch("INSERT INTO library_settings (media_root) VALUES ('/m')")
            .expect("insert");
        assert!(browser_db_has_library(&path));

        let broken = dir.path().join("broken.db");
        std::fs::write(&broken, vec![7u8; 8192]).expect("write");
        assert!(browser_db_has_library(&broken));
    }
}
