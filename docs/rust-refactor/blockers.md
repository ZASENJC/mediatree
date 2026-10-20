# 跨车道阻塞登记

阻塞解除后不要删除对应行，把状态改为“已解决”，并写明解决方式。

| # | 登记日期 | 被阻塞方（车道/卡） | 阻塞方（车道/卡/人） | 需要什么 | 期望解决时间 | 状态 | 解决方式 |
|---|---|---|---|---|---|---|---|
| 1 | 2026-10-21 | 全部 W0 卡 | 用户 / 总协调（A0） | 确定基线 commit：工作区里 `scanner.py`、`updater.py`、`config.py` 和三个新测试文件的修改尚未提交 | W0 开始前 | 已解决 | 2026-10-21 用户批准方案 B：把 backend 改动、三个新测试、`docs/**`、`CLAUDE.md`/`AGENTS.md` 以及 `.codex/` 的删除合并为一次本地提交 `7975fff`（未推送），`rust-refactor` 从该 commit 拉出。基线测试 `Ran 368 tests / OK`。`.workbuddy/` 保持未跟踪。详见 [00-decisions.md](00-decisions.md#adr-011-基线-commit-已确定a0-完成) |
| 2 | 2026-10-21 | A7（上游录制，TMDB 部分） | 用户 | 在仓库根目录 `.env` 中写入 `TMDB_ACCESS_TOKEN`（**不要贴在对话里**）。当前 `.env` 只有 `AUTH_USER` / `AUTH_PASS`，`tmdb_access_token` 为空，TMDB 请求无法录制 | W1 开始前（不阻塞 A7 的其余工作） | 待解决 | — A7 已按用户决定先开工：Bangumi / Javdatabase 先录真实响应，TMDB 部分留占位并在 STATUS 中标记“待令牌补录” |
| 3 | 2026-10-21 | A1 的 `xtask check-routes` 验收项 | C1（尚未开工） | `xtask` 在 C1 才建立，A1 无法执行该验收命令 | C1 完成后补跑 | 已被用户决定降级 | 2026-10-21 用户批准：A1 的验收降级为「自带脚本校验 + 在 STATUS 中明确标注 `xtask check-routes` 未执行，依赖 C1」，C1 完成后由 C1 的 agent 把该校验移植为 xtask 子命令并回填 A1 的 STATUS。不许把未执行的写成已通过 |
