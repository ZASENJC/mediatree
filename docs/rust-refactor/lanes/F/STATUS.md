# 车道 F · 前端 状态

> 基线 commit：`7975fff6be395f3505728a189ac67b1c86ff1b74`
> 负责目录：`frontend/**`（其中 `frontend/sdk` 的类型定义归契约负责人）
> 典型角色：实现者
> 关键约束：**改造必须同时兼容 Python 后端**（ADR-001 / 04 §6.1：连不到清单接口时回退到应用壳内置版本），否则不得合入会发布的分支。

## 当前任务卡

| 卡 | 内容 | 依赖 | 负责人 | 状态 | 规模 |
|---|---|---|---|---|---|
| F1 | npm workspaces 重组（shell / sdk / features / extensions，输出布局不变） | B11 | 待指派 | 待开始 | M |
| F2 | `@mediatree/sdk`（FeatureContext、按作用域隔离的缓存、生命周期、下载 URL） | F1、C2 | 待指派 | 待开始 | M |
| F3 | 应用壳（登录会话、导航、主题、清单加载与回退、错误边界、安全点热替换、播放锁定） | F2 | 待指派 | 待开始 | L |
| F4 | 功能包迁移（home → browse → folder → detail → favorites → login → setup） | F3 | 待指派 | 待开始 | XL（每包一张子卡） |
| F5 | 设置面板拆分（备份改用下载 token） | F3、C5 | 待指派 | 待开始 | L |
| F6 | 播放器功能包 + `extension-ass` + `extension-vr` | F3 | 待指派 | 待开始 | XL |
| F7 | 测试迁移（Vitest / RTL / Playwright，摆脱源文本断言） | F1 | 待指派 | 待开始 | L |
| F8 | Android（内置功能包、服务器清单优先 + 回退、CORS） | F3、C5 | 待指派 | 待开始 | M |

## 进展
- 2026-10-21 A0：基线 commit 确定。F 车道 W0 只派 F1，且 F1 依赖 B11。
- 2026-10-21 A0：确认 `backend/app/**` 冻结不影响 `frontend/**`，但冻结期内 `main` 上的前端只接受与后端 drift 同步的修改（06 §7）。

## 验证证据（必须贴实际命令与输出原文，不得概括）
```
（F 车道尚未开工，暂无本车道的验收输出）

基线参考（A0 提供）：
$ cd backend && PYTHONPATH=. python3.11 -m unittest discover -s tests -p 'test_*.py'
Ran 368 tests in 17.849s
OK
```

## 依赖的契约版本 / spec
- contracts：`frontend/sdk` 的类型定义归契约负责人，F2 通过 CCR 提需求
- specs：F1 强依赖 B11（`specs/frontend-inventory.md`：依赖矩阵、单例、localStorage / sessionStorage 键、定时器、播放器资源、`theme.test.ts` 硬编码路径、每文件行数）

## 引用的 DIFF / CCR
- F5 实现 DIFF-003（备份下载改用 `POST /api/download-token` + `?dl=`）
- F6 需保留 AC3 自动转码判定、播放页 `▶` / `⏸` 标题、主题模式（CLAUDE.md 的既有产品约束）
- F7 要把 `theme.test.ts` 的源文本断言逐步改为行为测试，保留主题相关纯函数测试
- F1 完成后 `npm run theme:test` 中的文件路径必须同步调整

## 阻塞
- F1 被 B11 串住。B11 是 W0 第一批，务必按时完成。
- F2 被 C2 串住（TS 类型来自 contracts 生成）。
- F3 之后所有 F 卡串行等待，前端整条链的关键路径是 B11 → F1 → F2 → F3 → F4/F5/F6/F8。

## 下一步
- 第 1 批只派 B11（已在第一批中）。F1 待 B11 完成后再派。
- F1 agent 必须保证 `frontend/dist` 的产物布局与现在完全相同，这是回退兼容的硬要求（05 §7）。
