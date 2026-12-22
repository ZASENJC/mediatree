//! 在助手容器里执行的脚本：换上新容器，起不来就换回旧的。
//!
//! 脚本里是真实的环境变量，只能用 [`quote`] 转义后交给 shell，不能写进任何日志。

use super::container::Container;
use super::replay::{compose_file, image};
use crate::redact::quote;

/// 数据目录在助手容器里的位置。
pub const LOG_MOUNT: &str = "/out";
/// 旧容器在换新期间改用的名字后缀。
const PARKED: &str = "_mediatree_prev";
/// 新容器要连续运行这么久才算成功。`docker run -d` 返回 0 只说明它启动过。
const SETTLE_SECONDS: u32 = 15;

/// 把输出写进数据目录，失败时照常往下执行。
///
/// 要先在子 shell 里试：`exec` 是特殊内建命令，重定向失败会让 BusyBox ash 直接退出，换容器就不会发生。
fn redirect_output() -> String {
    let directory = format!("{LOG_MOUNT}/updates");
    let log = format!("{directory}/docker-update.log");
    format!(
        "mkdir -p {directory} 2>/dev/null; \
         if (exec >>{log}) 2>/dev/null; then exec >>{log} 2>&1; fi; "
    )
}

/// 盯住容器 `name`，把结果放进变量 `alive`。
fn watch(name: &str) -> String {
    format!(
        "echo 'new container created; watching it for {SETTLE_SECONDS}s'; \
         alive=0; waited=0; \
         while [ \"$waited\" -lt {SETTLE_SECONDS} ]; do \
         sleep 1; waited=$((waited+1)); \
         state=$(docker inspect -f '{{{{.State.Running}}}}' {name} 2>/dev/null); \
         restarts=$(docker inspect -f '{{{{.RestartCount}}}}' {name} 2>/dev/null); \
         if [ \"$state\" != 'true' ]; then \
         alive=0; echo \"new container stopped after ${{waited}}s (running=$state)\"; break; fi; \
         if [ \"$restarts\" != '0' ]; then \
         alive=0; echo \"new container is restart-looping after ${{waited}}s (restarts=$restarts)\"; break; fi; \
         alive=1; \
         done; "
    )
}

const STARTED: &str = "echo \"[$(date -u '+%Y-%m-%dT%H:%M:%SZ')] starting container swap\"; ";

/// 旧容器先改名停住，新容器站稳后才删除；新容器起不来就改回原名重新启动。
///
/// `had_prev` 保证改名失败时绝不会执行 `docker rm -f`，那会删掉仍在使用的容器。
pub fn swap(container: &Container, run_command: &[String]) -> String {
    let name = quote(&container.name);
    let parked = quote(&format!("{}{PARKED}", container.name));
    let run: Vec<_> = run_command.iter().map(|part| quote(part)).collect();
    let run = run.join(" ");
    let (redirect, watch) = (redirect_output(), watch(&name));
    format!(
        "set -u; {redirect}{STARTED}\
         rollback() {{ if [ \"$had_prev\" = 1 ]; then \
         docker rm -f {name} >/dev/null 2>&1; \
         docker rename {parked} {name} && docker start {name}; \
         echo 'rollback finished'; \
         else echo 'no rollback container; service is down'; fi; }}; \
         docker rm -f {parked} >/dev/null 2>&1; \
         had_prev=0; \
         if docker rename {name} {parked}; then had_prev=1; \
         docker stop {parked} >/dev/null 2>&1; \
         else echo 'rename failed; no rollback container available'; fi; \
         if {run}; then {watch}\
         if [ \"$alive\" = 1 ]; then \
         echo 'new container stayed up; discarding rollback container'; \
         if [ \"$had_prev\" = 1 ]; then docker rm -f {parked} >/dev/null 2>&1; fi; \
         else echo 'new container did not stay up; rolling back'; rollback; fi; \
         else echo 'new container failed to start; rolling back'; rollback; fi"
    )
}

/// Compose 管理的容器：用新镜像的 Compose 文件更新，站不稳就用旧镜像的换回来。
pub fn compose(container: &Container, project: &str, new_image: &str) -> String {
    // 新旧镜像可能共用一个标签，拉取之后旧镜像就没有名字了，先给它一个。
    let old_image = image("rollback");
    let old_id = quote(&container.image);
    let new = quote(&compose_file(container, new_image));
    let old = quote(&compose_file(container, &old_image));
    let project = quote(project);
    let (redirect, watch) = (redirect_output(), watch(&quote(&container.name)));
    let up = |file: &str| format!("docker compose -f {file} --project-name {project} up -d");
    let (up_new, up_old) = (up("/tmp/c.yml"), up("/tmp/previous.yml"));
    format!(
        "set -u; {redirect}{STARTED}\
         docker tag {old_id} {old_image}; \
         printf %s {new} > /tmp/c.yml; printf %s {old} > /tmp/previous.yml; \
         alive=0; \
         if {up_new}; then {watch}else echo 'new container failed to start'; fi; \
         if [ \"$alive\" = 1 ]; then echo 'new container stayed up'; \
         else echo 'rolling back to the previous image'; \
         {up_old} && echo 'rollback finished'; fi"
    )
}
