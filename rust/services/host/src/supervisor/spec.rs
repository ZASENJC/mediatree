//! What a process is started with: program, paths and environment.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use contracts::manifest::ModuleManifest;

use crate::capabilities::socket_path;
use crate::identity::RootKey;
use crate::lifecycle::Policy;

/// A module the supervisor can run.
#[derive(Debug, Clone)]
pub struct ModuleSpec {
    /// The validated manifest.
    pub manifest: ModuleManifest,
    /// Its executable.
    pub program: PathBuf,
    /// Arguments. Modules take none; tests run `sh -c …` in their place.
    pub args: Vec<String>,
    /// Variables this module needs on top of the common ones.
    pub env: Vec<(String, String)>,
    /// Whether the breaker may disable it.
    pub policy: Policy,
}

impl ModuleSpec {
    /// A module without extra variables.
    #[must_use]
    pub fn new(manifest: ModuleManifest, program: impl Into<PathBuf>, policy: Policy) -> Self {
        Self {
            manifest,
            program: program.into(),
            args: Vec::new(),
            env: Vec::new(),
            policy,
        }
    }

    /// Sets a variable for the process.
    #[must_use]
    pub fn with_env(mut self, name: &str, value: impl Into<String>) -> Self {
        self.env.push((name.to_string(), value.into()));
        self
    }

    /// Sets the arguments.
    #[must_use]
    pub fn with_args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args = args.into_iter().map(Into::into).collect();
        self
    }

    /// The module id.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.manifest.id
    }

    fn is_core(&self, id: &str) -> bool {
        self.policy == Policy::CoreService && self.id() == id
    }
}

/// The paths the host hands to its children.
#[derive(Debug, Clone)]
pub struct HostPaths {
    /// The socket directory.
    pub run_root: PathBuf,
    /// `MT_HOST_SOCKET`.
    pub host_socket: PathBuf,
    /// `MT_STORAGED_SOCKET`.
    pub storaged_socket: PathBuf,
    /// `MT_DATA_DIR`.
    pub data_dir: PathBuf,
    /// `MT_MEDIA_ROOT`.
    pub media_root: PathBuf,
    /// `MT_DB_PATH`, the library.
    pub db_path: PathBuf,
    /// `MT_RUNTIME_DB_PATH`.
    pub runtime_db_path: PathBuf,
}

impl HostPaths {
    /// The container's layout with this data directory.
    #[must_use]
    pub fn for_data_dir(data_dir: impl Into<PathBuf>) -> Self {
        let data_dir = data_dir.into();
        Self {
            run_root: PathBuf::new(),
            host_socket: PathBuf::new(),
            storaged_socket: PathBuf::new(),
            db_path: data_dir.join("browser.db"),
            runtime_db_path: data_dir.join("runtime.db"),
            media_root: PathBuf::from("/media"),
            data_dir,
        }
        .with_run_root(crate::run_dir::DEFAULT)
    }

    /// Uses `run_root` for every socket.
    #[must_use]
    pub fn with_run_root(mut self, run_root: impl Into<PathBuf>) -> Self {
        self.run_root = run_root.into();
        self.host_socket = self.run_root.join("host/internal.sock");
        self.storaged_socket = self.run_root.join("storaged/internal.sock");
        self
    }

    /// Where `module`'s `generation` listens. `storaged` keeps one address, because every
    /// other process learns it once, at start.
    #[must_use]
    pub fn socket_of(&self, module: &str, generation: u64) -> PathBuf {
        if module == "storaged" {
            self.storaged_socket.clone()
        } else {
            socket_path(&self.run_root, module, generation)
        }
    }
}

/// The command line and environment of one process.
#[derive(Clone)]
pub(super) struct SpawnPlan {
    pub(super) program: PathBuf,
    pub(super) args: Vec<String>,
    /// Set on top of the inherited environment.
    pub(super) env: Vec<(String, String)>,
    /// Inherited variables the process must not see.
    pub(super) env_remove: Vec<OsString>,
    pub(super) cwd: Option<PathBuf>,
}

impl SpawnPlan {
    /// The environment of `03 §3.1` for one generation.
    pub(super) fn new(
        spec: &ModuleSpec,
        generation: u64,
        paths: &HostPaths,
        root: &RootKey,
    ) -> Self {
        let id = spec.id();
        let mut env = vec![
            ("MT_MODULE_ID", id.to_string()),
            ("MT_GEN", generation.to_string()),
            ("MT_SOCKET", text(&paths.socket_of(id, generation))),
            ("MT_HOST_SOCKET", text(&paths.host_socket)),
            ("MT_STORAGED_SOCKET", text(&paths.storaged_socket)),
            ("MT_INTERNAL_TOKEN", root.token(id, generation)),
            ("MT_DATA_DIR", text(&paths.data_dir)),
            ("MT_MEDIA_ROOT", text(&paths.media_root)),
            ("MT_DB_PATH", text(&paths.db_path)),
            ("MT_RUNTIME_DB_PATH", text(&paths.runtime_db_path)),
            ("MT_LOG_FORMAT", "json".to_string()),
        ];
        // `storaged` verifies its callers and `gateway` signs for its targets.
        if spec.is_core("storaged") || spec.is_core("gateway") {
            env.push(("MT_INTERNAL_ROOT", root.to_hex().to_string()));
        }
        if spec.is_core("gateway") {
            env.extend(gateway_settings(std::env::vars_os()));
        }
        Self {
            program: spec.program.clone(),
            args: spec.args.clone(),
            env: env
                .into_iter()
                .map(|(key, value)| (key.to_string(), value))
                .chain(spec.env.iter().cloned())
                .collect(),
            env_remove: withheld_variables(id, std::env::vars_os().map(|(key, _)| key)),
            cwd: spec.program.parent().map(Path::to_path_buf),
        }
    }
}

fn text(path: &Path) -> String {
    path.display().to_string()
}

/// The variables only the gateway reads, under the exact names it looks for: the host
/// accepts them in any case, as Python did.
fn gateway_settings(
    inherited: impl Iterator<Item = (OsString, OsString)>,
) -> Vec<(&'static str, String)> {
    inherited
        .filter_map(|(name, value)| {
            let name = name.to_str()?.to_ascii_uppercase();
            let canonical = ["AUTH_USER", "AUTH_PASS", "TRUSTED_PROXIES"]
                .into_iter()
                .find(|canonical| *canonical == name)?;
            Some((canonical, value.into_string().ok()?))
        })
        .collect()
}

/// The names among `inherited` that `module` must not see.
///
/// The account variables belong to the gateway, and the TMDB keys are served through
/// `/internal/config` to modules whose manifest allows it.
fn withheld_variables(module: &str, inherited: impl Iterator<Item = OsString>) -> Vec<OsString> {
    inherited
        .filter(
            |name| match name.to_string_lossy().to_ascii_uppercase().as_str() {
                "MT_INTERNAL_ROOT" | "TMDB_API_KEY" | "TMDB_ACCESS_TOKEN" => true,
                "AUTH_USER" | "AUTH_PASS" | "AUTH_PASSWORD_HASH" => module != "gateway",
                _ => false,
            },
        )
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::application::tests::spec;

    #[test]
    fn spawn_plan_sets_the_contract_environment() {
        let manifest = spec("catalog", &[], &[]).manifest;
        let program = "/opt/mediatree/bin/mod-catalog";
        let spec = ModuleSpec::new(manifest, program, Policy::Supervised);
        let paths = HostPaths::for_data_dir("/srv/data");
        let root = RootKey::from_bytes([1; 32]);
        let plan = SpawnPlan::new(&spec, 4, &paths, &root);
        let env: BTreeMap<&str, &str> = plan
            .env
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect();
        assert_eq!(env["MT_MODULE_ID"], "catalog");
        assert_eq!(env["MT_GEN"], "4");
        assert_eq!(env["MT_SOCKET"], "/run/mediatree/catalog/4.sock");
        assert_eq!(env["MT_HOST_SOCKET"], "/run/mediatree/host/internal.sock");
        assert_eq!(
            env["MT_STORAGED_SOCKET"],
            "/run/mediatree/storaged/internal.sock"
        );
        assert_eq!(env["MT_INTERNAL_TOKEN"], root.token("catalog", 4));
        assert!(!env.contains_key("MT_INTERNAL_ROOT"));
        assert_eq!(env["MT_DATA_DIR"], "/srv/data");
        assert_eq!(env["MT_MEDIA_ROOT"], "/media");
        assert_eq!(env["MT_DB_PATH"], "/srv/data/browser.db");
        assert_eq!(env["MT_RUNTIME_DB_PATH"], "/srv/data/runtime.db");
        assert_eq!(env["MT_LOG_FORMAT"], "json");
        assert_eq!(plan.cwd.as_deref(), Some(Path::new("/opt/mediatree/bin")));
    }

    #[test]
    fn only_storaged_and_gateway_receive_the_root_key() {
        let root = RootKey::from_bytes([1; 32]);
        let paths = HostPaths::for_data_dir("/srv/data");
        let plan = |id: &str, policy| {
            let mut manifest = spec("catalog", &[], &[]).manifest;
            manifest.id = id.to_string();
            SpawnPlan::new(
                &ModuleSpec::new(manifest, "/bin/x", policy),
                1,
                &paths,
                &root,
            )
        };
        let root_of = |plan: SpawnPlan| {
            plan.env
                .into_iter()
                .find(|(key, _)| key == "MT_INTERNAL_ROOT")
                .map(|(_, value)| value)
        };
        for id in ["storaged", "gateway"] {
            let handed = root_of(plan(id, Policy::CoreService));
            assert_eq!(handed.as_deref(), Some(root.to_hex()));
            // A third-party package cannot get it by taking the name.
            assert_eq!(root_of(plan(id, Policy::Supervised)), None);
        }
        assert_eq!(root_of(plan("plugin-runner", Policy::CoreService)), None);
        assert_eq!(root_of(plan("catalog", Policy::Supervised)), None);
    }

    #[test]
    fn secrets_in_the_host_environment_are_withheld_from_modules() {
        let inherited = [
            "PATH",
            "auth_pass",
            "AUTH_USER",
            "TMDB_API_KEY",
            "MT_INTERNAL_ROOT",
        ];
        let names = |module: &str| -> Vec<String> {
            withheld_variables(module, inherited.iter().map(OsString::from))
                .iter()
                .map(|name| name.to_string_lossy().to_string())
                .collect()
        };
        assert_eq!(names("gateway"), ["TMDB_API_KEY", "MT_INTERNAL_ROOT"]);
        assert_eq!(
            names("catalog"),
            ["auth_pass", "AUTH_USER", "TMDB_API_KEY", "MT_INTERNAL_ROOT"]
        );
    }

    #[test]
    fn the_gateway_finds_its_settings_whatever_their_case() {
        let inherited = [
            ("auth_user", "admin"),
            ("Trusted_Proxies", "10.0.0.1"),
            ("PATH", "x"),
        ];
        let inherited = inherited.map(|(name, value)| (name.into(), value.into()));
        assert_eq!(
            gateway_settings(inherited.into_iter()),
            [
                ("AUTH_USER", "admin".to_string()),
                ("TRUSTED_PROXIES", "10.0.0.1".to_string())
            ]
        );
    }
}
