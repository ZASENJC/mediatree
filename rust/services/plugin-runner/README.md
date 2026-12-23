# plugin-runner

一个进程承载一个 `mediatree:scraper@1` Wasm 插件。

- `mt-plugin-runner`：由 host 拉起，在 `MT_SOCKET` 上提供服务。带 `--self-check --manifest <文件> --wasm <文件>` 时只试着加载插件（按用户上传对待，不读环境里的 `MT_*`），失败时在 stderr 写一行 `plugin-runner: <原因>` 并以非零状态退出；host 在安装前这样试运行。
- `plugin-runner`：在标准输入输出上一行一个 JSON，用于开发和回放；参数见 `--help`。不随应用发布。

出网只走 `mt-net`：默认构建只能回放 `MT_NET_REPLAY_DIR` 里的录制，发布构建加 `--features plugin-runner/online`。

## 启动环境

除模块通用变量（`MT_MODULE_ID`、`MT_GEN`、`MT_SOCKET`、`MT_INTERNAL_TOKEN`、`MT_HOST_SOCKET`、`MT_DATA_DIR`）外：

| 变量 | 含义 |
|---|---|
| `MT_PLUGIN_ID` | 插件名，也是缓存目录名；缺省取清单的 `id` |
| `MT_PLUGIN_MANIFEST` | `plugin.json` 的路径；缺省 `$MT_DATA_DIR/plugins/<MT_PLUGIN_ID 或 bangumi>/plugin.json` |
| `MT_PLUGIN_WASM` | 组件路径；缺省取清单的 `entry`，此时不能离开清单所在目录 |
| `MT_PLUGIN_ORIGIN` | `builtin` 表示随应用发布；其他值或缺省都按用户上传处理 |

组件与宿主接口不符、或在限额内无法实例化时，进程以非零状态退出，不会就绪。

组件只用一个线程编译：多线程编译后每个线程的堆都留在进程里，一个插件常驻约 70 MB，单线程约 40 MB（发布构建，8 核，PSS）。代价是 4 核时晚约 0.6 秒就绪。

## 调用

`POST /internal/scraper/call`，`Content-Type: application/json`。命令行的每一行格式相同，另有 `{"op":"shutdown"}`。

```json
{"op":"search","ctx":{"scraper_name":"tmdb_movie","bypass_cache":false,"library_root":"/media/a","media_type_hint":null},"query":"白箱","media_type":null,"limit":10}
{"op":"detail","ctx":{},"source_id":"603","media_type":"movie"}
{"op":"resolve","ctx":{},"input":{"mode":"full","search_name":"白箱","clean_title":null,"code":"","candidate_names":[],"movie_json":null}}
{"op":"episodes","ctx":{},"source_id":"8","season":1}
{"op":"extras","ctx":{},"kind":"images","args_json":"{}"}
{"op":"describe"}
```

- `ctx` 及其字段、`media_type` 都可省略；`mode` 是 `full` 或 `title-search`（缺省）；`resolve` 必须有 `search_name`。
- 应答为 200：`{"ok":true,"value":…}` 或 `{"ok":false,"code":…,"message":…}`。`code` 是 `not-found`、`rate-limited`、`unauthorized`、`upstream`、`invalid-input`（插件返回，或请求有误）、`resource-exhausted`（超时、超内存，或返回的内容过大）、`trapped`。
- `value` 的字段名同 WIT（`source-id`）。没有值的 `option` 不出现，`list` 总是数组。`detail` 与 `resolve` 没有结果时是 `null`。
- 排空开始后，新调用得到 503 `module_unavailable`，已接受的继续完成。
- 参数与 `ctx` 完全相同的并发调用合并成一次；`bypass_cache` 的调用不合并，也不读缓存，但照常写入。调用方断开后，没有其他人等待的调用会停止。

## 清单

```json
"permissions": { "net": ["www.javdatabase.com"], "net_from_config": ["javdb_base_url"] },
"config_keys": ["javdb_base_url"]
```

- `permissions.net`：可访问的主机，含子域名；写了端口就只认该端口。单段域名和 `co.uk` 这类公共后缀会被拒绝。
- `permissions.net_from_config`：值为网址的配置键，必须同时列在 `config_keys` 里。只放行该网址的主机名和端口（没写端口时取协议的默认端口；`http://` 用默认端口时连同 443 一起放行，因为站点常跳转到 https），不含子域名；网址无效时忽略并记警告。只供内置插件使用，用户上传的插件声明了它就无法加载。它不改变地址检查，后者只看插件来源（见 `mt-net`）。
- `config_keys`：插件能读的配置。用户上传的插件即使声明，也读不到 TMDB 凭据和账号设置；值是网址时，其中的账号密码会被去掉。

配置变化后，新的调用使用新配置和新白名单，进行中的调用不受影响。

| 限额 | 缺省 | 上限 |
|---|---|---|
| `resources.memory_bytes`（所有线性内存合计） | 64 MiB | 256 MiB |
| `resources.call_timeout_ms` | 30 秒 | 120 秒 |
| `resources.max_concurrency` | 4 | 16 |
| `net.max_response_bytes` | 8 MiB | 8 MiB |
| `net.timeout_ms` / `net.min_interval_ms` / `net.max_redirects` | 60 秒 / 0 / 5 | 60 秒 / 60 秒 / 20 |
| `cache.max_ttl_secs` | 7 天 | 30 天 |

单次请求最多等用户设置的 `scraper_http_timeout`（默认 10 秒，限制在 1–60 秒），清单的 `net.timeout_ms` 和请求的 `timeout-ms` 只能更短，后者为 0 表示不另设。这项设置每个插件进程都会读，插件自己要读仍须列在 `config_keys` 里。

调用时限从拿到并发名额开始计算，包含等待请求间隔的时间。超时的提示会带上最近一次失败请求的原因。设了较长间隔的插件应把 `max_concurrency` 设为 1，否则并行的调用会耗掉彼此的时限。

用户上传的插件正在执行的调用合计最多占 512 MiB，每个调用按 `memory_bytes` 加 32 MiB（宿主转存数据用）计。超出的调用排队，排队也计入调用时限。各插件是不同的进程，靠 `$MT_DATA_DIR/plugins/cache/.memory/` 里的文件锁合计；文件系统不支持文件锁时，每个进程各算各的。内置插件不计入，也不排队。

插件一次交给宿主的内容最多 16 MiB，写成 JSON 后的返回值也是，超过则调用失败。每次调用最多写 200 行、64 KiB 日志，失败的请求也各算一行，其余只在调用结束时记一条“已省略 N 条”。

缓存在 `$MT_DATA_DIR/plugins/cache/<插件名>/`，每个插件最多 2 万条、256 MiB，随时可以删除。
