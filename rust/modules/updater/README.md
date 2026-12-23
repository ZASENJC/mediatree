# updater

检查更新、应用包更新、回滚和完整镜像更新。行为基准是 `docs/rust-refactor/specs/updater-delivery.md`，
发布文件的格式见 `docs/rust-refactor/05-data-compat.md` §7，由 `cargo xtask` 生成。

## 应用包更新

`data/releases/current` 决定下次启动用哪个版本，**改写它是唯一的提交点**，之前的任何失败或中断都不影响正在使用的版本：

1. 核对清单签名（公钥在镜像的 `/opt/mediatree/keys`，没有公钥时跳过并记警告），清单的版本必须是要装的版本。
2. 分段下载到 `data/updates/`，断线只重试当前一段；核对 sha256。
3. 解包到 `releases/<版本>.staging`，检查内容、版本和平台，落盘后改名。重装同一版本时与旧目录原子互换；
   不支持互换的磁盘分两次改名，断在中间时这个版本暂时不存在，host 用上一个版本，但绝不会留下残缺的目录。
4. 先写 `previous`，再写 `current`，然后请 host 重启（`POST /internal/restart`）。
   `previous` 记的是正在运行的版本；运行的是镜像时写 `__base__`，不管 `current` 里留着什么。
5. 新进程启动时核对运行的确实是目标版本，等 host 在 `releases/starting` 写了 `<版本> ok`
   （连续就绪 60 秒），才报告成功并清理旧包。在那之前状态仍是 `restarting`，也不接受别的更新。

选目录、启动和“新版本起不来就退回”由 host 负责。它退回时在 `releases/failed` 写两行：
版本号和给用户看的原因，更新器下次启动时据此告诉用户；`releases/starting` 是它的尝试次数。安装和回滚都会清掉这两个文件，让新选的版本重新计数。
退回的也可能是早就装好、文件后来坏了的版本（DIFF-146），这时原因以“程序文件已损坏”开头，与上次更新的是什么无关。

更新在独立任务里执行，浏览器断开也会做完；更新和回滚同一时间只做一个，另一个返回 409。
状态存在 `data/updates/status.json`，写不进去只记日志。启动时把上次没做完的状态改成 `error` 并删除暂存目录。
失败的版本后来装上了，读状态时会改报成功。选的版本比当时运行的旧时，“当前版本不低于它”一开始就成立，
所以 `status.json` 里另记 `still_running`：只要运行的还是那个版本，就一直是失败（DIFF-127）。

host 总是运行镜像和应用包中较新的一个，所以比镜像旧的版本不能安装，也不能回滚过去（DIFF-142）。
原因由接口给出：`/api/update/status` 的 `rollback_note`，以及 `/api/update/check` 里那个版本的 `reason`。
旧的 Python 应用包没有 `bin/mt-host`，同样不能作为回滚目标（DIFF-128）。

不提供热替换（DIFF-057 的 A 档，ROADMAP R-2）。

## 完整镜像更新

容器会被删掉重建，没有写进新容器的设置就会丢失（DIFF-137）：

- 用户的设置 = `docker inspect` 的内容减去旧镜像的默认值。`src/docker/options.rs` 里的表给出
  `docker create` 参数；不在表里又不是默认值的设置一律拒绝更新，并给出手动命令。
  加一项支持就是给表加一行，再给 `src/docker/real.rs` 的比较加上它。
- 更新器先建好新容器 `<名字>_mediatree_next`，再由助手容器停旧、改名、启动（DIFF-138）。
  新容器建不出来时，旧容器没有动过。这时断电的话，旧容器里的更新器一启动就删掉它：
  两个容器标签相同，`docker compose up -d` 可能留下没启动的那个。
- Compose 建的容器也这样换，不用 Compose，标签照抄，Compose 就仍然认得它（DIFF-125）。
  `com.docker.compose.image` 也不能改成新镜像的 ID：它和用户文件里的镜像在本机的 ID 不同，
  下一次 `docker compose up -d` 就会重建，而那时文件里的 `latest` 还指向旧镜像。
- 确认成功之后才把本机的 `latest` 指到新镜像，而且只在它就是旧容器的镜像时；否则在成功的说明里请用户改文件。
  `latest` 换好了也可能要改：固定版本可能是同一个镜像。只有容器记下的镜像名就是 `latest` 时才不提示，
  更新过一次之后它总是具体的版本，所以那时都会提示。
- 设为 `always` 的旧容器改名后先改成 `no`：Docker 重启时它会自己启动，两个容器会同时写数据目录。
- 别的容器共用本容器的网络（`network_mode: service:…`）时不更新：它们记的是容器 ID，换掉后就断网。
- 网卡地址分不清是用户指定的还是自动生成的，一律照抄。只有由 IP 算出来、而 IP 又不固定的除外，
  那是更早的 Docker 自动生成的，照抄会和别的容器重复。
- 只有挂着同一个 Docker socket 的容器才会被当作自己；共用别的容器的网络时，主机名是别人的。
- 真实的值只出现在执行的命令里，日志一律先经过 `src/redact.rs`。
- 助手容器用 `docker run -d` 启动，因此启动失败能立即报告。
- 替换的输出在 `data/updates/docker-update.log`，每次开头都有断电后手动恢复的命令。

旧容器已经停下、新容器还没启动时断电（不到一秒），开机后两个都不运行，更新器也就没法清理。
这时 `docker compose up -d` 可能留下没启动的新容器，再执行一次才启动；日志里的命令始终有效。

看不出来的两种情况：Compose 文件里直接写内容的 `configs` / `secrets` 不在 `docker inspect` 里，会丢；
助手容器被断电打断时不会再有人换回旧容器，要用日志里的命令。

新容器连续正常 15 秒才算换成，最多等 5 分钟，否则换回旧容器（DIFF-138，`src/docker/helper.sh`）：

- 正常 = `/api/health` 正常，首页打得开，并且 `mt-host ready` 说自带的模块全部就绪、镜像里
  `manifest.json` 列出的文件一个不缺。都用 `docker exec` 问，不看 Docker 的健康检查：用户可以关掉它。
  镜像没有这个命令（Python 版、早期的 Rust 版）时只看健康检查和首页。
- 不算新镜像的错：数据库损坏；更新前就不正常的模块和检查项（换之前先问一遍旧容器，旧容器是 Python 版时
  问不出模块）；正在撤销没有完成的恢复，这时一直等，做完再重新计时。
- 一放弃就换回，不等到时限：容器退出、反复重启，或 host 报告某个模块反复启动失败。
- `data/updates/docker-update.result` 告诉新旧容器里的更新器结果，格式见 `src/docker/outcome.rs`。
  写它的是旧版本，读它的可能是新版本，所以它和 `mt-host ready` 的退出码、输出都不能再改。
  新容器在结果出来之前报告 `verifying`，也不接受别的更新。助手容器意外消失（断电）时，新容器自己问
  `mt-host ready`：有模块不能用就报告 `error`，给出日志里换回旧容器的命令。
- 等待时用户执行 `docker compose up -d` 的话，Compose 只留下一个容器，留哪个不一定。留下旧的就马上换回。
  换回时也是等旧容器确实在了才删新的，因为 Compose 可能正在删它。留下新的、它又不能用时，结果是 `stuck`，
  页面和日志给出按用户自己的文件重建的命令。这种情况没法自动换回，所以等待时页面请用户不要执行它。

## 测试

- `src/tests.rs`、`src/docker/tests.rs`、`tests/app_package.rs`、`tests/http.rs` 对照金标。
  `docker.compose_yaml.json` 没有测试读取：换容器不再生成 Compose 文件（DIFF-125）。
- `tests/approved.rs` 按编号测已批准的差异改后的行为。
- `src/docker/real.rs` 用真实的 Docker 重建一次性容器并逐项比较，改动镜像更新后要手动跑：
  `cargo test -p updater --lib real -- --ignored --test-threads 1`（约 4 分钟，不拉取镜像）。
- `tests/docker.rs` 用假的 `docker`（`tests/support/docker.sh`），替换脚本由 `dash` 真的执行。
- `tests/faults.rs`、`tests/interrupted.rs` 覆盖断网、磁盘写满和各时刻的 `kill -9`。
  写满磁盘用 `unshare` 挂一个小的 tmpfs，系统不允许用户命名空间时跳过。
- `tests/rehearsal/` 是真实进程的更新演练：安装、回滚、新版本起不来时退回、断电，以及更新时恢复备份。
  默认不运行，命令见文件开头。改动指针、重启或状态的写法后要跑一遍：host 和更新器各自对得上金标，
  合起来仍可能矛盾（DIFF-127）。
