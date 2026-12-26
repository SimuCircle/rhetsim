# CPU 设计决策

> 状态：设计决策 · 2026-12-10
>
> 本文是 CPU 模型与执行契约的**设计决策记录**；具体 trait 签名以
> `rhetsim-core`/`rhetsim-kit` 及各 CPU 组件为准。
>
> 相关文档：`docs/design/hotplug.md`、`docs/design/simulator-control-flow.md`、
> `docs/architecture/domain-execution-boundary-contract.md`、`docs/architecture/ip-model.md`、
> `docs/INDEX.md`。

## 1. 范围与目标

- **ISA 轴**：riscv、arm/aarch64、x86；ARM 与 AArch64 profile family 共用
  `rhetsim-cpu-arm`（当前不单建 `rhetsim-cpu-aarch64`）。
- **CPU 显式、hart 自动**：manifest 里一个 CPU unit 就是一个 container；
  hart 数量由 `harts` 声明，hart ID 自动分配。
- **TCG 与 KVM 并存**：公共契约在 core/runtime，per-arch 实现；
  RISC-V/ARM 使用组件内 TCG（解释器/JIT），x86 使用 host-driven KVM；
  当前没有 RISC-V/ARM KVM adapter。
- **功能优先**：v1 是功能仿真；timing/CPI/cache coherence 以后再加。

## 2. CPU 模型

### 2.1 ISA 与 crate

- 四个 ISA family：`riscv`、`arm`、`aarch64`、`x86`。
- 当前 CPU class：`rhetsim-cpu-riscv`、`rhetsim-cpu-arm`、`rhetsim-cpu-x86`。
- ISA 前端与 CPU profile 表都随 CPU 组件（RISC-V 的 decode/fp/jit 与
  `components/cpu/rhetsim-cpu-riscv/src/isa/profile.rs`；ARM/AArch64 的
  `components/cpu/rhetsim-cpu-arm/src/isa/profile.rs`）；`rhetsim-tcg` 放公共
  IR/优化/codegen 与 host backend（x86_64/aarch64）。平台通过
  `rhetsim-kit` 的 `ProfileDescriptor` 展示 class 注册的 profile 元数据，
  不持有 per-arch profile 表或 `CpuArch` 映射。

### 2.2 container 与 hart

- **CPU container 是 Unit**；hart 是 container 的内部状态。
- hart **不单独注册**到 UnitRegistry；UnitId `cpu0.hart0` 保留给
  trace/debug/evidence。container 是唯一强引用。
- 同一 container 内的 hart **同构**（同 ISA/CPU type/MMU/PMP/cache）；
  大小核 = 两个 container；多 socket = 多个 container。
- **v1 一个 container = 一个 socket/cluster**；topology（sockets/cores/
  threads、`cpu-map`）归 SoC/平台层。
- MMU/PMP/cache 是 CPU 内部 sub-unit，保留层次 UnitId；CPU container
  不是 Composite Component（没有 child Domain/Boundary）。
- 公共执行/中断/时间契约（`ExecutionBackend`、`MttcgHart`、`IrqLineSource`、
  `TimeSource` 等）放 core，`rhetsim-kit` re-export。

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
# cpu_type = "c908"    # 可选；缺省为组件默认 profile
```

ARM / AArch64：

```toml
kind = "rhetsim-cpu-arm"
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
- RISC-V `cpu_type` 由 unit 显式声明（`isa` 作为兼容别名）；缺省使用
  RISC-V 组件的默认 profile。
- SoC/board 层的 `cpu_profile` 与 `isa` 仅作为兼容元数据保留：两层声明
  必须一致，但合并时不再注入到 CPU unit config，也不由平台解释 CPU
  profile 名称。
- profile 校验由 CPU 组件的 typed config / `validate_config` 完成；平台
  validator 只调用 class 的 config validator。
- 解析后的值写进 expanded manifest，不变成隐藏状态。

### 3.5 校验规则

- `harts >= 1`；`hart_base + harts` 不溢出，显式区间不重叠。
- `cpu_type` / `cpu` 由对应 CPU 组件的 config validator 解析成功且
  implemented；平台不维护 profile 白名单或 ISA baseline 校验。
- 一个 container 只属于一个 SoC socket/cluster。
- 每个 container 展开出 `harts` 个 per-hart child，UnitId 唯一。
- CLINT/PLIC/DTB 计数与 HartTable 一致。

### 3.6 迁移

- **只支持 container schema**；per-CPU unit 形式删除。
- reference manifests 全部迁移；`socket` 从 CPU config 移除，
  topology 改由 SoC 表达。
- per-hart 身份仍然保留为 `cpu0.hart0`，只是不再是顶层 Unit。

## 4. 执行契约

### 4.1 CPU 执行契约（Unit / ExecutionBackend / MttcgHart）

- CPU container 以 `Unit` + `ExecutionBackend` 实现：`ExecutionBackend::exec(budget)`
  推进调度步预算并返回同单位的消耗量；解释器/JIT CPU 以一条退休指令为一步，
  scheduler 按 `1 step = 1 simulated ns` 计入伪时间（`CPU-QUANTUM-Q1`），
  KVM host-driven backend 则按 host ns 预算推进。container 内部管理多个 hart
  的状态、reset、snapshot 与 MMU/PMP/cache/TLB。
- per-hart 的执行语义（预算耗尽、WFI、halt、fatal fault 时返回；trap/
  interrupt 在 CPU 内部处理）由 CPU 组件实现，执行后端不拥有调度策略以外的
  ISA 语义。
- MTTCG 通过 `MttcgHart`/`MttcgPlatform` 并行推进 disjoint harts；没有
  per-hart 锁；deterministic scope 按 quantum 顺序执行。MTTCG 只有 Safe
  模式（多 hart 共享内存语义不再提供并发裸指针 direct 路径）：free-running
  引擎在多 hart 或 `MttcgConfig::enabled`（共享 monitor）时清除所有 hart 的
  JIT fast-TLB direct-memory 句柄，所有 guest 访问走 MemBus 同步路径，避免
  worker 线程与 supervisor 设备轮询并发裸指针访问共享 RAM；`RiscvCpu` 不依赖
  `unsafe impl Send/Sync`。
- 单 hart 独占 direct 租约（V2.1）：仅当 scope 只有一个 hart、平台通过
  `MttcgPlatform::direct_memory_allowed()` 声明该 scope 独占 DRAM backing，
  且 CLI 侧无 child scope、host poll/IO/DMA hook、timed unit、QoS fabric、
  MTTCG 共享 monitor（`RHETSIM_FAST_TLB=0` 可关闭）时，引擎保留该 hart 的
  fast-TLB direct 句柄；supervisor 仅轮询 host timer/console 元数据，不触碰
  DRAM backing。fast-TLB 只在整页映射校验通过后填充：PMP 对整页放行、MemBus
  `direct_page_host_addr` 确认整页落在单个可缓存、具备对应 read/write 属性、
  security world/initiator 可见且 target direct 句柄与 CPU 句柄一致的映射中
  （checker 启用、Shadow overlap、MMIO/设备 target、只读写等一律拒绝并回落
  MemBus 慢路径）。MemBus 映射/策略变化递增 `mapping_epoch`，CPU 在每次
  exec 入口及慢路径 helper 返回后同步并在 epoch 变化时刷新 fast-TLB；satp/
  PMP/MPRV/PMP 相关 CSR 写、特权级切换与 snapshot 加载继续刷新 fast-TLB。
- 早期草案中的 `CpuExec`/`CpuContainer` 名称不再作为独立 trait 契约；对应
  语义由 `ExecutionBackend`、`MttcgHart`、CPU 组件内的 `CpuProfile` 与
  组件内部实现承载。
- `ExecutionBackend` 统一 pause 契约：deterministic CPU（RISC-V/ARM）实现
  `supports_pause()=true` 与 no-op `pause()`/`resume()`；KVM backend 实现
  真实暂停。执行是否继续由 Platform 拥有的 `ExecutionScope` 状态统一决定，
  scheduler/control 不维护重复的 paused 状态。

### 4.2 执行结果与故障语义

- 正常 trap/interrupt 在 CPU 内部处理，不打断当前执行批次。
- 保留/非法指令编码在 decode 阶段拒绝为 `Unknown`，解释器与 JIT 走同一
  illegal-instruction trap 路径；未实现 CSR、未授权 `mcounteren`/
  `scounteren` 计数 CSR 访问同样 trap。`misa` 为 WARL：MXL 固定为 RV64，
  写只接受 profile 已实现的扩展位，并可动态影响 C/F/D/M/A/V 执行门控与
  `mstatus.FS/VS`。FP、XThead、Zicbom/Zicboz（CBO）与 RVV 指令按 CPU
  profile / 当前 `misa` 门控，非支持 profile 上 trap；FP 转换指令在 decode
  阶段校验 rs2 转换类型与保留位，XThead FP 指令受 `require_fp`/
  `require_double` 门控，`th.ext`/`th.extu` 在 `lsb > msb` 时触发非法指令
  trap。
- CSR/特权合规细节：`mstatus.SD` 为由 FS/VS/XS Dirty 派生的只读位；
  `mtvec`/`stvec` 清除保留 mode bit1；`medeleg` 按已实现异常掩码（C 启用时
  bit0 不可委派）；`mepc`/`sepc` 在 IALIGN=32 时读回屏蔽 bit1；关闭
  `misa.C` 若会导致下一条取指非对齐则按 WARL 忽略；IALIGN=32 下
  JAL/JALR/taken branch 的非对齐目标触发 instruction-address-misaligned
  （cause 0，tval 为目标地址）；写 FCSR/FFLAGS/FRM 将 `mstatus.FS` 置
  Dirty；使能中断的 CSR 写在下一条指令边界轮询生效。顺序 PC 推进与
  JAL/JALR 的链接地址使用 64 位环绕加法，位于地址空间顶端的取指/执行不因
  普通 `+` 溢出 panic。
- RISC-V FP 的宿主舍入/异常环境按目标提供：Linux x86_64 与 aarch64
  使用各自 glibc `fenv` 常量，其他目标不启用宿主 `fenv`（不误用 x86_64
  常量），RISC-V `fflags` 与整数转换/NaN 语义仍由 `fp_math` 软件路径处理。
- 执行后端在预算耗尽、WFI、halt 或 fatal fault 时返回；per-hart 状态
  （Running/WFI/Halted 等）由 CPU 组件内部维护。
- `PoweredOff` 归 domain power，不是 hart 执行状态。
- 架构级异常/内存错误转成 guest trap；simulator 级 fatal（double trap、
  内部错误、无法表示的不支持访问）作为执行错误/故障上报，不参与正常
  控制流。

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
  转成 guest trap；只有 simulator fatal 作为执行错误/故障上报（含
  pc/cause/detail 语义）。MemBus/外设总线错误不再被吞成 0 或丢弃：RISC-V
  在取指/load/store/AMO/CBO/向量/Thead、页表遍历与 JIT helper 中转为
  instruction/load/store access fault（cause 1/5/7，tval 为虚拟地址）；
  AArch64 转为同步外部 abort（EC 0x21/0x25、FSC 0x10；页表遍历 0x14+level），
  JIT 与解释器一致。
- **v1 cache functional/transparent**：不做 coherence；cache 是以后
  timing model 的一部分，不影响架构正确性。

### 4.4 中断与时间

- CPU class 声明输入线（name、kind、可选 role 元数据）和稳定的
  `LineId`；manifest/IRQ bus 按名字或 LineId 接线，绑定由 CPU 组件在
  realize 时完成。
- `IrqLineSource` 是 polled level；edge 线由 source/controller latch。
- `TimeSource { fn time(&self) -> u64 }` 只给 ticks；frequency/ns
  换算归 timer component。
- CPU 组件向调度提供 per-hart timer deadline（`MttcgHart::wake_deadline`
  等）；全部 WFI 时 backend 跳到最小 deadline，设置 timer IRQ，再 exec。
- WFI 唤醒源包含已使能的 timer 与异步中断线（含 MSIP/SSIP 软件中断）：
  有使能异步来源时停在 WFI（parked）等待中断/事件，无任何使能来源时按
  架构允许的 NOP 恢复执行，避免软件中断 WFI 退化为忙等。
- 数据访问有效特权级（`priv_mode` 以及 M-mode `MPRV`+`MPP`）变化时刷新
  TLB 与 JIT fast-TLB；trap 进入、MRET/SRET 与 MSTATUS CSR 写都按有效
  特权级比较处理。

### 4.5 执行后端

- CPU 组件实现 `Unit` + `ExecutionBackend`（scope 内按 budget 推进），
  NPU/DMA/DPU 等可执行单元使用同一执行接口；scope backend 在同一个时间
  窗口协调它们。
- **固定虚拟 quantum**：CPU harts 每轮拿 step budget（解释器/JIT 退回一条
  指令计 1 ns 伪时间），设备引擎拿等价 ns budget；free-running scope 的
  `SimClock` 跟随 guest timer tick 轴推进（guest timer 未推进的暂挂 slice
  按 quantum 兜底），hooks 与组件共享同一时钟；全 WFI 跳到 deadline。
  free-running supervisor 在有 hart 运行时的安全轮询用 `WakeHub` 条件变量
  带超时等待，worker 退出（预算耗尽/halt/stop/error）时立即 `notify`，避免
  quantum 边界等待纳秒级 sleep 超时导致的空转延迟。
- domain 的 `execution` binding 选 scope kind；CPU class 声明支持的
  backend；validator 拒绝不兼容组合。
- **TCG 与 host-driven 在执行层分开**：
  - TCG：CPU 组件 + `ExecutionBackend`，deterministic scope 顺序推进，
    free-running scope 通过 `MttcgHart`/`MttcgPlatform` 并行；JIT block
    缓存上限 `MAX_TB_ENTRIES = 32768`，单个 host `JITModule` 上限
    `MAX_JIT_FUNCTIONS = 32768`。block 表满时先驱逐尚未编译的 Cold 条目，
    保留已编译块与 JIT module，避免冷代码抖动导致热块反复重编译；仅当
    全为已编译条目占满或模块函数数达到上限时才清空 block/fast cache 并调用
    后端 `reset_module()` 重建/替换 `JITModule` 回收已 finalize 代码，该次
    dispatch 回退解释器，下次再编译；测试可通过 `set_cache_limits` 降低阈值；
  - JIT V2.2 块链接（V2 默认开启，`RHETSIM_JIT_V2=0` 回退 V1；
    `RHETSIM_TB_CHAIN=0` 可关闭链式退出做 A/B）：`RiscvFrontend` 持有稳定 `ChainSlot` 表和
    generation；host 块在 BlockEnd 退出时校验目标槽的 entry/generation/
    target_pc 与剩余预算/IRQ 窗口后写入 trampoline `chain_next_entry`，
    直接 JAL/branch/fallthrough 使用固定槽，JALR/return 使用每块 4 项相联
    pc-keyed inline cache（miss 时优先填空槽或按 PC hash 选择 victim 供
    runtime patch）。链式运行由 `run_jit_chain` trampoline 连续调用，直到
    预算/IRQ 窗口不足、非 BlockEnd 退出或槽失效；FP 块不链接并慢退出以
    flush host FP 状态；trace 打开或小预算时回落旧 V2 逐块路径。链计数器
    （chain_runs/chain_tbs/chain_misses）与 `fallbacks` 随 jit-stats 输出。
  - JIT V2.3 冷路径与 tiering（V2 默认开启，`RHETSIM_JIT_V2=0` 回退 V1）：
    - 解释器 fetch translation cache：`ArchState` 持 256 项直接映射缓存
      （VA page → 宿主 addend），仅在单 hart direct-memory lease、页内取指
      （含 2-byte/compressed 的 2 mod 4 对齐）时使用；填充前校验整页 PMP
      Fetch 与 MemBus direct 映射，由 `flush_fast_tlb` 代次在特权/CSR/
      PMP/SFENCE/映射 epoch/lease 变化时统一失效；
    - V2 chain 冷解释批处理只在初始入口与控制流边界（分支/跳转/trap 后
      PC 非顺序）调用 `resolve_block`，顺序 fallthrough 不再逐条解析；
      `tier_skips` 统计口径相应为冷入口解析次数而非解释指令数；
    - 默认 `DEFAULT_HOT_THRESHOLD` 提升到 256（V2.3 实测 boot user CPU 较
      64 约 -18%，100k/1M intbench 与 512 持平且对中等热度代码更安全），
      `RHETSIM_JIT_HOT`/`--jit-hot-threshold` 可覆盖。
  - 失效与 SFENCE：`invalidate_all`/模块重建递增 chain generation 并重置
    槽表；SFENCE.VMA 带具体地址时按 TLB/页表 leaf granule（4KiB/2MiB/1GiB
    或 64KiB NAPOT）只失效 PC 落在该范围内的已编译块与 fast cache 项，
    保留其他页的块和槽分配，仅递增 generation 使旧链槽失效；地址无法解析
    或全地址 SFENCE 仍全量失效。translated block 默认在 4KiB 取指页边界
    处切分（仅保留跨页单条指令的块），FENCE.I 仍全量失效以保证 SMC；
  - KVM：host-driven CPU（`Unit` + `ExecutionBackend`），HostDriven
    backend；当前实现只有 x86_64 host/guest 的 KVM adapter；
  - KVM 以 HostDriven scope 运行，不伪装成 TCG `MttcgHart`。
- **一个 ISA 一个 class**：class 声明支持的 execution binding，factory 按
  binding 选实现；当前 `rhetsim-cpu-riscv`/`rhetsim-cpu-arm` 为 TCG
  （解释器/JIT，用 `cpu_type` 选 profile），`rhetsim-cpu-x86` 为
  host-driven KVM（用 host CPU）。
- **backend 不可用显式报错**，不静默 fallback；需要 fallback 的平台
  显式声明；`auto` 是显式选项，resolved backend 写进 expanded
  manifest/evidence。

### 4.6 生命周期

- reset/snapshot/unrealize 在 **container 级**：覆盖所有 hart +
  shared cache/TLB/LL-SC reservation；序列化由 container/`ExecutionBackend`
  的 save/load 状态接口承担，`MttcgHart` 不做序列化。
- reset：所有 hart 回架构 reset state，invalidate shared cache/TLB，
  清 LL/SC reservation。
- snapshot：per-hart 寄存器/CSR/PC/MMU/PMP/timer 状态 + shared cache。
- `ExecutionBackend::save_state`/`load_state` 复用 `UnitSnapshot` 的完整
  RISC-V 布局（regs/fregs/vregs/PC/priv/insn_count/reservation/WFI/
  suppress_instret/cur_raw/vector CSR/CSR）；加载后清 TLB、fast-TLB、
  待处理 JIT fault 并同步 JIT `misa`/扩展缓存。旧 `save_state` 布局只按
  明确校验的历史长度解析（原始 265 字节格式，或 8/17/19/20/23/87/106/
  109 字段 CSR 加可选 fregs），其它长度返回 `SnapshotError`。
- unrealize：quiesce（halt harts）→ detach → shutdown → drop；
  H2 的 domain hotplug 复用这套。
- timer/CLINT 是独立 unit，状态单独 snapshot。

## 5. trace / debug

- v1：**trace + 基础 per-hart debug**。
- trace：per-hart `TraceSink`，TCG 发 TB/instruction/IRQ/MMIO/trap
  事件，事件带 `cpu0.hart0` 的 UnitId。
- debug：`DebugBackend`（`read_reg`、`write_reg`、`pc`、
  `insert_breakpoint`、`remove_breakpoint`、`single_step` → `StepResult`）
  是 core 提供的调试契约；per-hart 调试状态与断点命中后 stop-the-scope
  的调度语义由 CPU 组件/scope 协作实现。
- GDB remote stub、watchpoint、TCG plugin 以后再加；参考 QEMU 的
  CPUClass / gdbstub / TCG hook 分层，不照搬实现。

## 6. 后续扩展

- snapshot 格式与跨版本兼容细节；
- x86 KVM 的更多设备/中断能力；
- 中断采样点（per-arch）；
- `DebugBackend` 的 CPU 实现完善、GDB stub / watchpoint / TCG plugin；
- timing / CPI / cache coherence 模型。

## 7. CPU 模块化设计（CPU-MOD）

> 目标：让 **新增 CPU type**、**新增 guest ISA**、**新增宿主 ISA（JIT 后端）**
> 三条轴可以独立开发、独立验证，互不阻塞。
>
> 边界：这是编译期模块化，不是动态 CPU 插件；CPU 执行契约仍是
> `ExecutionBackend`/`MttcgHart` trait，不做 dlopen/C ABI。

### 7.1 三条轴与模块边界

| 轴 | 模块 | 稳定接口 |
|---|---|---|
| CPU type | CPU 组件内的 profile 表（`components/cpu/*/src/isa/profile.rs`）+ 扩展实现 | `CpuProfile`、`ProfileDescriptor`、`Unit` |
| guest ISA | 新 CPU 组件（decode → Cranelift IR）+ profile 模块 + 该 ISA 的 boot/DTB 模块 | `TcgFrontend`、`ExecutionBackend`、`MttcgHart` |
| 宿主 ISA | `rhetsim-tcg` 的 `TcgHostBackend` 实现 | `TcgHostBackend`、Cranelift IR |

理想分层：guest 前端只做“guest 指令 → Cranelift IR”，宿主后端只做
“IR → 宿主机器码”，两者通过 Cranelift IR 解耦。

### 7.2 模块化契约

- **宿主后端接缝（CPU-MOD-H）**：`TcgHostBackend::call_conv()` 与
  `native_backend()` 按 target 选择宿主后端；`CraneliftJitBackend` 参数化
  target triple/call conv；CPU 组件只依赖 trait，不直接 import
  `host_backends::x86_64`。
- **profile 契约（CPU-MOD-P）**：profile 表归 CPU 组件所有（RISC-V 在
  `components/cpu/rhetsim-cpu-riscv/src/isa/profile.rs`，ARM/AArch64 在
  `components/cpu/rhetsim-cpu-arm/src/isa/profile.rs`）；class 通过
  `ProfileDescriptor` 暴露 name/aliases/summary 元数据，供 CLI/插件发现；
  manifest/validator/DTB/boot 不依赖 profile crate 或 `CpuArch` 映射。
- **CPU CK 化（CPU-MOD-C）**：RISC-V/ARM 通过 `ComponentClass`（或等价 CPU
  factory registry）进入 catalog；entry/boot 与 DPU 组件不直接
  `RiscvCpu::new`/`ArmCpu::new`。组件注册 `BootProtocol::load_aux_image`，
  boot adapter 不再自建 hart/platform 适配；RISC-V 同时暴露 `mttcg_hart`
  capability，ARM 按 D2-A 在完整跨核内存序/litmus 验证完成前不暴露
  `mttcg_hart`（ARM CLI 通用 boot 执行测试 defer；保留 manifest
  validate/dry-run 集成检查与 CPU 组件确定性 boot 测试）。
- **通用 boot/DTB 契约（CPU-MOD-B）**：boot/DTB 按 CPU 组件声明的
  `BootProtocol`/`SystemDescriber`/`MachineCoreControl` 与 catalog 元数据
  工作；平台不再按架构分派或 downcast 具体 CPU 类型，新增 ISA 不改平台路径。
- **接缝契约测试（CPU-MOD-T）**：`TcgFrontend` 固定 guest block → IR 在
  x86_64 与 aarch64 后端分别执行并比对；`TcgHostBackend` 固定 IR 程序 →
  宿主执行比对；profile ISA 字符串/misa/DTB 一致性；CPU CK conformance
  覆盖多实例、reset、错误路径。

### 7.3 非目标

- 动态 CPU 插件（dlopen/C ABI）；CPU 仍是编译期组件；
- x86 TCG；x86 guest 跑在 aarch64 宿主上；
- 新 ISA 的具体实现；模块边界只保证它有一条不碰 RISC-V 的路；
- aarch64 宿主整机移植/CI；只做 JIT 后端正确性。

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
| CPU-CFG-RISCV | `cpu_type` 选组件 profile；层 `cpu_profile`/`isa` 仅兼容元数据 |
| CPU-CFG-MMU | MMU/PMP/cache 由 profile/class 默认，config 不暴露 |
| CPU-CFG-TIME | `timebase_frequency` 归 timer component |
| CPU-CFG-INHERIT | `harts` 必填；`cpu_type` 由单元显式声明，层 `cpu_profile` 仅兼容元数据 |
| CPU-CFG-MIGRATE | 只支持 container schema；per-CPU unit 删除 |
| CPU-EXEC-E1 | CPU container 管理 per-hart 状态；`ExecutionBackend`/scope backend 调度 |
| CPU-EXEC-S1 | trap 内部处理；exec 在预算/WFI/halt/fatal 返回 |
| CPU-EXEC-R1 | 执行在预算/WFI/halt/fatal 时返回；per-hart 状态内部维护；PoweredOff 归 domain |
| CPU-MEM-M1 | 直接 MemBus + per-hart initiator；MMU/PMP 在 CPU 内 |
| CPU-MEM-A1 | SC 内存模型；AMO/LL-SC 原子；fence 功能上 no-op |
| CPU-MEM-IR1 | TCG IR first-class atomic/ordering op；helper lowering |
| CPU-MEM-F1 | 架构内存错误 → guest trap；simulator fatal → 执行错误/故障 |
| CPU-MEM-CC1 | v1 cache functional，不做 coherence |
| CPU-IRQ-L1 | class 稳定 LineId + 名字；role 只是元数据 |
| CPU-IRQ-I1 | per-hart 输入线绑定；polled level source |
| CPU-TIME-T1 | TimeSource 只给 ticks；per-hart wake deadline 由 CPU 组件/`MttcgHart::wake_deadline` 提供 |
| CPU-BACKEND-R1 | CPU 组件与设备单元共用 `ExecutionBackend`；MTTCG 使用 `MttcgHart` |
| CPU-BACKEND-B1 | execution binding 选 backend；class 声明兼容性 |
| CPU-BACKEND-X1 | TCG 与 host-driven 执行层分开；KVM 不伪装成 TCG `MttcgHart` |
| CPU-BACKEND-K1 | 一个 ISA 一个 class；class 声明 execution binding；当前 x86 为 host-driven KVM，RISC-V/ARM 为 TCG（无 RISC-V/ARM KVM adapter） |
| CPU-BACKEND-H1 | backend 不可用显式报错；`auto` 显式且记录 |
| CPU-QUANTUM-Q1 | 固定 quantum；CPU step budget（1 指令=1 ns 伪时间）+ 设备 ns budget；free-running 统一到 guest timer/SimClock 轴 |
| CPU-LIFE-L1 | reset/snapshot/unrealize 在 container 级 |
| CPU-OWN-O1 | backend 借 `harts_mut()`；MTTCG disjoint `&mut Hart` |
| CPU-DEBUG-D1 | v1 trace + 基础 per-hart debug；GDB/watchpoint/plugin 以后 |
| CPU-MOD-H | 宿主后端接缝：call_conv/native_backend、aarch64 backend、CPU 只依赖 trait |
| CPU-MOD-P | CPU profile 契约：组件自持 profile 表 + `ProfileDescriptor` 发现元数据 |
| CPU-MOD-C | CPU CK 化：RISC-V/ARM 进 catalog，entry/boot 不直接构造 |
| CPU-MOD-B | boot/DTB 按 arch 分派，新增 ISA 不改 RISC-V 路径 |
| CPU-MOD-T | 接缝契约测试与门禁 |
