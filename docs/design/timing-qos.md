# Timing / QoS 契约（A3）

> 状态：设计决策 · 2026-12-17（A3 / `A3-TQ1`、`A3-TQ2`）
>
> 本文定义 RhetSim 的 timing/QoS 基础契约、延迟注入点、仲裁/队列/带宽
> 语义、与 `TimingCoordinator`/`ClockDomain` 的关系、fidelity 默认参数，
> 以及 `FabricQosDesc` 的契约、查询与边界 DMA timed adapter 落点。
> 模型证据义务见
> `docs/architecture/ip-model.md` §3.1（A1），跨 fidelity 比对见
> `docs/design/cross-validation.md`（A2）。

## 1. 分层与所有权

```text
ClockDomain / DomainClock / VirtualClock   时间轴与域内换算（唯一时钟事实源）
        │
        ├── Timeline / Evidence             canonical/observed 事件与 digest
        │
SyncBus / TimingCoordinator                离散事件推进（next_event_ns / advance / take_events）
        │
TimingModel / SharedTimingModel            设备内部 modeled deadline（KPU/AI2D/NPU/…）
        │
QosModel / DeterministicQos                边界或共享资源上的排队/仲裁/带宽/延迟记账
```

- **QoS 不是时间主控**：`QosModel` 不持有可推进的全局时钟，也不调用
  `Clock::advance_to`。调用方用某个 `ClockDomain` 的本地纳秒时间作为
  `arrival_ns`，`plan()` 返回同一时间轴上的确定性 `ready_ns`/分解字段。
- **全局时钟仍由时钟契约拥有**：`SyncBus`/`TimingCoordinator` 决定何时推进；
  设备 `TimingModel::next_event_ns` 暴露下一个 deadline；`QosModel` 只提供
  延迟/带宽/队列/仲裁结果，供边界 timed adapter 转成 deadline。
- **不重复计时**：同一路径只在一个注入点计延迟；若边界已按
  `QosProfile` 注入 fabric latency，下游组件不应再次叠加同一跳延迟。

## 2. Foundation 契约

实现：`foundation/rhetsim-core/src/qos.rs`。

### 2.1 `QosProfile`

| 字段 | 语义 | 缺省 |
|---|---|---|
| `bandwidth_gbps` | 串行化带宽；`0` 表示不限速。沿用平台既有口径：**1 GB/s = 1 byte/ns**，`transfer_ns = ceil(bytes / bandwidth_gbps)` | `0` |
| `latency_ns` | 每请求固定延迟注入 | `0` |
| `queue_depth` | 活跃传输之外允许排队的请求数；`0` 表示无上限 | `0` |
| `arbitration` | `fifo` / `strict_priority` | `fifo` |

`QosProfile::unconstrained()` 对应全零 + FIFO；
`service_ns(bytes) = latency_ns + transfer_ns(bytes)`。

### 2.2 `QosRequest` / `QosCompletion`

- `QosRequest { id, bytes, arrival_ns, priority }`：`priority` 为 0..=255，
  数值越大优先级越高；边界 DMA 请求/端口的 priority 通过 `DmaRequest` /
  `DmaPortDesc` 传入适配器。
- `QosCompletion { id, arrival_ns, start_ns, ready_ns, latency_ns,
  transfer_ns, service_ns, queue_delay_ns }`：完整分解，整数纳秒，无浮点。
- `QosModel` 另提供默认的 `service_completion(request, start_ns)` 与
  `arbitration()` 方法，供在线 timed adapter 复用同一模型的服务分解和
  仲裁策略；`plan` 仍是离线规划/查询 API。

### 2.3 `QosModel` 与 `DeterministicQos` test double

```rust
pub trait QosModel: Send + Sync {
    fn profile(&self) -> &QosProfile;
    fn plan(&self, requests: &[QosRequest]) -> RhetResult<Vec<QosCompletion>>;
    fn service_ns(&self, bytes: u64) -> u64 { self.profile().service_ns(bytes) }
}
```

`DeterministicQos` 的确定性语义：

- **单资源非抢占**：一次服务一个请求，服务时间等于
  `latency_ns + transfer_ns`；完成后才从等待集合选择下一个；
- **到达顺序**：按 `(arrival_ns, 输入顺序)` 入队；同一纳秒到达的请求
  在 FIFO 下保持输入顺序；
- **仲裁**：
  - `fifo`：按 `(arrival_ns, 输入顺序)` 选择最早的等待请求；
  - `strict_priority`：先选最高 `priority`，同级再按
    `(arrival_ns, 输入顺序)`；
- **队列深度**：`queue_depth > 0` 时，活跃请求之外等待数超过深度返回
  `RhetError::Busy`（detail 含 `qos queue overflow`）；并发 `submit_with`
  在锁内先预留容量与到达时间，释放锁后执行目标访问回调，成功才提交；
  回调失败回滚预留且不污染队列/序号，回调可安全重入 adapter；
- **边界时刻**：严格早于活跃完成时刻到达的请求进入等待队列；恰好等于
  完成时刻到达的请求与已有等待请求一起参与下一次仲裁选择；
- **输出顺序**：按完成（`ready_ns`）顺序返回；`queue_delay_ns =
  start_ns - arrival_ns`。

Test double 不模拟动态重排序、优先级抢占、多端口交叉开关或周期精确
NoC；它用于解析/loose 保真下的可复现 timing/QoS 记账与反例测试。

## 3. 延迟注入点

| 注入点 | 位置 | 注入内容 | 时间所有权 |
|---|---|---|---|
| 边界/fabric QoS | `FabricPortBoundary` + `TimedQosAdapter` | `latency_ns`、串行化、排队等待、仲裁顺序；边界 DMA 成功事务经过 timed adapter，boot 与通用路径由 `TimingCoordinator`/`SyncBus` 统一推进 | 返回确定性 `ready_ns` 分解；不改时钟 |
| 组件内部 timing | KPU/AI2D/NPU 等 `TimingModel`/`SharedTimingModel` | 设备内部 compute/memory/queue/backpressure deadline | 组件暴露 `next_event_ns`，由 `SyncBus`/`TimingCoordinator` 推进 |
| Sync/TimingCoordinator | `SyncBus`、`TimingCoordinator` | 不注入延迟，只按最早 deadline 推进并汇总 events | 时间主控；拒绝时间倒退 |
| Timeline/Evidence | `Timeline`、checker | 不注入延迟，只记录 canonical 事件与 digest | 由 run/session 驱动 |

已落地：foundation `TimedQosAdapter` 实现 `SharedTimingModel`，包装
`QosModel` 的在线单服务器状态机——维护 active 请求与等待队列，已完成
历史立即裁剪，不再对全历史重放 `plan`；`next_event_ns` 取 active 的
`ready_ns`，`advance_ns(now)` 处理 `ready_ns <= now`（含等于当前时间）并
以 `take_events()` 报告完成数，`advance_ns` 不得回退时间（时间倒退返回
`RhetError::Internal`，`validate_advance` 提供无副作用预检）。同一 adapter
时间戳下尚未推进时间的请求可重新参与仲裁（strict priority 同刻高优先级
请求正确排序），完成时刻边界到达的请求与已等待请求一起参与下一次选择；
每个请求只 emit 一次 completion，修复 `emitted` 前缀重复/丢失。队列深度
按实际等待数检查，`queue_depth=0` 表示无界；完成结果由
`drain_completions()` 给出。

**流量入口为边界 DMA**：声明 QoS 的 `FabricPortBoundary` 的 DMA 端口
（`DmaPort::with_qos`）只为 `prepare`、IOMMU 翻译、security 检查及目标
访问均成功的事务计费（`TimedQosAdapter::submit_with` 的 admission/commit
语义保证 translation/permission/security/target fault 与 `Busy` 均不进入
adapter 历史；`Busy` 在目标读写副作用前返回）；`write` 要求
`request.len == data.len()`，否则返回 `NotSupported`。有效 priority 来自
`DmaRequest` 覆盖或 `DmaPortDesc.priority` 默认值；`FabricQosDesc.class`
作为声明式 traffic class 标签保留到边界/adapter 并进入 `qos.completion`
detail（不隐式映射 priority）。边界查询和运行时 adapter 共享同一
`QosModel` 实例。

时间推进：boot 路径和通用 deterministic `execute` 路径将 boundary adapter
作为 timed participant 注册到 `TimingCoordinator` / scope 自动 `SyncBus`；
通用 `FreeRunning` scope 通过 `device_poll` / `device_next_event` 按 scope
时钟推进（无 timer 时 fallback shared clock 随 `work-driven tick` 前进）。
完成分解在推进后 drain 为 timeline observed 事件 `qos.completion`；
直接使用 `Realizer` 时仍需调用方显式 `advance_ns`。`SyncBus::advance_to`
先对全部 participant 调用 `TimingModel::validate_advance` 预检，全部通过
后才提交 `advance`；任一预检失败时所有 participant 均未推进且
`current_time_ns` 保持不变。`SyncBus`/`TimingCoordinator`/`Scheduler` 仍是
唯一时间推进者。跨域 MMIO 窗未接
数据路径（v1 FabricPort 无 MMIO 事务流）。查询接口
`qos_profile`/`qos_class`/`qos_plan` 保留。

## 4. 与 `ClockDomain` / `DomainClock` 的关系

- `ClockDomain`（`Sim`/`Mttcg`/`KvmHost`/`Inner`/`Host`）标识时间轴；
  `VirtualClock` 保证单调；`DomainClock` 负责 scope clock 到 domain-local
  时间的有理数换算（`local_ns`）。
- `QosRequest::arrival_ns` 与 `QosCompletion::ready_ns` 必须使用**同一**
  本地时间轴（通常由所属 `DomainClock::local_ns(scope_now)` 得到）。
  `QosModel` 内部不做跨 `ClockDomain` 换算；跨域路径在边界两侧分别换算后再
  调用 `plan`。
- `Timeline` 记录事件时使用 `ClockDomain` 和 `time_ns/domain_time_ns`；
  QoS 分解可作为 timeline detail 或 metrics 输出，不改变 canonical 时间轴
  的单调性。
- `TimingCoordinator` 通过内部 `SyncBus` 驱动 boot-loop/通用路径持有的
  `SharedTimingModel`；fabric QoS 的 `TimedQosAdapter` 在 boot 路径、
  generic deterministic scope（自动 SyncBus）和 generic FreeRunning scope
  （device_poll）均已接入，其 `arrival_ns`/`ready_ns` 与设备 timing 模型
  共用同一 scope 时间轴。
- 时钟权威统一：`SimClock` 是唯一 host-visible 时间轴，realizer 把它作为
  组件 `Clock` 注入所有域（`DomainClock` 的 ratio/frequency 仅为元数据）；
  free-running scope 每轮 slice 后以 guest timer tick 轴同步 `SimClock`
  （guest timer 未推进的暂挂 slice 按 quantum 兜底），boot hooks 的
  `TimingCoordinator`/`exit_time` 也使用 `SimClock`。

## 5. Fidelity 默认参数

| Fidelity | 时间语义 | QoS/延迟默认行为 |
|---|---|---|
| `Functional` (L0) | 无时序（`TimingKind::Untimed`），同步完成 | 不注入延迟；QoS profile 仅用于声明/校验/观测，不改变完成时间 |
| `Analytical` (L1) | 解析式记账，无事件调度 | 使用声明的 `QosProfile`；未声明字段按 §2.1 缺省（`latency=0`、带宽不限、队列不限、FIFO）；`service = latency + ceil(bytes/bandwidth)` |
| `Loose` (L2) | 事件驱动，误差在时间量子内 | 与 Analytical 相同的确定性服务分解；`ready_ns` 可作为 `TimingModel` deadline 交给 `SyncBus`/`TimingCoordinator` |
| `Approximate` (L3) | 近似周期/保守上界 | 在 Loose 基础上允许保守串行化/严格优先级上界；仍使用同一个 `QosProfile` 字段，不引入浮点或随机数 |
| `CycleAccurate` (L4) | 周期精确 | 不由 `DeterministicQos` 提供；须由独立 `QosModel`/设备周期模型实现，并按 A1 提供 `rtl_cosim`/`silicon` 证据 |

KPU/AI2D model provider 按所选 fidelity 推导 `TimingKind`：`Functional` →
`Untimed`，`Analytical`/`Loose` → `Loose`，`Approximate`/`CycleAccurate` →
`CycleAccurate`，不再固定上报 `Loose`。

## 6. `FabricQosDesc` 执行语义落点（`A3-TQ2`）

Manifest 的 `FabricQosDesc` 从 metadata-only 收敛为 foundation profile：

```toml
[boundaries.fabric.qos]
bandwidth_gbps = 8          # 可选；显式 0 被 validator 拒绝
latency_ns = 120            # 可选
class = "best-effort"       # 可选；非空标签，声明式 traffic class
queue_depth = 4             # 可选；显式 0 被 validator 拒绝
arbitration = "strict_priority"  # 可选；fifo | strict_priority
```

落地链路：

1. `FabricQosDesc::qos_profile()` 转为 foundation `QosProfile`（缺省值见
   §2.1）；
2. `Validator` 校验 `bandwidth_gbps != 0`、`queue_depth != 0`、`class`
   非空；
3. `Realizer`/`boundary_plan` 在构造 `FabricPortBoundary` 时调用
   `with_qos_class(profile, class)`，内部创建一个共享 `QosModel` 实例及其
   `TimedQosAdapter`；`DmaPortDesc.priority` 可选地设置 DMA port 默认
   QoS priority；
4. 运行时可通过 `Boundary::qos_profile()` / `Boundary::qos_class()` /
   `Boundary::qos_plan(requests)` 查询声明与确定性规划结果
   （`FabricPortBoundary` 同时提供 `qos_model()` / `plan_qos()` 便捷方法）；
   边界 DMA 成功事务经过 `TimedQosAdapter`（`Boundary::timed_qos()` +
   `DmaPort::with_qos`），boot 与 general 路径经
   `TimingCoordinator`/`SyncBus`/FreeRunning poll 推进，完成分解进入
   timeline/evidence；
5. `ChipletDesc.qos` 仍保持声明/metadata-only（validator 保留
   `chiplet QoS is a declaration only in A7.3b` 警告），待 chiplet 数据面
   接入同一个 `QosModel` 契约。

这样 QoS 的契约、查询与运行时整形统一落点在 **realizer 的
`FabricPortBoundary`**（声明 + 确定性 test double + timed adapter 自动调度
边界 DMA 事务），而不是组件内部或 CLI；组件性能模型仍对自己的内部
timing 负责，跨域 fabric 延迟由边界 profile 统一描述。

## 7. 非目标与后续

- 不做周期精确 NoC/交叉开关、优先级抢占、动态 reorder buffer；
- 不把 QoS 变成第二个全局时钟；时间推进仍由 `SyncBus`/`TimingCoordinator`/
  `Scheduler` 唯一负责；
- 跨域 MMIO 窗未接入 `QosModel`（v1 FabricPort 无 MMIO 事务数据路径）；
  边界 DMA 已接入（见 §3）。后续可用 `ModelTolerance`/`cross_model` 对
  QoS 分解做数值包络校验；
- DmaPort 保持同步完成 API；QoS 仍为确定性时序记账与 `Busy` 反压，不
  改变组件的同步 DMA 返回接口；挂非 `FabricPortBoundary` 的其他 boundary
  DMA 端口的 QoS 归属和 timeline per-domain clock 轴仍为后续项；
- 不改变 `ChipletDesc.qos`、CXL 数据面或 Qemu/SystemC/RTL 外部域的实现状态。

## 8. 决策索引

| ID | 决策 |
|---|---|
| A3-TQ1 | 新增 foundation `QosProfile`/`QosRequest`/`QosCompletion`/`QosModel` 与 `DeterministicQos` test double；单资源非抢占，FIFO/严格优先级，整数服务分解，不拥有时钟 |
| A3-TQ2 | `FabricQosDesc` 映射到 `QosProfile`，契约/查询与 timed adapter 落点在 realizer `FabricPortBoundary` 及边界 DMA（`with_qos_class`/`Boundary::qos_plan`/`timed_qos` + `DmaPort`），boot 与通用路径统一接入 `TimingCoordinator`/`SyncBus`；chiplet QoS 暂留声明 |
