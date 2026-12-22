//! 模块使用平台能力的入口。

mod capabilities;
mod database;
mod events;
mod storage;
mod tasks;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub use capabilities::{Capabilities, CapabilityError};
pub use database::{Database, DatabaseError};
pub use events::Events;
pub use storage::{Lease, StorageClient, StorageError};
pub use tasks::{NewTask, Started, Task, TaskHandle, TaskQuery, TaskState, Tasks};

use crate::client::{ClientError, InternalClient};
use crate::config::Config;
use crate::context::ModuleContext;
use crate::module::ModuleHandle;

/// host 与 storaged 的客户端集合。克隆很便宜，克隆后共用连接、缓存和生命周期信号。
#[derive(Debug, Clone)]
pub struct Platform {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    context: ModuleContext,
    handle: ModuleHandle,
    storage: StorageClient,
    tasks: Tasks,
    events: Events,
    capabilities: Capabilities,
    config: Config,
    reported: Mutex<HashSet<PathBuf>>,
}

impl Platform {
    /// 从进程上下文构造。缺少某个 socket 时，对应客户端的每次调用都返回类型化错误。
    #[must_use]
    pub fn new(context: ModuleContext) -> Self {
        let handle = ModuleHandle::new(context.module_id.clone());
        let host = Host(InternalClient::from_context(&context));
        Self {
            inner: Arc::new(Inner {
                storage: StorageClient::new(&context),
                tasks: Tasks::new(host.clone(), handle.clone()),
                events: Events::new(host.clone(), context.identity(), handle.clone()),
                capabilities: Capabilities::new(host.clone(), context.identity()),
                config: Config::new(host),
                reported: Mutex::default(),
                handle,
                context,
            }),
        }
    }

    /// 进程上下文：数据库、数据目录、媒体根目录等路径。
    #[must_use]
    pub fn context(&self) -> &ModuleContext {
        &self.inner.context
    }

    /// 生命周期句柄；`handle().stopping()` 在开始排空或停机时返回。
    #[must_use]
    pub fn handle(&self) -> &ModuleHandle {
        &self.inner.handle
    }

    /// 数据库写入。
    #[must_use]
    pub fn storage(&self) -> &StorageClient {
        &self.inner.storage
    }

    /// 长任务。
    #[must_use]
    pub fn tasks(&self) -> &Tasks {
        &self.inner.tasks
    }

    /// 事件总线。
    #[must_use]
    pub fn events(&self) -> &Events {
        &self.inner.events
    }

    /// 其他模块提供的能力。
    #[must_use]
    pub fn capabilities(&self) -> &Capabilities {
        &self.inner.capabilities
    }

    /// 清单 `config_keys` 授权范围内的配置。
    #[must_use]
    pub fn config(&self) -> &Config {
        &self.inner.config
    }

    /// 这个路径的问题是不是第一次报告；每次请求都会列目录，日志只记第一次。
    pub(crate) fn first_report(&self, path: &Path) -> bool {
        crate::lock(&self.inner.reported).insert(path.to_owned())
    }
}

/// 可能没有配置的 host 客户端。
#[derive(Debug, Clone)]
pub(crate) struct Host(pub(crate) Option<InternalClient>);

impl Host {
    pub(crate) fn client(&self) -> Result<&InternalClient, ClientError> {
        self.0.as_ref().ok_or(ClientError::NoHostSocket)
    }
}
