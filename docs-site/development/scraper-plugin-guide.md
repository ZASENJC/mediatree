# 刮削器插件开发指南

插件让 MediaTree 能从新的网站取得影片资料。做好的插件是一个 `.zip`，用户在设置里上传就能用。

插件用 Rust 编写，编译成 Wasm。它在隔离的环境里运行：

- 只能访问你在清单里写明的网站，不能访问局域网。
- 不能读写文件，也不能启动其他程序。
- 只负责查资料并返回结果，写入媒体库由 MediaTree 完成。

下面从头做一个电影插件，照着做完就能上传。

## 准备

安装 [Rust](https://www.rust-lang.org/tools/install)，再加上 Wasm 的编译目标：

```bash
rustup target add wasm32-wasip2
```

## 第 1 步：复制示例

```bash
git clone --depth 1 https://github.com/ZASENJC/mediatree.git
cp -r mediatree/rust/plugins/examples/hello-scraper mysite
cp mediatree/rust/plugins/wit/mediatree-scraper.wit mysite/
cd mysite
rm build.rs README.md
```

`mediatree-scraper.wit` 是插件和 MediaTree 之间的接口定义，不要改它。

接下来替换四个文件的内容。

### `Cargo.toml`

```toml
[package]
name = "mysite"
version = "1.0.0"
edition = "2021"

[workspace]

[lib]
crate-type = ["cdylib"]

[dependencies]
serde_json = "1"
wit-bindgen = "0.41"

[profile.release]
opt-level = "s"
lto = true
codegen-units = 1
strip = true
```

### `src/bindings.rs`

```rust
wit_bindgen::generate!({
    path: "mediatree-scraper.wit",
    world: "scraper-plugin",
});
```

### `plugin.json`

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

### `src/lib.rs`

这个例子假设网站有两个地址：`/search?q=片名` 返回候选列表，`/movies/编号` 返回一部影片。换成你要接的网站即可。

```rust
mod bindings;

use bindings::exports::mediatree::scraper::scraper::{
    ApplyFields, Candidate, Episode, Guest, ResolveInput, Resolved, ScrapeContext, ScrapeError,
};
use bindings::mediatree::scraper::host;
use serde_json::Value;

const ID: &str = "mysite"; // 与 plugin.json 的 id 相同
const SITE: &str = "https://api.example.com";
const ONE_WEEK: u32 = 7 * 24 * 3600;

struct Plugin;
bindings::export!(Plugin with_types_in bindings);

/// 读一个地址，先看缓存。网站说没有时返回 None。
fn get(path: &str) -> Result<Option<Value>, ScrapeError> {
    let url = format!("{SITE}{path}");
    if let Some(saved) = host::cache_get(&url) {
        if let Ok(value) = serde_json::from_str(&saved) {
            return Ok(Some(value));
        }
    }
    let response = host::http_fetch(&host::HttpRequest {
        method: "GET".to_string(),
        url: url.clone(),
        headers: vec![("Accept".to_string(), "application/json".to_string())],
        body: None,
        timeout_ms: 0, // 按用户设置的时间，默认 10 秒
    })
    .map_err(ScrapeError::Upstream)?;
    match response.status {
        200 => {}
        404 => return Ok(None),
        429 => return Err(ScrapeError::RateLimited(60)),
        status => return Err(ScrapeError::Upstream(format!("网站返回 {status}"))),
    }
    let text = String::from_utf8_lossy(&response.body);
    let value = serde_json::from_str(&text)
        .map_err(|_| ScrapeError::Upstream("网站返回的内容无法识别".to_string()))?;
    host::cache_put(&url, &text, ONE_WEEK);
    Ok(Some(value))
}

fn text(value: &Value, key: &str) -> Option<String> {
    value[key].as_str().map(str::to_string)
}

/// 把文字放进网址里。
fn encode(text: &str) -> String {
    let encode = |byte: u8| match byte {
        b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
            (byte as char).to_string()
        }
        _ => format!("%{byte:02X}"),
    };
    text.bytes().map(encode).collect()
}

fn find(query: &str) -> Result<Vec<Candidate>, ScrapeError> {
    let answer = get(&format!("/search?q={}", encode(query)))?.unwrap_or_default();
    let movies = answer["results"].as_array().cloned().unwrap_or_default();
    let candidate = |movie: &Value| {
        Some(Candidate {
            source: ID.to_string(),
            source_id: text(movie, "id")?,
            title: text(movie, "title")?,
            original_title: None,
            year: movie["year"].as_i64().map(|year| year as i32),
            media_type: Some("movie".to_string()),
            poster_url: text(movie, "poster"),
            backdrop_url: None,
            overview: text(movie, "summary"),
            score: None,
            raw_json: None,
        })
    };
    Ok(movies.iter().filter_map(candidate).collect())
}

fn movie(id: &str) -> Result<Option<ApplyFields>, ScrapeError> {
    let Some(movie) = get(&format!("/movies/{}", encode(id)))? else {
        return Ok(None);
    };
    Ok(Some(ApplyFields {
        title: text(&movie, "title"),
        overview: text(&movie, "summary"),
        release_date: text(&movie, "released"),
        duration: movie["minutes"].as_i64(),
        cover_remote: text(&movie, "poster"),
        genre: text(&movie, "genre"),
        scraper_source: Some(ID.to_string()),
        source_id: Some(id.to_string()),
        // 下面这些网站没有提供。
        original_title: None,
        actress: None,
        javdb_url: None,
        javdb_score: None,
        javdb_likes: None,
        javdb_thumbnails: None,
        backdrop_url: None,
        tmdb_id: None,
        tmdb_type: None,
        tmdb_season: None,
        tmdb_episode: None,
        episode_title: None,
        episode_still: None,
        bangumi_id: None,
        javdb_id: None,
        scraper_raw: None,
        cast: Vec::new(),
        crew: Vec::new(),
        keywords: None,
        studios: Vec::new(),
        tagline: None,
        status: None,
        content_rating: None,
    }))
}

impl Guest for Plugin {
    /// 手动刮削时列出候选。
    fn search(
        _: ScrapeContext,
        query: String,
        _: Option<String>,
        limit: u32,
    ) -> Result<Vec<Candidate>, ScrapeError> {
        let mut found = find(&query)?;
        found.truncate(limit as usize);
        Ok(found)
    }

    /// 用户选中一个候选后取它的资料。
    fn detail(
        _: ScrapeContext,
        source_id: String,
        _: Option<String>,
    ) -> Result<Option<ApplyFields>, ScrapeError> {
        movie(&source_id)
    }

    /// 自动刮削：依次试 MediaTree 给出的名字，搜到就停。
    fn resolve(_: ScrapeContext, input: ResolveInput) -> Result<Option<Resolved>, ScrapeError> {
        let names = [&input.search_name].into_iter().chain(&input.candidate_names);
        for name in names.filter(|name| !name.is_empty()) {
            let Some(first) = find(name)?.into_iter().next() else {
                continue;
            };
            return Ok(movie(&first.source_id)?.map(|fields| Resolved {
                fields,
                exact_match: false,
                search_match_passed: false,
            }));
        }
        Ok(None)
    }

    // 目前只有内置的 TMDB 用到这两项。
    fn episodes(_: ScrapeContext, _: String, _: i32) -> Result<Vec<Episode>, ScrapeError> {
        Ok(Vec::new())
    }

    fn extras(_: ScrapeContext, _: String, _: String) -> Result<String, ScrapeError> {
        Err(ScrapeError::NotFound)
    }
}
```

## 第 2 步：编译

```bash
cargo build --release --target wasm32-wasip2
```

得到 `target/wasm32-wasip2/release/mysite.wasm`，约 100 KB。

## 第 3 步：打包

`plugin.json` 和 `mysite.wasm` 要直接放在压缩包最外层，不能套一层文件夹：

```bash
cp target/wasm32-wasip2/release/mysite.wasm .
python3 -m zipfile -c mysite.zip plugin.json mysite.wasm
```

用其他压缩软件也可以。

## 第 4 步：检查

上传前可以先用镜像里的工具检查，它和上传时的检查相同：

```bash
docker run --rm -v "$PWD:/plugin:ro" \
  --entrypoint /opt/mediatree/base/bin/mt-plugin-runner \
  zasenjc/mediatree:latest \
  --self-check --manifest /plugin/plugin.json --wasm /plugin/mysite.wasm
```

通过时输出一行插件信息。没通过时，输出以 `plugin-runner:` 开头的原因。

## 第 5 步：上传并试用

1. 在设置的“刮削器”里点“上传插件”，选择 `mysite.zip`。
2. 新装的插件是停用的。列表里会写明它可以访问哪些网站，核对后点“启用”。
3. 在“媒体库”里，把一个媒体库的默认刮削器换成“我的网站”，然后重新扫描。

也可以在影片上点右键，用“手动刮削”试搜索结果。

结果不对时看日志。插件自己写的日志和出错原因都在里面：

```bash
docker logs mediatree 2>&1 | grep mysite
```

修改后，用同一个 `id` 重新上传，会替换原来的版本。更新后的插件也要重新启用。

## 要实现的函数

| 函数 | 什么时候调用 | 返回什么 |
| --- | --- | --- |
| `search` | 手动刮削时搜索 | 候选列表，不超过 `limit` 个 |
| `detail` | 用户选中一个候选 | 这部影片的资料；网站上没有时返回 `None` |
| `resolve` | 自动扫描和重新刮削 | 找到的影片资料；没找到时返回 `None` |
| `episodes` | 目前不会调用 | 空列表 |
| `extras` | 目前只有内置的 TMDB 使用 | `ScrapeError::NotFound` |

候选的 `source` 要写插件的 `id`。`source_id` 由你决定，用户选中后会原样传给 `detail`。

### `resolve` 收到什么

| 字段 | 内容 |
| --- | --- |
| `search_name` | 从文件夹或文件名整理出来的片名，优先用它搜索。 |
| `clean_title` | 去掉年份、清晰度等标记后的片名。 |
| `candidate_names` | 其他可能的名字，例如文件夹名和文件名。 |
| `code` | 番号，没有时是空文本。 |
| `movie_json` | 媒体库里这部影片已有的资料，JSON 格式。 |

### 怎样让结果被采用

`resolve` 返回的两个标记决定 MediaTree 要不要核对片名：

| 标记 | 什么时候设为 `true` | 结果 |
| --- | --- | --- |
| `exact_match` | 按编号等方式确定就是这一部 | 直接采用 |
| `search_match_passed` | 你自己核对过，认为匹配 | 采用；片名对不上时列为“待确认” |
| 两个都是 `false` | 只取了搜索的第一条 | 片名或原名对得上才采用，否则丢弃 |

拿不准时都写 `false`，避免写错资料。

### 资料里可以填什么

`title` 必须填，其余没有就写 `None` 或空列表。

| 字段 | 内容 |
| --- | --- |
| `title`、`original_title` | 片名、原名 |
| `overview`、`tagline` | 简介、宣传语 |
| `release_date` | 上映日期，写成 `2024-05-01` |
| `duration` | 时长，单位分钟 |
| `genre` | 类型，多个用逗号加空格分隔，例如 `剧情, 科幻` |
| `cast`、`crew` | 演员、职员。`name` 必填；演员的角色名写 `role`，职员的职务写 `job` |
| `studios` | 制作公司 |
| `cover_remote`、`backdrop_url` | 封面、背景图的网址 |
| `scraper_source`、`source_id` | 插件的 `id`、影片在网站上的编号。都要填，之后才能按编号重新取资料 |

`tmdb_*`、`bangumi_id` 和 `javdb_*` 是内置刮削器用的，不要填。

::: warning 图片所在的网站也要声明
封面和剧照放在别的域名下时，把那个域名也写进 `permissions.net`，否则图片不会显示。插件启用时才会下载这些网站的图片，停用或删除后不再下载，已经保存的不受影响。

图片必须能直接下载：最大 8 MiB，不能要求登录或特定的来源网页（`Referer`），也不能在内网。跳转到的网站同样要声明。
:::

## 可以使用的功能

都在 `host` 里：

| 函数 | 作用 |
| --- | --- |
| `http_fetch` | 访问网站。会自动跟随跳转，跳转到的网站也要写在清单里。 |
| `cache_get`、`cache_put` | 保存查过的结果，减少请求。用户点“重新刮削”时，`cache_get` 总是返回 `None`。 |
| `log` | 写日志。级别 `2` 是普通信息，`3` 是警告，`4` 是错误。 |
| `config_get` | 读取清单里 `config_keys` 列出的设置。密码和令牌读不到。 |
| `now_unix` | 现在的时间，单位秒。 |

- 不要在插件里等待，`sleep` 会立即返回。需要控制请求频率时，在清单里设置 `net.min_interval_ms`。
- 上传的插件不走系统代理。
- 网站出错时返回 `ScrapeError`，不要返回 `None`。`None` 表示“网站上没有”，MediaTree 会当作查完了。

| 错误 | 什么时候用 |
| --- | --- |
| `Upstream(原因)` | 网站连不上或返回了错误 |
| `RateLimited(秒数)` | 请求太多，过多少秒再试 |
| `Unauthorized` | 网站要求登录或拒绝访问 |
| `InvalidInput(原因)` | 收到的内容没法处理 |
| `NotFound` | 没有找到 |

## `plugin.json` 的字段

| 字段 | 必填 | 说明 |
| --- | --- | --- |
| `schema` | 是 | 固定为 `1` |
| `id` | 是 | 3–64 位小写字母、数字、下划线，字母开头。不能和内置刮削器重名 |
| `kind` | 是 | 固定为 `wasm-plugin` |
| `version` | 是 | 例如 `1.0.0`。最多 64 位字母、数字和 `.` `_` `+` `-` |
| `label` | 是 | 设置里显示的名字，最多 96 字 |
| `description` | 否 | 一行说明，最多 512 字 |
| `supported_media_types` | 是 | 至少一个：`movie`、`tv`、`anime`、`collection`、`jav` |
| `wit` | 是 | 固定为 `mediatree:scraper@1` |
| `entry` | 是 | 压缩包里的 `.wasm` 文件名 |
| `permissions.net` | 否 | 能访问的网站域名，包含子域名。封面所在的网站也写在这里。不写就不能联网。用户启用插件前会看到这份名单 |
| `config_keys` | 否 | 要读取的设置 |
| `cache.max_ttl_secs` | 否 | 缓存最长保留多久。默认 7 天，最多 30 天 |
| `net.min_interval_ms` | 否 | 两次请求至少间隔多久。默认 `0`，最多 `60000` |
| `net.timeout_ms` | 否 | 单次请求最长多久。不写时按用户的设置（默认 10 秒，见[配置参考](/guide/configuration)），写了也不会超过用户的设置 |
| `net.max_response_bytes` | 否 | 单个响应最大多少。默认 8 MiB，也是上限 |
| `net.max_redirects` | 否 | 最多跟随几次跳转。默认 `5`，最多 `20` |
| `resources.memory_bytes` | 否 | 最多用多少内存。默认 64 MiB，最多 256 MiB |
| `resources.call_timeout_ms` | 否 | 单次调用最长多久。默认 `30000`，最多 `120000` |
| `resources.max_concurrency` | 否 | 最多同时处理几个调用。默认 `4`，最多 `16` |

压缩包最大 16 MiB，解压后最大 64 MiB，最多 32 个文件。不能加密，不能有链接，也不能有重名的文件。

## 上传失败时

| 提示 | 原因 |
| --- | --- |
| `plugin.json required` | 压缩包里多套了一层文件夹，或者漏了 `plugin.json` |
| `Plugin entrypoint not found` | `entry` 写的文件不在压缩包里 |
| `Invalid plugin name` | `id` 不符合要求 |
| `Plugin name is reserved` | `id` 和内置刮削器重名 |
| `permissions.net 中的主机 … 无效` | 写了 `nas` 这样的局域网名字，要写完整的域名 |
| `这个插件使用接口 …，需要更新版本的 MediaTree` | `wit` 写错了，或者用户的 MediaTree 版本太旧 |
| `这是旧的 Python 插件…` | 旧格式不能用，需要按本页重写 |
| `Plugin load failed: …` | 试运行没有通过，冒号后面是原因 |

## 从 Python 插件改写

旧的 Python 插件不能安装，需要用 Rust 重写。对应关系：

| Python 版 | 现在 |
| --- | --- |
| `name` | `id` |
| `entrypoint`、`class_name` | `entry`，写 `.wasm` 文件名 |
| `BaseScraper.search()` | `search` |
| `BaseScraper.get_detail()` | `detail` |
| `ScrapeResult` | `ApplyFields` |
| 自己导入 `httpx` 联网 | `host::http_fetch`，并在 `permissions.net` 里写明网站 |

另外要新写 `resolve`，自动刮削用的是它。沿用原来的 `id`，用户上传后就会取代旧插件。
