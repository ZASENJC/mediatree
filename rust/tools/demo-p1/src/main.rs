//! **C9 · P1 gate demo** — a repeatable, self-cleaning demo of the P1 vertical
//! slice, and the evidence collector for the P1 gate report.
//!
//! # What this binary is, and what it is not
//!
//! C9 is the **verifier** card. It may not change the implementations it verifies
//! (`rust/services/**`, `rust/modules/**`, `rust/crates/**`, `rust/plugins/**`,
//! `frontend/**`, `contracts/`, `fixtures/`). So this crate:
//!
//! * **assembles** the real components — the real `host::Supervisor` lifecycle
//!   machine, the real `host::hotswap::Engine`, the real `gateway` router, the real
//!   `storaged` UDS service, the real `catalog` module and the real
//!   `plugin-runner` process — instead of mocking any of them;
//! * **measures** what `07-workstreams.md` §2's P1 gate and `08-verification.md`
//!   §4.1/§4.2/§4.3 + `04-hot-swap.md` §7 ask for;
//! * **records** every command and every output verbatim in
//!   `docs/rust-refactor/lanes/_gates/P1.md`.
//!
//! It deliberately contains **no business logic**: a demoted verifier that fixes
//! what it measures is not a verifier.
//!
//! # The honest shape of the vertical slice, and why this binary has a "demo
//! orchestrator" path at all
//!
//! The product path is `mt-host` as PID 1: it reads `config.json`, opens
//! `runtime.db`, listens on `/run/mediatree/host/internal.sock` and supervises its
//! children. What it does **not** do yet is discover modules or drive their probe
//! loop — `Supervisor::declare` is only ever called from tests and one example, and
//! `record_ready_probe`/`record_exit` have no production caller (`C4.md` §10.4 says
//! so explicitly: "探针循环未接线"). That is reported as P1 gap, not papered over.
//!
//! So the demo runs **two** modes and reports both:
//!
//! | mode | who owns the pieces | what it proves |
//! |---|---|---|
//! | `product` | the real `mt-host` binary, plus the `gateway`/`catalog`/`storaged`/`plugin-runner` processes it is *supposed* to supervise | how far the shipped vertical slice actually gets — currently: host alone, nothing else |
//! | `orchestrated` | this binary, using the **same** `host::Supervisor`, `host::hotswap::Engine` and `gateway::Gateway` objects the product would use | that the platform **pieces** satisfy the P1 criteria when they are wired together the way `02`/`04` describe |
//!
//! The gap between the two columns is exactly the C4/C6/E-card work the P1 report
//! lists under "未达成的部分". Nothing in the `orchestrated` column is a stand-in
//! module: the catalog in it is `modules/catalog`'s real `CatalogModule`, the 503
//! comes from `gateway::local::module_unavailable`, the swap is
//! `host::hotswap::Engine::swap`, the kill is routed through
//! `Supervisor::record_exit`'s own backoff ladder, and the plugin is the real
//! `plugin-runner` hosting the real `plugin-bangumi` component.
//!
//! # Usage
//!
//! ```text
//! demo-p1 run --scenario all --out /tmp/demo-p1/evidence
//! demo-p1 run --scenario 2 --out /tmp/demo-p1/evidence
//! demo-p1 list
//! ```
//!
//! Every run works under a fresh directory (default
//! `/tmp/demo-p1/<utc-stamp>-<pid>`), never touches the repository's `data/`, and
//! removes its own tree unless `--keep` is passed. `MT_NET_OFFLINE=1` is forced
//! for every child process this binary starts (06 red line 13).

#![forbid(unsafe_code)]

mod artifacts;
mod children;
mod deployment;
mod evidence;
mod fixtures;
mod httpc;
mod scenarios;
mod stats;
mod util;
mod world;

use std::path::PathBuf;
use std::process::ExitCode;

use crate::evidence::Run;

const USAGE: &str = "\
demo-p1 — C9 P1 gate demo (repeatable; writes only under --out)

USAGE:
    demo-p1 run [--scenario <1|2|3|4|5|6|all>] [--out <DIR>] [--keep] [--quick]
    demo-p1 list
    demo-p1 --role <gateway|storaged|catalog|playback> [...]   # shell mode

OPTIONS:
    --scenario <n>   Which scenario to run. `all` runs 1..6 in order. Repeatable.
    --out <DIR>      Evidence directory. Default: /tmp/demo-p1/<stamp>-<pid>
    --keep           Do not delete the work tree on success (evidence stays).
    --quick          Performance scenario takes the minimum legal sample count (5)
                     instead of 9. Both are >= 08 §5's requirement.
";

fn main() -> ExitCode {
    // The demo's own diagnostics: one line per event, to stderr, so stdout stays a
    // clean progress channel that the shell script can quote in the report.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    // Shell mode: a packaged module's `entry` is this same binary, so the first
    // argument decides whether the process is the demo's driver or one of the
    // components it drives. `03 §3.1`'s environment supplies the rest.
    // A packaged module's `entry` is a copy of this binary spawned with **no**
    // arguments (`Engine` gives a module everything through `03 §3.1`'s environment),
    // so the presence of `MT_MODULE_ID` is what distinguishes a supervised module
    // from the demo's own driver.
    let shell_mode = args.first().map(String::as_str) == Some("--role")
        || (args.is_empty() && std::env::var_os("MT_MODULE_ID").is_some());
    if shell_mode {
        let args = if args.is_empty() {
            let role = std::env::var("MT_MODULE_ID").unwrap_or_default();
            vec!["--role".to_string(), role]
        } else {
            args
        };
        return match children::ShellArgs::parse(&args) {
            Ok(parsed) => {
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build();
                match runtime {
                    Ok(runtime) => match runtime.block_on(children::run_shell(parsed)) {
                        Ok(()) => ExitCode::SUCCESS,
                        Err(error) => {
                            eprintln!("demo-p1 shell: {error}");
                            ExitCode::FAILURE
                        }
                    },
                    Err(error) => {
                        eprintln!("demo-p1 shell: cannot start the runtime: {error}");
                        ExitCode::FAILURE
                    }
                }
            }
            Err(error) => {
                eprintln!("demo-p1 shell: {error}");
                ExitCode::from(2)
            }
        };
    }
    let Some(command) = args.first() else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    match command.as_str() {
        "list" => {
            print!("{}", scenarios::catalogue());
            ExitCode::SUCCESS
        }
        // A diagnostic mode: one assembled world, `n` sequential requests, and the
        // timing of each. Used to attribute a latency regression to the gateway, the
        // module or the client before blaming an implementation in the report.
        // `hold`: assemble the world and sleep, so an external `curl` can compare its
        // own timing against the demo client's. Used to attribute a latency figure to
        // the client or to the server before the report blames an implementation.
        "hold" => match hold(&args[1..]) {
            Ok(exit) => exit,
            Err(error) => {
                eprintln!("demo-p1 hold: {error}");
                ExitCode::from(2)
            }
        },
        "probe" => match probe(&args[1..]) {
            Ok(exit) => exit,
            Err(error) => {
                eprintln!("demo-p1 probe: {error}");
                ExitCode::from(2)
            }
        },
        "run" => match run(&args[1..]) {
            Ok(exit) => exit,
            Err(error) => {
                eprintln!("demo-p1: {error}");
                ExitCode::from(2)
            }
        },
        "--help" | "-h" | "help" => {
            print!("{USAGE}");
            ExitCode::SUCCESS
        }
        other => {
            eprintln!("demo-p1: unknown command {other:?}\n\n{USAGE}");
            ExitCode::from(2)
        }
    }
}

fn run(args: &[String]) -> Result<ExitCode, String> {
    let mut selection: Vec<String> = Vec::new();
    let mut out: Option<PathBuf> = None;
    let mut keep = false;
    let mut quick = false;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--scenario" => {
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| "--scenario needs a value".to_string())?;
                selection.push(value.clone());
                index += 2;
            }
            "--out" => {
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| "--out needs a value".to_string())?;
                out = Some(PathBuf::from(value));
                index += 2;
            }
            "--keep" => {
                keep = true;
                index += 1;
            }
            "--quick" => {
                quick = true;
                index += 1;
            }
            other => return Err(format!("unknown argument {other:?}\n\n{USAGE}")),
        }
    }
    let selected = scenarios::resolve_selection(&selection)?;
    let out = match out {
        Some(path) => path,
        None => PathBuf::from(format!(
            "/tmp/demo-p1/{}-{}",
            util::utc_stamp_compact(),
            std::process::id()
        )),
    };
    let mut run = Run::begin(out, keep, quick, selected.clone())?;
    scenarios::execute(&mut run, &selected)
}

/// `demo-p1 probe --out <dir> [--count N] [--path P]`: assemble a world and time
/// `count` sequential requests through the gateway, then the same request directly
/// against the catalog module's socket.
fn probe(args: &[String]) -> Result<ExitCode, String> {
    let mut out = std::env::temp_dir().join(format!("demo-p1-probe-{}", std::process::id()));
    let mut count = 10_usize;
    let mut path = "/api/movies?limit=20".to_string();
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--out" => {
                out = PathBuf::from(args.get(index + 1).ok_or("--out needs a value")?);
                index += 2;
            }
            "--count" => {
                count = args
                    .get(index + 1)
                    .ok_or("--count needs a value")?
                    .parse()
                    .map_err(|error| format!("--count: {error}"))?;
                index += 2;
            }
            "--path" => {
                path = args.get(index + 1).ok_or("--path needs a value")?.clone();
                index += 2;
            }
            other => return Err(format!("unknown probe argument {other:?}")),
        }
    }
    let repo = fixtures::locate_repo()?;
    util::ensure_dir(&out).map_err(|error| format!("cannot create {}: {error}", out.display()))?;
    let dirs = fixtures::Dirs::create(&out.join("work"), repo)?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .map_err(|error| format!("cannot build a runtime: {error}"))?;
    runtime.block_on(async {
        let mut world = world::World::start(dirs, 0)
            .await
            .map_err(|e| e.to_string())?;
        let generation = world.start_catalog().await.map_err(|e| e.to_string())?;
        println!(
            "gateway 127.0.0.1:{} · catalog gen {generation}",
            world.gateway_port
        );
        println!("== through the gateway ==");
        for index in 0..count {
            let started = util::Stopwatch::start();
            match world.gateway_get(&path).await {
                Ok(response) => println!(
                    "  #{index}: HTTP {} · {} bytes · client {:.3} ms · server-reported {:.3} ms",
                    response.status,
                    response.len(),
                    started.ms(),
                    response.elapsed.as_secs_f64() * 1000.0
                ),
                Err(error) => println!("  #{index}: {error}"),
            }
        }
        println!("== direct to the catalog module ==");
        for index in 0..count {
            let started = util::Stopwatch::start();
            match world.module_get("catalog", generation, &path).await {
                Ok(response) => println!(
                    "  #{index}: HTTP {} · {} bytes · {:.3} ms",
                    response.status,
                    response.len(),
                    started.ms()
                ),
                Err(error) => println!("  #{index}: {error}"),
            }
        }
        let _ = world.shutdown().await;
        Ok::<_, String>(())
    })?;
    Ok(ExitCode::SUCCESS)
}

/// `demo-p1 hold --out <dir> [--seconds N]`: assemble a world, print the port, and
/// keep it alive so an external client can measure the same route.
fn hold(args: &[String]) -> Result<ExitCode, String> {
    let mut out = std::env::temp_dir().join(format!("demo-p1-hold-{}", std::process::id()));
    let mut seconds = 60_u64;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--out" => {
                out = PathBuf::from(args.get(index + 1).ok_or("--out needs a value")?);
                index += 2;
            }
            "--seconds" => {
                seconds = args
                    .get(index + 1)
                    .ok_or("--seconds needs a value")?
                    .parse()
                    .map_err(|error| format!("--seconds: {error}"))?;
                index += 2;
            }
            other => return Err(format!("unknown hold argument {other:?}")),
        }
    }
    let repo = fixtures::locate_repo()?;
    util::ensure_dir(&out).map_err(|error| format!("cannot create {}: {error}", out.display()))?;
    let dirs = fixtures::Dirs::create(&out.join("work"), repo)?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .map_err(|error| format!("cannot build a runtime: {error}"))?;
    runtime.block_on(async {
        let mut world = world::World::start(dirs, 0)
            .await
            .map_err(|e| e.to_string())?;
        let generation = world.start_catalog().await.map_err(|e| e.to_string())?;
        let hash = mt_auth::hash_password(world::ADMIN_PASSWORD);
        println!(
            "READY port={} generation={}",
            world.gateway_port, generation
        );
        println!("AUTH={}:{}", world::ADMIN_USER, world::ADMIN_PASSWORD);
        println!("HASH={hash}");
        println!(
            "SOCKET={}",
            world.dirs.socket("catalog", generation).display()
        );
        println!("TOKEN={}", world.internal_token);
        use std::io::Write as _;
        let _ = std::io::stdout().flush();
        tokio::time::sleep(std::time::Duration::from_secs(seconds)).await;
        let _ = world.shutdown().await;
        Ok::<_, String>(())
    })?;
    Ok(ExitCode::SUCCESS)
}
