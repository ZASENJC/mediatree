//! Which modules may run, and in which order they start.

use std::collections::BTreeSet;

use crate::capabilities::Registry;
use crate::supervisor::ModuleSpec;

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
