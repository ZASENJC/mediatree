use std::path::{Path, PathBuf};

use super::*;
use crate::application::tests::spec;
use crate::capabilities::Registry;
use crate::events::EventLog;
use crate::http::lock;
use crate::logs::LogFile;
use crate::runtime_db::RuntimeDb;
use ModuleState::{Crashloop, Degraded, Disabled, Draining, Ready, Starting, Stopped};

/// One data directory, on which several hosts can run one after another.
struct Host {
    supervisor: Supervisor,
    runtime: Arc<std::sync::Mutex<RuntimeDb>>,
    registry: Arc<std::sync::Mutex<Registry>>,
    root: PathBuf,
}

impl Host {
    async fn new(root: &Path) -> Self {
        Self::with(root, Supervisor::without_probes).await
    }

    async fn with(root: &Path, build: fn(HostPaths, RootKey) -> Supervisor) -> Self {
        let paths = HostPaths::for_data_dir(root).with_run_root(root.join("run"));
        let registry = Arc::new(std::sync::Mutex::new(Registry::new(&paths.run_root)));
        let runtime = RuntimeDb::open(root).expect("runtime.db");
        let runtime = Arc::new(std::sync::Mutex::new(runtime));
        let log = LogFile::open(root).expect("log");
        let supervisor = build(paths, RootKey::from_bytes([1; 32]));
        let recorder = Recorder {
            events: Some(EventLog::new(Arc::clone(&runtime))),
            log: Some(Arc::new(std::sync::Mutex::new(log))),
            registry: Some(Arc::clone(&registry)),
            tasks: None,
        };
        supervisor.install_recorder(recorder).await;
        Self {
            supervisor,
            runtime,
            registry,
            root: root.to_path_buf(),
        }
    }

    /// Declares `id` as a shell script, a core service if its name is one.
    async fn declare(&self, id: &str, script: &str) {
        let mut module = spec(id, &[], &[]);
        if matches!(id, "storaged" | "gateway") {
            module.policy = Policy::CoreService;
        }
        module.program = "/bin/sh".into();
        let module = module.with_args(["-c", script]);
        self.supervisor.declare(module).await;
    }

    async fn start(&self, id: &str, script: &str) {
        self.declare(id, script).await;
        self.supervisor.start(id).await.expect("start");
    }

    async fn state(&self, id: &str) -> ModuleState {
        self.supervisor.status(id).await.expect("status").state
    }

    async fn error(&self, id: &str) -> Option<String> {
        self.supervisor.status(id).await.expect("status").last_error
    }

    async fn generation(&self, id: &str) -> u64 {
        self.supervisor.generation_of(id).await.unwrap_or(0)
    }

    async fn pid(&self, id: &str) -> u32 {
        self.supervisor.process_pid(id).await.expect("process")
    }

    async fn reaches(&self, id: &str, state: ModuleState) {
        until(&format!("{id} is {state}"), async || {
            self.state(id).await == state
        })
        .await;
    }

    async fn probe(&self, id: &str, healthy: bool) -> Option<ModuleState> {
        let generation = self.generation(id).await;
        self.supervisor
            .record_ready_probe(id, generation, healthy)
            .await
    }

    fn file(&self, name: &str) -> String {
        std::fs::read_to_string(self.root.join(name)).unwrap_or_default()
    }
}

async fn until(what: &str, check: impl AsyncFn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(8);
    while !check().await {
        assert!(Instant::now() < deadline, "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn kill(pid: u32) {
    let pid = rustix::process::Pid::from_raw(i32::try_from(pid).expect("pid"));
    rustix::process::kill_process(pid.expect("pid"), rustix::process::Signal::KILL).expect("kill");
}

fn exists(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

const SLEEP: &str = "exec sleep 300";

fn enable(module: &str) -> Command {
    let module = module.to_string();
    Command::Enable { module }
}

fn disable(module: &str) -> Command {
    let module = module.to_string();
    Command::Disable { module }
}

fn restart(module: &str) -> Command {
    let module = module.to_string();
    Command::Restart { module }
}

#[tokio::test]
async fn a_killed_process_is_replaced_after_a_pause() {
    let dir = tempfile::tempdir().expect("tempdir");
    let host = Host::new(dir.path()).await;
    host.start("catalog", SLEEP).await;
    host.probe("catalog", true).await;
    let first = host.pid("catalog").await;

    let killed = Instant::now();
    kill(first);
    host.reaches("catalog", Crashloop).await;
    let error = host.error("catalog").await;
    assert_eq!(error.as_deref(), Some("进程被信号 9 终止"));
    host.reaches("catalog", Starting).await;
    assert!(killed.elapsed() >= Duration::from_secs(1));
    assert_ne!(host.pid("catalog").await, first);
    host.probe("catalog", true).await;
    assert_eq!(host.error("catalog").await, None);

    let history = lock(&host.runtime).generations("catalog").expect("history");
    let numbers: Vec<u64> = history.iter().map(|entry| entry.generation).collect();
    assert_eq!(numbers, [2, 1]);
    host.supervisor.shutdown().await;
}

#[tokio::test]
async fn a_module_that_keeps_failing_stays_off_until_somebody_enables_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let host = Host::new(dir.path()).await;
    for _ in 1..5 {
        host.start("flapping", "exit 1").await;
        host.reaches("flapping", Crashloop).await;
    }
    host.start("flapping", "exit 1").await;
    host.reaches("flapping", Disabled).await;
    let status = host.supervisor.status("flapping").await.expect("status");
    assert!(status.needs_operator);
    assert_eq!(status.last_error.as_deref(), Some("进程退出，状态码 1"));

    let refused = host.supervisor.apply_command(restart("flapping")).await;
    let refused = refused.expect_err("only enabling brings it back");
    assert_eq!(refused, SupervisorError::Disabled("flapping".to_string()));
    // The pauses of the earlier failures end in the meantime.
    tokio::time::sleep(Duration::from_millis(1_200)).await;
    assert_eq!(host.state("flapping").await, Disabled);
    assert_eq!(host.generation("flapping").await, 5);
    host.supervisor.shutdown().await;
    drop(host);

    let host = Host::new(dir.path()).await;
    host.declare("flapping", SLEEP).await;
    host.supervisor.resume("flapping").await.expect("resume");
    assert_eq!(host.state("flapping").await, Disabled);
    let mut newer = host.supervisor.spec("flapping").await.expect("spec");
    newer.manifest.version = "9.0.00".to_string();
    host.supervisor.declare(newer).await;
    host.supervisor.resume("flapping").await.expect("resume");
    assert_eq!(host.state("flapping").await, Starting);
    assert_eq!(host.generation("flapping").await, 6, "numbers go on");
    host.supervisor.shutdown().await;
}

#[tokio::test]
async fn a_core_service_is_never_given_up() {
    let dir = tempfile::tempdir().expect("tempdir");
    let host = Host::new(dir.path()).await;
    for _ in 0..7 {
        host.start("gateway", "exit 1").await;
        host.reaches("gateway", Crashloop).await;
    }
    let refused = host.supervisor.apply_command(disable("gateway")).await;
    assert_eq!(refused, Err(SupervisorError::Core("gateway".to_string())));
    host.supervisor.shutdown().await;
}

#[tokio::test]
async fn a_program_that_appears_later_is_started_by_a_retry() {
    let dir = tempfile::tempdir().expect("tempdir");
    let host = Host::new(dir.path()).await;
    let program = dir.path().join("program");
    let mut module = spec("catalog", &[], &[]);
    module.program = program.clone();
    host.supervisor.declare(module.with_args(["300"])).await;
    let error = host.supervisor.start("catalog").await.expect_err("missing");
    assert!(
        error.to_string().starts_with("catalog 无法启动："),
        "{error}"
    );
    assert_eq!(host.state("catalog").await, Crashloop);
    std::os::unix::fs::symlink("/bin/sleep", &program).expect("link");
    host.reaches("catalog", Starting).await;
    host.supervisor.shutdown().await;
}

#[tokio::test]
async fn one_that_never_becomes_ready_is_ended_and_counts_as_failed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let host = Host::with(dir.path(), Supervisor::new).await;
    host.declare("catalog", SLEEP).await;
    let mut module = host.supervisor.spec("catalog").await.expect("spec");
    module.manifest.health.ready_timeout_ms = 300;
    host.supervisor.declare(module).await;
    host.supervisor.start("catalog").await.expect("start");
    let pid = host.pid("catalog").await;
    host.reaches("catalog", Crashloop).await;
    let error = host.error("catalog").await;
    assert_eq!(error.as_deref(), Some("启动后 0.3 秒仍未就绪"));
    until("the old process is gone", async || !exists(pid)).await;
    host.reaches("catalog", Starting).await;
    assert_eq!(host.generation("catalog").await, 2);
    // It gets more time now.
    host.reaches("catalog", Crashloop).await;
    let error = host.error("catalog").await;
    assert_eq!(error.as_deref(), Some("启动后 0.6 秒仍未就绪"));
    host.supervisor.shutdown().await;
}

#[tokio::test]
async fn enabling_a_running_module_changes_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let host = Host::new(dir.path()).await;
    host.start("catalog", SLEEP).await;
    host.probe("catalog", true).await;
    let pid = host.pid("catalog").await;
    let generation = host.supervisor.apply_command(enable("catalog")).await;
    assert_eq!(generation, Ok(1));
    assert_eq!(host.pid("catalog").await, pid);
    assert_eq!(host.state("catalog").await, Ready);
    host.supervisor.shutdown().await;
}

#[tokio::test]
async fn a_restart_waits_until_the_old_process_is_gone() {
    let dir = tempfile::tempdir().expect("tempdir");
    let host = Host::new(dir.path()).await;
    let file = dir.path().join("order");
    let file = file.display();
    let script = format!(
        "trap 'sleep 0.2; echo end >> {file}; exit 0' TERM; echo start >> {file}; \
         while :; do sleep 0.02; done"
    );
    host.start("catalog", &script).await;
    until("started", async || host.file("order") == "start\n").await;
    host.probe("catalog", true).await;
    let (one, two) = (restart("catalog"), restart("catalog"));
    let (one, two) = tokio::join!(host.supervisor.apply_command(one), async {
        until("restarted", async || {
            host.file("order").ends_with("end\nstart\n")
        })
        .await;
        host.supervisor.apply_command(two).await
    });
    assert_eq!((one, two), (Ok(2), Ok(3)));
    let expected = "start\nend\nstart\nend\nstart\n";
    until("both", async || host.file("order") == expected).await;
    host.supervisor.shutdown().await;
}

#[tokio::test]
async fn what_an_earlier_generation_reports_is_ignored() {
    let dir = tempfile::tempdir().expect("tempdir");
    let host = Host::new(dir.path()).await;
    host.start("catalog", "exit 1").await;
    host.reaches("catalog", Crashloop).await;
    // The retry of the first generation is still pending.
    host.start("catalog", SLEEP).await;
    let pid = host.pid("catalog").await;
    let late = host.supervisor.record_ready_probe("catalog", 1, true);
    assert_eq!(late.await, None);
    let exit = async { Exit::default() };
    host.supervisor.await_exit("catalog", 1, exit);
    tokio::time::sleep(Duration::from_millis(1_200)).await;
    assert_eq!(host.state("catalog").await, Starting);
    assert_eq!(host.generation("catalog").await, 2);
    assert_eq!(host.pid("catalog").await, pid);
    host.supervisor.shutdown().await;
}

#[tokio::test]
async fn capabilities_are_available_only_while_the_module_is_ready() {
    let dir = tempfile::tempdir().expect("tempdir");
    let host = Host::new(dir.path()).await;
    let mut module = spec("catalog", &["catalog.read@1"], &[]);
    let registered = lock(&host.registry).register_manifest(&module.manifest);
    registered.expect("register");
    module.program = "/bin/sh".into();
    let module = module.with_args(["-c", SLEEP]);
    host.supervisor.declare(module).await;
    let available = || {
        let provider = lock(&host.registry).resolve("catalog.read@1");
        provider.is_some()
    };

    host.supervisor.start("catalog").await.expect("start");
    assert!(!available());
    for (healthy, state) in [
        (true, Ready),
        (false, Ready),
        (false, Ready),
        (false, Degraded),
        (true, Ready),
    ] {
        assert_eq!(host.probe("catalog", healthy).await, Some(state));
        assert_eq!(available(), state == Ready, "{state}");
    }
    let mut revisions = host.supervisor.watch_revision();
    let supervisor = host.supervisor.clone();
    let stopping = tokio::spawn(async move { supervisor.apply_command(disable("catalog")).await });
    while host.state("catalog").await != Stopped {
        revisions.changed().await.expect("alive");
        let state = host.state("catalog").await;
        assert!(matches!(state, Draining | Stopped), "{state}");
        assert!(!available());
    }
    stopping.await.expect("join").expect("disable");
}

#[tokio::test]
async fn output_is_collected_however_much_there_is() {
    let dir = tempfile::tempdir().expect("tempdir");
    let host = Host::new(dir.path()).await;
    let done = dir.path().join("done");
    let script = format!(
        "echo out; echo err >&2; i=0; while [ $i -lt 3000 ]; do echo {}; i=$((i+1)); done; \
         echo 1 > {}; exec sleep 300",
        "x".repeat(100),
        done.display()
    );
    host.start("catalog", &script).await;
    until("the module got on", async || host.file("done") == "1\n").await;
    let log = host.file("logs/mediatree.log");
    assert!(log.contains("[INFO] catalog@1: out\n"));
    assert!(log.contains("[INFO] catalog@1: err [stderr]\n"));
    host.supervisor.shutdown().await;
}

#[tokio::test]
async fn shutdown_goes_from_the_gateway_to_storaged_and_nothing_comes_back() {
    let dir = tempfile::tempdir().expect("tempdir");
    let host = Host::new(dir.path()).await;
    let file = dir.path().join("order");
    for id in ["storaged", "scan", "gateway"] {
        let script = format!(
            "trap 'sleep 0.1; echo {id} >> {0}; exit 0' TERM; echo ready >> {0}; \
             while :; do sleep 0.02; done",
            file.display()
        );
        host.start(id, &script).await;
    }
    host.start("broken", "exit 1").await;
    host.reaches("broken", Crashloop).await;
    until("ready", async || host.file("order").lines().count() == 3).await;

    host.supervisor.shutdown().await;
    let ended = host.file("order").replace("ready\n", "");
    assert_eq!(ended, "gateway\nscan\nstoraged\n");
    let refused = host.supervisor.start("scan").await;
    assert_eq!(refused, Err(SupervisorError::Stopping));
    tokio::time::sleep(Duration::from_millis(1_200)).await;
    assert_eq!(host.state("broken").await, Stopped);
}

#[tokio::test]
async fn a_module_that_was_switched_off_stays_off_after_a_restart_of_the_host() {
    let dir = tempfile::tempdir().expect("tempdir");
    let host = Host::new(dir.path()).await;
    host.start("catalog", SLEEP).await;
    let stopped = host.supervisor.apply_command(disable("catalog")).await;
    assert_eq!(stopped, Ok(1));
    drop(host);

    let host = Host::new(dir.path()).await;
    host.declare("catalog", SLEEP).await;
    host.supervisor.resume("catalog").await.expect("resume");
    assert_eq!(host.state("catalog").await, Stopped);
    let started = host.supervisor.apply_command(enable("catalog")).await;
    assert_eq!(started, Ok(2));
    host.supervisor.shutdown().await;
    drop(host);

    let host = Host::new(dir.path()).await;
    host.declare("catalog", SLEEP).await;
    host.supervisor.resume("catalog").await.expect("resume");
    assert_eq!(host.state("catalog").await, Starting);
    host.supervisor.shutdown().await;
}

#[tokio::test]
async fn storaged_restarts_at_once_to_undo_an_unfinished_restore() {
    let dir = tempfile::tempdir().expect("tempdir");
    let host = Host::new(dir.path()).await;
    let undo = dir.path().join("browser.db.restore-undo");
    host.start("catalog", SLEEP).await;
    let other = host.pid("catalog").await;
    // More often than the breaker or the pauses would let pass.
    host.start("storaged", SLEEP).await;
    for generation in 2..=8 {
        host.probe("storaged", true).await;
        std::fs::write(&undo, "").expect("write");
        let ended = Instant::now();
        kill(host.pid("storaged").await);
        until("the next generation", async || {
            host.generation("storaged").await == generation
        })
        .await;
        assert!(ended.elapsed() < Duration::from_millis(900));
        let status = host.supervisor.status("storaged").await.expect("status");
        assert_eq!(status.last_error.as_deref(), Some(RESTORING));
        std::fs::remove_file(&undo).expect("remove");
        host.probe("storaged", true).await;
        assert_eq!(host.error("storaged").await, None);
    }
    assert_eq!(host.pid("catalog").await, other);

    // One that cannot be undone is an ordinary failure, or it would spin.
    std::fs::write(&undo, "").expect("write");
    host.declare("storaged", "exit 1").await;
    kill(host.pid("storaged").await);
    until("a failure", async || {
        let error = host.error("storaged").await.unwrap_or_default();
        error.starts_with("还原恢复之前的数据时出错")
    })
    .await;
    let generation = host.generation("storaged").await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(host.generation("storaged").await, generation);
    host.supervisor.shutdown().await;
}
