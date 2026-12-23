use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use mt_store::queries::QueryError;
use mt_store::readonly::{is_damaged, open_readonly, OpenError, ReadGrant, ReadOnlyStore};
use tokio::sync::Semaphore;

use crate::context::ModuleContext;
use crate::ModuleManifest;

const MAX_CONNECTIONS: usize = 4;

/// 数据库的只读连接池，只能读清单 `storage.read` 授权的表和列。
#[derive(Debug, Clone)]
pub struct Database {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    path: PathBuf,
    grant: ReadGrant,
    permits: Semaphore,
    idle: Mutex<Idle>,
}

#[derive(Debug, Default)]
struct Idle {
    file: Option<(u64, u64)>,
    stores: Vec<ReadOnlyStore>,
}

/// 查询失败的原因。用 `?` 转成 [`crate::web::Failure`] 时记日志并返回 500，与 Python 相同。
#[derive(Debug)]
pub enum DatabaseError {
    /// 打不开数据库。
    Open(OpenError),
    /// 查询出错，或读取了清单没有授权的列。
    Query(QueryError),
}

impl DatabaseError {
    /// 数据库文件已损坏，只有恢复备份才能解决。
    #[must_use]
    pub fn is_damaged(&self) -> bool {
        match self {
            DatabaseError::Open(OpenError::Sqlite(error))
            | DatabaseError::Query(QueryError::Sqlite(error)) => is_damaged(error),
            _ => false,
        }
    }
}

impl std::fmt::Display for DatabaseError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DatabaseError::Open(error) => error.fmt(formatter),
            DatabaseError::Query(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for DatabaseError {}

impl Database {
    /// 打开 `MT_DB_PATH` 并立即验证能读。
    pub fn open(context: &ModuleContext, manifest: &ModuleManifest) -> Result<Self, OpenError> {
        let path = context.db_path.clone().ok_or_else(|| OpenError::Missing {
            path: "$MT_DB_PATH".to_owned(),
        })?;
        let tables = manifest
            .read_grant()
            .map(|(table, columns)| (table, columns.to_vec()));
        let database = Self {
            inner: Arc::new(Inner {
                path,
                grant: ReadGrant::new(tables),
                permits: Semaphore::new(MAX_CONNECTIONS),
                idle: Mutex::default(),
            }),
        };
        let store = database.inner.take()?;
        database.inner.put_back(store);
        Ok(database)
    }

    /// 在阻塞线程池里执行 `query`，最多 4 个并发，其余排队。
    pub async fn read<T: Send + 'static>(
        &self,
        query: impl FnOnce(&ReadOnlyStore) -> Result<T, QueryError> + Send + 'static,
    ) -> Result<T, DatabaseError> {
        // 信号量从不关闭。
        let _permit = self.inner.permits.acquire().await;
        let inner = Arc::clone(&self.inner);
        crate::web::blocking(move || {
            let (file, store) = inner.take().map_err(DatabaseError::Open)?;
            let result = query(&store).map_err(DatabaseError::Query);
            inner.put_back((file, store));
            result
        })
        .await
    }
}

type Connected = (Option<(u64, u64)>, ReadOnlyStore);

impl Inner {
    fn take(&self) -> Result<Connected, OpenError> {
        // 恢复备份会换掉数据库文件，旧连接还指着旧文件。
        let file = identity(&self.path);
        {
            let mut idle = crate::lock(&self.idle);
            if idle.file != file {
                idle.stores.clear();
                idle.file = file;
            }
            if let Some(store) = idle.stores.pop() {
                return Ok((file, store));
            }
        }
        Ok((file, open_readonly(&self.path, self.grant.clone())?))
    }

    fn put_back(&self, (file, store): Connected) {
        let mut idle = crate::lock(&self.idle);
        if idle.file == file {
            idle.stores.push(store);
        }
    }
}

fn identity(path: &Path) -> Option<(u64, u64)> {
    let metadata = std::fs::metadata(path).ok()?;
    Some((metadata.dev(), metadata.ino()))
}
