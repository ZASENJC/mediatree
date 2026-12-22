//! 恢复接口：接受哪些文件，成功后回答什么。

use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use axum::extract::State;
use axum::response::Response;
use sdk::web::{self, blocking, Failure, JsonObject};
use serde_json::json;

use crate::refusal::Refusal;
use crate::Backup;

/// 要恢复的文件，已确认在数据目录里。
#[derive(Debug)]
pub enum Source {
    Database(PathBuf),
    Archive(PathBuf),
}

/// `POST /api/restore`：恢复数据目录里已有的文件。
pub async fn from_path(
    State(module): State<Arc<Backup>>,
    body: JsonObject,
) -> Result<Response, Failure> {
    let requested = requested_path(&body)?;
    let data = module.paths.data.clone();
    let source = blocking(move || locate(&requested, &data)).await?;
    let message = match source {
        Source::Database(_) => "Database restored successfully",
        Source::Archive(_) => "Full backup restored successfully",
    };
    let orphans = module.restore(source, None).await?;
    Ok(succeeded(message, orphans))
}

/// 恢复成功的响应。`orphan_count` 缺失表示没有统计；不为零时 `notice` 是给用户的说明。
pub fn succeeded(message: &str, orphans: Option<u64>) -> Response {
    let mut body = json!({ "ok": true, "message": message });
    if let Some(orphans) = orphans {
        body["orphan_count"] = json!(orphans);
        if orphans > 0 {
            body["notice"] = json!(format!(
                "备份里有 {orphans} 条标签、观看记录或收藏找不到对应的影片，已原样保留，不影响使用"
            ));
        }
    }
    web::json(&body)
}

fn requested_path(body: &JsonObject) -> Result<String, Failure> {
    use serde_json::Value;
    match body.get("path").map(web::to_json).unwrap_or_default() {
        Value::String(path) if !path.is_empty() => Ok(path),
        Value::Null | Value::String(_) => Err(Failure::text(400, "Backup file path required")),
        _ => Err(Failure::text(400, "Invalid backup file path")),
    }
}

/// Python 的 `_validate_backup_path`：先看后缀，再看真实位置，最后看是否存在。
fn locate(requested: &str, data: &Path) -> Result<Source, Refusal> {
    let refuse = |message: &str| Refusal::new(400, message);
    let path = Path::new(requested);
    let suffix = path.extension().map_or_else(String::new, |suffix| {
        format!(".{}", suffix.to_string_lossy())
    });
    let archive = match suffix.to_lowercase().as_str() {
        ".db" => false,
        ".gz" => true,
        _ => {
            return Err(Refusal::new(
                400,
                format!("Invalid backup file type: {suffix}"),
            ))
        }
    };
    let invalid = |_| refuse("Invalid backup file path");
    let resolved = resolve(path).map_err(invalid)?;
    let data = fs::canonicalize(data).map_err(invalid)?;
    if !resolved.starts_with(data) {
        return Err(refuse("Backup file path is outside data directory"));
    }
    match fs::metadata(&resolved) {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => return Err(refuse("Invalid backup file")),
        Err(_) => return Err(refuse("Backup file not found")),
    }
    Ok(if archive {
        Source::Archive(resolved)
    } else {
        Source::Database(resolved)
    })
}

/// 等同于 Python 的 `Path.resolve()`：跟随链接，末尾若干级可以不存在。
fn resolve(path: &Path) -> io::Result<PathBuf> {
    let mut resolved = PathBuf::new();
    for component in std::path::absolute(path)?.components() {
        match component {
            Component::ParentDir => {
                resolved.pop();
            }
            component => {
                resolved.push(component);
                match fs::canonicalize(&resolved) {
                    Ok(real) => resolved = real,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
            }
        }
    }
    Ok(resolved)
}
