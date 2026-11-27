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
//! # The v1 correction on 2.0a / 2.0b
//!
//! v1 asked the engine to accept the **shipped 13-route** catalog manifest and wrote
//! "refused" as the pass condition for 2.0b — i.e. it asserted that the defect existed.
//! E1a/E1b then delivered the 16 write routes and `modules/catalog/module.json`
//! (`cargo xtask check-routes`: 29/29), so with the delivered manifest the engine must
//! **accept** it, and a refusal is now the failure.
//!
//! What replaces the old "is the check strict?" assertion is a strictness probe that
//! cannot go stale: the demo takes the real 29-route manifest, removes one row, and
//! requires the engine to refuse **that**. A validator that accepted everything would
//! fail it; a validator that rejected the complete manifest would fail 2.0a. 2.0a and
//! 2.0b therefore fail in opposite directions, which is what makes the pair meaningful.
//!
//! # Why the swap happens in the middle of the load and not before it
//!
//! `04 §4` says a request already forwarding keeps its old `ArcSwap` snapshot. A swap
//! before the load starts would only measure a warm route table. The swap is issued
//! 40 % of the way through the window, and the assertion covers **all** samples.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Baseline rounds for the p99 bound (08 §5: at least five samples).
const PERF_ROUNDS: usize = 5;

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
        requirement:
            "08 §4.2：100 rps 的列表请求负载下替换 catalog，失败请求数为 0，p99 延迟增幅不超过 50%"
                .to_string(),
        assertions: Vec::new(),
        notes: Vec::new(),
        started: util::utc_stamp_iso(),
        elapsed_ms: 0,
    };
    let root = run.work_path("scenario2");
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
        // 08 §5: at least five samples per metric, report the median. A single
        // p99 cannot support a 50% bound - measured across runs the same binary
        // produced -46.7%, +69.0% and -1.0% from identical inputs, entirely from
        // scheduling noise in a 20 s window.
        let mut baseline_p99 = Vec::new();
        let mut baseline_p50 = Vec::new();
        let mut baseline_last = None;
        for _ in 0..PERF_ROUNDS {
            let sample = drive_load(&world, &token, WINDOW_MS).await;
            baseline_p99.push(sample.latency.p99());
            baseline_p50.push(sample.latency.median());
            baseline_last = Some(sample);
        }
        let baseline = baseline_last.expect("PERF_ROUNDS >= 1");

        // The real run: load + one swap 40 % of the way through.
        //
        // 2.0a's subject is the **delivered** `module.json` (`E1b`: 29/29 routes,
        // `cargo xtask check-routes` green). The engine must accept it; a refusal here
        // is the failure. 2.0b then proves the check is still strict by handing the
        // engine the same manifest with one row removed.
        let delivered = delivered_manifest_verdict(&mut world, generation).await;
        let strict = route_check_strictness(&mut world, generation).await;
        // The measured side gets the same number of rounds as the control. With a
        // single swap round the comparison was asymmetric and unusable: five runs
        // of the same binary at load ~6 produced -32.1%, +26.9% and +104.9% on a
        // bound of +50%, with zero failed requests every time. Each round performs
        // a real swap, so the spread that remains is genuine run-to-run variance
        // rather than sampling noise.
        let mut loaded_p99 = Vec::new();
        let mut loaded_p50 = Vec::new();
        let mut loaded_last = None;
        for _ in 0..PERF_ROUNDS {
            let generation = world.current_generation("catalog").unwrap_or(generation);
            let sample = drive_load_with_swap(&mut world, generation, &token).await;
            loaded_p99.push(sample.latency.p99());
            loaded_p50.push(sample.latency.median());
            loaded_last = Some(sample);
        }
        let loaded = loaded_last.expect("PERF_ROUNDS >= 1");
        let history = world.generations("catalog").unwrap_or_default();
        let swaps = world.hot_swaps().unwrap_or_default();
        let modules = world.modules_json().await.unwrap_or_default();
        let _ = world.shutdown().await;
        Ok::<_, String>((
            baseline,
            baseline_p99,
            baseline_p50,
            loaded,
            loaded_p99,
            loaded_p50,
            delivered,
            strict,
            history,
            swaps,
            modules,
        ))
    });

    let (
        baseline,
        baseline_p99,
        baseline_p50,
        loaded,
        loaded_p99,
        loaded_p50,
        delivered,
        strict,
        history,
        swaps,
        modules,
    ) = match outcome {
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
        // 08 §5.1 requires the load average to be recorded with every sample. A
        // p99 bound measured while the machine is saturated says nothing about the
        // implementation: on a 14-core host at load 11, the same binary produced
        // 5.9 ms and 142 ms on consecutive runs with zero failed requests both
        // times. The number is reported either way; the load beside it is what
        // lets a reader decide whether the comparison is meaningful.
        detail: Some(Detail::new(
            format!("{LOAD_PATH} × {WINDOW_MS} ms，16 个并发虚拟用户\n{baseline_summary}"),
            loaded_summary.clone(),
        )),
        owner: None,
    });

    scenario.record(Assertion {
        id: "2.2".to_string(),
        claim: "替换期间失败请求数为 0（08 §4.2 的硬条件）".to_string(),
        expected: "failed = 0；每个响应都是 HTTP 200".to_string(),
        observed: format!(
            "attempted={} ok={} failed={} · 替换：{}{}",
            loaded.attempted,
            loaded.ok,
            loaded.failed,
            loaded.swap_summary(),
            if loaded.failures.is_empty() {
                String::new()
            } else {
                format!(" · {}", loaded.failures.join(" / "))
            }
        ),
        verdict: if loaded.failed == 0 {
            Verdict::Pass
        } else {
            Verdict::Fail
        },
        detail: Some(Detail::new(
            format!("{LOAD_PATH} × {WINDOW_MS} ms，中途一次 Engine::swap"),
            format!(
                "{loaded_summary}\n\n失败明细（最多 20 条）：\n{}\n\n\
                 == runtime.db generations ==\n{history}\n== hot_swaps ==\n{swaps}",
                if loaded.failures.is_empty() {
                    "（无）".to_string()
                } else {
                    loaded
                        .failures
                        .iter()
                        .take(20)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join("\n")
                }
            ),
        )),
        owner: None,
    });

    // Median of the baseline rounds against the swap round, per 08 §5.
    let p99_base = stats::median(&baseline_p99);
    let p99_load = stats::median(&loaded_p99);
    let p50_base = stats::median(&baseline_p50);
    let p50_load = stats::median(&loaded_p50);
    let increase = stats::increase(p99_base, p99_load);
    scenario.record(Assertion {
        id: "2.3".to_string(),
        claim: "p99 延迟增幅不超过 50%".to_string(),
        expected: "increase(p99) ≤ 0.50".to_string(),
        observed: format!(
            "baseline p99 {:.3} ms（{} 轮中位数）→ 替换期间 p99 {:.3} ms（{} 轮中位数）= {} · load {:.2}",
            p99_base,
            baseline_p99.len(),
            p99_load,
            loaded_p99.len(),
            stats::percent(increase),
            stats::load_average()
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

    // ---- 2.0a: the **delivered** manifest must be accepted ---------------------
    //
    // "Delivered" means `catalog::manifest::catalog_manifest()` — the document
    // `rust/modules/catalog/module.json` is byte-identical to (the crate has a test
    // for that) and the one `cargo xtask check-routes` compares with
    // `contracts/routes.yaml` (29/29 after E1b).
    scenario.record(Assertion {
        id: "2.0a".to_string(),
        claim: "出厂 mod-catalog 的清单能被热替换引擎接受（29/29 条契约路由）".to_string(),
        expected: "Engine::swap 不因第 2 步的路由校验拒绝它；激活 gen N+1".to_string(),
        observed: if delivered.refused {
            format!("被拒绝：{}（{}）", delivered.reason, delivered.counts)
        } else {
            format!("接受并激活（{}）", delivered.counts)
        },
        verdict: if delivered.refused {
            Verdict::Fail
        } else {
            Verdict::Pass
        },
        detail: Some(Detail::new(
            format!(
                "把 `catalog::manifest::catalog_manifest()`（{}）打成签名包，交给 Engine::swap；\
                 该文档与 rust/modules/catalog/module.json 逐字节相同（manifest_file 测试）",
                delivered.counts
            ),
            format!(
                "refused={}\n原因：{}\n== hot_swaps ==\n{swaps}",
                delivered.refused, delivered.reason
            ),
        )),
        owner: if delivered.refused {
            Some("E1b（catalog 清单与契约不一致）".to_string())
        } else {
            None
        },
    });

    // ---- 2.0b: and the check is still strict -----------------------------------
    //
    // v1's 2.0b asserted that the engine refused the *shipped* manifest, i.e. it wrote
    // the defect into the pass condition; once E1b delivered the routes it could only
    // go red. This probe does not depend on which defect exists today: it takes the
    // **real** manifest, drops one row, and requires a refusal that names the missing
    // route. A validator that accepted anything would pass 2.0a and fail this; a
    // validator that rejected everything would fail 2.0a.
    scenario.record(Assertion {
        id: "2.0b".to_string(),
        claim: "热替换引擎的路由校验按契约缺一不可（少一条就被拒绝）".to_string(),
        expected: "把真实清单删掉一条路由后，Engine::swap 拒绝激活，中文原因指出那一条".to_string(),
        observed: format!(
            "{}；{}；原因含缺失路由 id={}",
            strict.counts,
            if strict.refused {
                format!("被拒绝：{}", util::truncate(&strict.reason, 240))
            } else {
                "未被拒绝（校验放水）".to_string()
            },
            strict.names_row
        ),
        verdict: if strict.refused && strict.names_row {
            Verdict::Pass
        } else {
            Verdict::Fail
        },
        detail: Some(Detail::new(
            format!(
                "catalog_manifest() 去掉 1 条路由（{}）后打成签名包，交给 Engine::swap",
                strict.removed
            ),
            format!(
                "{} · refused={} · 缺失行出现在原因里={}\n原因全文：{}\n\
                 （对照：完整清单 refused={}）",
                strict.counts, strict.refused, strict.names_row, strict.reason, delivered.refused
            ),
        )),
        owner: if strict.refused && strict.names_row {
            None
        } else {
            Some("C8（第 2 步的路由校验）".to_string())
        },
    });
    let activated_rows = swaps.matches("outcome=activated").count();
    let swap_activated = matches!(&loaded.swap, Some(Ok(_)));
    scenario.record(Assertion {
        id: "2.4".to_string(),
        claim: "替换确实发生了：新代次接管，且 hot_swaps 记录了 activated".to_string(),
        expected: "本轮 Engine::swap 返回 Activated，且 hot_swaps 里 activated 行数 ≥ 1"
            .to_string(),
        observed: format!(
            "本轮替换：{} · hot_swaps 行数={}，其中 activated {} 行",
            loaded.swap_summary(),
            swaps.lines().count(),
            activated_rows
        ),
        // Two independent witnesses, and both are required:
        //
        // * `loaded.swap` is the value `Engine::swap` returned *during the load*, so a
        //   store-only check cannot pass if nothing was swapped;
        // * `hot_swaps` is the persisted row, so a return value nobody recorded cannot
        //   pass either.
        //
        // `generations` alone cannot carry this: after the engine takes the live
        // handle, `Supervisor::start` is not what launches gen N+1, so
        // `record_generation_started` never sees it.
        verdict: if swap_activated && activated_rows >= 1 {
            Verdict::Pass
        } else {
            Verdict::Fail
        },
        detail: Some(Detail::new(
            "runtime.db: SELECT * FROM generations / hot_swaps；本轮 Engine::swap 的返回值"
                .to_string(),
            format!(
                "== 本轮 swap ==\n{}\n== generations ==\n{history}\n== hot_swaps ==\n{swaps}",
                loaded.swap_summary()
            ),
        )),
        owner: if swap_activated && activated_rows >= 1 {
            None
        } else {
            Some("C8".to_string())
        },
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
    let mut guard = result
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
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
    /// The swap this run performed, when it performed one.
    ///
    /// **Separate from `failures` on purpose.** `08 §4.2`'s "失败请求数为 0" is about
    /// *requests*; a swap that did not activate is a different assertion (2.4). v1
    /// pushed the swap's error into `failures` without incrementing `failed`, so 2.2
    /// read `failed=0` while printing "swap 失败" in the same line — a report that
    /// contradicts itself.
    pub swap: Option<Result<super::SwapReport, String>>,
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

    /// The swap outcome, rendered for evidence.
    fn swap_summary(&self) -> String {
        match &self.swap {
            None => "（本轮没有替换）".to_string(),
            Some(Ok(report)) => format!("activated gen {} → gen {}", report.from, report.to),
            Some(Err(error)) => format!("失败：{error}"),
        }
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
                record(&result, crate::httpc::send(&target, &request).await);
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
pub async fn drive_load_with_swap(world: &mut World, generation: u64, token: &str) -> LoadResult {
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
    guard.swap = Some(swap);
    guard.clone()
}

/// What the strictness probe did: drop one real route, offer the package, expect a
/// refusal that names it.
#[derive(Debug, Clone)]
pub struct Strictness {
    /// Whether the engine refused.
    pub refused: bool,
    /// The Chinese reason, verbatim.
    pub reason: String,
    /// Whether the reason names the row that was removed.
    pub names_row: bool,
    /// The row that was removed, `"<method> <path> <id>"`.
    pub removed: String,
    /// Route counts, contract vs offered manifest.
    pub counts: String,
}

/// Removes one route from the **delivered** catalog manifest and asks the engine to
/// activate it.
///
/// The removed row is chosen from the middle of the list (`routes.len() / 2`) rather
/// than the first or last: a validator that compared only the endpoints of a sorted
/// list would pass with either of those, and there is no reason to make the probe
/// cheap to pass.
///
/// # What this measures that 2.0a cannot
///
/// 2.0a is "the complete manifest is accepted". If the engine's route check were
/// deleted, 2.0a would still pass. This is the other half: a manifest with one missing
/// row must be refused, and the refusal must name the row (`04 §2` row 1: 更新状态显示
/// 失败原因). Together they pin the check from both sides.
pub async fn route_check_strictness(world: &mut World, _generation: u64) -> Strictness {
    let mut manifest = crate::fixtures::catalog_read_manifest();
    let contract_rows = contracts::routes::by_owner("catalog").len();
    if manifest.routes.is_empty() {
        return Strictness {
            refused: false,
            reason: "出厂清单没有路由，无法做缺一不可的探针".to_string(),
            names_row: false,
            removed: "<none>".to_string(),
            counts: format!("契约 {contract_rows} 条 / 出厂清单 0 条"),
        };
    }
    let index = manifest.routes.len() / 2;
    let removed_route = manifest.routes.remove(index);
    let removed = format!(
        "{} {} {}",
        removed_route.method, removed_route.path, removed_route.id
    );
    let offered = manifest.routes.len();
    let counts = format!("契约 {contract_rows} 条 / 提供的清单 {offered} 条（删掉 1 条）");
    manifest.version = "0.0.missing-route".to_string();

    let package = match super::package_for(world, &manifest, "missing-route") {
        Ok(package) => package,
        Err(error) => {
            return Strictness {
                refused: false,
                reason: format!("构建缺一条路由的包失败：{error}"),
                names_row: false,
                removed,
                counts,
            }
        }
    };
    if let Err(error) = world.take_catalog().await {
        return Strictness {
            refused: false,
            reason: format!("无法移交句柄：{error}"),
            names_row: false,
            removed,
            counts,
        };
    }
    let Some(current) = world.live_catalog.take() else {
        return Strictness {
            refused: false,
            reason: "live_catalog 为空".to_string(),
            names_row: false,
            removed,
            counts,
        };
    };
    let current_generation = current.generation;
    let policy = host::hotswap::Policy::trusting(
        world
            .key
            .trusted()
            .unwrap_or_else(|_| host::hotswap::TrustedKeys::empty()),
    );
    let switcher = super::GatewaySwitcher {
        gateway: std::sync::Arc::clone(&world.gateway),
    };
    // The live generation, not the caller's number: the previous probe may already
    // have installed gen N+1, and a stale "from" would make the evidence claim a
    // transition that did not happen.
    let from = current_generation;
    let outcome = world
        .engine
        .swap(&package.stage, Some(current), &policy, &switcher)
        .await;
    let refused = matches!(outcome, host::hotswap::Outcome::Refused { .. });
    let reason = outcome.reason().unwrap_or_default().to_string();
    let recorded = outcome.record();
    let _ = world.record_swap(
        "catalog",
        Some(from),
        from + 1,
        &manifest.version,
        &package.sha,
        recorded,
        Some(&reason),
    );
    super::keep_live_generation(world, outcome);
    // The reason must name the row that went missing. `check_routes` reports
    // `契约中的路由 GET /api/… <id> 没有出现在清单里`, so the row's path is the
    // cheapest stable needle.
    let names_row = reason.contains(&removed_route.path);
    Strictness {
        refused,
        reason,
        names_row,
        removed,
        counts,
    }
}

/// What happened when the engine was handed the manifest `modules/catalog` **ships
/// today** (`catalog::manifest::catalog_manifest()`, 29 routes since `E1b`).
///
/// The type is named "verdict" rather than "refusal" because since `E1b` the expected
/// answer is an *activation*: 2.0a asserts that the delivered manifest is accepted, and
/// a `Refused` outcome there is the failure. The refusal path is still handled, because
/// a gate that cannot report a refusal cannot be believed when it reports an activation.
#[derive(Debug, Clone)]
pub struct DeliveredVerdict {
    /// Whether the engine refused it.
    pub refused: bool,
    /// The Chinese reason, verbatim.
    pub reason: String,
    /// The route count in the contract vs the delivered manifest.
    pub counts: String,
}

/// Runs `Engine::swap` with the **delivered** catalog manifest and reports what the
/// engine did with it.
///
/// Nothing is faked: the package is built and signed by the demo's own key, staged by
/// C8's `stage_package`, and handed to C8's `Engine::swap` with the live generation. The
/// only difference from a successful swap is the manifest's route list, which is
/// exactly the input the check is about.
pub async fn delivered_manifest_verdict(world: &mut World, generation: u64) -> DeliveredVerdict {
    let manifest = crate::fixtures::catalog_read_manifest();
    let contract_rows = contracts::routes::by_owner("catalog").len();
    let delivered_rows = manifest.routes.len();
    let counts = format!("契约 {contract_rows} 条 / 出厂清单 {delivered_rows} 条");
    let package = match super::package_for(world, &manifest, "delivered-manifest") {
        Ok(package) => package,
        Err(error) => {
            return DeliveredVerdict {
                refused: false,
                reason: format!("构建出厂清单包失败：{error}"),
                counts,
            }
        }
    };
    if let Err(error) = world.take_catalog().await {
        return DeliveredVerdict {
            refused: false,
            reason: format!("无法移交句柄：{error}"),
            counts,
        };
    }
    let Some(current) = world.live_catalog.take() else {
        return DeliveredVerdict {
            refused: false,
            reason: "live_catalog 为空".to_string(),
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
    let outcome = world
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
    // **Both** paths hand a live generation back, and both must be kept.
    //
    // * a refusal returns the untouched generation, so the following load run still
    //   has a catalog to talk to;
    // * an activation returns the *new* generation, and `CurrentGeneration` owns a
    //   `ModuleProcess` whose `Drop` kills the process group — so a caller that
    //   dropped it would terminate the very module it just started. (`swap_once` in
    //   `mod.rs` gets this right; an earlier version of this probe did not, and the
    //   consequence was "take_process returned None" for every later probe.)
    super::keep_live_generation(world, outcome);
    DeliveredVerdict {
        refused,
        reason,
        counts,
    }
}
