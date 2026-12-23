# mt-host

整个 MediaTree 都在它下面运行。同一个程序有三种用法：

| 命令 | 作用 |
|---|---|
| `mt-host` | 常驻启动层（容器的 PID 1）：选版本、启动它、失败时退回 |
| `mt-host supervise` | 所选版本的监管进程，由启动层启动 |
| `mt-host reset-admin [用户名]` | 重设管理员账号；密码从标准输入读，不进参数列表 |
| `mt-host ready [忽略的模块…]` | 自带的模块是否都就绪；镜像更新靠它决定要不要换回旧容器，退出码见 `src/ready.rs` |

## 启动层（`src/launcher`、`src/trial.rs`）

- **只有换镜像才能更新它**，所以不放业务逻辑，也不依赖应用包里的任何东西。
- 没有 `data/releases/current` 就用镜像自带的版本；有但不能用时依次试 `previous` 和镜像。镜像版本更高时用镜像。名字不合规、缺文件、`base_api` 或 `platform` 不符的包一律跳过，Python 版的旧包因此无效。
- 新版本第一次启动要证明自己能用：`storaged`、`gateway` 和应用自带的全部原生模块连续就绪 60 秒，记入 `releases/starting`。用户停用的模块和所有刮削插件不算。以下情况退回上一版：3 次异常退出、其中一项无法启动或反复失败、5 分钟内没有全部就绪（还原数据期间不计时）。版本与原因写入 `releases/failed`，不再自动尝试。证明过的版本以后崩溃只会重启，不会退回；例外是它的文件与 `manifest.json` 里的 sha256 对不上，那是磁盘出错或文件被改动，也写入 `releases/failed` 并退回（DIFF-146）。异常退出时和每次启动 30 秒后各核对一次，后者是因为坏的若是网关或模块，监管进程自己并不退出。`current` 指的应用包有 `bin/mt-host`，清单却读不出来，或缺 `VERSION`、首页文件的，启动前就这样处理。文件完好却反复退出时，日志写明怎样改用镜像自带的版本。
- 异常退出的次数只算程序自己的：每次启动记下机器的开机编号，编号变了说明是断电，那次不计。`docker kill` 分不出来，仍然计入。
- 退回到 `previous` 之后，`previous` 改写为 `__base__`，用户还能再回到镜像自带的版本。
- 镜像自带的版本没有更早的版本可退，启动一分钟后把没有就绪的模块记入日志。
- **旧版本必须能打开新版本留下的数据库**。改表结构前先看 `tests/databases.rs`。
- 更新器请求 `POST /internal/restart` 后，监管进程以 0 退出，启动层重新选择版本；容器本身不重启。

## 监管进程（`src/service.rs`、`src/supervisor`）

- 启动顺序：`storaged` → 一次性数据迁移 → 模块（按 `requires` 排序）与插件 → `gateway`。停止时相反，8.8 秒内结束；启动层最多等 9.2 秒，Docker 等 10 秒。
- `storaged` 单独重启时有 8 秒收尾（它自己 7 秒后放弃），整个容器停止时只有别人用剩的时间，不够就强制结束。**已应答的写入不会丢**：应答在事务提交之后才发出，提交用 `synchronous=FULL`，断电也在。没应答的要么完整写入，要么回滚；没做完的备份恢复在下次启动时还原。见 `storaged/tests/stopping.rs`。
- 异常退出后按 1、2、4…秒重启。60 秒内失败 5 次就停用，等人手动启用，或等下次启动再试：原因可能已经消失，用户最先想到的也是重启（DIFF-146）。只有用户自己停用的模块重启后仍然停用。`storaged` 与 `gateway` 不停用，否则没有人能再启用它们。
- 就绪时限取自清单，连续失败后放宽到 2 倍、4 倍，慢机器上的模块因此不会被当成坏的停用。
- 套接字目录必须是当前用户私有的。`/run/mediatree` 不是时（镜像里它对所有用户开放，因为容器可以用任意 PUID 运行），依次在它里面、`/tmp`、`/dev/shm` 建私有子目录 `mt-<uid>`，用 `mt-ipc` 的绑定函数试过才采用。`mt-ipc` 不接受开放的 `/run/mediatree` 里的任何套接字，所以镜像里实际用的是 `/tmp/mt-<uid>`。
- `docker logs`、`data/logs/mediatree.log` 和界面里的日志是同样的行：`时间 [级别] 来源: 内容`，格式同 Python 版。时间按 `TZ` 或 `/etc/localtime` 的时区，认不出时按 UTC 并记一条警告。子进程自己写的时间不采用，只在这里加一次。
- 每个进程一个进程组，按组结束。模块死后遗留的外部程序会被收养并结束，依据是父子关系和环境变量，**从不按程序名**，日志只写程序名和进程号。
- `config.json`、`runtime.db` 和日志只由监管进程写；`browser.db` 归 `storaged`，这里最多只读。`config.json` 损坏时拒绝启动，不当作“还没有管理员”。`runtime.db` 损坏时改名为 `runtime.db.damaged` 后重建：影片库不依赖它，但模块和插件的开关会恢复默认；这个文件在，就按“曾有管理员”处理，不会重新开放首次建号。
- 内部令牌按进程和代次推导，根密钥只在内存里，只交给 `storaged` 与 `gateway`。`AUTH_*` 只给网关，`TMDB_*` 不给任何子进程。
- 上传的插件先在限时限内存、没有凭据和网络的环境里试运行，通过才安装，安装后默认停用。
- 热替换（`src/hotswap`）还没有接入运行路径。

内部接口见 `docs/rust-refactor/ccr/CCR-009-platform-internal-api.md`。

## 环境变量

| 变量 | 说明 |
|---|---|
| `DATA_DIR` | 数据目录，默认 `./data`；`MT_DATA_DIR` 优先 |
| `PORT` | 监听 `0.0.0.0:<PORT>`，默认 80 |
| `MT_LISTEN` | 完整的监听地址（`IP:端口`），优先于 `PORT`；空串等于没有设置 |
| `MEDIATREE_BASE_DIR` | 镜像自带的应用，默认 `/opt/mediatree/base` |
| `MT_RUN_ROOT` | 套接字目录，默认 `/run/mediatree`。指定后只用它或它的子目录，不再试别处 |
| `MEDIATREE_APP_DIR`、`MEDIATREE_APP_SOURCE` | 由启动层传给监管进程和模块 |

其余设置见仓库根目录的 `.env.example`，已保存在 `config.json` 里的值优先。

## 测试

`cargo test -p host`。`tests/service.rs` 用真实的 `mt-host` 和桩模块；`tests/end_to_end.rs`、`tests/uploads.rs` 用全部真实程序，要先构建它们，命令写在文件开头，默认忽略。
