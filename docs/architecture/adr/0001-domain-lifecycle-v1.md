# ADR 0001 — Domain 生命周期契约 v1 实施范围

- **状态：** Accepted
- **日期：** 2026-12-25
- **相关：** [`domain-execution-boundary-contract.md`](../domain-execution-boundary-contract.md)
  §2 I9、§5.6、§5.7；评审条目 ARCH-M3 / ARCH-M10；统一计划批次 B5 决策 D5-A。

## 背景

冻结契约的 I9 规定：

> 父拥有子；realize 自底向上，reset/unrealize 自顶向下；断电 MUST NOT
> 销毁 Domain。

当前实现只覆盖了部分生命周期路径：Domain 树与执行作用域已按 `DomainPlan`
建立，但 `Platform` 的 reset 只触及目标域自身及其边界，没有后代遍历；
运行时也没有显式的 Domain unrealize 路径。与此同时，冻结错误模型要求的
`NoWakeSource` 与 `InFlight` 尚未在统一错误类型中提供。

本 ADR 采用 **维持冻结契约（D5-A）**：不修改 I9 的所有权与顺序要求，只明确
v1 的最小可验证实施范围，供后续批次（B9）落地；本 ADR 不包含实现本身。

## 决策

### 1. I9 契约保持不变

父 Domain（根域由 Platform 拥有）拥有子 Domain。任何生命周期操作 MUST
从拥有者沿 Domain 树协调：

- **realize 自底向上**：子 Domain 的 realize 必须先于父 Domain 的生命周期
  完成；Platform 可以自上而下建立元数据、路径、作用域和总线，但对外报告
  “Domain 已 realize”时，其子树 MUST 已完成 realize。
- **reset / unrealize 自顶向下**：对父 Domain 发起 reset 或 unrealize 时，
  MUST 先处理父 Domain，再按确定性顺序处理后代；不得跳过嵌套域或
  composite 子域。
- **断电不销毁 Domain**：`Off` / `Suspended` 只改变电源与执行状态并
  quiesce 相关边界；Domain 元数据、子域、边界和地址映射 MUST 保留，之后
  可以重新上电。

所有权不随执行绑定改变：`Inherit`、`Local(_)`、`Passive` 都只是
ExecutionScope 绑定方式，不改变父 Domain 对子 Domain 的生命周期所有权。

### 2. v1 最小范围

v1 的可观测范围限定为已由 Realizer 创建的 Domain 树：

- **Domain 树**：根域、任意深度嵌套域、composite 展开产生的子域。
  路径与成员解析一律使用规范 `DomainPlan.path`（与 B5 ARCH-H1 一致）。
- **reset 级联**：对非根或根 Domain 发起 reset 时，先 reset 目标 Domain，
  再按 DomainPlan 的确定性顺序 reset 其全部后代。触及的 Platform-owned
  Boundary MUST 先 quiesce、排空在途事件，再 reset 共享状态；后代 reset
  不销毁 Domain，不改变电源所有权规则；`always_on` 仍按既有规则约束断电。
- **unrealize 子树**：提供显式 Domain-unrealize 操作，拒绝根域并返回
  `NotSupported`（根域销毁属于 Platform teardown，不在 v1 运行时 API 内）；
  对非根 Domain 按“目标域先、其后代按确定性顺序”遍历：停止绑定作用域、
  调用单元/复合体的 unrealize 生命周期、标记 Domain 为已 unrealize。
  unrealize 后再次访问该 Domain、重置或再次 unrealize MUST 失败；
  重复 unrealize 不得部分成功。
  Platform-owned Boundary 不随 Domain unrealize 销毁；Composite-owned
  Boundary 随其所有者 Composite 的 unrealize 处理。
- **power-off 不级联销毁**：断电目标域只影响目标域的电源与作用域状态，
  MUST NOT 删除目标域、后代域、Boundary 或元数据；后代电源状态改变需显式
  的 PowerManager 动作或授权请求。
- **realize 顺序**：I9 要求 realize 自底向上。现有实现按 `DomainPlan`
  规范顺序（父先子后）建立元数据、作用域与边界规划，并逐域 realize；
  这一实现顺序作为已知差异在 B9 对齐。v1 以对外可观测的生命周期顺序为准：
  子域 realize MUST 先于父域 realize 完成；父域 reset/unrealize MUST 先于
  子域。实现可把元数据构建与单元 realize 分离，但不得改变路径、作用域或
  边界绑定的可观测语义。

### 3. 错误模型

沿用冻结错误模型，并在 `RhetError` 中补齐以下变体；两者均 MUST 可观测
（timeline/日志）且 MUST NOT 静默改变状态：

- **`NoWakeSource`**：域或 PowerDomain 的唤醒/上电路径要求可用唤醒源，
  但声明中没有可用的 wake channel 或唤醒源尚未绑定。v1 的 wake 声明仍按
  现有“仅声明”规则校验；该错误用于需要实际唤醒推进的路径。
- **`InFlight`**：存在尚未完成的异步边界/单元操作，当前 reset 或 unrealize
  被拒绝；调用方等待或取消在途操作后重试。它与表示并发所有权冲突的
  `Busy`、表示状态机非法的 `InvalidState` 区分。

其余错误映射保持既有约定：非法状态 `InvalidState`，并发转换 `Busy`，
目标域断电 `TargetOff`，跨域协议违例 `ProtocolError`。

### 4. B9 落地与验证

本 ADR 之后，B9 至少实现并覆盖：

1. parent-reset-with-children：父域 reset 触发后代 top-down 顺序与边界
   quiesce/reset 的测试，覆盖嵌套域与至少两层后代；
2. unrealize 子树：非根 Domain 的 top-down unrealize、根域拒绝、已
   unrealize 后的拒绝与 power-off 不销毁 Domain 的测试；
3. `NoWakeSource` / `InFlight` 的实际返回路径或明确的错误映射测试；
4. 更新 `docs/status/coverage.md` 与 conformance 覆盖条目。

### 非目标

- 不新增 wake channel 运行时行为、热插拔 slot 语义或 CXL/ARM 等外设能力；
- 不定义根 Domain 的运行时 teardown API；
- 不改变 Boundary 两侧模型、执行作用域模式或冻结契约的其余不变量。
