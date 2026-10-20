# rust/ · MediaTree Rust workspace

> 任务卡：**C1**（建立 Cargo workspace 与 xtask 骨架）
> 基线 commit：`7975fff6be395f3505728a189ac67b1c86ff1b74`
> 结构依据：`docs/rust-refactor/02-architecture.md` 第 6 节；所有权依据 `07-workstreams.md` 第 1 节

这是一个**只放 Rust 代码**的 Cargo workspace。仓库根的 `backend/`（冻结的 Python）、
`frontend/`、`contracts/` 保持原样，互不影响。

## 快速开始

```bash
cd rust
cargo xtask check-all        # 红线检查，CI（G4）跑的就是这一条
cargo test                   # xtask 自身的单元测试
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo deny check             # 需要先 cargo install cargo-deny --locked
```

`cargo xtask` 是 `rust/.cargo/config.toml` 里的 cargo alias（等价于
`cargo run --quiet -p xtask --`），所以不需要额外安装二进制。

## 目录结构与所有者

目录布局是 `02-architecture.md` 第 6 节规定的，**不是随便起的**。每个目录的所有者
车道见 `07-workstreams.md` 第 1 节，同时也是 `Cargo.toml` 里
`[workspace.metadata.mediatree.lanes]` 表的数据来源。

```
rust/
  Cargo.toml          # workspace 根（C 车道）：成员列表、版本、lane 表
  rust-toolchain.toml # 工具链固定（C1）
  deny.toml           # cargo-deny：license 白名单、禁 openssl、禁 fancy-regex（C1）
  xtask/              # 本文件所属的任务运行器（C 车道，C1）
  .cargo/config.toml  # `cargo xtask` alias
  crates/
    contracts/        # C2  路由 DTO、ModuleManifest、事件、错误信封
    storage-api/      # D2  storaged 命令定义
    sdk/              # C3  Module trait、进程内 / UDS 两种运行方式
    mt-ipc/ mt-proc/ mt-net/ mt-fs/ mt-auth/   # C7
    mt-naming/ mt-localmeta/                   # E3
    mt-store/         # D2  只读连接、authorizer、py_json_dumps
  services/
    host/             # C4  PID 1 监管、能力注册、代次、runtime.db
    gateway/          # C5  冻结白名单、UDS 反向代理、SPA 回退
    storaged/         # D3  唯一写者
    plugin-runner/    # E   每个 Wasm 插件一个进程
  modules/            # E 车道，一个模块一个实现者（catalog … updater，共 12 个）
  plugins/            # E 车道：wit/、tmdb/、bangumi/、javdatabase/、examples/
  tools/
    contract-harness/ # A10 双跑对比工具
    fixture-gen/      # A4  夹具媒体生成器
```

**还没建的目录里放的是 `README.md` 占位文件**，写明由哪张卡实现。
`cargo xtask check-owners` 会检查这些 README 仍然存在，也会检查磁盘上的每个
`Cargo.toml` 都在 `[workspace] members` 里——所以不存在"悄悄多出来一个 crate"的情况。

### 为什么 `members` 是显式列表而不是 glob

W0 阶段 workspace 里只有 `xtask`。Cargo 的 glob 成员（`crates/*`）只要匹配到**一个**
没有 `Cargo.toml` 的目录就直接报错：

```
error: failed to load manifest for workspace member `.../crates/*`
Caused by: failed to read `.../crates/*/Cargo.toml`
```

所以占位目录会导致仓库里**每条** cargo 命令都失败。现在的做法是：占位目录只放
README，各卡在自己的提交里**同时**加入 `Cargo.toml` 和 `members` 条目。
漏加会被 `check-owners` 当场拦下。

## xtask 子命令

| 子命令 | 状态 | 依据 | 做什么 |
|---|---|---|---|
| `check-all` | **真实现** | 06 §5 DoD | 依次跑下面 6 项并输出汇总表 |
| `check-deps` | **真实现** | 06 红线 2 | `modules/*`、`plugins/*` 只能依赖 `contracts`、`storage-api`、`sdk`、`mt-*`；用 `cargo metadata` 判定 path 依赖 |
| `check-sql` | **真实现** | 06 红线 3 | 扫描 `rusqlite` 依赖与 SQL 字面量，只允许 `services/storaged`、`crates/mt-store`、`services/host` |
| `check-owners` | **真实现** | 06 红线 1 + 6 | lane 覆盖、workspace 成员一致性、占位 README、模块 crate 根的 `#![forbid(unsafe_code)]` |
| `check-globals` | **真实现** | 06 红线 4 | 扫 `static mut`、`Lazy<Mutex\|RwLock\|DashMap>`、`OnceCell` 等；`// allow-global: <理由>` 例外并在报告中回显理由 |
| `check-public` | **真实现** | 03 §1、ADR-007 | **真读** `contracts/routes.yaml`，比对 11 条 `auth: public` 与 `security.py` 冻结白名单 |
| `check-routes` | **真实现** | 03 §1、ADR-013 | 校验契约结构、axum 路径语法、owner 计数（103 行 / 101 处理函数 / 11 条公开）、以及 `module.json` 的 `routes` 与契约逐条一致 |
| `bundle` | **占位** | G1 / G3 | 校验 `--out` 参数，输出中文"未实现"提示，**exit code 3** |
| `sign` | **占位** | G3 | 校验 `--bundle` / `--key-id`，输出中文"未实现"提示，**exit code 3** |

退出码：`0` 通过，`1` 有 blocking finding，`2` 用法错误，`3` 未实现（占位）。

**warning 分级**：某些缺陷属于别的车道（例如 `contracts/routes.yaml` 里的重复键），
C 卡无权修改。这类问题用 `Report::warn()` 记录，每次运行都打印、计入汇总表、
**不影响退出码**。当前有 5 条这样的 warning，全部是 `contracts/routes.yaml` 的
`responses.200` 重复键，详见 `docs/rust-refactor/lanes/C/C1.md` §2.8。

退出码：`0` 通过，`1` 有 finding，`2` 用法错误，`3` 未实现（占位）。

### `check-public` 怎么读 YAML

`contracts/routes.yaml` 是 A1 手写的 YAML 子集，而本机 `python3.11` **没有 PyYAML**
（`08-verification.md` 第 3 节要求金标工具能在 `python3.11 -I` 下跑）。因此：

- `xtask/src/yaml.rs` 是 `tools/golden/yaml_subset.py` 的**逐行 Rust 移植**，
  支持同样的子集：块映射/块序列、flow `[]`/`{}`、引号与裸标量、`null`/`true`/`false`、
  整数/浮点、仅在空白后的 `#` 注释。不支持锚点、别名、块标量（`|`/`>`）、多文档，
  遇到就**报错而不是猜**。
- 好处是 Rust 与 Python 两个读者看到的内容**不可能**出现偏差；两个读者都拒绝的文件
  会同时失败，而不是一边读成半截。
- 迁移路线：`03-contracts.md` 第 1 节要求最终以机器可读文件为准（A3 产出
  `contracts/openapi.yaml`），届时 `contracts` crate（C2）提供 DTO，`check-public`
  改为比对 Rust 侧的强类型表即可，解析器保留给存量契约。

## 红线与 C1 的边界

| 红线 | C1 的处理 |
|---|---|
| 1 只改本车道路径 | `check-owners` 已落地，lane 表在 `Cargo.toml`；`.github/CODEOWNERS` 目前**不存在**，由 G4 添加，届时 `check-owners` 会同时比对两者 |
| 2 模块互不依赖 | `check-deps` 已落地（负向验证见 `docs/rust-refactor/lanes/C/C1.md`） |
| 3 只有存储层写 SQL | `check-sql` 已落地 |
| 4 不用进程内全局可变状态 | `check-globals` 已落地，含 `// allow-global: <理由>` 例外 |
| 5 外部进程/出网/路径必须走 `mt-proc`/`mt-net`/`mt-fs` | **未在 C1 实现**。依赖 `mt-proc`/`mt-net` 的真实 API（C7），现在写检查只能扫字符串、误报高。留给 C7 与其评审一起落地，登记在 `lanes/C/C1.md` 的"下一步" |
| 6 模块根文件 `#![forbid(unsafe_code)]` | **已在 C1 落地**（`check-owners` 第 4 步）。W0 没有模块 crate，所以现在扫 0 项；负向验证时故意建的模块被正确拦下 |
| 7 不改 `backend/` | 本卡未触碰 |

`rust/xtask/` 自身被排除在 `check-sql` / `check-globals` 的**源码扫描**之外：
检查器必然包含它要搜索的字符串（`rusqlite::`、`static mut`、`Lazy<Mutex<`）和
自测用的夹具片段，扫描自己只会让每条红线报自己。`check-owners` 不依赖任何
needle 字符串，仍然扫描整个 workspace。

## 下一步（不在 C1 范围）

1. C2 落地 `crates/contracts` 后，`check-public` 改为比对强类型白名单表。
2. C7 落地 `mt-proc` / `mt-net` 后，补红线 5 的检查（禁止模块内直接
   `std::process::Command`、`reqwest::Client::new`）。
3. G4 落地 `.github/CODEOWNERS` 与 CI 后，`check-owners` 交叉校验两者，
   `cargo deny check` 进 CI。
4. G3 实现 `bundle` / `sign` 的真实逻辑（本卡的参数契约见 `xtask/src/pack.rs`）。
