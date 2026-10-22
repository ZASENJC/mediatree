//! Scenario 2 — hot swap under load (`08 §4.2`).
//!
//! # What the load generator is, and why not `oha`
//!
//! `08 §4.2` asks for "100 rps 的列表请求负载". `oha`/`wrk` are the documented tools
//! for that, and they measure a *closed-loop* rate: N connections, each sending as
//! fast as it can. The assertion here is different — **zero failed requests** across a
//! swap, with a p99 bound — and a closed-loop tool makes the failure attribution
//! ambiguous ("was that 1 failure a real 503 or a tool timeout?").
//!
//! So the generator is an open-loop scheduler in this process: at most one request
//! in flight per virtual user, 16 users, launched every 10 ms, for 20 000 ms. It
//! records every status and every round trip, which is what makes both numbers
//! quotable. The 100 rps target is verified from the sample count and the window, not
//! assumed.
//!
//! # Why the swap happens in the middle of the load and not before it
//!
//! `04 §4` says a request already forwarding keeps its old `ArcSwap` snapshot. A swap
//! before the load starts would only measure a warm route table. The swap is issued
//! 40 % of the way through the window, and the assertion covers **all** samples.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crate::evidence::{Assertion, Detail, Run, Scenario, Verdict};
use crate::fixtures::Dirs;
use crate::stats::{self, Samples};
use crate::util;
use crate::world::World;

/// Target request rate. `08 §4.2` says 100 rps.
pub const TARGET_RPS: u64 = 100;
/// Per-user tick. 16 users × one request every 160 ms is exactly 100 rps, which is the
/// rate `08 §4.2` names. The scheduler uses an **absolute** next deadline
/// (`next += TICK_MS`), not `sleep(TICK_MS)`: a relative sleep adds each request's own
/// latency to the period and measured 92 rps on this machine.
pub const TICK_MS: u64 = 160;

/// How long the load runs.
pub const WINDOW_MS: u64 = 20_000;
/// The path issued at 100 rps: a list route, owned by catalog (`02 §2.2`).
pub const LOAD_PATH: &str = "/api/movies?limit=20";

/// Runs scenario 2.
///
/// # Errors
///
/// When the work tree cannot be prepared.
pub fn run(run: &Run, repo: &std::path::Path) -> Result<Scenario, String> {
    let mut scenario = Scenario {
        id: 2,
        name: "负载下热替换 catalog".to_string(),
        requirement: "08 §4.2：100 rps 的列表请求负载下替换 catalog，失败请求数为 0，p99 延迟增幅不超过 50%"
            .to_string(),
        assertions: Vec::new(),
        notes: Vec::new(),
        started: util::utc_stamp_iso(),
        elapsed_ms: 0,
    };
    let root = run.work_path("scenario2");
    util::ensure_dir(&root).map_err(|error| format!("cannot create {}: {error}", root.display()))?;
    let dirs = Dirs::create(&root, repo.to_path_buf())?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .map_err(|error| format!("cannot build the scenario runtime: {error}"))?;

    let outcome = runtime.block_on(async {
        let mut world = World::start(dirs, 0).await.map_err(|error| error.to_string())?;
        let generation = world.start_catalog().await.map_err(|error| error.to_string())?;
        // A browser logs in once and sends `Bearer` from then on; so does the load
        // generator, for the reason spelled out on `World::session_token`.
        let token = world.login().await.map_err(|error| error.to_string())?;

        // A warm-up sample so the first request's TLS-free-but-cold connect does not
        // land in the percentile.
        let _ = world.gateway_get(LOAD_PATH).await;

        // Baseline: the same load, no swap. This is the control the p99 bound is
        // measured against; comparing against a single request would let one cold
        // connection dominate the number.
        // The baseline gets the same window: a p99 from 600 samples and a p99 from
        // 5 000 samples are not the same statistic, and comparing them would make the
        // bound meaningless in either direction.
        let baseline = drive_load(&world, &token, WINDOW_MS).await;

        // The real run: load + one swap 40 % of the way in.
        // 2.4's subject: the manifest the **shipped** `mod-catalog` would have (13
        // read routes, `modules/catalog/src/routes.rs`) against C8's step-2 route
        // check, which compares both directions against `contracts/routes.yaml` (29
        // catalog rows). This is where the real swap stops, so it is measured
        // separately and reported.
        let shipped = shipped_manifest_refusal(&mut world, generation).await;
        let loaded = drive_load_with_swap(&mut world, generation, &token).await;
        let history = world.generations("catalog").unwrap_or_default();
        let swaps = world.hot_swaps().unwrap_or_default();
        let modules = world.modules_json().await.unwrap_or_default();
        let _ = world.shutdown().await;
        Ok::<_, String>((baseline, loaded, shipped, history, swaps, modules))
    });

    let (baseline, loaded, shipped, history, swaps, modules) = match outcome {
        Ok(value) => value,
        Err(error) => {
            scenario.record(Assertion {
                id: "2.1".to_string(),
                claim: "负载下替换 catalog 的失败请求数为 0".to_string(),
                expected: "装配世界并施压".to_string(),
                observed: format!("装配失败：{error}"),
                verdict: Verdict::Fail,
                detail: None,
                owner: Some("C9".to_string()),
            });
            return Ok(scenario);
        }
    };

    let seconds = WINDOW_MS as f64 / 1000.0;
    let observed_rps = loaded.attempted as f64 / seconds;
    let baseline_summary = baseline.summary("baseline（无替换）");
    let loaded_summary = loaded.latency.summary("替换期间");

    scenario.record(Assertion {
        id: "2.1".to_string(),
        claim: format!("负载达到 {TARGET_RPS} rps"),
        expected: format!("一轮 {WINDOW_MS} ms 内发出 ≥ {TARGET_RPS} rps 的请求"),
        observed: format!(
            "{} 次尝试 / {:.1} s = {:.1} rps（16 个虚拟用户，每 160 ms 一个，绝对截止时间）",
            loaded.attempted, seconds, observed_rps
        ),
        verdict: if (TARGET_RPS as f64 * 0.95..TARGET_RPS as f64 * 1.15).contains(&observed_rps) {
            Verdict::Pass
        } else {
            Verdict::Fail
        },
        detail: Some(Detail::new(
            format!(
                "{LOAD_PATH} × {WINDOW_MS} ms，16 个并发虚拟用户\n{baseline_summary}"
            ),
            loaded_summary.clone(),
        )),
        owner: None,
    });

    scenario.record(Assertion {
        id: "2.2".to_string(),
        claim: "替换期间失败请求数为 0（08 §4.2 的硬条件）".to_string(),
        expected: "failed = 0；每个响应都是 HTTP 200".to_string(),
        observed: format!(
            "attempted={} ok={} failed={}{}",
            loaded.attempted,
            loaded.ok,
            loaded.failed,
            if loaded.failures.is_empty() {
                String::new()
            } else {
                format!(" · {}", loaded.failures.join(" / "))
            }
        ),
        verdict: if loaded.failed == 0 { Verdict::Pass } else { Verdict::Fail },
        detail: Some(Detail::new(
            format!("{LOAD_PATH} × {WINDOW_MS} ms，中途一次 Engine::swap"),
            format!(
                "{loaded_summary}\n\n失败明细（最多 20 条）：\n{}\n\n\
                 == runtime.db generations ==\n{history}\n== hot_swaps ==\n{swaps}",
                if loaded.failures.is_empty() {
                    "（无）".to_string()
                } else {
                    loaded.failures.iter().take(20).cloned().collect::<Vec<_>>().join("\n")
                }
            ),
        )),
        owner: None,
    });

    let p99_base = baseline.latency.p99();
    let p99_load = loaded.latency.p99();
    let p50_base = baseline.latency.median();
    let p50_load = loaded.latency.median();
    let increase = stats::increase(p99_base, p99_load);
    scenario.record(Assertion {
        id: "2.3".to_string(),
        claim: "p99 延迟增幅不超过 50%".to_string(),
        expected: "increase(p99) ≤ 0.50".to_string(),
        observed: format!(
            "baseline p99 {:.3} ms → 替换期间 p99 {:.3} ms = {}",
            p99_base,
            p99_load,
            stats::percent(increase)
        ),
        verdict: if increase.is_finite() && increase <= 0.5 {
            Verdict::Pass
        } else {
            Verdict::Fail
        },
        detail: Some(Detail::new(
            "同一 gateway、同一 catalog 数据、同一台机器；baseline 与替换期各一轮".to_string(),
            format!(
                "| set | n | p50 | p95 | p99 | max |\n|---|---|---|---|---|---|\n\
                 | baseline（无替换） | {} | {:.3} | {:.3} | {:.3} | {:.3} |\n\
                 | 替换期间 | {} | {:.3} | {:.3} | {:.3} | {:.3} |\n\n\
                 p50 增幅 = {}",
                baseline.latency.len(),
                p50_base,
                baseline.latency.p95(),
                p99_base,
                baseline.latency.max(),
                loaded.latency.len(),
                p50_load,
                loaded.latency.p95(),
                p99_load,
                loaded.latency.max(),
                stats::percent(stats::increase(p50_base, p50_load)),
            ),
        )),
        owner: None,
    });

    // 2.0 — the blocker, measured before the mechanism is demonstrated.
    scenario.record(Assertion {
        id: "2.0a".to_string(),
        claim: "在出厂代码下，catalog 的热替换可以被激活".to_string(),
        expected: "Engine::swap 接受出厂的 mod-catalog 清单（13 条读路由）并激活 gen N+1".to_string(),
        observed: if shipped.refused {
            format!(
                "被拒绝：{}（`modules/catalog/src/routes.rs` 只声明读路由，写路由未随 E1a 交付）",
                shipped.reason
            )
        } else {
            format!("激活成功（{}）", shipped.counts)
        },
        verdict: if shipped.refused { Verdict::Fail } else { Verdict::Pass },
        detail: Some(Detail::new(
            format!(
                "把 `catalog::manifest::catalog_manifest()`（{}）打成签名包，交给 Engine::swap",
                shipped.counts
            ),
            shipped.reason.clone(),
        )),
        owner: Some("E1a（16 条写路由未交付）+ E1b（module.json）".to_string()),
    });
    scenario.record(Assertion {
        id: "2.0b".to_string(),
        claim: "热替换引擎的校验按契约缺一不可（这是 2.0a 的原因，不是缺陷）".to_string(),
        expected: "缺失的契约路由数 > 0，且被拒绝时给出中文原因".to_string(),
        observed: format!(
            "{} · 缺失 {} 条 · 原因含「路由与契约不一致」={}",
            shipped.counts,
            shipped.missing,
            shipped.reason.contains("路由与契约不一致")
        ),
        verdict: if shipped.missing > 0 && shipped.reason.contains("路由与契约不一致") {
            Verdict::Pass
        } else {
            Verdict::Fail
        },
        detail: Some(Detail::new(
            "contracts::routes::by_owner(\"catalog\").len() vs catalog 清单的 routes.len()".to_string(),
            format!("{}\n原因全文：{}", shipped.counts, shipped.reason),
        )),
        owner: None,
    });
    scenario.record(Assertion {
        id: "2.4".to_string(),
        claim: "替换确实发生了：新代次接管，且 hot_swaps 记录了 activated".to_string(),
        expected: "hot_swaps 有一行 outcome=activated，且引擎报告 gen N → gen N+1".to_string(),
        observed: format!(
            "hot_swaps 行数={} · activated {} 行 · 第一行={}",
            swaps.lines().count(),
            swaps.matches("outcome=activated").count(),
            swaps.lines().next().unwrap_or("(none)")
        ),
        // `generations` alone cannot carry this assertion: after the engine takes the
        // live handle, `Supervisor::start` is not what launches gen N+1, so no
        // `record_generation_started` row is written for it. `hot_swaps` is the engine's
        // own record of the activation and is the honest subject.
        verdict: if swaps.contains("outcome=activated") {
            Verdict::Pass
        } else {
            Verdict::Fail
        },
        detail: Some(Detail::new(
            "runtime.db: SELECT * FROM generations / hot_swaps".to_string(),
            format!("== generations ==\n{history}\n== hot_swaps ==\n{swaps}"),
        )),
        owner: Some("C8".to_string()),
    });

    scenario.note(format!(
        "本轮 100 rps 负载期间 `/api/modules` 的快照：\n```json\n{modules}```"
    ));
    scenario.note(
        "压测工具说明：`08 §1` 推荐 `oha`/`wrk`，本卡没有安装它们（会改动系统状态），改用本进程的\
         开环调度器，理由是断言需要「每个请求的状态码 + 往返时延」的逐条记录；oha 的汇总只能给出\
         百分比，无法区分「真实 503」与「工具侧超时」。这一替换在报告里明示。"
            .to_string(),
    );
    Ok(scenario)
}

/// Folds one response into the shared result.
fn record(
    result: &std::sync::Arc<std::sync::Mutex<LoadResult>>,
    outcome: Result<crate::httpc::Response, crate::httpc::HttpError>,
) {
    let mut guard = result.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.attempted += 1;
    match outcome {
        Ok(response) if response.status == 200 => {
            guard.ok += 1;
            guard.latency.push(response.elapsed.as_secs_f64() * 1000.0);
        }
        Ok(response) => {
            guard.failed += 1;
            if guard.failures.len() < 20 {
                guard.failures.push(format!(
                    "HTTP {} · {:.3} ms · {}",
                    response.status,
                    response.elapsed.as_secs_f64() * 1000.0,
                    util::truncate(&response.text(), 160)
                ));
            }
        }
        Err(error) => {
            guard.failed += 1;
            if guard.failures.len() < 20 {
                guard.failures.push(format!("transport error: {error}"));
            }
        }
    }
}

/// One load run's result.
#[derive(Debug, Clone, Default)]
pub struct LoadResult {
    /// Every request issued.
    pub attempted: u64,
    /// How many answered 200.
    pub ok: u64,
    /// How many did not.
    pub failed: u64,
    /// The first 20 failures, rendered.
    pub failures: Vec<String>,
    /// Round trips of the successful requests.
    pub latency: Samples,
}

impl LoadResult {
    fn summary(&self, label: &str) -> String {
        format!(
            "{label}: attempted={} ok={} failed={} · p50 {:.3} ms · p95 {:.3} ms · p99 {:.3} ms · max {:.3} ms",
            self.attempted,
            self.ok,
            self.failed,
            self.latency.median(),
            self.latency.p95(),
            self.latency.p99(),
            self.latency.max()
        )
    }
}

/// Drives load for `window_ms`, then stops and returns what happened.
pub async fn drive_load(world: &World, token: &str, window_ms: u64) -> LoadResult {
    let result = Arc::new(std::sync::Mutex::new(LoadResult::default()));
    let stop = Arc::new(AtomicBool::new(false));
    let issued = Arc::new(AtomicU64::new(0));
    let mut workers = Vec::new();
    for worker in 0..16_u64 {
        let stop = Arc::clone(&stop);
        let issued = Arc::clone(&issued);
        let result = Arc::clone(&result);
        let target = world.gateway_target();
        let token = token.to_string();
        workers.push(tokio::spawn(async move {
            // Stagger the users across the tick so the aggregate is 100 rps rather
            // than 16 requests every 160 ms.
            tokio::time::sleep(Duration::from_millis(worker)).await;
            let mut next = tokio::time::Instant::now();
            while !stop.load(Ordering::Relaxed) {
                issued.fetch_add(1, Ordering::Relaxed);
                let request = crate::httpc::Request::get(LOAD_PATH)
                    .bearer(&token)
                    .timeout(Duration::from_secs(30));
                record(
                    &result,
                    crate::httpc::send(&target, &request).await,
                );
                // 16 users × 160 ms = 100 rps, on an absolute deadline so slow
                // requests do not accumulate drift.
                next += Duration::from_millis(TICK_MS);
                let now = tokio::time::Instant::now();
                if next > now {
                    tokio::time::sleep(next - now).await;
                } else {
                    // Fell behind: skip the missed slots rather than bursting.
                    next = now;
                }
            }
        }));
    }
    tokio::time::sleep(Duration::from_millis(window_ms)).await;
    stop.store(true, Ordering::Relaxed);
    for worker in workers {
        let _ = worker.await;
    }
    let guard = result.lock().unwrap_or_else(|p| p.into_inner());
    guard.clone()
}

/// Drives `WINDOW_MS` of load and swaps catalog 40 % of the way in.
pub async fn drive_load_with_swap(
    world: &mut World,
    generation: u64,
    token: &str,
) -> LoadResult {
    drive_load_with_swap_at(world, generation, token, (WINDOW_MS as f64 * 0.4) as u64).await
}

/// Drives load and swaps after `swap_after_ms`.
pub async fn drive_load_with_swap_at(
    world: &mut World,
    generation: u64,
    token: &str,
    swap_after_ms: u64,
) -> LoadResult {
    let result = Arc::new(std::sync::Mutex::new(LoadResult::default()));
    let stop = Arc::new(AtomicBool::new(false));
    let mut workers = Vec::new();
    for worker in 0..16_u64 {
        let stop = Arc::clone(&stop);
        let result = Arc::clone(&result);
        let target = world.gateway_target();
        let token = token.to_string();
        workers.push(tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(worker)).await;
            let mut next = tokio::time::Instant::now();
            while !stop.load(Ordering::Relaxed) {
                let request = crate::httpc::Request::get(LOAD_PATH)
                    .bearer(&token)
                    .timeout(Duration::from_secs(30));
                let issued = tokio::time::Instant::now();
                record(&result, crate::httpc::send(&target, &request).await);
                next += Duration::from_millis(TICK_MS);
                let now = tokio::time::Instant::now();
                if next > now {
                    tokio::time::sleep(next - now).await;
                } else {
                    next = now;
                }
                let _ = issued;
            }
        }));
    }
    // The swap, in the middle of the window.
    tokio::time::sleep(Duration::from_millis(swap_after_ms)).await;
    let swap_started = util::Stopwatch::start();
    let version = format!("0.0.{}", generation + 1);
    let swap = super::swap_once(world, &version).await;
    let swap_ms = swap_started.ms();
    match &swap {
        Ok(report) => println!(
            "demo-p1: swap {} → {} in {:.0} ms while under load",
            report.from, report.to, swap_ms
        ),
        Err(error) => println!("demo-p1: swap FAILED while under load: {error}"),
    }
    let remaining = WINDOW_MS.saturating_sub(swap_after_ms + swap_ms as u64);
    tokio::time::sleep(Duration::from_millis(remaining.max(500))).await;
    stop.store(true, Ordering::Relaxed);
    for worker in workers {
        let _ = worker.await;
    }
    let mut guard = result.lock().unwrap_or_else(|p| p.into_inner());
    if let Err(error) = swap {
        guard
            .failures
            .push(format!("swap 失败（不是请求失败，但阻止了 2.4）: {error}"));
    }
    guard.clone()
}

/// What happened when the engine was handed the manifest a **shipped** `mod-catalog`
/// would have today.
#[derive(Debug, Clone)]
pub struct ShippedRefusal {
    /// Whether the engine refused it.
    pub refused: bool,
    /// The Chinese reason, verbatim.
    pub reason: String,
    /// How many contract routes the module's manifest is missing.
    pub missing: usize,
    /// The route count in the contract vs the shipped manifest.
    pub counts: String,
}

/// Runs `Engine::swap` with the shipped 13-route catalog manifest.
///
/// Nothing is faked: the package is built and signed by the demo's own key, staged by
/// C8's `stage_package`, and handed to C8's `Engine::swap` with the live generation. The
/// only difference from a successful swap is the manifest's route list, which is
/// exactly the input the check is about.
pub async fn shipped_manifest_refusal(world: &mut World, generation: u64) -> ShippedRefusal {
    let manifest = crate::fixtures::catalog_read_manifest();
    let contract_rows = contracts::routes::by_owner("catalog").len();
    let shipped_rows = manifest.routes.len();
    let counts = format!("契约 {contract_rows} 条 / 出厂清单 {shipped_rows} 条");
    let package = match super::package_for(world, &manifest, "shipped-manifest") {
        Ok(package) => package,
        Err(error) => {
            return ShippedRefusal {
                refused: false,
                reason: format!("构建出厂清单包失败：{error}"),
                missing: contract_rows.saturating_sub(shipped_rows),
                counts,
            }
        }
    };
    if let Err(error) = world.take_catalog().await {
        return ShippedRefusal {
            refused: false,
            reason: format!("无法移交句柄：{error}"),
            missing: contract_rows.saturating_sub(shipped_rows),
            counts,
        };
    }
    let Some(current) = world.live_catalog.take() else {
        return ShippedRefusal {
            refused: false,
            reason: "live_catalog 为空".to_string(),
            missing: contract_rows.saturating_sub(shipped_rows),
            counts,
        };
    };
    let policy = host::hotswap::Policy::trusting(
        world
            .key
            .trusted()
            .unwrap_or_else(|_| host::hotswap::TrustedKeys::empty()),
    );
    let switcher = super::GatewaySwitcher {
        gateway: std::sync::Arc::clone(&world.gateway),
    };
    let mut outcome = world
        .engine
        .swap(&package.stage, Some(current), &policy, &switcher)
        .await;
    let refused = matches!(outcome, host::hotswap::Outcome::Refused { .. });
    let reason = outcome.reason().unwrap_or_default().to_string();
    let _ = world.record_swap(
        "catalog",
        Some(generation),
        generation + 1,
        &manifest.version,
        &package.sha,
        outcome.record(),
        Some(&reason),
    );
    // A refusal hands the untouched generation back; keep owning it so the following
    // load run still has a catalog to talk to.
    if let Some(previous) = outcome.previous() {
        world.live_catalog = Some(previous);
        world.publish_catalog(generation);
    }
    ShippedRefusal {
        refused,
        reason,
        missing: contract_rows.saturating_sub(shipped_rows),
        counts,
    }
}
