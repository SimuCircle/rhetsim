# 功能/性能交叉校验契约（A2）

> 状态：设计决策 · 2026-12-17（A2 / `A2-CV1`）
>
> 本文定义同一 ComponentClass 下不同 fidelity 模型之间的交叉校验语义：
> canonical 事件序列、guarantee 消费、声明式偏差包络（tolerance）以及
> `rhetsim-control` checker 接入。模型证据义务见 `docs/architecture/ip-model.md`
> §3.1（`A1-ME1`）；证据与门禁总览见 `docs/design/evidence.md`。

## 1. 目标

把 functional 模型切换到 analytical/loose/approximate/cycle_accurate
模型时，平台必须能回答两个问题：

1. 外部可观察行为是否一致（MMIO/IRQ/DMA 完成顺序）；
2. 性能模型的数值输出是否落在声明好的偏差包络内。

`Conformance::cross_model(name, exercise)` 对 class 声明的每个 fidelity 执行
同一 workload，收集观测并在全部运行结束后统一校验；`rhetsim-control`
checker 复用同一套比较逻辑。

## 2. 观测契约

### 2.1 Canonical 事件序列

`rhetsim-kit::conformance::CanonicalEvent` 将外部事件归一化为
`kind|target|detail`：

| kind | 来源 | detail 示例 |
|---|---|---|
| `mmio` | conformance `TestPlatform` 的 `mmio_read_*` / `mmio_write_*` 包装 | `write offset=0x128 size=8 value=0x9`、`read offset=0x130 size=8 value=0x...` |
| `irq` | `RecordingIrqSink` 的有效电平跳变（同一电平的重复 raise/lower 归一化） | `raise` / `lower`（target=`irq<num>`） |
| `dma` | 组件通过 `Trace` 发出的 `category = "dma"` 逻辑完成事件 | `complete job=1`、`complete descriptor=0` |

规则：

- 事件按真实发生顺序追加到同一 recorder；时间戳不进入序列（不同 fidelity
  的 modeled time 本来就不同，由 §4 的 tolerance 约束）；
- MMIO 读事件包含读回值，写事件包含 offset/size/value；
- IRQ 只记录有效电平跳变，避免 functional 同步路径与 deferred 路径在重复
  写同一电平时产生伪差异；
- DMA 用逻辑完成事件而不是逐个 bus transaction：perf 模型可能不真实搬运
  数据，但必须按相同顺序报告完成；
- 带 `ADDRESSABLE` 或 `IRQ_SOURCE` 能力的 class 在 `cross_model` 中必须
  产生至少一个 canonical 事件；
- 比较采用精确序列相等：`compare_canonical_events` 报告首个分歧索引与
  长度差异，不做模糊匹配。

`rhetsim-kpu-k230`、`rhetsim-k230-ai2d`、`rhetsim-npu-selfdef` 在成功完成
一个 job/descriptor 时发出 `dma` 完成 trace；functional 与 perf 设备都通过
各 factory 注入 `Trace`。

KPU 另有一条生产 trace oracle：functional `Kpu` 为每个成功作业记录
`KpuJobTrace`（程序快照、512 B tensor 表与功能步数），并在功能 boot 的
`--kpu-perf-report` 中经共享 `analyze` 重放核对，报告
`verification.source = "functional"` 且要求 `functional_steps == replay_steps`；
性能设备继续使用同一模型 API 的 `replay_job`（报告 source 为
`"performance"`），两侧共享 `MAX_PROGRAM_BYTES` 与步数预算常量。

### 2.2 Model guarantees 消费

`CrossModelObservation` 记录每个 unit 的 `unit` 标识、fidelity 对应的
model 名、`io_contract` / `preserves_invariant_metrics`、canonical 事件
可比性（`canonical_events_comparable`，由运行时执行模式决定）、事件序列、
invariant metrics、全部 metric 值与 tolerance 声明。运行时按 unit 拆分
observation；`compare_cross_model_observations` 先按 `unit` 分组，再在组内
比较，因此不同 unit 的 metric / model 同名不会互相覆盖或串用 tolerance。

| guarantee | 消费方式 |
|---|---|
| `io_contract = true` | 在同一 unit 组内且该组所有 observation 都 `canonical_events_comparable = true` 时，与第一个 `io_contract = true` 的基线模型做 canonical 事件序列精确比较；否则跳过 canonical 规则 |
| `preserves_invariant_metrics = true` | 在同一 unit 组内与第一个 `preserves_invariant_metrics = true` 的基线比较所有 invariant metrics；`false` 跳过 |
| `latency_modeled = true` | 至少一个纳秒 unit 的 metric 必须非零 |
| `deferred_completion = true` | exercise 必须推进过 modeled time（`clock.now_ns() > 0`），且结束后不能遗留 pending timing event |

## 3. 声明式偏差包络（tolerance）

`ModelDesc.tolerances: Vec<ModelTolerance>` 声明非 invariant metric 相对同一
class 中某个引用模型的允许偏差：

```rust
pub struct ModelTolerance {
    pub metric: String,
    pub reference: String,
    pub relative_pct: u32,
    pub absolute: u64,
}
```

判定公式（整数、无浮点）：

```text
diff    = |actual - reference_value|
allowed = absolute + ceil(reference_value * relative_pct / 100)
pass    = diff <= allowed
```

`check_models` 在准入阶段校验：

- `metric` / `reference` 非空，`reference` 不能是模型自身；
- `reference` 必须存在于同一 class 的 model 列表中；
- 双方模型都必须声明该 metric，unit/kind 一致；
- tolerance 只能用于非 invariant metric；invariant metric 始终精确比较。

内置性能模型的声明：

| class | 模型 | tolerance |
|---|---|---|
| KPU | `performance` (loose) | `last_duration_ns` 对 `performance-analytical` 精确（0%/0） |
| KPU | `performance-accurate` (approximate) | `last_duration_ns` 对 `performance` 允许 100% |
| AI2D | `performance` (loose) | `last_duration_ns` 对 `performance-analytical` 精确（0%/0） |
| AI2D | `performance-accurate` (approximate) | `last_duration_ns` 对 `performance` 允许 100% |
| NPU | `loose` | `total_duration_ns` 对 `analytical` 精确（0%/0） |
| NPU | `approximate` | `total_duration_ns` 对 `loose` 允许 100% |

Approximate 模型把 compute 与 memory 串行化为保守上界，`compute + memory`
相对 `max(compute, memory)` 的偏差上界为 100%；analytical/loose 参数与
overlap 行为相同，因此声明精确相等。这些 envelope 只描述模型间相对
偏差，不代表已校准或与 silicon/RTL 的证据（证据义务见 A1）。

## 4. 失败分类与 checker 接入

Kit 返回 `CrossModelFinding { rule, detail }`，规则名：

| rule | 含义 |
|---|---|
| `cross_model_canonical_event` | canonical 事件序列/长度不一致 |
| `cross_model_invariant_metric` | invariant metric 缺失或数值不一致 |
| `cross_model_tolerance` | 非 invariant metric 超出 tolerance 或缺少 metric/model |

`Conformance::cross_model` 在任一 finding 存在时失败，detail 包含全部规则
与模型名/数值。`tests/components/perf-kpu`、`perf-ai2d`、`accel-npu` 的
conformance 覆盖正向工作负载以及 canonical 分歧与 tolerance 越界反例。

`simulator/rhetsim-control/src/checker.rs` 提供：

- `cross_model_violations(&[CrossModelObservation]) -> Vec<Violation>`：把
  finding 映射到标准 `Violation`（rule 同上，detail 保留差值信息）；
- `CrossModelChecker`（实现 `Checker`）：`Off` 跳过，`Warn` 记录并通过，
  `Fail` 记录并返回 `CheckerViolation`；其 violations 可直接交给
  `CheckerBundle::from_violations` 写入 `checker.json`，沿用现有 Fail 门禁
  与 `summary.by_rule`。

运行时接线（`--cross-model`）：`rhetsim` 提供独立的多趟运行入口
（默认关闭），先将文档按 catalog 完整展开（含 component companions、
composite 子域与 `slot_templates`），再对声明多 fidelity 的 unit kind
逐档重跑同一 workload；每趟只给声明该 fidelity 的类应用 override，并按
unit 收集 observation：`CanonicalEventRecorder`（trace 类别 `dma`/`mmio`/
`irq` 翻译为 canonical 事件，`ComponentBuildCtx::trace` 携带 qualified unit
id）按 unit 归集事件，platform 指标按 unit 分别记录，模型名 / guarantees /
tolerances 直接取该 unit 实际 resolved fidelity 的 `ModelDesc`。v1 运行时
`trace` 事件（含 KPU/AI2D/NPU 的 `dma` 完成事件、UART/PLIC）仍是 canonical
序列来源；MMIO 总线级 tap 未接线。

执行模式决定 canonical 规则是否适用：只有确定性运行（所有相关 scope 为
`Deterministic`、无 free-running/MTTCG scope、无 KVM backend、无
non-deterministic 模型声明）才比较 canonical 事件序列；FreeRunning /
HostDriven / KVM / MTTCG 运行只比较 invariant metrics 与 tolerance。
`checker.json` 的 `cross_model.rules` 只列出实际应用的规则。

全部趟次结束后 `CrossModelChecker` 按 `--checker` 模式比较；`Fail` 模式
同样先写出 `checker.json` 与 metrics，再以总 violation 数（包含内存检查
与 cross-model）非零退出。所有趟的内存检查 violation 去重合并；每趟
metrics 分别写为 `metrics-pass-<n>-<fidelity>.json`，根 `metrics.json`
保留首趟以兼容现有 evidence 布局。`checker.json` 带 `cross_model` 摘要段
（qualified `unit:model` 列表 + 实际应用规则）与稳定 digest，evidence
写入 `./rhetsim-runs/<name>-cross-model/`。`--cross-model` 与
`--dry-run`/inspect 选项、显式 fidelity/model override 互斥；quick mode
显式拒绝 `--cross-model` 与 fidelity/model override，`rhetsim-test` 继续
拒绝 `--cross-model`。

## 5. 决策索引

| ID | 决策 |
|---|---|
| A2-CV1 | canonical MMIO/IRQ/DMA 事件序列 + guarantee 消费 + `ModelTolerance` 偏差包络；conformance 与 control checker 共用 kit 比较逻辑 |
