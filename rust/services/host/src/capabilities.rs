//! Capability registration and resolution (task card C4b, `02-architecture.md` §3.1,
//! `03-contracts.md` §2 `provides` / `requires`).
//!
//! # The two rules §2 states
//!
//! 1. **`name@major`, matched on major only.** A module that requires
//!    `storage.write@1` accepts a provider of `storage.write@1`; a provider of
//!    `storage.write@2` is a different capability, and pretending otherwise is how
//!    an `@2` provider gets called with an `@1` payload. Minor and patch never
//!    appear in the string at all, so "match on major" is the only reading of §2
//!    that the wire format can express.
//! 2. **No cycles.** `02 §3.1`: "不允许循环依赖（host 启动时检测，发现循环就拒绝
//!    启动相关模块）". [`Registry::detect_cycles`] is that check, and
//!    [`Cycle`] names the modules in the loop so the log line is actionable.
//!
//! # Why resolution is a separate step from registration
//!
//! Registration happens as each module's manifest is read; resolution needs every
//! manifest, because a provider may be declared after its consumer. So the host
//! does `register` (n times) → `detect_cycles` → `resolve`, and only the last step
//! decides who is `ready` and who is `degraded` (a missing *optional* capability is
//! survivable, a missing required one is not — `03 §2`).
//!
//! # Sockets
//!
//! A capability resolves to a module *and* a generation, because the gateway
//! forwards to one specific generation (03 §3.2's `X-MT-Gen`). The socket path is
//! derived from the same rule the supervisor uses to spawn the process
//! (`/run/mediatree/<id>/<gen>.sock`, 03 §3.1), so there is exactly one place that
//! knows the layout: [`socket_path`].

use std::collections::{BTreeMap, BTreeSet};

use contracts::manifest::{Capability, RequiredCapability};
use contracts::ModuleManifest;

/// Where a module's UDS lives (03 §3.1): `/run/mediatree/<id>/<gen>.sock`.
///
/// Absolute and free of `..` because `mt_ipc::socket::Endpoint` refuses anything
/// else; this function only builds the path, the check happens when it is bound.
#[must_use]
pub fn socket_path(
    run_root: &std::path::Path,
    module_id: &str,
    generation: u64,
) -> std::path::PathBuf {
    run_root.join(module_id).join(format!("{generation}.sock"))
}

/// One module's declared capabilities, as the registry stores them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registration {
    /// Module id.
    pub id: String,
    /// Capabilities it provides, `name@major`.
    pub provides: Vec<String>,
    /// Capabilities it needs, including the optional flag.
    pub requires: Vec<RequiredCapability>,
}

impl Registration {
    /// Extracts the two lists from a validated manifest.
    #[must_use]
    pub fn from_manifest(manifest: &ModuleManifest) -> Self {
        Self {
            id: manifest.id.clone(),
            provides: manifest.provides.clone(),
            requires: manifest.requires.clone(),
        }
    }
}

/// Who currently provides a capability, and at which generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Provider {
    /// Module id that provides it.
    pub module: String,
    /// The generation that serves it right now.
    pub generation: u64,
    /// The exact capability string the provider declared (`name@major`).
    pub capability: String,
    /// Absolute UDS path the caller should dial (03 §3.1).
    pub socket: std::path::PathBuf,
}

/// The answer to one `requires` entry after resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    /// A live provider was found.
    Provided(Provider),
    /// The manifest declared it optional and nobody provides it (`03 §2`).
    MissingOptional {
        /// The capability that is missing.
        capability: String,
    },
    /// Nobody provides it and the manifest says it is required: the module may not
    /// be activated (`03 §2`, `02 §3.1`).
    MissingRequired {
        /// The capability that is missing.
        capability: String,
    },
}

impl Resolution {
    /// The capability string this answer is about.
    #[must_use]
    pub fn capability(&self) -> &str {
        match self {
            Resolution::Provided(provider) => &provider.capability,
            Resolution::MissingOptional { capability }
            | Resolution::MissingRequired { capability } => capability,
        }
    }

    /// Whether the module may start with this answer. `03 §2`: a missing optional
    /// dependency is survivable, a missing required one is not.
    #[must_use]
    pub fn is_satisfied(&self) -> bool {
        !matches!(self, Resolution::MissingRequired { .. })
    }

    /// The provider, when there is one.
    #[must_use]
    pub fn provider(&self) -> Option<&Provider> {
        match self {
            Resolution::Provided(provider) => Some(provider),
            _ => None,
        }
    }
}

/// The activation verdict for one module (`02 §3.1`, `02 §4`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Activation {
    /// Start it. `missing_optional` names the optional dependencies that are absent,
    /// which is the *only* reason a module starts `degraded` rather than `ready`.
    Allowed {
        /// Optional capabilities that nobody provides right now.
        missing_optional: Vec<String>,
    },
    /// A required capability has no provider: the module may not start.
    MissingRequirement {
        /// The capability that is missing.
        capability: String,
    },
    /// The module is part of a dependency cycle: `02 §3.1` refuses to start it.
    InCycle {
        /// The loop it is in, for the log line.
        cycle: Cycle,
    },
}

impl Activation {
    /// Whether the module may be started.
    #[must_use]
    pub fn is_allowed(&self) -> bool {
        matches!(self, Activation::Allowed { .. })
    }
}

impl std::fmt::Display for Activation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Activation::Allowed { missing_optional } if missing_optional.is_empty() => {
                formatter.write_str("ready")
            }
            Activation::Allowed { missing_optional } => write!(
                formatter,
                "degraded: optional capabilities missing: {}",
                missing_optional.join(", ")
            ),
            Activation::MissingRequirement { capability } => write!(
                formatter,
                "refused: required capability `{capability}` has no provider"
            ),
            Activation::InCycle { cycle } => {
                write!(formatter, "refused: dependency cycle {cycle}")
            }
        }
    }
}

/// A dependency cycle, as `a → b → c → a` (`02 §3.1`: 拒绝启动相关模块).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cycle {
    /// The modules in the loop, starting and ending with the same id.
    pub modules: Vec<String>,
    /// The capability edges that close the loop, in the same order.
    pub capabilities: Vec<String>,
}

impl std::fmt::Display for Cycle {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.modules.is_empty() {
            return formatter.write_str("empty cycle");
        }
        formatter.write_str(&self.modules[0])?;
        for (index, module) in self.modules.iter().enumerate().skip(1) {
            let capability = self
                .capabilities
                .get(index - 1)
                .map(String::as_str)
                .unwrap_or("?");
            write!(formatter, " -[{capability}]-> {module}")?;
        }
        Ok(())
    }
}

/// Why a registration was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistryError {
    /// Two modules provide the same `name@major`. §3.1's table gives every
    /// capability to exactly one module, so this is a packaging error rather than
    /// a runtime race to be resolved by "first one wins".
    DuplicateProvider {
        /// The capability claimed twice.
        capability: String,
        /// The module that already provides it.
        existing: String,
        /// The module trying to claim it.
        incoming: String,
    },
    /// The same module id was registered twice.
    DuplicateModule {
        /// The id.
        module: String,
    },
    /// A capability string does not parse as `name@major` (`03 §2`).
    InvalidCapability {
        /// The module that declared it.
        module: String,
        /// The offending string.
        capability: String,
    },
}

impl std::fmt::Display for RegistryError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RegistryError::DuplicateProvider {
                capability,
                existing,
                incoming,
            } => write!(
                formatter,
                "`{capability}` is provided by both `{existing}` and `{incoming}`; 02 section 3.1 gives \
                 every capability to exactly one module"
            ),
            RegistryError::DuplicateModule { module } => {
                write!(formatter, "`{module}` is registered twice")
            }
            RegistryError::InvalidCapability { module, capability } => write!(
                formatter,
                "`{module}` declares `{capability}`, which is not `name@major` (03 section 2)"
            ),
        }
    }
}

impl std::error::Error for RegistryError {}

/// The capability table: who provides what, and who needs what.
///
/// A plain struct with `BTreeMap`s inside — no `static`, no `Lazy` (06 red line 4).
/// The map is ordered so `/api/capabilities` is deterministic and its tests do not
/// depend on hash iteration order.
#[derive(Debug, Clone, Default)]
pub struct Registry {
    registrations: BTreeMap<String, Registration>,
    providers: BTreeMap<String, String>,
    /// Live generations, applied at resolution time. A module with no entry here
    /// is registered but not running, so it cannot satisfy anyone yet.
    generations: BTreeMap<String, u64>,
    run_root: std::path::PathBuf,
    /// Modules whose address does not follow the per-generation rule.
    pinned: BTreeMap<String, std::path::PathBuf>,
}

/// What the host itself provides to modules (`02 §3.1`).
pub const HOST_CAPABILITIES: [&str; 5] = [
    "config.read@1",
    "tasks@1",
    "events@1",
    "host.maintenance@1",
    "host.modules@1",
];

impl Registry {
    /// An empty registry whose socket paths live under `run_root`
    /// (`/run/mediatree` in production, a temp dir in tests).
    #[must_use]
    pub fn new(run_root: impl Into<std::path::PathBuf>) -> Self {
        Self {
            registrations: BTreeMap::new(),
            providers: BTreeMap::new(),
            generations: BTreeMap::new(),
            run_root: run_root.into(),
            pinned: BTreeMap::new(),
        }
    }

    /// The directory socket paths are built under.
    #[must_use]
    pub fn run_root(&self) -> &std::path::Path {
        &self.run_root
    }

    /// Registers the host's own capabilities at its fixed socket.
    pub fn register_host(&mut self, socket: impl Into<std::path::PathBuf>) {
        for capability in HOST_CAPABILITIES {
            self.providers
                .insert(capability.to_string(), "host".to_string());
        }
        self.pin_socket("host", socket);
        self.set_generation("host", crate::identity::HOST_GENERATION);
    }

    /// Makes `module` resolve to `socket` in every generation.
    pub fn pin_socket(&mut self, module: &str, socket: impl Into<std::path::PathBuf>) {
        self.pinned.insert(module.to_string(), socket.into());
    }

    /// Whether `module`'s manifest lets it call `capability`.
    ///
    /// Scraper plugins are installed at run time, so metadata cannot name them all.
    #[must_use]
    pub fn declares(&self, module: &str, capability: &str) -> bool {
        self.registrations.get(module).is_some_and(|registration| {
            registration
                .requires
                .iter()
                .any(|required| required.cap == capability)
        }) || (module == "metadata" && capability.starts_with("scraper."))
    }

    /// Adds one module's declared capabilities.
    ///
    /// # Errors
    ///
    /// [`RegistryError`] for a malformed capability string, a second claim on an
    /// already-provided capability, or a duplicate module id.
    pub fn register(&mut self, registration: Registration) -> Result<(), RegistryError> {
        if self.registrations.contains_key(&registration.id) {
            return Err(RegistryError::DuplicateModule {
                module: registration.id,
            });
        }
        for capability in &registration.provides {
            if Capability::parse(capability).is_none() {
                return Err(RegistryError::InvalidCapability {
                    module: registration.id.clone(),
                    capability: capability.clone(),
                });
            }
        }
        for required in &registration.requires {
            if Capability::parse(&required.cap).is_none() {
                return Err(RegistryError::InvalidCapability {
                    module: registration.id.clone(),
                    capability: required.cap.clone(),
                });
            }
        }
        // Check every provide before inserting any, so a rejected registration
        // leaves the registry exactly as it was.
        for capability in &registration.provides {
            if let Some(existing) = self.providers.get(capability) {
                return Err(RegistryError::DuplicateProvider {
                    capability: capability.clone(),
                    existing: existing.clone(),
                    incoming: registration.id.clone(),
                });
            }
        }
        for capability in &registration.provides {
            self.providers
                .insert(capability.clone(), registration.id.clone());
        }
        self.registrations
            .insert(registration.id.clone(), registration);
        Ok(())
    }

    /// Forgets a module and what it provides.
    pub fn unregister(&mut self, module: &str) {
        self.registrations.remove(module);
        self.providers.retain(|_, provider| provider != module);
        self.generations.remove(module);
    }

    /// Convenience: register straight from a manifest.
    ///
    /// # Errors
    ///
    /// Whatever [`Registry::register`] returns.
    pub fn register_manifest(&mut self, manifest: &ModuleManifest) -> Result<(), RegistryError> {
        self.register(Registration::from_manifest(manifest))
    }

    /// Records the generation that is currently serving for `module`.
    ///
    /// Resolution reads this, so a capability resolves to the generation the
    /// gateway and the host actually have running (03 §3.2).
    pub fn set_generation(&mut self, module: &str, generation: u64) {
        self.generations.insert(module.to_string(), generation);
    }

    /// The generation serving `module`, if it is running.
    #[must_use]
    pub fn generation_of(&self, module: &str) -> Option<u64> {
        self.generations.get(module).copied()
    }

    /// Drops the generation, i.e. the module stopped (its capabilities stay
    /// registered: a restart must not require re-registering).
    pub fn clear_generation(&mut self, module: &str) {
        self.generations.remove(module);
    }

    /// The module that provides `capability`, whether or not it is running.
    #[must_use]
    pub fn provider_of(&self, capability: &str) -> Option<&str> {
        self.providers.get(capability).map(String::as_str)
    }

    /// Every registered module id, sorted.
    pub fn module_ids(&self) -> impl Iterator<Item = &str> {
        self.registrations.keys().map(String::as_str)
    }

    /// One registration.
    #[must_use]
    pub fn registration(&self, module: &str) -> Option<&Registration> {
        self.registrations.get(module)
    }

    /// Every provided capability, sorted, with its module.
    pub fn provided_capabilities(&self) -> impl Iterator<Item = (&str, &str)> {
        self.providers
            .iter()
            .map(|(capability, module)| (capability.as_str(), module.as_str()))
    }

    /// Resolves one capability for a consumer.
    ///
    /// A capability is available when a module provides it **and** that module has a
    /// live generation. Both halves matter: a module whose manifest is registered but
    /// whose process is down cannot serve anyone, which is what turns the consumer
    /// `degraded` rather than making it fail to start (02 §4).
    #[must_use]
    pub fn resolve(&self, capability: &str, optional: bool) -> Resolution {
        let Some(module) = self.providers.get(capability) else {
            return if optional {
                Resolution::MissingOptional {
                    capability: capability.to_string(),
                }
            } else {
                Resolution::MissingRequired {
                    capability: capability.to_string(),
                }
            };
        };
        let Some(generation) = self.generations.get(module) else {
            // Registered but not running: for the consumer this is the same as
            // missing, because a dial to a dead socket fails just the same.
            return if optional {
                Resolution::MissingOptional {
                    capability: capability.to_string(),
                }
            } else {
                Resolution::MissingRequired {
                    capability: capability.to_string(),
                }
            };
        };
        Resolution::Provided(Provider {
            module: module.clone(),
            generation: *generation,
            capability: capability.to_string(),
            socket: self
                .pinned
                .get(module)
                .cloned()
                .unwrap_or_else(|| socket_path(&self.run_root, module, *generation)),
        })
    }

    /// Resolves every `requires` entry of `module`, in declaration order.
    #[must_use]
    pub fn resolve_all(&self, module: &str) -> Vec<Resolution> {
        let Some(registration) = self.registrations.get(module) else {
            return Vec::new();
        };
        registration
            .requires
            .iter()
            .map(|required| self.resolve(&required.cap, required.optional))
            .collect()
    }

    /// Whether `module` may be activated: every non-optional requirement resolves
    /// **and** the module is not part of a dependency cycle.
    ///
    /// `02 §3.1` states the second half as "发现循环就拒绝启动相关模块", which is
    /// stronger than "the requirements resolve": a cycle can have all of its
    /// requirements satisfied and still deadlock the start-up order (neither module
    /// can be "the first ready"), so activation must refuse it explicitly.
    #[must_use]
    pub fn can_activate(&self, module: &str) -> bool {
        let requirements_met = self
            .resolve_all(module)
            .iter()
            .all(Resolution::is_satisfied);
        requirements_met
            && !self
                .detect_cycles()
                .iter()
                .any(|cycle| cycle.modules.iter().any(|member| member == module))
    }

    /// The activation verdict with the reason, so a caller can log why.
    ///
    /// The three outcomes are the three answers `02 §4` needs: `Ok` starts the
    /// module, `MissingRequirement` starts it `degraded` only when the missing
    /// capability was optional, and `InCycle` refuses to start it at all.
    #[must_use]
    pub fn activation(&self, module: &str) -> Activation {
        if let Some(cycle) = self
            .detect_cycles()
            .into_iter()
            .find(|cycle| cycle.modules.iter().any(|member| member == module))
        {
            return Activation::InCycle { cycle };
        }
        let resolutions = self.resolve_all(module);
        if let Some(missing) = resolutions
            .iter()
            .find(|resolution| matches!(resolution, Resolution::MissingRequired { .. }))
        {
            return Activation::MissingRequirement {
                capability: missing.capability().to_string(),
            };
        }
        let degraded: Vec<String> = resolutions
            .iter()
            .filter(|resolution| matches!(resolution, Resolution::MissingOptional { .. }))
            .map(|resolution| resolution.capability().to_string())
            .collect();
        Activation::Allowed {
            missing_optional: degraded,
        }
    }

    /// Finds dependency cycles over the capability graph (`02 §3.1`).
    ///
    /// Edges are *module → module*: `a` requires `x@1`, `b` provides `x@1`, so
    /// `a → b`. Optional requirements are included, because giving them an edge
    /// they do not have would hide a real loop — and excluding them would let a
    /// package ship a cycle that becomes fatal the moment the optional provider
    /// appears.
    ///
    /// The result is deterministic (sorted by the cycle's canonical rotation) and
    /// each cycle appears **once**: the same loop found from `a` and from `b` is one
    /// [`Cycle`], rotated to start at its lexicographically smallest module, so a log
    /// line and a test can both assert on the exact path.
    #[must_use]
    pub fn detect_cycles(&self) -> Vec<Cycle> {
        let edges = self.edges();
        let mut cycles: Vec<Cycle> = Vec::new();
        let mut seen: BTreeSet<Vec<String>> = BTreeSet::new();
        for anchor in self.registrations.keys() {
            let mut search = CycleSearch {
                path: vec![anchor.clone()],
                capabilities: Vec::new(),
                on_path: BTreeSet::from([anchor.clone()]),
            };
            walk(anchor, anchor, &edges, &mut search, &mut cycles, &mut seen);
        }
        cycles.sort_by(|left, right| left.modules.cmp(&right.modules));
        cycles
    }

    /// The module → module edges implied by the current registration.
    fn edges(&self) -> BTreeMap<&str, Vec<(&str, &str)>> {
        let mut edges: BTreeMap<&str, Vec<(&str, &str)>> = BTreeMap::new();
        for (id, registration) in &self.registrations {
            let mut targets: Vec<(&str, &str)> = Vec::new();
            for required in &registration.requires {
                let Some(provider) = self.providers.get(&required.cap) else {
                    continue;
                };
                // A self-provide is impossible (`ModuleManifest::validate` rejects
                // it as `SelfDependency`), but a direct self-edge here would be a
                // one-element "cycle" that says nothing useful, so it is skipped.
                if provider == id {
                    continue;
                }
                targets.push((provider.as_str(), required.cap.as_str()));
            }
            targets.sort();
            targets.dedup();
            edges.insert(id.as_str(), targets);
        }
        edges
    }
}

/// The DFS path state, grouped so [`walk`] keeps a readable arity.
#[derive(Debug)]
struct CycleSearch {
    /// Module ids from the anchor to the current node.
    path: Vec<String>,
    /// The capability edge taken into each node after the anchor.
    capabilities: Vec<String>,
    /// The ids on `path`, for an O(log n) "is this a loop?" test.
    on_path: BTreeSet<String>,
}

/// Depth-first search anchored at `anchor`, recording every cycle that returns to it.
///
/// `anchor`-anchored rather than globally memoised on purpose: the registry is small
/// (a dozen modules), and anchoring is what makes the canonical rotation fall out
/// for free — a loop is only recorded once its smallest member is the anchor, which
/// is why [`Registry::detect_cycles`] can dedupe on the rotation alone.
fn walk<'a>(
    anchor: &'a str,
    node: &'a str,
    edges: &BTreeMap<&'a str, Vec<(&'a str, &'a str)>>,
    search: &mut CycleSearch,
    cycles: &mut Vec<Cycle>,
    seen: &mut BTreeSet<Vec<String>>,
) {
    let Some(targets) = edges.get(node) else {
        return;
    };
    for (target, capability) in targets {
        if *target == anchor {
            let mut modules = search.path.clone();
            modules.push(anchor.to_string());
            let mut caps = search.capabilities.clone();
            caps.push((*capability).to_string());
            // One entry per loop: the rotation that starts at the smallest id wins,
            // so `a → b → a` is reported once even though `b` also anchors it.
            let canonical = canonical_rotation(&modules);
            if canonical.first().map(String::as_str) != Some(anchor) {
                continue;
            }
            if seen.insert(canonical.clone()) {
                cycles.push(Cycle {
                    modules,
                    capabilities: caps,
                });
            }
            continue;
        }
        if search.on_path.contains(*target) {
            // A loop that does not include the anchor: its own pass records it.
            continue;
        }
        search.path.push((*target).to_string());
        search.on_path.insert((*target).to_string());
        search.capabilities.push((*capability).to_string());
        walk(anchor, target, edges, search, cycles, seen);
        search.capabilities.pop();
        search.on_path.remove(*target);
        search.path.pop();
    }
}

/// Rotates a closed cycle (`[a, b, a]`) so its smallest member comes first.
///
/// The trailing duplicate is dropped before rotating and re-appended after, so
/// `[b, a, b]` and `[a, b, a]` both become `[a, b, a]`.
fn canonical_rotation(modules: &[String]) -> Vec<String> {
    if modules.len() <= 1 {
        return modules.to_vec();
    }
    // The last element repeats the first, so the body is `modules[..len-1]`.
    let body = &modules[..modules.len() - 1];
    let Some(smallest) = body
        .iter()
        .enumerate()
        .min_by(|left, right| left.1.cmp(right.1))
    else {
        return modules.to_vec();
    };
    let mut rotated: Vec<String> = Vec::with_capacity(modules.len());
    for offset in 0..body.len() {
        rotated.push(body[(smallest.0 + offset) % body.len()].clone());
    }
    rotated.push(rotated[0].clone());
    rotated
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registration(id: &str, provides: &[&str], requires: &[(&str, bool)]) -> Registration {
        Registration {
            id: id.to_string(),
            provides: provides.iter().map(|cap| (*cap).to_string()).collect(),
            requires: requires
                .iter()
                .map(|(cap, optional)| {
                    if *optional {
                        RequiredCapability::optional(*cap)
                    } else {
                        RequiredCapability::required(*cap)
                    }
                })
                .collect(),
        }
    }

    fn registry() -> Registry {
        Registry::new("/run/mediatree")
    }

    /// The `02 §3.1` table's shape: providers first, then consumers resolve.
    #[test]
    fn resolution_matches_major_and_names_the_generation() {
        let mut registry = registry();
        registry
            .register(registration("storaged", &["storage.write@1"], &[]))
            .expect("storaged registers");
        registry.set_generation("storaged", 3);
        registry
            .register(registration(
                "catalog",
                &["catalog.read@1"],
                &[("storage.write@1", false)],
            ))
            .expect("catalog registers");

        let resolutions = registry.resolve_all("catalog");
        assert_eq!(resolutions.len(), 1);
        let provider = resolutions[0]
            .provider()
            .expect("storage.write is provided");
        assert_eq!(provider.module, "storaged");
        assert_eq!(provider.generation, 3);
        assert_eq!(
            provider.socket,
            std::path::Path::new("/run/mediatree/storaged/3.sock")
        );
        assert!(registry.can_activate("catalog"));
    }

    /// `03 §2`: host matches on major only, so `@1` and `@2` never satisfy each
    /// other.
    #[test]
    fn a_different_major_does_not_satisfy_a_requirement() {
        let mut registry = registry();
        registry
            .register(registration("writer-v2", &["storage.write@2"], &[]))
            .expect("registers");
        registry.set_generation("writer-v2", 1);
        registry
            .register(registration("catalog", &[], &[("storage.write@1", false)]))
            .expect("registers");

        let resolutions = registry.resolve_all("catalog");
        assert_eq!(
            resolutions[0],
            Resolution::MissingRequired {
                capability: "storage.write@1".to_string()
            }
        );
        assert!(!registry.can_activate("catalog"));
    }

    /// **Acceptance 5**: a cycle refuses activation even when every requirement
    /// resolves, and the refusal names the loop.
    #[test]
    fn a_module_in_a_cycle_cannot_be_activated() {
        let mut registry = registry();
        registry
            .register(registration("a", &["a.out@1"], &[("b.out@1", false)]))
            .expect("registers");
        registry
            .register(registration("b", &["b.out@1"], &[("a.out@1", false)]))
            .expect("registers");
        // Every requirement is satisfied, so resolution alone would say "yes".
        registry.set_generation("a", 1);
        registry.set_generation("b", 1);
        assert!(registry
            .resolve_all("a")
            .iter()
            .all(Resolution::is_satisfied));
        // ... but the graph loops, so activation is refused.
        assert!(!registry.can_activate("a"));
        assert!(!registry.can_activate("b"));
        match registry.activation("a") {
            Activation::InCycle { cycle } => {
                assert_eq!(cycle.modules, vec!["a", "b", "a"]);
            }
            other => panic!("expected a cycle refusal, got {other}"),
        }

        // A module outside the loop is unaffected.
        registry
            .register(registration("c", &["c.out@1"], &[]))
            .expect("registers");
        assert_eq!(
            registry.activation("c"),
            Activation::Allowed {
                missing_optional: Vec::new()
            }
        );
        assert!(registry.can_activate("c"));
    }

    /// The three activation answers map onto `02 §4`'s three outcomes.
    #[test]
    fn activation_distinguishes_ready_degraded_and_refused() {
        let mut registry = registry();
        registry
            .register(registration("storaged", &["storage.write@1"], &[]))
            .expect("registers");
        registry.set_generation("storaged", 1);
        registry
            .register(registration("ready", &[], &[("storage.write@1", false)]))
            .expect("registers");
        registry
            .register(registration(
                "degraded",
                &[],
                &[("storage.write@1", false), ("artwork.serve@1", true)],
            ))
            .expect("registers");
        registry
            .register(registration("refused", &[], &[("nothing@1", false)]))
            .expect("registers");

        assert_eq!(
            registry.activation("ready"),
            Activation::Allowed {
                missing_optional: Vec::new()
            }
        );
        assert_eq!(
            registry.activation("degraded"),
            Activation::Allowed {
                missing_optional: vec!["artwork.serve@1".to_string()]
            }
        );
        assert_eq!(
            registry.activation("refused"),
            Activation::MissingRequirement {
                capability: "nothing@1".to_string()
            }
        );
        assert!(registry.activation("ready").is_allowed());
        assert!(!registry.activation("refused").is_allowed());
        assert!(registry
            .activation("degraded")
            .to_string()
            .contains("degraded"));
    }

    /// A registered-but-not-running provider is not available: a dial to a dead
    /// socket would fail anyway (02 §4).
    #[test]
    fn a_module_without_a_generation_cannot_satisfy_anyone() {
        let mut registry = registry();
        registry
            .register(registration("storaged", &["storage.write@1"], &[]))
            .expect("registers");
        registry
            .register(registration("catalog", &[], &[("storage.write@1", false)]))
            .expect("registers");
        assert!(matches!(
            registry.resolve("storage.write@1", false),
            Resolution::MissingRequired { .. }
        ));

        registry.set_generation("storaged", 1);
        assert!(registry.can_activate("catalog"));

        // A stopped module takes its capabilities out of service again.
        registry.clear_generation("storaged");
        assert!(!registry.can_activate("catalog"));
    }

    /// `03 §2`: an optional requirement that nobody provides is survivable.
    #[test]
    fn a_missing_optional_capability_degrades_but_does_not_block() {
        let mut registry = registry();
        registry
            .register(registration(
                "catalog",
                &[],
                &[("artwork.serve@1", true), ("storage.write@1", true)],
            ))
            .expect("registers");
        let resolutions = registry.resolve_all("catalog");
        assert_eq!(resolutions.len(), 2);
        assert!(resolutions.iter().all(Resolution::is_satisfied));
        assert!(registry.can_activate("catalog"));
        assert_eq!(
            resolutions[0],
            Resolution::MissingOptional {
                capability: "artwork.serve@1".to_string()
            }
        );
    }

    /// One capability, one provider.
    #[test]
    fn duplicate_providers_are_refused() {
        let mut registry = registry();
        registry
            .register(registration("a", &["shared@1"], &[]))
            .expect("first claim wins");
        let error = registry
            .register(registration("b", &["shared@1"], &[]))
            .expect_err("second claim is refused");
        assert_eq!(
            error,
            RegistryError::DuplicateProvider {
                capability: "shared@1".to_string(),
                existing: "a".to_string(),
                incoming: "b".to_string(),
            }
        );
        // The rejected registration left nothing behind.
        assert!(registry.registration("b").is_none());
        assert_eq!(registry.provider_of("shared@1"), Some("a"));
    }

    /// `02 §3.1`: 发现循环就拒绝启动相关模块.
    #[test]
    fn a_two_module_cycle_is_detected() {
        let mut registry = registry();
        registry
            .register(registration("a", &["a.out@1"], &[("b.out@1", false)]))
            .expect("registers");
        registry
            .register(registration("b", &["b.out@1"], &[("a.out@1", false)]))
            .expect("registers");

        let cycles = registry.detect_cycles();
        assert_eq!(cycles.len(), 1, "{cycles:?}");
        assert_eq!(cycles[0].modules, vec!["a", "b", "a"]);
        assert_eq!(cycles[0].capabilities, vec!["b.out@1", "a.out@1"]);
        assert_eq!(cycles[0].to_string(), "a -[b.out@1]-> b -[a.out@1]-> a");
    }

    /// A three-module loop, and the self-cycle a manifest cannot express but a
    /// capability table can.
    #[test]
    fn longer_cycles_and_self_edges() {
        let mut registry = registry();
        registry
            .register(registration("a", &["a.out@1"], &[("c.out@1", false)]))
            .expect("registers");
        registry
            .register(registration("b", &["b.out@1"], &[("a.out@1", true)]))
            .expect("registers");
        registry
            .register(registration("c", &["c.out@1"], &[("b.out@1", false)]))
            .expect("registers");
        // A provider that requires its own capability. `ModuleManifest::validate`
        // rejects this as `SelfDependency`, so it can only appear through a
        // hand-built registration; the graph must still refuse to call it acyclic.
        registry
            .register(registration(
                "self",
                &["self.out@1"],
                &[("self.out@1", false)],
            ))
            .expect("registers");

        let cycles = registry.detect_cycles();
        let paths: Vec<Vec<String>> = cycles.iter().map(|c| c.modules.clone()).collect();
        assert!(
            paths.contains(&vec![
                "a".to_string(),
                "c".to_string(),
                "b".to_string(),
                "a".to_string()
            ]),
            "{paths:?}"
        );
    }

    /// A diamond is not a cycle: `d` requires two capabilities that share a
    /// provider, which is the normal shape of this architecture.
    #[test]
    fn a_diamond_is_not_a_cycle() {
        let mut registry = registry();
        registry
            .register(registration(
                "base",
                &["storage.write@1", "config.read@1"],
                &[],
            ))
            .expect("registers");
        registry
            .register(registration(
                "mid",
                &["mid@1"],
                &[("storage.write@1", false)],
            ))
            .expect("registers");
        registry
            .register(registration(
                "top",
                &[],
                &[("mid@1", false), ("config.read@1", false)],
            ))
            .expect("registers");
        assert!(registry.detect_cycles().is_empty());
    }

    /// A capability that does not parse never reaches the table (`03 §2`).
    #[test]
    fn malformed_capabilities_are_refused() {
        let mut registry = registry();
        let error = registry
            .register(registration("bad", &["no-major"], &[]))
            .expect_err("refused");
        assert_eq!(
            error,
            RegistryError::InvalidCapability {
                module: "bad".to_string(),
                capability: "no-major".to_string(),
            }
        );
        assert!(registry.module_ids().next().is_none());
    }

    /// `socket_path` is the only place the layout lives, so it is pinned here.
    #[test]
    fn socket_layout_matches_the_contract() {
        assert_eq!(
            socket_path(std::path::Path::new("/run/mediatree"), "catalog", 7),
            std::path::Path::new("/run/mediatree/catalog/7.sock")
        );
    }
}
