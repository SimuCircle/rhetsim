# Security 设计决策

> 状态：设计决策 · 2026-12-15
>
> 本文是平台安全（world / 内存保护 / 设备隔离）的**决策与契约记录**；
> 具体实现接口以 core/component crate 为准。
>
> 相关文档：`docs/design/cpu.md`、`docs/design/interrupt.md`、
> `docs/design/evidence.md`、`docs/architecture/domain-execution-boundary-contract.md`、
> `docs/design/hotplug.md`、`docs/architecture/component-kit-abi.md`、
> `docs/design/x86-kvm.md`、`docs/design/power-clock-reset.md`。

## 1. 范围与目标

- 平台 world 模型：`SecurityWorld` / `MemSecurity`；
- per-arch 映射：ARM TrustZone、RISC-V PMP/M-mode、x86 KVM；
- 检查与执行面：MemBus、CPU、DMA、边界、设备 MMIO；
- 声明面与运行时来源；
- RISC-V PMP/Smepmp 与 world 的组合；
- 中断/设备的安全范围；
- TrustZone 的声明契约；
- evidence / checker 集成。

v1 目标（SEC-SCOPE-A）：**平台功能隔离 + 已有架构机制**。功能化的是
world/attrs 检查、RISC-V PMP、DMA/MMIO 隔离；TrustZone/GIC security/
TZASC/firewall/secure boot 只声明/test double，不声称完整安全硬件模型。

非目标：secure boot、crypto、attestation。

## 2. World 模型（SEC-WORLD-A）

现有枚举：

- `SecurityWorld { Normal, Secure, Realm, Root }`
- `MemSecurity { NonSecure, Secure, Realm }`

语义：

| world | 使用者 | guest 可见 |
|---|---|---|
| `Root` | 平台/host 发起者（loader、monitor、host 服务） | 否 |
| `Normal` | guest 非安全世界（ARM NonSecure、RISC-V S/U、x86 guest） | 是 |
| `Secure` | ARM Secure state；RISC-V M-mode（machine firmware） | 是（架构相关） |
| `Realm` | ARM RME，v1 只声明 | 是（声明） |

访问规则（MemBus 权威）：

- `NonSecure`：所有 world 可访问；
- `Secure`：仅 `Secure` / `Root`；
- `Realm`：仅 `Realm` / `Root`；
- Normal 只能访问 NonSecure；Secure 可访问 Secure/NonSecure；Realm 可访问
  Realm/NonSecure（不可访问 Secure）；Root 全可访问。

per-arch 映射：

| 架构 | 映射 |
|---|---|
| ARM | NonSecure→Normal；Secure state→Secure；EL3 monitor→Root；Realm→Realm（声明） |
| RISC-V | M-mode→Secure；S/U/H 衍生模式→Normal；无 Realm |
| x86/KVM | guest→Normal；host/KVM 平台服务→Root；无 Secure/Realm |

## 3. 检查与执行面（SEC-ENFORCE-A）

- **MemBus 统一强制**：每次 read/write 携带 initiator context
  （initiator id + world）；MemBus 按 mapping 的 `security` 检查。
  CPU、DMA、设备 MMIO 走同一套检查；`DmaPort` 的显式检查保留，
  但 MemBus 检查为权威。
- **范围访问逐块强制**：`read_bytes`/`write_bytes` 按 mapping 边界与
  `DMA_CHUNK_BYTES` 上限分块，每一块单独检查 world，跨 mapping 进入
  Secure/Realm 的后续字节同样被拒；全部块校验通过前不读取/不写入任何
  数据；单次长度超过 core `MAX_DMA_BYTES`（64 MiB）直接拒绝。
- **越权硬拒绝与 checker 模式无关**：只读写入、不可读读取、越界为规则
  硬错（`PermissionDenied`/`AddressNotMapped`），Off/Warn 模式下 checker
  仅记录、不放行；`misaligned` 保持 report-only（对齐拆分是 CPU 层契约，
  非授权规则），但仍继续执行越界与读写权限检查，不提前放行；原子
  RMW/CAS 同时要求读与写权限；`U128` 访问在 64 位 `MemTarget` 接口上
  显式返回 `InvalidAccessSize(16)`。
- 拒绝的两种表现：
  - **CPU 发起者**（hart）：映射为架构 fault（RISC-V access fault /
    ARM abort），guest 可处理；
  - **DMA/设备/平台发起者**：`SecurityViolation`（DMA 为
    `PermissionDenied`/`DmaStatus`），进 checker/evidence。
- `SecurityBoundary` 的 view 检查保留，作为边界两侧的显式视图约束，
  但不再是唯一执行点；其规则必须与 MemBus 一致（Secure 需
  Secure；Realm 需 Realm；Root 只存在于平台级、不跨边界）。
- 现有 `DmaPort` 的显式检查保留，负责翻译后的目标和 typed status；
  MemBus 检查为权威。

## 4. 声明面与运行时来源（SEC-DECL-A）

静态声明：

- domain 默认 world（默认 Normal）；
- memory region 的 `security` 属性；
- `SecurityDomain` boundary 的两侧 world；
- translation domain / DMA stream 的 world 约束；
- 平台/host 发起者（loader、monitor）标 Root，只允许平台域。

运行时派生：

- CPU 当前 world 从架构状态派生（RISC-V 特权级、ARM secure state、
  x86 Normal）；
- DMA world 来自 requester/stream；
- guest 组件默认 Normal。

validator：

- Root 只能出现在平台域；
- Secure 内存必须由 secure 侧/平台可达；
- Normal 发起者不能声明 Secure-only 路由；
- DMA stream world 与 translation domain 一致；
- 声明了但未实现的 TrustZone 特性 → “declaration only” 告警。

## 5. RISC-V PMP/Smepmp（SEC-PMP-A）

- PMP 已功能化：16 entry、M/S/U、L/MML/MMWP/RLB；检查物理地址。
- 两层独立、都执行：
  1. CPU 先做 PMP 检查；拒绝 → guest access fault（cause 1/5/7），
     不进入 MemBus；
  2. 通过后，以当前 hart 的 world（M→Secure、S/U→Normal）做 MemBus
     security 检查；拒绝 → 同样映射为 guest access fault。
- PMP 是 RISC-V per-hart 物理保护权威；平台 world 额外保护 `MemSecurity`
  区域。
- M-mode 在 PMP 允许时可访问 Secure 内存；S/U 即使 PMP 放行也只能访问
  NonSecure。
- Smepmp 的 MML/MMWP/RLB 语义保持；PMP 锁不影响 world 检查。

## 6. 设备与中断安全（SEC-DEVICE-A）

功能化：

- 设备 MMIO/寄存器区域可标 `MemSecurity`；CPU/DMA world 检查覆盖
  MMIO；
- DMA stream/translation domain 的 world 约束；
- `SecurityBoundary` view 检查。

声明/test double：

- GIC security state（Group0/1S/1NS）、FIQ/secure interrupt 投递；
- secure device assignment/discovery；
- TZASC/TZPC/firewall/MPU；
- v1 IRQ line/路由不带 world。

非目标：

- secure boot、crypto、attestation；
- 完整 TrustZone 硬件模型。

## 7. TrustZone 声明契约（SEC-TZ-A）

- CPU world 是 **per-hart**：
  - 契约：`security_world(hart)` / `switch_world(hart, target)`；
  - 平台 initiator context 使用该 hart 的当前 world；
  - RISC-V 按特权派生；ARM 未来实现 EL3/SCR/secure state；x86 Normal。
- 声明面：
  - ARM TrustZone（EL3/SCR/secure state）；
  - GIC security state（Group0/1S/1NS/FIQ）；
  - secure timer；
  - TZASC/TZPC/firewall；
  - secure device assignment；
  - 用 manifest descriptor/capability + test double 表达；validator 告警。
- `switch_world` 未实现时返回 `NotSupported`，不静默成功；
  声明了但需要行为的场景显式失败。
- 非目标：secure boot、crypto、attestation。

## 8. Evidence / checker（SEC-EVID-A）

两类事件：

1. **平台违规**（DMA/设备/边界/平台发起者）：
   - `SecurityViolation` → checker violation（code + source + step + 详情）；
   - canonical 事件；
   - `CheckerMode::Fail` 下 run/evidence 失败。
2. **guest 架构行为**（PMP/CPU world 拒绝）：
   - 架构 fault，guest 可处理；
   - 按 scope 确定性进 canonical/trace；
   - 不算 checker violation。

规则：

- 安全配置（world 声明、memory attrs、boundary/stream world）进入
  manifest / evidence digest；
- Root initiator 声明可见；
- 错误注入由 core `ErrorInjector`/`TestErrorInjector` 接口与 test double
  接入同一 violation 面（不是完整硬件模型）；
- deterministic scope 的 canonical 事件可 replay；host-driven/observed
  不承诺。

## 9. 与其他子系统的关系

### CPU

- per-hart world 契约；RISC-V PMP；x86 machine core host→Root。
- CPU snapshot/reset 要包含安全状态（TrustZone 实现后）；v1 RISC-V
  特权级已在 CPU 状态内。
- CPU config 不新增 world 字段（CPU-CFG-BOUNDARY）。

### Memory / DMA / IOMMU

- MemBus 统一检查；DmaPort 翻译后用 world 检查目标；
- TranslationDomain/SecurityWorld 的关系沿用 memory 决策（SC1）；
- x86 guest RAM 是 observed memory，world 检查仍适用。

### Interrupt

- IRQ 路由 v1 world-agnostic；GIC security state 声明；
- FLR/reset 不影响 world/security 配置（作用域见
  `docs/design/power-clock-reset.md` §3.4）；security boundary 保持。

### Boundary / hotplug

- `SecurityDomain` boundary 的 view 检查；
- secure device 的 slot/BAR/INTx 声明；hotplug 不改变 world 配置；
- 物理 presence/power 仍由平台拥有。

### Evidence

- §8；security violation 进 checker；guest fault 进 trace；
- 覆盖矩阵标 `◐` 的地方不声称完整模型。

### Component Kit

- 外部插件仍是受信任 native 代码（CK-SEC1），不是安全沙箱；
- 动态插件 DMA 必须声明 `RH_ROLE_DMA_INITIATOR`；未声明的 class 调用 DMA
  回调被 host 拒绝（`RH_ERR_NOT_SUPPORTED`）；
- host 在 realize 时把插件 DMA 绑定到边界 DMA port `<qualified-unit-id>.dma`：
  经 `DmaPortGuestMem` 执行翻译、stream/权限、QoS 与目标检查，并以组件
  world 检查 MemBus；平台声明了 `DmaPort` 或 `TranslationDomain` 而 unit
  没有匹配 port 时 realize fail-closed，禁止回退到裸 MemBus；
- 仅当平台没有 boundary DMA/翻译域时才允许 identity 回退（域内 MemBus +
  组件绑定 world）；此时 host DMA 的 initiator 仍为 0，Normal-world 插件
  对 Secure/Realm mapping 的访问被 MemBus 拒绝；
- `ip install/load` 是 dev 动作，与 guest world 模型无关。

### Control plane

- dev/user audience 分离（控制面 SEC1）；
- 安全配置修改是 dev 操作；guest 不能改 world/memory attrs。

## 10. 后续扩展

- initiator/world context 的扩展 API（更多 CPU/DMA/设备路径）；
- per-hart world 契约在 CPU 组件与 `Unit` 生命周期中的细化落点；
- validator 安全规则与告警级别细化；
- GIC security state/secure timer 的 descriptor 形状；
- TZASC/TZPC/firewall 的 manifest 表达；
- secure memory region 的 manifest 声明位置；
- world switch 的硬件模型与事件分类（canonical vs observed）；
- RISC-V H 扩展下的 world 派生细节；
- TrustZone 快照/迁移状态；
- 安全覆盖矩阵的细化。

## 11. 决策索引

| ID | 决策 |
|---|---|
| SEC-SCOPE-A | v1 平台功能隔离 + 已有架构机制；TrustZone/TZASC/firewall 声明/test double；`switch_world` 契约保留 |
| SEC-WORLD-A | Root 平台/host；Normal/Secure/Realm guest；per-arch 映射 |
| SEC-ENFORCE-A | MemBus 统一强制；initiator context 带 world；CPU→架构 fault，DMA/设备→violation |
| SEC-DECL-A | 静态声明 + 运行时派生；Root 只平台域；validator 规则 |
| SEC-PMP-A | PMP 与 world 两层都执行；PMP 拒绝→guest fault；M→Secure，S/U→Normal |
| SEC-DEVICE-A | 设备 MMIO 可带 MemSecurity；GIC security/FIQ/firewall 声明；IRQ 无 world |
| SEC-TZ-A | per-hart world 契约；TrustZone 声明面；未实现 `switch_world` 显式失败 |
| SEC-EVID-A | 平台违规进 checker/canonical；guest fault 进 trace；配置进 digest |

沿用：CPU-MEM-F1、IRQ-IC1/IX1、A6-CK1/TL1、HP-U2/PW1、CK-SEC1、
控制面 SEC1。
