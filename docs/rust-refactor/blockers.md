# 跨车道阻塞登记

阻塞解除后不要删除对应行，把状态改为“已解决”，并写明解决方式。

## W2 接手入口

**依赖审计** 于 2026-12-22 在 `4007b0f` 复验未通过。进入 W2-1 前需重新通过 `cargo deny check`。详见[复验及两份未合入补丁的恢复说明](snapshots/2026-12-22/README.md)。

**A9c** 已通过内容评审，须解除未获豁免的宿主 `wiring` 测试失败才可合入。**FX-5a** 因提供方额度中断，须从保留了未提交修改的原工作树续作，最早重试时间为 2026-12-03 14:45 UTC。进度和证据入口在[全局看板](lanes/BOARD.md)，关闭条件在[阶段交接](HANDOFF-2026-11-28.md)。

**FX-1b 的 R3-01 已经独立签署关闭。** `6dd5574` 对 `423e80d` 的复评确认，已知离线模块在压缩许可忙时也能在 1 秒内返回 `503` 响应头。真实宿主发布与故障发现由 FX-1c / P2 联验。[专项签署报告](lanes/C/FX-1b.review.md)

## W0 历史登记

| # | 登记日期 | 被阻塞方（车道/卡） | 阻塞方（车道/卡/人） | 需要什么 | 期望解决时间 | 状态 | 解决方式 |
|---|---|---|---|---|---|---|---|
| 1 | 2026-10-21 | 全部 W0 卡 | 用户 / 总协调（A0） | 确定基线 commit：工作区里 `scanner.py`、`updater.py`、`config.py` 和三个新测试文件的修改尚未提交 | W0 开始前 | 已解决 | 2026-10-21 用户批准方案 B：把 backend 改动、三个新测试、`docs/**`、`CLAUDE.md`/`AGENTS.md` 以及 `.codex/` 的删除合并为一次本地提交 `7975fff`（未推送），`rust-refactor` 从该 commit 拉出。基线测试 `Ran 368 tests / OK`。`.workbuddy/` 保持未跟踪。详见 [00-decisions.md](00-decisions.md#adr-011-基线-commit-已确定a0-完成) |
| 2 | 2026-10-21 | A7（上游录制，TMDB 部分） | 用户 | 原判断有误（见下），实为：TMDB 令牌不在 `.env`，而在运行期配置 `data/config.json` 的 `tmdb_access_token` | 已解决 | 已解决 | **前提更正**：登记时只核对了 `.env`（仅 `AUTH_USER`/`AUTH_PASS`），漏查运行期配置。A7 发现 `data/config.json` 中 `tmdb_access_token` 非空（239 字符，JWT 形态），总协调核实：`data/` 已在 `.gitignore` 第 1 行、该文件未被跟踪、306 个 commit 的历史与 9 个 worktree 已跟踪文件均无该令牌、实测 `GET /3/configuration` 返回 200。2026-10-21 用户授权 A7 通过 `MTREC_TMDB_TOKEN` 环境变量使用该令牌真实录制 TMDB，要求：默认不读 `data/config.json`、脱敏失败即中止、`MANIFEST` 中只出现长度与 sha256 前 8 位。 |
| 3 | 2026-10-21 | A1 的 `xtask check-routes` 验收项 | C1（尚未开工） | `xtask` 在 C1 才建立，A1 无法执行该验收命令 | C1 完成后补跑 | 已解决 | **2026-12-22 补记**：C1 已提供 `xtask check-routes`，随 `cargo xtask check-all` 在 `d88ae2f` 上执行通过。以下是当时的处理：2026-10-21 用户批准：A1 的验收降级为「自带脚本校验 + 在 STATUS 中明确标注 `xtask check-routes` 未执行，依赖 C1」，C1 完成后由 C1 的 agent 把该校验移植为 xtask 子命令并回填 A1 的 STATUS。不许把未执行的写成已通过 |
