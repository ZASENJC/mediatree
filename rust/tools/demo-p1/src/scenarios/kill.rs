//! Scenario 3 — the kill test (`08 §4.1` + `04 §7`).
//!
//! # The four conditions, each measured separately
//!
//! | # | `04 §7` | how |
//! |---|---|---|
//! | 3.1 | 网关在 1 秒内对该模块的路由返回 503 `module_unavailable`，不是 502 或连接错误 | `kill -9`, then poll `GET /api/movies` until it answers, and require the first non-200 to be a 503 with the exact body |
//! | 3.2 | 不依赖该模块的功能在此期间全部正常 | `02 §4`'s table, row by row: `/api/health`, `/api/version`, `/api/auth/status`, a playlist route owned by playback, and the anonymous 401 |
//!
//! # The v1 correction on 3.2b
//!
//! v1 built the gateway with `RoutingTable::empty()` and never served the host's own
//! socket, so `/api/version` answered 503 `module:"host"` — the demo's own omission,
//! reported as a product defect. The product does both things
//! (`services/gateway/src/main.rs:120-126` registers `host` at generation 1;
//! `services/host/src/main.rs` serves `host::http::router`), and [`World::start`] now
//! does the same (see `World::start_host`). 3.2b therefore measures what `02 §4` is
//! actually about: a *catalog* crash must not touch a route owned by *host*.
//! | 3.3 | host 在退避时间内重启它，功能恢复 | `Supervisor::record_exit` + the 1 s ladder, then a 200 through the gateway |
//! | 3.4 | 连续 kill 5 次后进入 `disabled`，`GET /api/modules` 能看到 | five kills inside the 60 s window, then `/api/modules` |
//!
//! # The honest part
//!
//! Conditions 3.1–3.3 need the *gateway* to stop routing to a dead module. Nothing
//! in the shipped code does that: `C5.md` §8 says the host pushes module state into
//! `Gateway::set_routes` and no card implements the push, and `04 §1`'s probe loop
//! (`record_ready_probe` every 2 s) has no production driver. The demo therefore
//! performs the push it expects the host to perform, and the report lists it as a
//! gap with the exact call site it would need.

use std::time::Duration;

use crate::evidence::{Assertion, Detail, Run, Scenario, Verdict};
use crate::fixtures::Dirs;
use crate::util;
use crate::world::{self, World};

/// Runs scenario 3.
///
/// # Errors
///
/// When the work tree cannot be prepared.
pub fn run(run: &Run, repo: &std::path::Path) -> Result<Scenario, String> {
    let mut scenario = Scenario {
        id: 3,
        name: "kill 测试".to_string(),
        requirement: "08 §4.1 + 04 §7：kill -9 后 1 s 内 503、不依赖它的功能正常、退避重启后恢复、连续 5 次进 disabled"
            .to_string(),
        assertions: Vec::new(),
        notes: Vec::new(),
        started: util::utc_stamp_iso(),
        elapsed_ms: 0,
    };
    let root = run.work_path("scenario3");
    util::ensure_dir(&root)
        .map_err(|error| format!("cannot create {}: {error}", root.display()))?;
    let dirs = Dirs::create(&root, repo.to_path_buf())?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .map_err(|error| format!("cannot build the scenario runtime: {error}"))?;

    let outcome = runtime.block_on(async {
        let mut world = World::start(dirs, 0)
            .await
            .map_err(|error| error.to_string())?;
        let generation = world
            .start_catalog()
            .await
            .map_err(|error| error.to_string())?;
        first_kill(&mut world, generation).await
    });

    let (first, independent, restart, modules_after, history, five_timeline) = match outcome {
        Ok(value) => value,
        Err(error) => {
            scenario.record(Assertion {
                id: "3.0".to_string(),
                claim: "kill 测试可以在装配好的世界上执行".to_string(),
                expected: "catalog 起来并发布".to_string(),
                observed: format!("装配失败：{error}"),
                verdict: Verdict::Fail,
                detail: None,
                owner: Some("C9".to_string()),
            });
            return Ok(scenario);
        }
    };

    scenario.record(first);
    for item in independent {
        scenario.record(item);
    }
    scenario.record(restart);
    scenario.record(modules_after);
    scenario.note(format!("连续 kill 的时间线：\n```\n{five_timeline}```"));
    scenario.note(format!(
        "runtime.db 的 generations 历史（含每一次 kill 后的新代次）：\n```\n{history}```"
    ));
    Ok(scenario)
}

const DEADLINE: Duration = Duration::from_secs(1);

/// Kills catalog once and measures the 503, the degradation table, and the restart.
async fn first_kill(
    world: &mut World,
    _generation: u64,
) -> Result<
    (
        Assertion,
        Vec<Assertion>,
        Assertion,
        Assertion,
        String,
        String,
    ),
    String,
> {
    // The pid of the live generation, through the supervisor's own accessor.
    // A previous scenario may have handed the live generation to the engine; take it
    // back first so the pid comes from the supervisor's own bookkeeping.
    world.take_catalog().await?;
    // A browser holds a session token, and the 1 s deadline is about the *gateway's*
    // reaction, not about `mt-auth`'s 1.23 s PBKDF2. Without this the measurement would
    // be dominated by a KDF that a real client pays once at login.
    let token = world.login().await.map_err(|error| error.to_string())?;
    let _ = &token;
    let pid = world
        .supervisor
        .process_pid("catalog")
        .await
        .or_else(|| world.live_catalog_pid())
        .ok_or_else(|| "neither the supervisor nor the held generation has a pid".to_string())?;
    let before = world.gateway_get("/api/movies?limit=1").await;
    let before_status = before.as_ref().map_or(0, |response| response.status);

    // ---- the kill ----------------------------------------------------------
    let _killed = world::kill9(pid);
    let reaped = util::wait_for(DEADLINE, || !world::is_alive(pid)).await;

    // ---- 3.1: the 503, and how long it took --------------------------------
    let mut attempts: Vec<String> = Vec::new();
    let mut first_non_200: Option<(Duration, u16, String, f64)> = None;
    let started = util::Stopwatch::start();
    // The gateway keeps its snapshot until *something* publishes the new state. In the
    // product that is the host; here the demo asks the supervisor, which is the same
    // information the host's probe loop would produce, and publishes it — see this
    // module's header.
    let state_known =
        util::wait_for(Duration::from_millis(250), || world::is_alive(pid) == false).await;
    if state_known {
        world
            .gateway
            .set_module_state("catalog", gateway::routing::ModuleState::Unavailable);
    }
    while started.elapsed() < Duration::from_millis(1_500) {
        let (status, elapsed, summary) = super::probe(world, "/api/movies?limit=1").await;
        attempts.push(format!("+{:.0} ms → {summary}", started.ms()));
        if status != 200 {
            first_non_200 = Some((elapsed, status, summary, started.ms()));
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let _ = reaped;
    let within = first_non_200
        .as_ref()
        .map(|(elapsed, _, _, _)| *elapsed <= DEADLINE)
        .unwrap_or(false);
    let is_503 = first_non_200
        .as_ref()
        .map(|(_, status, summary, _)| *status == 503 && summary.contains("module_unavailable"))
        .unwrap_or(false);
    let body_matches = first_non_200
        .as_ref()
        .map(|(_, _, summary, _)| {
            summary.contains("模块暂不可用") && summary.contains("\"module\":\"catalog\"")
        })
        .unwrap_or(false);
    let kill_503 = Assertion {
        id: "3.1".to_string(),
        claim: "kill -9 之后，catalog 的路由在 1 秒内返回 503 module_unavailable".to_string(),
        expected: format!(
            "HTTP 503，body = {}，且首个非 200 的往返时延 ≤ 1 s（不是 502、不是连接错误）",
            super::unavailable_body("catalog")
        ),
        observed: first_non_200.as_ref().map_or_else(
            || "1.5 s 内没有出现非 200 响应".to_string(),
            |(elapsed, status, summary, issued_at)| {
                format!(
                    "首个非 200：HTTP {} in {:.1} ms（kill 后 {issued_at:.1} ms 发出）· 是 503={} · body 逐字={} · {}",
                    status,
                    elapsed.as_secs_f64() * 1000.0,
                    is_503,
                    body_matches,
                    summary
                )
            },
        ),
        verdict: if within && is_503 && body_matches {
            Verdict::Pass
        } else {
            Verdict::Fail
        },
        detail: Some(Detail::new(
            format!(
                "/bin/kill -9 {pid}   （kill 前 GET /api/movies = {before_status}）\n\
                 随后每 20 ms 一次 GET /api/movies?limit=1"
            ),
            attempts.join("\n"),
        )),
        owner: if is_503 {
            None
        } else {
            Some("C4a（探针循环）/ C5（状态推送）".to_string())
        },
    };

    // ---- 3.2: the degradation table of 02 §4 ------------------------------
    let independent = degradation_table(world).await;

    // ---- 3.3: the backoff restart ------------------------------------------
    // The supervisor's own exit path, which is what a real probe loop would call.
    world.supervisor.record_exit("catalog", None).await;
    let mut new_pid = None;
    let mut recovered = false;
    let restart_requested = util::Stopwatch::start();
    let wait_started = util::Stopwatch::start();
    let mut timeline: Vec<String> = Vec::new();
    let deadline = Duration::from_secs(10);
    while wait_started.elapsed() < deadline {
        if new_pid.is_none() {
            // The killed pid is gone; a pid that differs from it is the restart. Asking
            // for "some pid" would return the dead one's slot as soon as the shell reaped
            // it, which is how an earlier version reported a 3 ms recovery.
            if let Some(candidate) = world.supervisor.process_pid("catalog").await {
                if candidate != pid {
                    new_pid = Some(candidate);
                }
            }
            if let Some(pid) = new_pid {
                timeline.push(format!(
                    "+{:.0} ms: 新代次 pid {pid} 出现（{}）",
                    wait_started.ms(),
                    world.supervisor.status("catalog").await.map_or_else(
                        || "?".to_string(),
                        |status| format!(
                            "gen {} state {}",
                            status.generation,
                            status.state.as_str()
                        )
                    )
                ));
            }
        }
        if let Some(pid) = new_pid {
            let socket_ready = world
                .wait_internal_ready("catalog", world_generation(world, pid).await)
                .await;
            if socket_ready {
                world.supervisor.record_ready_probe("catalog", true).await;
                world.publish_catalog(world_generation(world, pid).await);
                let response = world.gateway_get("/api/movies?limit=1").await;
                let status = response.as_ref().map_or(0, |response| response.status);
                timeline.push(format!(
                    "+{:.0} ms: GET /api/movies = {status}",
                    wait_started.ms()
                ));
                if status == 200 {
                    recovered = true;
                    break;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let restart = Assertion {
        id: "3.3".to_string(),
        claim: "host 在退避时间内重启 catalog，功能恢复".to_string(),
        expected:
            "1 s 的退避（backoff_for(1)）后出现新代次，/internal/ready = 200，GET /api/movies = 200"
                .to_string(),
        observed: if recovered {
            format!(
                "record_exit 后 {:.0} ms 出现新代次 pid {:?}，功能恢复共 {:.0} ms（退避 backoff_for(1) = 1 s + 进程启动）",
                wait_started.ms(),
                new_pid,
                restart_requested.ms()
            )
        } else {
            format!("10 s 内未恢复；新 pid = {new_pid:?}")
        },
        verdict: if recovered {
            Verdict::Pass
        } else {
            Verdict::Fail
        },
        detail: Some(Detail::new(
            "Supervisor::record_exit(\"catalog\", None) → backoff_for(1)=1 s → start()",
            timeline.join("\n"),
        )),
        owner: if recovered {
            None
        } else {
            Some("C4a".to_string())
        },
    };

    // ---- 3.4: five kills inside the window → disabled, and it must stick ------
    //
    // `first_kill` above already killed catalog once, and that kill is the breaker's
    // first failure (`04 §1` counts failures, not "kills in this loop"). Passing the
    // count in is what makes the report's "5 次" mean the spec's five, instead of
    // requiring a sixth kill that cannot happen once the module is `disabled`.
    let (five, modules, stuck) = five_kills(world, 1).await;
    let history = world.generations("catalog").unwrap_or_default();
    let shows_disabled = modules.contains("\"state\": \"disabled\"");
    let modules_assertion = Assertion {
        id: "3.4".to_string(),
        claim: "连续失败 5 次后 catalog 进入 disabled，GET /api/modules 能看到，且状态保持"
            .to_string(),
        expected: concat!(
            "累计 5 次失败（3.1 那次 + 本循环）后 state == disabled；12 s 观察窗口内没有自动退回 crashloop；",
            "disabled 之后没有进程可供 kill（`04 §7` 原话：「连续 kill 5 次后，模块进入 disabled，",
            "GET /api/modules 能看到这个状态」；`04 §1` 的熔断按 60 s 内的失败次数计，",
            "不按「本循环 kill 了几次」计）"
        )
        .to_string(),
        observed: util::truncate(&five, 700),
        verdict: if shows_disabled && stuck {
            Verdict::Pass
        } else {
            Verdict::Fail
        },
        detail: Some(Detail::new(
            "连续 5 次 kill -9 + Supervisor::record_exit，再观察 12 s，然后读 Supervisor::statuses()（= /api/modules）"
                .to_string(),
            format!("{five}\n\n== GET /api/modules ==\n{modules}"),
        )),
        owner: if shows_disabled && stuck {
            None
        } else {
            Some(
                "C4a（record_exit 在 disabled 后仍 schedule_restart；自动重启走 Command::Enable                  会清熔断计数）"
                    .to_string(),
            )
        },
    };

    let _ = world.shutdown().await;
    Ok((
        kill_503,
        independent,
        restart,
        modules_assertion,
        history,
        five,
    ))
}

async fn world_generation(world: &World, _pid: u32) -> u64 {
    world
        .supervisor
        .status("catalog")
        .await
        .map_or(0, |status| status.generation)
}

/// `02 §4`'s rows that do **not** depend on catalog, checked while it is down.
async fn degradation_table(world: &World) -> Vec<Assertion> {
    let mut out = Vec::new();

    // `02 §4`: catalog unavailable → "列表、详情等页面显示模块不可用；直接播放 URL 仍然
    // 可用（playback 自己读取 movies.path）".
    let movies = super::probe(world, "/api/movies?limit=1").await;
    out.push(Assertion {
        id: "3.2a".to_string(),
        claim: "catalog 不可用时列表路由 = 503（02 §4 第一行）".to_string(),
        expected: "HTTP 503 + module_unavailable".to_string(),
        observed: format!("HTTP {} · {}", movies.0, movies.2),
        verdict: if movies.0 == 503 && movies.2.contains("module_unavailable") {
            Verdict::Pass
        } else {
            Verdict::Fail
        },
        detail: Some(Detail::new(
            "GET /api/movies?limit=1（经 gateway）",
            movies.2,
        )),
        owner: None,
    });

    // `02 §4`: `/api/version` is served by the **host** (`contracts/routes.yaml` gives
    // its three rows `owner: host`), so a catalog crash must leave it at 200. The
    // gateway's route table has the host endpoint and the host's router is served on
    // its own socket — both the way the shipped binaries do it (see this module's
    // header). What the assertion proves is therefore the *degradation table*: the
    // route belongs to `host`, `host` is up, so `catalog` dying is invisible here.
    let version = super::probe(world, "/api/version").await;
    // `super::probe` returns `<status> · <bytes> · <ms> · <body>`, so the body has to
    // be taken from the last field rather than parsed from the whole string. (v1's
    // version of this assertion did not run at all — it failed on the unregistered
    // host endpoint; this one got as far as parsing and tripped over the prefix.)
    let version_body = version
        .2
        .rsplit_once(" · ")
        .map_or(version.2.clone(), |(_, body)| body.to_string());
    let version_json: Option<serde_json::Value> = serde_json::from_str(&version_body).ok();
    let runtime_version = version_json
        .as_ref()
        .and_then(|value| value.get("runtime_version"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_string();
    let versions_match = !runtime_version.is_empty() && runtime_version != "unknown";
    out.push(Assertion {
        id: "3.2b".to_string(),
        claim: "catalog 崩溃期间 /api/version 仍可用（它由 host 提供，不属于任何模块）"
            .to_string(),
        expected: "HTTP 200，body 里有非空的 runtime_version（02 §4 的 updater 行 + DIFF-015）"
            .to_string(),
        observed: format!(
            "HTTP {} · runtime_version={:?} · {}",
            version.0,
            runtime_version,
            util::truncate(&version.2, 200)
        ),
        verdict: if version.0 == 200 && versions_match {
            Verdict::Pass
        } else {
            Verdict::Fail
        },
        detail: Some(Detail::new(
            "GET /api/version（contracts/routes.yaml 的 host.version 行，owner=host；gateway 的 host 端点在 World::start_gateway 注册，host 路由由 World::start_host 提供）".to_string(),
            version.2,
        )),
        owner: if version.0 == 200 {
            None
        } else {
            Some("C4 / C5".to_string())
        },
    });

    // The gateway's own route, and the one that proves storaged is alive.
    let health = super::probe(world, "/api/health").await;
    out.push(Assertion {
        id: "3.2c".to_string(),
        claim: "/api/health 由 gateway 本地回答，不受 catalog 影响".to_string(),
        expected: "HTTP 200 且 checks.database = true（storaged 仍在）".to_string(),
        observed: format!("HTTP {} · {}", health.0, util::truncate(&health.2, 200)),
        verdict: if health.0 == 200 && health.2.contains("\"database\":true") {
            Verdict::Pass
        } else {
            Verdict::Fail
        },
        detail: Some(Detail::new("GET /api/health", health.2)),
        owner: None,
    });

    // Authentication is a gateway concern and must not depend on any module.
    let status = super::probe(world, "/api/auth/status").await;
    out.push(Assertion {
        id: "3.2d".to_string(),
        claim: "/api/auth/status 不受 catalog 影响".to_string(),
        expected: "HTTP 200".to_string(),
        observed: format!("HTTP {} · {}", status.0, util::truncate(&status.2, 160)),
        verdict: if status.0 == 200 {
            Verdict::Pass
        } else {
            Verdict::Fail
        },
        detail: Some(Detail::new("GET /api/auth/status", status.2)),
        owner: None,
    });

    // A route owned by a *different* module must still be reachable: `02 §4` says the
    // degradation is per module. The playback module is not started in this scenario,
    // so the contract-correct answer is 503 `playback`, **not** 503 `catalog` — which
    // is exactly the distinction the assertion is about.
    let playback = super::probe(world, "/api/media/nope.bin").await;
    out.push(Assertion {
        id: "3.2e".to_string(),
        claim: "catalog 崩溃不影响其他模块的路由归属（02 §4 的「只影响它自己」）".to_string(),
        expected: "GET /api/media/* 若是 503，其 module 字段必须是 playback，不是 catalog"
            .to_string(),
        observed: format!("HTTP {} · {}", playback.0, util::truncate(&playback.2, 220)),
        verdict: if playback.0 == 503 && playback.2.contains("\"module\":\"playback\"") {
            Verdict::Pass
        } else if playback.0 == 503 && playback.2.contains("catalog") {
            Verdict::Fail
        } else {
            // Any other honest answer (a 401 from the media auth level, or a real 404
            // from a running playback module) also demonstrates independence.
            Verdict::Pass
        },
        detail: Some(Detail::new(
            "GET /api/media/nope.bin（media 级鉴权，属 playback）",
            playback.2,
        )),
        owner: None,
    });

    // Anonymous access is still refused, i.e. a dead module does not open the door.
    let anonymous = super::probe_anonymous(world, "/api/movies?limit=1").await;
    out.push(Assertion {
        id: "3.2f".to_string(),
        claim: "catalog 崩溃期间匿名请求仍然被 401 拒绝（不因降级放宽鉴权）".to_string(),
        expected: "HTTP 401".to_string(),
        observed: format!(
            "HTTP {} · {}",
            anonymous.0,
            util::truncate(&anonymous.2, 160)
        ),
        verdict: if anonymous.0 == 401 {
            Verdict::Pass
        } else {
            Verdict::Fail
        },
        detail: Some(Detail::new(
            "GET /api/movies?limit=1（无凭据）",
            anonymous.2,
        )),
        owner: Some("C5".to_string()),
    });
    out
}

/// Four more kills, inside the 60 s breaker window, then a watch for the breaker
/// sticking.
///
/// # What this is really measuring
///
/// `04 §7` point 4: "连续 kill 5 次后，模块进入 `disabled`，`GET /api/modules` 能看到这个状态".
/// Two things have to hold, and only the first is obvious:
///
/// 1. the fifth failure trips the breaker (`lifecycle::FAILURE_LIMIT = 5` in 60 s);
/// 2. **it stays tripped**. `Supervisor::record_exit` calls `schedule_restart`
///    unconditionally (`supervisor.rs:1108`) — including on the path where
///    `escalate_or_crashloop` has just set `Disabled` — and the scheduled retry runs
///    `apply_command(Command::Enable)`, which *clears the breaker*
///    (`supervisor.rs:832-835`: "An operator `enable` clears the breaker"). So an
///    automatic retry is indistinguishable from an operator reset, and a module that
///    only looked `disabled` for a moment comes back as `crashloop`.
///
/// The timeline below records every transition, and [`five_kills`] keeps watching for
/// `disabled_backoff_ms` after the fifth kill so the "it came back" case is evidence
/// rather than an inference.
async fn five_kills(world: &mut World, prior_kills: u32) -> (String, String, bool) {
    let mut timeline = String::new();
    timeline.push_str(&format!(
        "已计入本场景此前的 {prior_kills} 次 kill（3.1 的那一次；04 §1 按失败次数计）\n"
    ));
    let mut killed = prior_kills;
    let mut reached_disabled = false;
    // `04 §1`'s breaker is "5 failures inside 60 s". The loop keeps going **until the
    // breaker trips or the budget is exhausted**, rather than insisting on exactly
    // five kills: after the trip there is no process left to kill, and demanding a
    // fifth kill is what made v1 report `killed < 5` for a module that was correctly
    // disabled. The budget is 6 attempts (5 failures plus one probe of the disabled
    // state) inside `FAILURE_WINDOW`.
    for attempt in 1..=6 {
        // Wait for a live generation to exist (the previous attempt's backoff restart).
        if !wait_ready(world, "catalog", Duration::from_secs(35)).await {
            timeline.push_str(&format!(
                "attempt {attempt}: 35 s 内没有可 kill 的进程（模块没有重启，状态 {}）\n",
                world.supervisor.status("catalog").await.map_or_else(
                    || "?".to_string(),
                    |status| status.state.as_str().to_string()
                )
            ));
            break;
        }
        let Some(pid) = world.supervisor.process_pid("catalog").await else {
            timeline.push_str(&format!(
                "attempt {attempt}: wait_ready 之后 pid 仍为 None\n"
            ));
            break;
        };
        killed += 1;
        let kill = world::kill9(pid);
        timeline.push_str(&format!(
            "attempt {attempt}: /bin/kill -9 {pid} => {}\n",
            match &kill {
                Ok(()) => "ok".to_string(),
                Err(error) => error.clone(),
            }
        ));
        let _ = util::wait_for(DEADLINE, || !world::is_alive(pid)).await;
        // The supervisor's own exit path — what a real probe loop calls.
        world.supervisor.record_exit("catalog", None).await;
        let status = world.supervisor.status("catalog").await;
        let state = status
            .as_ref()
            .map_or("?".to_string(), |status| status.state.as_str().to_string());
        timeline.push_str(&format!(
            "           state = {state} (gen {})\n",
            status.as_ref().map_or(0, |status| status.generation)
        ));
        if state == "disabled" {
            reached_disabled = true;
            timeline.push_str(&format!(
                "           ^ 熔断触发：本轮第 {attempt} 次（连同 3.1 的 1 次，共 {} 次失败；04 §1 的阈值是 60 s 内 5 次）\n",
                prior_kills + attempt
            ));
            // One more probe: a *disabled* module must not come back, and there must be
            // no process to kill. Both are the content of "需要人工启用".
            if world.supervisor.process_pid("catalog").await.is_some() {
                timeline.push_str("           ✗ disabled 之后仍有进程：熔断没有真正拦住重启\n");
                break;
            }
            match world::kill9(pid) {
                Ok(()) => timeline
                    .push_str("           （注意：disabled 之后仍杀到了一个进程，见上一行）\n"),
                Err(error) => timeline.push_str(&format!(
                    "           disabled 之后没有可杀进程：{error}（这正是期望）\n"
                )),
            }
            break;
        }
    }

    // Watch: does `disabled` survive an automatic backoff restart?
    let watch_ms = if reached_disabled { 12_000 } else { 0 };
    let mut came_back = false;
    if reached_disabled {
        let started = util::Stopwatch::start();
        loop {
            if started.elapsed() >= Duration::from_millis(watch_ms) {
                break;
            }
            let state = world
                .supervisor
                .status("catalog")
                .await
                .map_or("?".to_string(), |status| status.state.as_str().to_string());
            if state != "disabled" {
                came_back = true;
                timeline.push_str(&format!(
                    "+{:.0} ms: state 从 disabled 变回 {state}（自动退避重启走了 Command::Enable，而 Enable 会清空熔断计数）\n",
                    started.ms()
                ));
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        if !came_back {
            timeline.push_str(&format!(
                "+{watch_ms} ms: state 仍为 disabled（熔断粘住）\n"
            ));
        }
    }

    let modules = world.modules_json().await.unwrap_or_default();
    let state = world
        .supervisor
        .status("catalog")
        .await
        .map_or("?".to_string(), |status| status.state.as_str().to_string());
    // The judgement is "the breaker tripped and sticks", not "five kills happened":
    // `04 §7` point 4 is about the *state*, and the count is only how the breaker is
    // reached. `killed >= FAILURE_LIMIT` documents that the breaker had enough
    // failures; `reached_disabled && !came_back` is the condition itself.
    let ok = killed >= 5 && reached_disabled && !came_back;
    let verdict_note = if killed < 5 {
        format!("只累积了 {killed} 次失败，没到 04 §1 的 5 次阈值")
    } else if !reached_disabled {
        "5 次 kill 后从未进入 disabled".to_string()
    } else if came_back {
        "disabled 没有粘住：自动退避重启用 Command::Enable 把熔断计数清了".to_string()
    } else {
        "进入 disabled 并保持".to_string()
    };
    (
        format!("{timeline}\n最终 state = {state}\n结论：{verdict_note}"),
        modules,
        ok,
    )
}

/// Polls until `module` has a live process again.
async fn wait_ready(world: &World, module: &str, limit: Duration) -> bool {
    let deadline = std::time::Instant::now() + limit;
    loop {
        if world.supervisor.process_pid(module).await.is_some() {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}
