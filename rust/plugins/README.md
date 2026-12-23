# 刮削插件

插件是一个 Wasm 组件，实现 `wit/mediatree-scraper.wit` 里的 `mediatree:scraper@1`。它在独立进程里运行，
不能读写文件、不能启动程序，只能访问清单里写明的主机。

| 目录 | 内容 |
|---|---|
| `tmdb` `bangumi` `javdatabase` | 内置插件，随应用发布 |
| `examples/hello-scraper` | 可以照着写的示例，也是运行器的测试件 |
| `support` | 内置插件共用的代码 |
| `wit` | 接口定义 |

## 做一个能上传的插件

1. 编译：

   ```sh
   rustup target add wasm32-wasip2
   cd rust/plugins/examples/hello-scraper
   cargo build --locked --release --target wasm32-wasip2
   ```

2. 打包。`plugin.json` 要放在 zip 的最外层，`entry` 是包里的相对路径：

   ```sh
   mkdir hello && cp plugin.json target/wasm32-wasip2/release/hello_scraper.wasm hello/
   (cd hello && zip ../hello.zip plugin.json hello_scraper.wasm)
   ```

3. 在“设置 → 插件管理”上传 `hello.zip`，点启用，再到媒体库设置里选它。

上传时会试运行一次，通不过就不安装，原来的版本不受影响。新装和更新后的插件都是停用的，要手动启用。
更新时用同一个 `id` 重新上传，只保留最新上传的版本。

压缩包最大 16 MiB，解压后最大 64 MiB，最多 32 个文件。不能有链接、加密的文件、绝对路径、`..`、
反斜杠，也不能有只差大小写的重名文件。

## plugin.json

可以直接照抄的例子：

```json
{
  "schema": 1,
  "id": "mysite",
  "kind": "wasm-plugin",
  "version": "1.0.0",
  "label": "我的网站",
  "description": "从 example.com 查找电影资料",
  "supported_media_types": ["movie"],
  "wit": "mediatree:scraper@1",
  "entry": "mysite.wasm",
  "permissions": { "net": ["api.example.com"] }
}
```

| 字段 | 必填 | 说明 |
|---|---|---|
| `schema` | 是 | 固定为 `1` |
| `id` | 是 | 3–64 位小写字母、数字、下划线，字母开头。不能是 `cache`、内置刮削器的名字（`auto`、`none`、`tmdb_movie`、`tmdb_tv`、`tmdb_collection`、`bangumi`、`javdatabase`）或别名（`tmdb`、`tmdb_movie_search`、`tmdb_tv_search`） |
| `kind` | 是 | 固定为 `wasm-plugin` |
| `version` | 是 | 最多 64 位字母、数字和 `.` `_` `+` `-`，字母或数字开头 |
| `label` | 是 | 设置页显示的名字，一行，最多 96 字 |
| `description` | 否 | 一行，最多 512 字 |
| `supported_media_types` | 是 | 至少一个：`movie`、`tv`、`anime`、`collection`、`jav` |
| `wit` | 是 | 固定为 `mediatree:scraper@1` |
| `entry` | 是 | 组件文件，`.wasm` 结尾 |
| `permissions.net` | 否 | 能访问的主机，默认不能联网。包含子域名；写了端口就只放行那个端口。本机和内网地址一律不行。封面和剧照所在的网站也写在这里，插件启用时才能下载。设置页会列出这份名单 |
| `config_keys` | 否 | 要读取的设置。令牌、密码等敏感设置读不到 |
| `cache.max_ttl_secs` | 否 | 缓存最长保留多久，默认 7 天，最多 30 天 |
| `net.min_interval_ms` | 否 | 两次请求的最小间隔，默认 0，最多 60000 |
| `net.timeout_ms` | 否 | 单次请求的时限。用户设置的 `scraper_http_timeout`（默认 10 秒，1–60 秒）始终是上限，这里和请求里的 `timeout-ms` 只能更短；请求填 0 表示按这个上限 |
| `net.max_response_bytes` | 否 | 单个响应的上限，默认也是最多 8 MiB |
| `net.max_redirects` | 否 | 默认 5，最多 20 |
| `resources.memory_bytes` | 否 | 默认 64 MiB，最多 256 MiB |
| `resources.call_timeout_ms` | 否 | 单次调用的时限，默认 30000，最多 120000 |
| `resources.max_concurrency` | 否 | 默认 4，最多 16 |

内置插件不经过上传，清单里没有 `label`、`description`、`supported_media_types` 和 `wit`。

## 旧的 Python 插件

旧插件不能直接使用。它们留在列表里并注明原因，原来的文件没有删除。请向插件作者索取 Wasm 新版本；
新版本用同一个 `id`，上传后就会取代列表里的旧插件。
