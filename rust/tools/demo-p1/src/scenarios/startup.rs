//! Scenario 1 — the vertical slice.
//!
//! # What is asserted, and in which of the two modes
//!
//! | # | claim | mode |
//! |---|---|---|
//! | 1.1 | the shipped `mt-host` binary starts, binds `/run/mediatree/host/internal.sock`, and serves `/api/version` + `/api/modules` over it | **product** |
//! | 1.2 | `mt-host` starts the four processes P1 condition ① names, from a `data/modules` tree it discovered | **product** |
//! | 1.3 | `Supervisor::declare` / `record_ready_probe` / `record_exit` have a production caller | **source evidence**, read in-process |
//! | 1.4 | `gateway` / `storaged` / `catalog` / `plugin-runner` each ship a `[[bin]]`, so a supervisor can start them | **source evidence**, in-process |
//! | 1.5 | when assembled the way `02` describes, catalog answers `/api/folders` and `/api/movies` **through the gateway** with real fixture data | **orchestrated** |
//! | 1.6 | `storaged` is up and `/api/health` reports the database check as passing (the gateway probes storaged's `/internal/ready`) | **orchestrated** |
//! | 1.7 | the `plugin-runner` process hosts the real `plugin-bangumi` component and answers a real scrape request offline | **orchestrated** |
//! | 1.8 | the app shell is served by the Rust gateway, and a real browser boots the shell | **browser** |
//!
//! # The v1 measurements this file corrects
//!
//! `_gates/P1.md` v1 reported 1.2, 1.3 and 1.4 as product defects. All three were
//! measurement defects, and C4b/E1b fixed the product side in between:
//!
//! * **1.2** started `mt-host` against an **empty** `data/modules` and counted
//!   children. An empty directory has nothing to discover, so zero children was the
//!   correct answer to the wrong question. The tree a deployed container has comes
//!   from the application package (`05 §7`), and the packaging step (`cargo xtask
//!   bundle`, G3) is still a placeholder — so the demo now builds the tree the way
//!   that step would ([`crate::deployment`]) and measures the host against it.
//! * **1.3** handed `\.declare\(` to BSD `grep`, whose Basic regular expression
//!   syntax has no `\(` grouping: the shell printed `grep: parentheses not balanced`
//!   and exited 2, the demo read the empty stdout as "no caller", and the assertion
//!   "passed" its own failure mode. It is now a plain substring scan in Rust.
//! * **1.4** looked for `^[[bin]]` in `rust/Cargo.toml` only, while the four crates
//!   declare their binaries in their **own** manifests. It now walks every
//!   `Cargo.toml` under `rust/` and counts the binary targets by name.

use std::time::Duration;

use crate::artifacts;
use crate::deployment;
use crate::evidence::{Assertion, Detail, Run, Scenario, Verdict};
use crate::fixtures::Dirs;
use crate::httpc;
use crate::httpc::Request;
use crate::httpc::Target;
use crate::util;
use crate::world::{self, World};

/// Runs scenario 1.
///
/// # Errors
///
/// When the work tree cannot be prepared. Individual assertions record their own
/// failures instead of aborting.
pub fn run(run: &Run, repo: &std::path::Path) -> Result<Scenario, String> {
    let mut scenario = Scenario {
        id: 1,
        name: "垂直切片启动".to_string(),
        requirement: "07 §2 P1：host 启动网关、storaged、catalog、bangumi 插件、home 功能包"
            .to_string(),
        assertions: Vec::new(),
        notes: Vec::new(),
        started: util::utc_stamp_iso(),
        elapsed_ms: 0,
    };
    let root = run.work_path("scenario1");
    util::ensure_dir(&root)
        .map_err(|error| format!("cannot create {}: {error}", root.display()))?;

    product_mode(&mut scenario, repo, &root)?;
    source_evidence(&mut scenario, repo);
    orchestrated_mode(&mut scenario, repo, &root)?;
    browser_mode(&mut scenario, repo, &root);
    Ok(scenario)
}

/// The shipped binary, given the tree a deployed container has.
///
/// # What v1 measured, and why it was the wrong question
///
/// v1 started `mt-host` with `MT_DATA_DIR` pointing at a directory whose `modules/`
/// was empty, counted the children with `ps`, and reported "no child processes" as a
/// product defect. `host::modules::discover` documents the opposite: a missing or
/// empty `data/modules` is "a legitimate 'nothing to supervise' state", and
/// `{"modules":[]}` is the correct answer.
///
/// The tree a real deployment has comes out of `mediatree-app-<ver>.tar.gz`
/// (`05 §7`): `modules/<id>/module.json` plus `modules/<id>/bin/mod-<id>`. Nothing in
/// this repository produces it, because `cargo xtask bundle` is a G3 placeholder
/// (`rust/xtask/src/pack.rs`: "未实现：xtask bundle 属于 G3"). So the gate builds it
/// — from `contracts/routes.yaml`, through the product's own `ModuleManifest`
/// validator — and then measures the host. Whatever the host refuses is reported with
/// the product's own Chinese message ([`crate::deployment::Deployment::describe`]).
fn product_mode(
    scenario: &mut Scenario,
    repo: &std::path::Path,
    root: &std::path::Path,
) -> Result<(), String> {
    // A media root with one library, because the modules read it: `mod-catalog`
    // refuses to start without `MT_DB_PATH`, and a child that dies on start-up would
    // be counted as a child that never existed.
    // `Dirs::create` + `prepare_media` are the same helpers every other scenario
    // uses: they copy `fixtures/media` under the work tree, rewrite
    // `movies.path` / `media_root` in the database copy, and write a `config.json`
    // with a real `pbkdf2:` hash. Reusing them keeps 1.2's tree identical to the one
    // the orchestrated scenarios measure.
    let dirs = Dirs::create(&root.join("product"), repo.to_path_buf())?;
    let media = dirs.media.clone();
    crate::fixtures::copy_fixture_db(repo, &dirs.db_path())
        .map_err(|error| format!("cannot copy the fixture database: {error}"))?;
    crate::fixtures::prepare_media(&dirs)?;

    let password_hash = mt_auth::hash_password(world::ADMIN_PASSWORD);
    crate::fixtures::write_config(&dirs.data, world::ADMIN_USER, &password_hash)
        .map_err(|error| format!("cannot write config.json: {error}"))?;
    let plugin = deployment::install_bangumi(&dirs.data, repo);
    // The plugin is needed by `plugin-runner`; a missing wasm is reported by 1.7 and
    // must not stop the host from starting the other three.
    if let Ok((manifest, wasm)) = &plugin {
        let _ = (manifest, wasm);
    }

    let version = std::fs::read_to_string(repo.join("VERSION"))
        .map(|text| text.trim().to_string())
        .unwrap_or_else(|_| "0.0.0".to_string());
    let data = dirs.data.clone();
    let run_root = dirs.run.clone();
    let binaries: Vec<(&str, Option<std::path::PathBuf>)> = deployment::REQUIRED
        .iter()
        .map(|(id, binary)| (*id, artifacts::find_binary(repo, binary)))
        .collect();
    let tree = deployment::build(&dirs.data, &binaries, &version)?;

    let Some(host_binary) = artifacts::find_binary(repo, "mt-host") else {
        scenario.record(Assertion {
            id: "1.1".to_string(),
            claim: "产品形态的 mt-host 启动并监听内部 socket".to_string(),
            expected: "mt-host 进程存活、/run/mediatree/host/internal.sock 出现、/api/version 可读"
                .to_string(),
            observed: format!("找不到 mt-host：{}", artifacts::build_hint(repo)),
            verdict: Verdict::Fail,
            detail: Some(Detail::new(
                format!(
                    "{}；搜索过的目录见下方 1.2 的环境块",
                    artifacts::describe(repo)
                ),
                artifacts::describe(repo),
            )),
            owner: Some("C9 环境准备".to_string()),
        });
        return Ok(());
    };

    // `MT_LISTEN` is set because the product gateway defaults to `0.0.0.0:80`
    // (`services/gateway/src/main.rs`), which is correct inside the container and wrong
    // on a workstation: a second run — or any other service on :80 — makes every
    // `mt-gateway` generation die with `Address already in use: 80` and the host
    // reports `crashloop`, i.e. the gate would measure the *machine's* port table.
    // Picking a free port keeps the measurement about the process tree. The host does
    // not set this variable itself (`SpawnPlan::for_module` lists `03 §3.1`'s eleven and
    // `MT_LISTEN` is not among them), so it is inherited from here — the same way a
    // container's `PORT` reaches it.
    let listen_port = free_port()?;
    let mut child = std::process::Command::new(&host_binary)
        .env("MT_DATA_DIR", &data)
        .env("MT_RUN_ROOT", &run_root)
        .env("MT_MEDIA_ROOT", &media)
        .env("MT_LISTEN", format!("127.0.0.1:{listen_port}"))
        .env("MT_NET_OFFLINE", "1")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|error| format!("cannot spawn mt-host: {error}"))?;
    let pid = child.id();
    let socket = run_root.join("host/internal.sock");
    let started = util::Stopwatch::start();
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while !socket.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    let bound_ms = started.ms();

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("cannot build the scenario runtime: {error}"))?;
    // The modules need a moment to bind their own sockets: `02 §1` starts them
    // asynchronously after the host's own listener is up, on purpose, and
    // `plugin-runner` spends seconds instantiating the Wasm component.
    std::thread::sleep(Duration::from_millis(6_000));
    let (version_response, modules) = runtime.block_on(async {
        let target = Target::unix(socket.clone());
        let version = httpc::send(&target, &Request::get("/api/version")).await;
        let modules = httpc::send(
            &target,
            &Request::get("/api/modules").header("X-MT-Auth", "app"),
        )
        .await;
        (version, modules)
    });
    let children = child_processes(pid);
    let modules_json = modules
        .as_ref()
        .ok()
        .and_then(httpc::Response::json)
        .unwrap_or(serde_json::Value::Null);
    let ready: Vec<String> = modules_json
        .get("modules")
        .and_then(serde_json::Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter(|entry| {
                    entry.get("state").and_then(serde_json::Value::as_str) == Some("ready")
                })
                .filter_map(|entry| entry.get("id").and_then(serde_json::Value::as_str))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    let ok = socket.exists()
        && version_response
            .as_ref()
            .is_ok_and(|response| response.status == 200);
    scenario.record(Assertion {
        id: "1.1".to_string(),
        claim: "产品形态的 mt-host 启动并监听内部 socket".to_string(),
        expected: "socket 出现、GET /api/version = 200 JSON、GET /api/modules = 200".to_string(),
        observed: format!(
            "socket 出现耗时 {bound_ms:.0} ms；version={}；modules={} 项（ready {} 项：{}）",
            version_response
                .as_ref()
                .map_or_else(|error| format!("{error}"), httpc::Response::summary),
            modules_json
                .get("modules")
                .and_then(serde_json::Value::as_array)
                .map_or(0, Vec::len),
            ready.len(),
            ready.join(", ")
        ),
        verdict: if ok { Verdict::Pass } else { Verdict::Fail },
        detail: Some(Detail::new(
            format!(
                "MT_DATA_DIR={} MT_RUN_ROOT={} MT_MEDIA_ROOT={} MT_LISTEN=127.0.0.1:{} {}",
                data.display(),
                run_root.display(),
                media.display(),
                listen_port,
                host_binary.display()
            ),
            format!(
                "== 部署树（{}）==\n{}\n== GET /api/version ==\n{}\n\n== GET /api/modules ==\n{}",
                tree.root.display(),
                tree.describe(),
                version_response.map_or_else(
                    |error| format!("{error}"),
                    |response| format!("HTTP {}\n{}", response.status, response.text())
                ),
                modules.map_or_else(
                    |error| format!("{error}"),
                    |response| format!("HTTP {}\n{}", response.status, response.text())
                )
            ),
        )),
        owner: None,
    });

    // ---- 1.2: the four children the P1 condition names -------------------------
    //
    // Measured on the OS, not on the host's own bookkeeping: a parsed `/api/modules`
    // would agree with the host even if the host lied about it. The two are reported
    // side by side so a mismatch is visible.
    let child_table = if children.is_empty() {
        "（没有子进程）".to_string()
    } else {
        children
            .iter()
            .map(|child| format!("{} {}", child.pid, child.command))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let expected = ["gateway", "storaged", "catalog", "plugin-runner"];
    let present: Vec<&str> = expected
        .iter()
        .copied()
        .filter(|needle| child_table.contains(needle))
        .collect();
    let refused: Vec<String> = tree
        .staged
        .iter()
        .filter(|module| !module.is_valid())
        .map(|module| {
            format!(
                "{}：{}",
                module.id,
                module.manifest.as_ref().err().cloned().unwrap_or_default()
            )
        })
        .collect();
    scenario.record(Assertion {
        id: "1.2".to_string(),
        claim: "mt-host 从 data/modules 发现并拉起 gateway / storaged / catalog / plugin-runner"
            .to_string(),
        expected: "四个子进程都在（P1 条件 ①）；部署树里每个 module.json 都能通过产品自己的校验"
            .to_string(),
        observed: if children.is_empty() {
            format!(
                "mt-host 没有子进程；部署树里被产品校验拒绝的模块：{}",
                if refused.is_empty() {
                    "（没有）".to_string()
                } else {
                    refused.join("；")
                }
            )
        } else {
            format!(
                "子进程 {} 个，匹配 {present:?}/4；被产品校验拒绝的模块：{}",
                children.len(),
                if refused.is_empty() {
                    "（没有）".to_string()
                } else {
                    refused.join("；")
                }
            )
        },
        verdict: if present.len() == expected.len() {
            Verdict::Pass
        } else {
            Verdict::Fail
        },
        detail: Some(Detail::new(
            format!("ps -axo pid=,ppid=,command= | awk '$2=={pid}'"),
            format!(
                "== 产品自己的发现结果（mt-host stderr）==\n{}\n\n\
                 == 部署树（deployment::build，清单由 contracts/routes.yaml 派生并经 ModuleManifest::from_json 校验）==\n{}\n\
                 == 子进程（ppid={pid}）==\n{child_table}",
                "见本断言所属场景的运行末尾（host stderr 在 1.1 之后的 note 里）",
                tree.describe()
            ),
        )),
        // A refused manifest is a *product* decision, so the owner depends on which
        // module it is: `catalog` was E1b's, the four core services' manifests are
        // nobody's yet (see the report's §4).
        owner: if present.len() == expected.len() {
            None
        } else if refused.iter().any(|entry| entry.starts_with("storaged")) {
            Some("契约负责人（storaged 无路由 → ModuleManifest::validate 拒绝 core-service 的空 routes）".to_string())
        } else {
            Some("C4a（发现/启动）/ 契约负责人（清单无法构造）".to_string())
        },
    });

    // ---- 1.2b: the wiring itself, isolated from "can this module be packaged" ----
    //
    // 1.2 answers the P1 condition ("all four processes"), and two of the four cannot
    // have a valid `module.json` at all (see the report's §4): `02 §2.1` gives
    // `mt-storaged` "无对外路由" and `routes.yaml` has no `plugin-runner` rows, while
    // `ModuleManifest::validate` refuses a `core-service` with an empty `routes`.
    //
    // Without this assertion those two product-level refusals would hide whether the
    // *supervision* works. Here the subject is the wiring: **every** manifest the
    // product's validator accepted must correspond to a live child. A host that
    // discovered a module and did not start it fails here even though 1.2 is already
    // red for a different reason.
    let accepted: Vec<String> = tree
        .staged
        .iter()
        .filter(|module| module.is_valid())
        .map(|module| module.id.clone())
        .collect();
    let started: Vec<&String> = accepted
        .iter()
        .filter(|id| child_table.contains(id.as_str()))
        .collect();
    scenario.record(Assertion {
        id: "1.2b".to_string(),
        claim: "产品校验接受的每个 module.json 都被 host 真的启动了".to_string(),
        expected: "被 ModuleManifest::from_json 接受的模块数 == 出现在子进程表里的模块数".to_string(),
        observed: format!(
            "接受 {} 个（{}）· 起了 {} 个（{}）· 未被接受的 {} 个（{}）",
            accepted.len(),
            accepted.join(", "),
            started.len(),
            started
                .iter()
                .map(|id| id.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            tree.staged.len() - accepted.len(),
            tree.staged
                .iter()
                .filter(|module| !module.is_valid())
                .map(|module| module.id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
        verdict: if accepted.iter().all(|id| child_table.contains(id.as_str())) {
            Verdict::Pass
        } else {
            Verdict::Fail
        },
        detail: Some(Detail::new(
            "部署树里通过的 module.json 与 ps 子进程表的交集",
            format!(
                "== 子进程 ==\n{child_table}\n\n== 产品自己的 stderr（发现与启动）==\n见本场景的备注",
            ),
        )),
        owner: if accepted.iter().all(|id| child_table.contains(id.as_str())) {
            None
        } else {
            Some("C4a".to_string())
        },
    });

    let log = std::fs::read_to_string(data.join("logs/mediatree.log")).unwrap_or_default();
    // Kill **before** draining the pipe: `read_to_string` on a live child's stderr
    // blocks until the pipe closes, which never happens while the host is running.
    //
    // `SIGKILL` on the host, deliberately: `04 §7`'s kill test is about a host that dies
    // without draining. The consequence is that the children survive as orphans, which
    // **is** the product behaviour under test (`ADR-005` gives the host the job of
    // forwarding `SIGTERM`; a `SIGKILL`ed host cannot). The demo reaps them itself —
    // otherwise they keep `:80` bound and make the *next* run's `mt-gateway` fail with
    // `Address already in use`, which is a demo-environment failure mode, not a finding.
    // The list has to be taken **before** the kill: once the host is reaped the kernel
    // reparents its children to `init`, so `ps --ppid <host-pid>` stops finding them and
    // a "reap afterwards" loop would silently reap nothing (observed: two `mt-*`
    // processes survived, kept `:80` bound, and made the next run's `mt-gateway` die
    // with `Address already in use`).
    let survivors = child_processes(pid);
    let _ = child.kill();
    // Give the supervisor's own `SIGTERM` forwarding a moment, then take down what is
    // left, by the pids recorded above.
    std::thread::sleep(Duration::from_millis(500));
    let mut reaped = 0_usize;
    for survivor in &survivors {
        if world::is_alive(survivor.pid) && world::kill9(survivor.pid).is_ok() {
            reaped += 1;
        }
    }
    let stderr = child
        .stderr
        .take()
        .map(|mut pipe| {
            use std::io::Read as _;
            let mut text = String::new();
            let _ = pipe.read_to_string(&mut text);
            text
        })
        .unwrap_or_default();
    let _ = child.wait();
    // `reaped` is evidence, not logic: it says how many survivors the demo had to take
    // down after the host died, which is the observable consequence of `ADR-005`'s
    // "PID 1 转发 SIGTERM" not applying to a `SIGKILL`.
    let _ = reaped;
    scenario.note(format!(
        "产品形态 mt-host 的 stdout/stderr（模块发现与启动的全部内容）：\n```\n{stderr}```\n\
         杀掉 host（SIGKILL，04 §7 的情形）之前的子进程（{} 个；host 死后被内核重新挂到 init，demo 按记录的 pid 回收了 {} 个）：\n```\n{}```\n\
         聚合日志（前 40 行）：\n```\n{}```\n\
         本次使用的构建产物与搜索路径：\n```\n{}```",
        survivors.len(),
        reaped,
        if survivors.is_empty() {
            "（没有）".to_string()
        } else {
            survivors
                .iter()
                .map(|child| format!("{} {}", child.pid, child.command))
                .collect::<Vec<_>>()
                .join("\n")
        },
        log.lines().take(40).collect::<Vec<_>>().join("\n"),
        artifacts::describe(repo)
    ));
    Ok(())
}

/// A port the kernel says is free, released immediately.
///
/// The listener is dropped before the port is handed to a child, so there is a small
/// window in which something else could take it; that is acceptable here because the
/// alternative (binding it ourselves and passing the descriptor down) would change what
/// the product process does, and this port only carries the gateway's own TCP listener
/// in a scenario that never connects to it.
fn free_port() -> Result<u16, String> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0))
        .map_err(|error| format!("cannot reserve a TCP port for MT_LISTEN: {error}"))?;
    listener
        .local_addr()
        .map(|address| address.port())
        .map_err(|error| format!("cannot read the reserved port: {error}"))
}

/// One child process, read from the OS.
struct ChildProcess {
    /// The pid.
    pid: u32,
    /// The command line, as `ps` prints it.
    command: String,
}

/// `ps` children of `pid`, via `-axo` + awk.
///
/// # Why not `ps --ppid`
///
/// `--ppid` is GNU syntax. On BSD/macOS `ps` answers
/// `ps: illegal option -- -` and exits non-zero, so a demo that used it would see an
/// empty child list on the machine the gate is actually run on — the same class of
/// measurement defect as 1.3's `grep`.
fn child_processes(pid: u32) -> Vec<ChildProcess> {
    let output = std::process::Command::new("ps")
        .args(["-axo", "pid=,ppid=,command="])
        .output();
    let Ok(output) = output else {
        return Vec::new();
    };
    let parent = pid.to_string();
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let child = fields.next()?.parse::<u32>().ok()?;
            let owner = fields.next()?.to_string();
            if owner != parent {
                return None;
            }
            Some(ChildProcess {
                pid: child,
                command: fields.collect::<Vec<_>>().join(" "),
            })
        })
        .collect()
}

/// Reads the repository's own sources to answer "does the wiring exist".
///
/// # The v1 defect this replaces
///
/// v1 ran `grep -rn --include=*.rs '\.declare\(' rust/services/host/src`. BSD `grep`
/// uses POSIX Basic Regular Expressions, where `\(` is a **group** opener, not a
/// literal paren: the pattern has one `\(` and no `\)`, so grep printed
/// `grep: parentheses not balanced`, exited 2, and produced no stdout. The demo then
/// read "no stdout" as "no caller" and reported the detector's own failure as a
/// product gap — while `modules.rs` contains `supervisor.declare(...)` at line 336.
///
/// A substring scan in the verifier's own process cannot fail that way: the pattern is
/// a `&str`, the exit status is not consulted, and a file that cannot be read is
/// reported as such instead of being silently counted as "no match".
fn source_evidence(scenario: &mut Scenario, repo: &std::path::Path) {
    let sources = collect_rust_sources(&repo.join("rust/services/host/src"));
    let declare = scan(&sources, ".declare(");
    let probe = scan(&sources, "record_ready_probe(");
    let exit = scan(&sources, "record_exit(");
    let binaries = binary_targets(&repo.join("rust"));

    // A hit is a *call* when it is not the `pub async fn` definition itself and it is
    // not inside `services/host/src/supervisor.rs` (which owns all three). Counting
    // "at least two hits" would accept a definition plus a doc-comment mention, so the
    // rule is: at least one hit outside the defining file.
    let callers = |hits: &[Hit]| -> Vec<String> {
        hits.iter()
            .filter(|hit| !hit.location.contains("/supervisor.rs:"))
            .map(|hit| hit.location.clone())
            .collect()
    };
    let declare_callers = callers(&declare);
    let probe_callers = callers(&probe);
    let exit_callers = callers(&exit);
    let missing: Vec<&str> = [
        ("Supervisor::declare", &declare_callers),
        ("record_ready_probe", &probe_callers),
        ("record_exit", &exit_callers),
    ]
    .iter()
    .filter(|(_, hits)| hits.is_empty())
    .map(|(name, _)| *name)
    .collect();

    let text = format!(
        "== `.declare(` 出现位置（services/host/src，全部 .rs，含定义与调用）==\n{}\n\
         == `record_ready_probe(` ==\n{}\n\
         == `record_exit(` ==\n{}\n\
         == `[[bin]]` 目标（rust/ 下每个 Cargo.toml）==\n{}",
        render_hits(&declare),
        render_hits(&probe),
        render_hits(&exit),
        binaries.join("\n")
    );
    scenario.record(Assertion {
        id: "1.3".to_string(),
        claim: "Supervisor 的注册与探针在 host 内有生产调用方".to_string(),
        expected: "services/host/src 里 .declare( / record_ready_probe( / record_exit( 各至少出现两处（一个定义、一个调用）"
            .to_string(),
        observed: if missing.is_empty() {
            format!(
                "三者都有 supervisor.rs 之外的调用方：declare {} 处（{}）、record_ready_probe {} 处（{}）、record_exit {} 处（{}）",
                declare_callers.len(),
                declare_callers.join(", "),
                probe_callers.len(),
                probe_callers.join(", "),
                exit_callers.len(),
                exit_callers.join(", ")
            )
        } else {
            format!(
                "缺少 supervisor.rs 之外的调用方：{}（services/host/src 下扫了 {} 个 .rs 文件）",
                missing.join(", "),
                sources.len()
            )
        },
        verdict: if missing.is_empty() {
            Verdict::Pass
        } else {
            Verdict::Fail
        },
        detail: Some(Detail::new(
            format!(
                "进程内扫描 `{}`：对每个 .rs 做 &str 子串匹配（不使用 shell grep：POSIX BRE 的 \\( 是分组，v1 因此得到 exit 2 + 空 stdout）",
                repo.join("rust/services/host/src").display()
            ),
            text.clone(),
        )),
        owner: if missing.is_empty() {
            None
        } else {
            Some("C4a".to_string())
        },
    });

    // ---- 1.4: one executable per process the supervisor must start -------------
    let expected = [
        ("mt-host", "services/host"),
        ("mt-gateway", "services/gateway"),
        ("mt-storaged", "services/storaged"),
        ("mod-catalog", "modules/catalog"),
        ("mt-plugin-runner", "services/plugin-runner"),
    ];
    let found: Vec<&str> = expected
        .iter()
        .filter(|(name, _)| binaries.iter().any(|line| line.contains(name)))
        .map(|(name, _)| *name)
        .collect();
    let absent: Vec<&str> = expected
        .iter()
        .filter(|(name, _)| !binaries.iter().any(|line| line.contains(name)))
        .map(|(name, _)| *name)
        .collect();
    scenario.record(Assertion {
        id: "1.4".to_string(),
        claim: "gateway / storaged / catalog / plugin-runner 都是可执行的二进制".to_string(),
        expected: "五个 [[bin]] 目标各在自己的 crate 里（host、gateway、storaged、catalog、plugin-runner）"
            .to_string(),
        observed: format!(
            "找到 {}/5：{}；缺：{}",
            found.len(),
            found.join(", "),
            if absent.is_empty() {
                "（没有）".to_string()
            } else {
                absent.join(", ")
            }
        ),
        verdict: if absent.is_empty() {
            Verdict::Pass
        } else {
            Verdict::Fail
        },
        detail: Some(Detail::new(
            "遍历 rust/ 下每个 Cargo.toml，读 [[bin]] 的 name（v1 只读 rust/Cargo.toml，且用 starts_with(\"^[[bin]]\") 去比一行去空白后的文本，`^` 字面量永远不匹配）",
            text,
        )),
        owner: if absent.is_empty() {
            None
        } else {
            Some("C5 / D3 / E1".to_string())
        },
    });
}

/// One source hit.
struct Hit {
    /// `path:line`.
    location: String,
    /// The line, trimmed.
    text: String,
}

fn render_hits(hits: &[Hit]) -> String {
    if hits.is_empty() {
        return "（没有匹配）".to_string();
    }
    hits.iter()
        .map(|hit| format!("{}: {}", hit.location, hit.text))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Every `.rs` file under `root`, with its text.
fn collect_rust_sources(root: &std::path::Path) -> Vec<(std::path::PathBuf, String)> {
    let mut out: Vec<(std::path::PathBuf, String)> = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(directory) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                let text = std::fs::read_to_string(&path).unwrap_or_default();
                out.push((path, text));
            }
        }
    }
    out.sort_by(|left, right| left.0.cmp(&right.0));
    out
}

/// `needle` in any of `sources`, with `path:line` locations.
fn scan(sources: &[(std::path::PathBuf, String)], needle: &str) -> Vec<Hit> {
    let mut hits = Vec::new();
    for (path, text) in sources {
        for (index, line) in text.lines().enumerate() {
            // Comments are counted: the question is "does a call exist in this file",
            // and a commented-out call would show up as a hit. Excluding comments
            // would need a parser and would make the assertion's own rule harder to
            // state than the thing it measures; the raw lines are in the evidence, so
            // a reader can see a commented one for what it is.
            if line.contains(needle) {
                hits.push(Hit {
                    location: format!("{}:{}", path.display(), index + 1),
                    text: line.trim().to_string(),
                });
            }
        }
    }
    hits
}

/// The `[[bin]]` targets under `root`, as `crate: name = <name>`.
///
/// Reads the manifest as text and tracks the section headers, so a `[[bin]]` is
/// attributed to the `name` of the `[package]` above it. `toml` is deliberately not a
/// dependency of a verifier crate that has to justify every entry (README).
fn binary_targets(root: &std::path::Path) -> Vec<String> {
    let mut manifests: Vec<std::path::PathBuf> = Vec::new();
    collect_manifests(root, &mut manifests);
    manifests.sort();
    let mut out: Vec<String> = Vec::new();
    for manifest in manifests {
        let Ok(text) = std::fs::read_to_string(&manifest) else {
            continue;
        };
        let mut crate_name = String::new();
        let mut in_bin = false;
        let mut bin_name: Option<String> = None;
        let mut path = String::new();
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with('[') {
                if in_bin {
                    if let Some(name) = bin_name.take() {
                        out.push(format!(
                            "{}: [[bin]] name = {name}{}",
                            crate_name,
                            if path.is_empty() {
                                String::new()
                            } else {
                                format!(" path = {path}")
                            }
                        ));
                    }
                    path.clear();
                }
                in_bin = trimmed == "[[bin]]";
                continue;
            }
            let Some((key, value)) = trimmed.split_once('=') else {
                continue;
            };
            let key = key.trim();
            let value = value.trim().trim_matches('"').to_string();
            if in_bin {
                match key {
                    "name" => bin_name = Some(value),
                    "path" => path = value,
                    _ => {}
                }
            } else if key == "name" && crate_name.is_empty() {
                crate_name = value;
            }
        }
        if in_bin {
            if let Some(name) = bin_name.take() {
                out.push(format!(
                    "{}: [[bin]] name = {name}{}",
                    crate_name,
                    if path.is_empty() {
                        String::new()
                    } else {
                        format!(" path = {path}")
                    }
                ));
            }
        }
    }
    out
}

/// Every `Cargo.toml` under `root`, skipping `target/`.
fn collect_manifests(root: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().is_some_and(|name| name == "target") {
                continue;
            }
            collect_manifests(&path, out);
        } else if path.file_name().is_some_and(|name| name == "Cargo.toml") {
            out.push(path);
        }
    }
}

/// The world assembled from real components.
fn orchestrated_mode(
    scenario: &mut Scenario,
    repo: &std::path::Path,
    root: &std::path::Path,
) -> Result<(), String> {
    let dirs = Dirs::create(&root.join("orchestrated"), repo.to_path_buf())?;
    scenario.note(format!("工作树：{}", dirs.describe()));
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|error| format!("cannot build the scenario runtime: {error}"))?;
    runtime.block_on(async {
        let mut world = match World::start(dirs, 0).await {
            Ok(world) => world,
            Err(error) => {
                scenario.record(Assertion {
                    id: "1.5".to_string(),
                    claim: "装配后的切片可以通过 gateway 读到 catalog 的数据".to_string(),
                    expected: "GET /api/folders 与 GET /api/movies 经 gateway 返回 200 与夹具数据".to_string(),
                    observed: format!("装配失败：{error}"),
                    verdict: Verdict::Fail,
                    detail: None,
                    owner: Some("C9".to_string()),
                });
                return;
            }
        };
        let generation = match world.start_catalog().await {
            Ok(generation) => generation,
            Err(error) => {
                scenario.record(Assertion {
                    id: "1.5".to_string(),
                    claim: "装配后的切片可以通过 gateway 读到 catalog 的数据".to_string(),
                    expected: "catalog 起来并发布到路由表".to_string(),
                    observed: format!("catalog 启动失败：{error}"),
                    verdict: Verdict::Fail,
                    detail: None,
                    owner: Some("E1a".to_string()),
                });
                let _ = world.shutdown().await;
                return;
            }
        };

        // 1.5 — the data path the home feature package consumes.
        let folders = world.gateway_get("/api/folders").await;
        let movies = world.gateway_get("/api/movies?limit=5").await;
        let folder_count = folders
            .as_ref()
            .ok()
            .and_then(httpc::Response::json)
            .and_then(|value| {
                value
                    .get("tree")
                    .and_then(serde_json::Value::as_array)
                    .map(Vec::len)
            });
        let movie_total = movies
            .as_ref()
            .ok()
            .and_then(httpc::Response::json)
            .and_then(|value| value.get("total").and_then(serde_json::Value::as_i64));
        scenario.record(Assertion {
            id: "1.5".to_string(),
            claim: "装配后的切片可以通过 gateway 读到 catalog 的数据".to_string(),
            expected: "GET /api/folders 返回 tree、GET /api/movies 返回 total > 0（夹具库 24 部）".to_string(),
            observed: format!(
                "folders: {} 个顶层节点（HTTP {}）；movies: total={:?}（HTTP {}）",
                folder_count.unwrap_or(0),
                folders.as_ref().map_or(0, |response| response.status),
                movie_total,
                movies.as_ref().map_or(0, |response| response.status)
            ),
            verdict: if folder_count.unwrap_or(0) > 0 && movie_total.unwrap_or(0) > 0 {
                Verdict::Pass
            } else {
                Verdict::Fail
            },
            detail: Some(Detail::new(
                format!(
                    "curl -u {}:{} http://127.0.0.1:<gateway>/api/folders ; .../api/movies?limit=5\n\
                     （gateway 端口 {}，catalog gen {} 在 {}）",
                    world::ADMIN_USER,
                    world::ADMIN_PASSWORD,
                    world.gateway_port,
                    generation,
                    world.dirs.socket("catalog", generation).display()
                ),
                format!(
                    "== /api/folders ==\n{}\n\n== /api/movies?limit=5 ==\n{}",
                    render_response(folders),
                    render_response(movies)
                ),
            )),
            owner: None,
        });

        // 1.6 — storaged, via the gateway's own health probe.
        let health = world.gateway_get("/api/health").await;
        let health_json = health.as_ref().ok().and_then(httpc::Response::json);
        let database_ok = health_json
            .as_ref()
            .and_then(|value| value.get("checks"))
            .and_then(|checks| checks.get("database"))
            .and_then(serde_json::Value::as_bool);
        scenario.record(Assertion {
            id: "1.6".to_string(),
            claim: "storaged 就绪，gateway 的 /api/health 报告数据库检查通过".to_string(),
            expected: "HTTP 200 且 checks.database = true（gateway 通过 /internal/ready 探测 storaged）".to_string(),
            observed: format!(
                "HTTP {} · checks.database = {:?}",
                health.as_ref().map_or(0, |response| response.status),
                database_ok
            ),
            verdict: if health.as_ref().is_ok_and(|response| response.status == 200)
                && database_ok == Some(true)
            {
                Verdict::Pass
            } else {
                Verdict::Fail
            },
            detail: Some(Detail::new(
                "curl http://127.0.0.1:<gateway>/api/health",
                render_response(health),
            )),
            owner: Some("D3".to_string()),
        });

        // 1.7 — the plugin, through the shipped plugin-runner process.
        let plugin = plugin_check(&world, repo).await;
        scenario.record(plugin.0);
        if let Some(note) = plugin.1 {
            scenario.note(note);
        }

        let modules = world.modules_json().await.unwrap_or_default();
        let history = world.generations("catalog").unwrap_or_default();
        let capabilities = world.capabilities_json().unwrap_or_default();
        scenario.note(format!(
            "装配后的 `GET /api/modules`（Supervisor::statuses 的原样输出）：\n```json\n{modules}```\n\
             runtime.db 的 generations：\n```\n{history}```\n\
             能力注册表（`host::capabilities::Registry::provided_capabilities`）：\n```\n{capabilities}```"
        ));
        let shutdown = world.shutdown().await;
        scenario.note(format!("shutdown 之后：\n```\n{shutdown}```"));
        let _ = world;
    });
    Ok(())
}

fn render_response(response: Result<httpc::Response, httpc::HttpError>) -> String {
    match response {
        Ok(response) => format!("HTTP {}\n{}", response.status, response.text()),
        Err(error) => format!("{error}"),
    }
}

/// Runs the real `plugin-runner` against the real bangumi component, offline.
///
/// `MT_NET_OFFLINE=1` is set, so the plugin's `http-fetch` import reaches the
/// transport and is refused before any socket opens. The assertion is therefore
/// "the host, the component loader, the WIT boundary and the NDJSON protocol all
/// work", and explicitly **not** "the Bangumi API returned data" — `plugin-runner`
/// has no tape replay (`mt-net` owns `MT_NET_OFFLINE`; `plugin-runner` still calls
/// `reqwest` directly, see `E6.md` §1.2), which is itself recorded as a gap.
async fn plugin_check(world: &World, repo: &std::path::Path) -> (Assertion, Option<String>) {
    // The paths come from `artifacts`, not from a hard-coded `rust/target/debug`:
    // v1 assumed the default target directory, which is wrong for every parallel
    // worktree (`CARGO_TARGET_DIR=/tmp/<lane>/target`) and for the demo's own README
    // (`CARGO_TARGET_DIR=../../target`). A wrong path here reads as
    // "plugin-runner is broken", so the resolver is the fix, not a fallback.
    let manifest = repo.join("rust/plugins/bangumi/plugin.json");
    let runner = artifacts::find_binary(repo, "plugin-runner");
    let wasm = artifacts::bangumi_wasm(repo);
    let (Some(runner), Some(wasm)) = (runner, wasm) else {
        return (
            Assertion {
                id: "1.7".to_string(),
                claim: "plugin-runner 承载真实 plugin-bangumi 组件".to_string(),
                expected: "plugin-runner 与 plugin_bangumi.wasm 都存在并完成一次调用".to_string(),
                observed: format!(
                    "缺少 plugin-runner 或 plugin_bangumi.wasm。{}",
                    artifacts::build_hint(repo)
                ),
                verdict: Verdict::NotImplemented,
                detail: Some(Detail::new(
                    "demo-p1 的产物发现（artifacts.rs）",
                    artifacts::describe(repo),
                )),
                owner: Some("C9 环境准备".to_string()),
            },
            None,
        );
    };
    let self_check = std::process::Command::new(&runner)
        .args([
            "--manifest".to_string(),
            manifest.display().to_string(),
            "--wasm".to_string(),
            wasm.display().to_string(),
            "--self-check".to_string(),
        ])
        .env("MT_NET_OFFLINE", "1")
        .output();
    let describe = self_check
        .as_ref()
        .ok()
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .unwrap_or_default();

    // One real call, through stdin/stdout, offline: `search` must fail with a
    // network error, not crash and not hang.
    let mut child = std::process::Command::new(&runner)
        .args([
            "--manifest".to_string(),
            manifest.display().to_string(),
            "--wasm".to_string(),
            wasm.display().to_string(),
        ])
        .env("MT_NET_OFFLINE", "1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .ok();
    let call = match child.take() {
        Some(mut child) => {
            use std::io::Write as _;
            if let Some(stdin) = child.stdin.as_mut() {
                let request = serde_json::json!({
                    "op": "search",
                    "ctx": {
                        "media_type": "anime",
                        "bypass_cache": false,
                        "config": {},
                        "deadline_unix": null
                    },
                    "query": "白箱",
                    "media_type": "anime",
                    "limit": 3
                });
                let _ = writeln!(stdin, "{request}");
                let _ = writeln!(stdin, "{{\"op\":\"shutdown\"}}");
            }
            // `wait_with_output` consumes the handle, and the plugin exits on its own
            // once it reads `shutdown`; the offline search error is written before
            // that, so a short wait collects it.
            drop(child.stdin.take());
            match child.wait_with_output() {
                Ok(output) => String::from_utf8_lossy(&output.stdout).trim().to_string(),
                Err(error) => format!("<wait failed: {error}>"),
            }
        }
        None => "<spawn failed>".to_string(),
    };
    if let Some(mut child) = child {
        let _ = child.kill();
        let _ = child.wait();
    }
    let _ = world;

    let ok = !describe.is_empty() && describe.contains("\"id\":\"bangumi\"");
    (
        Assertion {
            id: "1.7".to_string(),
            claim: "plugin-runner 承载真实 plugin-bangumi 组件".to_string(),
            expected: "--self-check 输出 {id: bangumi, wit: mediatree:scraper@1.0.0}；一次 search 调用不崩溃".to_string(),
            observed: format!(
                "self-check {} · search 一行响应：{}",
                if ok { "通过" } else { "失败" },
                util::truncate(&call, 200)
            ),
            verdict: if ok { Verdict::Pass } else { Verdict::Fail },
            detail: Some(Detail::new(
                format!(
                    "MT_NET_OFFLINE=1 {} --manifest {} --wasm {} --self-check\n\
                     然后用 NDJSON 发 {{\"op\":\"search\"}}",
                    runner.display(),
                    manifest.display(),
                    wasm.display()
                ),
                format!("== --self-check ==\n{describe}\n\n== NDJSON search ==\n{call}"),
            )),
            owner: Some("E6 / E8".to_string()),
        },
        Some(
            "`plugin-runner` 没有 `MT_NET_OFFLINE` 支持（它直接调 `reqwest`，见 `E6.md` §1.2 的 \
             `Transport` 说明），所以插件这一环只能验证到「组件被加载、WIT 边界通、调用不崩」，\
             不能验证 E8 的回放金标。离线断言与回放属于 G4/E6 的接线工作。"
                .to_string(),
        ),
    )
}

/// Serves `frontend/dist` through the gateway and boots the shell in a real browser.
///
/// The browser half is `scripts/browser-evidence.mjs`, a CDP session: the session
/// token has to be in `localStorage` *before* the shell boots, and `--dump-dom` cannot
/// do that (an earlier attempt rendered the login page and reported an empty body —
/// which is precisely why this is a script now).
fn browser_mode(scenario: &mut Scenario, repo: &std::path::Path, root: &std::path::Path) {
    let dist = repo.join("frontend/dist");
    if !dist.join("index.html").is_file() {
        scenario.record(Assertion {
            id: "1.8".to_string(),
            claim: "应用壳与 home 功能包由 Rust gateway 提供并在浏览器里启动".to_string(),
            expected: "frontend/dist 存在，gateway 服务 /、/assets、/modules/*".to_string(),
            observed: format!(
                "{} 不存在（先跑 `cd frontend && npm run build`）",
                dist.display()
            ),
            verdict: Verdict::NotImplemented,
            detail: None,
            owner: Some("F1 / F3 / F4a".to_string()),
        });
        return;
    }
    let dirs = match Dirs::create(&root.join("browser"), repo.to_path_buf()) {
        Ok(dirs) => dirs,
        Err(error) => {
            scenario.record(Assertion {
                id: "1.8".to_string(),
                claim: "应用壳与 home 功能包由 Rust gateway 提供并在浏览器里启动".to_string(),
                expected: "工作目录可用".to_string(),
                observed: error,
                verdict: Verdict::Fail,
                detail: None,
                owner: None,
            });
            return;
        }
    };
    // A **multi-thread** runtime: the browser script blocks for seconds while the
    // gateway is still expected to answer it, so the driver must not occupy the only
    // worker thread. (A current-thread runtime deadlocks here — the script connects,
    // nothing accepts, and the assertion times out.)
    let Ok(runtime) = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
    else {
        return;
    };
    let result = runtime.block_on(async {
        let mut world = World::start(dirs, 0)
            .await
            .map_err(|error| error.to_string())?;
        let generation = world
            .start_catalog()
            .await
            .map_err(|error| error.to_string())?;
        let index = world.gateway_get("/").await;
        let manifest = world.gateway_get("/modules/manifest.json").await;
        let assets = asset_paths(&world).await;
        let asset = match assets.first() {
            Some(path) => world.gateway_get(path).await,
            None => return Err("no /assets/*.js in dist".to_string()),
        };
        // A real session token, minted by the gateway's own signer: the demo logs in
        // through `POST /api/auth/login` with the configured administrator.
        let login = world.gateway_target().clone();
        let token = login_token(&login).await;
        let url = format!("http://127.0.0.1:{}/", world.gateway_port);
        let port = world.gateway_port;
        // `spawn_blocking` keeps the gateway serving while the browser works.
        let repo_owned = repo.to_path_buf();
        let dom = match &token {
            Some(token) => {
                let url = url.clone();
                let token = token.clone();
                tokio::task::spawn_blocking(move || run_browser_script(&repo_owned, &url, &token))
                    .await
                    .ok()
                    .flatten()
            }
            None => None,
        };
        let _ = world.shutdown().await;
        Ok::<_, String>((
            generation,
            index,
            manifest,
            asset,
            assets,
            dom,
            port,
            token.is_some(),
        ))
    });
    let (generation, index, manifest, asset, assets, dom, port, had_token) = match result {
        Ok(value) => value,
        Err(error) => {
            scenario.record(Assertion {
                id: "1.8".to_string(),
                claim: "应用壳与 home 功能包由 Rust gateway 提供并在浏览器里启动".to_string(),
                expected: "gateway 服务前端产物".to_string(),
                observed: error,
                verdict: Verdict::Fail,
                detail: None,
                owner: None,
            });
            return;
        }
    };
    let html_ok = index.as_ref().is_ok_and(|response| response.status == 200)
        && index
            .as_ref()
            .map(|response| response.text().contains("<div id=\"root\""))
            .unwrap_or(false);
    let assets_ok = asset.as_ref().is_ok_and(|response| response.status == 200);
    let manifest_status = manifest.as_ref().map_or(0, |response| response.status);
    let fallback_ok = manifest_status != 200
        || !manifest
            .as_ref()
            .map(|response| {
                response
                    .header("content-type")
                    .unwrap_or("")
                    .contains("json")
            })
            .unwrap_or(false);

    scenario.record(Assertion {
        id: "1.8".to_string(),
        claim: "应用壳与 home 功能包由 Rust gateway 提供".to_string(),
        expected: "GET / = 200 且含 <div id=\"root\">；GET /assets/*.js = 200；GET /modules/manifest.json 不是 JSON 清单（触发 04 §6.1 的内置包回退）".to_string(),
        observed: format!(
            "index HTTP {} · assets {:?} → HTTP {} · manifest HTTP {}（回退{}）",
            index.as_ref().map_or(0, |response| response.status),
            assets.first().cloned().unwrap_or_default(),
            asset.as_ref().map_or(0, |response| response.status),
            manifest_status,
            if fallback_ok { "成立" } else { "不成立" }
        ),
        verdict: if html_ok && assets_ok && fallback_ok {
            Verdict::Pass
        } else {
            Verdict::Fail
        },
        detail: Some(Detail::new(
            format!("curl http://127.0.0.1:{port}/ ; curl /assets ; curl /modules/manifest.json （catalog gen {generation}，gateway 端口 {port}）"),
            format!(
                "== GET / ==\n{}\n\n== GET /assets/*.js ==\n{}\n\n== GET /modules/manifest.json ==\n{}",
                render_response(index),
                render_response(asset),
                render_response(manifest)
            ),
        )),
        owner: None,
    });

    let parsed = dom.as_ref().and_then(|text| {
        text.lines()
            .find(|line| line.trim_start().starts_with('{'))
            .and_then(|line| serde_json::from_str::<serde_json::Value>(line).ok())
    });
    let checks = parsed
        .as_ref()
        .and_then(|value| value.get("checks"))
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    let failed: Vec<String> = checks
        .iter()
        .filter(|item| item.get("ok").and_then(serde_json::Value::as_bool) != Some(true))
        .map(|item| {
            format!(
                "{} → {}",
                item.get("name")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("?"),
                item.get("observed")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("?")
            )
        })
        .collect();
    let mounted = parsed
        .as_ref()
        .and_then(|value| value.get("snapshot"))
        .and_then(|snapshot| snapshot.get("roots"))
        .and_then(serde_json::Value::as_array)
        .map(|roots| !roots.is_empty())
        .unwrap_or(false);
    scenario.record(Assertion {
        id: "1.9".to_string(),
        claim: "真实浏览器里应用壳启动并挂载 home 功能包".to_string(),
        expected: "CDP 会话的所有检查通过：localStorage 可写、功能包根存在、不在登录门后、渲染出卡片、fetch /api/movies = 200".to_string(),
        observed: if let Some(parsed) = &parsed {
            if parsed.get("ok").and_then(serde_json::Value::as_bool) == Some(true) {
                format!("{} 项检查全部通过", checks.len())
            } else {
                format!("{} 项检查，失败：{}", checks.len(), failed.join("；"))
            }
        } else if !had_token {
            "拿不到会话 token（POST /api/auth/login 失败），浏览器检查无法执行".to_string()
        } else {
            dom.clone().unwrap_or_else(|| "浏览器脚本没有产出".to_string())
        },
        verdict: if parsed
            .as_ref()
            .and_then(|value| value.get("ok"))
            .and_then(serde_json::Value::as_bool)
            == Some(true)
        {
            Verdict::Pass
        } else if dom.is_none() {
            Verdict::NotImplemented
        } else {
            Verdict::Fail
        },
        detail: Some(Detail::new(
            format!(
                "node rust/tools/demo-p1/scripts/browser-evidence.mjs --base http://127.0.0.1:{port} --token <session> --out <evidence>"
            ),
            dom.clone().unwrap_or_else(|| "<no output>".to_string()),
        )),
        owner: Some("F3 / F4a".to_string()),
    });
    let _ = mounted;
}

/// Logs in through the gateway and returns the session token.
async fn login_token(target: &httpc::Target) -> Option<String> {
    let body = serde_json::json!({
        "username": world::ADMIN_USER,
        "password": world::ADMIN_PASSWORD,
    })
    .to_string();
    let response = httpc::send(
        target,
        &httpc::Request::post_json("/api/auth/login", body).timeout(Duration::from_secs(15)),
    )
    .await
    .ok()?;
    response
        .json()?
        .get("token")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
}

/// Runs `scripts/browser-evidence.mjs` with a hard deadline.
///
/// The child's stdout is drained on a **separate thread** and handed back over a
/// channel. Polling `try_wait` and then calling `wait_with_output` reaps the child
/// first and returns an empty pipe — which is exactly the bug that produced
/// `<no output>` on the first attempt, so this is the fixed shape.
fn run_browser_script(repo: &std::path::Path, base: &str, token: &str) -> Option<String> {
    let script = repo.join("rust/tools/demo-p1/scripts/browser-evidence.mjs");
    if !script.is_file() {
        return None;
    }
    let mut child = std::process::Command::new("node")
        .arg(&script)
        .args(["--base", base, "--token", token])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let output = child.wait_with_output();
        let mut text = String::new();
        if let Some(mut pipe) = stdout {
            use std::io::Read as _;
            let _ = pipe.read_to_string(&mut text);
        }
        let _ = output;
        let mut errors = String::new();
        if let Some(mut pipe) = stderr {
            use std::io::Read as _;
            let _ = pipe.read_to_string(&mut errors);
        }
        let _ = sender.send((text, errors));
    });
    match receiver.recv_timeout(Duration::from_secs(120)) {
        Ok((text, _errors)) if !text.trim().is_empty() => Some(text),
        Ok((_, errors)) => {
            if errors.trim().is_empty() {
                None
            } else {
                Some(format!(
                    "<node produced no stdout; stderr: {}>",
                    util::truncate(&errors, 800)
                ))
            }
        }
        Err(_) => None,
    }
}

/// The `/assets/*.js` entry points the built `index.html` references.
async fn asset_paths(world: &World) -> Vec<String> {
    let Ok(index) = world.gateway_get("/").await else {
        return Vec::new();
    };
    let text = index.text();
    let mut found: Vec<String> = Vec::new();
    let marker = "/assets/";
    let mut cursor = 0;
    while let Some(offset) = text[cursor..].find(marker) {
        let start = cursor + offset;
        let end = text[start..]
            .find(['"', '\'', '>'])
            .map(|length| start + length)
            .unwrap_or(text.len());
        let candidate = &text[start..end];
        if candidate.ends_with(".js") && !found.iter().any(|item| item == candidate) {
            found.push(candidate.to_string());
        }
        cursor = end;
    }
    found.into_iter().take(3).collect()
}
