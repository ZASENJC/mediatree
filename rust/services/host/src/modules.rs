//! Which modules may run, and the loops that keep an eye on running ones.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

use crate::capabilities::Registry;
use crate::lifecycle::ModuleState;
use crate::supervisor::{ModuleSpec, Supervisor, READY_PROBE_INTERVAL, READY_PROBE_TIMEOUT};

/// How often a process is checked for having exited.
const EXIT_POLL_INTERVAL: Duration = Duration::from_millis(250);
/// How soon a module that is starting is asked again.
const STARTING_PROBE_INTERVAL: Duration = Duration::from_millis(200);

/// The outcome of [`admit`].
#[derive(Debug, Default)]
pub struct Admission {
    /// Modules that may start, each after the ones it cannot do without.
    pub start: Vec<ModuleSpec>,
    /// Id and reason of the modules that must not.
    pub refused: Vec<(String, String)>,
}

/// Registers what `modules` provide and decides which of them may start.
///
/// Refused are duplicate providers, members of a dependency cycle and modules whose
/// required capability nobody provides. Modules that merely lack an optional one start.
pub fn admit(registry: &mut Registry, modules: Vec<ModuleSpec>) -> Admission {
    let mut admission = Admission::default();
    let mut waiting = Vec::new();
    for module in modules {
        match registry.register_manifest(&module.manifest) {
            Ok(()) => waiting.push(module),
            Err(error) => admission
                .refused
                .push((module.id().to_string(), error.to_string())),
        }
    }
    let cycles = registry.detect_cycles();
    refuse(registry, &mut waiting, &mut admission, |_, module| {
        let cycle = cycles
            .iter()
            .find(|cycle| cycle.modules.iter().any(|member| member == module.id()))?;
        Some(format!("能力依赖成环：{cycle}"))
    });
    // Refusing one module can leave another without its provider.
    while refuse(
        registry,
        &mut waiting,
        &mut admission,
        |registry, module| {
            let missing = required(module).find(|cap| registry.provider_of(cap).is_none())?;
            Some(format!("缺少必需的能力 {missing}"))
        },
    ) {}
    while !waiting.is_empty() {
        let ids: BTreeSet<String> = waiting.iter().map(|m| m.id().to_string()).collect();
        let (blocked, ready): (Vec<_>, Vec<_>) = waiting.into_iter().partition(|module| {
            required(module)
                .filter_map(|cap| registry.provider_of(cap))
                .any(|provider| ids.contains(provider))
        });
        // Cycles are gone, so every round finds at least one.
        debug_assert!(!ready.is_empty());
        let stuck = ready.is_empty();
        admission.start.extend(ready);
        if stuck {
            admission.start.extend(blocked);
            break;
        }
        waiting = blocked;
    }
    admission
}

fn required(module: &ModuleSpec) -> impl Iterator<Item = &str> {
    module
        .manifest
        .requires
        .iter()
        .filter(|required| !required.optional)
        .map(|required| required.cap.as_str())
}

/// Moves the modules `reason` applies to from `waiting` to the refused ones.
fn refuse(
    registry: &mut Registry,
    waiting: &mut Vec<ModuleSpec>,
    admission: &mut Admission,
    reason: impl Fn(&Registry, &ModuleSpec) -> Option<String>,
) -> bool {
    let reasons: Vec<Option<String>> = waiting
        .iter()
        .map(|module| reason(registry, module))
        .collect();
    let mut reasons = reasons.into_iter();
    let before = waiting.len();
    waiting.retain(|module| match reasons.next().flatten() {
        None => true,
        Some(reason) => {
            registry.unregister(module.id());
            admission.refused.push((module.id().to_string(), reason));
            false
        }
    });
    waiting.len() < before
}

/// Asks every running module whether it is ready.
async fn probe_loop(supervisor: Supervisor) {
    loop {
        let mut starting = false;
        for status in supervisor.statuses().await {
            if !status.state.is_running() {
                continue;
            }
            starting |= status.state == ModuleState::Starting;
            let socket = supervisor.socket_of(&status.id, status.generation);
            let token = supervisor.root_key().token(&status.id, status.generation);
            let healthy = probe_once(&socket, &token).await;
            supervisor.record_ready_probe(&status.id, healthy).await;
        }
        let pause = if starting {
            STARTING_PROBE_INTERVAL
        } else {
            READY_PROBE_INTERVAL
        };
        // A module that was just started is probed soon, not after the long pause.
        let mut revisions = supervisor.watch_revision();
        tokio::select! {
            () = tokio::time::sleep(pause) => {}
            _ = revisions.changed() => tokio::time::sleep(STARTING_PROBE_INTERVAL).await,
        }
    }
}

async fn probe_once(socket: &Path, token: &str) -> bool {
    let probe = crate::hotswap::process::probe_ready(socket, token);
    match tokio::time::timeout(READY_PROBE_TIMEOUT, probe).await {
        Ok(Ok(response)) => response.status == 200,
        Ok(Err(_)) | Err(_) => false,
    }
}

/// Reports every process that has exited.
pub async fn exit_watch(supervisor: Supervisor, interval: Duration) {
    loop {
        tokio::time::sleep(interval).await;
        for status in supervisor.statuses().await {
            if let Some(code) = supervisor.poll_exit(&status.id).await {
                supervisor.record_exit(&status.id, code).await;
            }
        }
    }
}

/// Runs both loops until the returned set is dropped.
#[must_use]
pub fn watch(supervisor: &Supervisor) -> tokio::task::JoinSet<()> {
    let mut loops = tokio::task::JoinSet::new();
    loops.spawn(probe_loop(supervisor.clone()));
    loops.spawn(exit_watch(supervisor.clone(), EXIT_POLL_INTERVAL));
    loops
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::tests::spec;

    fn ids(modules: &[ModuleSpec]) -> Vec<&str> {
        modules.iter().map(ModuleSpec::id).collect()
    }

    #[test]
    fn modules_start_after_the_providers_they_require() {
        let mut registry = Registry::new("/run/x");
        let admission = admit(
            &mut registry,
            vec![
                spec("a", &[], &["b.x@1"]),
                spec("b", &["b.x@1"], &["c.x@1"]),
                spec("c", &["c.x@1"], &["gone.x@1?"]),
            ],
        );
        assert_eq!(ids(&admission.start), ["c", "b", "a"]);
        assert!(admission.refused.is_empty(), "{:?}", admission.refused);
    }

    #[test]
    fn only_modules_that_can_work_are_admitted() {
        let mut registry = Registry::new("/run/x");
        let admission = admit(
            &mut registry,
            vec![
                spec("alone", &["alone.x@1"], &[]),
                spec("copy", &["alone.x@1"], &[]),
                spec("loop-a", &["loop.a@1"], &["loop.b@1"]),
                spec("loop-b", &["loop.b@1"], &["loop.a@1"]),
                spec("needs-loop", &["needs.x@1"], &["loop.a@1"]),
                spec("needs-needs", &[], &["needs.x@1"]),
                spec("optional", &[], &["loop.a@1?"]),
            ],
        );
        assert_eq!(ids(&admission.start), ["alone", "optional"]);
        let refused: Vec<&str> = admission
            .refused
            .iter()
            .map(|(id, _)| id.as_str())
            .collect();
        assert_eq!(
            refused,
            ["copy", "loop-a", "loop-b", "needs-loop", "needs-needs"]
        );
        assert!(registry.provider_of("loop.a@1").is_none());
        assert_eq!(registry.provider_of("alone.x@1"), Some("alone"));
    }
}
