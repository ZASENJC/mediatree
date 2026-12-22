use std::time::{Duration, Instant};

use mt_proc::{run, Pool, ProcError, Spec, TruncatedStderr};

fn sh(script: &str) -> Spec {
    Spec::new("sh", ["-c", script]).with_timeout(Some(Duration::from_secs(5)))
}

#[test]
fn captures_output_and_reports_the_exit_code() {
    let output = run(sh("echo out; echo err >&2; exit 3")).unwrap();
    assert_eq!(output.stdout_text(), "out\n");
    assert_eq!(output.stderr.as_str(), "err\n");
    assert_eq!(output.code, Some(3));
    assert!(!output.success());
}

#[test]
fn a_missing_program_is_a_spawn_error() {
    let error = run(Spec::new("mediatree-no-such-binary", [""; 0])).unwrap_err();
    assert!(matches!(error, ProcError::Spawn(_)), "{error:?}");
}

#[test]
fn arguments_are_not_interpreted_by_a_shell() {
    let output = run(Spec::new("echo", ["a; rm -rf /", "$(whoami)", "`id`"])).unwrap();
    assert_eq!(output.stdout_text(), "a; rm -rf / $(whoami) `id`\n");
}

#[test]
fn output_larger_than_the_pipe_does_not_stall_the_process() {
    let output = run(sh(
        "head -c 1000000 /dev/zero >&2; head -c 1000000 /dev/zero",
    ))
    .unwrap();
    assert_eq!(output.stdout.len(), 1_000_000);
    assert_eq!(output.stderr.as_str().len(), 500);
    assert_eq!(output.stderr.dropped(), 999_500);
}

#[test]
fn stdout_beyond_the_cap_is_dropped_and_reported() {
    let output = run(sh("head -c 1000000 /dev/zero").with_stdout_limit(50)).unwrap();
    assert_eq!(output.stdout.len(), 50);
    assert!(output.stdout_truncated);
    assert!(output.success());
}

#[test]
fn stderr_is_cut_on_a_character_boundary() {
    let cut = TruncatedStderr::new(&"é".repeat(1000), 501);
    assert_eq!(cut.as_str().len(), 500);
    assert_eq!(cut.dropped(), 1500);
    assert!(!TruncatedStderr::new("short", 500).was_truncated());
}

#[test]
fn a_timeout_keeps_the_stderr_written_so_far() {
    let started = Instant::now();
    let spec = sh("echo stuck >&2; sleep 30").with_timeout(Some(Duration::from_millis(200)));
    match run(spec).unwrap_err() {
        ProcError::Timeout { stderr, .. } => assert_eq!(stderr.as_str(), "stuck\n"),
        other => panic!("expected a timeout, got {other:?}"),
    }
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[tokio::test]
async fn the_blocking_form_works_inside_a_runtime() {
    assert!(run(sh("true")).unwrap().success());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pool_never_exceeds_its_limit() {
    let pool = Pool::new(2);
    let started = Instant::now();
    let tasks: Vec<_> = (0..4)
        .map(|_| {
            let pool = pool.clone();
            tokio::spawn(async move { pool.run(sh("sleep 0.3")).await.unwrap() })
        })
        .collect();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(pool.active(), 2);
    for task in tasks {
        assert!(task.await.unwrap().success());
    }
    assert!(started.elapsed() >= Duration::from_millis(600));
    assert_eq!(pool.active(), 0);
}

#[test]
fn the_documented_limits_hold() {
    let secs = Duration::from_secs;
    assert_eq!(Spec::ffprobe([""; 0]).timeout, Some(secs(15)));
    assert_eq!(Spec::ffmpeg([""; 0]).timeout, Some(secs(20)));
}
