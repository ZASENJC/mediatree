# fixtures/http-corpus · A6 请求语料

> 生成者：A6（契约负责人）　基线 commit：`7975fff6be395f3505728a189ac67b1c86ff1b74`
> 生成脚本：`tools/golden/http_corpus.py` + `tools/golden/http_corpus_server.py`
> 原始记录：`docs/rust-refactor/lanes/A/A6.md`

冻结的 Python 后端被当成黑盒启动，按 `contracts/routes.yaml`（A1）逐条路由构造
normal / boundary / error 三类请求，把**请求**与**响应**原样录下来。Rust 侧和
contract-harness（A10）都以这份语料为准。

## 1. 文件

| 文件 | 内容 |
|---|---|
| `normal.jsonl` | 正常路径（成功响应、空结果也算正常） |
| `boundary.jsonl` | 边界（空串、越界、无字段、幂等重复、未声明的参数……） |
| `error.jsonl` | 错误（400 / 401 / 404 / 405 / 409 / 422 / 500、连接被断开） |
| `manifest.json` | 覆盖统计、状态码直方图、离线审计、每条记录的 seq 索引、文件 sha256 |
| `assets/` | 请求体里用到的输入文件（小 JPEG、假字体、示例插件 zip、示例 .db） |

三种 jsonl **必须合并后按 `seq` 升序回放**：写请求会改变状态，后面的样本依赖前面的写入。

## 2. 一条记录长什么样

```json
{
  "schema": 1,
  "seq": 38,
  "case_id": "catalog.detail.bad-path-param",
  "route_id": "catalog.detail",
  "class": "error",
  "python_handler": "backend/app/main.py:318",
  "contract_row": {"method": "GET", "path": "/api/detail/{movie_id}", "auth": "app",
                   "timeout_ms": 120000, "stream": false},
  "request": {
    "method": "GET", "path": "/api/detail/abc", "path_template": "/api/detail/abc",
    "query": {}, "headers": {"Connection": "close"}, "auth": "app-basic", "body": null
  },
  "response": {
    "status": 422,
    "headers": {"content-length": "156", "content-type": "application/json"},
    "body": {"encoding": "utf-8-json", "text": "{\"detail\":[...]}", "sha256": "…",
             "length": 156, "inline": true, "content_type": "application/json"},
    "error": null,
    "elapsed_ms": 9.4
  },
  "notes": ["**422 样本**：路径参数 int 解析失败"],
  "diffs": [],
  "volatile": [],
  "unordered": false,
  "environment_dependent": false
}
```

字段含义：

- `class`：`normal` / `boundary` / `error`。
- `python_handler`：装饰器所在行（直接抄 `routes.yaml`）。两个 GET+HEAD 处理函数因此各占两行。
- `request.auth`：`app-basic`（管理员 Basic 凭据）或 `none`。
- `response.body.encoding`：
  - `utf-8-json` / `utf-8-text`：`text` 是**原样未归一化**的正文；
  - `binary`：只给 `sha256` + `length`，**不存原始字节**（红线 12）。
- `response.body.inline`：`false` 表示正文超过 512 KiB（或声明为文本却无法按 UTF-8 解码），
  只留摘要。
- `response.status` 为 `null` + `response.error` 非空：请求在传输层就失败了
  （目前只有 `playback.stream.range-inverted`：Python 返回负 `Content-Length`，
  uvicorn 直接断连）。
- `volatile`：两次录制之间**取值会变**的 JSON 路径。语料本身**不做归一化**——
  归一化是 contract-harness 按 `contracts/diff-rules.yaml` 做的；这里只是把
  "哪些字段必须归一化"写成机器可读的清单。
- `unordered`：列表顺序不可复现（`ORDER BY RANDOM()`），对比时只能比集合。
- `environment_dependent`：正文依赖宿主机（系统字体安装、ffmpeg 构建），只能比结构。

## 3. 占位符

请求里唯一允许出现的占位符是 `${DATA_DIR}`（`POST /api/restore` 的 `path`）。
回放方要把它替换成**自己的** data 目录。语料里保留占位符，因为它逐次录制都不同。

## 4. 复现

```bash
# 录制（覆盖本目录）
MT_NET_OFFLINE=1 python3.11 tools/golden/http_corpus.py record

# 覆盖率 / 类别统计
python3.11 tools/golden/http_corpus.py verify

# 可重复性：再录一遍并按结构比对
MT_NET_OFFLINE=1 python3.11 tools/golden/http_corpus.py check
```

必须设置 `MT_NET_OFFLINE=1`，否则脚本拒绝启动（红线 13）。上游全部走
`fixtures/upstream/`（A7）的回放表，`http_corpus_server.py` 在 `import app.main`
之前替换 `httpx` 客户端并禁用 `socket.connect`；进程退出时把命中 / 未命中 /
被拦下的连接数写进 `manifest.json` 的 `run.offline_audit`。

## 5. 数据来源

- 数据库：`fixtures/db/user-state.db`（A5）的副本，每次录制复制到一个新的
  `/tmp/a6-corpus-data-*` 目录，**不写仓库 `data/`**。
- 媒体：`fixtures/media/`（A4），通过 `MEDIA_ROOT=fixtures` 暴露给
  `/api/media/{path}` 与播放接口。
- 凭据：`config.json` 初始**不含**管理员，第一条写请求是 `POST /api/auth/setup`
  （`admin` / `CorpusPass123`）；最后一条 `POST /api/auth/change-password` 把密码
  改成 `CorpusPass456`，此后若还要发 app 请求必须用新密码。

## 6. 已知边界（详见 A6.md）

- `POST /api/update/perform` 没有正常样本：离线拿不到 GitHub release，任何版本号
  都会落到 500。
- `/api/scan` 不带 `media_root` 的"扫全部根"分支没有样本：它是长阻塞请求（F-10），
  会重扫全库并触发整轮刮削。
- `/api/thumbnail/*` 拿不到 200：金标库里 `javdb_thumbnails` 全为空，需要真实
  Javdatabase 详情页。
- `updater.rollback` 的成功分支与"没有可回滚版本"的 400 分支互斥，一次录制只能录一条。
