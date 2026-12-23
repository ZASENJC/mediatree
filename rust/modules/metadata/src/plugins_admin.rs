//! 设置页的刮削器管理：列表、上传安装、启停和删除。
//!
//! 数据库记着用户的选择，host 负责运行上传的插件。内置刮削器停用后只是不再被选用，进程照常运行，
//! 因为 TMDB 的只读接口还要用它。

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::multipart::{MultipartError, MultipartRejection};
use axum::extract::{Multipart, Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use mt_store::queries::metadata::{scraper_plugins, ScraperPlugin};
use sdk::web::{self, Failure};
use sdk::{CommandName, StorageError};
use serde::Serialize;
use serde_json::{json, Value};
use storage_api::args::{
    PluginDelete, PluginRecordError, PluginSetEnabled, PluginSyncBuiltin, PluginUpsert,
};

use crate::builtin::{self, BUILTINS};
use crate::manual::refused;
use crate::module::Metadata;
use crate::package::{self, Staged};
use crate::plugin_host::HostError;
use crate::scrapers::is_legacy;

/// 插件包的上限，加上表单自己的分隔和头部。
pub const MAX_UPLOAD: usize = package::MAX_ARCHIVE + 64 * 1024;
const MIGRATE: &str = "需要迁移到 Wasm 插件：旧的 Python 插件不能直接使用，原来的文件没有删除，\
                       请向插件作者索取新版本";
/// 启动时 host 或 storaged 可能还没有就绪。
const SETTLE_RETRIES: [u64; 4] = [2, 5, 15, 60];

/// 接口里的一行。旧的 Python 插件总是停用的（DIFF-014）。
fn public_row(row: &ScraperPlugin) -> Value {
    let types = serde_json::from_str(&row.supported_media_types).unwrap_or_default();
    let label = Some(&row.label).filter(|label| !label.is_empty());
    let legacy = is_legacy(row);
    json!({
        "name": row.name,
        "version": row.version,
        "label": label.unwrap_or(&row.name),
        "description": row.description,
        "supported_media_types": package::media_types(&types),
        "enabled": row.enabled && !legacy,
        "builtin": row.builtin,
        "installed_at": row.installed_at,
        "updated_at": row.updated_at,
        "error": if legacy { MIGRATE } else { &row.error },
    })
}

fn not_found() -> Failure {
    Failure::text(404, "Plugin not found")
}

/// host 应当运行这个上传的插件。
fn should_run(row: &ScraperPlugin) -> bool {
    row.enabled && !row.builtin && !is_legacy(row)
}

impl Metadata {
    /// 全部插件行，包括隐藏的内置刮削器。先补上缺少或过时的内置行。
    async fn plugin_rows(&self) -> Result<Vec<ScraperPlugin>, Failure> {
        let read = || {
            self.database
                .read(|store| scraper_plugins(store.connection()))
        };
        let rows = read().await?;
        if !self.builtin_enabled() || builtin::is_current(&rows) {
            return Ok(rows);
        }
        let manifests = BUILTINS.iter().map(builtin::Builtin::manifest).collect();
        let args = PluginSyncBuiltin { manifests };
        self.write_plugin(CommandName::MetadataPluginsSyncBuiltin, args)
            .await?;
        Ok(read().await?)
    }

    async fn plugin_row(&self, name: &str) -> Result<ScraperPlugin, Failure> {
        let rows = self.plugin_rows().await?;
        let row = rows
            .into_iter()
            .find(|row| row.name == name && !row.deleted);
        row.ok_or_else(not_found)
    }

    async fn write_plugin(
        &self,
        command: CommandName,
        args: impl Serialize,
    ) -> Result<(), StorageError> {
        let storage = self.platform.storage();
        storage.command(command.as_str(), args).await.map(drop)
    }

    async fn set_enabled(&self, name: &str, enabled: bool) -> Result<(), Failure> {
        let name = name.to_owned();
        let args = PluginSetEnabled { name, enabled };
        let written = self.write_plugin(CommandName::MetadataPluginsSetEnabled, args);
        written.await.map_err(plugin_failure)
    }

    /// 在插件列表里写明为什么没有运行。host 自己的故障不算插件的错。
    async fn record_error(&self, name: &str, error: &HostError) {
        if matches!(error, HostError::Unavailable) {
            return;
        }
        let args = PluginRecordError {
            name: name.to_owned(),
            error: reason(error).to_owned(),
        };
        let written = self.write_plugin(CommandName::MetadataPluginsRecordError, args);
        if let Err(error) = written.await {
            tracing::warn!(%error, plugin = name, "a plugin error could not be recorded");
        }
    }

    fn plugins_directory(&self) -> Result<PathBuf, Failure> {
        let data = self.platform.context().data_dir.as_ref();
        let data = data.ok_or_else(Failure::internal)?;
        Ok(data.join("plugins"))
    }

    /// 给设置页的行。上传的插件带上要访问的网站，用户启用前能看到。
    async fn public_rows(&self, rows: Vec<ScraperPlugin>) -> Result<Vec<Value>, Failure> {
        let plugins = self.plugins_directory()?;
        let rows = web::blocking(move || {
            let rows = rows.iter().map(|row| {
                let mut answer = public_row(row);
                if !row.builtin && !is_legacy(row) {
                    if let Some(hosts) = package::net_hosts(&plugins, &row.name, &row.version) {
                        answer["net_hosts"] = json!(hosts);
                    }
                }
                answer
            });
            rows.collect()
        });
        Ok(rows.await)
    }

    /// 改了插件之后的响应。
    async fn plugin_answer(&self, name: &str) -> Result<Response, Failure> {
        let row = self.plugin_row(name).await?;
        let row = self.public_rows(vec![row]).await?.pop();
        Ok(web::json(&json!({ "ok": true, "plugin": row })))
    }

    async fn install_plugin(self: Arc<Self>, staged: Staged) -> Result<Response, Failure> {
        let _turn = self.plugin_changes.lock().await;
        let manifest = staged.manifest.clone();
        let (name, version) = (manifest.name.clone(), manifest.version.clone());
        let previous = self.plugin_rows().await?;
        let previous = previous.into_iter().find(|row| row.name == name);
        let previous = previous
            .filter(|row| !is_legacy(row))
            .map(|row| row.version);
        // host 试运行通过才换入，并让插件停着：新的内容要由用户自己启用，更新也一样。
        let installed = self.plugin_host.install(&name, &staged.name()).await;
        // 暂存目录没了，迟到的安装也就做不成。
        drop(staged);
        if let Err(error) = installed {
            if matches!(error, HostError::Unavailable) {
                self.withdraw(&name, previous).await;
            }
            return Err(host_failure(&error, ""));
        }

        let plugins = self.plugins_directory()?;
        let args = PluginUpsert {
            manifest,
            installed_path: plugins.join(&name).join(&version).display().to_string(),
            enabled: false,
            error: String::new(),
        };
        let written = self.write_plugin(CommandName::MetadataPluginsUpsert, args);
        if let Err(error) = written.await {
            self.withdraw(&name, previous).await;
            return Err(error.into());
        }
        self.remove_files(&name, Some(version.clone())).await;
        tracing::info!(name, version, "a scraper plugin was installed");
        self.plugin_answer(&name).await
    }

    /// 撤下没有装成的版本，再让 host 回到数据库里记着的样子。`previous` 是原来的版本。
    /// 新旧版本号相同时，旧文件已经被换掉，只能留着新的。
    async fn withdraw(self: &Arc<Self>, name: &str, previous: Option<String>) {
        self.remove_files(name, previous).await;
        tokio::spawn(Arc::clone(self).settle_plugins());
    }

    async fn remove_files(&self, name: &str, keep: Option<String>) {
        let Ok(plugins) = self.plugins_directory() else {
            return;
        };
        let removed = {
            let name = name.to_owned();
            web::blocking(move || package::remove(&plugins, &name, keep.as_deref())).await
        };
        if let Err(error) = removed {
            tracing::warn!(%error, name, "plugin files could not be removed");
        }
    }

    async fn enable_plugin(&self, name: &str) -> Result<Response, Failure> {
        let _turn = self.plugin_changes.lock().await;
        let row = self.plugin_row(name).await?;
        if is_legacy(&row) {
            return Err(refused(MIGRATE));
        }
        if !row.builtin {
            if let Err(error) = self.plugin_host.enable(name, &row.version).await {
                if !row.enabled {
                    let _ = self.plugin_host.disable(name).await;
                }
                self.record_error(name, &error).await;
                return Err(host_failure(&error, "Plugin load failed: "));
            }
        }
        if let Err(error) = self.set_enabled(name, true).await {
            if !row.builtin && !row.enabled {
                let _ = self.plugin_host.disable(name).await;
            }
            return Err(error);
        }
        self.plugin_answer(name).await
    }

    async fn disable_plugin(&self, name: &str) -> Result<Response, Failure> {
        let _turn = self.plugin_changes.lock().await;
        let row = self.plugin_row(name).await?;
        self.set_enabled(name, false).await?;
        if !row.builtin && !is_legacy(&row) {
            if let Err(error) = self.plugin_host.disable(name).await {
                // 已经不会再被选用，进程多留一会儿没有影响。
                tracing::warn!(
                    reason = error.reason(),
                    name,
                    "a disabled plugin keeps running"
                );
            }
        }
        self.plugin_answer(name).await
    }

    async fn delete_plugin(&self, name: &str) -> Result<Response, Failure> {
        let _turn = self.plugin_changes.lock().await;
        let row = self.plugin_row(name).await?;
        let args = PluginDelete {
            name: name.to_owned(),
        };
        let deleted = self.write_plugin(CommandName::MetadataPluginsDelete, args);
        deleted.await.map_err(plugin_failure)?;
        if !row.builtin && !is_legacy(&row) {
            let stopped = self.plugin_host.disable(name).await;
            self.remove_files(name, None).await;
            let forgotten = self.plugin_host.refresh(name).await;
            if let Err(error) = stopped.and(forgotten) {
                tracing::warn!(
                    reason = error.reason(),
                    name,
                    "a deleted plugin keeps running"
                );
            }
        }
        Ok(web::json(&json!({ "ok": true })))
    }

    /// 让 host 运行的插件与数据库一致：两边各记各的，恢复备份或中途断电后会不一样。
    pub(crate) async fn settle_plugins(self: Arc<Self>) {
        let mut waits = SETTLE_RETRIES.into_iter();
        while let Err(reason) = self.settle_once().await {
            let Some(wait) = waits.next() else {
                tracing::warn!(reason, "the plugins were not compared with the database");
                return;
            };
            tokio::time::sleep(Duration::from_secs(wait)).await;
        }
    }

    async fn settle_once(&self) -> Result<(), String> {
        let _turn = self.plugin_changes.lock().await;
        let rows = self
            .database
            .read(|store| scraper_plugins(store.connection()));
        let rows = rows.await.map_err(|error| error.to_string())?;
        let running = self
            .plugin_host
            .list()
            .await
            .map_err(|error| error.reason().to_owned())?;
        let is_running = |name: &str, version: &str| {
            let mut enabled = running.iter().filter(|plugin| plugin.enabled);
            enabled.any(|plugin| plugin.name == name && plugin.version == version)
        };
        let wanted: Vec<_> = rows.iter().filter(|row| should_run(row)).collect();
        for plugin in running.iter().filter(|p| p.enabled && !p.builtin) {
            if !wanted.iter().any(|row| row.name == plugin.name) {
                let stopped = self.plugin_host.disable(&plugin.name).await;
                stopped.map_err(|error| error.reason().to_owned())?;
            }
        }
        for row in wanted {
            if is_running(&row.name, &row.version) {
                continue;
            }
            match self.plugin_host.enable(&row.name, &row.version).await {
                Err(HostError::Unavailable) => {
                    return Err(HostError::Unavailable.reason().to_owned())
                }
                Err(error) => self.record_error(&row.name, &error).await,
                Ok(()) => {}
            }
        }
        Ok(())
    }
}

/// 用户能照着做的原因。
fn reason(error: &HostError) -> &str {
    match error {
        HostError::NotFound(_) => "插件文件不存在，请重新上传",
        error => error.reason(),
    }
}

fn host_failure(error: &HostError, context: &str) -> Failure {
    match error {
        HostError::Unavailable => Failure::text(503, error.reason()),
        error => refused(format!("{context}{}", reason(error))),
    }
}

/// storaged 对插件命令的拒绝有两种是给用户看的。
fn plugin_failure(error: StorageError) -> Failure {
    match error.code() {
        "not_found" => not_found(),
        "conflict" => Failure::text(409, "Plugin is used by a library"),
        _ => error.into(),
    }
}

/// 在独立任务里做完，浏览器断开也不会停在一半。
async fn complete<F>(work: F) -> Result<Response, Failure>
where
    F: Future<Output = Result<Response, Failure>> + Send + 'static,
{
    tokio::spawn(work).await.unwrap_or_else(|error| {
        tracing::error!(%error, "a plugin operation crashed");
        Err(Failure::internal())
    })
}

pub async fn scrapers(State(module): State<Arc<Metadata>>) -> Result<Response, Failure> {
    let read = module.read(|store, _| scraper_plugins(store.connection()));
    let (available, rows) = read.await?;
    let builtins = BUILTINS.iter().filter(|b| available.has_builtin(b.name));
    let builtins = builtins.map(|builtin| {
        json!({
            "name": builtin.name,
            "label": builtin.label,
            "description": builtin.description,
            "supported_media_types": builtin.sorted_media_types(),
            "requires_api_key": builtin.requires_api_key,
            "enabled": builtin.name != crate::scrapers::NONE,
            "builtin": true,
        })
    });
    let plugins = rows.iter().filter(|row| available.has_plugin(&row.name));
    let plugins = plugins.map(|row| {
        let row = public_row(row);
        json!({
            "name": row["name"],
            "label": row["label"],
            "description": row["description"],
            "supported_media_types": row["supported_media_types"],
            "requires_api_key": false,
            "enabled": true,
            "builtin": false,
        })
    });
    let items: Vec<_> = builtins.chain(plugins).collect();
    Ok(web::json(&json!({ "items": items })))
}

pub async fn list(State(module): State<Arc<Metadata>>) -> Result<Response, Failure> {
    let mut rows = module.plugin_rows().await?;
    rows.retain(|row| !row.deleted);
    let items = module.public_rows(rows).await?;
    Ok(web::json(&json!({ "items": items })))
}

pub async fn install(
    State(module): State<Arc<Metadata>>,
    form: Result<Multipart, MultipartRejection>,
) -> Result<Response, Failure> {
    let mut form = form.map_err(|_| missing_file())?;
    let field = loop {
        let field = form.next_field().await.map_err(bad_form)?;
        let field = field.ok_or_else(missing_file)?;
        if field.name() == Some("file") && field.file_name().is_some() {
            break field;
        }
    };
    let file_name = field.file_name().unwrap_or_default().to_owned();
    let content = field.bytes().await.map_err(bad_form)?;
    let plugins = module.plugins_directory()?;
    complete(async move {
        let unpack = move || package::unpack(&plugins, &file_name, &content);
        let staged = web::blocking(unpack).await?;
        module.install_plugin(staged).await
    })
    .await
}

pub async fn enable(
    State(module): State<Arc<Metadata>>,
    Path(name): Path<String>,
) -> Result<Response, Failure> {
    complete(async move { module.enable_plugin(&name).await }).await
}

pub async fn disable(
    State(module): State<Arc<Metadata>>,
    Path(name): Path<String>,
) -> Result<Response, Failure> {
    complete(async move { module.disable_plugin(&name).await }).await
}

pub async fn delete(
    State(module): State<Arc<Metadata>>,
    Path(name): Path<String>,
) -> Result<Response, Failure> {
    complete(async move { module.delete_plugin(&name).await }).await
}

/// FastAPI 对缺少必填字段 `file` 的答复。
fn missing_file() -> Failure {
    let mut failure = Failure::missing_body();
    if let Failure::Validation(errors) = &mut failure {
        errors[0].loc.push("file".to_owned());
    }
    failure
}

fn bad_form(error: MultipartError) -> Failure {
    if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
        return package::too_large();
    }
    tracing::debug!(%error, "an uploaded form is incomplete");
    refused("Invalid multipart data.")
}
