//! Resolve administrator state before binding either listener (DIFF-006, CCR-006).
use std::{env, fs, io, path::Path};

use axum::Router;
use gateway::{routing::RoutingTable, AuthConfig, Gateway, GatewayConfig};
use std::sync::Arc;
mod legacy;
pub(super) use legacy::{RevisionLease, TrustedHost};
use serde_json::Value;

#[cfg(test)]
mod legacy_tests;

const UNKNOWN: &str =
    "无法确认管理员状态，网关拒绝启动。请检查 config.json、环境预配与 host 的首装记录。";

/// Keep absence distinct from an explicitly empty string. A null or non-string is an error.
struct Saved<'a> {
    user: Option<&'a str>,
    hash: Option<&'a str>,
}

impl<'a> Saved<'a> {
    fn parse(document: &'a Value) -> Result<Self, String> {
        let object = document.as_object().ok_or(UNKNOWN)?;
        let field = |key| {
            object
                .get(key)
                .map(|v| v.as_str().ok_or(UNKNOWN))
                .transpose()
        };
        Ok(Self {
            user: field("auth_user")?,
            hash: field("auth_password_hash")?,
        })
    }

    /// Persisted identities are a pair. Never complete a partial disk identity with
    /// whichever environment credential happens to be present during this restart.
    fn configured(&self) -> Result<Option<AuthConfig>, String> {
        match (self.user, self.hash) {
            (Some(user), Some(hash)) if !user.is_empty() && usable_hash(hash) => {
                Ok(Some(AuthConfig::with_hash(user, hash)))
            }
            (Some(""), Some("")) | (None, None) => Ok(None),
            _ => Err(UNKNOWN.into()),
        }
    }

    fn explicitly_empty(&self) -> bool {
        self.user == Some("") && self.hash == Some("")
    }
}

/// Match the formats the existing mt-auth verifier can actually validate. Legacy keys
/// are compared to lowercase SHA-256 hex; PBKDF2 uses Python's bytes.fromhex rules.
fn usable_hash(hash: &str) -> bool {
    use mt_auth::{password::KEY_BYTES, pyhex::bytes_fromhex};
    if let Some((salt, key)) = hash.strip_prefix("pbkdf2:").and_then(|s| s.split_once(':')) {
        return bytes_fromhex(salt).is_some()
            && bytes_fromhex(key).is_some_and(|key| key.len() == KEY_BYTES);
    }
    hash.len() == 2 * KEY_BYTES
        && hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(super) fn environment(key: &str) -> Result<String, String> {
    match env::var(key) {
        Ok(value) => Ok(value),
        Err(env::VarError::NotPresent) => Ok(String::new()),
        Err(env::VarError::NotUnicode(_)) => Err(format!("{key} 不是有效的 UTF-8，网关拒绝启动。")),
    }
}

fn disk_document(dir: &Path) -> Result<Option<Value>, String> {
    let root = mt_fs::Root::new(dir).map_err(|_| "无法读取数据目录，网关拒绝启动。请检查挂载。")?;
    // Only an absent leaf under a reachable data root can take the env-only path. A dangling
    // symlink or a file that disappears between inspection and open is a read failure.
    match fs::symlink_metadata(root.as_path().join("config.json")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            // ENOENT could refer to a vanished ancestor. Confirm the absent leaf in
            // an open directory; a changed entry or an unreadable root is ambiguous.
            for entry in fs::read_dir(root.as_path()).map_err(|_| UNKNOWN)? {
                if entry.map_err(|_| UNKNOWN)?.file_name() == "config.json" {
                    return Err(UNKNOWN.into());
                }
            }
            return Ok(None);
        }
        Err(_) => return Err(UNKNOWN.into()),
        Ok(_) => (),
    }
    let path = root.resolve_existing("config.json").map_err(|_| UNKNOWN)?;
    if !path.as_path().is_file() {
        return Err(UNKNOWN.into());
    }
    let file =
        fs::File::open(path.as_path()).map_err(|_| "无法读取 config.json，请检查挂载与权限。")?;
    serde_json::from_reader(io::BufReader::new(file))
        .map(Some)
        .map_err(|_| "config.json 无法解析，网关拒绝启动。请检查挂载或恢复配置。".into())
}

/// An authenticated host snapshot with an explicitly unconfigured identity. The bool
/// authorizes displaying the first-run state only, never committing credentials.
fn host_pending(socket: &Path, token: &str) -> Result<bool, String> {
    let response = mt_ipc::InternalClient::from_path(socket, token)
        .map_err(|_| UNKNOWN)?
        .get("/internal/config")
        .map_err(|_| UNKNOWN)?;
    if response.status != 200 {
        return Err(UNKNOWN.into());
    }
    let snapshot: Value = serde_json::from_slice(&response.body).map_err(|_| UNKNOWN)?;
    if !Saved::parse(&snapshot["config"])?.explicitly_empty() {
        return Err("host 仍有账号记录或状态不完整，网关拒绝启动。请检查挂载或恢复配置。".into());
    }
    match snapshot.get("first_setup_pending") {
        None => Ok(false),
        Some(value) => value.as_bool().ok_or_else(|| UNKNOWN.into()),
    }
}

pub(super) enum StartupAuth {
    Regular(AuthConfig),
    Legacy(legacy::VerifiedLegacy),
}

impl StartupAuth {
    pub(super) fn configured(&self) -> bool {
        match self {
            Self::Regular(auth) => !auth.user.is_empty(),
            Self::Legacy(_) => true,
        }
    }

    pub(super) fn router(
        self,
        config: GatewayConfig,
        routes: RoutingTable,
    ) -> Result<(Router, Option<RevisionLease>), String> {
        match self {
            Self::Regular(auth) => Ok((
                gateway::build_router(Arc::new(Gateway::new(config, auth, routes))),
                None,
            )),
            Self::Legacy(proof) => {
                let lease = proof.lease.clone();
                Ok((proof.router(config, routes)?, Some(lease)))
            }
        }
    }
}

pub(super) async fn credentials(
    dir: &Path,
    host: Option<&Path>,
    token: &str,
    generation: u64,
    trusted: Option<&dyn TrustedHost>,
    environment: impl Fn(&str) -> Result<String, String>,
) -> Result<StartupAuth, String> {
    let Some(document) = disk_document(dir)? else {
        return missing_file_credentials(host, token, &environment).map(StartupAuth::Regular);
    };
    let saved = Saved::parse(&document)?;
    if let (Some(user), Some("")) = (saved.user, saved.hash) {
        if !user.is_empty() {
            let proof = legacy::verify_legacy(
                user,
                environment("AUTH_USER")?,
                environment("AUTH_PASS")?,
                &environment("AUTH_PASSWORD_HASH")?,
                generation,
                trusted,
            )
            .await?;
            return Ok(StartupAuth::Legacy(proof));
        }
    }
    if let Some(identity) = saved.configured()? {
        return Ok(StartupAuth::Regular(identity));
    }

    if saved.explicitly_empty()
        && environment("AUTH_USER")?.is_empty()
        && environment("AUTH_PASS")?.is_empty()
        && environment("AUTH_PASSWORD_HASH")?.is_empty()
        && host_pending(host.ok_or(UNKNOWN)?, token)?
    {
        return Ok(StartupAuth::Regular(AuthConfig::uninitialized()));
    }
    Err(UNKNOWN.into())
}

/// The environment-only exception in CCR-006 applies to a confirmed absent disk file.
fn missing_file_credentials(
    host: Option<&Path>,
    token: &str,
    environment: &impl Fn(&str) -> Result<String, String>,
) -> Result<AuthConfig, String> {
    let user = environment("AUTH_USER")?;
    let password = environment("AUTH_PASS")?;
    let password_hash = environment("AUTH_PASSWORD_HASH")?;
    if user.is_empty()
        || password.is_empty()
        || (!password_hash.is_empty() && !usable_hash(&password_hash))
    {
        return Err(UNKNOWN.into());
    }
    if let Some(socket) = host {
        // Check for a remembered persisted identity. The setup flag is not a login grant.
        host_pending(socket, token)?;
    }
    Ok(AuthConfig {
        user,
        password,
        password_hash,
        fallback_secret: None,
    })
}
