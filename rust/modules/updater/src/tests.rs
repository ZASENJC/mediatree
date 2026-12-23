//! 与 Python 录制结果逐条比较的内部函数。

use std::fs;
use std::path::{Path, PathBuf};

use bytes::Bytes;
use serde_json::{json, Value};

use crate::dockerhub::Baseline;
use crate::handlers::Overview;
use crate::packages::{is_name, is_usable, Packages};
use crate::releases::{describe, VersionEntry, PLATFORM};
use crate::status::{Board, Change};
use crate::version::{Installed, Source, Weight};
use crate::{redact, releases};

pub fn golden(name: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../fixtures/golden/updater_delivery")
        .join(name);
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

pub fn list(value: &Value) -> &Vec<Value> {
    value.as_array().unwrap()
}

pub fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}

pub fn strings(value: &Value) -> Vec<String> {
    serde_json::from_value(value.clone()).unwrap()
}

// ---- 版本 ----

#[test]
fn versions_compare_like_python() {
    let recorded = golden("updater.version_cmp.json");
    for case in list(&recorded["comparisons"]) {
        let (left, right) = (text(&case["left"]), text(&case["right"]));
        let ordering = Weight::of(left).cmp(&Weight::of(right));
        assert_eq!(ordering.is_gt(), case["gt"], "{left} {right}");
        assert_eq!(ordering.is_eq(), case["eq"], "{left} {right}");
    }
    let normalized = list(&recorded["normalize"]);
    for (index, case) in normalized.iter().enumerate() {
        let weight = Weight::of(text(&case["input"]));
        assert_eq!(weight.is_unknown(), case["normalized"] == json!([0, 0, 0]));
        for other in &normalized[index..] {
            let numbers = |case: &Value| -> Vec<u64> {
                serde_json::from_value(case["normalized"].clone()).unwrap()
            };
            let expected = numbers(case).cmp(&numbers(other));
            assert_eq!(weight.cmp(&Weight::of(text(&other["input"]))), expected);
        }
    }
}

/// DIFF-056：入口脚本把 `08`、`09` 当成八进制，比较因此出错；这里一律按十进制。
#[test]
fn patch_numbers_with_a_leading_zero_are_decimal() {
    let recorded = golden("entrypoint.selection.json");
    let weights = list(&recorded["version_weight"]);
    assert!(weights.iter().any(|case| case["weight"].is_null()));
    for case in weights {
        let version = text(&case["version"]);
        assert_eq!(
            Weight::of(version).is_unknown(),
            !version.contains(|it: char| it.is_ascii_digit()),
            "{version}"
        );
    }
    for (older, newer) in [
        ("1.0.07", "1.0.08"),
        ("1.0.08", "1.0.09"),
        ("1.0.09", "1.0.10"),
        ("1.0.99", "1.1.08"),
        ("1.09.0", "1.10.0"),
    ] {
        assert!(Weight::of(older) < Weight::of(newer), "{older} {newer}");
    }
    assert_eq!(Weight::of("1.0.08"), Weight::of("1.0.8"));
}

fn installed(state: &Value) -> Installed {
    Installed {
        runtime: text(&state["runtime_version"]).to_owned(),
        base: text(&state["base_version"]).to_owned(),
        source: match text(&state["current_source"]) {
            "app-package" => Source::AppPackage,
            "docker-image" => Source::DockerImage,
            _ => Source::Base,
        },
    }
}

#[test]
fn the_version_state_matches() {
    for case in list(&golden("updater.version_state.json")["cases"]) {
        let state = &case["state"];
        let installed = installed(state);
        assert_eq!(installed.effective(), state["effective_version"]);
        assert_eq!(installed.overlay_active(), state["overlay_active"]);
        assert_eq!(
            installed.overlay_is_outdated(),
            state["overlay_is_outdated"]
        );
        assert_eq!(installed.note(), text(&state["status_note"]), "{case}");
    }
}

// ---- 发布 ----

/// 金标录制的是旧格式清单。换成新格式：`base_api` 加一，并补上分平台的应用包（05 §7）。
fn new_format(manifest: &Value) -> Value {
    let mut manifest = manifest.clone();
    let base_api = manifest["base_api"].as_u64().unwrap() + 1;
    manifest["base_api"] = json!(base_api);
    let archive = "mediatree-app-1.1.02.tar.gz";
    manifest["archives"] = json!({ PLATFORM: {
        "archive": archive, "sha256": manifest["sha256"], "size": manifest["size"],
    }});
    manifest
}

#[test]
fn release_entries_match() {
    let recorded = golden("updater.release_entry.json");
    for case in list(&recorded["cases"]) {
        let expected = &case["entry"];
        let release = json!({
            "tag_name": expected["display_version"], "name": expected["name"],
            "published_at": expected["published_at"], "html_url": expected["html_url"],
            "body": expected["body"], "assets": case["assets"],
        });
        let has_manifest = case["case"] != "no_manifest_asset";
        let manifest = has_manifest.then(|| match text(&case["fetch_error"]) {
            "" => Ok(Bytes::from(new_format(&case["manifest"]).to_string())),
            error => Err(error.to_owned()),
        });
        let described = describe(&release, manifest);
        let entry = serde_json::to_value(&described.entry).unwrap();
        for (key, value) in entry.as_object().unwrap() {
            if key != "required_image_version" {
                assert_eq!(value, &expected[key], "{} {key}", case["case"]);
            }
        }
        if let Some(package) = described.package {
            assert_eq!(package.archive_url, expected["archive_url"]);
            assert_eq!(package.sha256, expected["sha256"]);
        }
        assert_eq!(described.unreachable, case["fetch_error"] != "");
    }
}

/// 旧的 Python 应用包装不进 Rust 镜像，要引导用户换镜像。
#[test]
fn packages_this_program_cannot_run_ask_for_an_image() {
    let assets = json!([{ "name": "mediatree-app-1.1.02.tar.gz", "browser_download_url": "a" }]);
    let release = json!({ "tag_name": "v1.1.02", "assets": assets });
    let platform = if PLATFORM == "linux-amd64" {
        "linux-arm64"
    } else {
        "linux-amd64"
    };
    for (manifest, reason) in [
        (json!({ "base_api": 1 }), "格式不适用"),
        (
            json!({ "base_api": 2, "archives": { platform: {} } }),
            "没有适用于",
        ),
        (json!({ "base_api": "2", "archives": {} }), "基础镜像"),
        (json!([]), "格式不适用"),
    ] {
        let described = describe(&release, Some(Ok(manifest.to_string().into())));
        assert!(described.package.is_none());
        assert!(
            described.entry.reason.contains(reason),
            "{}",
            described.entry.reason
        );
        assert!(described.entry.requires_image_update);
    }
}

#[test]
fn the_overview_and_image_gate_match() {
    for case in list(&golden("updater.available_versions.json")["cases"]) {
        let installed = installed(&case["version_state"]);
        let mut entries: Vec<VersionEntry> =
            serde_json::from_value(case["entries"].clone()).unwrap();
        releases::apply_image_gate(&mut entries, &installed.base);
        let hub: Option<Baseline> =
            serde_json::from_value(case["result"]["dockerhub_latest"].clone()).unwrap_or_default();
        let overview = serde_json::to_value(Overview::new(&installed, entries, hub)).unwrap();
        assert_eq!(overview, case["result"], "{}", case["case"]);
        let keys =
            |value: &Value| -> Vec<String> { value.as_object().unwrap().keys().cloned().collect() };
        let mut sorted = keys(&overview);
        sorted.sort();
        let mut expected = keys(&case["result"]);
        expected.sort();
        assert_eq!(sorted, expected);
    }
}

// ---- 脱敏 ----

#[test]
fn redaction_matches() {
    let recorded = golden("updater.redaction.json");
    for case in list(&recorded["redact_text"]) {
        assert_eq!(redact::text(text(&case["input"])), text(&case["output"]));
    }
    for case in list(&recorded["redact_arg"]) {
        let shown = redact::command(&[text(&case["input"]).to_owned()]);
        assert_eq!(shown, redact::quote(text(&case["output"])));
    }
    for case in list(&recorded["format_command_for_logs"]) {
        assert_eq!(
            redact::command(&strings(&case["input"])),
            text(&case["output"])
        );
    }
    for case in list(&recorded["redact_logs"]) {
        assert_eq!(
            redact::log_tail(&strings(&case["input"])),
            strings(&case["output"])
        );
    }
    let long = vec!["AUTH_PASS=s3cr3t".to_owned(); 130];
    let kept = strings(&recorded["trim_update_logs"]["output"]);
    assert_eq!(redact::log_tail(&long), kept);
    for case in list(&golden("updater.constants.json")["sensitive_key_matrix"]) {
        let assigned = format!("{}=value", text(&case["key"]));
        let hidden = redact::text(&assigned).ends_with("=***");
        assert_eq!(hidden, case["sensitive"], "{assigned}");
    }
}

// ---- 目录与状态 ----

fn packages(dir: &Path) -> Packages {
    let packages = Packages::new(dir, dir.join("base"));
    packages.prepare().unwrap();
    packages
}

fn manifest() -> String {
    json!({ "base_api": 2, "platform": PLATFORM }).to_string()
}

fn install(directory: &Path, version: &str) -> PathBuf {
    for (name, content) in [
        ("bin/mt-host", ""),
        ("frontend/dist/index.html", ""),
        ("VERSION", version),
        ("manifest.json", &manifest()),
    ] {
        let file = directory.join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, content).unwrap();
    }
    directory.to_owned()
}

#[test]
fn release_directories_and_pointers_match() {
    let recorded = golden("app_package.fs_flow.json");
    for case in list(&recorded["app_package_dir_regex"]) {
        let name = text(&case["name"]);
        let name = name.strip_suffix(".staging").unwrap_or(name);
        assert_eq!(is_name(name), case["is_release_dir"], "{name}");
    }
    let dir = tempfile::tempdir().unwrap();
    let packages = packages(dir.path());
    let file = packages.releases.join("current");
    for case in list(&recorded["pointers"]) {
        let _ = fs::remove_file(&file);
        if let Some(value) = case["value"].as_str() {
            packages.point("current", value).unwrap();
            assert_eq!(fs::read_to_string(&file).unwrap(), text(&case["text"]));
        } else if let Some(raw) = case["raw"].as_str() {
            fs::write(&file, raw).unwrap();
        } else if case["case"] == "read_empty_pointer" {
            fs::write(&file, "").unwrap();
        }
        assert_eq!(
            packages.pointer("current"),
            text(&case["read_back"]),
            "{case}"
        );
    }
}

/// 应用包的内容换了（05 §7）：`app/main.py` 的位置现在是 `bin/mt-host`。
#[test]
fn incomplete_packages_are_recognised_like_python() {
    let recorded = golden("app_package.fs_flow.json");
    for case in list(&recorded["is_valid_app_dir"]) {
        let dir = tempfile::tempdir().unwrap();
        for name in ["bin", "frontend/dist"] {
            fs::create_dir_all(dir.path().join(name)).unwrap();
        }
        for name in strings(&case["files"]) {
            fs::write(
                dir.path().join(name.replace("app/main.py", "bin/mt-host")),
                "",
            )
            .unwrap();
        }
        fs::write(dir.path().join("manifest.json"), manifest()).unwrap();
        assert_eq!(
            crate::packages::is_usable(dir.path()),
            case["valid"],
            "{case}"
        );
    }
}

/// 旧的 Python 应用包和要求更新环境的应用包都不能启动。
#[test]
fn only_packages_this_image_can_start_are_usable() {
    let dir = tempfile::tempdir().unwrap();
    let package = install(&dir.path().join("1.0.0"), "1.0.0");
    let usable = || crate::packages::is_usable(&package);
    assert!(usable());
    for manifest in [
        &manifest().replace('2', "3"),
        r#"{"base_api":2}"#,
        r#"{"base_api":2,"platform":"plan9-mips"}"#,
        "{}",
        "damaged",
    ] {
        fs::write(package.join("manifest.json"), manifest).unwrap();
        assert!(!usable(), "{manifest}");
    }
    install(&package, "1.0.0");
    for name in [
        "bin/mt-host",
        "VERSION",
        "frontend/dist/index.html",
        "manifest.json",
    ] {
        fs::remove_file(package.join(name)).unwrap();
        assert!(!usable(), "{name}");
        install(&package, "1.0.0");
    }
}

/// 重装 1.1.02：旧目录里有删不掉的内容，先删后换的话，目录会残缺。
fn reinstalling(packages: &Packages) -> PathBuf {
    let target = packages.releases.join("1.1.02");
    install(&target, "1.1.02");
    fs::create_dir(target.join("locked")).unwrap();
    fs::write(target.join("locked/old"), "").unwrap();
    set_mode(&target.join("locked"), 0o555);
    packages.point("current", "1.1.02").unwrap();
    install(&packages.staging("1.1.02"), "1.1.02");
    fs::write(packages.staging("1.1.02").join("new"), "").unwrap();
    target
}

fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
fn a_reinstalled_version_is_replaced_before_the_old_copy_is_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let packages = packages(dir.path());
    let target = reinstalling(&packages);
    packages.activate("1.1.02", false).unwrap();
    assert!(is_usable(&target) && target.join("new").exists());
    assert_eq!(packages.pointer("current"), "1.1.02");
    set_mode(&packages.staging("1.1.02").join("locked"), 0o755);
}

#[test]
fn a_disk_without_exchange_never_has_a_partial_version() {
    let dir = tempfile::tempdir().unwrap();
    let packages = packages(dir.path());
    let target = reinstalling(&packages);
    let replaced = packages.move_in_twice("1.1.02").unwrap();
    assert!(is_usable(&target) && target.join("new").exists());
    assert!(is_usable(&replaced) && replaced.join("locked/old").exists());
    set_mode(&replaced.join("locked"), 0o755);
    packages.discard_staging();
    assert!(!replaced.exists());

    // 第二次改名失败时，原来的放回去。
    packages.move_in_twice("1.1.02").unwrap_err();
    assert!(is_usable(&target) && !replaced.exists());
}

#[test]
fn a_package_is_on_disk_before_it_is_used() {
    let dir = tempfile::tempdir().unwrap();
    let packages = packages(dir.path());
    install(&packages.releases.join("1.1.01"), "1.1.01");
    packages.point("current", "1.1.01").unwrap();
    let (staging, target) = (packages.staging("1.1.02"), packages.releases.join("1.1.02"));
    for failing in [Some(0), Some(1), None] {
        let _ = fs::remove_dir_all(&target);
        let _ = fs::remove_dir_all(&staging);
        install(&staging, "1.1.02");
        let synced = std::cell::RefCell::new(Vec::new());
        let done = packages.activate_with("1.1.02", false, &|directory| {
            let mut synced = synced.borrow_mut();
            synced.push((directory.to_owned(), target.exists()));
            assert_eq!(packages.pointer("current"), "1.1.01");
            if failing == Some(synced.len() - 1) {
                return Err(std::io::ErrorKind::StorageFull.into());
            }
            Ok(())
        });
        // 先是解包出的文件，再是它的新名字，最后才改 `current`。
        let expected = [(staging.clone(), false), (packages.releases.clone(), true)];
        let reached = failing.map_or(2, |failing| failing + 1);
        assert_eq!(synced.into_inner(), expected[..reached]);
        assert_eq!(done.is_ok(), failing.is_none());
        let current = if failing.is_none() {
            "1.1.02"
        } else {
            "1.1.01"
        };
        assert_eq!(packages.pointer("current"), current);
    }

    // 重装时，换下的那份要等改名落盘后才能删。
    install(&staging, "1.1.02");
    let done = packages.activate_with("1.1.02", false, &|_| {
        assert!(is_usable(&staging) && is_usable(&target));
        Ok(())
    });
    assert!(done.is_ok() && !staging.exists());
}

#[test]
fn old_packages_are_cleaned_like_python() {
    for case in list(&golden("updater.status_contract.json")["cleanup"]) {
        let dir = tempfile::tempdir().unwrap();
        let packages = packages(dir.path());
        for version in strings(&case["releases_before"]) {
            install(&packages.releases.join(&version), &version);
            fs::write(packages.archive(&version), "").unwrap();
        }
        fs::create_dir(packages.staging("1.1.09")).unwrap();
        fs::create_dir(packages.releases.join("manual-notes")).unwrap();
        for name in ["current", "previous"] {
            if let Some(value) = case[name].as_str() {
                packages.point(name, value).unwrap();
            }
        }
        let removed = packages.clean(text(&case["reported_version"]));
        assert_eq!(
            removed.release_dirs,
            strings(&case["removed"]["release_dirs"]),
            "{case}"
        );
        assert_eq!(
            removed.archives,
            strings(&case["removed"]["archives"]),
            "{case}"
        );
        let mut remaining: Vec<_> = fs::read_dir(&packages.releases)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        remaining.sort();
        assert_eq!(remaining, strings(&case["remaining_release_dirs"]));
        let target = packages.rollback_target();
        assert_eq!(target.is_some(), case["can_rollback"]);
        let version = target.map(|(_, version)| version).unwrap_or_default();
        assert_eq!(version, text(&case["rollback_version"]));
    }
}

#[test]
fn the_status_file_matches() {
    let recorded = golden("updater.status_contract.json");
    let dir = tempfile::tempdir().unwrap();
    let board = Board {
        packages: packages(dir.path()),
        running: String::new(),
    };
    for case in list(&recorded["status_payload"]) {
        let expected = &case["payload"];
        let pointer = text(&expected["rollback_version"]);
        if !pointer.is_empty() {
            install(&board.packages.releases.join(pointer), pointer);
            board.packages.point("previous", pointer).unwrap();
        }
        let field = |key: &str| text(&expected[key]).to_owned();
        let written = board.write(Change {
            status: &field("status"),
            version: &field("version"),
            progress: (
                expected["downloaded"].as_u64().unwrap(),
                expected["total"].as_u64().unwrap(),
            ),
            message: &field("message"),
            update_type: &field("update_type"),
            logs: Some(strings(&expected["logs"])),
        });
        let mut written = serde_json::to_value(written).unwrap();
        let keys: Vec<_> = written.as_object().unwrap().keys().cloned().collect();
        assert_eq!(keys, strings(&case["file_keys"]));
        assert!(written["updated_at"].as_u64().unwrap() > 1_700_000_000);
        written["updated_at"] = expected["updated_at"].clone();
        assert_eq!(&written, expected, "{}", case["case"]);
    }
}
