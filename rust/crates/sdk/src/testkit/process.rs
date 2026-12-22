use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::Duration;

use axum::body::Body;
use axum::http::{HeaderValue, Request};

use super::{Reply, PATIENCE};
use crate::client::InternalClient;
use crate::context::ModuleContext;
use crate::headers::AUTH_HEADER;

/// 作为独立进程运行的模块。丢弃时 `kill -9`。
#[derive(Debug)]
pub struct ModuleProcess {
    child: Child,
    client: InternalClient,
    log: PathBuf,
}

impl ModuleProcess {
    pub(super) fn start(
        program: &Path,
        args: &[String],
        env: &BTreeMap<String, OsString>,
        context: &ModuleContext,
        log: PathBuf,
    ) -> Self {
        let output = std::fs::File::create(&log).expect("create the log file");
        let child = Command::new(program)
            .args(args)
            .env_clear()
            .envs(env)
            .stdin(Stdio::null())
            .stdout(output.try_clone().expect("share the log file"))
            .stderr(output)
            .spawn()
            .unwrap_or_else(|error| panic!("cannot start {}: {error}", program.display()));
        let socket = context.socket_path().expect("the context names a socket");
        Self {
            child,
            client: InternalClient::new(socket, context.internal_token.clone()),
            log,
        }
    }

    /// 进程号。
    #[must_use]
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// 直连模块 socket 的客户端，用于流式响应和自定义请求头。
    #[must_use]
    pub fn client(&self) -> &InternalClient {
        &self.client
    }

    /// 等 `/internal/ready` 返回 200；10 秒内没有就绪或进程先退出时 panic，并附上日志。
    pub async fn wait_ready(&mut self) {
        let deadline = tokio::time::Instant::now() + PATIENCE;
        while self.client.get_raw("/internal/ready").await.is_err() {
            if let Some(status) = self.child.try_wait().expect("poll the module") {
                panic!("the module exited early ({status}):\n{}", self.logs());
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the module never became ready:\n{}",
                self.logs()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// 经 socket 发送请求；`X-MT-Auth` 缺省为 `app`。
    pub async fn send(&self, mut request: Request<Body>) -> Reply {
        request
            .headers_mut()
            .entry(AUTH_HEADER)
            .or_insert(HeaderValue::from_static("app"));
        let response = self.client.send(request).await;
        Reply::read(response.unwrap_or_else(|error| panic!("{error}\n{}", self.logs()))).await
    }

    /// `GET`，鉴权级别为 `app`。
    pub async fn get(&self, uri: &str) -> Reply {
        self.send(
            Request::get(uri)
                .body(Body::empty())
                .expect("a valid request"),
        )
        .await
    }

    /// `kill -9`，返回时进程已经结束。
    pub fn kill(&mut self) {
        self.child.kill().expect("kill the module");
        self.child.wait().expect("reap the module");
    }

    /// 发 SIGTERM 并等进程退出；超过 10 秒 panic。
    pub async fn terminate(&mut self) -> ExitStatus {
        let pid = rustix::process::Pid::from_child(&self.child);
        rustix::process::kill_process(pid, rustix::process::Signal::TERM)
            .expect("signal the module");
        self.wait_exit().await
    }

    /// 等进程自己退出；超过 10 秒 panic。
    pub async fn wait_exit(&mut self) -> ExitStatus {
        let deadline = tokio::time::Instant::now() + PATIENCE;
        loop {
            if let Some(status) = self.child.try_wait().expect("poll the module") {
                return status;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the module did not exit:\n{}",
                self.logs()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// 到目前为止的标准输出与标准错误。
    #[must_use]
    pub fn logs(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }
}

impl Drop for ModuleProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
