//! 自动备份的设置与计时。设置存在 `data/backups/schedule.json`。

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use axum::extract::State;
use axum::response::Response;
use mt_fs::Root;
use sdk::web::{self, blocking, Failure, JsonObject};
use sdk::TaskHandle;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::files::{milliseconds, prune, AUTOMATIC, MANUAL};
use crate::module::Paths;
use crate::refusal::Refusal;
use crate::{snapshot, Backup};

const FILE: &str = "schedule.json";
const HOUR: u64 = 60 * 60 * 1000;
/// 按墙上时间检查，休眠或改系统时间后也能按时执行。
pub const TICK: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Settings {
    enabled: bool,
    interval_hours: u64,
    keep: u64,
    /// 上次成功的自动备份，毫秒时间戳。
    last_run: Option<u64>,
    /// 上次开始自动备份的时间，不论成败。
    last_attempt: Option<u64>,
    last_error: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            interval_hours: 24,
            keep: 7,
            last_run: None,
            last_attempt: None,
            last_error: None,
        }
    }
}

impl Settings {
    /// 下次自动备份的时间。从未备份过就是现在；上次没成功时一小时后再试。
    fn next_run(&self, now: u64) -> Option<u64> {
        if !self.enabled {
            return None;
        }
        let interval = self.interval_hours * HOUR;
        // 系统时间往回调过时，记录的时间会在未来。
        let after = |time: Option<u64>, wait: u64| time.map_or(now, |time| time.min(now) + wait);
        let due = after(self.last_run, interval);
        if self.last_attempt > self.last_run {
            return Some(due.max(after(self.last_attempt, interval.min(HOUR))));
        }
        Some(due)
    }
}

#[derive(Debug)]
pub struct Schedule {
    settings: Mutex<Settings>,
    paths: Paths,
}

impl Schedule {
    pub fn load(paths: Paths) -> Self {
        let settings = match std::fs::read(paths.backups().join(FILE)) {
            Err(_) => Settings::default(),
            Ok(text) => serde_json::from_slice(&text).unwrap_or_else(|error| {
                tracing::error!(%error, "the backup schedule is unreadable");
                Settings {
                    last_error: Some("自动备份设置已损坏，请重新开启".to_owned()),
                    ..Settings::default()
                }
            }),
        };
        Self {
            settings: Mutex::new(settings),
            paths,
        }
    }

    fn current(&self) -> Settings {
        sdk::lock(&self.settings).clone()
    }

    /// 记录执行结果。写不进磁盘时也在内存里生效，否则磁盘满时会不停重试。
    fn note(&self, change: impl FnOnce(&mut Settings)) -> std::io::Result<()> {
        let mut settings = sdk::lock(&self.settings);
        change(&mut settings);
        write(&self.paths, &settings)
    }

    /// 写盘成功后才生效。
    fn update(&self, change: impl FnOnce(&mut Settings)) -> std::io::Result<Settings> {
        let mut settings = sdk::lock(&self.settings);
        let mut next = settings.clone();
        change(&mut next);
        write(&self.paths, &next)?;
        settings.clone_from(&next);
        Ok(next)
    }
}

fn write(paths: &Paths, settings: &Settings) -> std::io::Result<()> {
    std::fs::create_dir_all(paths.backups())?;
    let file = Root::new(paths.backups())
        .and_then(|root| root.resolve_for_create(FILE))
        .map_err(std::io::Error::other)?;
    mt_fs::write_atomic(&file, &serde_json::to_vec_pretty(settings)?)
}

fn now() -> u64 {
    milliseconds(SystemTime::now())
}

fn answer(settings: &Settings) -> Response {
    web::json(&json!({
        "enabled": settings.enabled,
        "interval_hours": settings.interval_hours,
        "keep": settings.keep,
        "last_run": settings.last_run,
        "last_error": settings.last_error,
        "next_run": settings.next_run(now()),
    }))
}

pub async fn get(State(module): State<Arc<Backup>>) -> Response {
    answer(&module.schedule.current())
}

/// 没给出的字段保持不变。
pub async fn save(
    State(module): State<Arc<Backup>>,
    body: JsonObject,
) -> Result<Response, Failure> {
    let field = |name| body.get(name).map(web::to_json);
    let enabled = match field("enabled") {
        None => None,
        Some(Value::Bool(enabled)) => Some(enabled),
        Some(_) => return Err(Failure::text(400, "enabled 必须是 true 或 false")),
    };
    let interval_hours = whole(field("interval_hours"), 24 * 365, "备份间隔（小时）")?;
    let keep = whole(field("keep"), 1000, "保留份数")?;
    let settings = blocking(move || {
        module.schedule.update(|settings| {
            settings.enabled = enabled.unwrap_or(settings.enabled);
            settings.interval_hours = interval_hours.unwrap_or(settings.interval_hours);
            settings.keep = keep.unwrap_or(settings.keep);
        })
    })
    .await
    .map_err(|error| Refusal::io("保存设置", &error))?;
    Ok(answer(&settings))
}

fn whole(value: Option<Value>, maximum: u64, label: &str) -> Result<Option<u64>, Refusal> {
    let Some(value) = value else { return Ok(None) };
    match value.as_u64() {
        Some(number) if (1..=maximum).contains(&number) => Ok(Some(number)),
        _ => Err(Refusal::new(
            400,
            format!("{label}必须是 1 到 {maximum} 之间的整数"),
        )),
    }
}

impl Backup {
    /// 到时间就开始自动备份，直到进程收尾。
    pub(crate) async fn follow_schedule(self: Arc<Self>) {
        loop {
            tokio::select! {
                () = self.platform.handle().stopping() => return,
                () = tokio::time::sleep(self.tick) => {}
            }
            let now = now();
            let due = self.schedule.current().next_run(now);
            if due.is_some_and(|due| due <= now) {
                if let Err(error) = self.start_backup("schedule").await {
                    tracing::warn!(%error, "cannot start the scheduled backup yet");
                }
            }
        }
    }

    pub(crate) async fn run_backup(self: Arc<Self>, task: TaskHandle, automatic: bool) {
        task.run(|_| async move {
            if automatic {
                // 先记下来：这次若被取消，不会马上又开始。
                self.record(|settings| settings.last_attempt = Some(now()))
                    .await;
            }
            let result = self.save_backup(automatic).await;
            if automatic {
                let error = result.as_ref().err().map(ToString::to_string);
                self.record(|settings| {
                    if error.is_none() {
                        settings.last_run = Some(now());
                    }
                    settings.last_error = error;
                })
                .await;
            }
            result
        })
        .await;
    }

    async fn record(self: &Arc<Self>, change: impl FnOnce(&mut Settings) + Send + 'static) {
        let module = Arc::clone(self);
        if let Err(error) = blocking(move || module.schedule.note(change)).await {
            tracing::error!(%error, "cannot save the backup schedule");
        }
    }

    async fn save_backup(&self, automatic: bool) -> Result<Value, Refusal> {
        let snapshot = self.snapshot().await?;
        if !snapshot.healthy {
            return Err(Refusal::new(
                500,
                "数据库完整性检查未通过，没有生成备份，已有备份都已保留",
            ));
        }
        let stem = if automatic { AUTOMATIC } else { MANUAL };
        let path = blocking(move || snapshot.publish(stem, &snapshot::stamp()))
            .await
            .map_err(|error| Refusal::io("备份", &error))?;
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned());
        if automatic {
            let backups = self.paths.backups();
            let keep = usize::try_from(self.schedule.current().keep).unwrap_or(usize::MAX);
            if let Err(error) = blocking(move || prune(&backups, keep)).await {
                tracing::warn!(%error, "cannot remove old automatic backups");
            }
        }
        Ok(json!({ "name": name, "size": file_size(&path) }))
    }
}

fn file_size(path: &Path) -> u64 {
    std::fs::metadata(path).map_or(0, |metadata| metadata.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000_000;

    fn settings(last_run: Option<u64>, last_attempt: Option<u64>) -> Settings {
        Settings {
            enabled: true,
            last_run,
            last_attempt,
            ..Settings::default()
        }
    }

    #[test]
    fn the_next_run_follows_the_last_success() {
        assert_eq!(Settings::default().next_run(NOW), None);
        assert_eq!(settings(None, None).next_run(NOW), Some(NOW));
        let yesterday = NOW - 23 * HOUR;
        let next = settings(Some(yesterday), Some(yesterday - 5)).next_run(NOW);
        assert_eq!(next, Some(NOW + HOUR));
    }

    #[test]
    fn a_failed_attempt_is_retried_after_an_hour() {
        assert_eq!(settings(None, Some(NOW)).next_run(NOW), Some(NOW + HOUR));
        let overdue = settings(Some(NOW - 48 * HOUR), Some(NOW - 2 * HOUR));
        assert!(overdue.next_run(NOW).unwrap() <= NOW);
    }

    #[test]
    fn a_clock_set_back_does_not_stop_backups() {
        let future = settings(Some(NOW + 1000 * HOUR), None);
        assert_eq!(future.next_run(NOW), Some(NOW + 24 * HOUR));
    }
}
