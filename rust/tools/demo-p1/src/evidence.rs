//! Evidence collection: every assertion keeps the command it ran and the raw
//! output it saw, so the gate report can quote both instead of summarising.
//!
//! # Why the shape matters
//!
//! `06-collaboration.md` and `08-verification.md` §3 both forbid paraphrased
//! results ("不得概括"), and a P1 report's value is that it dares to say "不通过".
//! So the structure here is deliberately *hard to lie with*:
//!
//! * an assertion cannot be recorded without a `Detail` value;
//! * a `Detail` always carries the exact command and the exact output, truncated
//!   only by an explicit, recorded rule;
//! * a scenario is `Failed` if **any** assertion failed, and the process exit code
//!   is non-zero — a green-looking summary over a red assertion is not reachable.

use std::fmt::Write as _;
use std::path::PathBuf;

use crate::util;

/// How many bytes of a command's output are kept inline.
///
/// Large responses (a 24-movie catalogue, a tar listing) are truncated with an
/// explicit marker and the full text is written next to the report, so nothing is
/// silently dropped.
pub const INLINE_LIMIT: usize = 4_000;

/// One recorded observation.
#[derive(Debug, Clone)]
pub struct Detail {
    /// What was run, verbatim (shell line, or `fn — args` for in-process checks).
    pub command: String,
    /// The output as it came back. Never paraphrased.
    pub output: String,
    /// How many bytes were dropped by the inline limit.
    pub truncated_bytes: usize,
}

impl Detail {
    /// Records `command` and `output`.
    #[must_use]
    pub fn new(command: impl Into<String>, output: impl Into<String>) -> Self {
        let output: String = output.into();
        let bytes = output.len();
        let (kept, truncated) = if bytes > INLINE_LIMIT {
            let mut cut = INLINE_LIMIT;
            while cut > 0 && !output.is_char_boundary(cut) {
                cut -= 1;
            }
            (output[..cut].to_string(), bytes - cut)
        } else {
            (output, 0)
        };
        Self {
            command: command.into(),
            output: kept,
            truncated_bytes: truncated,
        }
    }

    /// Renders as a fenced block: `$ command` then the output.
    #[must_use]
    pub fn block(&self) -> String {
        let mut text = String::new();
        let _ = writeln!(text, "```");
        for line in self.command.lines() {
            let _ = writeln!(text, "$ {line}");
        }
        for line in self.output.lines() {
            let _ = writeln!(text, "{line}");
        }
        if self.truncated_bytes > 0 {
            let _ = writeln!(text, "… [{} more bytes elided]", self.truncated_bytes);
        }
        let _ = writeln!(text, "```");
        text
    }
}

/// One assertion's verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// The condition held.
    Pass,
    /// The condition did not hold. Never softened to "skipped".
    Fail,
    /// The feature under test does not exist yet, so the condition *cannot* be
    /// evaluated. Distinct from `Fail`: a missing `mod-playback` is a delivered-
    /// versus-promised gap, not a regression, and the report says which.
    NotImplemented,
}

impl Verdict {
    /// The glyph and word used in the report tables.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Pass => "✅ 通过",
            Self::Fail => "❌ 不通过",
            Self::NotImplemented => "⛔ 未实现",
        }
    }

    /// The ASCII tag used in the JSON.
    #[must_use]
    pub fn tag(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::NotImplemented => "not_implemented",
        }
    }
}

/// One assertion inside a scenario.
#[derive(Debug, Clone)]
pub struct Assertion {
    /// Stable id, e.g. `2.1`, quoted by the report.
    pub id: String,
    /// The claim being tested, in the affirmative.
    pub claim: String,
    /// What the spec requires.
    pub expected: String,
    /// What was observed.
    pub observed: String,
    /// The verdict.
    pub verdict: Verdict,
    /// The command and its raw output.
    pub detail: Option<Detail>,
    /// Which card owns the gap when the verdict is not `Pass`.
    pub owner: Option<String>,
}

/// One scenario's results.
#[derive(Debug)]
pub struct Scenario {
    /// Numeric id (`1`..`6`).
    pub id: u32,
    /// Short name.
    pub name: String,
    /// The P1 clause it corresponds to.
    pub requirement: String,
    /// Assertions, in execution order.
    pub assertions: Vec<Assertion>,
    /// Free-form findings recorded while running (not assertions).
    pub notes: Vec<String>,
    /// When the scenario started.
    pub started: String,
    /// How long it took.
    pub elapsed_ms: u128,
}

impl Scenario {
    /// The overall verdict: `Fail` if any assertion failed, otherwise `NotImplemented`
    /// if any was unimplemented, otherwise `Pass`.
    #[must_use]
    pub fn verdict(&self) -> Verdict {
        if self
            .assertions
            .iter()
            .any(|item| item.verdict == Verdict::Fail)
        {
            return Verdict::Fail;
        }
        if self
            .assertions
            .iter()
            .any(|item| item.verdict == Verdict::NotImplemented)
        {
            return Verdict::NotImplemented;
        }
        if self.assertions.is_empty() {
            return Verdict::NotImplemented;
        }
        Verdict::Pass
    }

    /// Appends an assertion and returns it for further mutation.
    pub fn record(&mut self, assertion: Assertion) {
        self.assertions.push(assertion);
    }

    /// Appends a free-form note.
    pub fn note(&mut self, note: impl Into<String>) {
        self.notes.push(note.into());
    }

    /// Counts assertions with `verdict`.
    #[must_use]
    pub fn count(&self, verdict: Verdict) -> usize {
        self.assertions
            .iter()
            .filter(|item| item.verdict == verdict)
            .count()
    }

    /// The markdown section this scenario contributes to `P1.md`.
    #[must_use]
    pub fn markdown(&self) -> String {
        let mut text = String::new();
        let _ = writeln!(text, "### 场景 {} · {}", self.id, self.name);
        let _ = writeln!(text);
        let _ = writeln!(text, "- P1 条件：{}", self.requirement);
        let _ = writeln!(
            text,
            "- 结论：**{}**（{} 项通过 / {} 项不通过 / {} 项未实现）",
            self.verdict().label(),
            self.count(Verdict::Pass),
            self.count(Verdict::Fail),
            self.count(Verdict::NotImplemented)
        );
        let _ = writeln!(
            text,
            "- 开始 / 耗时：{} / {} ms",
            self.started, self.elapsed_ms
        );
        let _ = writeln!(text);

        if !self.assertions.is_empty() {
            let _ = writeln!(text, "| # | 断言 | 期望 | 实测 | 结论 |");
            let _ = writeln!(text, "|---|---|---|---|---|");
            for item in &self.assertions {
                let _ = writeln!(
                    text,
                    "| {} | {} | {} | {} | {} |",
                    item.id,
                    escape_cell(&item.claim),
                    escape_cell(&item.expected),
                    escape_cell(&item.observed),
                    item.verdict.label()
                );
            }
            let _ = writeln!(text);
        }

        for item in &self.assertions {
            let Some(detail) = &item.detail else {
                continue;
            };
            let _ = writeln!(
                text,
                "<details><summary>{} {} · 命令与输出原文</summary>",
                item.id,
                escape_cell(&item.claim)
            );
            let _ = writeln!(text);
            let _ = writeln!(text, "{}", detail.block());
            if let Some(owner) = &item.owner {
                let _ = writeln!(text, "归属：{owner}");
                let _ = writeln!(text);
            }
            let _ = writeln!(text, "</details>");
            let _ = writeln!(text);
        }

        if !self.notes.is_empty() {
            let _ = writeln!(text, "**备注**");
            let _ = writeln!(text);
            for note in &self.notes {
                let _ = writeln!(text, "- {note}");
            }
            let _ = writeln!(text);
        }
        text
    }

    /// The JSON object for `report.json`.
    #[must_use]
    pub fn to_json(&self) -> serde_json::Value {
        let assertions: Vec<serde_json::Value> = self
            .assertions
            .iter()
            .map(|item| {
                serde_json::json!({
                    "id": item.id,
                    "claim": item.claim,
                    "expected": item.expected,
                    "observed": item.observed,
                    "verdict": item.verdict.tag(),
                    "owner": item.owner,
                    "command": item.detail.as_ref().map(|detail| detail.command.clone()),
                    "output": item.detail.as_ref().map(|detail| detail.output.clone()),
                    "truncated_bytes": item.detail.as_ref().map_or(0, |detail| detail.truncated_bytes),
                })
            })
            .collect();
        serde_json::json!({
            "id": self.id,
            "name": self.name,
            "requirement": self.requirement,
            "verdict": self.verdict().tag(),
            "started": self.started,
            "elapsed_ms": self.elapsed_ms,
            "assertions": assertions,
            "notes": self.notes,
        })
    }
}

fn escape_cell(text: &str) -> String {
    text.replace('|', "\\|").replace('\n', " ")
}

/// A whole demo run: the output directory, the scenarios, and the environment
/// facts the report quotes.
#[derive(Debug)]
pub struct Run {
    /// Evidence directory.
    pub out: PathBuf,
    /// Work directory (deleted on success unless `--keep`).
    pub work: PathBuf,
    /// Whether to keep the work tree.
    pub keep: bool,
    /// Whether the performance scenario takes the minimum sample count.
    pub quick: bool,
    /// Scenarios requested.
    pub requested: Vec<u32>,
    /// Collected scenarios.
    pub scenarios: Vec<Scenario>,
    /// Environment facts (uname, versions, load average).
    pub environment: Vec<(String, String)>,
    /// When the run started.
    pub started: String,
}

impl Run {
    /// Prepares `out` and a sibling work directory.
    ///
    /// # Errors
    ///
    /// When the directory cannot be created.
    pub fn begin(
        out: PathBuf,
        keep: bool,
        quick: bool,
        requested: Vec<u32>,
    ) -> Result<Self, String> {
        let work = out.join("work");
        util::ensure_dir(&out)
            .map_err(|error| format!("cannot create {}: {error}", out.display()))?;
        util::ensure_dir(&work)
            .map_err(|error| format!("cannot create {}: {error}", work.display()))?;
        let mut run = Self {
            out,
            work,
            keep,
            quick,
            requested,
            scenarios: Vec::new(),
            environment: Vec::new(),
            started: util::utc_stamp_iso(),
        };
        run.collect_environment();
        Ok(run)
    }

    fn collect_environment(&mut self) {
        let commands: [(&str, &str, &[&str]); 7] = [
            ("uname", "uname", &["-a"]),
            ("rustc", "rustc", &["--version"]),
            ("cargo", "cargo", &["--version"]),
            ("hostname", "hostname", &[]),
            ("sw_vers", "sw_vers", &[]),
            ("cpu", "sysctl", &["-n", "machdep.cpu.brand_string"]),
            ("cores", "sysctl", &["-n", "hw.ncpu"]),
        ];
        for (label, program, args) in commands {
            let output = std::process::Command::new(program).args(args).output();
            let value = match output {
                Ok(output) => String::from_utf8_lossy(&output.stdout).trim().to_string(),
                Err(error) => format!("<unavailable: {error}>"),
            };
            self.environment.push((label.to_string(), value));
        }
        if let Ok(load) = std::fs::read_to_string("/proc/loadavg") {
            self.environment
                .push(("loadavg".to_string(), load.trim().to_string()));
        } else {
            let output = std::process::Command::new("sysctl")
                .args(["-n", "vm.loadavg"])
                .output();
            let value = output
                .ok()
                .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
                .unwrap_or_default();
            self.environment.push(("loadavg".to_string(), value));
        }
    }

    /// A path inside the work tree.
    #[must_use]
    pub fn work_path(&self, relative: &str) -> PathBuf {
        self.work.join(relative)
    }

    /// A path inside the evidence tree.
    #[must_use]
    pub fn out_path(&self, relative: &str) -> PathBuf {
        self.out.join(relative)
    }

    /// Writes a named evidence file and returns its absolute path.
    ///
    /// # Errors
    ///
    /// Propagates an I/O failure: an evidence file that could not be written must
    /// not be quoted.
    pub fn write_evidence(
        &self,
        name: &str,
        contents: impl AsRef<[u8]>,
    ) -> Result<PathBuf, String> {
        let path = self.out_path(name);
        util::write_file(&path, contents)
            .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
        Ok(path)
    }

    /// Adds a finished scenario and writes its section to disk immediately, so a
    /// crash in scenario 5 still leaves scenarios 1–4 recorded.
    ///
    /// # Errors
    ///
    /// Propagates the write failure.
    pub fn push_scenario(&mut self, scenario: Scenario) -> Result<(), String> {
        let name = format!("scenario-{}.md", scenario.id);
        self.write_evidence(&name, scenario.markdown())?;
        self.scenarios.push(scenario);
        Ok(())
    }

    /// The overall verdict across every scenario.
    #[must_use]
    pub fn verdict(&self) -> Verdict {
        if self
            .scenarios
            .iter()
            .any(|scenario| scenario.verdict() == Verdict::Fail)
        {
            return Verdict::Fail;
        }
        if self
            .scenarios
            .iter()
            .any(|scenario| scenario.verdict() == Verdict::NotImplemented)
        {
            return Verdict::NotImplemented;
        }
        Verdict::Pass
    }

    /// The `report.json` document.
    #[must_use]
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "started": self.started,
            "finished": util::utc_stamp_iso(),
            "verdict": self.verdict().tag(),
            "requested": self.requested,
            "out": self.out.display().to_string(),
            "environment": self
                .environment
                .iter()
                .map(|(key, value)| serde_json::json!({ "key": key, "value": value }))
                .collect::<Vec<_>>(),
            "scenarios": self.scenarios.iter().map(Scenario::to_json).collect::<Vec<_>>(),
        })
    }

    /// Writes `report.json` and `summary.md`.
    ///
    /// # Errors
    ///
    /// Propagates the write failure.
    pub fn finish(&self) -> Result<(), String> {
        let json = serde_json::to_string_pretty(&self.to_json())
            .map_err(|error| format!("cannot serialise the report: {error}"))?;
        self.write_evidence("report.json", json)?;
        let mut summary = String::new();
        let _ = writeln!(summary, "# demo-p1 evidence summary");
        let _ = writeln!(summary);
        let _ = writeln!(summary, "- started: {}", self.started);
        let _ = writeln!(summary, "- verdict: {}", self.verdict().label());
        let _ = writeln!(summary);
        let _ = writeln!(
            summary,
            "| scenario | verdict | pass | fail | not implemented |"
        );
        let _ = writeln!(summary, "|---|---|---|---|---|");
        for scenario in &self.scenarios {
            let _ = writeln!(
                summary,
                "| {} · {} | {} | {} | {} | {} |",
                scenario.id,
                scenario.name,
                scenario.verdict().label(),
                scenario.count(Verdict::Pass),
                scenario.count(Verdict::Fail),
                scenario.count(Verdict::NotImplemented)
            );
        }
        self.write_evidence("summary.md", summary)?;
        Ok(())
    }

    /// Removes the work tree unless `--keep`.
    pub fn cleanup(&self) {
        if self.keep {
            println!("[keep] work tree at {}", self.work.display());
            return;
        }
        // Only ever delete the directory this run created, and only if it is the
        // documented `/tmp/demo-p1/...` shape. A verifier that can `rm -rf` an
        // arbitrary path is a worse bug than the one it was looking for.
        let work = self.work.display().to_string();
        if !work.contains("/demo-p1/") || !work.ends_with("/work") {
            eprintln!("demo-p1: refusing to clean {work} (not a demo-p1 work dir)");
            return;
        }
        util::remove_quietly(&self.work);
    }

    /// How many processes this run left behind.
    ///
    /// A demo that cleans its directory but leaves a module running has not cleaned up:
    /// the next run's sockets and ports collide, and "reproducible from a clean state"
    /// stops being true. The count is checked in a unit test and printed at the end of
    /// every run.
    #[must_use]
    pub fn stray_processes(&self) -> Vec<String> {
        let work = self.work.display().to_string();
        let output = std::process::Command::new("ps")
            .args(["-axo", "pid=,command="])
            .output();
        let Ok(output) = output else {
            return Vec::new();
        };
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter(|line| line.contains(&work))
            .map(|line| line.trim().to_string())
            .collect()
    }
}
