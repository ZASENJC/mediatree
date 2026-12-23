# 04 · 热插拔与故障恢复

本文定义 host、gateway、各模块和前端应用壳在**升级、回退、崩溃、停用**四种情况下的行为。C4 / C5 / C9 / F3 任务卡按本文实现，验证者按本文验收。

## 1. 模块生命周期状态

```
           ┌──────── disable ─────────┐
           ▼                          │
 stopped ─start─▶ starting ─ready─▶ ready ─drain─▶ draining ─done─▶ stopped
              │            │            │  ▲                     │
              │ 启动失败/超时 │ 健康检查失败  │  └── 恢复 ──┐        │ 超时：SIGTERM，2 秒后 SIGKILL
              ▼            ▼            ▼             │        ▼
           crashloop ◀── backoff ◀─── degraded ───────┘     stopped
              │
              └─ 连续失败超过阈值 ─▶ disabled（需要人工启用）
```

- **退避重启**：间隔依次为 1s、2s、4s、8s、16s、30s（上限）；60 秒内失败 5 次进入 `disabled`，同时发布 `module.state_changed` 事件，前端显示提示。
- `degraded`：进程还活着，但 `/internal/ready` 连续失败 3 次。此时网关停止向它转发请求，直接返回 503；ready 恢复后自动回到 `ready`。
- 内置核心服务（`gateway`、`storaged`）只做退避重启，**不会**进入 `disabled`。

## 2. 升级（热替换）状态机

适用于 `hot_swap: allowed` 的模块和插件。

```
1. 暂存   updater 下载应用包 → 解压到 data/modules/<id>/<sha>/
2. 校验   ed25519 签名 → files[].sha256 → manifest schema →
          protocol.contracts / sdk 兼容性 → routes 与 contracts/routes.yaml 一致 → state_version 相同
3. 启动   host 以新代次 gen+1 启动新进程（旧代次继续服务）
4. 就绪   等待 /internal/ready（超时为 health.ready_timeout_ms）；
          执行清单中声明的冒烟检查（例如 catalog 的 GET /api/folders 返回 200）
5. 切换   gateway 原子替换路由表（ArcSwap）：新请求全部进入新代次；
          host 更新能力注册表：之后的内部调用解析到新代次
6. 排空   对旧代次调用 POST /internal/drain：
          - mode=requests：等进行中的请求自然结束（长 Range 读取、转码流可以持续到客户端断开）
          - mode=tasks：旧代次在下一个检查点保存进度，释放租约，任务状态改为 interrupted；
                        新代次领取任务，获取新的 fence，从检查点继续执行
7. 回收   排空完成或超时（drain.timeout_ms，流式请求不设超时，只在客户端断开后结束）→ 结束旧进程
8. 清理   旧代次的文件保留到“有一个更新的版本成功激活”为止（保证总能回退一版）
```

**回退条件**（任何一步失败都回退，旧代次继续服务，用户无感知）：

| 失败点 | 处理 |
|---|---|
| 第 2 步：校验失败 | 拒绝激活；更新状态显示失败原因（中文）；删除暂存目录 |
| 第 3–4 步：启动或就绪超时、冒烟检查失败 | 结束新进程，路由表不变，记录日志 |
| 第 5 步之后 60 秒内，新代次进入 `crashloop` | 自动切回旧代次（前提是旧代次还在排空、尚未回收），并把新版本标记为“坏版本”，之后不再自动尝试 |

**不能热替换、只能停服切换的情况**（host 拒绝热替换，并提示改用应用包重启或完整镜像更新）：
- `state_version` 发生变化；
- 新版本需要执行 `admin.migrate` 中新增的数据库迁移；
- 替换对象是 host、storaged、gateway（gateway 在 P5 可以选择实现 SO_REUSEPORT 交接）；
- 运行环境本身发生变化（ffmpeg 版本、系统包、字体）。

## 3. 各类模块的交接细节

| 模块 | 排空方式 | 交接要点 |
|---|---|---|
| catalog / user-state / media-probe / subtitles | `requests` | 无状态；私有缓存直接丢弃 |
| playback | `requests` | Range 请求本身无状态，seek 就是一个新请求，自然落到新代次；**不需要会话绑定**。旧代次的转码进程在客户端断开时由 `kill_on_drop` 回收，网关在断开时立即关闭到上游的 UDS 连接，回收时间 ≤ 2 秒 |
| artwork | `requests` | 正在生成的截图写到临时文件，完成后原子改名，所以中断后不会留下损坏的半张图 |
| scan | `tasks` | 检查点 = 已遍历目录的游标 + 已提交的批次号。新代次从检查点继续；`upsert` 按 path 写入，天然幂等，重复写入不会产生重复记录 |
| metadata | `tasks` | 检查点 = 已处理的文件夹集合。正在进行的单个文件夹刮削，要么执行完，要么放弃并由新代次重做（刮削是幂等的：COALESCE 语义下重复应用结果相同） |
| watcher | `requests` | 尚未发出的变更先写入事件总线再退出，新代次从偏移量继续 |
| backup / updater | 执行任务期间按 `restart-only` 处理 | 任务进行中拒绝热替换，空闲时可以替换 |
| plugin-runner | `requests` | metadata 的调用在出错时按“插件暂不可用”重试一次，第二次会解析到新代次 |

## 4. 网关在切换中的保证

- 路由表是不可变快照，通过 `ArcSwap` 原子替换。正在转发的请求持有旧快照，替换不会打断它们。
- 网关到模块使用 UDS 连接池，**每个代次一个池**。旧代次的池在其排空结束后关闭。
- 网关自身升级（P5 可选）：新网关以 SO_REUSEPORT 绑定同一端口 → ready → 旧网关停止 accept，进行中的连接全部结束后退出。

## 5. 更新分档

updater 拿到新版本应用包后，与当前已安装的版本做比较，自动判断走哪一档：

| 档位 | 触发条件 | 用户可见的影响 |
|---|---|---|
| **A 热替换** | 只有 `native-module` / `wasm-plugin` / `frontend-feature` 的文件 sha256 变化；`state_version` 没变；不需要新的数据库迁移；`base_api` 没变 | 无感：后台逐个替换发生变化的模块；前端在安全点切换 |
| **B 应用包重启** | 核心服务（host、gateway、storaged）有变化，或需要数据库迁移，或 `state_version` 变化 | 服务重启几秒钟，正在进行的播放会中断一次（与现在的应用包更新相同） |
| **C 完整镜像** | `base_api` 升级，或系统运行环境发生变化 | 与现在的完整镜像更新相同 |

应用包内的 `manifest.json` 必须列出每个模块的 sha256 和 `state_version`，updater 据此判断档位。**发布方不能手动指定档位**，只能声明 `requires_image_update`，强制走 C 档。

## 6. 前端热替换

### 6.1 加载顺序
1. 应用壳启动，请求 `GET {serverUrl}/modules/manifest.json`，同时校验签名，以及 `shell_min` / `sdk` 是否兼容。
2. 成功后，按清单中的 import map 和功能包入口地址加载（地址里带不可变的 hash）。
3. 以下情况一律**回退到应用壳内置版本**：网络失败、签名错误、版本不兼容、服务器没有清单接口（Python 后端）。内置版本在 Web 构建中来自 `dist/modules/`，在 Android 中来自打包进 APK 的 `dist/modules/`。
4. 回退时在 `/settings` 的模块面板中显示“正在使用内置版本”，不弹窗打扰用户。旧后端和窄屏不显示这个面板。

### 6.2 运行中替换
- 应用壳订阅 `/api/events` 中的 `module.state_changed`，以及前端清单的变化（`manifest.version` 改变）。
- **安全点**：路由切换的时刻；或者当前功能包空闲（没有打开的弹窗、没有未提交的表单、没有正在播放的视频）。
- 替换流程：`old.snapshot()` → `old.dispose()`（等待完成，限时 5 秒）→ 动态 `import(new.entry)` → `new.mount(el, ctx, props, snapshot)`。新版本加载失败时，重新挂载旧版本，并把快照还给它。
- **播放锁定**：播放页面打开期间，播放器功能包，以及它用到的 `extension-ass` / `extension-vr`、字幕字体 URL，都锁定在当前版本；离开播放页后再切换。后端 playback 模块的替换不影响前端的播放锁定（见第 3 节）。
- 浏览器中已经加载的 ESM 无法真正卸载，所以“热替换”保证的是资源清理、状态恢复和版本兼容，**不保证**旧代码从内存中消失。

### 6.3 卸载检查（F7 自动化测试）
功能包 `dispose()` 之后，以下计数必须回到挂载前的值：`setTimeout` / `setInterval` 的活动数量、`window` / `document` 上的事件监听、进行中的 `fetch`（AbortController 已触发）、Worker 数量、`WebGLRenderingContext` 数量、ArtPlayer 实例数量、`<video>` 元素数量。测试通过给全局 API 打桩来计数。

## 7. 崩溃隔离验收（C9 与 08 中共用）

依次对每个模块执行 `kill -9 <pid>`，并验证：
1. 网关在 1 秒内对该模块的路由返回 503 `module_unavailable`（不能是连接错误或 502）。
2. 不依赖该模块的功能在此期间全部正常（按 [02-architecture.md](02-architecture.md#4-降级规则) 中的降级表逐项检查）。
3. host 在退避时间内重启该模块，重启后功能恢复；进行中的任务从检查点继续，没有重复落库。
4. 连续 kill 5 次后，模块进入 `disabled`，`GET /api/modules` 能看到这个状态，前端有提示。
