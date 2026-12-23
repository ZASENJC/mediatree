# 参与开发

产品介绍与部署见 [README](README.md)。项目现状见[架构地图](docs/ARCHITECTURE.md)，全部文档见[文档地图](docs/README.md)。

## 分支

| 分支 | 用途 |
|---|---|
| `main` | 正式版，推送后由 CI 检查 |
| `rust-refactor` | 合入 `main` 之前的集成分支，推送后由 CI 检查 |
| `codex/rust-refactor-w2` | 2026-12-22 的历史快照，不再更新 |
| `codex/win` | Windows 桌面版，独立开发，未合并 |

推送、合并到 `main`、触发发布流程、推送 DockerHub 镜像，都须先得到维护者明确同意。

## 环境

| 工具 | 版本 | 说明 |
|---|---|---|
| Rust | stable（≥ 1.97） | 用 rustup 安装的 cargo，另需 `rustup target add wasm32-wasip2` |
| cargo-deny | 最新 | `cargo install cargo-deny --locked` |
| Python | 3.11 及以上 | 只用来跑 `tools/` 和 `scripts/` 里的脚本，不用装依赖 |
| Node.js | ≥ 22 | 只在 `frontend/` 根目录安装依赖 |
| ffmpeg / ffprobe | — | 运行后端和重新生成夹具时需要，跑现有单测不需要 |

重构文档中的 `/Volumes/STU/…` 是原 Mac 开发机的路径，在其他机器上换成自己的目录即可。

多个工作树并存时，用 `CARGO_TARGET_DIR` 把构建产物放到仓库外。主工作区一次全量测试约占 7–8 GB。

## 检查

提交前至少跑改动涉及的部分。

```bash
# Rust 主工作区
cd rust
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace --no-fail-fast
cargo deny check
cargo xtask check-all
```

下面这些测试启动真实的程序，默认不运行，先编译再跑。需要 PATH 里有 `ffmpeg`。

```bash
cd rust
cargo build --locked --workspace --exclude xtask --bins
cargo test --locked -p host --test end_to_end -- --ignored --skip a_released_application
cargo test --locked -p scan --test installation -- --ignored
cargo test --locked -p updater --test rehearsal -- --ignored   # 更新、失败退回、回滚与断电，约 7 分钟
```

改到 `Dockerfile`、启动过程或模块接口时，再对着镜像完整走一遍：

```bash
docker build -t mediatree:local .
scripts/test-rust-image.py mediatree:local   # 加 --python <旧版镜像> 时，再用同一个数据目录演练换过来和换回去
```

主工作区的命令不覆盖下面这些独立 workspace，改到它们时单独跑。插件测试要用到
`rustup target add wasm32-wasip2`；改 `plugins/support` 时三个插件都要跑。

```bash
cd rust/plugins/bangumi          && cargo test --locked   # plugins/{support,tmdb,javdatabase}、tools/contract-harness 同样
cd rust/plugins/examples/hello-scraper && cargo build --locked --release --target wasm32-wasip2
```

它们各有自己的 `Cargo.lock`。主工作区的依赖变了以后，用 `scripts/check-rust-locks.sh` 核对，加 `-w` 更新。

```bash
# 前端
cd frontend
npm ci --legacy-peer-deps
npm run typecheck && npm test && npm run theme:test && npm run test:scrapers && npm run build
```

契约或差异规则有改动时，再跑 `tools/golden/validate_routes.py`、`tools/golden/validate_diff_rules.py` 和 `tools/golden/check_diff_tests.py`。

`scripts/check-local.sh` 依次运行以上不需要 Docker 的主要检查。

### 对照 Python 版

仓库里没有 Python 版的源码了，它的最后一个版本是标签 `1.1.03`。重新生成金标（`tools/golden/`）、逐接口对比（`tools/parity/`）
和备份互通测试要用到它，先取一份：

```bash
git worktree add --detach ../mediatree-python 1.1.03   # 要逐字重现金标时改用 7975fff
python3 -m venv .venv && . .venv/bin/activate          # Debian / Ubuntu 需要 python3-venv
pip install -r ../mediatree-python/backend/requirements.txt -c ../mediatree-python/backend/constraints.txt
export MT_PARITY_PYTHON=../mediatree-python            # 没有设置时，这些工具会报错并说明怎么取
MT_PYTHON="$PWD/.venv/bin/python" cargo test --locked --manifest-path rust/Cargo.toml -p backup --test roundtrip
```

路由表、公开路由清单和差异登记的校验不需要它：Python 版的路由已经存在 `fixtures/golden/routes/`。

## 提交

- 格式：`<type>(<范围>): <描述>`，重构任务卡的范围写 `车道/卡号`，如 `fix(C/FX-1b): …`。
- 行为、架构或流程有变化时，在同一提交里更新对应文档。
- 不提交 `docker-compose.yml`、`.env`、`data/` 和构建产物。
- 代码边界见 [CLAUDE.md](CLAUDE.md) 的 Architecture 一节。
