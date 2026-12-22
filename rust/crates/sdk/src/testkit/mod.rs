//! 模块测试用的平台替身，feature `testkit`，只在 `[dev-dependencies]` 里打开。
//!
//! [`TestWorld`] 在临时目录的 Unix socket 上起内存版 host 和 storaged。模块可以挂载在
//! 测试进程里（[`TestWorld::mount`]），也可以作为独立进程拉起（[`TestWorld::spawn`]）。
//! 出错时直接 panic，信息里带上原因。

mod app;
mod host;
mod process;
mod storaged;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;

pub use app::{Reply, TestApp};
pub use host::FakeHost;
pub use process::ModuleProcess;
pub use storaged::{FakeStoraged, RecordedCommand};

use crate::context::{ModuleContext, ModulePaths};
use crate::module::Module;
use crate::platform::Platform;
use crate::runner::Sdk;
use crate::token::InternalToken;

const PATIENCE: Duration = Duration::from_secs(10);

/// 一个模块的测试环境，丢弃时清理临时目录。
#[derive(Debug)]
pub struct TestWorld {
    module_id: String,
    host: FakeHost,
    storaged: FakeStoraged,
    args: Vec<String>,
    env: BTreeMap<String, OsString>,
    paths: ModulePaths,
    dir: tempfile::TempDir,
}

impl TestWorld {
    /// 起 host 和 storaged 的替身。`module_id` 与 `module.json` 的 `id` 相同。
    pub async fn new(module_id: &str) -> Self {
        // mt_ipc 要求 socket 目录是 0700。
        let dir = tempfile::Builder::new()
            .prefix("mt-")
            .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .tempdir()
            .expect("create a temporary directory");
        Self {
            module_id: module_id.to_owned(),
            host: FakeHost::start(dir.path()),
            storaged: FakeStoraged::start(dir.path()),
            args: Vec::new(),
            env: BTreeMap::new(),
            paths: ModulePaths::default(),
            dir,
        }
    }

    /// 给模块设置数据库、数据目录和媒体目录，进程内与独立进程都生效。
    #[must_use]
    pub fn with_paths(mut self, paths: ModulePaths) -> Self {
        self.paths = paths;
        self
    }

    /// 给独立进程追加环境变量。
    #[must_use]
    pub fn with_env(mut self, name: &str, value: impl Into<OsString>) -> Self {
        self.env.insert(name.to_owned(), value.into());
        self
    }

    /// 独立进程的命令行参数。
    #[must_use]
    pub fn with_args(mut self, args: &[&str]) -> Self {
        self.args = args.iter().map(|&arg| arg.to_owned()).collect();
        self
    }

    /// 0700 的临时目录，测试可以在里面放自己的文件。
    #[must_use]
    pub fn dir(&self) -> &Path {
        self.dir.path()
    }

    /// host 替身。
    #[must_use]
    pub fn host(&self) -> &FakeHost {
        &self.host
    }

    /// storaged 替身。
    #[must_use]
    pub fn storaged(&self) -> &FakeStoraged {
        &self.storaged
    }

    /// 第 `generation` 代的环境，等同于 host 给模块进程的环境变量。
    #[must_use]
    pub fn context(&self, generation: u64) -> ModuleContext {
        let token = token_for(&self.module_id, generation);
        ModuleContext::new(&self.module_id, generation, token)
            .with_socket(self.socket(generation))
            .with_host_socket(self.host.socket())
            .with_storaged_socket(self.storaged.socket())
            .with_paths(self.paths.clone())
    }

    /// 第 1 代的平台句柄。
    #[must_use]
    pub fn platform(&self) -> Platform {
        Platform::new(self.context(1))
    }

    /// 在测试进程内挂载第 1 代模块并等到就绪，请求不经过 socket。
    pub async fn mount<M: Module>(&self, build: impl FnOnce(Platform) -> M) -> TestApp<M> {
        self.mount_generation(1, build).await
    }

    /// 同 [`TestWorld::mount`]，指定代次。
    pub async fn mount_generation<M: Module>(
        &self,
        generation: u64,
        build: impl FnOnce(Platform) -> M,
    ) -> TestApp<M> {
        let platform = Platform::new(self.context(generation));
        let module = Arc::new(build(platform.clone()));
        let sdk = Sdk::with_platform(module, platform).expect("the module mounts");
        self.host.declare(sdk.manifest());
        TestApp::start(sdk).await
    }

    /// 把 `program` 作为第 `generation` 代的独立进程拉起。
    ///
    /// `program` 一般是 `env!("CARGO_BIN_EXE_mod-xxx")`。
    #[must_use]
    pub fn spawn(&self, program: impl AsRef<Path>, generation: u64) -> ModuleProcess {
        let context = self.context(generation);
        let mut env = self.env.clone();
        let mut set = |name: &str, value: &Path| {
            env.insert(name.to_owned(), value.as_os_str().to_owned());
        };
        set("MT_SOCKET", &self.socket(generation));
        set("MT_HOST_SOCKET", self.host.socket());
        set("MT_STORAGED_SOCKET", self.storaged.socket());
        for (name, path) in [
            ("MT_DATA_DIR", &self.paths.data_dir),
            ("MT_MEDIA_ROOT", &self.paths.media_root),
            ("MT_DB_PATH", &self.paths.db_path),
            ("MT_RUNTIME_DB_PATH", &self.paths.runtime_db_path),
        ] {
            if let Some(path) = path {
                set(name, path);
            }
        }
        env.insert("MT_MODULE_ID".to_owned(), self.module_id.clone().into());
        env.insert("MT_GEN".to_owned(), generation.to_string().into());
        env.insert(
            "MT_INTERNAL_TOKEN".to_owned(),
            context.internal_token.expose().into(),
        );
        let log = self.dir.path().join(format!("gen-{generation}.log"));
        ModuleProcess::start(program.as_ref(), &self.args, &env, &context, log)
    }

    fn socket(&self, generation: u64) -> PathBuf {
        self.dir.path().join(format!("module.{generation}.sock"))
    }
}

/// 反复检查 `condition`，直到成立；10 秒后 panic。
pub async fn eventually(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + PATIENCE;
    while !condition() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting until {what}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// 替身用的身份令牌，由模块和代次决定。
fn token_for(module: &str, generation: u64) -> InternalToken {
    // FNV-1a，只为得到固定的 32 字节，没有安全含义。
    let mut bytes = [0u8; 32];
    for (index, chunk) in bytes.chunks_mut(8).enumerate() {
        let mut hash = 0xcbf2_9ce4_8422_2325_u64 ^ index as u64;
        for byte in format!("{module}@{generation}").bytes() {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
        }
        chunk.copy_from_slice(&hash.to_be_bytes());
    }
    InternalToken::from_bytes(&bytes)
}

/// 在 `socket` 上提供 `router`，随返回值一起停止。
fn serve(socket: &Path, router: Router) -> ServerTask {
    let listener = tokio::net::UnixListener::bind(socket).expect("bind a test socket");
    ServerTask(tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    }))
}

#[derive(Debug)]
struct ServerTask(tokio::task::JoinHandle<()>);

impl Drop for ServerTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}
