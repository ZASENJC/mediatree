//! `fixtures/http-corpus` 里属于更新器的请求，在断网时逐条重放。

mod support;

use std::fs;

use axum::body::Body;
use axum::http::Request;
use sdk::web::percent_encode;
use serde_json::Value;
use support::{repository, text, Package, Rig};

fn corpus() -> Vec<Value> {
    let read = |name: &str| {
        fs::read_to_string(repository().join("fixtures/http-corpus").join(name)).unwrap()
    };
    let all = ["normal.jsonl", "boundary.jsonl", "error.jsonl"].map(read);
    let lines = all.iter().flat_map(|file| file.lines());
    lines
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|case| text(&case["route_id"]).starts_with("updater."))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn recorded_requests_get_the_same_answers() {
    let corpus = corpus();
    assert_eq!(corpus.len(), 10);
    for case in corpus {
        let name = text(&case["case_id"]);
        let rig = Rig::new("1.1.01").await;
        Package::new("1.1.00").unpack(&rig.releases().join("1.1.00"));
        rig.point("previous", "1.1.00");
        let app = rig.app().await;
        let request = &case["request"];
        let query: Vec<_> = request["query"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(key, value)| format!("{key}={}", percent_encode(text(value))))
            .collect();
        let uri = format!("{}?{}", text(&request["path"]), query.join("&"));
        let mut built = Request::builder().method(text(&request["method"])).uri(uri);
        let body = &request["body"]["json"];
        if !body.is_null() {
            built = built.header("content-type", "application/json");
        }
        let body = if body.is_null() {
            Body::empty()
        } else {
            Body::from(body.to_string())
        };
        let reply = app.send(built.body(body).unwrap()).await;

        let expected = &case["response"];
        // DIFF-053：断网从 500 改为 502，说明见 approved.rs。
        if name == "updater.perform.no-release" {
            assert_eq!(expected["status"], 500);
            assert_eq!(reply.status, 502);
            continue;
        }
        // DIFF-142：录制时的上一版本比镜像旧，Python 报告回滚成功，重启后仍运行镜像。
        // 真能回滚时的响应由 app_package.rs 核对。
        if name == "updater.rollback.success" {
            assert_eq!(expected["status"], 200);
            assert_eq!(reply.status, 400);
            continue;
        }
        assert_eq!(expected["status"], reply.status.as_u16(), "{name}");
        // DIFF-123：断网时多出 `error`，其余逐字节相同。
        if ["updater.check.normal", "updater.check.registry-sync"].contains(&name) {
            let error = format!(",\"error\":{}}}", reply.json()["error"]);
            let rest = reply.text().strip_suffix(&error).unwrap();
            assert_eq!(
                format!("{rest}}}"),
                text(&expected["body"]["text"]),
                "{name}"
            );
            continue;
        }
        let (mut actual, mut body) = (
            reply.text().to_owned(),
            text(&expected["body"]["text"]).to_owned(),
        );
        if name == "updater.status.normal" {
            for text in [&mut actual, &mut body] {
                let end = text.find("\"updated_at\":").unwrap() + "\"updated_at\":".len();
                text.truncate(end);
            }
            // DIFF-142：同上，Python 仍然说可以回滚。
            let offered = "\"can_rollback\":true,\"rollback_version\":\"1.1.00\"";
            assert!(body.contains(offered), "{body}");
            let note = &reply.json()["rollback_note"];
            assert!(text(note).starts_with("1.1.00 比镜像内置的 1.1.01 旧"));
            let refused = format!(
                "\"can_rollback\":false,\"rollback_version\":\"\",\"rollback_note\":{note}"
            );
            body = body.replace(offered, &refused);
        }
        assert_eq!(actual, body, "{name}");
    }
}
