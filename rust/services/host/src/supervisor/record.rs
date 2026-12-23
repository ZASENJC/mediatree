//! What the rest of the host learns about the modules.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use super::output::SharedLog;
use super::spec::ModuleSpec;
use crate::capabilities::Registry;
use crate::events::EventLog;
use crate::http::lock;
use crate::lifecycle::ModuleState;
use crate::logs::{say, write_child, ChildStream, LogLevel};
use crate::runtime_db::{ModuleRecord, RuntimeDb};
use crate::tasks::Tasks;

/// The `host_facts` entry with the modules that stay off when the host restarts.
const REMEMBERED: &str = "modules_off";

/// One state transition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateChange {
    /// Module id.
    pub module: String,
    /// Previous state.
    pub from: ModuleState,
    /// New state.
    pub to: ModuleState,
    /// The generation it is about.
    pub generation: u64,
    /// Why, for the user, when something went wrong.
    pub error: Option<String>,
}

/// Why a module stays off across restarts of the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Off {
    /// Somebody switched it off.
    Operator,
    /// This version failed too often. Another one gets a new chance.
    Breaker(String),
}

/// Where transitions go. Everything is optional, so that a test can do without.
#[derive(Debug, Default)]
pub struct Recorder {
    /// `runtime.db` and the event log.
    pub events: Option<EventLog>,
    /// The log file, for transitions and for the output of children.
    pub log: SharedLog,
    /// The capability registry: only a ready module serves its capabilities.
    pub registry: Option<Arc<Mutex<Registry>>>,
    /// Tasks, which a process that ends leaves interrupted.
    pub tasks: Option<Tasks>,
}

impl Recorder {
    fn runtime(&self) -> Option<&Arc<Mutex<RuntimeDb>>> {
        self.events.as_ref().map(EventLog::runtime)
    }

    /// The last generation of `module`, also from earlier runs of the host.
    pub(super) fn last_generation(&self, module: &str) -> u64 {
        self.runtime()
            .and_then(|runtime| lock(runtime).highest_generation(module).ok()?)
            .unwrap_or(0)
    }

    pub(super) fn started(&self, spec: &ModuleSpec, generation: u64) {
        let Some(runtime) = self.runtime() else {
            return;
        };
        let state = ModuleState::Starting.as_str();
        let manifest = &spec.manifest;
        let runtime = lock(runtime);
        let stored = runtime
            .upsert_module(&ModuleRecord {
                id: manifest.id.clone(),
                kind: manifest.kind.as_str().to_string(),
                version: manifest.version.clone(),
                state: state.to_string(),
                generation,
                entry: manifest.entry.clone(),
                hot_swap: manifest.hot_swap.as_str().to_string(),
                last_error: None,
            })
            .and_then(|()| runtime.record_generation_started(spec.id(), generation, state));
        if let Err(error) = stored {
            say(
                LogLevel::Error,
                &format!("无法登记模块 {}：{error}", spec.id()),
            );
        }
    }

    pub(super) fn ended(&self, change: &StateChange, code: Option<i32>) {
        if let Some(runtime) = self.runtime() {
            let state = change.to.as_str();
            let _ = lock(runtime).record_generation_stopped(
                &change.module,
                change.generation,
                state,
                code,
            );
        }
    }

    pub(super) fn record(&self, change: &StateChange) {
        let StateChange {
            module,
            to,
            generation,
            ..
        } = change;
        // Before the event, so that whoever hears of it already finds the new state.
        if let Some(registry) = &self.registry {
            let mut registry = lock(registry);
            if to.accepts_requests() {
                registry.set_generation(module, *generation);
            } else {
                registry.clear_generation(module);
            }
        }
        if let Some(tasks) = &self.tasks {
            match to {
                ModuleState::Stopped | ModuleState::Crashloop | ModuleState::Disabled => {
                    tasks.interrupt(module, *generation);
                }
                ModuleState::Starting => tasks.interrupt(module, generation.saturating_sub(1)),
                ModuleState::Ready | ModuleState::Degraded | ModuleState::Draining => {}
            }
        }
        if let Some(events) = &self.events {
            if let Err(error) = events.record_transition(change) {
                say(
                    LogLevel::Error,
                    &format!("无法记录模块 {module} 的状态：{error}"),
                );
            }
        }
        let (level, reason) = match &change.error {
            Some(error) => (LogLevel::Warning, format!("（{error}）")),
            None => (LogLevel::Info, String::new()),
        };
        let text = format!("{module}@{generation}：{} → {to}{reason}", change.from);
        write_child(
            self.log.as_deref(),
            "host",
            ChildStream::Stdout,
            level,
            &text,
        );
    }

    pub(super) fn off(&self, module: &str) -> Option<Off> {
        self.remembered().remove(module)
    }

    pub(super) fn switched_off(&self) -> Vec<String> {
        let remembered = self.remembered().into_iter();
        let by_operator = remembered.filter(|(_, off)| *off == Off::Operator);
        by_operator.map(|(module, _)| module).collect()
    }

    pub(super) fn forget_failures(&self) {
        let mut remembered = self.remembered();
        remembered.retain(|_, off| *off == Off::Operator);
        self.remember(&remembered);
    }

    pub(super) fn set_off(&self, module: &str, off: Option<Off>) {
        let mut remembered = self.remembered();
        let before = match off {
            Some(off) => remembered.insert(module.to_string(), off.clone()) == Some(off),
            None => remembered.remove(module).is_none(),
        };
        if !before {
            self.remember(&remembered);
        }
    }

    fn remember(&self, off: &BTreeMap<String, Off>) {
        if let Some(runtime) = self.runtime() {
            let text = serde_json::to_string(off).unwrap_or_default();
            if let Err(error) = lock(runtime).set_fact(REMEMBERED, &text) {
                say(LogLevel::Error, &format!("无法记住停用了哪些模块：{error}"));
            }
        }
    }

    fn remembered(&self) -> BTreeMap<String, Off> {
        self.runtime()
            .and_then(|runtime| lock(runtime).fact(REMEMBERED).ok().flatten())
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }
}
