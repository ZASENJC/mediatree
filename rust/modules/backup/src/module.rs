use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::DefaultBodyLimit;
use mt_fs::Limits;
use sdk::{Module, ModuleManifest, ModuleRoutes, Platform, Routes};

use crate::admin::Admin;
use crate::archive::Swaps;
use crate::schedule::{self, Schedule};
use crate::staging::Staging;
use crate::{download, files, restore, snapshot, swap, upload};

#[derive(Debug)]
pub struct Backup {
    manifest: ModuleManifest,
    pub(crate) platform: Platform,
    pub(crate) paths: Paths,
    pub(crate) admin: Admin,
    pub(crate) schedule: Schedule,
    pub(crate) limits: Limits,
    pub(crate) tick: Duration,
    pub(crate) patience: Duration,
    pub(crate) turn: Arc<tokio::sync::Mutex<()>>,
    pub(crate) swaps: Swaps,
}

#[derive(Debug, Clone)]
pub(crate) struct Paths {
    pub data: PathBuf,
    pub database: PathBuf,
}

impl Paths {
    pub fn backups(&self) -> PathBuf {
        self.data.join("backups")
    }

    /// 正式库连同 `-wal` 的大小。
    pub fn database_bytes(&self) -> u64 {
        let mut wal = self.database.clone().into_os_string();
        wal.push("-wal");
        [&self.database, &PathBuf::from(wal)]
            .into_iter()
            .filter_map(|path| std::fs::metadata(path).ok())
            .map(|metadata| metadata.len())
            .sum()
    }
}

impl Backup {
    pub fn new(platform: Platform) -> Result<Self, String> {
        let manifest = ModuleManifest::from_json(include_str!("../module.json"))
            .map_err(|error| error.to_string())?;
        let configured = platform.context();
        let data = configured
            .data_dir
            .clone()
            .ok_or("MT_DATA_DIR is not set")?;
        let paths = Paths {
            database: configured
                .db_path
                .clone()
                .unwrap_or_else(|| data.join("browser.db")),
            data,
        };
        Ok(Self {
            admin: Admin::new(platform.context()),
            schedule: Schedule::load(paths.clone()),
            manifest,
            platform,
            paths,
            limits: Limits::default(),
            tick: schedule::TICK,
            patience: swap::PATIENCE,
            turn: Arc::default(),
            swaps: Swaps::default(),
        })
    }

    /// 改变解包上限。
    #[must_use]
    pub fn with_limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    /// 改变检查自动备份是否到时间的间隔。
    #[must_use]
    pub fn with_tick(mut self, tick: Duration) -> Self {
        self.tick = tick;
        self
    }

    /// 改变请求最多等多久：等另一个备份或恢复，或等中断的恢复了结。
    #[must_use]
    pub fn with_patience(mut self, patience: Duration) -> Self {
        self.patience = patience;
        self
    }
}

impl Module for Backup {
    fn manifest(&self) -> &ModuleManifest {
        &self.manifest
    }

    fn routes(self: Arc<Self>) -> ModuleRoutes {
        Routes::new(&self.manifest, Arc::clone(&self))
            .add("backup.create", download::create)
            .add("backup.restore", restore::from_path)
            .add_with("backup.restore_upload", upload::restore, |route| {
                route.layer(DefaultBodyLimit::disable())
            })
            .add("backup.schedule.get", schedule::get)
            .add("backup.schedule.save", schedule::save)
            .add("backup.files.list", files::list)
            .add("backup.files.create", files::create)
            .add("backup.files.delete", files::delete)
            .add("backup.files.restore", files::restore)
            .finish()
    }

    fn start(self: Arc<Self>) {
        snapshot::remove_partial(&self.paths.backups(), snapshot::PARTIAL_PREFIX, None);
        let leftovers = Staging::leftovers(&self.paths.data);
        // 开始服务之前占住，新的备份和恢复要等上次的恢复了结。
        if let (false, Ok(turn)) = (
            leftovers.is_empty(),
            Arc::clone(&self.turn).try_lock_owned(),
        ) {
            tokio::spawn(Arc::clone(&self).resume(turn, leftovers));
        }
        let module = Arc::clone(&self);
        self.platform
            .tasks()
            .adopt_interrupted(files::TASK, move |task, before| {
                Arc::clone(&module).run_backup(task, before.trigger == "schedule")
            });
        tokio::spawn(self.follow_schedule());
    }
}
