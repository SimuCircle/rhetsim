# CPU 设计决策

> 状态：讨论定稿 · 2026-12-10
>
> 本文是**决策记录**，不是实现方案。方法签名、寄存器字段、snapshot 格式、
> 具体 crate 落点留到实现/分层时再定。
>
> 相关文档：`docs/design/hotplug.md`、`docs/design/simulator-control-flow.md`、
> `docs/architecture/domain-execution-boundary-contract.md`、`docs/architecture/ip-model.md`、
> `docs/INDEX.md`（草稿）。

## 1. 范围与目标

- **ISA 轴**：riscv、arm、aarch64、x86；aarch64 独立 crate。
- **CPU 显式、hart 自动**：manifest 里一个 CPU unit 就是一个 container；
  hart 数量由 `harts` 声明，hart ID 自动分配。
- **TCG 与 KVM 并存**：公共契约在 core/runtime，per-arch 实现；
  RISC-V 同时支持 TCG 和 KVM，x86 目前只有 host-driven KVM。
- **功能优先**：v1 是功能仿真；timing/CPI/cache coherence 以后再加。

## 2. CPU 模型

### 2.1 ISA 与 crate

- 四个 ISA family：`riscv`、`arm`、`aarch64`、`x86`。
- 每个 ISA 一个 CPU class：`rhetsim-cpu-riscv`、`rhetsim-cpu-arm`、
  `rhetsim-cpu-aarch64`、`rhetsim-cpu-x86`。
- ISA 前端：`rhetsim-riscv-isa` 以及 arm/aarch64 的前端；
  `rhetsim-tcg` 放公共 IR/优化/codegen。
- host backend 按 host 架构区分（x86/ARM/RISC-V host）。

### 2.2 container 与 hart

- **CPU container 是 Unit**；hart 是 container 的内部 child，通过
  `CpuContainer::harts_mut()` 和 `Unit::sub_units()` 暴露。
- hart **不单独注册**到 UnitRegistry；UnitId `cpu0.hart0` 保留给
  trace/debug/evidence。container 是唯一强引用。
- 同一 container 内的 hart **同构**（同 ISA/CPU type/MMU/PMP/cache）；
  大小核 = 两个 container；多 socket = 多个 container。
- **v1 一个 container = 一个 socket/cluster**；topology（sockets/cores/
  threads、`cpu-map`）归 SoC/平台层。
- MMU/PMP/cache 是 CPU 内部 sub-unit，保留层次 UnitId；CPU container
  不是 Composite Component（没有 child Domain/Boundary）。
- 公共契约 `CpuExec` / `IrqLineSet` / `TimeSource` 放 core，
  `rhetsim-component` re-export。

### 2.3 Hart ID

- 自动分配，**按 UnitId 排序**；可选 `hart_base` 逃生口。
- 显式 `hart_base` 先占区间；隐式 container 取最低可用连续区间。
- 结果生成 **HartTable**，写进 expanded manifest 并冻结；
  reboot/snapshot 不重新分配。
- CLINT/PLIC/DTB 的 hart/context 计数从 HartTable 派生；组件显式写的
  `num_harts`/`num_contexts` 必须与 HartTable 一致。

### 2.4 启动

- **域内规则 A**：域一旦 release，所有 hart 从 reset vector 开始；
  由固件做 lottery，非 boot hart 自己 park/WFI。manifest 不声明
  `boot_hart`。
- **域间**：平台级 gate + root release（见
  `docs/design/hotplug.md` 的 `RELEASE-R2/R1`）。
- **B（`hold_secondaries`/`boot_hart`）作为可选模式**，不默认；
  需要真实 SoC 复位时序的平台再启用，且要实现 HSM/reset controller
  的 release 路径。

## 3. CPU config schema

CPU config 只放 **CPU 自身属性**；域/总线/平台的东西不放。

### 3.1 形状

- **common + per-class typed config**：`harts`、`hart_base` 共用；
  每个 class 有自己的 model selector 和 profile。
- RISC-V：`cpu_type` 选 `RiscvCpuType` profile；profile 自带
  `dts_isa`、扩展、vendor ID。
- ARM/aarch64：`cpu` model preset（如 `cortex-a53`/`cortex-a72`）。
- x86：host-driven KVM，`harts` + 可选 `cpu`（host/忽略），没有
  profile 表。

### 3.2 字段

```toml
[[units]]
id = "cpu0"
kind = "rhetsim-cpu-riscv"

[units.config]
harts = 4
# hart_base = 0              # 可选；默认 HartTable 自动
# cpu_type = "thead-c908"    # 可选；缺省继承 SoC 的 cpu_profile
```

ARM / aarch64：

```toml
kind = "rhetsim-cpu-aarch64"
[units.config]
harts = 4
# cpu = "cortex-a72"
```

x86：

```toml
kind = "rhetsim-cpu-x86"
[units.config]
harts = 1
# cpu = "host"
```

### 3.3 不在 CPU config 里的

- `socket`、`mem_base`（memory 归 domain/SoC）；
- `timebase_frequency`（timer component：CLINT/ACLINT 或 per-arch
  timer 子块）；
- `topology`（SoC/平台）；
- `mmu` / `pmp` / `cache`（profile/class 默认）；
- `execution` / `fidelity`（domain/manifest）；
- boot assets / reset vector（domain/SoC）；
- IRQ line ID（class/IRQ bus）。

### 3.4 继承与解析

- `harts` **必填**；`hart_base` 可选。
- RISC-V `cpu_type` 可写在 unit 上覆盖，也可从 SoC/machine 层的
  `cpu_profile` 继承；两边都没有就报错。
- SoC 的 `isa` 是 guest baseline，不是 per-CPU 自由字符串。
- 解析后的值写进 expanded manifest，不变成隐藏状态。

### 3.5 校验规则

- `harts >= 1`；`hart_base + harts` 不溢出，显式区间不重叠。
- `cpu_type` / `cpu` 解析成功且 implemented；SoC `isa` baseline 与
  profile 兼容。
- 一个 container 只属于一个 SoC socket/cluster。
- 每个 container 展开出 `harts` 个 per-hart child，UnitId 唯一。
- CLINT/PLIC/DTB 计数与 HartTable 一致。

### 3.6 迁移

- **只支持 container schema**；per-CPU unit 形式删除。
- reference manifests 全部迁移；`socket` 从 CPU config 移除，
  topology 改由 SoC 表达。
- per-hart 身份仍然保留为 `cpu0.hart0`，只是不再是顶层 Unit。

## 4. 执行契约

### 4.1 CpuExec / CpuContainer

- **`CpuExec` 是 per-hart**：`exec(budget) -> ExecResult`、`state()`、
  `next_deadline()`、单 hart `reset()`。
- **`CpuContainer` 是 container 级**：realize/bind（MemBus、initiator、
  IRQ line）、`harts_mut()`、整容器 reset/snapshot、shared cache。
- scope 的 execution backend 负责调度；backend 只看到 `CpuExec`，
  不拥有调度策略以外的 ISA 语义。
- backend 通过 `harts_mut() -> &mut [Hart]` 借走 harts；deterministic
  顺序跑，MTTCG 用 `thread::scope` 拆不相交的 `&mut Hart`；没有
  per-hart 锁。

### 4.2 ExecResult

```text
ExecResult { retired: u64, state: HartState, fault: Option<CpuFault> }
HartState  = Running | Wfi | Halted
```

- 正常 trap/interrupt 在 CPU 内部处理，不打断 slice。
- `exec` 只在预算耗尽、WFI、halt、fatal fault 时返回。
- `PoweredOff` 归 domain power，不是 hart 执行状态。
- `fault` 只表示 simulator 级 fatal（double trap、内部错误、无法表示
  的不支持访问），不参与正常控制流。

### 4.3 内存

- CPU 直接使用注入的 `Arc<MemBus>`；每个 hart 有自己的 initiator ID
  和 `MemAttrs`；MMU/PMP 在 CPU 内完成翻译。
- **v1 内存模型是顺序一致（SC）**：平台/MTTCG 串行化冲突访问；
  AMO、LL/SC 在锁内原子；fence 在 SC 下是 no-op。
- **TCG IR 里 first-class memory op** 带 `atomicity`
  （None/RMW/LL/SC）和 `ordering`（Relaxed/Acquire/Release/SeqCst）
  属性；复杂 lowering 用 helper。优化器必须把这些 op 当 side-effect/
  barrier。
- 架构级内存错误（页故障、访问故障、PMP deny、target fault）由 CPU
  转成 guest trap；只有 simulator fatal 返回 `CpuFault { pc, cause,
  detail }`。
- **v1 cache functional/transparent**：不做 coherence；cache 是以后
  timing model 的一部分，不影响架构正确性。

### 4.4 中断与时间

- CPU class 声明输入线（name、kind、可选 role 元数据）和稳定的
  `LineId`；`CpuContainer::bind_irq(hart, LineId,
  Arc<dyn IrqLineSource>)`；manifest/IRQ bus 按名字或 LineId 接线。
- `IrqLineSource` 是 polled level；edge 线由 source/controller latch。
- `TimeSource { fn time(&self) -> u64 }` 只给 ticks；frequency/ns
  换算归 timer component。
- `CpuExec::next_deadline()` 返回 per-hart timer deadline；全部 WFI 时
  backend 跳到最小 deadline，设置 timer IRQ，再 exec。

### 4.5 执行后端

- `CpuExec`（retired-step，CPU）与 `ExecutionBackend`（ns budget，
  NPU/DMA/DPU）**并存**；scope backend 在同一个时间窗口协调两者。
- **固定虚拟 quantum**：CPU harts 每轮拿 step budget，时间按 quantum
  前进，设备引擎拿等价 ns budget；全 WFI 跳到 deadline。
- domain 的 `execution` binding 选 scope kind；CPU class 声明支持的
  backend；validator 拒绝不兼容组合。
- **TCG 与 host-driven 在执行层分开**：
  - TCG：`CpuContainer`/`CpuExec`，deterministic/free-running；
  - KVM：host-driven CPU（`Unit` + `ExecutionBackend`/`HostCpu`），
    HostDriven backend，per-arch KVM adapter；
  - 不给 KVM 伪造 `CpuExec`。
- **一个 ISA 一个 class、多 backend**：`rhetsim-cpu-riscv` 同时支持
  TCG 和 KVM；factory 按 execution binding 选实现；TCG 用
  `cpu_type`，KVM 用 host CPU。
- **backend 不可用显式报错**，不静默 fallback；需要 fallback 的平台
  显式声明；`auto` 是显式选项，resolved backend 写进 expanded
  manifest/evidence。

### 4.6 生命周期

- reset/snapshot/unrealize 在 **container 级**：覆盖所有 hart +
  shared cache/TLB/LL-SC reservation；`CpuExec` 不做序列化。
- reset：所有 hart 回架构 reset state，invalidate shared cache/TLB，
  清 LL/SC reservation。
- snapshot：per-hart 寄存器/CSR/PC/MMU/PMP/timer 状态 + shared cache。
- unrealize：quiesce（halt harts）→ detach → shutdown → drop；
  H2 的 domain hotplug 复用这套。
- timer/CLINT 是独立 unit，状态单独 snapshot。

## 5. trace / debug

- v1：**trace + 基础 per-hart debug**。
- trace：per-hart `TraceSink`，TCG 发 TB/instruction/IRQ/MMIO/trap
  事件，事件带 `cpu0.hart0` 的 UnitId。
- debug：per-hart `CpuDebug`（`read_reg`、`write_reg`、`pc`、
  `set_pc`、`single_step`、`insert_breakpoint`、`remove_breakpoint`）；
  `ExecResult` 增加 `debug: Option<DebugStop>`；命中后 v1
  stop-the-scope。
- GDB remote stub、watchpoint、TCG plugin 以后再加；参考 QEMU 的
  CPUClass / gdbstub / TCG hook 分层，不照搬实现。

## 6. 未定项（实现时再定）

- `CpuExec` / `CpuContainer` / `CpuDebug` 的精确方法签名；
- snapshot 格式；
- TCG host backend（x86/ARM/RISC-V host）的落点：见 §7 CPU-MOD-H；
- x86 KVM / RISC-V KVM adapter；
- 中断采样点（per-arch）；
- GDB stub / watchpoint / TCG plugin；
- CPU 相关 crate 的最终落点（分层问题）：见 §7 CPU-MOD-P/C；
- timing/CPI/cache coherence 模型。

## 7. CPU 模块化收口（CPU-MOD，2026-12-14）

> 状态：CPU-MOD 完成（`fdb0d1f`…`cea38af`）；H/P/C/B/T 与
> `./run.sh test cpu-mod-closeout` 门禁已落地。AArch64 boot/DTB 与 active child
> 执行机器仍是预留/RISC-V 先行边界。
>
> 目标：让 **新增 CPU type**、**新增 guest ISA**、**新增宿主 ISA（JIT 后端）**
> 三条轴可以独立开发、独立验证，互不阻塞。
>
> 边界：这是编译期模块化，不是动态 CPU 插件；CPU 执行契约仍是
> `CpuExec`/`ExecutionBackend` trait，不做 dlopen/C ABI。

### 7.1 三条轴与模块边界

| 轴 | 模块 | 稳定接口 |
|---|---|---|
| CPU type | `rhetsim-cpu-profile` profile + CPU 组件内的扩展实现 | `CpuProfileDesc`、`CpuExec` |
| guest ISA | 新 CPU 组件（decode → Cranelift IR）+ profile 模块 + 该 ISA 的 boot/DTB 模块 | `TcgFrontend`、`CpuExec`、`MttcgHart` |
| 宿主 ISA | `rhetsim-tcg` 的 `TcgHostBackend` 实现 | `TcgHostBackend`、Cranelift IR |

理想分层：guest 前端只做“guest 指令 → Cranelift IR”，宿主后端只做
“IR → 宿主机器码”，两者通过 Cranelift IR 解耦。

### 7.2 收口对象（当前耦合）

1. **CPU 组件直接依赖 x86_64 宿主后端**：
   `components/cpu/rhetsim-cpu-riscv/src/frontend/jit.rs` 与
   `components/cpu/rhetsim-cpu-arm/src/frontend/jit.rs` 直接
   `use rhetsim_tcg::host_backends::x86_64::CraneliftJitBackend`。
2. **`CallConv::SystemV` 泄漏**：guest JIT（RISC-V/ARM）与宿主后端
   （`foundation/rhetsim-tcg/src/host_backends/x86_64/mod.rs`）都写死
   SystemV；aarch64 需要 `Aapcs64`。
3. **CPU profile 只有 RISC-V**：`foundation/rhetsim-cpu-profile/src/lib.rs`
   只有 `IsaExtensions`/`RiscvCpuType`。
4. **CPU 未 CK 化 + boot/DTB 是 RISC-V 专用**：RISC-V/ARM 的
   `register()` 为空，由 `entry/rhetsim-cli/src/composition/catalog.rs`、
   `boot/root.rs`、`boot/child.rs` 和 DPU 组件直接构造；`rhetsim-dtb`
   只生成 RISC-V virt。

### 7.3 工作项

**CPU-MOD-H — 宿主后端接缝（2–4 周）**
- `TcgHostBackend::call_conv()`；`CraneliftJitBackend` 参数化
  target triple / call conv；`native_backend()` 按 target 选择。
- 新增 `host_backends/aarch64`（先做正确性，不做性能调优）。
- CPU 组件只依赖 `TcgHostBackend`/`native_backend()`，删除对
  `host_backends::x86_64` 的直接 import。

**CPU-MOD-P — profile 泛化（1–2 周）**
- 引入 `CpuProfileDesc` + per-arch 模块（`riscv` 先行，arm/aarch64 预留）。
- manifest/validator/DTB 走通用 profile 接口；RISC-V 行为不变。

**CPU-MOD-C — CPU CK 化（2–3 周）**
- RISC-V/ARM 迁成 ComponentClass（或等价的 CPU factory registry）。
- `entry/boot` 与 DPU 组件不再直接 `RiscvCpu::new`/`ArmCpu::new`；
  CPU class 进 catalog，child/DPU 复用同一路径。

**CPU-MOD-B — boot/DTB 按 arch 分派（1–2 周，按需）**
- RISC-V boot/DTB 保持行为；按 arch 分模块，新增 ISA 不改 RISC-V 路径。

**CPU-MOD-T — 接缝契约测试**
- `TcgFrontend`：固定 guest block → IR，在 x86_64 与 aarch64 后端分别
  执行并比对。
- `TcgHostBackend`：固定 IR 程序 → 宿主执行，比对结果。
- profile：ISA 字符串/misa/DTB 一致性。
- CPU CK conformance（迁移后）：多实例、reset、错误路径。

### 7.4 退出标准

- `components/cpu/*` 无 `host_backends::x86_64`；guest JIT 无
  `CallConv::SystemV`；`entry/` 与 `components/accel` 无直接
  `RiscvCpu::new`/`ArmCpu::new`（CPU class 工厂除外）。
- `rhetsim-cpu-profile` 有 per-arch 模块；新增一个 profile 不改 entry。
- aarch64 后端通过 `TcgHostBackend` 契约测试；x86_64 现有 JIT 行为不变。
- 现有 boot matrix、K230、x86 KVM、DPU 回归全绿。
- 新增 `./run.sh test cpu-mod-closeout`（脚本随工作项落地）：fmt/clippy/
  workspace tests、契约测试、grep 门禁、boot matrix；输出 steps.tsv、
  JSON/Markdown 与 digest。

### 7.5 非目标

- 动态 CPU 插件（dlopen/C ABI）；CPU 仍是编译期组件。
- x86 TCG；x86 guest 跑在 aarch64 宿主上。
- 新 ISA 的具体实现；本收口只保证它有一条不碰 RISC-V 的路。
- aarch64 宿主整机移植/CI；本收口只做 JIT 后端正确性。

### 7.6 顺序

5A 控制面收口之后、K230 垂直之前启动；H → P/C → B → T，预计 **4–8 周**。
aarch64 后端正确性（3–6 周）可与 profile/CK 工作并行。

## 8. 决策索引

| ID | 决策 |
|---|---|
| CPU-ISA | riscv/arm/aarch64/x86；aarch64 独立 crate |
| CPU-CONTAINER | CPU unit = container；hart 是内部 child，不单独注册 |
| CPU-HOMOGENEOUS | 同构 hart 一个 container；大小核/多 socket = 多个 container |
| CPU-TOPOLOGY | v1 一个 container = 一个 socket/cluster；topology 归 SoC |
| CPU-HARTID | UnitId 排序自动分配；HartTable；可选 `hart_base`；冻结 |
| CPU-HARTCOUNT | CLINT/PLIC/DTB 计数从 HartTable 派生，显式值必须一致 |
| CPU-BOOT-A | 域内所有 hart 从 reset vector 起，固件 lottery |
| CPU-BOOT-B | `hold_secondaries`/`boot_hart` 可选，不默认 |
| CPU-CFG-BOUNDARY | CPU config 只放 CPU 自身属性 |
| CPU-CFG-SHAPE | common + per-class typed config |
| CPU-CFG-RISCV | `cpu_type` profile；SoC `isa` 是 baseline |
| CPU-CFG-MMU | MMU/PMP/cache 由 profile/class 默认，config 不暴露 |
| CPU-CFG-TIME | `timebase_frequency` 归 timer component |
| CPU-CFG-INHERIT | `harts` 必填；`cpu_type` 可从 SoC 继承 |
| CPU-CFG-MIGRATE | 只支持 container schema；per-CPU unit 删除 |
| CPU-EXEC-E1 | `CpuExec` per-hart；scope backend 调度 |
| CPU-EXEC-S1 | trap 内部处理；exec 在预算/WFI/halt/fatal 返回 |
| CPU-EXEC-R1 | `ExecResult { retired, state, fault? }`；PoweredOff 归 domain |
| CPU-MEM-M1 | 直接 MemBus + per-hart initiator；MMU/PMP 在 CPU 内 |
| CPU-MEM-A1 | SC 内存模型；AMO/LL-SC 原子；fence 功能上 no-op |
| CPU-MEM-IR1 | TCG IR first-class atomic/ordering op；helper lowering |
| CPU-MEM-F1 | 架构内存错误 → guest trap；fatal → CpuFault |
| CPU-MEM-CC1 | v1 cache functional，不做 coherence |
| CPU-IRQ-L1 | class 稳定 LineId + 名字；role 只是元数据 |
| CPU-IRQ-I1 | per-hart `bind_irq`；polled level source |
| CPU-TIME-T1 | TimeSource 只给 ticks；next_deadline per-hart |
| CPU-BACKEND-R1 | CpuExec 与 ExecutionBackend 并存 |
| CPU-BACKEND-B1 | execution binding 选 backend；class 声明兼容性 |
| CPU-BACKEND-X1 | TCG 与 host-driven 执行层分开；KVM 不伪装 CpuExec |
| CPU-BACKEND-K1 | 一个 ISA 一个 class、多 backend；RISC-V 支持 TCG/KVM |
| CPU-BACKEND-H1 | backend 不可用显式报错；`auto` 显式且记录 |
| CPU-QUANTUM-Q1 | 固定 quantum；CPU step budget + 设备 ns budget |
| CPU-LIFE-L1 | reset/snapshot/unrealize 在 container 级 |
| CPU-OWN-O1 | backend 借 `harts_mut()`；MTTCG disjoint `&mut Hart` |
| CPU-DEBUG-D1 | v1 trace + 基础 per-hart debug；GDB/watchpoint/plugin 以后 |
| CPU-MOD-H | 宿主后端接缝：call_conv/native_backend、aarch64 backend、CPU 只依赖 trait |
| CPU-MOD-P | CPU profile 泛化：CpuProfileDesc + per-arch 模块 |
| CPU-MOD-C | CPU CK 化：RISC-V/ARM 进 catalog，entry/boot 不直接构造 |
| CPU-MOD-B | boot/DTB 按 arch 分派，新增 ISA 不改 RISC-V 路径 |
| CPU-MOD-T | 接缝契约测试 + cpu-mod-closeout 门禁 |
| CPU-MOD-S | 顺序：5A 后、K230 前；4–8 周；H → P/C → B → T |
