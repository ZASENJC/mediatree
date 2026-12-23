//! Python 版与 Rust 版的备份互相恢复，内容逐行相同。
//!
//! 需要 `MT_PARITY_PYTHON`（Python 版源码，取法见 `CONTRIBUTING.md`）和装好它的依赖的解释器
//! `MT_PYTHON=<venv>/bin/python`。没有设置 `MT_PYTHON` 时跳过。

mod support;

use std::fs;
use std::path::Path;
use std::process::Command;

use mt_store::removed::now_ms;
use serde_json::Value;
use support::{download, repository, upload, Rig};

fn python(data: &Path, arguments: &[&str]) -> Option<String> {
    let Some(program) = std::env::var_os("MT_PYTHON") else {
        eprintln!("skipped: MT_PYTHON is not set");
        return None;
    };
    let source = std::env::var_os("MT_PARITY_PYTHON").expect("set MT_PARITY_PYTHON too");
    let output = Command::new(program)
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/roundtrip.py"))
        .args(arguments)
        .current_dir(data)
        .env_clear()
        .env("PYTHONPATH", repository().join(source).join("backend"))
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env("DATA_DIR", data)
        .env("DB_PATH", data.join("browser.db"))
        .env("COVERS_DIR", data.join("covers"))
        .output()
        .unwrap();
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{arguments:?}: {errors}");
    Some(String::from_utf8(output.stdout).unwrap())
}

fn dump(data: &Path) -> Option<Value> {
    let rows = python(data, &["dump"])?;
    Some(serde_json::from_str(&rows).unwrap())
}

/// 与 `rig` 内容不同的数据目录：多一个分类，封面是旧的。
fn other_library(rig: &Rig) {
    rig.add_category("only here");
    fs::create_dir_all(rig.data.join("covers")).unwrap();
    fs::write(rig.data.join("covers/a.jpg"), "old").unwrap();
}

fn with_artwork(rig: &Rig) {
    for (name, content) in [("covers/a.jpg", "cover"), ("stills/7/1.jpg", "still")] {
        let path = rig.data.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }
}

fn assert_artwork(rig: &Rig) {
    let read = |name: &str| fs::read_to_string(rig.data.join(name)).unwrap();
    assert_eq!(read("covers/a.jpg"), "cover");
    assert_eq!(read("stills/7/1.jpg"), "still");
}

#[tokio::test(flavor = "multi_thread")]
async fn python_backups_are_restored_by_rust() {
    for (kind, name) in [("core", "from-python.db"), ("full", "from-python.tar.gz")] {
        let (from, to) = (Rig::new().await, Rig::new().await);
        with_artwork(&from);
        other_library(&to);
        // Python 运行时没有 storaged。
        from.storaged.kill();
        let file = from.data.join(name);
        if python(&from.data, &["backup", kind, file.to_str().unwrap()]).is_none() {
            return;
        }
        let expected = dump(&from.data);
        assert_ne!(dump(&to.data), expected);
        let app = to.app().await;
        let reply = app.send(upload(name, &fs::read(file).unwrap())).await;
        assert_eq!(reply.status, 200, "{}", reply.text());
        assert_eq!(dump(&to.data), expected, "{kind}");
        if kind == "full" {
            assert_artwork(&to);
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn rust_backups_are_restored_by_python() {
    for (kind, name) in [("core", "from-rust.db"), ("full", "from-rust.tar.gz")] {
        let (from, to) = (Rig::new().await, Rig::new().await);
        with_artwork(&from);
        from.save_removed(&format!("{}-0.jsonl", now_ms()), 901);
        from.add_category("written by rust");
        other_library(&to);
        to.storaged.kill();
        let backup = {
            let app = from.app().await;
            download(&app, &format!("/api/backup?backup_type={kind}")).await
        };
        let file = to.data.join(name);
        fs::write(&file, &backup.body).unwrap();
        // storaged 被 `kill -9` 留下的日志由 Python 启动时合并。
        let Some(answer) = python(&to.data, &["restore", file.to_str().unwrap()]) else {
            return;
        };
        assert!(answer.contains("Backup restored successfully"), "{answer}");
        from.storaged.kill();
        assert_eq!(dump(&to.data), dump(&from.data), "{kind}");
        if kind == "full" {
            assert_artwork(&to);
        }
        // Python 不认识清理存档，恢复时直接跳过。
        assert!(!to.data.join("removed").exists());
    }
}
