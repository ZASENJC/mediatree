//! The six P1 scenarios, in the order `07-workstreams.md` §2 lists them.
//!
//! Each function returns an [`evidence::Scenario`] and appends nothing else; the
//! `execute` entry point is the only place that decides whether a run failed, so a
//! scenario cannot "help" the overall verdict.

use std::time::Duration;

use crate::evidence::{Assertion, Detail, Run, Scenario, Verdict};
use crate::fixtures::{self, BrokenKind, Dirs};
use crate::stats;
use crate::util;
use crate::world::World;

mod kill;
mod playback;
mod rollover;
mod startup;
mod swap_load;

/// The scenario catalogue, printed by `demo-p1 list`.
#[must_use]
pub fn catalogue() -> String {
    let mut text = String::new();
    for (id, name, requirement) in [
        (
            1_u32,
            "垂直切片启动",
            "host 启动网关、storaged、catalog、bangumi 插件、home 功能包",
        ),
        (
            2,
            "负载下热替换 catalog",
            "在负载下热替换 catalog，请求零失败",
        ),
        (3, "kill 测试", "kill 测试通过"),
        (4, "回退", "回退正常"),
        (5, "播放不中断", "播放不中断"),
        (6, "性能对比", "08 §5.1 的 DVFS 纪律"),
    ] {
        text.push_str(&format!("{id}\t{name}\t{requirement}\n"));
    }
    text
}

/// Turns `--scenario` values into an ordered, de-duplicated id list.
///
/// # Errors
///
/// For an unknown id.
pub fn resolve_selection(values: &[String]) -> Result<Vec<u32>, String> {
    let mut selected: Vec<u32> = Vec::new();
    if values.is_empty() {
        return Ok(vec![1, 2, 3, 4, 5, 6]);
    }
    for value in values {
        if value == "all" {
            for id in 1..=6 {
                if !selected.contains(&id) {
                    selected.push(id);
                }
            }
            continue;
        }
        let id: u32 = value
            .parse()
            .map_err(|error| format!("--scenario {value:?}: {error}"))?;
        if !(1..=6).contains(&id) {
            return Err(format!("--scenario {id}: expected 1..6 or `all`"));
        }
        if !selected.contains(&id) {
            selected.push(id);
        }
    }
    selected.sort_unstable();
    Ok(selected)
}

/// Runs every selected scenario in order and decides the exit code.
///
/// A failing scenario does **not** stop the run: the report's value is the whole
/// picture, and a verifier that stops at the first red line reports one problem where
/// there were five.
pub fn execute(run: &mut Run, selected: &[u32]) -> Result<std::process::ExitCode, String> {
    let repo = fixtures::locate_repo()?;
    println!("demo-p1: repo = {}", repo.display());
    println!("demo-p1: out  = {}", run.out.display());

    for id in selected {
        let started = util::utc_stamp_iso();
        let stopwatch = util::Stopwatch::start();
        let result = match id {
            1 => startup::run(run, &repo),
            2 => swap_load::run(run, &repo),
            3 => kill::run(run, &repo),
            4 => rollover::run(run, &repo),
            5 => playback::run(run, &repo),
            6 => performance(run, &repo),
            other => Err(format!("scenario {other} does not exist")),
        };
        let mut scenario = match result {
            Ok(scenario) => scenario,
            Err(error) => {
                // A scenario that could not even start is a failure with the reason
                // recorded, not a silent skip.
                let mut scenario = Scenario {
                    id: *id,
                    name: name_of(*id),
                    requirement: requirement_of(*id),
                    assertions: Vec::new(),
                    notes: Vec::new(),
                    started: started.clone(),
                    elapsed_ms: 0,
                };
                scenario.record(Assertion {
                    id: format!("{id}.0"),
                    claim: "场景可以执行".to_string(),
                    expected: "场景自行完成装配并产出断言".to_string(),
                    observed: format!("装配失败：{error}"),
                    verdict: Verdict::Fail,
                    detail: Some(Detail::new(format!("demo-p1 run --scenario {id}"), error)),
                    owner: Some(owner_of(*id)),
                });
                scenario
            }
        };
        scenario.started = started;
        scenario.elapsed_ms = stopwatch.elapsed().as_millis();
        println!(
            "demo-p1: scenario {} => {}",
            scenario.id,
            scenario.verdict().label()
        );
        run.push_scenario(scenario)?;
    }

    run.finish()?;
    let verdict = run.verdict();
    println!();
    println!("demo-p1: verdict = {}", verdict.label());
    println!("demo-p1: evidence = {}", run.out.display());
    // Every process the run started must be gone. Checked *before* the tree is removed,
    // because the check looks for the tree's path in each command line.
    let stray = run.stray_processes();
    if !stray.is_empty() {
        eprintln!(
            "demo-p1: {} process(es) still running after the run:\n{}",
            stray.len(),
            stray.join("\n")
        );
    }
    run.cleanup();
    Ok(match verdict {
        Verdict::Pass => std::process::ExitCode::SUCCESS,
        // `NotImplemented` is exit 3 so a caller can tell "the gate failed" from "the
        // gate could not be evaluated because a card is missing".
        Verdict::NotImplemented => std::process::ExitCode::from(3),
        _ => std::process::ExitCode::FAILURE,
    })
}

fn name_of(id: u32) -> String {
    match id {
        1 => "垂直切片启动".to_string(),
        2 => "负载下热替换 catalog".to_string(),
        3 => "kill 测试".to_string(),
        4 => "回退".to_string(),
        5 => "播放不中断".to_string(),
        6 => "性能对比".to_string(),
        other => format!("scenario {other}"),
    }
}

fn requirement_of(id: u32) -> String {
    match id {
        1 => "07 §2 P1：host 启动网关、storaged、catalog、bangumi 插件、home 功能包".to_string(),
        2 => "07 §2 P1 + 08 §4.2：100 rps 下替换 catalog，失败请求数 0，p99 增幅 ≤ 50%".to_string(),
        3 => "07 §2 P1 + 08 §4.1 + 04 §7：kill -9 后 1 s 内 503、降级、退避重启、5 次后 disabled"
            .to_string(),
        4 => "07 §2 P1 + 04 §2：损坏包拒绝激活，旧代次继续服务，状态显示中文原因".to_string(),
        5 => "07 §2 P1：播放期间替换 catalog，播放不中断".to_string(),
        6 => "08 §5 / §5.1：≥5 次采样、中位数与 p95、指标 4 用频率配对".to_string(),
        other => format!("scenario {other}"),
    }
}

fn owner_of(id: u32) -> String {
    match id {
        1 => "C4 / C6 / E1b / E13 / G2".to_string(),
        2 => "C4 / C8".to_string(),
        3 => "C4 / C6".to_string(),
        4 => "C8 / G3".to_string(),
        5 => "C13（缺 mod-playback）/ C4".to_string(),
        6 => "A8 / C9".to_string(),
        other => format!("scenario {other}"),
    }
}

/// Scenario 6: the numbers, with the DVFS pairing rule.
fn performance(run: &mut Run, repo: &std::path::Path) -> Result<Scenario, String> {
    let mut scenario = Scenario {
        id: 6,
        name: name_of(6),
        requirement: requirement_of(6),
        assertions: Vec::new(),
        notes: Vec::new(),
        started: util::utc_stamp_iso(),
        elapsed_ms: 0,
    };
    let rounds = if run.quick { 5 } else { 9 };
    let root = run.work_path("perf");
    util::ensure_dir(&root)
        .map_err(|error| format!("cannot create {}: {error}", root.display()))?;
    let dirs = Dirs::create(&root, repo.to_path_buf())?;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .map_err(|error| format!("cannot build the performance runtime: {error}"))?;

    let evidence = runtime.block_on(async {
        let mut world = World::start(dirs, 0)
            .await
            .map_err(|error| error.to_string())?;
        let generation = world
            .start_catalog()
            .await
            .map_err(|error| error.to_string())?;
        // A session token, for the same reason as scenario 2: `mt-auth`'s Basic check
        // costs 1.23 s of PBKDF2 per request, which would swamp the 1 ms route this
        // scenario measures. With Bearer the number is the platform's, not the KDF's.
        world.login().await.map_err(|error| error.to_string())?;
        let mut rows: Vec<stats::Samples> = Vec::new();
        let mut paired: Vec<stats::Samples> = Vec::new();
        let mut under_load: Vec<stats::Samples> = Vec::new();
        let mut burner: Option<std::process::Child> = None;
        for round in 0..rounds {
            // 1. Idle, **unpaired**: recorded for transparency, never used in a
            //    difference (08 §5.1 forbids it).
            let idle = sample_gateway(&world, 15).await;
            rows.push(idle);
            // 2. Idle, frequency-paired: one `yes` burner pins a core so the CPU is at
            //    its top frequency, which is the control 08 §5.1 prescribes.
            if burner.is_none() {
                burner = Some(spawn_burner());
            }
            tokio::time::sleep(Duration::from_millis(400)).await;
            let paired_samples = sample_gateway(&world, 15).await;
            paired.push(paired_samples);
            // 3. Under load: while the catalog generation is being replaced.
            let load = swap_and_sample(&mut world, generation, 15).await;
            under_load.push(load);
            println!("demo-p1: perf round {} of {} done", round + 1, rounds);
        }
        if let Some(mut child) = burner {
            let _ = child.kill();
            let _ = child.wait();
        }
        let swaps = world.hot_swaps().unwrap_or_default();
        let _ = world.shutdown().await;
        Ok::<_, String>((rows, paired, under_load, swaps))
    })?;

    let (idle_sets, paired_sets, load_sets, swaps) = evidence;
    let idle = flatten(&idle_sets);
    let paired = flatten(&paired_sets);
    let load = flatten(&load_sets);

    let median_idle = idle.median();
    let median_paired = paired.median();
    let median_load = load.median();
    let p95_idle = idle.p95();
    let p95_paired = paired.p95();
    let p95_load = load.p95();
    let p99_paired = paired.p99();
    let p99_load = load.p99();

    let table = format!(
        "rounds={rounds} samples/round=15 total={}\n\
         | set | n | p50 | p95 | p99 |\n\
         |---|---|---|---|---|\n\
         | 空闲（未配对，仅供对照，**不参与相减**） | {} | {:.3} ms | {:.3} ms | {:.3} ms |\n\
         | 空闲 + 1 个 yes（频率配对基线） | {} | {:.3} ms | {:.3} ms | {:.3} ms |\n\
         | 替换 catalog 期间（同一烧机在跑） | {} | {:.3} ms | {:.3} ms | {:.3} ms |\n\
         净干扰（配对）= 负载 p50 − 配对基线 p50 = {}\n\
         净干扰（配对）= 负载 p95 − 配对基线 p95 = {}\n\
         错误对照：负载 p50 − 空闲 p50 = {}（08 §5.1 明令禁止拿它当收益）",
        idle.len(),
        idle.len(),
        median_idle,
        p95_idle,
        idle.p99(),
        paired.len(),
        median_paired,
        p95_paired,
        p99_paired,
        load.len(),
        median_load,
        p95_load,
        p99_load,
        stats::percent(stats::increase(median_paired, median_load)),
        stats::percent(stats::increase(p95_paired, p95_load)),
        stats::percent(stats::increase(median_idle, median_load)),
    );

    scenario.record(Assertion {
        id: "6.1".to_string(),
        claim: "每项至少 5 次采样，报告给出中位数与 p95".to_string(),
        expected: "≥5 次；中位数与 p95 都有数值".to_string(),
        observed: format!(
            "{rounds} 轮 × 15 次 = {} 次（每类）",
            idle.len().max(paired.len()).max(load.len())
        ),
        verdict: if rounds >= 5 && !median_paired.is_nan() {
            Verdict::Pass
        } else {
            Verdict::Fail
        },
        detail: Some(Detail::new("demo-p1 run --scenario 6", table.clone())),
        owner: None,
    });

    scenario.record(Assertion {
        id: "6.2".to_string(),
        claim: "指标 4 使用频率配对（空闲 + 1 个 yes 作为控制），不拿「扫描期 vs 空闲」相减"
            .to_string(),
        expected: "三组样本都在，且报告明确标注未配对数据不参与相减".to_string(),
        observed: format!(
            "配对基线 p50 {:.3} ms / 负载 p50 {:.3} ms；未配对空闲 p50 {:.3} ms",
            median_paired, median_load, median_idle
        ),
        verdict: if paired.len() >= 5 && load.len() >= 5 {
            Verdict::Pass
        } else {
            Verdict::Fail
        },
        detail: Some(Detail::new(
            "（样本分组见 6.1 的表格；烧机 = /usr/bin/yes > /dev/null）",
            table,
        )),
        owner: None,
    });

    scenario.record(Assertion {
        id: "6.3".to_string(),
        claim: "热替换本身在性能采样期间真实发生".to_string(),
        expected: format!("hot_swaps 里至少 {rounds} 行 outcome=activated（每轮一次）"),
        observed: format!(
            "hot_swaps {} 行，其中 activated {} 行",
            swaps.lines().count(),
            swaps.matches("outcome=activated").count()
        ),
        verdict: if swaps.matches("outcome=activated").count() >= rounds {
            Verdict::Pass
        } else {
            Verdict::Fail
        },
        detail: Some(Detail::new(
            "runtime.db: hot_swaps（`World::record_swap`，见该函数的注释）".to_string(),
            format!("== hot_swaps ==\n{swaps}"),
        )),
        owner: None,
    });

    scenario.note(format!(
        "频率配对结论：catalog 替换期间 p50 {:.3} ms → {:.3} ms（{}），p95 {:.3} ms → {:.3} ms（{}）。\
         这个数字是「替换期间 vs 频率相同的空闲」，不是「扫描期 vs 空闲」。",
        median_paired,
        median_load,
        stats::percent(stats::increase(median_paired, median_load)),
        p95_paired,
        p95_load,
        stats::percent(stats::increase(p95_paired, p95_load))
    ));
    scenario.note(
        "本场景只测「替换期间网关到 catalog 的读延迟」，不测扫描吞吐——扫描属于 E4，\
         P1 切片里没有 mod-scan，08 §5 的指标 3/4 在 P1 阶段无法按原表测，已在门槛报告里登记。"
            .to_string(),
    );
    Ok(scenario)
}

fn flatten(sets: &[stats::Samples]) -> stats::Samples {
    let mut merged = stats::Samples::default();
    for set in sets {
        for value in &set.values {
            merged.push(*value);
        }
    }
    merged
}

fn spawn_burner() -> std::process::Child {
    std::process::Command::new("/usr/bin/yes")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap_or_else(|error| panic!("cannot start the frequency burner: {error}"))
}

async fn sample_gateway(world: &World, count: usize) -> stats::Samples {
    let mut samples = stats::Samples::default();
    for index in 0..count {
        if index > 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        if let Ok(response) = world.gateway_get("/api/movies?limit=5").await {
            if response.status == 200 {
                samples.push(response.elapsed.as_secs_f64() * 1000.0);
            }
        }
    }
    samples
}

/// The same request, but with the catalog generation replaced underneath it.
async fn swap_and_sample(world: &mut World, _generation: u64, count: usize) -> stats::Samples {
    let mut samples = stats::Samples::default();
    let mut swaps_done = 0;
    for index in 0..count {
        if index == 3 {
            // Mid-run replacement: the swap takes a few hundred milliseconds and the
            // samples either side of it are what the p99 is about.
            if swap_once(world, &format!("0.0.{}", 10 + index))
                .await
                .is_ok()
            {
                swaps_done += 1;
            }
        }
        if let Ok(response) = world.gateway_get("/api/movies?limit=5").await {
            if response.status == 200 {
                samples.push(response.elapsed.as_secs_f64() * 1000.0);
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let _ = swaps_done;
    samples
}

/// One full `Engine::swap`: take the live generation, build a package one version
/// higher, swap, and report what happened.
///
/// The `Switcher` is `04 §2` step 5 and it holds an `Arc<Gateway>` clone: an
/// `ArcSwap::rcu` publication needs no exclusive access, which is exactly why the
/// routable state is behind `ArcSwap` in the first place.
///
/// The live handle is stored on [`World`] rather than in a local, because
/// `ModuleProcess::drop` `SIGKILL`s the group: a local would kill the generation whose
/// survival the next assertion is about.
///
/// # Errors
///
/// When the supervisor hands over nothing, the package cannot be built, or the swap
/// does not activate.
pub async fn swap_once(world: &mut World, version: &str) -> Result<SwapReport, String> {
    let package = current_package(world, version)?;
    world.take_catalog().await?;
    let current = world
        .live_catalog
        .take()
        .ok_or_else(|| "the live catalog generation disappeared before the swap".to_string())?;
    let from = current.generation;
    let policy = host::hotswap::Policy::trusting(world.key.trusted()?);
    let switcher = GatewaySwitcher {
        gateway: std::sync::Arc::clone(&world.gateway),
    };
    let outcome = world
        .engine
        .swap(&package.stage, Some(current), &policy, &switcher)
        .await;
    match outcome {
        host::hotswap::Outcome::Activated(activated) => {
            let to = activated.live.generation;
            world.live_catalog = Some(activated.live);
            world.catalog_generation = to;
            // The row the engine would write if anything called
            // `Outcome::record()`; see `World::record_swap`.
            let _ = world.record_swap(
                "catalog",
                Some(from),
                to,
                version,
                &package.sha,
                host::runtime_db::SwapOutcome::Activated,
                None,
            );
            Ok(SwapReport { from, to })
        }
        mut other => {
            let reason = other.reason().map(str::to_string);
            let _ = world.record_swap(
                "catalog",
                Some(from),
                from + 1,
                version,
                &package.sha,
                other.record(),
                reason.as_deref(),
            );
            // Row 1: the previous generation was never touched, and it is handed back
            // so the call site can keep serving from it.
            if let Some(previous) = other.previous() {
                world
                    .gateway
                    .swap_module(gateway::routing::ModuleEndpoint::new(
                        "catalog",
                        previous.generation,
                        previous.socket.display().to_string(),
                    ));
                world.catalog_generation = previous.generation;
                world.live_catalog = Some(previous);
            }
            Err(reason.unwrap_or_else(|| "swap did not activate".to_string()))
        }
    }
}

/// Keeps whatever generation an [`Outcome`](host::hotswap::Outcome) handed back,
/// and publishes it to the gateway.
///
/// # Why every caller needs this, and what happens without it
///
/// [`host::hotswap::CurrentGeneration`] **owns** a `ModuleProcess`, and that type's
/// `Drop` sends `SIGKILL` to the process group. So an `Outcome` that is not unpacked
/// is not inert: dropping it terminates the generation it describes.
///
/// * an *activation* carries the new generation in `Activated.live`, which
///   [`Outcome::previous`](host::hotswap::Outcome::previous) returns as `None` — a
///   caller that only handled the refusal path silently killed the module it had just
///   installed, and the next `Supervisor::take_process` answered `None`;
/// * a *refusal* / *launch failure* / *rollback* carries the generation that keeps
///   serving, which must be published back.
///
/// Both paths therefore store the handle on [`World::live_catalog`] (where a product
/// host would keep it between swaps) and re-point the gateway at it. This is the
/// mechanism behind scenario 2's and 3's "the module vanished after one successful
/// swap" symptom, so it is one function rather than three copies.
pub fn keep_live_generation(world: &mut World, outcome: host::hotswap::Outcome) {
    match outcome {
        host::hotswap::Outcome::Activated(activated) => {
            let host::hotswap::Activated { live, .. } = *activated;
            world.publish_catalog(live.generation);
            world.live_catalog = Some(live);
        }
        mut other => {
            if let Some(previous) = other.previous() {
                world.publish_catalog(previous.generation);
                world.live_catalog = Some(previous);
            }
        }
    }
}

/// `04 §2` step 5, as C8's engine wants it: one atomic publication.
struct GatewaySwitcher {
    gateway: std::sync::Arc<gateway::Gateway>,
}

impl host::hotswap::Switcher for GatewaySwitcher {
    fn publish(&self, module: &str, generation: u64, socket: &std::path::Path) {
        self.gateway
            .swap_module(gateway::routing::ModuleEndpoint::new(
                module,
                generation,
                socket.display().to_string(),
            ));
    }
}

/// What one swap did.
#[derive(Debug, Clone)]
pub struct SwapReport {
    /// Generation replaced.
    pub from: u64,
    /// Generation now serving.
    pub to: u64,
}

/// A staged package plus the artefact it came from.
#[derive(Debug, Clone)]
pub struct StagedPackage {
    /// The stage `Engine::swap` consumes.
    pub stage: host::hotswap::Stage,
    /// The `.tar` on disk.
    pub path: std::path::PathBuf,
    /// Its sha256.
    pub sha: String,
}

/// Builds the next generation's package for catalog.
///
/// # Errors
///
/// When the package cannot be built.
pub fn current_package(world: &World, version: &str) -> Result<StagedPackage, String> {
    let mut manifest = fixtures::catalog_manifest();
    manifest.version = version.to_string();
    build_catalog_package(world, &manifest, version)
}

/// Builds a package from an explicit manifest, for the scenario that demonstrates the
/// engine refusing the *shipped* 13-route catalog manifest.
///
/// # Errors
///
/// When the package cannot be built.
pub fn package_for(
    world: &World,
    manifest: &contracts::ModuleManifest,
    label: &str,
) -> Result<StagedPackage, String> {
    build_catalog_package(world, manifest, label)
}

fn build_catalog_package(
    world: &World,
    manifest: &contracts::ModuleManifest,
    label: &str,
) -> Result<StagedPackage, String> {
    let binary = std::env::current_exe()
        .map_err(|error| format!("cannot locate the demo binary: {error}"))?;
    let (path, sha) = fixtures::build_package(
        &world.dirs,
        &world.key,
        manifest,
        &binary,
        "mod-catalog",
        label,
    )?;
    let stages = host::hotswap::stage_package(&path, &sha, &world.dirs.modules_root())
        .map_err(|error| format!("stage_package failed: {error}"))?;
    let stage = stages
        .into_iter()
        .find(|stage| stage.module == manifest.id)
        .ok_or_else(|| format!("the package did not contain a stage for {}", manifest.id))?;
    // `mt-fs` does not restore the mode bit on extraction; see
    // `fixtures::make_executable`.
    let entry = stage
        .entry_path(manifest)
        .map_err(|error| format!("entry_path failed: {error:?}"))?;
    fixtures::make_executable(&entry)?;
    Ok(StagedPackage { stage, path, sha })
}

/// Builds a deliberately broken package for scenario 4.
///
/// # Errors
///
/// As [`fixtures::build_broken_package`] plus a staging failure.
pub fn broken_package(
    world: &World,
    kind: BrokenKind,
    baseline_state_version: u32,
) -> Result<StagedPackage, String> {
    let mut manifest = fixtures::catalog_manifest();
    let suffix = match kind {
        BrokenKind::BadSignature => "bad-signature",
        BrokenKind::BadHash => "bad-hash",
        BrokenKind::BadRoute => "bad-route",
        BrokenKind::BadStateVersion => "bad-state-version",
    };
    manifest.version = format!("0.0.{suffix}");
    manifest.state_version = baseline_state_version;
    let binary = std::env::current_exe()
        .map_err(|error| format!("cannot locate the demo binary: {error}"))?;
    let label = format!("broken-{suffix}");
    let (path, sha) = fixtures::build_broken_package(
        &world.dirs,
        &world.key,
        &manifest,
        &binary,
        "mod-catalog",
        kind,
        &label,
    )?;
    let stages = host::hotswap::stage_package(&path, &sha, &world.dirs.modules_root())
        .map_err(|error| format!("stage_package failed: {error}"))?;
    let stage = stages
        .into_iter()
        .find(|stage| stage.module == "catalog")
        .ok_or_else(|| "the broken package did not contain a catalog stage".to_string())?;
    let entry = stage
        .entry_path(&manifest)
        .map_err(|error| format!("entry_path failed: {error:?}"))?;
    fixtures::make_executable(&entry)?;
    Ok(StagedPackage { stage, path, sha })
}

/// Issues one request and renders it for an evidence block.
pub async fn probe(world: &World, path: &str) -> (u16, Duration, String) {
    match world.gateway_get(path).await {
        Ok(response) => (response.status, response.elapsed, response.summary()),
        Err(error) => (0, Duration::ZERO, format!("{error}")),
    }
}

/// Issues one anonymous request (401 path).
pub async fn probe_anonymous(world: &World, path: &str) -> (u16, Duration, String) {
    match world.gateway_get_anonymous(path).await {
        Ok(response) => (response.status, response.elapsed, response.summary()),
        Err(error) => (0, Duration::ZERO, format!("{error}")),
    }
}

/// The body `02 §4` requires for a 503.
#[must_use]
pub fn unavailable_body(module: &str) -> String {
    format!(
        "{{\"detail\":\"模块暂不可用\",\"code\":\"module_unavailable\",\"module\":\"{module}\"}}"
    )
}
