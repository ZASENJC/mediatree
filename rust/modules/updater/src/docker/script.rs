//! 在助手容器里执行的脚本：换上新容器，不能用就换回旧的。
//!
//! 脚本开头是给变量赋值，值都用 [`quote`] 转义；其中有真实的环境变量，不能写进任何日志。

use super::container::Container;
use super::replay::{compose_file, image};
use crate::redact::quote;

/// 数据目录在助手容器里的位置。
pub const LOG_MOUNT: &str = "/out";
/// 旧容器在换新期间改用的名字后缀。
const PARKED: &str = "_mediatree_prev";
/// 新容器要连续正常这么久才算成功。
const SETTLE_SECONDS: u32 = 15;
/// 最多等新容器这么久，与 host 给新版本的时间相同：慢机器上打开很大的库要几分钟。
/// 再长的话，换不回旧容器的这段时间里用户什么也用不了。
const PATIENCE_SECONDS: u32 = 5 * 60;

const HELPER: &str = include_str!("helper.sh");
const SWAP: &str = include_str!("swap.sh");
const COMPOSE: &str = include_str!("compose.sh");

fn script(container: &Container, variables: &[(&str, &str)], steps: &str) -> String {
    let (settle, patience) = (SETTLE_SECONDS.to_string(), PATIENCE_SECONDS.to_string());
    let common = [
        ("name", container.name.as_str()),
        ("settle", &settle),
        ("patience", &patience),
    ];
    let assigned = common.iter().chain(variables);
    let assigned = assigned.map(|(name, value)| format!("{name}={}\n", quote(value)));
    assigned
        .chain([HELPER.to_owned(), steps.to_owned()])
        .collect()
}

/// 更新中途断电时，用户照着日志就能恢复。
fn recovery(command: &str) -> String {
    format!("如果更新中断后服务没有恢复，请在宿主机执行：\n{command}")
}

/// 停下旧容器，换上已经建好的 `next`，确实能用才删除旧容器，否则改回原名重新启动。
pub fn swap(container: &Container, next: &str) -> String {
    let parked = format!("{}{PARKED}", container.name);
    let always = container.host.restart_policy.name == "always";
    let (name, quoted) = (quote(&container.name), quote(&parked));
    let revive = if always {
        format!("docker update --restart always {name}; ")
    } else {
        String::new()
    };
    let recovery = recovery(&format!(
        "docker container inspect {quoted} >/dev/null 2>&1 && {{ docker rm -f {name}; docker rename {quoted} {name}; }}; {revive}docker start {name}"
    ));
    let variables = [
        ("parked", parked.as_str()),
        ("next", next),
        ("always", if always { "1" } else { "0" }),
        ("recovery", &recovery),
    ];
    script(container, &variables, SWAP)
}

/// Compose 管理的容器：用新镜像的 Compose 文件更新，不能用就用旧镜像的换回来。
pub fn compose(container: &Container, project: &str, new_image: &str) -> String {
    // 新旧镜像可能共用一个标签，拉取之后旧镜像就没有名字了，先给它一个。
    let old_image = image("rollback");
    // 让新容器仍记着 Compose 文件原来的目录。
    let directory = match container.label("com.docker.compose.project.working_dir") {
        "" => "/tmp",
        directory => directory,
    };
    let recovery = recovery(&format!("cd {} && docker compose up -d", quote(directory)));
    let variables = [
        ("project", project),
        ("directory", directory),
        ("old_id", &container.image),
        ("old_image", &old_image),
        ("new_file", &compose_file(container, new_image)),
        ("old_file", &compose_file(container, &old_image)),
        ("recovery", &recovery),
    ];
    script(container, &variables, COMPOSE)
}
