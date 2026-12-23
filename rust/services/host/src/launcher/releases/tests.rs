use super::*;
use crate::version::weight;

const SELECTION: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../fixtures/golden/updater_delivery/entrypoint.selection.json"
));

struct Installation {
    dir: tempfile::TempDir,
    releases: Releases,
}

impl Installation {
    fn new(image: Option<&str>) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let base = dir.path().join("base");
        for made in [&base, &dir.path().join("releases")] {
            std::fs::create_dir(made).expect("mkdir");
        }
        if let Some(image) = image {
            std::fs::write(base.join("VERSION"), format!("{image}\n")).expect("write");
        }
        let releases = Releases::new(dir.path(), &base);
        Self { dir, releases }
    }

    fn with(image: &str, packages: &[&str], current: &str, previous: &str) -> Self {
        let made = Self::new(Some(image));
        for package in packages {
            made.install(package);
        }
        made.point(CURRENT, current);
        made.point(PREVIOUS, previous);
        made
    }

    fn install(&self, version: &str) -> PathBuf {
        let dir = self.dir.path().join("releases").join(version);
        for (file, text) in [
            ("bin/mt-host", ""),
            ("frontend/dist/index.html", ""),
            ("VERSION", version),
        ] {
            let file = dir.join(file);
            std::fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
            std::fs::write(file, text).expect("write");
        }
        self.describe(
            version,
            &format!(r#"{{"base_api": 2, "platform": "{PLATFORM}"}}"#),
        );
        dir
    }

    fn describe(&self, version: &str, manifest: &str) {
        let file = self.dir.path().join("releases").join(version);
        std::fs::write(file.join("manifest.json"), manifest).expect("write");
    }

    fn point(&self, pointer: &str, value: &str) {
        let file = self.dir.path().join("releases").join(pointer);
        std::fs::write(file, format!("{value}\n")).expect("write");
    }

    /// The chosen package, or `base`.
    fn chosen(&self) -> String {
        let package = self.releases.choose().package;
        package.unwrap_or_else(|| "base".to_string())
    }
}

/// The choices of the Python image's entrypoint, with two defects corrected.
///
/// DIFF-127: without `current` it went on to `previous`, and so undid a return to the image,
/// for which the updater deletes `current` and keeps the version left in `previous`.
///
/// DIFF-056: the shell read `08` and `09` as broken octal numbers and took such a version
/// for `x.0.0`, so an installed 1.1.08 lost against an image with 1.1.01.
#[test]
fn chooses_what_the_entrypoint_of_the_python_image_chose() {
    let golden: Value = serde_json::from_str(SELECTION).expect("golden");
    let cases = golden["cases"].as_array().expect("cases");
    assert_eq!(cases.len(), 11);
    for case in cases {
        let name = case["case"].as_str().expect("name");
        let installation = Installation::new(case["base_version"].as_str());
        for package in case["base_packages"].as_array().expect("packages") {
            installation.install(package.as_str().expect("version"));
        }
        for pointer in [CURRENT, PREVIOUS] {
            if let Some(value) = case[pointer].as_str() {
                installation.point(pointer, value);
            }
        }
        let expected = match name {
            "version_with_leading_zero_patch" => "<ROOT>/releases/1.1.08",
            "previous_newer_than_base" => "<ROOT>/base",
            _ => case["choice"]["app_dir"].as_str().expect("directory"),
        };
        let root = installation.dir.path().to_str().expect("path");
        let choice = installation.releases.choose();
        assert_eq!(
            choice.dir,
            Path::new(&expected.replace("<ROOT>", root)),
            "{name}"
        );
        assert_eq!(
            choice.package.is_some(),
            expected.contains("releases"),
            "{name}"
        );
        let rewritten = case["choice"]["rewrote_current_pointer"].as_str();
        let current = case[CURRENT].as_str().map(|old| rewritten.unwrap_or(old));
        let current = current.unwrap_or_default();
        assert_eq!(installation.releases.read(CURRENT), current, "{name}");
    }
}

/// DIFF-056: 1.0.10 is newer than 1.0.08, and 1.0.09 newer than 1.0.08.
#[test]
fn compares_versions_as_decimal_numbers() {
    let golden: Value = serde_json::from_str(SELECTION).expect("golden");
    for case in golden["version_gt"].as_array().expect("cases") {
        let side = |key: &str| case[key].as_str().expect("version");
        let (left, right) = (side("left"), side("right"));
        let broken = case["left_weight"].is_null();
        let expected = broken || case["gt"].as_bool().expect("result");
        assert_eq!(weight(left) > weight(right), expected, "{left} > {right}");
    }
    for case in golden["version_weight"].as_array().expect("cases") {
        let Some(expected) = case["weight"].as_u64() else {
            continue;
        };
        let version = case["version"].as_str().expect("version");
        let mut parts = weight(version);
        parts.resize(3, 0);
        let number = parts[0] * 1_000_000 + parts[1] * 1_000 + parts[2];
        assert_eq!(number, expected, "{version}");
    }
    let older = Installation::with("1.0.10", &["1.0.08"], "1.0.08", "");
    assert_eq!(older.chosen(), "base");
    let newer = Installation::with("1.0.08", &["1.0.10"], "1.0.10", "");
    assert_eq!(newer.chosen(), "1.0.10");
}

/// DIFF-128.
#[test]
fn a_package_this_image_cannot_start_is_passed_over() {
    let installation = Installation::with("1.1.01", &["1.2.00"], "1.2.00", "");
    assert_eq!(installation.chosen(), "1.2.00");
    for manifest in [
        r#"{"base_api": 3, "platform": "PLATFORM"}"#,
        r#"{"base_api": "2", "platform": "PLATFORM"}"#,
        r#"{"platform": "PLATFORM"}"#,
        r#"{"base_api": 2, "platform": "linux-riscv64"}"#,
        r#"{"base_api": 2}"#,
        "[]",
        "{",
    ] {
        installation.describe("1.2.00", &manifest.replace("PLATFORM", PLATFORM));
        assert_eq!(installation.chosen(), "base", "{manifest}");
    }
    // A package of the Python version has neither a manifest nor the program.
    let python = installation.install("1.1.03");
    std::fs::remove_dir_all(python.join("bin")).expect("remove");
    installation.point(CURRENT, "1.1.03");
    assert_eq!(installation.chosen(), "base");
}

#[test]
fn a_pointer_cannot_lead_out_of_the_directory() {
    let installation = Installation::with("1.1.01", &["1.2.00"], "", "");
    for name in [
        "../releases/1.2.00",
        "/1.2.00",
        "1.2.00/",
        "1.2.00/../1.2.00",
        ".",
        "..",
        "",
        "1",
        "1.2.3.4.5",
        "1..2",
        "1.2-",
        "1.2-.x",
        "1.2.00-a/b",
        "__base__",
        "V1.2.00",
        "1.2.00é",
    ] {
        assert!(!is_version_name(name), "{name}");
        installation.point(CURRENT, name);
        assert_eq!(installation.chosen(), "base", "{name}");
    }
    for name in ["1.2", "v1.2.03", "1.2.3.4", "1.2.3-beta.1", "1.2_rc-1"] {
        assert!(is_version_name(name), "{name}");
    }
}

#[test]
fn diff_127_without_a_current_version_the_image_runs() {
    let installation = Installation::with("1.1.01", &["1.2.00"], "", "1.2.00");
    let current = installation.dir.path().join("releases/current");
    std::fs::remove_file(&current).expect("remove");
    assert_eq!(installation.chosen(), "base");
    assert!(!current.exists());
    // The version that was left can be chosen again.
    installation.point(CURRENT, "1.2.00");
    assert_eq!(installation.chosen(), "1.2.00");
}

#[test]
fn diff_127_an_unusable_current_version_gives_way_to_the_previous_one() {
    let installation = Installation::with("1.1.01", &["1.2.00", "1.3.00"], "", "1.2.00");
    let foreign = r#"{"base_api": 2, "platform": "linux-riscv64"}"#;
    installation.describe("1.3.00", foreign);
    let current = installation.dir.path().join("releases/current");
    for name in ["", "../1.2.00", "1.4.00", "1.3.00"] {
        installation.point(CURRENT, name);
        installation.point(PREVIOUS, "1.2.00");
        assert_eq!(installation.chosen(), "1.2.00", "{name}");
        assert_eq!(installation.releases.read(CURRENT), "1.2.00", "{name}");
        assert_eq!(installation.releases.read(PREVIOUS), BASE, "{name}");
    }
    installation.point(PREVIOUS, "1.3.00");
    installation.point(CURRENT, "1.4.00");
    assert_eq!(installation.chosen(), "base");
    // There, but not readable as a file.
    installation.point(PREVIOUS, "1.2.00");
    std::fs::remove_file(&current).expect("remove");
    std::fs::create_dir(&current).expect("mkdir");
    assert_eq!(installation.chosen(), "1.2.00");
}

/// On a full or read-only disk the pointer still names the version that was given up.
#[test]
fn diff_127_giving_up_does_not_depend_on_changing_the_pointer() {
    for (previous, expected) in [("1.2.00", "1.2.00"), ("__base__", "base"), ("", "base")] {
        for recorded in [true, false] {
            let packages = ["1.2.00", "1.3.00"];
            let mut left = Installation::with("1.1.01", &packages, "1.3.00", previous);
            let dir = left.dir.path().join("releases");
            for record in [STARTING, FAILED].iter().filter(|_| !recorded) {
                // What is not empty cannot be replaced by a file.
                std::fs::create_dir_all(dir.join(record).join("x")).expect("mkdir");
            }
            left.releases.give_up("1.3.00", "x");
            assert_eq!(dir.join(CURRENT).exists(), expected != "base", "{previous}");
            assert_eq!(left.chosen(), expected, "{previous}");
            left.point(CURRENT, "1.3.00");
            left.point(PREVIOUS, previous);
            assert_eq!(left.chosen(), expected, "{previous}, {recorded}");
        }
    }
}

#[test]
fn a_version_that_fails_gives_way_to_the_previous_one_and_then_to_the_image() {
    let mut installation = Installation::with("1.1.01", &["1.2.00", "1.3.00"], "1.3.00", "1.2.00");
    installation
        .releases
        .give_up("1.3.00", "gateway 反复启动失败");
    assert_eq!(installation.chosen(), "1.2.00");
    assert_eq!(installation.releases.read(CURRENT), "1.2.00");
    // The user can still go back to the image.
    assert_eq!(installation.releases.read(PREVIOUS), BASE);
    installation.releases.give_up("1.2.00", "又失败了");
    assert_eq!(installation.chosen(), "base");
    // What is shown to the user is the version they asked for.
    let failed = std::fs::read_to_string(installation.dir.path().join("releases/failed"));
    assert_eq!(failed.expect("read"), "1.3.00\ngateway 反复启动失败\n");
    // Nothing is deleted, and the next start of the container decides the same.
    let base = installation.dir.path().join("base");
    let again = Releases::new(installation.dir.path(), &base);
    assert_eq!(again.choose().package, None);
    assert!(installation
        .dir
        .path()
        .join("releases/1.3.00/VERSION")
        .exists());

    // The user installs it again: the updater forgets the failure.
    for record in [FAILED, STARTING] {
        std::fs::remove_file(installation.dir.path().join("releases").join(record))
            .expect("remove");
    }
    installation.point(CURRENT, "1.3.00");
    assert_eq!(installation.chosen(), "1.3.00");
}

#[test]
fn the_image_takes_over_when_there_is_no_previous_version() {
    for previous in ["__base__", "", "1.2.00", "9.9.9"] {
        let mut installation = Installation::with("1.1.01", &["1.2.00"], "1.2.00", previous);
        installation.releases.give_up("1.2.00", "x");
        assert_eq!(installation.chosen(), "base", "{previous}");
        assert_eq!(installation.releases.read(CURRENT), "", "{previous}");
    }
}

#[test]
fn attempts_are_counted_across_restarts_until_the_version_works() {
    let mut installation = Installation::with("1.1.01", &["1.2.00"], "1.2.00", "");
    let base = installation.dir.path().join("base");
    for attempt in 1..=ATTEMPTS {
        assert_eq!(installation.releases.exhausted(), None);
        assert_eq!(installation.chosen(), "1.2.00");
        installation
            .releases
            .record("1.2.00", Progress::Attempts(attempt));
        installation.releases = Releases::new(installation.dir.path(), &base);
        let progress = installation.releases.progress("1.2.00");
        assert_eq!(progress, Progress::Attempts(attempt));
    }
    assert_eq!(installation.releases.exhausted().as_deref(), Some("1.2.00"));
    assert_eq!(installation.chosen(), "base");

    installation.releases.record("1.2.00", Progress::Works);
    assert_eq!(installation.releases.exhausted(), None);
    assert_eq!(installation.chosen(), "1.2.00");
    let other = installation.releases.progress("1.3.00");
    assert_eq!(other, Progress::Attempts(0));
}

#[test]
fn a_damaged_file_is_named() {
    let installation = Installation::with("1.1.01", &["1.2.00"], "1.2.00", "");
    let dir = installation.dir.path().join("releases/1.2.00");
    assert_eq!(damaged_file(&dir), None, "a package without a list");
    let empty = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    let version = sha256(&dir.join("VERSION")).expect("hash");
    let files = format!(r#"{{"files": {{"VERSION": "{version}", "bin/mt-host": "{empty}"}}}}"#);
    installation.describe("1.2.00", &files);
    assert_eq!(damaged_file(&dir), None);
    std::fs::write(dir.join("bin/mt-host"), "x").expect("write");
    assert_eq!(damaged_file(&dir).as_deref(), Some("bin/mt-host"));
    std::fs::remove_file(dir.join("bin/mt-host")).expect("remove");
    assert_eq!(damaged_file(&dir).as_deref(), Some("bin/mt-host"));
}

#[test]
fn a_start_that_ended_with_the_machine_does_not_count() {
    let mut installation = Installation::with("1.1.01", &["1.2.00"], "1.2.00", "");
    let releases = &mut installation.releases;
    let progress = |releases: &Releases| releases.progress("1.2.00");
    releases.record("1.2.00", Progress::Attempts(1));
    for boot in ["a", "b", "c", "d"] {
        releases.boot = boot.to_string();
        assert_eq!(progress(releases), Progress::Attempts(1));
        releases.begin("1.2.00", 2);
        releases.touch();
        // Killed with its container, for all that is known.
        assert_eq!(progress(releases), Progress::Attempts(2));
    }
    // It ended by itself, and the machine stopped later.
    releases.record("1.2.00", Progress::Attempts(2));
    releases.boot = "e".to_string();
    assert_eq!(progress(releases), Progress::Attempts(2));
    // A system without boot IDs.
    releases.boot = String::new();
    releases.begin("1.2.00", 3);
    assert_eq!(progress(releases), Progress::Attempts(3));
}

/// Without the directory nothing can be written, like on a full disk.
#[test]
fn a_failure_that_cannot_be_recorded_is_still_final_for_this_process() {
    let mut installation = Installation::with("1.1.01", &["1.2.00"], "1.2.00", "");
    let dir = installation.dir.path().join("releases");
    for name in [STARTING, FAILED] {
        std::fs::create_dir(dir.join(name)).expect("mkdir");
        std::fs::write(dir.join(name).join("x"), "").expect("write");
    }
    assert!(!installation
        .releases
        .record("1.2.00", Progress::Attempts(2)));
    let progress = installation.releases.progress("1.2.00");
    assert_eq!(progress, Progress::Attempts(2));
    installation.releases.give_up("1.2.00", "x");
    installation.point(CURRENT, "1.2.00");
    assert_eq!(installation.chosen(), "base");
}

/// DIFF-146: a version that cannot be chosen any more is not left without a word.
#[test]
fn a_current_version_with_an_unreadable_manifest_is_named() {
    let files = ["manifest.json", "VERSION", "frontend/dist/index.html"];
    for file in files {
        let mut made = Installation::with("1.1.01", &["1.2.00", "1.3.00"], "1.3.00", "1.2.00");
        assert_eq!(made.releases.unreadable(), None);
        let path = made.dir.path().join("releases/1.3.00").join(file);
        if file == "manifest.json" {
            made.describe("1.3.00", "{");
        } else {
            std::fs::remove_file(path).expect("remove");
        }
        let found = made.releases.unreadable();
        assert_eq!(found, Some(("1.3.00".to_string(), file)));
        made.releases.give_up("1.3.00", "x");
        assert_eq!(made.releases.unreadable(), None);
        assert_eq!(made.chosen(), "1.2.00");
    }
    // DIFF-128: packages of the Python version, and those for another machine.
    let made = Installation::with("1.1.01", &["1.2.00"], "1.2.00", "");
    made.describe("1.2.00", r#"{"base_api": 2, "platform": "linux-riscv64"}"#);
    assert_eq!(made.releases.unreadable(), None);
    std::fs::remove_dir_all(made.dir.path().join("releases/1.2.00/bin")).expect("remove");
    made.describe("1.2.00", "{");
    assert_eq!(made.releases.unreadable(), None);
}
