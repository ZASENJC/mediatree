use std::io;
use std::sync::Arc;

use axum::extract::State;
use axum::http::Method;
use axum::response::Response;
use bytes::Bytes;
use contracts::error::ValidationError;
use futures_util::stream;
use sdk::web::{self, blocking, Failure, JsonObject, Params};
use serde::Serialize;
use serde_json::json;

use crate::dockerhub::{self, Baseline, SyncWarning};
use crate::install::Installer;
use crate::packages::BASE;
use crate::refusal::Refusal;
use crate::releases::{self, Tier, VersionEntry};
use crate::remote::explain;
use crate::status::{APP_PACKAGE, DOCKER_IMAGE};
use crate::version::{bare, Installed, Source, Weight};
use crate::Updater;

/// 界面上最多列出的版本数。
const SHOWN: usize = 4;

type Shared = State<Arc<Updater>>;

/// `GET /api/update/check` 的响应。
#[derive(Debug, Serialize)]
pub struct Overview {
    current_version: String,
    current_source: Source,
    base_version: String,
    effective_version: String,
    overlay_active: bool,
    overlay_is_outdated: bool,
    status_note: String,
    has_update: bool,
    dockerhub_latest: Option<Baseline>,
    latest_sync_warning: Option<SyncWarning>,
    versions: Vec<VersionEntry>,
    /// 没能问到上游的原因，否则空的版本列表看起来像“已是最新版本”（DIFF-123）。
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

impl Overview {
    /// `entries` 新的在前。
    pub fn new(
        installed: &Installed,
        mut entries: Vec<VersionEntry>,
        hub: Option<Baseline>,
    ) -> Self {
        let effective = installed.effective().to_owned();
        let current = Weight::of(&effective);
        let warning = entries
            .first()
            .zip(hub.as_ref())
            .and_then(|(latest, hub)| dockerhub::sync_warning(latest, hub));
        let has_update = entries
            .iter()
            .any(|entry| Weight::of(&entry.version) > current);
        entries.truncate(SHOWN);
        Self {
            current_version: effective.clone(),
            current_source: installed.source,
            base_version: installed.base.clone(),
            effective_version: effective,
            overlay_active: installed.overlay_active(),
            overlay_is_outdated: installed.overlay_is_outdated(),
            status_note: installed.note(),
            has_update,
            dockerhub_latest: hub,
            latest_sync_warning: warning,
            versions: entries,
            error: None,
        }
    }
}

/// 对 `HEAD` 的回答（DIFF-097）：不访问外网，不写状态文件，内容长度因此未知。
fn headers_only() -> Response {
    let nothing = stream::empty::<io::Result<Bytes>>();
    web::stream(web::JSON_CONTENT_TYPE, nothing)
}

pub async fn check(
    State(module): Shared,
    method: Method,
    mut params: Params,
) -> Result<Response, Failure> {
    let with_registry = params.bool("include_registry_sync", false);
    params.finish(())?;
    if method == Method::HEAD {
        return Ok(headers_only());
    }
    let installed = module.installed();
    let mut failure = None;
    let releases = releases::fetch(&module.remote, &installed.base)
        .await
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "cannot fetch the GitHub releases");
            failure = Some(explain("GitHub", &error));
            Vec::new()
        });
    let entries: Vec<_> = releases.into_iter().map(|release| release.entry).collect();
    let latest_is_package = entries
        .first()
        .is_some_and(|latest| latest.update_type == Tier::AppPackage);
    let hub = if with_registry && latest_is_package {
        let (baseline, unanswered) = dockerhub::fetch(&module.remote).await;
        failure = unanswered;
        Some(baseline)
    } else {
        None
    };
    let mut overview = Overview::new(&installed, entries, hub);
    overview.error = failure;
    Ok(web::json(&overview))
}

pub async fn status(State(module): Shared, method: Method) -> Result<Response, Failure> {
    if method == Method::HEAD {
        return Ok(headers_only());
    }
    let mut status = blocking(move || module.status()).await;
    status.still_running = None;
    Ok(web::json(&status))
}

pub async fn changelog(
    State(module): Shared,
    method: Method,
    params: Params,
) -> Result<Response, Failure> {
    let Some(version) = params.raw("version") else {
        return Err(Failure::validation(vec![ValidationError {
            kind: "missing".to_owned(),
            loc: vec!["query".to_owned(), "version".to_owned()],
            msg: "Field required".to_owned(),
            input: serde_json::Value::Null,
        }]));
    };
    if method == Method::HEAD {
        return Ok(headers_only());
    }
    let body = releases::changelog(&module.remote, version).await;
    Ok(web::json(&json!({ "version": version, "body": body })))
}

pub async fn perform(State(module): Shared, body: JsonObject) -> Result<Response, Failure> {
    let version = body.string("version").unwrap_or_default();
    if version.is_empty() {
        return Err(Failure::text(400, "version required"));
    }
    let mode = body.string("mode").unwrap_or_default();
    let mode = match mode.trim() {
        "docker-image" => DOCKER_IMAGE,
        "" | "auto" | "app-package" => APP_PACKAGE,
        other => {
            let message = format!("Unsupported update mode: {other}");
            return Err(Failure::text(500, message));
        }
    };
    let tag = bare(&version).to_owned();
    if !is_tag(&tag) {
        let message = format!("Invalid version tag: {version}");
        return Err(Failure::text(400, message));
    }
    let message = exclusive(&module, |module| async move {
        if mode == DOCKER_IMAGE {
            module.docker.update(&module.board, &tag).await?;
            module.expect_replacement();
            return Ok((format!("已更新到 {tag}，容器正在重启..."), tag));
        }
        module.installer().install(&tag).await?;
        module.restart_soon(&tag, "更新成功，正在重启服务...");
        Ok((format!("已安装应用包 {tag}，服务正在重启..."), tag))
    });
    let (message, version) = message.await?;
    let answer = json!({ "ok": true, "message": message, "version": version, "update_type": mode });
    Ok(web::json(&answer))
}

pub async fn rollback(State(module): Shared) -> Result<Response, Failure> {
    let (message, version) = exclusive(&module, |module| async move {
        let packages = module.packages().clone();
        let target = packages.rollback_target().ok_or_else(|| {
            let reason = packages.rollback_note();
            Refusal::new(
                400,
                reason.unwrap_or_else(|| "没有可回滚的上一版本。".to_owned()),
            )
        })?;
        let version = packages.rollback_version();
        let switched = target.clone();
        let from_base = module.installed().source == Source::Base;
        blocking(move || packages.switch_back(&switched, from_base))
            .await
            .map_err(|error| Refusal::io("回滚", &error))?;
        Ok(if target == BASE {
            module.restart_soon(&version, "已切换到镜像内置版本，正在重启服务...");
            ("已回滚到镜像内置版本，服务正在重启...".to_owned(), version)
        } else {
            module.restart_soon(&version, "已切换到上一版本，正在重启服务...");
            (format!("已回滚到 {version}，服务正在重启..."), version)
        })
    })
    .await?;
    Ok(web::json(
        &json!({ "ok": true, "message": message, "version": version }),
    ))
}

/// 独占地做一件事。在独立任务里执行：浏览器断开时也会做完。
async fn exclusive<T, Work>(
    module: &Arc<Updater>,
    work: impl FnOnce(Arc<Updater>) -> Work,
) -> Result<T, Failure>
where
    T: Send + 'static,
    Work: std::future::Future<Output = Result<T, Refusal>> + Send + 'static,
{
    let turn = Arc::clone(&module.busy)
        .try_lock_owned()
        .map_err(|_| Failure::text(409, "已有更新或回滚正在进行，请等它完成。"))?;
    let work = work(Arc::clone(module));
    let done = tokio::spawn(async move {
        let _turn = turn;
        work.await
    });
    Ok(done.await.unwrap_or_else(|error| {
        tracing::error!(%error, "an update stopped unexpectedly");
        Err(Refusal::new(500, "更新失败，请查看日志。"))
    })?)
}

/// 与 Docker 镜像标签的字符范围相同，因此可以安全地用在路径和命令里。
fn is_tag(version: &str) -> bool {
    let allowed = |byte: u8| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte);
    let first = version.bytes().next();
    first.is_some_and(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        && version.len() <= 128
        && version.bytes().all(allowed)
}

impl Updater {
    fn installer(&self) -> Installer<'_> {
        Installer {
            remote: &self.remote,
            board: &self.board,
            keys: self.keys(),
            installed: self.installed(),
            pause: self.environment.pause,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use axum::body::Body;
    use axum::http::Request;
    use axum::routing::get;
    use axum::Router;
    use mt_net::{Hop, SendFuture, Transport};
    use tower::ServiceExt as _;

    use super::*;
    use crate::{Environment, Locations};

    #[derive(Debug)]
    struct NoNetwork;

    impl Transport for NoNetwork {
        fn send(&self, hop: Hop) -> SendFuture<'_> {
            panic!("a request was sent to {}", hop.url);
        }
    }

    // DIFF-097
    #[tokio::test]
    async fn head_neither_asks_upstream_nor_writes_files() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("base");
        let environment = Environment {
            data: dir.path().join("data"),
            locations: Locations {
                app: base.clone(),
                base,
                version_file: None,
                source: None,
            },
            keys: dir.path().join("keys"),
            transport: Arc::new(NoNetwork),
            docker: String::new(),
            docker_socket: dir.path().join("docker.sock"),
            host: None,
            pause: Duration::ZERO,
            before_restart: Duration::ZERO,
        };
        let app = Router::new()
            .route("/check", get(check))
            .route("/status", get(status))
            .route("/changelog", get(changelog))
            .with_state(Arc::new(Updater::new(environment).unwrap()));
        for (uri, expected) in [
            ("/check?include_registry_sync=1", 200),
            ("/check?include_registry_sync=maybe", 422),
            ("/status", 200),
            ("/changelog?version=1.1.01", 200),
            ("/changelog", 422),
        ] {
            let request = Request::head(uri).body(Body::empty()).unwrap();
            let reply = app.clone().oneshot(request).await.unwrap();
            assert_eq!(reply.status(), expected, "{uri}");
            assert_eq!(reply.headers()["content-type"], "application/json");
            let length = reply.headers().get("content-length");
            assert_eq!(length.is_none(), expected == 200, "{uri}");
        }
        assert!(!dir.path().join("data").exists());
    }
}
