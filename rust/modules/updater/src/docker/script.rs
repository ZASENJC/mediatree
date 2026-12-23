//! 在助手容器里执行的脚本：换上新容器，不能用就换回旧的。

use super::container::Container;
use super::replay::{image, with_compose};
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

/// 停下旧容器，换上用 `new_image` 建好的 `next`，确实能用才删除旧容器，否则改回原名重新启动。
pub fn swap(container: &Container, next: &str, new_image: &str) -> String {
    let parked = format!("{}{PARKED}", container.name);
    let always = container.host.restart_policy.name == "always";
    let (name, quoted) = (quote(&container.name), quote(&parked));
    let revive = if always {
        format!("docker update --restart always {name}; ")
    } else {
        String::new()
    };
    // 更新中途断电时，用户照着日志就能恢复。
    let recovery = format!(
        "如果更新中断后服务没有恢复，请在宿主机执行：\n\
         docker container inspect {quoted} >/dev/null 2>&1 && {{ docker rm -f {name}; docker rename {quoted} {name}; }}; {revive}docker start {name}"
    );
    let rebuild = with_compose(container, |compose| {
        format!("docker rm -f {name} && {compose} up -d")
    });
    let note = rebuild.as_ref().map(|_| {
        format!("请把 Compose 文件里 MediaTree 的镜像改成 {new_image}；如果写的是 latest，请先执行一次 docker compose pull。否则以后重建容器可能会换回旧版本。")
    });
    let rebuild = rebuild.map_or_else(
        || format!("请在宿主机执行 docker rm -f {name}，再用原来的 docker run 命令重建容器。"),
        |steps| format!("请{steps}"),
    );
    let latest = image("latest");
    let (settle, patience) = (SETTLE_SECONDS.to_string(), PATIENCE_SECONDS.to_string());
    let variables = [
        ("name", container.name.as_str()),
        ("settle", &settle),
        ("patience", &patience),
        ("parked", parked.as_str()),
        ("next", next),
        ("image", new_image),
        ("old_image", &container.image),
        ("latest", &latest),
        ("note", &note.unwrap_or_default()),
        ("rebuild", &rebuild),
        ("always", if always { "1" } else { "0" }),
        ("recovery", &recovery),
    ];
    let assigned = variables.map(|(name, value)| format!("{name}={}\n", quote(value)));
    [&assigned.concat(), HELPER, SWAP].concat()
}
