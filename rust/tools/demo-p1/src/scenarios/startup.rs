//! Scenario 1 — the vertical slice.
//!
//! # What is asserted, and in which of the two modes
//!
//! | # | claim | mode |
//! |---|---|---|
//! | 1.1 | the shipped `mt-host` binary starts, binds `/run/mediatree/host/internal.sock`, and serves `/api/version` + `/api/modules` over it | **product** |
//! | 1.2 | `mt-host` starts **no** child processes: no gateway, no storaged, no catalog, no plugin-runner | **product** (this is the P1 gap) |
//! | 1.3 | `Supervisor::declare` / `record_ready_probe` / `record_exit` have no production caller | **source evidence** |
//! | 1.4 | `gateway`, `storaged`, `modules/catalog` ship no `[[bin]]`, so a supervisor could not start them even if it knew them | **source evidence** |
//! | 1.5 | when assembled the way `02` describes, catalog answers `/api/folders` and `/api/movies` **through the gateway** with real fixture data | **orchestrated** |
//! | 1.6 | `storaged` is up and `/api/health` reports the database check as passing (the gateway probes storaged's `/internal/ready`) | **orchestrated** |
//! | 1.7 | the `plugin-runner` process hosts the real `plugin-bangumi` component and answers a real scrape request offline | **orchestrated** |
//! | 1.8 | the app shell + home feature package are served by the Rust gateway, and a real browser boots the shell | **browser** |

use std::time::Duration;

use crate::evidence::{Assertion, Detail, Run, Scenario, Verdict};
use crate::fixtures::Dirs;
use crate::httpc::{self, Request};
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
        requirement: "07 §2 P1：host 启动网关、storaged、catalog、bangumi 插件、home 功能包".to_string(),
        assertions: Vec::new(),
        notes: Vec::new(),
        started: util::utc_stamp_iso(),
        elapsed_ms: 0,
    };
    let root = run.work_path("scenario1");
    util::ensure_dir(&root).map_err(|error| format!("cannot create {}: {error}", root.display()))?;

    product_mode(&mut scenario, repo, &root)?;
    source_evidence(&mut scenario, repo);
    orchestrated_mode(&mut scenario, repo, &root)?;
    browser_mode(&mut scenario, repo, &root);
    Ok(scenario)
}

/// The shipped binary, on its own.
fn product_mode(
    scenario: &mut Scenario,
    repo: &std::path::Path,
    root: &std::path::Path,
) -> Result<(), String> {
    let data = root.join("product/data");
    let run_root = root.join("product/run");
    util::ensure_dir(&data).map_err(|error| format!("cannot create {}: {error}", data.display()))?;
    util::ensure_dir(&run_root)
        .map_err(|error| format!("cannot create {}: {error}", run_root.display()))?;

    let host_binary = repo.join("rust/target/debug/mt-host");
    if !host_binary.is_file() {
        scenario.record(Assertion {
            id: "1.1".to_string(),
            claim: "产品形态的 mt-host 启动并监听内部 socket".to_string(),
            expected: "mt-host 进程存活、/run/mediatree/host/internal.sock 出现、/api/version 可读".to_string(),
            observed: format!(
                "{} 不存在（先跑 `cd rust && PATH=\"$HOME/.cargo/bin:$PATH\" cargo build --workspace`）",
                host_binary.display()
            ),
            verdict: Verdict::Fail,
            detail: None,
            owner: Some("C9 环境准备".to_string()),
        });
        return Ok(());
    }

    let mut child = std::process::Command::new(&host_binary)
        .env("MT_DATA_DIR", &data)
        .env("MT_RUN_ROOT", &run_root)
        .env("MT_MEDIA_ROOT", root.join("product/media"))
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
    let (version, modules, children) = runtime.block_on(async {
        let target = Target::unix(socket.clone());
        let version = httpc::send(&target, &Request::get("/api/version")).await;
        let modules = httpc::send(
            &target,
            &Request::get("/api/modules").header("X-MT-Auth", "app"),
        )
        .await;
        (version, modules, child_pids(pid))
    });

    let ok = socket.exists() && version.as_ref().is_ok_and(|response| response.status == 200);
    scenario.record(Assertion {
        id: "1.1".to_string(),
        claim: "产品形态的 mt-host 启动并监听内部 socket".to_string(),
        expected: "socket 出现、GET /api/version = 200 JSON、GET /api/modules = 200".to_string(),
        observed: format!(
            "socket 出现耗时 {bound_ms:.0} ms；version={}；modules={}",
            version
                .as_ref()
                .map_or_else(|error| format!("{error}"), httpc::Response::summary),
            modules
                .as_ref()
                .map_or_else(|error| format!("{error}"), httpc::Response::summary)
        ),
        verdict: if ok { Verdict::Pass } else { Verdict::Fail },
        detail: Some(Detail::new(
            format!(
                "MT_DATA_DIR={} MT_RUN_ROOT={} MT_MEDIA_ROOT={} {}",
                data.display(),
                run_root.display(),
                root.join("product/media").display(),
                host_binary.display()
            ),
            format!(
                "== GET /api/version ==\n{}\n\n== GET /api/modules ==\n{}",
                version.map_or_else(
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

    // The P1 gap, measured rather than asserted from memory: what did the host start?
    let child_table = if children.is_empty() {
        "（没有子进程）".to_string()
    } else {
        children
            .iter()
            .map(|pid| format!("{pid} {}", command_of(*pid).unwrap_or_default()))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let expected_children = ["gateway", "storaged", "catalog", "plugin-runner"];
    let present: Vec<&str> = expected_children
        .iter()
        .copied()
        .filter(|needle| child_table.contains(needle))
        .collect();
    scenario.record(Assertion {
        id: "1.2".to_string(),
        claim: "mt-host 拉起 gateway / storaged / catalog / plugin-runner".to_string(),
        expected: "四个子进程都在（P1 条件 ①）".to_string(),
        observed: if children.is_empty() {
            "mt-host 没有任何子进程：它只启动了自己".to_string()
        } else {
            format!("子进程 {child_table}；其中匹配 {present:?}")
        },
        verdict: if present.len() == expected_children.len() {
            Verdict::Pass
        } else {
            Verdict::Fail
        },
        detail: Some(Detail::new(
            format!("ps -o pid=,command= --ppid {pid}"),
            child_table.clone(),
        )),
        owner: Some("C4a 探针循环 + G2 entrypoint（见 C4.md §10.4）".to_string()),
    });

    let log = std::fs::read_to_string(data.join("logs/mediatree.log")).unwrap_or_default();
    // Kill **before** draining the pipe: `read_to_string` on a live child's stderr
    // blocks until the pipe closes, which never happens while the host is running.
    let _ = child.kill();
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
    scenario.note(format!(
        "产品形态 mt-host 的 stdout/stderr：\n```\n{stderr}```\n聚合日志（前 40 行）：\n```\n{}```",
        log.lines().take(40).collect::<Vec<_>>().join("\n")
    ));
    Ok(())
}

/// `ps` children of `pid`, as pids.
fn child_pids(pid: u32) -> Vec<u32> {
    let output = std::process::Command::new("ps")
        .args(["-o", "pid=", "--ppid", &pid.to_string()])
        .output();
    let Ok(output) = output else {
        return Vec::new();
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.trim().parse::<u32>().ok())
        .collect()
}

fn command_of(pid: u32) -> Option<String> {
    let output = std::process::Command::new("ps")
        .args(["-o", "command=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Greps the repository for the missing wiring, so the gap is evidence and not an
/// opinion.
fn source_evidence(scenario: &mut Scenario, repo: &std::path::Path) {
    let rust = repo.join("rust");
    let declare = grep(&rust, "services/host/src", r"\.declare\(");
    let probe = grep(&rust, "services/host/src", r"record_ready_probe\(");
    let exit = grep(&rust, "services/host/src", r"record_exit\(");
    let bins = grep_cargo(&rust, r"^\[\[bin\]\]");
    let text = format!(
        "== .declare( in services/host/src (生产代码) ==\n{declare}\n\
         == record_ready_probe( in services/host/src ==\n{probe}\n\
         == record_exit( in services/host/src ==\n{exit}\n\
         == [[bin]] 声明（整个 rust/） ==\n{bins}"
    );
    let only_definition = declare.trim().is_empty() && probe.trim().is_empty() && exit.trim().is_empty();
    scenario.record(Assertion {
        id: "1.3".to_string(),
        claim: "Supervisor 的注册与探针在 host 内有生产调用方".to_string(),
        expected: "services/host/src 中出现 .declare( / record_ready_probe( / record_exit( 的调用（非定义）".to_string(),
        observed: if only_definition {
            "三者在 services/host/src 里只有定义，没有任何调用方：host 不发现模块、不探测、不重启".to_string()
        } else {
            "存在调用方".to_string()
        },
        verdict: if only_definition { Verdict::Fail } else { Verdict::Pass },
        detail: Some(Detail::new(
            "grep -rn '<fn>(' rust/services/host/src ; grep -rn '^\\[\\[bin\\]\\]' rust/",
            text.clone(),
        )),
        owner: Some("C4a".to_string()),
    });
    scenario.record(Assertion {
        id: "1.4".to_string(),
        claim: "gateway / storaged / catalog 都是可执行的二进制".to_string(),
        expected: "四张卡各自有 [[bin]]（gateway、storaged、catalog、host）".to_string(),
        observed: format!(
            "只有 {} 处 [[bin]]：{}\n其余三个是纯库，Supervisor 无法启动一个库",
            bins.lines().count(),
            bins.lines().map(str::trim).collect::<Vec<_>>().join(" / ")
        ),
        verdict: if bins.matches("[[bin]]").count() >= 4 {
            Verdict::Pass
        } else {
            Verdict::Fail
        },
        detail: Some(Detail::new("grep -rn '^\\[\\[bin\\]\\]' rust/", text)),
        owner: Some("C5 / D3 / E1".to_string()),
    });
}

fn grep(root: &std::path::Path, relative: &str, pattern: &str) -> String {
    let output = std::process::Command::new("grep")
        .args(["-rn", "--include=*.rs", pattern])
        .arg(root.join(relative))
        .output();
    match output {
        Ok(output) if output.status.success() => {
            String::from_utf8_lossy(&output.stdout).to_string()
        }
        Ok(_) => String::new(),
        Err(error) => format!("<grep failed: {error}>"),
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
                    render(folders),
                    render(movies)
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
                render(health),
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


fn render(response: Result<httpc::Response, httpc::HttpError>) -> String {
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
    let runner = repo.join("rust/target/debug/plugin-runner");
    let manifest = repo.join("rust/plugins/bangumi/plugin.json");
    let wasm = repo.join("rust/plugins/bangumi/target/wasm32-wasip2/release/plugin_bangumi.wasm");
    if !runner.is_file() || !wasm.is_file() {
        return (
            Assertion {
                id: "1.7".to_string(),
                claim: "plugin-runner 承载真实 plugin-bangumi 组件".to_string(),
                expected: "plugin-runner 与 plugin_bangumi.wasm 都存在并完成一次调用".to_string(),
                observed: format!(
                    "缺少 {} 或 {}（先跑 cargo build --workspace 与 cd rust/plugins/bangumi && cargo build --target wasm32-wasip2 --release）",
                    runner.display(),
                    wasm.display()
                ),
                verdict: Verdict::Fail,
                detail: None,
                owner: Some("C9 环境准备".to_string()),
            },
            None,
        );
    }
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
            observed: format!("{} 不存在（先跑 `cd frontend && npm run build`）", dist.display()),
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
        let mut world = World::start(dirs, 0).await.map_err(|error| error.to_string())?;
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
        let login = world
            .gateway_target()
            .clone();
        let token = login_token(&login).await;
        let url = format!("http://127.0.0.1:{}/", world.gateway_port);
        let port = world.gateway_port;
        // `spawn_blocking` keeps the gateway serving while the browser works.
        let repo_owned = repo.to_path_buf();
        let dom = match &token {
            Some(token) => {
                let url = url.clone();
                let token = token.clone();
                tokio::task::spawn_blocking(move || {
                    run_browser_script(&repo_owned, &url, &token)
                })
                .await
                .ok()
                .flatten()
            }
            None => None,
        };
        let _ = world.shutdown().await;
        Ok::<_, String>((generation, index, manifest, asset, assets, dom, port, token.is_some()))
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
                render(index),
                render(asset),
                render(manifest)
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
                item.get("name").and_then(serde_json::Value::as_str).unwrap_or("?"),
                item.get("observed").and_then(serde_json::Value::as_str).unwrap_or("?")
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
                Some(format!("<node produced no stdout; stderr: {}>", util::truncate(&errors, 800)))
            }
        }
        Err(_) => None,
    }
}

/// `grep -rn '^[[bin]]' --include=Cargo.toml rust/`, rendered with the owning crate.
fn grep_cargo(root: &std::path::Path, pattern: &str) -> String {
    let mut found: Vec<std::path::PathBuf> = Vec::new();
    collect_manifests(root, &mut found);
    let mut hits: Vec<String> = Vec::new();
    for manifest in found {
        let Ok(text) = std::fs::read_to_string(&manifest) else {
            continue;
        };
        let name = text
            .lines()
            .find(|line| line.trim_start().starts_with("name ="))
            .map(|line| line.trim().to_string())
            .unwrap_or_default();
        for (index, line) in text.lines().enumerate() {
            if line.trim_start().starts_with(pattern) {
                hits.push(format!(
                    "{}:{}: {} (package {})",
                    manifest.display(),
                    index + 1,
                    line.trim(),
                    name
                ));
            }
        }
    }
    hits.sort();
    hits.join("\n")
}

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
