//! The shipped Bangumi plugin against recorded responses, compared with what Python returns.

mod support;

use std::sync::Arc;

use mt_net::Replay;
use plugin_runner::{Manifest, Operation, PluginRunner, ResolveInput, RunnerConfig, Source};
use plugin_runner::{ScrapeContext, SystemClock};
use serde_json::Value;
use support::{bangumi, repo_path};

fn golden(name: &str) -> Value {
    let path = repo_path("fixtures/golden/bangumi_javdb").join(name);
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

/// Python says `None` or `""` where the wire leaves the field out.
fn assert_fields(actual: &Value, expected: &Value, context: &str) {
    for (name, expected) in expected.as_object().unwrap() {
        let wire = name.replace('_', "-");
        let actual = &actual[&wire];
        if expected.is_null() || expected == "" {
            assert!(actual.is_null() || actual == "", "{context}: {name}");
        } else if let Some(items) = expected.as_array() {
            let actual = actual
                .as_array()
                .unwrap_or_else(|| panic!("{context}: {name}"));
            assert_eq!(actual.len(), items.len(), "{context}: {name}");
            for (actual, item) in actual.iter().zip(items) {
                assert_fields(actual, item, &format!("{context}: {name}"));
            }
        } else {
            assert_eq!(actual, expected, "{context}: {name}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn bangumi_answers_as_python_does() {
    let (manifest, component) = bangumi();
    let (manifest, wasm) = Manifest::open(&manifest, Some(&component)).unwrap();
    let cache = tempfile::tempdir().unwrap();
    let runner = PluginRunner::load(RunnerConfig {
        manifest,
        wasm,
        source: Source::Builtin,
        cache_dir: Some(cache.path().to_path_buf()),
        transport: Arc::new(Replay::load(&repo_path("fixtures/upstream")).unwrap()),
        clock: Arc::new(SystemClock),
    });
    let runner = runner.await.unwrap();
    let context = ScrapeContext {
        scraper_name: "bangumi".to_string(),
        ..ScrapeContext::default()
    };
    let golden = golden("bangumi.apply_fields.json");

    let search = Operation::Search {
        query: "攻壳机动队".to_string(),
        media_type: None,
        limit: 5,
    };
    let found = runner.call(&context, search).await.unwrap();
    let mut candidates = golden["candidate_case"]["result"].clone();
    let expected = candidates.as_array_mut().unwrap();
    assert_eq!(found.as_array().unwrap().len(), expected.len());
    for (candidate, expected) in found.as_array().unwrap().iter().zip(expected) {
        expected.as_object_mut().unwrap().remove("raw_sha256");
        assert_fields(candidate, expected, "candidate");
    }

    let cases = golden["detail_cases"].as_array().unwrap();
    assert!(!cases.is_empty());
    for case in cases {
        let mut expected = case["apply_fields"].clone();
        let id = expected["source-id"].as_str().unwrap().to_string();
        expected
            .as_object_mut()
            .unwrap()
            .retain(|name, _| !name.starts_with('_'));
        let detail = Operation::Detail {
            source_id: id.clone(),
            media_type: None,
        };
        let actual = runner.call(&context, detail).await.unwrap();
        assert_fields(&actual, &expected, &id);
    }

    let resolve = Operation::Resolve {
        input: ResolveInput {
            search_name: "攻壳机动队".to_string(),
            ..ResolveInput::default()
        },
    };
    let resolved = runner.call(&context, resolve).await.unwrap();
    assert_eq!(resolved["fields"]["bangumi-id"], "25256");
    assert_eq!(resolved["search-match-passed"], true);
}
