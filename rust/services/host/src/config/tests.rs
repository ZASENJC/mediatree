use super::*;
use tempfile::TempDir;

fn file(dir: &TempDir, contents: Option<&str>) -> PathBuf {
    let path = dir.path().join("config.json");
    if let Some(contents) = contents {
        std::fs::write(&path, contents).expect("write");
    }
    path
}

fn environment(pairs: &[(&str, &str)]) -> Environment {
    let owned = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string()));
    Environment::from_variables(owned).expect("environment")
}

/// The expected text is CPython's `json.dump(data, f, indent=2)` output.
#[test]
fn the_file_bytes_match_cpython() {
    let config = Config {
        javdb_base_url: "https://example.test".to_string(),
        tmdb_access_token: "token-abc".to_string(),
        scrape_concurrency_per_library: 4,
        scrape_global_concurrency: 9,
        scraper_api_concurrency: 2,
        scraper_http_timeout: 10.0,
        update_check_enabled: false,
        update_check_interval_hours: 6,
        auth_user: "admin".to_string(),
        auth_password_hash: "pbkdf2:sha256:600000$salt$hash".to_string(),
    };
    let expected = r#"{
  "javdb_base_url": "https://example.test",
  "tmdb_access_token": "token-abc",
  "scrape_concurrency_per_library": 4,
  "scrape_global_concurrency": 9,
  "scraper_api_concurrency": 2,
  "scraper_http_timeout": 10.0,
  "update_check_enabled": false,
  "update_check_interval_hours": 6,
  "auth_user": "admin",
  "auth_password_hash": "pbkdf2:sha256:600000$salt$hash"
}"#;
    assert_eq!(String::from_utf8(config.to_file_bytes()).unwrap(), expected);
    assert!(config.to_json().keys().eq(PERSISTED_KEYS));
}

#[test]
fn the_file_wins_over_the_environment_which_wins_over_defaults() {
    let dir = TempDir::new().expect("tempdir");
    let path = file(
        &dir,
        Some(r#"{"scrape_global_concurrency": 3, "auth_user": "", "tmdb_access_token": ""}"#),
    );
    let variables = environment(&[
        ("Scrape_Global_Concurrency", "5"),
        ("SCRAPER_API_CONCURRENCY", "2"),
        ("SCRAPER_HTTP_TIMEOUT", ""),
        ("AUTH_USER", "from-env"),
        ("AUTH_PASS", "plaintext"),
        ("TMDB_ACCESS_TOKEN", "env-token"),
        ("SCAN_ON_STARTUP", "false"),
        ("MEDIA_ROOT", "/films"),
        ("UNRELATED", "x"),
    ]);
    let loaded = ConfigFile::load_with(&path, variables).expect("load");
    let config = loaded.config();
    assert_eq!(config.scrape_global_concurrency, 3, "file");
    assert_eq!(config.scraper_api_concurrency, 2, "environment");
    assert_eq!(config.scraper_http_timeout, 10.0, "default");
    assert_eq!(config.auth_user, "from-env", "an empty name hides nothing");
    assert_eq!(config.tmdb_access_token, "", "an emptied token stays empty");
    assert!(loaded.environment().has_auth_pass);
    let settings = loaded.internal_settings();
    assert_eq!(settings["scan_on_startup"], false);
    assert_eq!(settings["media_root"], "/films");
    assert!(!Value::Object(settings).to_string().contains("plaintext"));
}

#[test]
fn a_bad_environment_value_names_the_variable_only() {
    let pair = ("scrape_global_concurrency".to_string(), "lots".to_string());
    let error = Environment::from_variables([pair].into_iter()).expect_err("not a number");
    assert!(error.contains("SCRAPE_GLOBAL_CONCURRENCY"), "{error}");
    assert!(!error.contains("lots"), "{error}");
}

#[test]
fn keys_that_are_not_persisted_are_ignored_in_the_file() {
    let dir = TempDir::new().expect("tempdir");
    let path = file(
        &dir,
        Some(
            r#"{"javdb_base_url": "https://kept.test", "auth_user": "admin", "auth_pass": "p",
                "tmdb_api_key": "k", "javdb_cache_hours": 9, "nonsense": 1}"#,
        ),
    );
    let loaded = ConfigFile::load(&path).expect("load");
    assert_eq!(loaded.config().javdb_base_url, "https://kept.test");
    assert_eq!(AuthState::of(&loaded, false), AuthState::Setup);
    assert_eq!(loaded.public_settings()["tmdb_configured"], false);
}

/// DIFF-006: a damaged file is refused in Chinese, never replaced by defaults.
#[test]
fn a_damaged_file_is_refused() {
    let dir = TempDir::new().expect("tempdir");
    for (contents, reason) in [
        ("", "文件为空"),
        ("{\"javdb_base_url\": \"https://x", "JSON 解析失败"),
        ("[1, 2]", "顶层不是 JSON 对象"),
        (r#"{"scrape_global_concurrency": "many"}"#, "不是整数"),
        (r#"{"auth_password_hash": 7}"#, "不是字符串"),
    ] {
        let path = file(&dir, Some(contents));
        let message = ConfigFile::load(&path).expect_err(contents).message();
        assert!(message.starts_with(CORRUPT_CONFIG_MESSAGE), "{message}");
        assert!(message.contains(reason), "{message}");
    }
    let path = file(&dir, None);
    std::fs::remove_file(&path).expect("remove");
    std::os::unix::fs::symlink("/nonexistent/config.json", &path).expect("symlink");
    ConfigFile::load(&path).expect_err("a dangling symlink is not a fresh install");
}

#[test]
fn an_update_is_durable_private_and_counted() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new().expect("tempdir");
    let path = file(&dir, None);
    let mode = || std::fs::metadata(&path).expect("stat").permissions().mode() & 0o777;
    let mut loaded = ConfigFile::load(&path).expect("fresh install");
    let next = Config {
        auth_user: "admin".to_string(),
        auth_password_hash: "hash".to_string(),
        scraper_http_timeout: 2.5,
        ..Config::default()
    };
    loaded.update(next.clone()).expect("update");
    assert_eq!(loaded.revision(), 2);
    assert_eq!(mode(), 0o600);
    assert_eq!(AuthState::of(&loaded, false), AuthState::Configured);
    assert!(ConfigFile::load(&path).expect("reload").config() == &next);

    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).expect("chmod");
    loaded.update(Config::default()).expect("update");
    assert_eq!(mode(), 0o640, "the operator's mode is kept");
    let files = std::fs::read_dir(dir.path()).expect("readdir").count();
    assert_eq!(files, 1, "no temporary file is left behind");
}

#[test]
fn a_failed_write_changes_nothing() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new().expect("tempdir");
    let path = file(&dir, Some(r#"{"auth_user": "keep"}"#));
    let mut loaded = ConfigFile::load(&path).expect("load");
    let chmod = |mode| {
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(mode)).expect("chmod");
    };
    chmod(0o500);
    let result = loaded.update(Config::default());
    chmod(0o700);
    let message = result.expect_err("a read-only directory").message();
    assert!(message.contains("修改未保存"), "{message}");
    assert_eq!(loaded.config().auth_user, "keep");
    assert_eq!(loaded.revision(), 1);
    assert_eq!(
        std::fs::read(&path).expect("read"),
        br#"{"auth_user": "keep"}"#
    );
}

#[test]
fn secrets_are_masked_and_stay_out_of_debug_output() {
    for (secret, shown) in [
        ("", ""),
        ("a", "a***"),
        ("abcdefgh", "ab***"),
        ("abcdefghi", "abcd***fghi"),
    ] {
        assert_eq!(Config::mask_sensitive(secret), shown);
    }
    let config = Config {
        tmdb_access_token: "very-secret".to_string(),
        ..Config::default()
    };
    assert!(!format!("{config:?}").contains("very-secret"));
}
