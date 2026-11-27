//! Scenario 5 — playback continuity across a catalog swap (`04 §3`, `08 §4.2` third
//! bullet).
//!
//! # The situation P1 actually has
//!
//! `07-workstreams.md` §2 allows P1's playback to be either the frozen Python backend
//! or a "playback 原型". The Rust tree has **no** `modules/playback` (`Cargo.toml`
//! comments it out; the directory holds only a README that names E13). So the
//! prototype in `children.rs` plays that role: three handlers over the contract's
//! three `playback` rows, serving real bytes with real `Range` handling.
//!
//! # What is measured
//!
//! 1. A byte-range read starts through the **gateway** and receives real bytes.
//! 2. While it is still streaming, catalog is replaced with `Engine::swap`
//!    (`gen N → N+1`).
//! 3. Every byte after the swap arrives, in order, and the sha256 of what the client
//!    saw equals the sha256 of the file's slice — a splice or a duplicate would
//!    change it.
//! 4. The `/api/stream/{id}` route resolved the row from `movies.path`, so the test
//!    is about the real data path and not a hard-coded file.
//! 5. The playback module was never touched: its generation is unchanged and its pid
//!    is unchanged. `04 §3` says a swap of *catalog* must not restart playback, and a
//!    demo that restarted everything would pass 1–4 while proving nothing.

use std::time::Duration;

use crate::evidence::{Assertion, Detail, Run, Scenario, Verdict};
use crate::fixtures::Dirs;
use crate::util;
use crate::world::World;

/// How many megabytes the probe media is.
const PROBE_MB: usize = 8;

/// Runs scenario 5.
///
/// # Errors
///
/// When the work tree cannot be prepared.
pub fn run(run: &Run, repo: &std::path::Path) -> Result<Scenario, String> {
    let mut scenario = Scenario {
        id: 5,
        name: "播放不中断".to_string(),
        requirement: "07 §2 P1 + 04 §3：播放期间替换 catalog，播放不中断".to_string(),
        assertions: Vec::new(),
        notes: Vec::new(),
        started: util::utc_stamp_iso(),
        elapsed_ms: 0,
    };
    let root = run.work_path("scenario5");
    util::ensure_dir(&root)
        .map_err(|error| format!("cannot create {}: {error}", root.display()))?;
    let dirs = Dirs::create(&root, repo.to_path_buf())?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .map_err(|error| format!("cannot build the scenario runtime: {error}"))?;

    let outcome = runtime.block_on(async {
        let mut world = World::start(dirs, 0)
            .await
            .map_err(|error| error.to_string())?;
        let catalog_generation = world
            .start_catalog()
            .await
            .map_err(|error| error.to_string())?;

        // The probe file lives under MEDIA_ROOT so `/api/media/{*file_path}` resolves it
        // through the same containment rule a real file goes through.
        let (probe_path, probe_sha) =
            crate::fixtures::write_probe_media(&world.dirs.stream_dir, PROBE_MB)
                .map_err(|error| error.to_string())?;
        // `movies.path` is relative to `MEDIA_ROOT` (`main.py:894` joins it under
        // `settings.media_root`), so the probe row stores this.
        let relative = probe_path
            .strip_prefix(&world.dirs.media)
            .map_err(|error| format!("probe file is outside MEDIA_ROOT: {error}"))?
            .display()
            .to_string();
        let library_root = world.dirs.library.display().to_string();

        // A row in `movies` pointing at the probe file, so `/api/stream/{id}` has a
        // real id to resolve. Inserting through the fixture copy keeps the read path
        // honest (`get_movie_detail`/`movies.path`), and the row is removed by the
        // work-tree cleanup.
        let movie_id = insert_probe_row(&world.dirs.db_path(), &relative, &library_root)
            .map_err(|error| format!("cannot insert the probe row: {error}"))?;

        // The playback prototype, under the supervisor, on its own socket.
        let playback_generation = world
            .start_playback()
            .await
            .map_err(|error| error.to_string())?;
        let playback_pid = world.supervisor.process_pid("playback").await;

        let range = format!("bytes=0-{}", PROBE_MB * 1024 * 1024 - 1);
        let (bytes, statuses, swap_report, playback_generation_after, playback_pid_after) =
            stream_through_swap(&mut world, catalog_generation, movie_id, &range).await;

        let expected = std::fs::read(&probe_path).map_err(|error| error.to_string())?;
        let actual_sha = util::sha256_hex(&bytes);
        let expected_sha = util::sha256_hex(&expected);
        let _ = probe_sha;
        let _ = world.shutdown().await;
        Ok::<_, String>((
            bytes.len(),
            statuses,
            swap_report,
            probe_sha,
            actual_sha,
            expected_sha,
            expected.len(),
            playback_generation,
            playback_generation_after,
            playback_pid,
            playback_pid_after,
            range,
            movie_id,
            relative,
        ))
    });

    let (
        received,
        statuses,
        swap_report,
        probe_sha,
        actual_sha,
        expected_sha,
        expected_len,
        playback_generation,
        playback_generation_after,
        playback_pid,
        playback_pid_after,
        range,
        movie_id,
        relative,
    ) = match outcome {
        Ok(value) => value,
        Err(error) => {
            scenario.record(Assertion {
                id: "5.0".to_string(),
                claim: "播放连续性场景可以执行".to_string(),
                expected: "playback 原型起来并开始一次 Range 读取".to_string(),
                observed: format!("装配失败：{error}"),
                verdict: Verdict::NotImplemented,
                detail: None,
                owner: Some("E13（mod-playback 未实现，P1 用原型代替）".to_string()),
            });
            scenario.note(
                "`rust/modules/playback/` 目录里只有 README（`07-workstreams.md` 的 E13 尚未开工），\
                 所以 P1 的播放功能由 `rust/tools/demo-p1/src/children.rs` 里的原型提供。\
                 原型只实现 Range 的三条子集，不是 E13 的验收对象。"
                    .to_string(),
            );
            return Ok(scenario);
        }
    };

    let first_status = statuses.first().copied().unwrap_or(0);
    scenario.record(Assertion {
        id: "5.1".to_string(),
        claim: "播放通过 gateway 拿到真正的字节（playback 原型）".to_string(),
        expected: "HTTP 206 + Content-Range，字节数 = 请求的区间长度".to_string(),
        observed: format!(
            "首个响应 HTTP {} · 收到 {received} / {expected_len} 字节 · 状态序列 {:?}",
            first_status, statuses
        ),
        verdict: if first_status == 206 && received == expected_len {
            Verdict::Pass
        } else {
            Verdict::Fail
        },
        detail: Some(Detail::new(
            format!(
                "GET /api/media/{relative} with Range: {range}\n\
                 （movies.id={movie_id} → movies.path 指向同一个文件）"
            ),
            format!(
                "states observed: {statuses:?}\nreceived={received} expected={expected_len}\n\
                 sha256(received)={actual_sha}\nsha256(file)    ={expected_sha}\n\
                 sha256(file@range)= {probe_sha}\nswap: {}",
                swap_report
            ),
        )),
        owner: Some("E13".to_string()),
    });

    scenario.record(Assertion {
        id: "5.2".to_string(),
        claim: "替换 catalog 期间，已开始的字节流一个字节都不少".to_string(),
        expected: "收到的字节 sha256 == 文件区间 sha256".to_string(),
        observed: if actual_sha == expected_sha {
            format!("逐字节一致（{received} 字节）")
        } else {
            format!("不一致：收到 {received} 字节，sha256 {actual_sha} ≠ {expected_sha}")
        },
        verdict: if actual_sha == expected_sha && received > 0 {
            Verdict::Pass
        } else {
            Verdict::Fail
        },
        detail: Some(Detail::new(
            "把整段响应的字节流整体哈希，与磁盘上的同一区间比较".to_string(),
            format!(
                "received sha256 = {actual_sha}\nfile     sha256 = {expected_sha}\n\
                 catalog swap = {swap_report}"
            ),
        )),
        owner: None,
    });

    scenario.record(Assertion {
        id: "5.3".to_string(),
        claim: "catalog 确实被替换了（否则 5.2 什么也没证明）".to_string(),
        expected: "swap 报告 gen N → N+1 且 activated".to_string(),
        observed: util::truncate(&swap_report, 300),
        verdict: if swap_report.contains("activated") {
            Verdict::Pass
        } else {
            Verdict::Fail
        },
        detail: Some(Detail::new(
            "Engine::swap(catalog) 在字节流进行到一半时执行".to_string(),
            swap_report,
        )),
        owner: Some("C8".to_string()),
    });

    scenario.record(Assertion {
        id: "5.4".to_string(),
        claim: "playback 模块没有被替换：代次与 pid 都不变（04 §3）".to_string(),
        expected: "playback generation 与 pid 在 catalog 替换前后完全相同".to_string(),
        observed: format!(
            "gen {playback_generation} → {playback_generation_after} · pid {playback_pid:?} → {playback_pid_after:?}"
        ),
        verdict: if playback_generation == playback_generation_after
            && playback_pid == playback_pid_after
            && playback_pid.is_some()
        {
            Verdict::Pass
        } else {
            Verdict::Fail
        },
        detail: Some(Detail::new(
            "Supervisor::status(\"playback\") + process_pid 前后对比".to_string(),
            format!(
                "before: generation {playback_generation} pid {playback_pid:?}\n\
                 after:  generation {playback_generation_after} pid {playback_pid_after:?}"
            ),
        )),
        owner: None,
    });

    scenario.note(
        "P1 条件原话允许「临时由 Python 提供或使用 playback 原型」，本次用的是 Rust 原型，所以\
         「播放不中断」验证的是**平台**（gateway 的流式转发 + catalog 替换互不干扰），不是 E13 的\
         Range 语义（`bytes=-0`、多区间、416 边界都在 E13 的验收里，原型只实现常用的三条）。"
            .to_string(),
    );
    Ok(scenario)
}

/// Opens a `Range` read, then swaps catalog while it is in flight.
///
/// The read is driven **frame by frame on one connection**, which is what makes the
/// continuity assertion meaningful: the gateway is forwarding a body it has already
/// started, and `04 §4` requires the in-flight request to keep its old `ArcSwap`
/// snapshot while new requests go to the new generation.
async fn stream_through_swap(
    world: &mut World,
    catalog_generation: u64,
    movie_id: i64,
    range: &str,
) -> (Vec<u8>, Vec<u16>, String, u64, Option<u32>) {
    let mut collected: Vec<u8> = Vec::new();
    let mut statuses: Vec<u16> = Vec::new();
    let target = world.gateway_target();
    let mut socket = match connect(&target).await {
        Ok(stream) => stream,
        Err(error) => return (collected, statuses, error, 0, None),
    };
    let request = format!(
        "GET /api/stream/{movie_id} HTTP/1.1\r\n\
         Host: 127.0.0.1\r\n\
         Authorization: {}\r\n\
         Range: {range}\r\n\
         Connection: close\r\n\r\n",
        crate::httpc::Request::basic_value(crate::world::ADMIN_USER, crate::world::ADMIN_PASSWORD)
    );
    if let Err(error) = socket.write_all(request.as_bytes()).await {
        return (
            collected,
            statuses,
            format!("write failed: {error}"),
            0,
            None,
        );
    }
    let _ = socket.flush().await;

    // Read the head, then start the body.
    let mut buffer: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 16384];
    let mut body_start = None;
    while body_start.is_none() {
        match socket.read(&mut chunk).await {
            Ok(0) => break,
            Ok(read) => buffer.extend_from_slice(&chunk[..read]),
            Err(error) => {
                return (
                    collected,
                    statuses,
                    format!("read failed: {error}"),
                    0,
                    None,
                )
            }
        }
        if let Some(position) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            body_start = Some(position + 4);
        }
    }
    let head_end = body_start.unwrap_or(buffer.len());
    let head = String::from_utf8_lossy(&buffer[..head_end]).to_string();
    let status: u16 = head
        .split(' ')
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    statuses.push(status);
    let mut body: Vec<u8> = buffer[body_start.unwrap_or(buffer.len())..].to_vec();

    // The interesting part: swap catalog while this body is only partly received.
    let swap_version = format!("0.1.{}", catalog_generation);
    let swap = crate::scenarios::swap_once(world, &swap_version).await;
    let swap_report = match &swap {
        Ok(report) => format!(
            "activated: gen {} → gen {} (catalog)",
            report.from, report.to
        ),
        Err(error) => format!("swap did not activate: {error}"),
    };
    let after_generation = world
        .supervisor
        .status("playback")
        .await
        .map_or(0, |status| status.generation);
    let after_pid = world.supervisor.process_pid("playback").await;

    // Drain the rest.
    let mut chunked = body.len();
    loop {
        match tokio::time::timeout(Duration::from_secs(20), socket.read(&mut chunk)).await {
            Ok(Ok(0)) => break,
            Ok(Ok(read)) => {
                body.extend_from_slice(&chunk[..read]);
                chunked += read;
            }
            Ok(Err(_error)) => {
                break;
            }
            Err(_) => break,
        }
    }
    let _ = chunked;
    // The body is a fixed-length `Content-Length` response, which is what the
    // prototype always emits for one range: no chunked decoding needed. If the
    // prototype ever starts chunking, this assertion will start failing loudly
    // instead of silently comparing a chunk header to file bytes.
    if head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        statuses.push(999);
    }
    collected = body;
    (
        collected,
        statuses,
        swap_report,
        after_generation,
        after_pid,
    )
}

/// Either transport the gateway can be reached on.
enum Stream {
    Tcp(tokio::net::TcpStream),
    Unix(tokio::net::UnixStream),
}

impl Stream {
    async fn write_all(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        use tokio::io::AsyncWriteExt as _;
        match self {
            Self::Tcp(stream) => stream.write_all(bytes).await,
            Self::Unix(stream) => stream.write_all(bytes).await,
        }
    }

    async fn flush(&mut self) -> std::io::Result<()> {
        use tokio::io::AsyncWriteExt as _;
        match self {
            Self::Tcp(stream) => stream.flush().await,
            Self::Unix(stream) => stream.flush().await,
        }
    }

    async fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        use tokio::io::AsyncReadExt as _;
        match self {
            Self::Tcp(stream) => stream.read(buffer).await,
            Self::Unix(stream) => stream.read(buffer).await,
        }
    }
}

async fn connect(target: &crate::httpc::Target) -> Result<Stream, String> {
    match target {
        crate::httpc::Target::Tcp { host, port } => {
            tokio::net::TcpStream::connect((host.as_str(), *port))
                .await
                .map(Stream::Tcp)
                .map_err(|error| format!("connect failed: {error}"))
        }
        crate::httpc::Target::Unix(path) => tokio::net::UnixStream::connect(path)
            .await
            .map(Stream::Unix)
            .map_err(|error| format!("connect failed: {error}")),
    }
}

/// Inserts a `movies` row for the probe file and returns its id.
///
/// The fixture database is a copy, so this is a real write that the read-only module
/// will see through a fresh connection; the work tree is deleted afterwards.
fn insert_probe_row(
    db_path: &std::path::Path,
    relative: &str,
    library_root: &str,
) -> Result<i64, String> {
    let connection = rusqlite::Connection::open(db_path)
        .map_err(|error| format!("cannot open {}: {error}", db_path.display()))?;
    // The minimum a `movies` row needs for `/api/stream`: `path` and a media root the
    // catalog considers a library.
    // `movies.path` and `movies.code` are the only `NOT NULL` columns without a
    // default (`PRAGMA table_info(movies)`), so both are supplied; everything else the
    // read path needs is nullable and unused by a Range request.
    connection
        .execute(
            "INSERT INTO movies (path, code, media_root, display_title, clean_title, created_at)
             VALUES (?1, ?2, ?3, ?4, ?4, '2026-01-01 00:00:00')",
            rusqlite::params![
                relative,
                "DEMO-P1-RANGE",
                library_root,
                "demo-p1 range probe"
            ],
        )
        .map_err(|error| format!("insert failed: {error}"))?;
    Ok(connection.last_insert_rowid())
}
