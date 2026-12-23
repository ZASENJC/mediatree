//! 作为独立进程运行：被 `kill -9` 后，新一代进程继续提供服务。

mod common;

use sdk::testkit::TestWorld;

use common::{golden_db, world, NO_MEDIA};

const PROGRAM: &str = env!("CARGO_BIN_EXE_mod-catalog");

#[tokio::test]
async fn a_killed_process_is_replaced_without_losing_service() {
    let world: TestWorld = world(&golden_db(), NO_MEDIA).await;
    let mut first = world.spawn(PROGRAM, 1);
    first.wait_ready().await;
    let before = first.get("/api/movies").await;
    assert_eq!(before.status, 200);
    first.kill();

    let mut second = world.spawn(PROGRAM, 2);
    second.wait_ready().await;
    let after = second.get("/api/movies").await;
    assert_eq!(after.text(), before.text());
    assert!(second.terminate().await.success(), "{}", second.logs());
}
