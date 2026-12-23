//! Which module provides which capability, and where it can be reached now.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use contracts::manifest::{Capability, RequiredCapability};
use contracts::ModuleManifest;

/// Where one generation of a module listens.
#[must_use]
pub fn socket_path(run_root: &Path, module_id: &str, generation: u64) -> PathBuf {
    run_root.join(module_id).join(format!("{generation}.sock"))
}

/// One module's declared capabilities, written `name@major`. Another major version is
/// another capability.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registration {
    /// Module id.
    pub id: String,
    /// What it offers.
    pub provides: Vec<String>,
    /// What it calls.
    pub requires: Vec<RequiredCapability>,
}

/// The running process behind a capability.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Provider {
    /// Module id.
    pub module: String,
    /// The generation that serves it right now.
    pub generation: u64,
    /// Where to call it.
    pub socket: PathBuf,
}

/// Modules that need each other in a circle, so that none of them can start first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cycle {
    /// The modules on the way round; the first one is repeated at the end.
    pub modules: Vec<String>,
    /// The capability each step needs.
    pub capabilities: Vec<String>,
}

impl std::fmt::Display for Cycle {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut modules = self.modules.iter();
        formatter.write_str(modules.next().map_or("", String::as_str))?;
        for (module, capability) in modules.zip(&self.capabilities) {
            write!(formatter, " -[{capability}]-> {module}")?;
        }
        Ok(())
    }
}

/// Why a registration was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistryError {
    /// Another module already provides it.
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
    /// Not of the form `name@major`.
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
            Self::DuplicateProvider {
                capability,
                existing,
                incoming,
            } => write!(
                formatter,
                "能力 {capability} 已由 {existing} 提供，{incoming} 不能重复提供"
            ),
            Self::DuplicateModule { module } => write!(formatter, "模块 {module} 重复"),
            Self::InvalidCapability { module, capability } => write!(
                formatter,
                "模块 {module} 声明的能力 {capability} 不是“名称@主版本”的形式"
            ),
        }
    }
}

impl std::error::Error for RegistryError {}

/// Who provides what, and who needs what.
#[derive(Debug, Clone, Default)]
pub struct Registry {
    registrations: BTreeMap<String, Registration>,
    providers: BTreeMap<String, String>,
    /// Only of modules that accept requests.
    generations: BTreeMap<String, u64>,
    run_root: PathBuf,
    /// Modules whose address is the same in every generation.
    pinned: BTreeMap<String, PathBuf>,
}

/// What the host itself provides.
pub const HOST_CAPABILITIES: [&str; 5] = [
    "config.read@1",
    "tasks@1",
    "events@1",
    "host.maintenance@1",
    "host.modules@1",
];

impl Registry {
    /// An empty registry with its sockets under `run_root`.
    #[must_use]
    pub fn new(run_root: impl Into<PathBuf>) -> Self {
        Self {
            run_root: run_root.into(),
            ..Self::default()
        }
    }

    /// Registers the host's own capabilities at its fixed socket.
    pub fn register_host(&mut self, socket: impl Into<PathBuf>) {
        for capability in HOST_CAPABILITIES {
            self.providers
                .insert(capability.to_string(), "host".to_string());
        }
        self.pin_socket("host", socket);
        self.set_generation("host", crate::identity::HOST_GENERATION);
    }

    /// Makes `module` resolve to `socket` in every generation.
    pub fn pin_socket(&mut self, module: &str, socket: impl Into<PathBuf>) {
        self.pinned.insert(module.to_string(), socket.into());
    }

    /// Whether `module`'s manifest lets it call `capability`.
    ///
    /// Scraper plugins are installed at run time, so metadata cannot name them all.
    #[must_use]
    pub fn declares(&self, module: &str, capability: &str) -> bool {
        let registration = self.registrations.get(module);
        let mut requires = registration.into_iter().flat_map(|found| &found.requires);
        requires.any(|required| required.cap == capability)
            || (module == "metadata" && capability.starts_with("scraper."))
    }

    /// Adds one module's declared capabilities, or none of them.
    ///
    /// # Errors
    ///
    /// [`RegistryError`] for a malformed capability, one that is provided already, or a
    /// duplicate module id.
    pub fn register(&mut self, registration: Registration) -> Result<(), RegistryError> {
        let id = &registration.id;
        if self.registrations.contains_key(id) {
            return Err(RegistryError::DuplicateModule { module: id.clone() });
        }
        let required = registration.requires.iter().map(|required| &required.cap);
        for capability in registration.provides.iter().chain(required) {
            if Capability::parse(capability).is_none() {
                return Err(RegistryError::InvalidCapability {
                    module: id.clone(),
                    capability: capability.clone(),
                });
            }
        }
        for capability in &registration.provides {
            if let Some(existing) = self.providers.get(capability) {
                return Err(RegistryError::DuplicateProvider {
                    capability: capability.clone(),
                    existing: existing.clone(),
                    incoming: id.clone(),
                });
            }
        }
        for capability in &registration.provides {
            self.providers.insert(capability.clone(), id.clone());
        }
        self.registrations.insert(id.clone(), registration);
        Ok(())
    }

    /// [`Registry::register`] with what a manifest declares.
    ///
    /// # Errors
    ///
    /// The same.
    pub fn register_manifest(&mut self, manifest: &ModuleManifest) -> Result<(), RegistryError> {
        self.register(Registration {
            id: manifest.id.clone(),
            provides: manifest.provides.clone(),
            requires: manifest.requires.clone(),
        })
    }

    /// Forgets a module and what it provides.
    pub fn unregister(&mut self, module: &str) {
        self.registrations.remove(module);
        self.providers.retain(|_, provider| provider != module);
        self.generations.remove(module);
    }

    /// Whether `module` has been registered.
    #[must_use]
    pub fn is_registered(&self, module: &str) -> bool {
        self.registrations.contains_key(module)
    }

    /// `module` accepts requests in `generation`.
    pub fn set_generation(&mut self, module: &str, generation: u64) {
        self.generations.insert(module.to_string(), generation);
    }

    /// `module` does not accept requests. What it provides stays registered.
    pub fn clear_generation(&mut self, module: &str) {
        self.generations.remove(module);
    }

    /// The module that provides `capability`, whether or not it is running.
    #[must_use]
    pub fn provider_of(&self, capability: &str) -> Option<&str> {
        self.providers.get(capability).map(String::as_str)
    }

    /// Every provided capability with its module.
    pub fn provided_capabilities(&self) -> impl Iterator<Item = (&str, &str)> {
        self.providers
            .iter()
            .map(|(capability, module)| (capability.as_str(), module.as_str()))
    }

    /// The provider of `capability`, if it accepts requests now.
    #[must_use]
    pub fn resolve(&self, capability: &str) -> Option<Provider> {
        let module = self.providers.get(capability)?;
        let generation = *self.generations.get(module)?;
        let pinned = self.pinned.get(module).cloned();
        Some(Provider {
            module: module.clone(),
            generation,
            socket: pinned.unwrap_or_else(|| socket_path(&self.run_root, module, generation)),
        })
    }

    /// The circles in what the modules need of each other, each reported once and from its
    /// alphabetically first module on. Optional needs count too: such a package would only
    /// work for as long as one of its modules is missing.
    #[must_use]
    pub fn detect_cycles(&self) -> Vec<Cycle> {
        let edges = self.edges();
        let mut cycles = Vec::new();
        for first in edges.keys() {
            let mut way = Way {
                modules: vec![first],
                capabilities: Vec::new(),
            };
            walk(&edges, &mut way, &mut cycles);
        }
        cycles
    }

    /// Module → the modules it needs, and for what.
    fn edges(&self) -> Edges<'_> {
        let needed = |registration: &'_ Registration| {
            let requires = registration.requires.iter();
            let provided = requires.filter_map(|required| {
                let (capability, provider) = self.providers.get_key_value(&required.cap)?;
                (*provider != registration.id).then_some((&**provider, &**capability))
            });
            provided.collect::<BTreeSet<_>>()
        };
        let modules = self.registrations.iter();
        modules.map(|(id, found)| (&**id, needed(found))).collect()
    }
}

type Edges<'a> = BTreeMap<&'a str, BTreeSet<(&'a str, &'a str)>>;

struct Way<'a> {
    modules: Vec<&'a str>,
    capabilities: Vec<&'a str>,
}

fn walk<'a>(edges: &Edges<'a>, way: &mut Way<'a>, cycles: &mut Vec<Cycle>) {
    let (first, here) = (way.modules[0], way.modules[way.modules.len() - 1]);
    for (next, capability) in edges.get(here).into_iter().flatten().copied() {
        way.modules.push(next);
        way.capabilities.push(capability);
        if next == first {
            cycles.push(Cycle {
                modules: way.modules.iter().map(ToString::to_string).collect(),
                capabilities: way.capabilities.iter().map(ToString::to_string).collect(),
            });
        } else if next > first && !way.modules[..way.modules.len() - 1].contains(&next) {
            // A circle through an earlier module is found from there.
            walk(edges, way, cycles);
        }
        way.modules.pop();
        way.capabilities.pop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A registry of `id`, what it provides and what it requires; `?` marks an optional one.
    fn registry(modules: &[(&str, &[&str], &[&str])]) -> Registry {
        let mut registry = Registry::new("/run/mediatree");
        for module in modules {
            registry.register(registration(*module)).expect("register");
        }
        registry
    }

    fn registration((id, provides, requires): (&str, &[&str], &[&str])) -> Registration {
        let requires = requires.iter().map(|cap| match cap.strip_prefix('?') {
            Some(cap) => RequiredCapability::optional(cap),
            None => RequiredCapability::required(*cap),
        });
        Registration {
            id: id.to_string(),
            provides: provides.iter().map(ToString::to_string).collect(),
            requires: requires.collect(),
        }
    }

    #[test]
    fn a_capability_resolves_to_the_generation_that_accepts_requests() {
        let mut registry = registry(&[
            ("catalog", &["catalog.read@1"], &[]),
            ("storaged", &["storage.write@1"], &[]),
        ]);
        registry.pin_socket("storaged", "/run/mediatree/storaged/internal.sock");
        assert_eq!(registry.resolve("catalog.read@1"), None);
        registry.set_generation("catalog", 7);
        registry.set_generation("storaged", 3);
        let found = |cap: &str| {
            let provider = registry.resolve(cap)?;
            let socket = provider.socket.to_string_lossy().into_owned();
            Some((provider.module, provider.generation, socket))
        };
        let catalog = "/run/mediatree/catalog/7.sock".to_string();
        let expected = ("catalog".to_string(), 7, catalog);
        assert_eq!(found("catalog.read@1"), Some(expected));
        let storaged = "/run/mediatree/storaged/internal.sock".to_string();
        let expected = ("storaged".to_string(), 3, storaged);
        assert_eq!(found("storage.write@1"), Some(expected));
        // Another major version is another capability.
        assert_eq!(found("catalog.read@2"), None);
        registry.clear_generation("catalog");
        assert_eq!(registry.resolve("catalog.read@1"), None);
        assert_eq!(registry.provider_of("catalog.read@1"), Some("catalog"));
    }

    #[test]
    fn a_refused_registration_leaves_nothing_behind() {
        let mut registry = registry(&[("a", &["shared@1"], &[])]);
        let refused = [
            (("b", &["b.out@1", "shared@1"][..], &[][..]), "已由 a 提供"),
            (("b", &["b.out@1", "no-major"], &[]), "no-major"),
            (("b", &["b.out@1"], &["x@one"]), "x@one"),
            (("a", &["b.out@1"], &[]), "重复"),
        ];
        for (module, reason) in refused {
            let error = registry
                .register(registration(module))
                .expect_err("refused");
            assert!(error.to_string().contains(reason), "{error}");
            assert!(!registry.is_registered("b"));
            assert_eq!(registry.provider_of("b.out@1"), None);
        }
    }

    #[test]
    fn every_circle_is_found_once() {
        let found = |modules| {
            let cycles = registry(modules).detect_cycles();
            let cycles = cycles.iter().map(ToString::to_string);
            cycles.collect::<Vec<_>>()
        };
        let two = found(&[
            ("b", &["b@1"], &["a@1"]),
            ("a", &["a@1"], &["b@1", "self@1"]),
            ("self", &["self@1"], &["self@1"]),
        ]);
        assert_eq!(two, ["a -[b@1]-> b -[a@1]-> a"]);
        let three = found(&[
            ("a", &["a@1"], &["c@1"]),
            ("b", &["b@1"], &["?a@1"]),
            ("c", &["c@1"], &["b@1"]),
            ("outside", &[], &["a@1", "missing@1"]),
        ]);
        assert_eq!(three, ["a -[c@1]-> c -[b@1]-> b -[a@1]-> a"]);
        let later = found(&[
            ("a", &["a@1"], &["b@1"]),
            ("b", &["b@1"], &["c@1"]),
            ("c", &["c@1"], &["b@1"]),
        ]);
        assert_eq!(later, ["b -[c@1]-> c -[b@1]-> b"]);
        let diamond = found(&[
            ("base", &["x@1", "y@1"], &[]),
            ("mid", &["mid@1"], &["x@1"]),
            ("top", &[], &["mid@1", "y@1"]),
        ]);
        assert!(diamond.is_empty(), "{diamond:?}");
    }
}
