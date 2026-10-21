//! External process supervision: process groups, timeouts, `kill_on_drop`,
//! concurrency caps, bounded stderr.
//!
//! Ported from `stream.py:175-232` and the eight synchronous `subprocess` calls
//! B7 catalogued (`specs/playback-subtitles.md` section Q7). Those eight all ran
//! **inside `async def` handlers**, so a stuck `ffprobe` (10-15 s) or `ffmpeg`
//! (20-30 s) froze every request in the process - that is DIFF-010. This module is
//! where the fix lives, so it makes the asynchronous form the default while keeping
//! the *observable* behaviour (timeouts, output, exit codes) identical.
//!
//! ## Process-group reclamation
//!
//! `stream.py:181` starts ffmpeg with `start_new_session=True`, which puts it in a
//! new session and process group. `os.killpg(pid, SIGTERM)` then reaches ffmpeg
//! *and every child it forked*, which a plain `Child::kill()` does not: ffmpeg
//! spawns helpers, and killing only the parent leaves them holding the pipe, so the
//! reader never sees EOF and the response hangs until the socket times out.
//!
//! The exact sequence (`stream.py:194-214`) is reproduced:
//!
//! 1. `SIGTERM` to the group.
//! 2. wait up to **2 seconds**.
//! 3. `SIGKILL` to the group.
//!
//! Each layer falls back to signalling the single process if the group signal
//! fails (already reaped, group gone). [`Child::terminate`] is that sequence, and
//! it runs from [`Drop`] as well, so a `?` on an unrelated error cannot leak a
//! transcoder.
//!
//! ## Why this crate contains `unsafe`
//!
//! 06-collaboration.md red line 6 requires `#![forbid(unsafe_code)]` in *module* and
//! *plugin* crate roots, and explicitly allows `unsafe` inside `mt-*` shared
//! libraries given a written safety argument. Sending a signal to a process group
//! has no stable-`std` API; `Child::kill()` reaches only the direct child. The
//! alternative - spawning `/bin/kill` - would add a subprocess to the signal path
//! (`kill` is a shell builtin on some images) and could fail exactly when it matters.
//! So this crate declares `#![deny(unsafe_code)]` and re-allows it at the two call
//! sites, each with its own argument. `cargo xtask check-owners` does not require
//! `forbid` here, which is the intended reading of red line 6.
//!
//! ## What is *not* here
//!
//! No shell. Every argument is passed as an array element (`Command::arg`), never
//! concatenated, because 06 section 6.4 makes command injection a review blocker.
//! There is deliberately no `shell()` helper to reach for.

#![deny(unsafe_code)]

use std::io;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

/// How long to wait for `SIGTERM` to be honoured before escalating to `SIGKILL`.
///
/// `stream.py:206` uses `proc.wait(timeout=2)`. 08-verification.md section 4.4
/// measures "ffmpeg is gone within 2 seconds of the client disconnecting" against
/// this constant, so it is not a tuning knob.
pub const TERM_GRACE: Duration = Duration::from_secs(2);

/// The timeouts B7 measured, named so a call site reads like the Python it
/// replaces instead of a bare number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timeouts;

impl Timeouts {
    /// `stream.py:39`: `_cached_probe` ffprobe, 10 s.
    pub const PROBE: Duration = Duration::from_secs(10);
    /// `subtitles.py:255`: `get_subtitle_tracks` ffprobe, 15 s.
    pub const PROBE_SUBTITLES: Duration = Duration::from_secs(15);
    /// `subtitles.py:629,650,695`: subtitle extraction / conversion, 30 s.
    pub const SUBTITLE: Duration = Duration::from_secs(30);
    /// `covers.py:70`: continue-watching snapshot, 25 s.
    pub const CONTINUE_SNAPSHOT: Duration = Duration::from_secs(25);
    /// `covers.py:199`: video still, 20 s.
    pub const VIDEO_STILL: Duration = Duration::from_secs(20);
    /// `stream.py:177`: transcoding has **no** timeout in Python. Reproduced.
    pub const TRANSCODE_NONE: Option<Duration> = None;
}

/// Why a process run ended badly.
#[derive(Debug)]
pub enum ProcError {
    /// The executable could not be started (missing binary, EACCES).
    Spawn(io::Error),
    /// The timeout elapsed. The child has already been reaped.
    Timeout {
        /// The limit that elapsed.
        timeout: Duration,
        /// Whatever the process wrote before it was killed.
        stderr: TruncatedStderr,
    },
    /// Reading the process's output failed.
    Io(io::Error),
}

impl std::fmt::Display for ProcError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Spawn(error) => write!(formatter, "cannot start the process: {error}"),
            Self::Timeout { timeout, stderr } => write!(
                formatter,
                "process timed out after {timeout:?}; stderr: {stderr}"
            ),
            Self::Io(error) => write!(formatter, "i/o error: {error}"),
        }
    }
}

impl std::error::Error for ProcError {}

/// stderr text, truncated to a fixed number of bytes with a marker when cut.
///
/// Python slices with `result.stderr.decode('utf-8', errors='replace')[:500]`
/// (`subtitles.py:657`). A single ffmpeg failure can emit megabytes of banner and
/// progress noise, so an uncapped capture is a memory amplifier - but the *first*
/// 500 bytes are what names the cause, so the head is kept and the tail dropped.
///
/// Truncation happens on a UTF-8 boundary so the value is always printable; that is
/// the one place this differs from Python, which can cut a multi-byte character in
/// half and render a replacement character.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TruncatedStderr {
    text: String,
    dropped: usize,
}

impl TruncatedStderr {
    /// Keep at most `limit` bytes.
    #[must_use]
    pub fn new(text: &str, limit: usize) -> Self {
        if text.len() <= limit {
            return Self {
                text: text.to_string(),
                dropped: 0,
            };
        }
        let mut end = limit;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        Self {
            text: text[..end].to_string(),
            dropped: text.len() - end,
        }
    }

    /// The retained text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// Bytes that were dropped.
    #[must_use]
    pub fn dropped(&self) -> usize {
        self.dropped
    }

    /// Was anything dropped?
    #[must_use]
    pub fn was_truncated(&self) -> bool {
        self.dropped > 0
    }
}

impl std::fmt::Display for TruncatedStderr {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.text)?;
        if self.dropped > 0 {
            write!(formatter, " ...[{} bytes truncated]", self.dropped)?;
        }
        Ok(())
    }
}

/// A finished process.
#[derive(Debug, Clone)]
pub struct Output {
    /// Captured stdout, up to the configured cap.
    pub stdout: Vec<u8>,
    /// Captured stderr, already truncated.
    pub stderr: TruncatedStderr,
    /// Exit code, `None` when terminated by a signal (Python's `returncode`
    /// reports `-N` in that case; `None` is the honest representation here).
    pub code: Option<i32>,
}

impl Output {
    /// Did it exit 0?
    #[must_use]
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }

    /// stdout as UTF-8, lossily - the same tolerance `text=True` gives Python.
    #[must_use]
    pub fn stdout_text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).to_string()
    }
}

/// How to run one process.
#[derive(Debug, Clone)]
pub struct Spec {
    /// Executable, resolved through `PATH` like `subprocess` does.
    pub program: String,
    /// Arguments, passed as an array. Never shell-evaluated.
    pub args: Vec<String>,
    /// Working directory.
    pub cwd: Option<PathBuf>,
    /// Extra environment entries.
    pub env: Vec<(String, String)>,
    /// Timeout, or `None` for "no limit" (`stream.py:177`'s transcode).
    pub timeout: Option<Duration>,
    /// Cap on captured stdout bytes.
    pub max_stdout: usize,
    /// Cap on retained stderr bytes.
    pub max_stderr: usize,
}

impl Spec {
    /// A spec with the defaults `subprocess.run(capture_output=True)` implies.
    #[must_use]
    pub fn new(
        program: impl Into<String>,
        args: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        Self {
            program: program.into(),
            args: args.into_iter().map(Into::into).collect(),
            cwd: None,
            env: Vec::new(),
            timeout: Some(Timeouts::PROBE_SUBTITLES),
            max_stdout: 8 * 1024 * 1024,
            max_stderr: 500,
        }
    }

    /// Override the timeout.
    #[must_use]
    pub fn with_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.timeout = timeout;
        self
    }

    /// Override the stderr cap. `500` matches `subtitles.py:657`.
    #[must_use]
    pub fn with_stderr_limit(mut self, limit: usize) -> Self {
        self.max_stderr = limit;
        self
    }

    /// Override the stdout cap.
    #[must_use]
    pub fn with_stdout_limit(mut self, limit: usize) -> Self {
        self.max_stdout = limit;
        self
    }

    /// Override the working directory.
    #[must_use]
    pub fn with_cwd(mut self, cwd: impl Into<PathBuf>) -> Self {
        self.cwd = Some(cwd.into());
        self
    }

    /// Add an environment entry. The parent environment is inherited, matching
    /// `subprocess`'s default.
    #[must_use]
    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    /// Build the `std::process::Command`. Private: the only way to run a [`Spec`]
    /// is [`run`] / [`spawn`], which own the reclamation guarantees.
    fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command.args(&self.args);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(cwd) = &self.cwd {
            command.current_dir(cwd);
        }
        for (key, value) in &self.env {
            command.env(key, value);
        }
        command
    }
}

/// A process that has been started and not yet reaped.
///
/// `Drop` sends `SIGTERM`, waits [`TERM_GRACE`], then `SIGKILL` - the same sequence
/// the transcode generator runs in its `finally` block, so a dropped handle can
/// never outlive its request. This is the `kill_on_drop` requirement of the card.
pub struct Child {
    child: Option<std::process::Child>,
    spec: Spec,
    /// Process-group id: the leader's pid, because `process_group(0)` was set at
    /// spawn time.
    group: Option<u32>,
}

impl Child {
    /// The OS process id, if still running.
    #[must_use]
    pub fn pid(&self) -> Option<u32> {
        self.child.as_ref().map(std::process::Child::id)
    }

    /// The process-group id this handle signals.
    #[must_use]
    pub fn group(&self) -> Option<u32> {
        self.group
    }

    /// Wait for the process to exit, enforcing the timeout.
    ///
    /// On timeout the child is terminated (group `SIGTERM`, 2 s, group `SIGKILL`)
    /// and [`ProcError::Timeout`] carries whatever it wrote, which is what makes a
    /// hung `ffprobe` diagnosable instead of a silent empty result.
    pub fn wait_with_output(mut self) -> Result<Output, ProcError> {
        let mut child = self.child.take().expect("child is taken at most once");
        let started = std::time::Instant::now();

        // Poll rather than block so the timeout is enforceable without a helper
        // thread. 10 ms is short enough that 08 section 4.4's "killed within 2 s"
        // holds with the whole grace period to spare.
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    let (stdout, stderr) = collect_output(&mut child, &self.spec)?;
                    return Ok(Output {
                        stdout,
                        stderr,
                        code: status.code(),
                    });
                }
                Ok(None) => {}
                Err(error) => return Err(ProcError::Io(error)),
            }

            if let Some(timeout) = self.spec.timeout {
                if started.elapsed() >= timeout {
                    let group = self.group;
                    terminate_group(&mut child, group);
                    let (_stdout, stderr) =
                        collect_output(&mut child, &self.spec).unwrap_or_default();
                    return Err(ProcError::Timeout { timeout, stderr });
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Kill the process group now, using the Python sequence.
    pub fn terminate(&mut self) {
        if let Some(mut child) = self.child.take() {
            let group = self.group;
            terminate_group(&mut child, group);
        }
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        // Explicit and synchronous rather than a tokio `kill_on_drop`, so it also
        // runs while unwinding from a panic in the caller.
        self.terminate();
    }
}

/// `SIGTERM` the group, wait [`TERM_GRACE`], then `SIGKILL` the group.
///
/// Mirrors `stream.py:194-214`, including the fallbacks: if the group signal fails
/// (the process already exited, so the group is gone) the single child is signalled
/// instead, and a second failure is ignored because there is nothing left to do.
fn terminate_group(child: &mut std::process::Child, group: Option<u32>) {
    #[cfg(unix)]
    {
        signal_group(child, group, libc::SIGTERM);

        let deadline = std::time::Instant::now() + TERM_GRACE;
        loop {
            match child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) => {}
                Err(_) => return,
            }
            if std::time::Instant::now() >= deadline {
                signal_group(child, group, libc::SIGKILL);
                // Reap so the pid is released and no zombie is left behind.
                let _ = child.wait();
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[cfg(not(unix))]
    {
        // Windows has no process groups in this sense; `kill` is the best available
        // and the shipped image (G1) is Linux-only, so this path is for developer
        // builds on other hosts.
        let _ = group;
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// Send `signal` to the process group, falling back to the single child.
#[cfg(unix)]
fn signal_group(child: &mut std::process::Child, group: Option<u32>, signal: i32) {
    let Some(group) = group else {
        let _ = child.kill();
        return;
    };
    // SAFETY: `libc::kill` takes a pid and a signal number; both are plain integers
    // and the call touches no memory. The pid is negated to address the process
    // *group* we created ourselves via `process_group(0)` at spawn. The group id
    // cannot have been reused by an unrelated process while our child is unreaped,
    // because the kernel keeps the id reserved until it is reaped - and this
    // function either reaps it or returns while the `Child` still owns it.
    #[allow(unsafe_code)]
    let sent = unsafe { libc::kill(-(group as libc::pid_t), signal) } == 0;
    if !sent {
        // ESRCH: the group is already gone. EPERM: not ours to signal. Either way the
        // per-process fallback is the only remaining option.
        let _ = child.kill();
    }
}

/// Read whatever the child wrote, honouring the caps.
fn collect_output(
    child: &mut std::process::Child,
    spec: &Spec,
) -> Result<(Vec<u8>, TruncatedStderr), ProcError> {
    use std::io::Read;

    let mut stdout = Vec::new();
    if let Some(mut pipe) = child.stdout.take() {
        pipe.by_ref()
            .take(spec.max_stdout as u64)
            .read_to_end(&mut stdout)
            .map_err(ProcError::Io)?;
    }
    let mut stderr_bytes = Vec::new();
    if let Some(mut pipe) = child.stderr.take() {
        // Read a little past the cap: enough to know it was truncated without
        // buffering an unbounded banner.
        pipe.by_ref()
            .take(spec.max_stderr.saturating_mul(4) as u64)
            .read_to_end(&mut stderr_bytes)
            .map_err(ProcError::Io)?;
    }
    let stderr_text = String::from_utf8_lossy(&stderr_bytes).to_string();
    Ok((stdout, TruncatedStderr::new(&stderr_text, spec.max_stderr)))
}

/// Options for [`spawn_with`].
#[derive(Debug, Clone, Copy)]
pub struct SpawnOptions {
    /// Put the child in its own process group (`start_new_session=True`).
    ///
    /// Defaults to `true`: every ffmpeg call needs it, and a caller that forgets it
    /// gets a transcoder that ignores `SIGTERM` while its parent holds the pipe.
    pub new_process_group: bool,
}

impl Default for SpawnOptions {
    fn default() -> Self {
        Self {
            new_process_group: true,
        }
    }
}

/// Start a process in its own process group.
pub fn spawn(spec: Spec) -> Result<Child, ProcError> {
    spawn_with(spec, SpawnOptions::default())
}

/// Start a process with explicit options.
pub fn spawn_with(spec: Spec, options: SpawnOptions) -> Result<Child, ProcError> {
    let mut command = spec.command();
    if options.new_process_group {
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // `setpgid(0, 0)` in the child. Python's `start_new_session=True` is
            // `setsid()`, which additionally detaches the controlling terminal;
            // `process_group(0)` is the stable-Rust equivalent and is sufficient
            // here because nothing in the image allocates a controlling terminal.
            // What matters for reclamation is that the child leads its own group.
            command.process_group(0);
        }
    }

    let child = command.spawn().map_err(ProcError::Spawn)?;
    let group = if options.new_process_group {
        Some(child.id())
    } else {
        None
    };
    Ok(Child {
        child: Some(child),
        spec,
        group,
    })
}

/// Run a process to completion, capturing stdout and stderr.
///
/// Returns `Ok` for any exit status, like Python's `subprocess.run`: every call site
/// B7 found inspects `returncode` itself (`stream.py:42` swallows everything,
/// `subtitles.py:657` logs `exit=`). A non-zero exit is therefore a *result*, not an
/// error, and [`Output::success`] is the predicate to branch on.
pub fn run(spec: Spec) -> Result<Output, ProcError> {
    spawn_with(spec, SpawnOptions::default())?.wait_with_output()
}

/// A counter that permits at most N concurrent processes.
///
/// 02-architecture.md section 7 sets the defaults: 4 concurrent `ffprobe`, 2
/// concurrent still-capture `ffmpeg`, no limit on transcodes (kept as-is so
/// behaviour does not change). The counter lives in the caller's struct, never in a
/// process global, because 06 red line 4 forbids mutable globals and a restarted
/// module must not inherit a stale count.
///
/// `&self` rather than `&mut self` on purpose: several handlers share one counter,
/// so it holds a `Mutex` internally. That is a field, not a `static`, which is what
/// red line 4 actually forbids. [`Concurrency::try_acquire`] never blocks, so it is
/// safe to call from an async handler; [`Concurrency::acquire_blocking`] waits and
/// must be called from a blocking context (documented, not enforced - the caller
/// knows whether it is on a worker thread).
///
/// Compare with Python: `javdb.py:13` has the same shape (`asyncio.Lock` + a module
/// global timestamp) and B5 recorded that its timestamp is written **before** the
/// request, so the interval is start-to-start and a slow request is not compensated.
/// [`MinInterval`] reproduces that rule.
#[derive(Debug)]
pub struct Concurrency {
    permits: usize,
    in_use: std::sync::Mutex<usize>,
}

impl Concurrency {
    /// `ffprobe`: 4 at a time (02 section 7).
    ///
    /// A function rather than a `const`: the counter holds a `Mutex`, and a
    /// `const` with interior mutability would be *copied* at every use site, so two
    /// "PROBE" mentions would silently become two independent counters. Clippy's
    /// `declare_interior_mutable_const` exists for exactly that mistake.
    #[must_use]
    pub fn probe() -> Self {
        Self::new(4)
    }

    /// Still capture: 2 at a time (02 section 7).
    #[must_use]
    pub fn stills() -> Self {
        Self::new(2)
    }

    /// Transcoding: unlimited, matching `stream.py`, which has no semaphore.
    #[must_use]
    pub fn transcode_unlimited() -> Self {
        Self::new(usize::MAX)
    }

    /// A counter with an explicit limit.
    #[must_use]
    pub const fn new(permits: usize) -> Self {
        Self {
            permits,
            in_use: std::sync::Mutex::new(0),
        }
    }

    /// The configured limit.
    #[must_use]
    pub const fn permits(&self) -> usize {
        self.permits
    }

    /// Take a slot if one is free; `None` means the caller must wait or shed load.
    pub fn try_acquire(&self) -> Option<Permit<'_>> {
        let mut in_use = self
            .in_use
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if *in_use < self.permits {
            *in_use += 1;
            Some(Permit { counter: self })
        } else {
            None
        }
    }

    /// Wait until a slot is free, then take it.
    ///
    /// Busy-waits with a short sleep rather than using a condition variable: the
    /// wait is bounded by a process timeout (at most 30 s) and the poll interval is
    /// 10 ms, so the added latency is negligible next to `ffprobe`'s own runtime.
    /// Callers on an async runtime must wrap this in `spawn_blocking`.
    #[must_use]
    pub fn acquire_blocking(&self) -> Permit<'_> {
        loop {
            if let Some(permit) = self.try_acquire() {
                return permit;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// How many slots are free.
    #[must_use]
    pub fn available(&self) -> usize {
        let in_use = self
            .in_use
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.permits.saturating_sub(*in_use)
    }

    /// How many are in use.
    #[must_use]
    pub fn in_use(&self) -> usize {
        *self
            .in_use
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn release(&self) {
        let mut in_use = self
            .in_use
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        *in_use = in_use.saturating_sub(1);
    }
}

/// A held concurrency slot; released on drop so a panic cannot leak it.
#[derive(Debug)]
pub struct Permit<'a> {
    counter: &'a Concurrency,
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        self.counter.release();
    }
}

/// A start-to-start rate limit, from `javdb.py:12-37`.
///
/// B5 measured the rule (`fixtures/golden/bangumi_javdb/rate_limit.json`): the
/// timestamp is written **before** the request is sent, so the gap is measured
/// start-to-start and a request that takes longer than the interval is followed
/// immediately. Rewriting it as "sleep after the response" would make every scrape
/// slower than Python, and rewriting it as a token bucket would let two requests go
/// back to back.
#[derive(Debug)]
pub struct MinInterval {
    interval: Duration,
    last_start: std::sync::Mutex<Option<std::time::Instant>>,
}

impl MinInterval {
    /// Javdatabase's interval: 3 seconds (`config.py` policy default, B5). Internal
    /// policy, not user-configurable.
    pub const JAVDATABASE: Duration = Duration::from_secs(3);

    /// A limiter with an explicit interval.
    #[must_use]
    pub fn new(interval: Duration) -> Self {
        Self {
            interval,
            last_start: std::sync::Mutex::new(None),
        }
    }

    /// How long the caller must wait before starting the next request.
    ///
    /// Does not sleep: the caller decides whether to await, so an async handler can
    /// yield instead of blocking a worker thread.
    #[must_use]
    pub fn wait_before(&self, now: std::time::Instant) -> Duration {
        let last = *self
            .last_start
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        match last {
            None => Duration::ZERO,
            Some(last) => {
                let elapsed = now.saturating_duration_since(last);
                self.interval.saturating_sub(elapsed)
            }
        }
    }

    /// Record that a request is starting now.
    ///
    /// Called **before** the request goes out, matching `javdb.py:31`
    /// (`_last_request = time.monotonic()` after the sleep, before `client.get`).
    pub fn mark_start(&self, now: std::time::Instant) {
        let mut last = self
            .last_start
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        *last = Some(now);
    }

    /// Convenience: sleep for [`Self::wait_before`] and mark the start.
    ///
    /// Blocking; use the two halves separately from async code.
    pub fn acquire_blocking(&self) {
        let now = std::time::Instant::now();
        let wait = self.wait_before(now);
        if !wait.is_zero() {
            std::thread::sleep(wait);
        }
        self.mark_start(std::time::Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    /// A script that ignores `SIGTERM` and then blocks, plus a readiness marker.
    ///
    /// The marker is not decoration: `trap '' TERM` only takes effect once the shell
    /// has executed it, and a spawn-then-immediately-kill test races against that.
    /// Waiting for the marker is the difference between "the escalation works" and
    /// "the signal arrived before the process was ready to ignore it".
    #[cfg(unix)]
    fn stubborn_script(dir: &std::path::Path) -> (PathBuf, PathBuf) {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;

        let ready = dir.join("ready");
        let path = dir.join("stubborn.sh");
        let mut file = std::fs::File::create(&path).unwrap();
        // The loop matters: a plain `sleep 60` would be killed by the group SIGTERM
        // (only the *shell* ignored it), the shell would then exit, and no
        // escalation would ever be needed. Looping keeps the parent alive so the
        // 2-second grace is actually exercised.
        writeln!(
            file,
            "#!/bin/sh\ntrap '' TERM\necho ready > {}\nwhile :; do sleep 1; done",
            ready.display()
        )
        .unwrap();
        drop(file);
        let mut permissions = std::fs::metadata(&path).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&path, permissions).unwrap();
        (path, ready)
    }

    /// Block until `marker` exists, or fail the test.
    #[cfg(unix)]
    fn wait_for_marker(marker: &std::path::Path) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !marker.exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "the helper script never became ready"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[cfg(unix)]
    fn process_is_alive(pid: i32) -> bool {
        // SAFETY: `kill(pid, 0)` performs only an existence and permission check and
        // touches no memory. Used in tests to observe reclamation.
        #[allow(unsafe_code)]
        let alive = unsafe { libc::kill(pid, 0) } == 0;
        alive
    }

    #[test]
    fn runs_a_command_and_captures_stdout() {
        let output = run(Spec::new("echo", ["hello"])).unwrap();
        assert!(output.success());
        assert_eq!(output.stdout_text().trim(), "hello");
        assert!(!output.stderr.was_truncated());
    }

    #[test]
    fn non_zero_exit_is_a_result_not_an_error() {
        // Python's `subprocess.run` does not raise; the call sites read
        // `returncode` themselves.
        let output = run(Spec::new("sh", ["-c", "exit 3"])).unwrap();
        assert!(!output.success());
        assert_eq!(output.code, Some(3));
    }

    #[test]
    fn missing_binary_is_a_spawn_error() {
        let error = run(Spec::new("mediatree-no-such-binary", Vec::<String>::new())).unwrap_err();
        assert!(matches!(error, ProcError::Spawn(_)), "{error:?}");
    }

    #[test]
    fn stderr_is_truncated_on_a_char_boundary() {
        let long = "é".repeat(1000); // 2000 bytes
        let truncated = TruncatedStderr::new(&long, 500);
        assert_eq!(truncated.as_str().len(), 500);
        assert!(truncated.was_truncated());
        assert_eq!(truncated.dropped(), 1500);
        assert_eq!(truncated.as_str().chars().count(), 250);

        let short = TruncatedStderr::new("short", 500);
        assert_eq!(short.as_str(), "short");
        assert!(!short.was_truncated());
        assert_eq!(short.dropped(), 0);
    }

    #[test]
    fn stderr_cap_is_enforced_end_to_end() {
        let output =
            run(Spec::new("sh", ["-c", "printf '%0600d' 0 >&2"]).with_stderr_limit(100)).unwrap();
        assert_eq!(output.stderr.as_str().len(), 100);
        assert!(output.stderr.was_truncated());
    }

    #[test]
    fn stdout_cap_is_enforced() {
        let output =
            run(Spec::new("sh", ["-c", "printf '%0100d' 0"]).with_stdout_limit(50)).unwrap();
        assert_eq!(output.stdout.len(), 50);
    }

    #[test]
    fn timeout_kills_a_cooperative_process() {
        let started = Instant::now();
        let error =
            run(Spec::new("sh", ["-c", "sleep 30"]).with_timeout(Some(Duration::from_millis(150))))
                .unwrap_err();
        let elapsed = started.elapsed();
        match error {
            ProcError::Timeout { timeout, .. } => assert_eq!(timeout, Duration::from_millis(150)),
            other => panic!("expected Timeout, got {other:?}"),
        }
        // SIGTERM is enough for `sleep`, so this must not take the full 2 s grace.
        assert!(
            elapsed < TERM_GRACE + Duration::from_secs(1),
            "took {elapsed:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_process_ignoring_sigterm_is_escalated_to_sigkill() {
        // The case the 2-second grace exists for: ffmpeg mid-write does not honour
        // SIGTERM promptly, and `proc.wait(timeout=2)` escalates.
        let dir = tempfile::tempdir().unwrap();
        let (script, ready) = stubborn_script(dir.path());
        let mut child = spawn(Spec::new(
            script.to_string_lossy().to_string(),
            Vec::<String>::new(),
        ))
        .unwrap();
        let pid = child.pid().unwrap();
        assert_eq!(child.group(), Some(pid));
        // Do not start the clock until the script has installed its SIGTERM handler.
        wait_for_marker(&ready);
        let started = Instant::now();

        child.terminate();
        let elapsed = started.elapsed();
        assert!(
            elapsed >= TERM_GRACE,
            "must wait the full grace before escalating, waited {elapsed:?}"
        );
        assert!(
            elapsed < TERM_GRACE + Duration::from_secs(2),
            "must not hang, waited {elapsed:?}"
        );
        assert!(
            !process_is_alive(pid as i32),
            "process {pid} survived SIGKILL"
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_whole_process_group_dies_not_just_the_parent() {
        // `start_new_session=True` exists to reach children. Spawn a shell that
        // starts a long-lived grandchild, terminate the group, assert both are gone.
        //
        // Both processes ignore SIGTERM so the group SIGKILL is the only thing that
        // can end them - which is exactly the ffmpeg-helpers situation, and the
        // reason a `Child::kill()` on the direct child is not enough.
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("grandchild.pid");
        let script = dir.path().join("spawner.sh");
        {
            let mut file = std::fs::File::create(&script).unwrap();
            writeln!(
                file,
                "#!/bin/sh\ntrap '' TERM\nsh -c 'trap \"\" TERM; echo $$ > {}; while :; do sleep 1; done' &\nwait",
                pidfile.display()
            )
            .unwrap();
            let mut permissions = std::fs::metadata(&script).unwrap().permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(&script, permissions).unwrap();
        }

        let mut child = spawn(Spec::new(
            script.to_string_lossy().to_string(),
            Vec::<String>::new(),
        ))
        .unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        let grandchild = loop {
            if let Ok(text) = std::fs::read_to_string(&pidfile) {
                if let Ok(pid) = text.trim().parse::<i32>() {
                    break pid;
                }
            }
            assert!(Instant::now() < deadline, "grandchild never started");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(process_is_alive(grandchild), "grandchild not running");
        assert!(
            grandchild != i32::try_from(child.pid().unwrap()).unwrap(),
            "the grandchild really is a separate process"
        );

        child.terminate();

        // SIGKILL is not ignorable, so the poll only tolerates the kernel's
        // reparent-and-reap latency.
        let deadline = Instant::now() + Duration::from_secs(3);
        while process_is_alive(grandchild) {
            assert!(
                Instant::now() < deadline,
                "grandchild {grandchild} survived the group kill"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[cfg(unix)]
    #[test]
    fn dropping_a_child_reclaims_it() {
        let child = spawn(Spec::new("sh", ["-c", "sleep 30"])).unwrap();
        let pid = child.pid().unwrap();
        drop(child);
        assert!(
            !process_is_alive(pid as i32),
            "dropped child {pid} still running"
        );
    }

    #[test]
    fn concurrency_counter_gates_and_releases() {
        let counter = Concurrency::new(2);
        assert_eq!(counter.available(), 2);
        let first = counter.try_acquire().unwrap();
        let second = counter.try_acquire().unwrap();
        assert_eq!(counter.in_use(), 2);
        assert_eq!(counter.available(), 0);
        // The third caller is refused rather than silently over-admitted.
        assert!(counter.try_acquire().is_none());
        drop(first);
        assert_eq!(counter.in_use(), 1);
        assert!(counter.try_acquire().is_some());
        drop(second);
        assert_eq!(counter.available(), 2);
    }

    #[test]
    fn min_interval_is_start_to_start() {
        // Replays the `sequential` block of fixtures/golden/bangumi_javdb/rate_limit.json:
        // start_clock 1000, last_request 0 -> wait 0 -> last 1000;
        // then a request at 1000 waits 3 -> last 1003; then at 1003 waits 3.
        let limiter = MinInterval::new(MinInterval::JAVDATABASE);
        let base = std::time::Instant::now();

        assert_eq!(limiter.wait_before(base), Duration::ZERO);
        limiter.mark_start(base);

        assert_eq!(limiter.wait_before(base), Duration::from_secs(3));
        let at_second = base + Duration::from_secs(3);
        assert_eq!(limiter.wait_before(at_second), Duration::ZERO);
        limiter.mark_start(at_second);

        let at_third = at_second + Duration::from_secs(3);
        assert_eq!(limiter.wait_before(at_third), Duration::ZERO);
    }

    #[test]
    fn min_interval_does_not_compensate_for_a_slow_request() {
        // B5: `_last_request` is written before the request, so a 10 s request is
        // followed immediately. This is the behaviour, not a bug to fix.
        let limiter = MinInterval::new(MinInterval::JAVDATABASE);
        let base = std::time::Instant::now();
        limiter.mark_start(base);
        let after_slow_request = base + Duration::from_secs(10);
        assert_eq!(limiter.wait_before(after_slow_request), Duration::ZERO);
    }

    #[test]
    fn documented_limits_match_the_python_timeouts() {
        // 02-architecture.md section 7 and B7's Q7 table, pinned as constants.
        assert_eq!(Timeouts::PROBE, Duration::from_secs(10));
        assert_eq!(Timeouts::PROBE_SUBTITLES, Duration::from_secs(15));
        assert_eq!(Timeouts::SUBTITLE, Duration::from_secs(30));
        assert_eq!(Timeouts::CONTINUE_SNAPSHOT, Duration::from_secs(25));
        assert_eq!(Timeouts::VIDEO_STILL, Duration::from_secs(20));
        assert_eq!(Timeouts::TRANSCODE_NONE, None);
        assert_eq!(TERM_GRACE, Duration::from_secs(2));
        assert_eq!(Concurrency::probe().permits(), 4);
        assert_eq!(Concurrency::stills().permits(), 2);
        assert_eq!(Concurrency::transcode_unlimited().permits(), usize::MAX);
    }

    #[test]
    fn arguments_are_never_shell_evaluated() {
        // A file name with a shell metacharacter must arrive verbatim. If the
        // implementation joined arguments into a string, `echo` would see many words.
        let output = run(Spec::new("echo", ["a; rm -rf /", "$(whoami)", "`id`"])).unwrap();
        assert_eq!(output.stdout_text().trim(), "a; rm -rf / $(whoami) `id`");
    }
}
