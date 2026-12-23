use std::io;
use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{header, HeaderName, Method};
use axum::response::{IntoResponse, Response};
use futures_util::{stream, StreamExt as _};
use sdk::web::{Failure, Params};
use tokio_util::io::ReaderStream;

use crate::refusal::Refusal;
use crate::{archive, snapshot, Backup};

pub async fn create(
    State(module): State<Arc<Backup>>,
    method: Method,
    params: Params,
) -> Result<Response, Failure> {
    if !module.paths.database.exists() {
        return Err(Failure::text(404, "Database not found"));
    }
    let is_full = params.string("backup_type", "core") == "full";
    if method == Method::HEAD {
        // 大小要生成快照才知道，所以不给 `Content-Length`；空流的长度未知，axum 也就不会补上 0。
        let body = Body::from_stream(stream::empty::<io::Result<Bytes>>());
        let stamp = snapshot::stamp();
        let headers = if is_full {
            full_headers(&stamp)
        } else {
            core_headers(&format!("{CORE}_{stamp}.db"))
        };
        return Ok((headers, body).into_response());
    }
    if is_full {
        full(&module).await
    } else {
        core(&module).await
    }
}

const CORE: &str = "mediatree_backup";
type Headers = [(HeaderName, String); 2];

fn core_headers(name: &str) -> Headers {
    [
        (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
        (
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{name}\""),
        ),
    ]
}

fn full_headers(stamp: &str) -> Headers {
    [
        (header::CONTENT_TYPE, "application/gzip".to_owned()),
        (
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=mediatree_full_{stamp}.tar.gz"),
        ),
    ]
}

/// 服务器上不留副本：传完或中断时，快照随响应体一起丢弃。
async fn core(module: &Backup) -> Result<Response, Failure> {
    let failed = |error| Refusal::io("备份", &error);
    let snapshot = module.snapshot().await?;
    let file = tokio::fs::File::open(snapshot.path())
        .await
        .map_err(failed)?;
    let length = file.metadata().await.map_err(failed)?.len();
    let headers = core_headers(&format!("{CORE}_{}.db", snapshot::stamp()));
    let length = [(header::CONTENT_LENGTH, length.to_string())];
    let sending = (ReaderStream::new(file), snapshot);
    let body = stream::unfold(sending, |(mut reader, snapshot)| async {
        let chunk = reader.next().await?;
        Some((chunk, (reader, snapshot)))
    });
    Ok((headers, length, Body::from_stream(body)).into_response())
}

async fn full(module: &Backup) -> Result<Response, Failure> {
    // Python 读取封面目录时会顺手创建它，所以归档里总有 `covers/`。
    std::fs::create_dir_all(module.paths.data.join("covers"))
        .map_err(|error| Refusal::io("备份", &error))?;
    let contents = module.full_snapshot().await?;
    let headers = full_headers(&snapshot::stamp());
    let archive = archive::stream(contents);
    Ok((headers, Body::from_stream(archive)).into_response())
}

#[cfg(test)]
mod tests {
    use axum::http::Request;
    use axum::routing::get;
    use axum::Router;
    use sdk::context::ModulePaths;
    use sdk::testkit::TestWorld;
    use tower::ServiceExt as _;

    use super::*;

    // DIFF-097
    #[tokio::test]
    async fn head_answers_without_making_a_backup() {
        let world = TestWorld::new("backup").await;
        let data = world.dir().join("data");
        std::fs::create_dir_all(data.join("backups")).unwrap();
        std::fs::write(data.join("backups/mediatree_backup_1.db"), "kept").unwrap();
        let world = world.with_paths(ModulePaths {
            data_dir: Some(data.clone()),
            ..ModulePaths::default()
        });
        let module = Arc::new(Backup::new(world.platform()).unwrap());
        let head = async |uri: &str| {
            let app = Router::new().route("/api/backup", get(create));
            let request = Request::head(uri).body(Body::empty()).unwrap();
            let app = app.with_state(Arc::clone(&module));
            app.oneshot(request).await.unwrap()
        };
        let missing = head("/api/backup").await;
        assert_eq!(missing.status(), 404);

        std::fs::write(data.join("browser.db"), "").unwrap();
        let before = files(&data);
        for (uri, content_type, start, end) in [
            (
                "/api/backup",
                "application/octet-stream",
                "attachment; filename=\"mediatree_backup_",
                ".db\"",
            ),
            (
                "/api/backup?backup_type=full",
                "application/gzip",
                "attachment; filename=mediatree_full_",
                ".tar.gz",
            ),
        ] {
            let reply = head(uri).await;
            assert_eq!(reply.status(), 200, "{uri}");
            assert_eq!(reply.headers()["content-type"], content_type);
            let disposition = reply.headers()["content-disposition"].to_str().unwrap();
            assert!(disposition.starts_with(start) && disposition.ends_with(end));
            assert!(!reply.headers().contains_key("content-length"), "{uri}");
        }
        assert_eq!(files(&data), before, "nothing was written");
        assert!(world.storaged().commands().is_empty());
    }

    fn files(directory: &std::path::Path) -> Vec<std::path::PathBuf> {
        let entries = std::fs::read_dir(directory).unwrap().flatten();
        let mut found: Vec<_> = entries
            .flat_map(|entry| match entry.path() {
                path if path.is_dir() => [files(&path), vec![path]].concat(),
                path => vec![path],
            })
            .collect();
        found.sort();
        found
    }
}
