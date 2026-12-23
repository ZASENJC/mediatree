# 新旧两版对比

把冻结的 Python 版和 Rust 版放进同一个临时目录，用同一份数据、媒体和上游录制启动，发同样的请求，
比较响应和数据库。两边都不访问外网，只监听 `127.0.0.1`，结束后全部清理。

```bash
export CARGO_TARGET_DIR=…                      # 可选
<装好后端依赖的 python> tools/parity/corpus.py --report out/parity
```

| 文件 | 作用 |
|---|---|
| `corpus.py` | 回放 `fixtures/http-corpus`（250 条），由 `rust/tools/contract-harness` 比较 |
| `expected.yaml` | 允许出现的差异：哪个请求、哪些字段、新版必须怎样回答、对应哪个已批准的 DIFF |
| `judge.py` | 按上面的清单判定。没写到的差异、写了却没出现的差异，都算不通过 |
| `world.py` | 构建、准备数据、启动和停止两边 |
| `upstream.py` | 给录制里没有的搜索补上固定回答，让整库刮削能跑完 |

报告目录里有 `verdict.txt`（结论）、`report.html`（逐条明细）和两边的日志。
