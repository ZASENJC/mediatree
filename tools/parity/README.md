# 新旧两版对比

把冻结的 Python 版和 Rust 版放进同一个临时目录，用同一份数据、媒体和上游录制启动，发同样的请求，
比较响应和数据库。两边都不访问外网，只监听 `127.0.0.1`，结束后全部清理。

```bash
export CARGO_TARGET_DIR=…                      # 可选
<装好后端依赖的 python> tools/parity/corpus.py --report out/parity     # 逐接口对比，约 15 分钟
<装好后端依赖的 python> tools/parity/roundtrip.py --report out/roundtrip # 新旧两版轮流使用同一份数据
```

加 `--no-build` 沿用上次的构建，源码在那之后改过就报错（只运行 `cargo build` 不会更新 `parity-app`）。`corpus.py --only recorded|first_run|extra` 只跑一组；
`--self` 让 Python 和自己比较，用来确认差异不是对比方法造成的。

Python 版只用到 `backend/` 这一个目录。仓库里没有它时，用 `MT_PARITY_PYTHON` 指定一份源码：

```bash
git worktree add ../mediatree-python dca8b02  # 1.1.02，对比用的冻结版本
pip install -r ../mediatree-python/backend/requirements.txt -c ../mediatree-python/backend/constraints.txt
export MT_PARITY_PYTHON=../mediatree-python
```

| 文件 | 作用 |
|---|---|
| `corpus.py` | 三组请求：录制的 `fixtures/http-corpus`、全新安装、补充的边界情况。由 `rust/tools/contract-harness` 比较 |
| `cases.yaml` | 手写的补充请求：Range、令牌过期、字幕编码、特殊字符文件名、错误参数、备份恢复 |
| `supplement.py` | 把 `cases.yaml` 变成语料，再按 `contracts/routes.yaml` 给每条路由生成不登录、错误方法、非法编号和非法正文的请求 |
| `roundtrip.py` | 旧→新→旧、新→旧→新，核对进度、收藏、标签、分类、密码、改名、封面和备份 |
| `expected.yaml` | 允许出现的差异：哪个请求、哪些字段、新版必须怎样回答、对应哪个已批准的 DIFF |
| `judge.py` | 按上面的清单判定。没写到的差异、写了却没出现的差异，都算不通过 |
| `pending.yaml` | 已经决定要修、还没修好的差异。单独列出，仍算不通过 |
| `world.py` | 构建、准备数据、启动和停止两边 |
| `upstream.py` | 给录制里没有的搜索补上固定回答，让整库刮削能跑完 |

每组的报告目录里有 `verdict.txt`（结论）、`report.html`（逐条明细）和两边的日志。
`judge.py <报告目录>` 可以在改过清单后重新判定，不用重跑。

## 以哪份清单为准

一处差异能不能放行，以 `expected.yaml` 为准。`contracts/diff-rules.yaml` 说明每个 DIFF 的适用范围和理由，
它的 `require` 大多是文字，程序执行不了；`contract-harness` 只用其中的归一化、数据库对齐和三条能执行的规则。
`judge.py` 会检查两边的编号：`expected.yaml` 引用的 DIFF 必须在 `diff-rules.yaml` 里有规则，
并且在 `09-diff-registry.md` 里已批准，否则直接报错。

两边先后处理同一个请求，写下的时间会差几秒，`judge.py` 把相差五秒以内的算作相同。
