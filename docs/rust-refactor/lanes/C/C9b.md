# C9b · 修正 demo-p1 的测法缺陷，重新评定 P1 门槛

> **结论已更新（2026-10-23）**：P1 复跑后通过，37/37，见 [P1 附录 D](../_gates/P1.md)。下文是当时的记录。

> 车道：C（平台核心）
> 卡片角色：**验证者**（不是实现者；按 06 §1 不得修改被验证的实现）
> 卡片状态：**验收完成（P1 结论：不通过 —— 剩余 1 项，详见 §3）**
> 分支 / worktree：`rr/C9b-demo-fixes` / `/Volumes/STU/Code/mediatree-wt/C9b`
> 基线 commit：`e23f84b`（`feat(D/D3b): land the fourteen catalog write commands`）
> 依赖：C4b（模块发现/探针/熔断/四个 bin/mt-fs 执行位/hot_swaps 落库）、E1b（catalog 29/29 + `module.json`）、D3b（14 条写命令）、C8（热替换引擎）、C5（gateway）、F4a（home 功能包）
> 最近更新：2026-10-23

## 0. 一句话结论

上一轮 `_gates/P1.md` 指出的**四个阻断缺陷全部修好并实测通过**：host 真的发现并启动模块了、四个 `[[bin]]` 都在、catalog 清单 29/29 被引擎接受、熔断器粘住了。**六项 P1 条件五项通过。**

但 P1 **仍然不通过**，因为条件 ① 要求"host 启动 gateway、**storaged**、catalog、**bangumi 插件**、home 功能包"，而 `storaged` 与 `plugin-runner` **在当前契约下不可能有合法的 `module.json`**：

```
contracts::ModuleManifest::validate  →  kind `core-service` must declare its routes
02 §2.1                              →  mt-storaged「无对外路由」
contracts/routes.yaml                →  storaged / plugin-runner 都不是 owner
```

这是**契约自相矛盾**，不是上一轮四个缺陷里的任何一个，也不是 demo 又测错了（`xtask check-routes` 与 `ModuleManifest::validate` 两条检查互相排斥，见 `_gates/P1.md` §4.1）。两个二进制本身是好的（§3.2 有手工起进程 + `/internal/ready` 200 的证据），缺的只是"能被打包成模块"。

上一轮的教训是"敢说不行"，这一轮继续：**不通过**。

## 1. 测法缺陷的修正（原 → 新 → 为什么 → 产品侧证据）

任务卡列了 6–8 处，本卡实际修 **10 处**：前面 7 处是任务卡点名的（1.2 / 1.3 / 1.4 / 3.2b / 3.4 / 2.0b / 1.7—1.8），后面 3 处是修前面 7 处时暴露出来的、不修就测不准的问题（§1.8–§1.10）。

每一处都遵循同一个原则：**如果断言的产品侧证据已经有了，就把测法改成测产品，而不是删掉断言。**

### 1.1 断言 1.2 —— 空目录不是部署树

| | |
|---|---|
| **原测法** | 起 `mt-host`，`MT_DATA_DIR` 指向的 `data/modules` 是**空目录**，然后用 `ps` 数子进程；0 个子进程 → 判失败、登记为"host 不发现模块" |
| **为什么测不到产品** | `host::modules::discover` 的文档写明："a **missing** directory is not an error: a fresh install has no modules until the first package is unpacked, and an empty `data/modules` is a legitimate 'nothing to supervise' state that P1's `/api/modules` = `{"modules":[]}` measures." 空目录返回空列表**是正确行为**。原测法测的是"demo 没给部署树"，不是"host 会不会发现模块" |
| **新测法** | 新增 `src/deployment.rs`：按 `02 §5` / `05 §7` 的真实布局（`data/modules/<id>/<sha>/{module.json,bin/*}`）构造部署树，`routes[]` 从 `contracts::routes::by_owner(id)` 派生（**与 `check_routes`、`xtask check-routes` 读的是同一张表**），整份文档交给 `ModuleManifest::from_json`（**产品自己的校验器**）验证。然后起 `mt-host`，同时看两件事：① OS 上的子进程表；② 部署树里每个 `module.json` 是否通过产品校验 |
| **测的是什么** | "产品的发现/声明/启动这三个环节，对 `02 §5` 的部署布局成不成立" |
| **产品侧证据** | `mt-host` stderr 逐字打印了它自己的发现结果：`启动模块 catalog` / `启动模块 gateway` / `跳过模块 storaged：kind 'core-service' must declare its routes…`；`ps -axo pid=,ppid=,command=` 里 2 个子进程（catalog + gateway）。**这条现在是真失败，指向的是打包/契约缺陷** |

**顺带新增 1.2b（分层断言）**：把"能不能打包"和"接线好不好"分开。判据是"被 `ModuleManifest::from_json` 接受的模块数 == 出现在子进程表里的模块数"。实测 `接受 2 个（gateway, catalog）· 起了 2 个`，**通过**。这一条是这一轮最重要的方法学改进：没有它，1.2 的红线会同时指向"接线"和"打包"两个对象，无法归属。

### 1.2 断言 1.3 —— BSD grep 的括号

| | |
|---|---|
| **原测法** | `grep -rn --include=*.rs '\.declare\(' rust/services/host/src`，判据是"stdout 为空 → 只有定义、没有调用方" |
| **为什么测不到产品** | BSD `grep` 用 POSIX **BRE**，`\(` 是**分组**而不是字面括号。模式里有一个 `\(` 没有 `\)` → `grep: parentheses not balanced`、**exit 2**、stdout 为空。demo 把"检测器自己失败"读成了"产品没有调用方"，而 `modules.rs:331` 明明有 `supervisor.declare(module.spec())` |
| **新测法** | 进程内 Rust 子串扫描（`scan(&sources, ".declare(")`），不走 shell、不看 exit code、读不出的文件单独报告。判据也收紧了：命中必须**在 `supervisor.rs` 之外**（定义文件里的命中不算调用方） |
| **测的是什么** | "`Supervisor` 的三个入口在 `services/host/src` 里有没有定义文件以外的调用方" |
| **产品侧证据** | `declare` → `modules.rs:331`；`record_ready_probe` → `modules.rs:396`；`record_exit` → `modules.rs:432`。三个都只有一处调用，且都在 `modules.rs`（C4b 新增的"唯一生产调用方"模块），与设计一致 |

### 1.3 断言 1.4 —— `^` 是字面量，且只看了一个文件

| | |
|---|---|
| **原测法** | 只读 `rust/Cargo.toml`，用 `line.trim_start().starts_with("^[[bin]]")` 找 `[[bin]]`；目标 1 处（`mt-host`）→ 判失败 |
| **为什么测不到产品** | 两个 bug 叠在一起：① C4b 把 `[[bin]]` 加在**各 crate 自己的** `Cargo.toml` 里，只读 workspace 根文件必然找不到；② `starts_with("^[[bin]]")` 拿 `^` 当**字面量**去比对一行已经 `trim_start()` 过的文本 —— 那一行是 `[[bin]]`，永远不以 `^` 开头，**即使文件里有也匹配不到**。原测法在任何仓库状态下都是红的 |
| **新测法** | 遍历 `rust/` 下每个 `Cargo.toml`（跳过 `target/`），按 `[package] name` + `[[bin]] name` + `path` 解析出二进制目标，再按名字逐一点名五个 crate |
| **测的是什么** | "supervisor 需要启动的每个进程，是不是都有一个可执行的 `[[bin]]` 目标" |
| **产品侧证据** | `rust/services/host/Cargo.toml:103` `mt-host`；`gateway:75` `mt-gateway`；`storaged:17` `mt-storaged`；`modules/catalog:48` `mod-catalog`；`plugin-runner:55` `mt-plugin-runner` —— 5/5 |

### 1.4 断言 3.2b —— demo 的空路由表不是产品

| | |
|---|---|
| **原测法** | `World` 用 `RoutingTable::empty()` 装 gateway，且从不在 host socket 上服务任何东西；断言 `/api/version` = 200，实测 503 `module="host"` |
| **为什么测不到产品** | 产品的两个二进制都做了这两件事：`services/gateway/src/main.rs:120-126` 在启动时 `swap_module(ModuleEndpoint::new("host", 1, MT_HOST_SOCKET))`（host 是 `restart-only`，代次永远是 1，所以这一行就够了）；`services/host/src/main.rs` 用 `router(state)` + `axum::serve` 在 host socket 上服务 `/api/version`、`/api/config`。原测法测的是 **demo 自己的空路由表** |
| **新测法** | 新增 `World::start_host`：用**产品的** `host::http::router` + 真 `AppState`（同一份 `Supervisor`、同一份 `Registry`、真 `RuntimeDb`、仓库的 `VERSION`）在 `MT_RUN_ROOT/host/internal.sock` 上服务；`start_gateway` 复刻产品的 host 端点注册。断言也从"只看状态码"加强为"HTTP 200 **且 body 里的 `runtime_version` 非空、不是 `unknown`**"——空壳 200 不算通过 |
| **测的是什么** | `02 §4` 的降级表：catalog 崩了，owner=host 的路由完全不受影响，而且 host 的内容是真的 |
| **产品侧证据** | `HTTP 200 · runtime_version="1.1.01"` + 完整 body（`current_source:"base"`, `base_version:"1.1.01"`, …） |

### 1.5 断言 3.4 —— `killed == 5` 是个不可能成立的条件

| | |
|---|---|
| **原测法** | 循环 5 次，每次"等进程 → kill → `record_exit`"，最后要求 `killed == 5 && reached_disabled && !came_back` |
| **为什么测不到产品** | 两个独立的错：① 第 4 次 kill 后模块已经 `disabled`，**没有进程可 kill**，第 5 次等到 35 s 超时 → `killed == 4` → 判失败。而 `disabled` 恰恰是**期望的结果**；② 3.1 已经 kill 过一次并 `record_exit` 过一次，`04 §1` 的"60 s 内 5 次失败"被 demo 当成了"这个循环里要 kill 5 次"，于是把 `record_exit` 调了 6 次 —— 与规范不符 |
| **新测法** | 判据拆成四件事，缺一不可：① `killed >= 5`（失败计数，含 3.1 那次）；② `reached_disabled`；③ 12 s 观察窗口内 `state` 一直是 `disabled`；④ `disabled` 之后 `process_pid` 为 `None` 且 `kill -9` 失败。循环最多 6 次，一旦看到 `disabled` 就**主动验证"没有进程可杀"**然后退出，而不是继续要 kill |
| **测的是什么** | `04 §7` 第 4 条的本意 —— "模块进入 `disabled`，`GET /api/modules` 能看到这个状态"，以及 `02 §4` 的"需要人工启用"。**"没有进程可 kill" 就是 `disabled` 的内容之一**，原测法把它当成失败症状 |
| **产品侧证据** | 时间线逐字：4 次 kill + 3.1 的 1 次 = 5 次失败 → `state = disabled (gen 5)` → `disabled 之后没有可杀进程：/bin/kill -9 74324 exited with exit status: 1（这正是期望）` → `+12000 ms: state 仍为 disabled（熔断粘住）` |

### 1.6 断言 2.0a / 2.0b —— 把"缺陷存在"写成了通过条件

| | |
|---|---|
| **原测法** | 2.0a 要求"引擎**拒绝**出厂的 13 条清单"才算通过；2.0b 要求"缺失的契约路由数 > 0"。也就是把"缺陷存在"写进了判据 |
| **为什么测不到产品** | E1a/E1b 交付 29 条路由之后，出厂清单**应该被接受**，2.0b 必然变红 —— 一个只会因为缺陷存在而变绿的断言，不是验证，是记录。而且它测的是"缺陷还在不在"，不是"产品的校验对不对" |
| **新测法** | 2.0a：把 `catalog::manifest::catalog_manifest()`（= `rust/modules/catalog/module.json`，与生成函数逐字节相同，`tests/manifest_file.rs` 钉住）打成签名包交给 `Engine::swap`，**必须被接受并激活**。2.0b：把**同一份**清单删掉中间一条（`routes.len()/2`，不是首尾——只比较首尾的校验实现会漏掉）再交给引擎，**必须被拒绝**，且中文原因要点名那条路由的 path |
| **测的是什么** | 从两侧夹住第 2 步的路由校验：删掉校验 → 2.0b 红（"未被拒绝（校验放水）"）；校验过严 → 2.0a 红。两条**对向失败**，都不会因为"缺陷修好了"而变红 |
| **产品侧证据** | 2.0a：`接受并激活（契约 29 条 / 出厂清单 29 条）`。2.0b：`被拒绝：路由与契约不一致：契约中的路由 PUT /api/movies/{movie_id} catalog.movie_edit 没有出现在清单里；原因含缺失路由 id=true` |

顺带修掉一个**夹具**造成的假拒绝：`fixtures::catalog_manifest()` 原来手工拼一份"29 路由但只 `provides: catalog.read@1`"的文档。引擎在 `04 §2` 比较 `provides` 时会以"新代次不再提供 `catalog.read@1, catalog.write@1` 中的全部能力"拒绝它 —— 那是**夹具的谎**，不是产品缺陷。现在它直接返回 `catalog::manifest::catalog_manifest()`。

### 1.7 断言 1.7 / 1.8 —— 硬编码 `rust/target/debug`

| | |
|---|---|
| **原测法** | `repo.join("rust/target/debug/plugin-runner")`、`repo.join("rust/plugins/bangumi/target/wasm32-wasip2/release/plugin_bangumi.wasm")` |
| **为什么测不到产品** | 每个并行 worktree 都用 `CARGO_TARGET_DIR=/tmp/<lane>/target`（本仓库所在的卷只剩 7 GiB，放不下第三个 5 GiB 的 target），demo 自己的 README 也建议 `CARGO_TARGET_DIR=../../target`。路径不对时 1.7 静默变成"未实现"，读者会以为插件宿主坏了 |
| **新测法** | 新增 `src/artifacts.rs`：`MT_DEMO_BIN_DIR` → `CARGO_TARGET_DIR`（三种相对基准）→ `rust/target/debug` → 当前 exe 所在目录，逐级找**具体文件**；wasm 还额外从 `current_exe` 的 `../..` 反推 `<target>/wasm32-wasip2/release/`。找不到时判 `未实现`（不是 `失败`），并把**解析结果 + 全部搜索路径**写进证据 |
| **测的是什么** | "插件宿主、WIT 边界、NDJSON 协议能不能工作"，而不是"这台机器的 target 目录叫什么" |
| **产品侧证据** | 1.7 `self-check 通过`，`search` 返回真实条目 `{"source":"bangumi","source-id":"132471","title":"白箱魔法使",…}`；1.8 `index HTTP 200`、`assets → HTTP 200`、`/modules/manifest.json` 触发内置包回退 |

### 1.8（附加）产品模式的 `MT_LISTEN`

起真实 `mt-host` 时，`mt-gateway` 会用产品默认值 `0.0.0.0:80`。在开发机上这一条会让**第二次 run** 的每个 `mt-gateway` 代次都以 `Address already in use (os error 48)` 退出，host 记成 `crashloop` —— 1.2 就会因为"机器的端口表"而红。demo 现在给一个内核分配的空闲端口（`MT_LISTEN=127.0.0.1:<free>`），并在证据里写明。**注意**：`SpawnPlan::for_module` 只注入 `03 §3.1` 的十一个变量，`MT_LISTEN` 不在其中，所以它是从 demo 进程继承下去的 —— 与容器的 `PORT` 到达它的方式相同。

### 1.9（附加）产品模式的孤儿回收

`SIGKILL` 掉 host 之后，子进程被内核 reparent 到 init。`ps --ppid <host-pid>` 立刻找不到它们（这一点在原版里也埋着：demo 的 `stray_processes` 能在运行结束时看到它们，说明它们还活着）。留下的 `mt-gateway` 会一直占着 `:80`，污染下一次 run。demo 现在在 kill **之前**记下子进程 pid，事后按 pid 回收，并把"原来有几个 / 回收了几个"写进证据。

### 1.10（附加）`keep_live_generation`

`host::hotswap::CurrentGeneration` **拥有**一个 `ModuleProcess`，而 `ModuleProcess::drop` 会 `SIGKILL` 整个进程组。原来的两个探针（`delivered_manifest_verdict` / `route_check_strictness`）只处理了"被拒绝"分支，**激活**分支返回的新代次被直接丢弃 → 下一个探针 `take_process` 拿到 `None` → 报"无法移交句柄"。这就是场景 2 第二次跑时 2.0b 失败的原因（第一次跑时 2.0a 已经激活过一次）。现在 `scenarios::keep_live_generation` 同时处理两条分支，并把代次发布到 gateway。

## 2. 六个场景的重跑输出

命令（`CARGO_TARGET_DIR=/tmp/c9b/target`；`--quick` 把性能场景的轮数从 9 降到 5，`08 §5` 要求 ≥5）：

```bash
cd /Volumes/STU/Code/mediatree-wt/C9b
MT_DEMO_REPO=$PWD /tmp/c9b/target/debug/demo-p1 run --scenario all --quick --out /tmp/demo-p1/final
```

`summary.md`（逐字）：

```
# demo-p1 evidence summary

- started: 2026-10-22T23:12:26Z
- verdict: ❌ 不通过

| scenario | verdict | pass | fail | not implemented |
|---|---|---|---|---|
| 1 · 垂直切片启动 | ❌ 不通过 | 9 | 1 | 0 |
| 2 · 负载下热替换 catalog | ✅ 通过 | 6 | 0 | 0 |
| 3 · kill 测试 | ✅ 通过 | 9 | 0 | 0 |
| 4 · 回退 | ✅ 通过 | 5 | 0 | 0 |
| 5 · 播放不中断 | ✅ 通过 | 4 | 0 | 0 |
| 6 · 性能对比 | ✅ 通过 | 3 | 0 | 0 |
```

**37 条断言：36 通过 / 1 失败 / 0 未实现。**（上一轮报告写的"30 条"实际是 36 条，本轮顺手更正；见 `_gates/P1.md` §1。）

### 2.1 场景 1 · 垂直切片启动（9 / 1 / 0）

| # | 结论 | 实测 |
|---|---|---|
| 1.1 | ✅ | socket 出现耗时 55 ms；`/api/version` 200；`/api/modules` 2 项，ready 2 项（catalog, gateway） |
| **1.2** | ❌ | 子进程 2 个，匹配 `["gateway", "catalog"]` / 4；`storaged` 与 `plugin-runner` 的 `module.json` 被产品校验拒绝（`core-service` 必须有路由） |
| 1.2b | ✅ | 接受 2 个（gateway, catalog）· 起了 2 个 · 未被接受 2 个（storaged, plugin-runner） |
| 1.3 | ✅ | declare 1 处（`modules.rs:331`）、record_ready_probe 1 处（`modules.rs:396`）、record_exit 1 处（`modules.rs:432`） |
| 1.4 | ✅ | 5/5：`mt-host, mt-gateway, mt-storaged, mod-catalog, mt-plugin-runner` |
| 1.5 | ✅ | folders 6 个顶层节点（200）；movies `total=22`（200） |
| 1.6 | ✅ | `/api/health` 200，`checks.database=true` |
| 1.7 | ✅ | `--self-check` 通过；`search` 返回真实 bangumi 条目 |
| 1.8 | ✅ | `index` 200 含 `<div id="root">`；assets 200；`/modules/manifest.json` 回退成立 |
| 1.9 | ✅ | CDP 的 7 项检查全部通过（真实 headless Chrome） |

### 2.2 场景 2 · 负载下热替换 catalog（6 / 0 / 0）

| # | 结论 | 实测 |
|---|---|---|
| 2.1 | ✅ | 2000 次 / 20.0 s = **100.0 rps** |
| 2.2 | ✅ | `attempted=2000 ok=2000 failed=0 · 替换：activated gen 2 → gen 3` |
| 2.3 | ✅ | baseline p99 28.359 ms → 27.647 ms = **−2.5%**（门槛 ≤ +50%） |
| 2.0a | ✅ | 接受并激活（契约 29 条 / 出厂清单 29 条） |
| 2.0b | ✅ | 删掉 1 条即被拒绝，原因点名 `PUT /api/movies/{movie_id} catalog.movie_edit` |
| 2.4 | ✅ | 本轮 `activated gen 2 → gen 3`；`hot_swaps` 3 行，其中 activated 2 行 |

### 2.3 场景 3 · kill 测试（9 / 0 / 0）

| # | 结论 | 实测 |
|---|---|---|
| 3.1 | ✅ | 首个非 200 在 kill 后 **259.7 ms**：HTTP 503，body 逐字 `{"detail":"模块暂不可用","code":"module_unavailable","module":"catalog"}` |
| 3.2a | ✅ | `/api/movies` = 503 `module_unavailable` |
| 3.2b | ✅ | `/api/version` = **200**，`runtime_version="1.1.01"` |
| 3.2c | ✅ | `/api/health` = 200，`database:true` |
| 3.2d | ✅ | `/api/auth/status` = 200 |
| 3.2e | ✅ | `/api/media/*` = 503 `playback`（不是 catalog） |
| 3.2f | ✅ | 匿名 = 401 |
| 3.3 | ✅ | 新代次 **1059 ms** 出现（`backoff_for(1)` = 1 s），`/api/movies` 恢复 200 |
| 3.4 | ✅ | 4 次 + 3.1 的 1 次 = 5 次失败 → `disabled` → 12 s 仍 `disabled` → 之后没有可杀进程 |

### 2.4 场景 4 · 回退（5 / 0 / 0）

| # | 结论 | 触发的检查 / 中文原因 |
|---|---|---|
| 4.1 | ✅ | 签名：`签名校验失败：清单内容与公钥 "demo-p1-release" 的签名不匹配（清单可能被篡改）` |
| 4.2 | ✅ | 哈希：`文件校验失败：bin/mod-catalog 的 sha256 是 f3e9fec9…` |
| 4.3 | ✅ | 路由：`路由与契约不一致：清单声明了契约中不存在的路由 GET /api/catalog/demo-not-in-contract` |
| 4.4 | ✅ | `state_version`：`state_version 从 1 变为 2，只能停服切换` |
| 4.5 | ✅ | `hot_swaps` 4 行 `refused`，4 行中文原因 |

每条都同时验证：`拒绝=true · 暂存删除=true · 旧代次 gen 1 仍 200=true · pid 存活且未变化=true`。

### 2.5 场景 5 · 播放不中断（4 / 0 / 0）

| # | 结论 | 实测 |
|---|---|---|
| 5.1 | ✅ | HTTP 206，8 388 608 / 8 388 608 字节 |
| 5.2 | ✅ | 逐字节一致（sha256 相等） |
| 5.3 | ✅ | `activated: gen 1 → gen 2 (catalog)` |
| 5.4 | ✅ | playback gen 1 → 1，pid 未变 |

### 2.6 场景 6 · 性能对比（3 / 0 / 0）

| # | 结论 | 实测 |
|---|---|---|
| 6.1 | ✅ | 5 轮 × 15 = 75 次（每类） |
| 6.2 | ✅ | 配对基线 p50 1.497 ms / 负载 p50 1.449 ms；未配对空闲 1.510 ms |
| 6.3 | ✅ | `hot_swaps` 5 行，其中 activated 5 行 |

```
| set | n | p50 | p95 | p99 |
|---|---|---|---|---|
| 空闲（未配对，仅供对照，不参与相减） | 75 | 1.510 ms | 2.032 ms | 2.079 ms |
| 空闲 + 1 个 yes（频率配对基线） | 75 | 1.497 ms | 1.882 ms | 1.961 ms |
| 替换 catalog 期间（同一烧机在跑） | 75 | 1.449 ms | 1.839 ms | 12.157 ms |
净干扰（配对）= p50 -3.2% / p95 -2.3%
错误对照：负载 p50 − 空闲 p50 = -4.0%（08 §5.1 明令禁止）
```

## 3. P1 结论：**不通过**

`lanes/_gates/P1.md` 已按 `08 §6` 的格式重写，结论明确写"不通过"。

### 3.1 剩下的唯一失败项

| 断言 | 缺陷 | 归属 |
|---|---|---|
| 1.2 | `core-service` 必须至少有一条路由（`contracts/src/manifest/mod.rs:934`）vs `02 §2.1` 的"`mt-storaged` 无对外路由" —— `storaged` 与 `plugin-runner` 无解 | **契约负责人**（`03 §2` 加 CCR）+ **G3**（打包步骤写 `module.json`） |

**这是产品缺陷，不是 demo 尚未覆盖的场景。** 三条独立证据：

1. 拒绝文本是产品自己的（`ModuleManifest::from_json` 的原文，`mt-host` stderr 逐字打印）；
2. 规则是写死的：`ModuleKind::owns_routes()` 对 `core-service` 返回 `true`，`validate()` 在 `routes.is_empty()` 时返回 `KindNeedsRoutes`；
3. 换个写法也不行：塞一条假路由会被 `xtask check-routes` 拒（`staged` 不是 owner），空 `routes` 会被 `validate()` 拒 —— **两条检查互相排斥**。

### 3.2 这两个二进制本身是好的（缺陷边界）

手工起进程（不经 demo 装配）：

```
$ MT_MODULE_ID=storaged … mt-storaged
mt-storaged: 监听 …/storaged.sock
$ curl --unix-socket … -H 'X-MT-Internal-Token: …' http://localhost/internal/ready
{"ok":true,"database":"…/browser.db"}   200

$ MT_MODULE_ID=plugin-runner … mt-plugin-runner
mt-plugin-runner: 监听 …/plugin.sock
$ curl … /internal/ready
{"ok":true}   200
```

所以缺口只有一个：**让 host 能把它们当成模块**。C4b 修好的东西（二进制、探针、退出监视、熔断、`mt-fs` 执行位、`hot_swaps` 落库）一个都不缺。

## 4. 改动的文件

| 路径 | 变更 |
|---|---|
| `rust/tools/demo-p1/src/deployment.rs` | **新增**（≈330 行）：从 `contracts/routes.yaml` 派生 `module.json`、按 `02 §5` 布局写 `data/modules/<id>/<sha>/`、交给 `ModuleManifest::from_json` 校验、装 bangumi 插件 |
| `rust/tools/demo-p1/src/artifacts.rs` | **新增**（≈150 行）：构建产物解析（`MT_DEMO_BIN_DIR` / `CARGO_TARGET_DIR` / `rust/target` / `current_exe`） |
| `src/scenarios/startup.rs` | 1.1–1.4 重写；新增 1.2b；`ps --ppid` → `ps -axo` + awk；`grep` → 进程内扫描；`[[bin]]` 解析器；`MT_LISTEN` 空闲端口；孤儿回收；`plugin_check` 用 `artifacts` |
| `src/world.rs` | 新增 `start_host`（产品的 `host::http::router` + `AppState`）；`start_gateway` 注册 host 端点；新增 `host_socket` / `host_state` 字段 |
| `src/scenarios/kill.rs` | 3.2b 重写（解析 body，要求 `runtime_version` 非空）；3.4 判据重写（`prior_kills`、`disabled` 后验证"无可杀进程"） |
| `src/scenarios/swap_load.rs` | 2.0a/2.0b 重写（接受 + 严格性探针）；`ShippedRefusal` → `DeliveredVerdict`；`LoadResult.swap` 把"替换失败"从 `failures` 里分出来；2.4 用返回值 + 落库双证据 |
| `src/scenarios/mod.rs` | 新增 `keep_live_generation`（激活/拒绝两条分支都保留代次） |
| `src/fixtures.rs` | `catalog_manifest()` 改用 `catalog::manifest::catalog_manifest()`（不再是手工拼的假清单） |
| `src/main.rs` | `mod artifacts; mod deployment;` |
| `docs/rust-refactor/lanes/_gates/P1.md` | **重写**：结论"不通过"，六项逐条，§4 定位唯一剩余缺陷 |
| `docs/rust-refactor/lanes/C/C9b.md` | 本文件 |

**未改动**：`rust/services/**`、`rust/modules/**`、`rust/crates/**`、`rust/plugins/**`、`frontend/**`、`contracts/`、`fixtures/`、`backend/`、`docs/rust-refactor/0[0-9]*`、`09-diff-registry.md`、各车道 `STATUS.md`。`git status --porcelain` 只列 `rust/tools/demo-p1/**` 与上述两份文档。

## 5. 复现

```bash
# 0. 构建（rustup 工具链；本卡把产物放在 /tmp/c9b/target，因为仓库所在卷只剩 7 GiB）
cd <repo>/rust && CARGO_TARGET_DIR=/tmp/c9b/target PATH="$HOME/.cargo/bin:$PATH" cargo build --workspace --offline
cd <repo>/rust/plugins/bangumi && CARGO_TARGET_DIR=/tmp/c9b/target PATH="$HOME/.cargo/bin:$PATH" \
    cargo build --target wasm32-wasip2 --release --offline
cd <repo>/rust/tools/demo-p1 && CARGO_TARGET_DIR=/tmp/c9b/target PATH="$HOME/.cargo/bin:$PATH" cargo build --offline

# 1. 前端产物（gateway 要服务它；1.8 / 1.9 需要）
cd <repo>/frontend && npm ci --legacy-peer-deps --include=dev && npm run build

# 2. 六个场景
cd <repo> && MT_DEMO_REPO=$PWD /tmp/c9b/target/debug/demo-p1 run --scenario all --quick --out /tmp/demo-p1/final

# 3. 单场景 / 目录清单
/tmp/c9b/target/debug/demo-p1 run --scenario 3 --out /tmp/demo-p1/s3 --keep
/tmp/c9b/target/debug/demo-p1 list
```

- **不污染仓库**：所有状态在 `--out` 下；`data/` 与 `fixtures/db/*` 从不写入（夹具数据库被**复制**到工作树后再改）。
- **自清理**：`cleanup` 只删路径同时含 `/demo-p1/` 且以 `/work` 结尾的目录。
- **离线**：每个子进程都带 `MT_NET_OFFLINE=1`（06 红线 13）。
- **可重复性**：同一份二进制连续三次 `--scenario all` 得到相同的结论矩阵（唯一变化是端口、pid、时间戳与性能数字）。

## 6. 给下一轮的请求

1. **契约负责人**：开一张 CCR，让 `core-service` 能合法地"没有对外路由"。两条候选：
   - ① `ModuleKind` 增加 `core-service-no-routes`（最直白，但要动 schema / check-routes / `owns_routes()`）；
   - ② 允许 `routes: []`，并让 `check_one_manifest` 对"不是 owner 的 module"只**警告**不失败（改动最小，且与 `02 §2.1` 的"无对外路由"一致）。

   CCR 落地后，`storaged` / `plugin-runner` 各补一份 `module.json` 即可，**不用改任何 Rust 实现** —— §3.2 已证明二进制是好的。
2. **G3**：`cargo xtask bundle` 落地后，demo 应当从"自己构造部署树"改成"解包真实应用包"。在那之前，1.2 的结论只覆盖"host + 合法清单"这一段，`_gates/P1.md` 已明示。
3. **E6 / G4**：`plugin-runner` 接 `mt-net` 的 `MT_NET_OFFLINE` 回放，否则 1.7 只能验证到"组件被加载、WIT 边界通、调用不崩"。
4. **清理项（非缺陷）**：`fixtures::make_executable` 的注释已过时（C4b 修好了 `mt-fs` 的 `mode` 恢复），下一轮可以删掉这个绕过。
5. **方法学**：保留"分层断言"的做法（1.2 / 1.2b）。一个红断言只应该指向一个可以被修复的对象 —— 这是这一轮能把 §3.1 那条缺陷从"接线/打包/契约"三个候选里精确定位到"契约"的关键。

## 附录 · 本轮重跑的三次一致性

同一份二进制连续三次 `--scenario all --quick`，结论矩阵完全相同（只有端口、pid、时间戳与性能数字变化）：

| 运行（都写 `/tmp/demo-p1/final`，后一次覆盖前一次） | started | verdict | 场景 1 | 场景 2 | 场景 3 | 场景 4 | 场景 5 | 场景 6 |
|---|---|---|---|---|---|---|---|---|
| 第 1 次 | `23:00:54Z` | ❌ | 9/1 | 6/0 | 9/0 | 5/0 | 4/0 | 3/0 |
| 第 2 次 | `23:06:35Z` | ❌ | 9/1 | 6/0 | 9/0 | 5/0 | 4/0 | 3/0 |
| 第 3 次（本报告引用的那次） | `23:12:26Z` | ❌ | 9/1 | 6/0 | 9/0 | 5/0 | 4/0 | 3/0 |

（矩阵里的数字是 `pass/fail`，与 `summary.md` 一致。）
