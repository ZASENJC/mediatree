use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use crate::{one_line, Manifest, PluginRunner, RunnerConfig, Source, SystemClock};

/// A plugin's files, and how to run it.
#[derive(Debug, Clone, Default)]
pub struct Installed {
    /// Its `plugin.json`.
    pub manifest: PathBuf,
    /// The component, instead of the manifest's `entry`.
    pub wasm: Option<PathBuf>,
    /// Replaces the manifest's `id`.
    pub id: Option<String>,
    /// Shipped with the application.
    pub builtin: bool,
    /// Without it nothing is cached.
    pub cache_dir: Option<PathBuf>,
}

impl Installed {
    /// # Errors
    ///
    /// A user-facing reason.
    pub async fn load(self) -> Result<PluginRunner, String> {
        let (mut manifest, wasm) = Manifest::open(&self.manifest, self.wasm.as_deref())
            .map_err(|error| error.to_string())?;
        if let Some(id) = self.id {
            manifest.set_id(id).map_err(|error| error.to_string())?;
        }
        let config = RunnerConfig {
            manifest,
            wasm,
            source: if self.builtin {
                Source::Builtin
            } else {
                Source::ThirdParty
            },
            cache_dir: self.cache_dir,
            transport: mt_net::transport_from_env().map_err(|error| error.to_string())?,
            clock: Arc::new(SystemClock),
        };
        let runner = PluginRunner::load(config).await;
        runner.map_err(|error| error.to_string())
    }

    /// Loads the plugin and prints its description, or on stderr one line with the reason
    /// why it cannot be used. The host reads that line.
    pub async fn check(self) -> ExitCode {
        let loaded = self.load().await;
        let described = loaded.and_then(|runner| {
            serde_json::to_string(&runner.describe()).map_err(|error| error.to_string())
        });
        match described {
            Ok(description) => {
                println!("{description}");
                ExitCode::SUCCESS
            }
            Err(reason) => refuse(&reason),
        }
    }
}

/// Says why the program ends.
pub fn refuse(reason: &str) -> ExitCode {
    eprintln!("plugin-runner: {}", one_line(reason));
    ExitCode::FAILURE
}
