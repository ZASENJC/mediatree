//! Scenario 4 — rollback (`04 §2` row 1).
//!
//! # The four refusals, each with its own poisoned package
//!
//! `04 §2` step 2 is six checks in order; the row-1 failure "校验失败 → 拒绝激活；
//! 更新状态显示失败原因（中文）；删除暂存目录" is what this scenario measures. Four
//! separate packages are built so each check is reached on its own:
//!
//! | package | which check fires | Chinese reason the status shows |
//! |---|---|---|
//! | signed by an untrusted key | 1 signature | 签名校验失败：… |
//! | `files[].sha256` does not match | 2 hashes | 文件哈希不匹配：… |
//! | a route the contract does not own | 5 routes | 清单与契约不一致：… |
//! | `state_version` bumped | 6 state_version | state_version 不同：… |
//!
//! # What "旧代次继续服务" has to mean
//!
//! The assertion is not "the swap returned an error". It is:
//!
//! * before the attempt, generation N answers 200 through the gateway;
//! * after the refusal, **the same generation id** still answers 200, from **the same
//!   pid and socket** — not a restarted one, because a restart would also produce a
//!   200 while destroying the guarantee `04 §2` makes;
//! * the staging directory is gone (`04 §2` row 1's "删除暂存目录");
//! * `hot_swaps` recorded `refused` **with the Chinese reason**.

use std::time::Duration;

use crate::evidence::{Assertion, Detail, Run, Scenario, Verdict};
use crate::fixtures::{BrokenKind, Dirs};
use crate::util;
use crate::world::World;

/// Runs scenario 4.
///
/// # Errors
///
/// When the work tree cannot be prepared.
pub fn run(run: &Run, repo: &std::path::Path) -> Result<Scenario, String> {
    let mut scenario = Scenario {
        id: 4,
        name: "回退".to_string(),
        requirement:
            "07 §2 P1 + 04 §2：损坏的模块包校验失败 → 拒绝激活 → 旧代次继续服务，状态显示中文原因"
                .to_string(),
        assertions: Vec::new(),
        notes: Vec::new(),
        started: util::utc_stamp_iso(),
        elapsed_ms: 0,
    };
    let root = run.work_path("scenario4");
    util::ensure_dir(&root)
        .map_err(|error| format!("cannot create {}: {error}", root.display()))?;
    let dirs = Dirs::create(&root, repo.to_path_buf())?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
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
        let pid = world.supervisor.process_pid("catalog").await;
        let baseline = world.gateway_get("/api/movies?limit=1").await;
        let baseline_status = baseline.as_ref().map_or(0, |response| response.status);

        let mut results = Vec::new();
        for kind in [
            BrokenKind::BadSignature,
            BrokenKind::BadHash,
            BrokenKind::BadRoute,
            BrokenKind::BadStateVersion,
        ] {
            let attempt = try_broken(&mut world, kind, generation, pid).await;
            results.push(attempt);
        }
        let swaps = world.hot_swaps().unwrap_or_default();
        let modules = world.modules_json().await.unwrap_or_default();
        let _ = world.shutdown().await;
        Ok::<_, String>((generation, pid, baseline_status, results, swaps, modules))
    });

    let (generation, pid, baseline_status, results, swaps, modules) = match outcome {
        Ok(value) => value,
        Err(error) => {
            scenario.record(Assertion {
                id: "4.0".to_string(),
                claim: "回退场景可以在装配好的世界上执行".to_string(),
                expected: "catalog 起来并发布".to_string(),
                observed: format!("装配失败：{error}"),
                verdict: Verdict::Fail,
                detail: None,
                owner: Some("C9".to_string()),
            });
            return Ok(scenario);
        }
    };

    for (index, result) in results.iter().enumerate() {
        scenario.record(Assertion {
            id: format!("4.{}", index + 1),
            claim: format!(
                "{} 的包被拒绝激活，旧代次继续服务，状态显示中文原因",
                result.kind.label()
            ),
            expected: format!(
                "Engine::swap 返回 Refused；gen {generation}（pid {pid:?}）仍在服务；暂存目录被删除；hot_swaps 有 refused + 中文 reason"
            ),
            observed: result.summary(generation, pid, baseline_status),
            verdict: result.verdict(),
            detail: Some(Detail::new(
                format!(
                    "构建故意损坏的应用包（{}）→ stage_package → Engine::swap(stage, gen {generation})",
                    result.label
                ),
                result.transcript.clone(),
            )),
            owner: if result.refused_by_validation() {
                None
            } else {
                Some("C8".to_string())
            },
        });
    }

    scenario.record(Assertion {
        id: "4.5".to_string(),
        claim: "每一次拒绝都在 runtime.db 的 hot_swaps 里留下一条 refused 与中文原因".to_string(),
        expected: "4 行 outcome=refused，reason 非空且是中文".to_string(),
        observed: format!(
            "hot_swaps {} 行；refused {} 行；中文原因 {} 行",
            swaps.lines().count(),
            swaps.matches("outcome=refused").count(),
            swaps
                .lines()
                .filter(|line| line.contains("原因") || line.chars().any(is_cjk))
                .count()
        ),
        verdict: if swaps.matches("outcome=refused").count() >= 4
            && swaps.lines().any(|line| line.chars().any(is_cjk))
        {
            Verdict::Pass
        } else {
            Verdict::Fail
        },
        detail: Some(Detail::new(
            "runtime.db: SELECT * FROM hot_swaps ORDER BY id",
            swaps.clone(),
        )),
        owner: Some("C8".to_string()),
    });

    scenario.note(format!(
        "拒绝前后的 `/api/modules`：\n```json\n{modules}```\n\
         说明：`update_status` 的对外投影（`03 §7` 的更新记录接口）属于 E16，Rust 侧现在没有\
         `/api/update/status` 路由，所以「状态显示中文原因」目前落在 `hot_swaps.reason`\
         与 `ValidationFailure::message()` 上（后者逐条有单测）。前端面板要读它需要 E16 接线。"
    ));
    Ok(scenario)
}

/// The check each poisoned package is supposed to trip, spelled out so the report can
/// assert that it is the *intended* check and not just "some" refusal.
fn expected_check(kind: BrokenKind) -> &'static str {
    match kind {
        BrokenKind::BadSignature => "签名校验失败",
        BrokenKind::BadHash => "文件校验失败",
        BrokenKind::BadRoute => "路由与契约不一致",
        BrokenKind::BadStateVersion => "state_version",
    }
}

fn is_cjk(character: char) -> bool {
    ('\u{4e00}'..='\u{9fff}').contains(&character)
}

/// One refusal attempt.
struct Attempt {
    kind: BrokenKind,
    label: String,
    refused: bool,
    reason: String,
    stage_deleted: bool,
    old_generation_serving: bool,
    old_pid_alive: bool,
    pid_unchanged: bool,
    transcript: String,
}

impl Attempt {
    fn refused_by_validation(&self) -> bool {
        self.refused
    }

    fn verdict(&self) -> Verdict {
        // The reason has to name the check the package was built to trip: a package
        // that is refused for the wrong reason proves nothing about that check.
        if self.refused
            && self.reason.contains(expected_check(self.kind))
            && self.stage_deleted
            && self.old_generation_serving
            && self.old_pid_alive
            && self.pid_unchanged
            && self.reason.chars().any(is_cjk)
        {
            Verdict::Pass
        } else {
            Verdict::Fail
        }
    }

    fn summary(&self, generation: u64, pid: Option<u32>, baseline_status: u16) -> String {
        format!(
            "拒绝={} · 暂存删除={} · 旧代次 gen {generation} 仍 200={}（替换前 {baseline_status}）· \
             pid {pid:?} 存活={} 且未变化={} · 原因=「{}」",
            self.refused,
            self.stage_deleted,
            self.old_generation_serving,
            self.old_pid_alive,
            self.pid_unchanged,
            util::truncate(&self.reason, 120)
        )
    }
}

async fn try_broken(
    world: &mut World,
    kind: BrokenKind,
    generation: u64,
    original_pid: Option<u32>,
) -> Attempt {
    let mut transcript = String::new();
    let package = match super::broken_package(world, kind, 1) {
        Ok(package) => package,
        Err(error) => {
            return Attempt {
                kind,
                label: format!("{kind:?}"),
                refused: false,
                reason: format!("构建损坏包失败：{error}"),
                stage_deleted: false,
                old_generation_serving: false,
                old_pid_alive: false,
                pid_unchanged: false,
                transcript: error,
            }
        }
    };
    let stage_dir = package.stage.directory.clone();
    let package_sha = package.sha.clone();
    let package_label = format!("0.0.{}", kind.label());
    transcript.push_str(&format!(
        "package    = {}\nsha256     = {}\nstage      = {}\n",
        package.path.display(),
        package.sha,
        stage_dir.display()
    ));

    // Hand the live generation to the engine, exactly like the successful path.
    if let Err(error) = world.take_catalog().await {
        return Attempt {
            kind,
            label: format!("{kind:?}"),
            refused: false,
            reason: format!("无法从 Supervisor 移交句柄：{error}"),
            stage_deleted: false,
            old_generation_serving: false,
            old_pid_alive: false,
            pid_unchanged: false,
            transcript,
        };
    }
    let Some(current) = world.live_catalog.take() else {
        return Attempt {
            kind,
            label: format!("{kind:?}"),
            refused: false,
            reason: "live_catalog 为空".to_string(),
            stage_deleted: false,
            old_generation_serving: false,
            old_pid_alive: false,
            pid_unchanged: false,
            transcript,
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
        &package_label,
        &package_sha,
        outcome.record(),
        Some(&reason),
    );
    let stage_deleted = !stage_dir.exists();
    transcript.push_str(&format!(
        "outcome    = {:?}\nreason     = {reason}\nstage\\.exists() after = {}\n",
        outcome.record().as_str(),
        stage_dir.exists()
    ));

    // Give the old generation back to the supervisor, then check it is the *same*
    // process and that it still answers through the gateway.
    let mut old_pid_alive = false;
    let mut pid_unchanged = false;
    if let Some(previous) = {
        let mut outcome = outcome;
        outcome.previous()
    } {
        let returned_pid = previous.child.pid();
        old_pid_alive = returned_pid.is_some_and(crate::world::is_alive);
        pid_unchanged = returned_pid == original_pid;
        transcript.push_str(&format!(
            "previous   = gen {} socket {}\npid        = {returned_pid:?} (原 {original_pid:?}) 存活={old_pid_alive}\n",
            previous.generation,
            previous.socket.display()
        ));
        world.live_catalog = Some(previous);
        world
            .gateway
            .swap_module(gateway::routing::ModuleEndpoint::new(
                "catalog",
                generation,
                world
                    .dirs
                    .socket("catalog", generation)
                    .display()
                    .to_string(),
            ));
    } else {
        // A refusal the engine could not hand back means the generation was dropped,
        // which is the worst possible outcome; record it as such.
        transcript.push_str("previous   = <none returned by the engine>\n");
    }

    // The real test: the same generation answers 200 through the gateway.
    let mut old_generation_serving = false;
    for _ in 0..20 {
        if let Ok(response) = world.gateway_get("/api/movies?limit=1").await {
            if response.status == 200 {
                old_generation_serving = true;
                transcript.push_str(&format!(
                    "GET /api/movies?limit=1 after refusal = HTTP 200 in {:.3} ms\n",
                    response.elapsed.as_secs_f64() * 1000.0
                ));
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    if !old_generation_serving {
        transcript
            .push_str("GET /api/movies?limit=1 after refusal = 没有 200（旧代次没有继续服务）\n");
    }
    let status = world.supervisor.status("catalog").await;
    transcript.push_str(&format!(
        "supervisor = gen {} state {}\n",
        status.as_ref().map_or(0, |status| status.generation),
        status.as_ref().map_or("?", |status| status.state.as_str())
    ));

    Attempt {
        kind,
        label: format!("{kind:?}"),
        refused,
        reason,
        stage_deleted,
        old_generation_serving,
        old_pid_alive,
        pid_unchanged,
        transcript,
    }
}
