//! `MT_PERF_CORPUS=<dir> cargo test --release -p scan --test perf -- --ignored --nocapture`,
//! with a corpus made by `tools/golden/perf_corpus.py`.

mod support;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use sdk::TaskState;
use support::Rig;

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a corpus and a release build"]
async fn scanning_a_corpus() {
    let corpus = PathBuf::from(std::env::var_os("MT_PERF_CORPUS").unwrap());
    let rig = Rig::with_media(corpus).await;
    let module = rig.spawn(1).await;
    for pass in ["first", "second"] {
        let started = Instant::now();
        let answer = module.get("/api/scan?wait=0").await;
        assert_eq!(answer.status, 200, "{}", answer.text());
        let answered = started.elapsed();
        let task = rig.settled_within(Duration::from_secs(600)).await;
        assert_eq!(task.state, TaskState::Done);
        let (rows, elapsed) = (rig.movies().len(), started.elapsed());
        println!("{pass}: answered in {answered:.1?}, {rows} rows in {elapsed:.1?}");
        println!("  {}", rig.usage(module.pid()));
    }
}
