# Power / Clock / Reset 设计决策

> 状态：设计决策 · 2026-12-15
>
> 本文是 Power/Clock/Reset 子系统的**决策与契约记录**；具体状态机实现见
> `rhetsim-kit` 的 PowerManager/scope 实现。
>
> 相关文档：`docs/design/cpu.md`、`docs/design/hotplug.md`、
> `docs/design/evidence.md`、`docs/architecture/domain-execution-boundary-contract.md`、
> `rhetsim-dev-platform:docs/status/roadmap.md`（A5）。

## 1. 范围与目标

- 时钟模型：ClockDomain、确定性/observed、timebase frequency；
- reset 作用域：unit / domain / platform、FLR、snapshot；
- power domain 模型：状态机、initial power、always_on、grants；
- Power/Reset 总线：声明 vs 运行时；
- wake source：Channel wake；
- Suspend vs Off；
- 失败/恢复策略。

v1 的目标是 **功能正确、确定性、可校验**；clock gating/变频/PMIC/RTC
等硬件细节以后和 timing model 一起做。

## 2. 时钟模型（CL1）

- 每个 ExecutionScope 有 `ClockDomain`：
  - Deterministic → `Sim`；
  - FreeRunning → `Inner`；
  - HostDriven → `KvmHost`；
  - host 时间 → `Host`。
- Sim/Inner 使用**确定性虚拟时钟**；KvmHost/Host 是 observed（见
  `docs/design/evidence.md` TL1）。
- **per-domain clock（CL2）**：每个非 Passive Domain 拥有从绑定 scope 派生的
  `DomainClock`：引用 scope 的 ClockDomain，并可声明 `ratio_num/ratio_den`
  与可选 `frequency_hz`；默认 1/1。共享同一 scope 时间轴的多个 Domain 可以
  有不同的时钟引用；`DomainClock.local_ns(scope_ns)` 做确定性换算。Passive
  Domain 无时钟。组件拿到按 Domain 分离的 `Clock` 句柄（声明了 domain clock
  时），不共享可变时钟。
- timer component 拥有 timebase frequency；CPU 只消费 `TimeSource` 的
  ticks（见 `docs/design/cpu.md` T1）。
- v1 **不做** per-domain clock gating、动态变频、clock tree。
- 设备 timing model 使用 clock/ns budget；以后和 timing model 扩展。

## 3. Reset 作用域（RS1）

三个作用域 + FLR：

### 3.1 unit reset

- `Unit::reset`：组件状态回架构 reset；
- 由 domain reset/power-on 调用，或组件特定 reset；
- 不单独作为用户命令（FLR/device reset 除外）。

### 3.2 domain reset / power-on reset

- 停 scope → reset units → 重新 start scope → 应用该域 initial
  power/execution；
- `BootSequencer::Reset { domain }` 走这条；
- 其他 domain 不受影响。

### 3.3 platform reboot

- 所有 domain/slot/boundary 回 manifest 初始状态；
- boot sequence 重跑；
- hotplug 设备移除（`docs/design/hotplug.md` REBOOT-R1）；
- 开新的 evidence generation。

### 3.4 FLR（reset 作用域权威定义）

- PCIe function 级 reset，走 `PcieFunctionRouting`；
- 只失效该 function 的 guest 可编程 config/BAR/MSI-X/DMA/IRQ remap 与在途
  DMA；manifest 编程的静态 IRQ route/sink line 保留，FLR 后仍可投递；
  设备复位清空状态与 command/MSE（含 DPU VF virtio）；
- 不 reset domain/harts/slot；其他子系统的 FLR/reset 条款只引用本节；
- IR route 失效的实现细节见 `docs/design/interrupt.md` IR1。

### 3.5 snapshot restore

- 恢复状态，**不是 reset**；
- 需要版本/兼容检查；
- 不触发 unit/domain reset 的副作用。

## 4. Power domain 模型（PM1）

- `DomainPowerState`：On / Off / Suspended / Error / Resetting /
  Transitioning。
- `always_on`：不能被 peer 关电。
- `initial_power`：manifest 初始状态。
- power grants：授权 peer/guest 请求。
- 电源动作来源：
  - boot sequence；
  - 控制面（dev）；
  - 被 grant 的 peer/guest 请求（Channel，平台 accept/deny）。
- Suspend = scope Paused、状态保留；Resume 恢复。
- Off = 状态丢失；power-on 走 domain reset（RS1）。
- **不引入 per-unit power domain**；domain 是电源边界。
- `ExecutionScopeState` 映射：
  - On → Running；
  - Suspend → Paused；
  - Off → Stopped（`SessionRuntime::start()` 只恢复 Created/Paused，不把
    Stopped scope 冷启动；重新上电由显式 power/reset 路径调用
    `restart_scope`）；
  - Reset → restart。

## 5. Power / Reset 总线（PB1）

- `BusDesc::Power` / `BusDesc::Reset` 只做**声明/校验**：
  - 用于拓扑、validator、tooling/evidence；
  - 不做第二套运行时。
- 功能路径统一走：
  - `PowerManager` + grants；
  - boot sequence / 控制面；
  - reset 走 RS1 + FLR。
- 未来 PMIC/reset controller 组件调用 PowerManager/reset API，总线描述
  仍然只是声明。

## 6. Wake source（WK1）

- v1 functional：**Channel wake**。
  - `WakeSourceDesc` 声明哪个 Channel 可以唤醒 domain；
  - peer 写 Channel → 平台检查 grant → Off/Suspended → On/Resume；
  - guest 通过 Channel 发起的 power/wake 是 mediated request，平台可
    accept/deny。
- CPU WFI 唤醒是**域内**行为，走 IRQ/timer line，不是 domain power wake。
- GPIO/PMIC/RTC/timer 等其它 wake source：只声明/test double；
  覆盖矩阵标 `◐`。
- wake 事件是 canonical 事件。

## 7. Suspend vs Off（SP1）

- Suspend：
  - domain scope `Paused`，设备执行暂停；
  - 内存/设备/寄存器状态保留；
  - 平台时间继续为其它域推进；
  - Resume 重新调度；
  - timer compare 保留；挂起期间全局时间继续，resume 后按架构处理
    pending timer；
  - DMA 无 in-flight（见 `docs/design/cpu.md`/memory DA1），不需要 flush；
  - suspend/resume 事件 canonical。
- Off：
  - 域状态丢失；
  - power-on 走 domain reset（RS1）。

## 8. 失败 / 恢复（PWR-F1）

- 电源 transition 在 step 边界**原子执行**；
- 失败 → `DomainPowerState::Error` + canonical event + evidence；
- `Transitioning` / `Error` 状态下 mutating 命令拒绝（控制面 A1）；
- 恢复只能显式 `Reset` / `Off` / `On`，**不自动重试**；
- boot sequence 某步失败 → 确定性 abort，不静默重试；Session 落
  evidence/退出；
- `Error` 域不参与执行/调度。

## 9. 与其他子系统的关系

### boot / root release

- `BootSequencer`：PowerOn / PowerOff / Reset / LoadFirmware /
  WaitReady / Release / Delay；
- root release 的语义与 `Release` 后置条件（RELEASE-R1/R2）归
  `docs/design/hotplug.md` §7；`Release` step 本身见 `docs/design/cpu.md`。

### hotplug

- slot power（PW1）和 domain power 分层；
- platform reboot 回 initial presence/power（REBOOT-R1）；
- FLR 只影响 function。

### CPU / time

- CPU WFI 是域内行为；
- `TimeSource` 只给 ticks；per-hart wake/deadline 由 CPU 组件与
  `MttcgHart::wake_deadline` 提供；
- timer component 拥有 frequency。

### evidence / control plane

- power/reset/wake 事件是 canonical；
- 控制面 `run/stop/shutdown` 与 domain power 分开：Session 生命周期
  不等于 domain power；
- evidence bundle/timeline 见 `docs/design/evidence.md`。

### KVM

- HostDriven/KvmHost 时钟是 observed；
- KVM 内部电源/中断不在本模型。

## 10. 后续扩展

- CPU WFI/sleep 与 domain suspend 的交互细节；
- platform reboot 控制命令（`system_reset`/QMP）的形态；
- PMIC/reset controller 组件与 Power/Reset 总线的进一步语义；
- clock gating/动态变频（跟随 timing model）；
- Suspend 期间 timer pending 的 per-arch 细节；
- GPIO/PMIC/RTC/timer 等 wake source 的完整模型（当前声明/test double）；
- `unit set_power` 与 domain 电源状态联动的更细事件/错误语义。

## 11. 决策索引

| ID | 决策 |
|---|---|
| PWR-CL1 | per-scope ClockDomain + 确定性虚拟时钟；KvmHost/Host observed；timer 拥有 frequency；无 clock gating |
| PWR-CL2 | per-domain `DomainClock` 引用 scope 时钟并可带比例/名义频率；Passive 无时钟；v1 仅确定性换算元数据 |
| PWR-RS1 | unit / domain / platform reset + FLR 单独；snapshot restore 不是 reset |
| PWR-PM1 | 域级电源状态机、always_on、initial_power、grants；不做 per-unit power domain |
| PWR-PB1 | Power/Reset 总线只声明/校验；功能走 PowerManager + grants |
| PWR-WK1 | v1 functional Channel wake；其它 wake source 声明 `◐` |
| PWR-SP1 | Suspend 保留状态；Off 丢状态；平台时间继续 |
| PWR-F1 | 失败即 Error，显式恢复，不自动重试；boot sequence 失败确定性 abort |
