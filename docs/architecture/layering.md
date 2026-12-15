# 分层与 crate 边界

> 状态：讨论定稿 · 2026-12-11
>
> 本文是**决策记录**，不是迁移脚本。只记录顶层分层、依赖方向、crate
> 落点、测试布局和迁移阶段；具体 API/实现不在此文。
>
> 相关文档：`docs/design/cpu.md`、`docs/design/hotplug.md`、
> `docs/design/simulator-control-flow.md`、
> `docs/architecture/domain-execution-boundary-contract.md`、`docs/architecture/ip-model.md`、
> `docs/architecture/platform-model.md`。
>
> 范围：**rhetsim 模拟器仓库**。dev-platform 仓库的 `env/`、`scripts/`、
> `software/`、`sdk/`、`repos/`、`workspace/` 不在本文内。

## 1. 顶层分层

```text
rhetsim/
├── foundation/     # 稳定契约 + 可复用基础/机制
├── simulator/      # 模拟器产品机制
├── components/     # IP / 设备模型
├── entry/          # 入口 / 组合根（原 apps/）
├── tests/          # 所有测试（L0 内联，L1/L2/L3 分级）
├── tools/          # 维护/调试工具
├── platforms/      # 声明式平台数据（TOML）
├── scripts/        # 构建/运行脚本
├── docs/
└── templates/
```

含义：

- **foundation**：稳定契约 + 可复用基础/机制；组件、插件、SDK、模拟器
  机制都可以依赖；**policy-free**，不含设备 IP、模拟器产品策略或入口。
- **simulator**：模拟器产品机制；组件**不可依赖**。
- **components**：IP / 设备模型。
- **entry**：入口/组合根，负责 argv、Request、链接具体组件。
- **tests**：所有测试；L0 unit 内联，L1/L2/L3 按等级分目录。
- **tools**：维护/调试工具（如 `rhetsim-dbg`）。
- **platforms**：声明式 TOML 数据，不是 Rust crate。

`crates/` 这个目录名不再使用，避免和 Rust 的“crate = 编译单元”混淆；
原来的 `apps/` 改名为 `entry/`。

## 2. 依赖规则

```text
entry/       -> simulator/ + components/ -> foundation/
simulator/   -> foundation/
components/  -> foundation/
foundation/  -> 不依赖 simulator/、components/、entry/
tests/       -> 所有层
```

约束：

- `simulator/` 通过 `ComponentClass` / `ComponentCatalog` / registry 使用
  组件，**不直接依赖具体组件 crate**。
- `entry/` 负责把具体组件链接进来（`rhetsim-builtin`）。
- `components/` 只依赖 foundation，不依赖 simulator。
- `foundation/` 保持依赖倒置的底座地位。

## 3. foundation

```text
foundation/
├── rhetsim-core/                 # Unit/MemBus/IRQ/Boundary/CpuExec/
│                                 # ExecutionBackend/TimeSource 契约
├── rhetsim-component/            # ComponentClass/registry/context/
│                                 # lifecycle/scope/power/boundary 契约
├── rhetsim-component-macros/
├── rhetsim-fdt/                  # 通用 FDT 解析/构建
├── rhetsim-tcg/                  # 公共 IR/优化/codegen
└── rhetsim-cpu-profile/          # 原 rhetsim-riscv-isa
```

- `rhetsim-tcg` **只留公共 IR/优化/codegen**；per-arch frontend 移入各自
  CPU 组件（RISC-V 的 `decode`/`fp`/`jit` 从
  `rhetsim-tcg/frontends/riscv` 移到 `components/cpu/rhetsim-cpu-riscv`；
  ARM/aarch64 同理）。
- `rhetsim-cpu-profile` 是 generic profile crate：common
  `CpuProfileDesc` + `lookup(arch, model)`，per-arch module（`riscv` 现在，
  `arm`/`aarch64` 以后）；v1 静态 Rust 表，`platforms/` TOML override
  以后再加。
- `rhetsim-cpu-profile` **dependency-free**；CPU 组件、`rhetsim-manifest`、
  `rhetsim-dtb` 都依赖它。
- `rhetsim-tcg` 不再依赖 `rhetsim-cpu-profile`。

## 4. simulator

```text
simulator/
├── rhetsim-manifest/             # data/expand/validate
├── rhetsim-realizer/             # future（P2，从 manifest 抽出）
├── rhetsim-runtime/              # 通用执行引擎
├── rhetsim-hotplug/              # 热插拔控制面
├── rhetsim-dtb/                  # DTB builder
├── rhetsim-control/              # Request/MachineProvider/execute
└── rhetsim-qemu-adapter/         # 原 rhetsim-compat
```

### 4.1 manifest / realizer

- `rhetsim-manifest`：flat/expanded schema、expander、validator、loader、
  view。内部先模块化为 `data/`、`realize/`、`plans/`；目标是把
  Realizer/Platform/plans 抽成 `rhetsim-realizer`。
- `rhetsim-realizer`：**future，P2**。现在不建 crate；等 CPU/hotplug
  这轮改完、边界稳定后再抽。
- 目标结构下 `rhetsim-manifest` 只负责数据，`rhetsim-realizer` 负责
  expanded manifest → units/buses/boundaries/domains/power。

### 4.2 runtime

- `rhetsim-runtime` 只做**通用执行引擎**：scheduler、deterministic /
  MTTCG backend、BootSequencer、clock/time 协调。
- 正常依赖只有 foundation；per-arch adapter（`CpuExec`/`MttcgHart` 的
  实现）在各自 CPU 组件里。
- `CpuExec` / `MttcgHart` / `ExecutionBackend` 等 trait 必须在
  foundation（core/component），不能在 runtime；否则 CPU 组件会反向依赖
  simulator。
- runtime 里的 `[[bin]] rhetsim` 属于 entry 代码，迁移到 `entry/`。

### 4.3 hotplug

- `rhetsim-hotplug` 独立 crate：`HotplugController` service、确定性队列、
  accept/deny 策略、completion、slot 状态机。
- contracts（`HotplugContainer`、`SlotId`、`SlotState` 等）在
  foundation/component；root complex 组件实现 container。
- `rhetsim-control` / entry 负责 tick/接线。

### 4.4 dtb

- `rhetsim-dtb`：manifest/CPU profile → DTB；依赖 manifest、fdt、
  cpu-profile；产品特定输出，放 simulator。

### 4.5 control

- `rhetsim-control`：Request、MachineProvider、execute、编排
  （manifest → realizer → backend 选择 → run）、未来 monitor 控制面 API。
- entry 保持薄：argv → Request、Inspect/execute 分发。
- MachineProvider 注册表放 control 的模块；不再单独建
  `rhetsim-machines`。
- 依赖：manifest、realizer（future）、runtime、hotplug、dtb、foundation。

### 4.6 qemu-adapter

- `rhetsim-qemu-adapter`：原 `rhetsim-compat`；QEMU command-line + QMP
  兼容层。
- 依赖 control/manifest/foundation；entry 用 CLI 部分，control/monitor
  接 QMP；**不反向依赖 entry**，避免循环。

### 4.7 不建的 crate

- `rhetsim-exec-*`：不建。per-arch 执行适配在 CPU 组件；runtime 保持
  ISA-agnostic。
- `rhetsim-platform`：改名 `rhetsim-realizer`，且是 future（P2）。

### 4.8 simulator 内部依赖顺序

```text
manifest ──→ realizer*        (* future)
   ↑            ↑
  dtb         control ← runtime
   ↑            ↑     ← hotplug
   └────────────┘
qemu-adapter ──→ control
```

- runtime / hotplug 只依赖 foundation；
- dtb 依赖 manifest + fdt + cpu-profile；
- control 是唯一编排层；
- qemu-adapter 依赖 control，不反向。

## 5. components

```text
components/
├── cpu/
│   ├── rhetsim-cpu-riscv/        # CPU + RISC-V frontend
│   ├── rhetsim-cpu-arm/          # CPU + ARM frontend
│   ├── rhetsim-cpu-aarch64/      # future
│   └── rhetsim-cpu-x86/
├── accel/    ai2d/dpu/gpgpu/kpu/npu/perf-ai2d/perf-kpu
├── bus/      pci
├── cache/    cache
├── char/     virtio-console/virtio-rng
├── intc/     clint/gicv3/plic
├── io/       dma/i2c-dw/k230-media/mailbox/rng/uart
├── memory/   dram/gddr/sram
├── misc/     composite-npu/k230/sifive-test
├── net/      virtio-net
├── storage/  disk-image/io-sdhci/virtio-blk
└── virtio/   rhetsim-virtio
```

- `rhetsim-cpu-mock` 不再放 components；移入 `tests/fixtures/mock_cpu`。
- CPU frontend（decode/fp/jit）随 CPU 组件走；TCG 只留公共 IR。

## 6. entry

```text
entry/
├── rhetsim-cli/                  # 原 apps/rhetsim-cli
└── rhetsim-builtin/              # 原 rhetsim-components
```

- `rhetsim-cli`：`options.toml` + argv → ParsedArgs → Request；Inspect /
  execute 分发；输出与退出码。不实现设备/执行引擎，不判断 machine。
- `rhetsim-builtin`：内置组件聚合/link anchor，提供 `builtin_catalog()`；
  依赖具体组件 + `rhetsim-component`；由 entry 链接，control/simulator
  不依赖具体组件。
- runtime 的 `rhetsim` bin 迁移到 entry（具体 crate 名见未定项）。
- 未来 monitor/GDB 前端也放 entry。

## 7. tests

### 7.1 等级

| 等级 | 内容 | 位置 |
|---|---|---|
| L0 unit | 单 crate 逻辑 | 各 crate `src` 内联 `#[cfg(test)]` |
| L1 conformance | 组件 ABI/行为 | `tests/l1/conformance/` |
| L2 integration | manifest/runtime/fdt/cli/components | `tests/l2/{manifest,runtime,fdt,cli,components}/` |
| L3 system | 启动/closeout/bench | `tests/l3/system/`（Rust 驱动）；脚本在 dev-platform `scripts/tests/` |

### 7.2 目录

```text
tests/
├── Cargo.toml
├── fixtures/                     # 横切 fixture/harness，不是等级
│   ├── mod.rs                    # repo_root/cli_bin 等
│   ├── conformance/              # 原 rhetsim-component-test
│   └── mock_cpu/                 # 原 rhetsim-cpu-mock
├── l1/
│   └── conformance/
├── l2/
│   ├── manifest/
│   ├── runtime/
│   ├── fdt/
│   ├── cli/
│   └── components/
└── l3/
    └── system/
```

- L0 保持内联；`tests/` 从 L1 开始。
- `fixtures/` 被 L1/L2/L3 共用，不属于任何等级。
- target 命名：`l1_conformance_*`、`l2_<area>_*`、`l3_system_*`。
- 测试集：`smoke`、`component`、`runtime`、`platform`、`all`；
  `cargo test -p rhetsim-tests` / `./run.sh test <set>`。
- `tests/README.md` 与 `rhetsim-dev-platform:docs/memory/test-layout.md` 同步更新。

## 8. 重命名 / 移动 / 删除

| 现在 | 之后 |
|---|---|
| `crates/rhetsim-riscv-isa` | `foundation/rhetsim-cpu-profile` |
| `rhetsim-tcg/frontends/riscv` | `components/cpu/rhetsim-cpu-riscv/src/frontend/` |
| `crates/rhetsim-compat` | `simulator/rhetsim-qemu-adapter` |
| `crates/rhetsim-components` | `entry/rhetsim-builtin` |
| `crates/rhetsim-component-test` | `tests/fixtures/conformance` |
| `components/cpu/rhetsim-cpu-mock` | `tests/fixtures/mock_cpu` |
| `apps/` | `entry/` |
| `crates/` | `foundation/` + `simulator/` |
| `rhetsim-platform`（proposed） | future `rhetsim-realizer` |
| `rhetsim-exec-*`（proposed） | 不建 |

## 9. 迁移阶段

每个阶段保持 `cargo build` / `cargo test` 可运行；行为变更只能出现在明确
标出的阶段。

1. **Phase 0 — 文档**：本文件；处理 stale 的
   `docs/INDEX.md`（重写或删除）；更新
   `docs/design/simulator-control-flow.md` 的旧 crate 名。
2. **Phase 1 — 机械重命名/移动**：
   - `crates/` → `foundation/` + 新建 `simulator/`；
   - `apps/` → `entry/`；
   - `rhetsim-riscv-isa` → `rhetsim-cpu-profile`；
   - `rhetsim-compat` → `rhetsim-qemu-adapter`；
   - `rhetsim-components` → `entry/rhetsim-builtin`；
   - `rhetsim-cpu-mock` / `rhetsim-component-test` → `tests/fixtures`；
   - 更新 workspace `Cargo.toml`、path deps、脚本、文档。
3. **Phase 2 — frontend 归位**：`rhetsim-tcg/frontends/*` 移入对应 CPU
   组件；`rhetsim-tcg` 去掉 ISA 依赖。
4. **Phase 3 — runtime 边界**：`rhetsim` bin 移到 entry；
   `CpuExec`/`MttcgHart`/`ExecutionBackend` trait 上提 foundation；
   per-arch adapter 留在 CPU 组件。
5. **Phase 4 — manifest 模块化**：内部 `data/`、`realize/`、`plans/`；
   等接口稳定后再抽 `rhetsim-realizer`（P2）。
6. **Phase 5 — 新 crate**：`rhetsim-control`、`rhetsim-hotplug` 随对应
   功能实现创建，不只是移动。
   - **Phase 5A — 控制面抽取（完成）**：把 quick/manifest 的选择、
     manifest 构造、realizer 装配和 scheduler 运行收敛到
     `rhetsim-control`；entry 只保留 argv → `Request` 与前端渲染。
     批次与验收见 `docs/design/simulator-control-flow.md` §6：
     5A.1 骨架（完成，`5201b6b`）、5A.2 provider/接线（完成，
     `7a4dd81`…`b0586dd`）、5A.3 entry 收口（完成，`33e9cb4`）、
     `boot/root` 拆分（`ec4b345`）、`create_unit` 清理（`512a091`）、
     `5a-closeout` 门禁（`./run.sh test 5a-closeout`）。
   - Phase 5 的 hotplug 部分不在 5A 范围，按 A7/H1 计划另立。
   - **Phase 5B — CPU 模块化收口（完成，`fdb0d1f`…`cea38af`）**：宿主后端接缝
     （`call_conv`/`native_backend`、aarch64 后端）、CPU profile 泛化、
     RISC-V/ARM CPU CK 化、boot/DTB 按 arch 分派；验收见
     `docs/design/cpu.md` §7 与 `./run.sh test cpu-mod-closeout`。
7. **Phase 6 — tests 布局**：L1/L2/L3 目录、fixtures、target 命名、测试集。
8. **Phase 7 — dev-platform**：脚本/文档中的路径（`crates/`、`apps/`）同步；
   pin 到迁移后的 rhetsim 提交。

## 10. 未定项

- x86 flat payload 是普通 unit config，还是 provider/backend 变体；
- scenario 作为 Provider 的时间点（A6/A7）；
- runtime 的 `rhetsim` bin 迁到 entry 后具体放在哪个 crate；
- `rhetsim-cpu-aarch64` 组件的时间点；
- `rhetsim-realizer` 的抽取时间（P2）；
- `rhetsim-cpu-profile` 的 `platforms/` TOML override（S2，future）；
- `rhetsim-qemu-adapter` 的 QMP 是否以后并进 `rhetsim-control`；
- monitor / 控制面 API 细节；
- timing / CPI / cache coherence 模型。

## 11. 决策索引

| ID | 决策 |
|---|---|
| LAYER-TOP | foundation / simulator / components / entry（原 apps）/ tests / tools / platforms |
| LAYER-DEPS | entry→simulator+components→foundation；simulator→foundation；components→foundation |
| LAYER-FOUNDATION | core、component、component-macros、fdt、tcg、cpu-profile |
| LAYER-SIMULATOR | manifest、realizer(future)、runtime、hotplug、dtb、control、qemu-adapter |
| LAYER-COMPONENTS | CPU（riscv/arm/aarch64/x86）+ 设备目录 |
| LAYER-ENTRY | cli、builtin（原 components） |
| LAYER-TESTS | L0 内联；L1/L2/L3 分目录 |
| LAYER-FIXTURES | tests/fixtures（conformance、mock_cpu）横切 |
| LAYER-RENAMES | riscv-isa→cpu-profile、compat→qemu-adapter、components→builtin、apps→entry |
| LAYER-REMOVED | exec-* 不建；platform→realizer(future)；cpu-mock/component-test→tests |
| LAYER-MIGRATION | Phase 0–7 |
| LAYER-5A | Phase 5A 控制面抽取：Request/MachineProvider/execute、entry 收口、5A closeout |
| LAYER-5B | Phase 5B CPU 模块化收口：宿主后端接缝、profile 泛化、CPU CK 化、boot/DTB 分派 |
| LAYER-OPEN | 第 10 节未定项 |
