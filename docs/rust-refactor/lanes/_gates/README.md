# 门槛报告目录

每个波次结束时，由验证者产出 `lanes/_gates/<wave>.md`（P0 / P1 / … / P6），格式见 [08-verification.md](../08-verification.md#6-门槛报告格式lanes_gateswavemd)。

- `P0`：W0 结束（基线 commit、`routes.yaml` 覆盖 101 个处理函数、金标 sha256 稳定、夹具可重建、harness 自比对零差异、性能基线已记录）。
- `P1`：W1 结束（垂直切片可演示、负载下热替换 catalog 零失败、kill 测试通过、回退正常）。
- `P2`–`P6`：见 [07-workstreams.md](../07-workstreams.md#2-波次总览)。

报告必须由**不是实现者本人**的验证会话出具；结论用“通过 / 有条件通过 / 不通过”。
