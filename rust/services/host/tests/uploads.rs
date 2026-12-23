//! Uploaded plugins and the real `mt-plugin-runner`.
//!
//! Ignored by default because both have to be built first: `cargo build -p plugin-runner
//! --bins`, and `cargo build --release --target wasm32-wasip2` in
//! `plugins/examples/hello-scraper`. Then `cargo test -p host --test uploads -- --ignored`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use host::application::Application;
use host::events::EventLog;
use host::plugins::{PluginError, PluginStatus, Plugins};
use host::{HostPaths, Registry, RootKey, RuntimeDb, Supervisor};

const HELLO: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../plugins/examples/hello-scraper/plugin.json"
);

struct Uploads {
    plugins: Plugins,
    built: PathBuf,
    dir: tempfile::TempDir,
}

impl Uploads {
    fn new() -> Self {
        let dir = tempfile::tempdir_in("/tmp").expect("tempdir");
        let built = Path::new(env!("CARGO_BIN_EXE_mt-host"));
        let bin = dir.path().join("app/bin");
        std::fs::create_dir_all(&bin).expect("mkdir");
        std::fs::copy(
            built.with_file_name("mt-plugin-runner"),
            bin.join("mt-plugin-runner"),
        )
        .expect("build plugin-runner first");
        let run = dir.path().join("run");
        let paths = HostPaths::for_data_dir(dir.path()).with_run_root(&run);
        let runtime = RuntimeDb::open(dir.path()).expect("runtime.db");
        let plugins = Plugins::new(
            Application::new(dir.path().join("app")),
            &dir.path().join("data"),
            true,
            Supervisor::new(paths, RootKey::from_bytes([1; 32])),
            Arc::new(Mutex::new(Registry::new(run))),
            EventLog::new(Arc::new(Mutex::new(runtime))),
        );
        let target = built.ancestors().nth(2).expect("target directory");
        Self {
            plugins,
            built: target.join("wasm32-wasip2/release/hello_scraper.wasm"),
            dir,
        }
    }

    async fn upload(&self, component: &[u8]) -> Result<PluginStatus, PluginError> {
        let staged = self.dir.path().join("data/plugins/.staging/upload");
        std::fs::create_dir_all(&staged).expect("mkdir");
        std::fs::copy(HELLO, staged.join("plugin.json")).expect("plugin.json");
        std::fs::write(staged.join("hello_scraper.wasm"), component).expect("component");
        self.plugins.install("hello", "upload").await
    }
}

/// A component whose single function has `length` instructions, which the compiler needs
/// far more memory for than the file has bytes.
fn oversized(length: u32) -> Vec<u8> {
    fn number(mut value: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        while value >= 0x80 {
            bytes.push(value.to_le_bytes()[0] | 0x80);
            value >>= 7;
        }
        bytes.push(value.to_le_bytes()[0]);
        bytes
    }
    fn section(id: u8, content: &[u8]) -> Vec<u8> {
        let size = number(u32::try_from(content.len()).expect("size"));
        [&[id], size.as_slice(), content].concat()
    }
    // One function without locals: local.get 0, then i32.clz over and over, then end.
    let clz = vec![0x67; length as usize];
    let body = [&[0, 0x20, 0][..], &clz, &[0x0b]].concat();
    let size = number(u32::try_from(body.len()).expect("size"));
    let code = [&[1], size.as_slice(), &body].concat();
    let module = [
        b"\0asm\x01\0\0\0".to_vec(),
        section(1, &[1, 0x60, 1, 0x7f, 1, 0x7f]),
        section(3, &[1, 0]),
        section(10, &code),
    ]
    .concat();
    [b"\0asm\x0d\0\x01\0".to_vec(), section(1, &module)].concat()
}

#[tokio::test]
#[ignore = "needs mt-plugin-runner and hello-scraper"]
async fn a_working_plugin_is_installed_and_others_are_refused() {
    let uploads = Uploads::new();
    let hello = std::fs::read(&uploads.built).expect("build hello-scraper first");
    let status = uploads.upload(&hello).await.expect("install");
    assert!(!status.enabled);

    let refused = uploads.upload(b"not a component").await;
    println!("garbage: {refused:?}");
    assert!(matches!(refused, Err(PluginError::Invalid(_))));

    let started = Instant::now();
    let refused = uploads.upload(&oversized(2 * 1024 * 1024)).await;
    println!("oversized, after {:?}: {refused:?}", started.elapsed());
    assert!(matches!(refused, Err(PluginError::Invalid(_))));
    assert!(started.elapsed() < Duration::from_secs(65));
    assert_eq!(uploads.plugins.list().await[0].versions, status.versions);
}
