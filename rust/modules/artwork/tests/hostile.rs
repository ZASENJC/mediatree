//! 超大与损坏的图片：不崩溃，内存有上限。
//!
//! 与 `pillow.rs` 一样需要 Pillow，平时不跑。内存峰值以本进程的 `VmHWM` 为准，要单独运行：
//! `MT_PILLOW_PYTHON=… cargo test --release -p artwork --test hostile -- --ignored --nocapture --test-threads 1`

use std::path::Path;
use std::process::Command;

use artwork::files::Files;
use artwork::picture::Recipe;
use artwork::render::Renderer;
use mt_proc::Pool;

fn generate(script: &str, directory: &Path) {
    let python = std::env::var_os("MT_PILLOW_PYTHON").expect("MT_PILLOW_PYTHON is set");
    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/pillow")
        .join(script);
    let status = Command::new(python).arg(script).arg(directory).status();
    assert!(status.unwrap().success());
}

fn sources(directory: &Path) -> Vec<(String, Vec<u8>)> {
    let entries = std::fs::read_dir(directory).unwrap().flatten();
    let mut found: Vec<_> = entries
        .map(|entry| {
            let name = entry.file_name().into_string().unwrap();
            (name, std::fs::read(entry.path()).unwrap())
        })
        .collect();
    found.sort();
    found
}

/// `/proc/self/status` 里以 MB 计的一项。
fn memory(field: &str) -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|line| line.starts_with(field)).unwrap();
    let kilobytes = line.split_whitespace().nth(1).unwrap();
    kilobytes.parse::<u64>().unwrap() / 1024
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "需要装有 Pillow 的 Python"]
async fn the_largest_pictures_stay_within_the_memory_budget() {
    let temporary = tempfile::tempdir().unwrap();
    generate("large.py", temporary.path());
    let renderer = Renderer::new(Pool::stills(), Files::new(temporary.path().join("data")));
    let mut all = Vec::new();
    for (name, raw) in sources(temporary.path()) {
        // 5：把 VmHWM 重置为当前占用。
        std::fs::write("/proc/self/clear_refs", "5").unwrap();
        let before = memory("VmRSS");
        let outcome = renderer.jpeg(raw.clone().into(), Recipe::COVER).await;
        let peak = memory("VmHWM").saturating_sub(before);
        println!(
            "{name}: {} 字节，增加 {peak} MB，{:?}",
            raw.len(),
            outcome.as_ref().map(Vec::len)
        );
        assert_eq!(outcome.is_err(), name == "bomb.png", "{name}");
        assert!(peak < 700, "{name}: {peak} MB");
        all.push(raw);
    }

    std::fs::write("/proc/self/clear_refs", "5").unwrap();
    let before = memory("VmRSS");
    let together = all.into_iter().map(|raw| {
        let renderer = renderer.clone();
        tokio::spawn(async move { renderer.jpeg(raw.into(), Recipe::COVER).await })
    });
    for outcome in together.collect::<Vec<_>>() {
        let _ = outcome.await.unwrap();
    }
    let peak = memory("VmHWM").saturating_sub(before);
    println!("全部同时处理：增加 {peak} MB");
    assert!(peak < 900, "{peak} MB");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "需要装有 Pillow 的 Python"]
async fn damaged_pictures_never_bring_the_process_down() {
    let temporary = tempfile::tempdir().unwrap();
    let directory = std::env::var_os("MT_PILLOW_REFERENCES").map_or_else(
        || {
            generate("generate.py", temporary.path());
            temporary.path().to_owned()
        },
        Into::into,
    );
    let renderer = Renderer::new(Pool::stills(), Files::new(temporary.path().join("data")));
    let (mut accepted, mut refused) = (0, 0);
    let small = sources(&directory)
        .into_iter()
        .filter(|(name, raw)| name.ends_with(".src") && raw.len() < 400_000);
    for (number, (_, raw)) in small.enumerate() {
        for turn in 0..12_usize {
            let mut damaged = raw.clone();
            let mut state = (number * 31 + turn + 1) as u32;
            if turn < 3 {
                damaged.truncate(raw.len() * (turn + 1) / 4);
            } else {
                // 前半段改文件头，后半段改任意位置。
                let reach = if turn < 8 {
                    raw.len().min(200)
                } else {
                    raw.len()
                };
                for _ in 0..=turn {
                    state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    damaged[state as usize % reach] = (state >> 16) as u8;
                }
            }
            match renderer.jpeg(damaged.into(), Recipe::COVER).await {
                Ok(_) => accepted += 1,
                Err(_) => refused += 1,
            }
        }
    }
    println!("损坏的图片：{refused} 张被拒绝，{accepted} 张仍能解码");
    println!("内存峰值 {} MB", memory("VmHWM"));
    assert!(refused > 0);
}
