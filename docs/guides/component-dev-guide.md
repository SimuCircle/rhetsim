> [中文版](./component-dev-guide.zh-CN.md)

---

# RhetSim — Component Development Guide

> **状态：当前指南（RhetSim Component Kit / RCK）· 2026-12-15**
>
> 本文说明如何在当前 RhetSim 中编写、测试、打包和加载组件/IP。
> 架构与契约见 [`../architecture/ip-model.md`](../architecture/ip-model.md) 与
> [`../architecture/component-kit-abi.md`](../architecture/component-kit-abi.md)；
> Manifest 示例见 [`use-case-handbook.md`](./use-case-handbook.md)。

## 1. 两种作者路径

RhetSim 中“组件 = 插件 = IP”。同一个 `ComponentClass` 同时支持：

| 路径 | 适用场景 | 入口 |
|---|---|---|
| **静态 Component Kit 组件** | 树内组件、调试、作为模板起点 | `ComponentClass` + `register_component!`；模板 `templates/timer` |
| **动态 ABI v1 插件** | 不改模拟器/CLI、独立编译后加载与分发 | C ABI `rh_plugin_entry_v1`；模板 `templates/plugin-timer-rs`、`templates/plugin-timer-c` |

两条路径共用同一份元数据、工厂、生命周期与 conformance harness；动态插件
额外需要 IP 包描述（`ip.toml`）才能安装进本地 IP 库。IP class crate 只依赖
`rhetsim-kit` façade 与 allowlist foundation 契约（`rhetsim-pci`、
`rhetsim-virtio-api`、架构基础 crate 等；详见
[`../architecture/layering.md`](../architecture/layering.md)），不得直接依赖
`rhetsim-core`、`linkme` 或兄弟组件；独立模型 crate 通过
`register_model_provider!` 接入 class crate，而不是反向依赖功能模型。
`scripts/check-component-deps.sh` 覆盖全部 class/model crate。

## 2. 快速开始

从 timer 模板创建组件 crate：

```bash
rhetsim component new my-timer --dir ./my-timer
# 或者直接复制 templates/timer
cargo test --manifest-path ./my-timer/Cargo.toml
```

最小目录结构：

```text
my-timer/
├── Cargo.toml            # 只依赖 foundation 契约（+ serde/serde_json）
├── src/lib.rs            # 配置、寄存器、Unit/MemTarget、ComponentClass 工厂
└── tests/
    ├── conformance.rs    # Component Kit conformance
    └── manifest.rs       # 经 Realizer 实例化的最小 Manifest 测试
```

`templates/timer` 是独立 workspace，演示：

- `#[derive(ComponentConfig)]`（带 draft-07 schema 与 `serde` 默认值）；
- `regs!` + `RegisterBank` 寄存器存储与访问策略；
- `Unit` / `MemTarget` / `IrqOutput` / `Clock` / `Trace`；
- `ComponentClass::builder(...)` + `register_component!`；
- conformance 与 manifest 测试。

## 3. 组件结构

### 3.1 带类型的配置

组件配置是普通的 serde 数据，使用 `ComponentConfig` derive 生成 schema 并
由 manifest validator 校验。建议：

```rust
#[derive(Debug, Clone, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
pub struct TimerConfig {
    #[serde(default = "default_period")]
    pub period_ns: u64,
}

fn default_period() -> u64 { 1_000 }
```

- 拒绝未知字段，避免静默忽略拼写错误；
- 默认值在 schema 中可声明；
- 配置只放设备自身属性，不放地址/IRQ/拓扑（那些归 manifest 的 domain/bus/
  boundary）。

### 3.2 寄存器与 MMIO

小设备优先使用 `rhetsim_kit::regs!` 定义寄存器表与
`RegisterBank`：

```rust
rhetsim_kit::regs! {
    pub mod timer_regs {
        CTRL   = 0x00, u32, rw, 0x00;
        STATUS = 0x04, u32, ro, 0x00, special;
        COUNT  = 0x08, u32, ro, 0x00, special;
        PERIOD = 0x0c, u32, rw, 0x03e8;
    }
}
```

特殊读/写语义（例如读时更新状态）在 `MemTarget::read/write` 中先处理，再
回退到 `RegisterBank::read_at/write_at`。把 `RegisterMap` 挂到
`ComponentClass` 上，validator 与工具即可知道寄存器布局。

`ComponentBehavior` 也承载通用平台编排元数据：`boot.requirements` 声明
资产/角色需求，`attach` 声明 CLI 设备挂载能力（block/net、PCI/media slot），
`companions` 声明 author manifest 的默认伴随单元（配置中的 `"$self"` 会替换为
所属 unit id）。`SystemDescriber` 通过 `SystemDescSink::bind_unit` /
`bind_node` 绑定节点，供 `DtbOverlay` 解析预编译 DTB 中的符号 phandle。

### 3.3 Unit、MemTarget 与 IRQ

- `Unit::id()` / `kind()` 与生命周期方法
  （`realize`/`unrealize`/`reset`/`quiesce`/`reset_on_domain_lifecycle`/
  `set_power`/`shutdown`）：`Unit` 本体只保留身份与生命周期；
- 横切能力通过 `rhetsim_kit::unit::unit_capabilities!` 注册到每类型的静态
  `CapabilityTable`，并同时实现运行时 `UnitCapabilities` 与静态
  `UnitCapsSchema::declared_caps()`，例如：
  ```rust
  use rhetsim_kit::unit::{unit_capabilities, RealizeCtx, Unit, UnitId};

  unit_capabilities! {
      Timer {
          mem_target: |this| Some(this),
          irq_source_descs: |_| Some({ /* &[IrqSourceDesc] */ }),
          metrics_source: |this| Some(this),
      }
  }
  ```
- 调用方按类型查询能力：`capability::<MemTargetCapability>()`、
  `capability_mut::<ExecutionBackendCapability>()`、
  `capability_owned::<IrqSinkCapability>()`、
  `into_capability::<MttcgHartCapability>(input)`、`shared::<T>()`；
  需要能力转换（例如 `MachineCoreControlCapability`）时不再由平台 downcast
  具体类型；
- `UnitCaps` 由已注册视图派生（`ADDRESSABLE`、`IRQ_SOURCE`、`EXECUTABLE`、
  `DEBUGGABLE`、`SNAPSHOTTABLE`、`TRANSACTIONAL`、`TIMED`、`IRQ_SINK`、
  `IRQ_PROVIDER`、`COMPOSITE`），不再手写 `Unit::caps()`；运行时统一通过
  `UnitCaps::of(&dyn Unit)` 查询；新增能力只扩展 `CapabilityTable`，
  `scripts/check-arch-contracts.py` 的 `UNIT-001`/`UNIT-002` 门禁锁定
  `Unit` trait 方法数不增长且禁止 `impl Unit` 里重新出现旧能力方法；
- `MemTarget`：`target_id()`、`base()`、`size()`、`read(offset, size)`、
  `write(offset, size, value)`，访问大小用 `MemAccessSize`；注册为
  `mem_target` 后派生出 `ADDRESSABLE`；
- `Unit::realize(ctx)`：从 `RealizeCtx` 解析资源句柄，例如
  `IrqOutput::resolve(ctx.irq_router, self.id(), "irq")`；
- `Unit::reset()`：恢复上电默认状态，并降下电平 IRQ；
- 通用机器核控制（JIT 开关、直接内存映射、局部核心/辅助镜像 boot handoff）
  通过 `MachineCoreControlCapability` 暴露，平台不 downcast 具体 CPU 类型；
- `Unit::reset_on_domain_lifecycle()`：域生命周期是否 reset 该单元（边界
  plumbing 可返回 `false`）。

组件不直接持有其他域或具体总线的句柄；跨域/跨边界资源通过
`RealizeCtx` 与 host 提供的句柄访问。

### 3.4 ComponentClass 与注册

```rust
pub fn timer_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder("component-timer", ComponentCategory::Io)
        .version(env!("CARGO_PKG_VERSION"))
        .caps(UnitCaps::ADDRESSABLE | UnitCaps::IRQ_SOURCE)
        .roles(&[ComponentRole::MmioDevice, ComponentRole::IrqSource])
        .fidelities(&[FidelityLevel::Functional])
        .models(&[ModelDesc::new("functional", FidelityLevel::Functional)])
        .config::<TimerConfig>()
        .registers(RegisterMap { registers: timer_regs::REGS.to_vec(), arrays: Vec::new() })
        .unit_factory(|ctx| {
            let config = ctx.config::<TimerConfig>()?;
            Ok(Box::new(Timer::new(
                ctx.id.as_str(),
                config.period_ns,
                ctx.clock(),
                ctx.trace("component-timer"),
            )))
        })
        .build()
}

rhetsim_kit::register_component!(timer_class, TIMER_CLASS_REGISTRATION);
```

`ComponentClass` 的能力集合由 `.unit_caps::<Timer>()` 从 Unit 的
`UnitCapsSchema::declared_caps()` 自动派生，内置组件不再手写 `.caps(...)`；
插件/动态 class 使用 `.explicit_caps(parse_caps(descriptor.caps))`。

`ComponentClass` 的元数据是 manifest 校验、工具发现与 conformance 的单一
来源；内置组件和外部插件走同一个注册路径。

## 4. 模型族（ModelDesc）

每个组件在每种支持的 fidelity 上提供一个 `ModelDesc`，工厂按级别注册：

```rust
use rhetsim_kit::class::{ModelDesc, ModelGuarantees};
use rhetsim_kit::{MetricDesc, MetricKind, MetricUnit};

const JOBS: MetricDesc = MetricDesc {
    name: "jobs",
    unit: MetricUnit::Count,
    kind: MetricKind::Counter,
    invariant: true,
    description: "completed jobs",
};

let models = [
    ModelDesc::new("functional", FidelityLevel::Functional)
        .guarantees(ModelGuarantees::FUNCTIONAL)
        .metrics(&[JOBS]),
    ModelDesc::new("performance", FidelityLevel::Loose)
        .guarantees(ModelGuarantees::EVENT_TIMED)
        .metrics(&[JOBS]),
];

ComponentClass::builder("acme-accel", ComponentCategory::Accelerator)
    .fidelities(&[FidelityLevel::Functional, FidelityLevel::Loose])
    .models(&models)
    .unit_factory(build_functional)
    .unit_model_factory(FidelityLevel::Loose, build_timed)
    .build()
```

- `factory_for(level)` 选择对应级别工厂，缺失级别回退到主工厂；
- 标为 `invariant` 的 metrics 必须在所有模型上产生相同值；
- `EVENT_TIMED` 表示完成延迟到 `TimingModel` 事件；`ACCOUNTING` 同步完成但
  记录时长；`TIMING_ONLY` 表示纯延时/无数据面性能模型（`io_contract = false`，
  不承诺 guest 输出，conformance 跳过 canonical 事件序列比较）；
- 用 `--fidelity` / `--fidelity-for kind=level` 选择模型。

## 5. 测试与 Conformance

复制模板时保留 conformance 与 manifest 测试：

```rust
#[test]
fn timer_conformance() {
    Conformance::new(timer_class().expect("timer class"))
        .config(serde_json::json!({"period_ns": 1000}))
        .case("timer_expires", |platform| {
            platform.mmio_write(timer_regs::CTRL, MemAccessSize::U32, 1)
                .map_err(|error| error.to_string())?;
            platform.clock().advance_by(2000);
            let status = platform
                .mmio_read(timer_regs::STATUS, MemAccessSize::U32)
                .map_err(|error| error.to_string())?;
            if status & 1 == 0 {
                return Err("timer did not expire".to_string());
            }
            Ok(())
        })
        .run()
        .assert_ok();
}
```

`tests/manifest.rs` 再用 `Realizer::with_catalog(...)` 实例化一个最小
manifest，确保 kind、配置和总线映射在真实 Realizer 路径上可解析。

常用命令：

```bash
cargo test --manifest-path templates/timer/Cargo.toml
rhetsim conformance ./my-timer
rhetsim validate manifest.toml
rhetsim inspect manifest.toml --list-domains
```

Conformance 自动覆盖 metadata、models、config、realize、reset、unrealize、
fidelity/multi-instance；MMIO/IRQ/DMA 与错误路径由组件通过 `.case(...)` /
`.cross_model(...)` 补充；`ip install` 当前运行自动用例与包内代表 config。
新增组件时应补上设备特定 case，并保证 `reset()` 后状态与上电默认一致、
IRQ 正确撤销。

## 6. 动态插件（ABI v1）

需要独立编译、分发而不修改模拟器链接时，使用 ABI v1 插件：

- **Rust**：`rhetsim-plugin` + 模板 `templates/plugin-timer-rs`；
  `export_plugin_entry!` 导出 `rh_plugin_entry_v1`，提供 panic 安全 guard
  与 host callback 封装；
- **C**：直接实现 `foundation/rhetsim-plugin-abi/include/rhetsim_plugin.h`；
  模板 `templates/plugin-timer-c`。

构建与调试加载：

```bash
cargo build --manifest-path templates/plugin-timer-rs/Cargo.toml
rhetsim --plugin <target>/libplugin_timer_rs.so --list-units --json
rhetsim --plugin <target>/libplugin_timer_rs.so validate manifest.toml

cc -shared -fPIC -std=c11 -I foundation/rhetsim-plugin-abi/include \
   templates/plugin-timer-c/timer_plugin.c -o /tmp/librhetsim-timer-c.so
rhetsim --plugin /tmp/librhetsim-timer-c.so --list-units --json
```

ABI v1 的关键约定（详见
[`../architecture/component-kit-abi.md`](../architecture/component-kit-abi.md)）：

- 入口导出 `rh_plugin_entry_v1`，返回 `RhPluginV1`/`RhClassDescV1`；unit 是 opaque handle + `RhUnitOpsV1`（create/destroy/validate_config/realize/reset/mmio_read/mmio_write/mmio_size）；`RhClassDescV1` 可选追加 `profiles` JSON 元数据；
- config 走 JSON schema，不映射 C struct；host 通过 `RhHostApiV1`/`RhHostUnitV1` 提供 log/error、clock、trace、DMA read/write 与 IRQ set 回调；
- v1 支持的 roles 以头文件 `RH_ROLES_SUPPORTED_V1` 为准（仅 MMIO device、IRQ source、DMA initiator、memory 四项；保留位/扩展位拒绝）；caps 为 addressable、IRQ source（其余位留后续）；C 头与 Rust 常量由单元测试逐项校验一致；
- 所有 `extern "C"` 入口不得 unwind；Rust 侧用 `catch_unwind` 转成错误码，宿主侧也对 entry/vtable 调用做 `catch_unwind` 隔离（插件侧仍须在导出边界内捕获）；
- 所有权不跨 allocator；插件分配的对象由插件 destroy；
- 版本协商：ABI major 必须匹配，plugin minor ≤ host minor；plugin/class `version` 必须是严格 SemVer 2.0.0（仅用于身份/pin，不参与 ABI 兼容判断）；C struct 只追加字段；
- 宿主回调限制 `RhStr` 长度 ≤ `RH_MAX_TEXT_BYTES`、DMA ≤ `RH_MAX_DMA_BYTES`，并校验空指针、范围溢出和伪造错误 buffer；
- 声明线程安全级别（`thread_safe` / `host_locked` / `single_thread`）；
- 动态插件是受信任的进程内 native 代码，没有沙箱；conformance 是质量门禁
  而非安全边界。

同一个模型应可同时构建为静态 `ComponentClass` 与 cdylib，并跑同一套
conformance（static/dynamic parity）。

## 7. IP 交付包

要把动态插件放进本地 IP 库并通过 conformance 门禁安装，打包成目录：

```text
my-ip/
├── ip.toml                 # 包元数据、class 与平台库声明
├── lib/                    # 当前平台动态库
├── config/                 # 可选：代表配置（供 conformance）
└── docs/                   # 可选：集成说明与限制
```

实际 v1 `ip.toml` 形状（schema_version = 1）：

```toml
schema_version = 1
name = "acme-uart16550"
version = "1.2.0"
abi = "1.0"
license = "Apache-2.0"
source = "local"            # 可选，默认 "local"
description = "..."         # 可选

[[class]]
kind = "acme-io-uart16550"
config = "config/conformance.json"   # 可选：conformance 代表配置

[[library]]
platform = "linux-x86_64"           # <os>-<arch>
path = "lib/libacme_uart16550.so"
```

安装与管理：

```bash
rhetsim ip install ./my-ip
rhetsim ip list --json
rhetsim ip remove acme-uart16550@1.2.0
rhetsim run manifest.toml --ip acme-uart16550
```

- 本地库根目录由 `RHETSIM_IP_DIR` 指定，否则用 XDG 数据目录
  （`~/.local/share/rhetsim/ip`）；
- `install` 验证包结构、ABI、host 平台库，对每个声明的 class 运行
  conformance，成功后写入 `install.json`、conformance 报告与
  `audit.jsonl`；失败不会安装；
- `--ip <name[@version]>` 在启动时校验已安装包 digest 与报告后加载；
  `--plugin <path>` 直接加载原始动态库（作者/调试用）；
- 开发者 monitor 提供 `ip list|install|remove|load|unload`；卸载时存在
  活跃实例会被拒绝（`busy`）。`--plugin` 注册是进程生命周期；
  `--ip` 启动预加载由 Session 接管强引用，monitor 的 `ip unload` 会移除
  class 并在最后一个库引用释放时 `dlclose`。

生命周期与包格式细节见 [`../architecture/ip-model.md`](../architecture/ip-model.md)
§3–§4。

## 8. 在 Manifest 中使用组件

最小 flat manifest 示例（来自 template 测试）：

```toml
name = "my-timer-platform"

[[units]]
id = "timer0"
kind = "component-timer"
[units.config]
period_ns = 1000

[[buses]]
kind = "mem"
id = "sys-bus"
initiators = []
targets = [{ unit = "timer0", base = 0x1000, size = 0x100 }]
```

多域、boundary、boot sequence 等用法见
[`use-case-handbook.md`](./use-case-handbook.md) 和 `platforms/cpu/`
下的参考 manifest。

## 9. 检查清单

- 组件只依赖 foundation 契约；不依赖 simulator/entry/其他组件；
- 配置拒绝未知字段，默认值明确；
- `reset()` 恢复默认状态并清理 IRQ/内部定时器；
- MMIO 访问大小与寄存器宽度匹配，只读/保留位行为确定；
- IRQ 源端口命名稳定，`realize()` 解析失败时不静默成功；
- 保留并扩展 conformance 与 manifest 测试；
- 需要分发时提供 `ip.toml`、对应平台动态库与代表配置，跑通
  `rhetsim ip install`；
- 改动同步更新本指南与相关契约文档。

实现、门禁与历史收口记录在 dev-platform `rhetsim-dev-platform:docs/memory/`；组件开发套件正式名
为 **RhetSim Component Kit（RCK）**，接口称 **Component API**。
