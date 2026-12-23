# Python 冻结期例外修改登记

> 1.2.00 移除了 Python 版，不再新增。

按 [06-collaboration.md](06-collaboration.md#7-python-冻结规则)，冻结期间对 `backend/app/**`、`backend/tests/**`、`docker/entrypoint.sh`、`Dockerfile` 中 Python 部分，以及 `main` 分支前端的任何修改，都必须在本文件登记，并触发对应规格与金标的重新生成。

| 日期 | commit | 级别（安全 / 数据损坏） | 修改内容 | 批准人 | 受影响的 spec / 金标 | 受影响的实现卡 | 重新生成是否完成 |
|---|---|---|---|---|---|---|---|
| 2026-12-22 | `6b4f068`（`main`，发布为 1.1.02；本分支以 cherry-pick 带入） | 安全 | F-04：未设管理员时拒绝全部媒体令牌；F-05：`config.json` 无法读取时锁定登录与建号（503），配置原子写入，账号落盘失败返回 500；DIFF-055：应用包拒绝链接成员 | 用户（ADR-020 R-1） | `specs/auth-gateway.md`、`specs/updater-delivery.md`；DIFF-004、DIFF-006、DIFF-055 的“Python 现状”一栏 | C5、C15、E16 | 不重跑：金标仍以 `7975fff` 为准，这三处的新行为与已批准的 DIFF 一致，按 DIFF 判定；`contracts/routes.yaml` 的行号已同步 |
| 2026-12-23 | `d510fa5`（`main`，发布为 1.1.03） | 数据损坏 | 磁盘掉线、未挂载、目录为空或一次少了一半以上时，扫描不再删除影片记录；设置里的完整镜像更新使用真实的环境变量，保留具名卷和用户、安全、日志、设备设置，新容器很快退出时换回旧容器。代码取自本分支已有的 `scanner.py`、`updater.py`，本分支的 `backend/app` 没有变化 | 用户（2026-12-23） | 无：规格与金标以 `7975fff` 为准，其中已含这些行为 | 无 | 不重跑 |
