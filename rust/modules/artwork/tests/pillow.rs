//! 与 Python 版逐张对照（OPEN-4：SSIM ≥ 0.98）。
//!
//! 需要 ffmpeg 和装有 Pillow 的 Python，平时不跑：
//! `MT_PILLOW_PYTHON=… cargo test --release -p artwork --test pillow -- --ignored --nocapture`

#[path = "support/ssim.rs"]
mod ssim;

use std::path::Path;
use std::process::Command;

use artwork::files::Files;
use artwork::picture::Recipe;
use artwork::render::Renderer;
use mt_proc::Pool;
use serde_json::Value;

/// 与 Python 的结果至少要这么像。
const ALIKE: f64 = 0.98;
const THREADS: usize = 4;

// DIFF-118
/// Python 版明显更差、有意不照做的情形：黑白二值图缩小时不插值，文字和线条断裂；
/// 16 位灰度图上传后只截断不换算，几乎全白。
fn python_is_worse(entry: &Value) -> bool {
    match entry["mode"].as_str() {
        Some("1") => entry["recipe"] != "upload",
        Some("I;16") => entry["recipe"] == "upload",
        _ => false,
    }
}

#[test]
#[ignore = "需要装有 Pillow 的 Python"]
fn every_picture_looks_like_the_one_python_saves() {
    let temporary = tempfile::tempdir().unwrap();
    let directory = std::env::var_os("MT_PILLOW_REFERENCES").map_or_else(
        || {
            generate(temporary.path());
            temporary.path().to_owned()
        },
        Into::into,
    );
    let manifest = std::fs::read(directory.join("manifest.json")).unwrap();
    let manifest: Vec<Value> = serde_json::from_slice(&manifest).unwrap();
    let share = manifest.len().div_ceil(THREADS);
    let scratch = temporary.path().join("scratch");
    let renderer = Renderer::new(Pool::stills(), Files::new(scratch));
    let results: Vec<(String, Outcome)> = std::thread::scope(|scope| {
        let (directory, renderer) = (&directory, &renderer);
        let workers: Vec<_> = manifest
            .chunks(share)
            .map(|entries| {
                scope.spawn(move || {
                    let compared = entries
                        .iter()
                        .map(|entry| compare(renderer, directory, entry));
                    compared.collect::<Vec<_>>()
                })
            })
            .collect();
        let finished = workers.into_iter().map(|worker| worker.join().unwrap());
        finished.flatten().collect()
    });

    let (mut scores, mut only_here, mut failures) = (Vec::new(), Vec::new(), Vec::new());
    let (mut different, mut cmyk) = (Vec::new(), Vec::new());
    let (mut ours, mut theirs) = (0, 0);
    for (label, outcome) in results {
        match outcome {
            Outcome::Score(score, sizes) => {
                scores.push((score, label));
                ours += sizes.0;
                theirs += sizes.1;
            }
            Outcome::Cmyk(score, exact) => {
                let label = format!(
                    "{label}（与压缩前相比 {:.4}，Python {:.4}）",
                    exact.0, exact.1
                );
                cmyk.push((score, label));
            }
            Outcome::Different(score) => different.push((score, label)),
            Outcome::OnlyHere => only_here.push(label),
            Outcome::Failed(reason) => failures.push(format!("{label}: {reason}")),
        }
    }
    scores.sort_by(|left, right| left.0.total_cmp(&right.0));
    println!("{} 次对照，体积 {ours} / {theirs} 字节", scores.len());
    for (score, label) in scores.iter().take(12) {
        println!("  {score:.5} {label}");
    }
    cmyk.sort_by(|left: &(f64, _), right| left.0.total_cmp(&right.0));
    println!("Python 存成 CMYK 的 {} 次：", cmyk.len());
    for (score, label) in &cmyk {
        println!("  {score:.5} {label}");
    }
    println!("有意不同的 {} 次：{different:?}", different.len());
    println!("Python 不能保存、Rust 能保存的：{only_here:?}");
    assert!(failures.is_empty(), "{failures:#?}");
    assert!(scores.len() >= 200);
    let low = scores.iter().filter(|(score, _)| *score < ALIKE);
    assert_eq!(low.collect::<Vec<_>>(), Vec::<&(f64, String)>::new());
}

enum Outcome {
    /// 相似度，以及双方文件的大小。
    Score(f64, (usize, usize)),
    // DIFF-113
    /// Python 把 CMYK 原图存成 CMYK 的 JPEG，部分浏览器和电视显示不对，我们存成 RGB。
    /// 与它转成 RGB 后的相似度，以及双方与压缩前相比的相似度（依次是我们与 Python）。
    Cmyk(f64, (f64, f64)),
    /// [`python_is_worse`]
    Different(f64),
    OnlyHere,
    Failed(String),
}

fn compare(renderer: &Renderer, directory: &Path, entry: &Value) -> (String, Outcome) {
    let text = |key: &str| entry[key].as_str().unwrap_or_default();
    let recipe = match text("recipe") {
        "cover" => Recipe::COVER,
        "still" => Recipe::STILL,
        _ => Recipe::UPLOAD,
    };
    let raw = std::fs::read(directory.join(text("source"))).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let saved = runtime.block_on(renderer.jpeg(raw.into(), recipe));
    let outcome = match (saved, entry["reference"].as_str()) {
        (Err(error), _) => Outcome::Failed(error.to_string()),
        (Ok(_), None) => Outcome::OnlyHere,
        (Ok(saved), Some(reference)) => {
            let reference = std::fs::read(directory.join(reference)).unwrap();
            let [left, right] =
                [&saved, &reference].map(|jpeg| image::load_from_memory(jpeg).unwrap().into_rgb8());
            if left.dimensions() == right.dimensions() {
                let score = ssim::ssim(&left, &right);
                if let Some(exact) = entry["exact"].as_str() {
                    let exact = image::open(directory.join(exact)).unwrap().into_rgb8();
                    let ours = ssim::ssim(&left, &exact);
                    Outcome::Cmyk(score, (ours, ssim::ssim(&right, &exact)))
                } else if python_is_worse(entry) {
                    Outcome::Different(score)
                } else {
                    Outcome::Score(score, (saved.len(), reference.len()))
                }
            } else {
                let sizes = (left.dimensions(), right.dimensions());
                Outcome::Failed(format!("{sizes:?}"))
            }
        }
    };
    (format!("{} {}", text("name"), text("recipe")), outcome)
}

fn generate(directory: &Path) {
    let python = std::env::var_os("MT_PILLOW_PYTHON").expect("MT_PILLOW_PYTHON");
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/pillow/generate.py");
    let status = Command::new(python)
        .arg(script)
        .arg(directory)
        .status()
        .unwrap();
    assert!(status.success());
}
