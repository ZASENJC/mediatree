//! 超大与损坏的图片：不崩溃，内存有上限。
//!
//! 与 `pillow.rs` 一样需要 Pillow，平时不跑。内存峰值以本进程的 `VmHWM` 为准，要单独运行：
//! `MT_PILLOW_PYTHON=… cargo test --release -p artwork --test hostile -- --ignored --nocapture --test-threads 1`

use std::path::Path;
use std::process::Command;

use artwork::files::Files;
use artwork::picture::Recipe;
use artwork::render::Renderer;
use image::{ImageBuffer, Rgb, Rgba};
use mt_proc::Pool;

/// 用户上传的图片最大这么多字节，下载的更小。
const UPLOAD: u64 = 32 * 1024 * 1024;

fn generate(script: &str, directory: &Path) {
    let python = std::env::var_os("MT_PILLOW_PYTHON").expect("MT_PILLOW_PYTHON is set");
    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/pillow")
        .join(script);
    let status = Command::new(python).arg(script).arg(directory).status();
    assert!(status.unwrap().success());
}

/// 按名称排序，不超过 `limit` 字节的文件。
fn sources(directory: &Path, limit: u64) -> Vec<(String, Vec<u8>)> {
    let entries = std::fs::read_dir(directory).unwrap().flatten();
    let small = entries.filter(|entry| entry.metadata().unwrap().len() <= limit);
    let mut found: Vec<_> = small
        .map(|entry| (entry.file_name().into_string().unwrap(), entry.path()))
        .filter(|(name, _)| !name.ends_with(".json") && name.matches('.').count() == 1)
        .map(|(name, path)| (name, std::fs::read(path).unwrap()))
        .collect();
    found.sort();
    found
}

/// 从现在起重新统计内存峰值，返回当前占用。
fn start_measuring() -> u64 {
    // 5：把 VmHWM 重置为当前占用。
    std::fs::write("/proc/self/clear_refs", "5").unwrap();
    memory("VmRSS")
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
    // Pillow 不能写 16 位彩色图片。
    let deep = ImageBuffer::<Rgb<u16>, _>::new(8000, 6250);
    deep.save(temporary.path().join("rgb16.png")).unwrap();
    drop(deep);
    let deep = ImageBuffer::<Rgba<u16>, _>::new(8000, 6250);
    deep.save(temporary.path().join("rgba16.png")).unwrap();
    drop(deep);
    let renderer = Renderer::new(Pool::stills(), Files::new(temporary.path().join("data")));
    let mut all = Vec::new();
    let largest = sources(temporary.path(), UPLOAD);
    assert_eq!(largest.len(), 12);
    for (name, raw) in largest {
        for recipe in [Recipe::COVER, Recipe::UPLOAD] {
            let before = start_measuring();
            let outcome = renderer.jpeg(raw.clone().into(), recipe).await;
            let peak = memory("VmHWM").saturating_sub(before);
            let outcome = outcome.map(|jpeg| jpeg.len());
            println!("{name}: {} 字节，增加 {peak} MB，{outcome:?}", raw.len());
            // 这种 TIFF 解码时需要双份内存。
            let refused = ["bomb.png", "rgba.tif", "rgba16.png"].contains(&name.as_str());
            assert_eq!(outcome.is_err(), refused, "{name}");
            assert!(peak < 600, "{name}: {peak} MB");
        }
        all.push((name, raw));
    }

    let medium = all.iter().filter(|(name, _)| name == "medium.jpg");
    let medium = medium.cycle().take(8).cloned().collect::<Vec<_>>();
    for (label, pictures) in [("最大的图片", all), ("8 张 1200 万像素", medium)] {
        let before = start_measuring();
        let together = pictures.into_iter().map(|(_, raw)| {
            let renderer = renderer.clone();
            tokio::spawn(async move { renderer.jpeg(raw.into(), Recipe::UPLOAD).await })
        });
        for outcome in together.collect::<Vec<_>>() {
            let _ = outcome.await.unwrap();
        }
        let peak = memory("VmHWM").saturating_sub(before);
        println!("{label}同时处理：增加 {peak} MB");
        assert!(peak < 800, "{peak} MB");
    }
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
    let small = sources(&directory, 400_000);
    let before = start_measuring();
    for (number, (_, raw)) in small.into_iter().enumerate() {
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
    let peak = memory("VmHWM").saturating_sub(before);
    println!("内存增加 {peak} MB");
    assert!(peak < 700, "{peak} MB");
    assert!(refused > 0);
}
