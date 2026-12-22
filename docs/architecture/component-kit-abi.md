# Component Kit ABI（A7）设计决策

> 状态：ABI v1 决策与接口契约 · 2026-12-15（2026-12-22 增补外部 IP 边界 DEC-007）
>
> 本文记录 **Component Kit ABI v1** 的边界、决策与接口契约；C 结构体/函数
> 声明以 `foundation/rhetsim-plugin-abi/include/rhetsim_plugin.h` 为准。
>
> 相关文档：`docs/architecture/ip-model.md`、`docs/architecture/platform-model.md`、
> `docs/architecture/layering.md`、`docs/design/evidence.md`、`docs/design/cpu.md`、
> `docs/design/hotplug.md`、`docs/design/interrupt.md`。

## 1. 范围与目标

A7 的目标：让组件/IP 可以被外部作者编写、打包、安装、加载，而不改
模拟器核心/CLI。

v1 只做**设备类组件**的动态 ABI；CPU/exec/boundary 仍保持内置。

**外部 IP 边界（`DEC-007`，2026-12-22）**：ABI v1 的外部动态 IP 范围冻结为
简单设备（显式 manifest + MMIO/IRQ/DMA/简单 memory + `Functional`
fidelity）。DPU/GPGPU/Corundum/CPU 等复杂/平台内 IP 在 v1.0 以内置
`ComponentClass` 参考模型交付；完整外部 IP（`ComponentBehavior`/
`SystemDescriber`、`ModelDesc`/evidence/metrics、timer/async/生命周期、
PCIe endpoint/composite/executable 等）作为 ABI v2 的 post-v1.0 触发式
工作流，不在 v1.0 范围内。

## 2. 覆盖范围（A1）

v1 覆盖：

- MMIO / IRQ / DMA / 简单 memory 设备；
- UART、timer、accelerator、DMA engine、SRAM 等。

v1 不做：

- CPU / `ExecutionBackend` 动态 ABI；
- Boundary / TranslationDomain / IOMMU / fabric 插件（平台机制，不是 IP）；
- 总线、复杂 memory controller；
- executable / PCIe RC / endpoint / composite 的动态 ABI。

builtin 和 external 共用同一个 `ComponentClass` 模型，只差链接时刻；
外部动态来源标 `ComponentSource::External`。

### 2.1 外部 IP 能力矩阵（DEC-007）

| 能力 | 内置 `ComponentClass` | ABI v1 外部插件 | ABI v2（post-v1.0，`DEC-007` 触发） |
|---|---|---|---|
| MMIO / IRQ / DMA / 简单 memory | ✅ | ✅ 显式 `ip.toml`、Session `ip load/unload`、`<unit-id>.dma` `DmaPort`/`TranslationDomain` 绑定 | 扩展显式 `DmaPort`/IOMMU 句柄与翻译域交互 |
| `ComponentBehavior` / `SystemDescriber` / DT/ACPI | ✅ | ✗ 动态描述符不携带；realizer 跳过并告警 | 目标能力（外部设备 DT/ACPI） |
| `ModelDesc` / `ModelEvidence` / metrics | ✅ | ✗ 仅 `Functional`；非 `Functional` 在 load 阶段拒绝 | 目标能力（跨 ABI 模型证据/metrics） |
| timer / async / tick | ✅ 内置实现 | ✗ 仅 host clock 回调，无调度契约 | 目标能力 |
| quiesce / shutdown / power / snapshot / metrics / trace 专用入口 | ✅ 内置生命周期 | ✗ 仅通用 vtable | 目标能力 |
| PCIe endpoint / composite / executable / CPU | ✅ 内置 | ✗ | 按需求扩展 |
| boundary / IOMMU / fabric 插件 | ✅ 平台机制内置 | ✗ | 仍按平台机制评估，不作为普通 IP 插件 |

DPU Gen1/Gen2a、Corundum NIC、Sagora GPGPU、ARM/RISC-V CPU 等 v1.0 首批
复杂 IP 以内置 `ComponentClass`/参考模型交付；外部作者在 ABI v1 可交付
简单设备。ABI v2 的完整范围与触发条件见
`rhetsim-dev-platform:docs/plans/decisions.md` `DEC-007`。

## 3. ABI 边界（B1）

- 插件导出 `rh_plugin_entry_v1(const RhHostApiV1*, RhErrorV1*) ->
  const RhPluginV1*`；头文件为
  `foundation/rhetsim-plugin-abi/include/rhetsim_plugin.h`；
- descriptor 用 versioned C struct（`RhPluginV1`/`RhClassDescV1`）+
  `RhStr` `(ptr, len)` 字符串传递 kind、version、category、roles、caps、
  fidelities、singleton、concurrency、config schema、IRQ ports 与 unit ops；
  `RhClassDescV1` 末尾可选追加 `profiles`（JSON 数组，元素为
  `{name, aliases, summary}`）；旧插件用较小的 `struct_size` 表示无
  profiles，host 按插件声明的 `struct_size` 步进 class 表并忽略不存在的
  尾部字段；
- `RhClassDescV1` v1 不携带 `ComponentBehavior`（`boot.requirements`、
  `system_description`、`companions` 等）；动态插件 class 的 behavior 保持
  空默认值。roles、caps、fidelities 与 profiles 作为发现/展示元数据跨
  plugin/IP 边界保留；需要 behavior 编排的组件使用静态 `ComponentClass`，
  后续 ABI 版本如需支持可追加字段；ABI v1 外部 class 不参与 DT/ACPI
  设备描述，realizer 对声明 `ADDRESSABLE`/`IRQ_SOURCE` 且无
  `SystemDescriber` 的外部 class 输出 warning 并跳过（`DEC-007`）；
- config 用 **JSON bytes + schema**，不把每个组件的 typed config 映射成
  C struct；其中 `config_schema` 是发现/工具元数据与 conformance 的未知字段
  探针，host 不执行通用 JSON Schema 校验。实际配置校验由插件的
  `validate_config` 回调完成；未提供时 host 只保证 JSON object/null 形态。
  `ip install` 的 conformance 会对 `additionalProperties: false` 的 schema
  做未知字段探针，而 `--plugin` 直接加载不运行 conformance，因此插件作者
  应提供 `validate_config` 才能在所有入口拒绝非法配置；
- unit 用 opaque handle + `RhUnitOpsV1` vtable；
- 资源由 host 以 opaque handle + callback vtable 注入：`RhHostApiV1` 提供
  log/error，`RhHostUnitV1` 提供 clock、trace、DMA read/write 与 IRQ set；
- 错误用 `RhErrorV1 { code, message }`；不跨 ABI 抛 Rust 类型；
- 分配/释放由插件自己的 destroy 负责，不跨 allocator free；
- `abi_major`/`abi_minor`、`component_version` 与 config schema 协商；
- v1 支持的 roles/caps 以头文件 `RH_ROLES_SUPPORTED_V1` /
  `RH_CAPS_SUPPORTED_V1` 为准：roles 仅接受 MMIO device、IRQ source、
  DMA initiator、memory；caps 仅接受 addressable、IRQ source；
  executable、IRQ sink、composite、timing model 等位保留给后续扩展；
  v1 loader 仅接受 `RH_FIDELITY_FUNCTIONAL`，非 Functional fidelity 在
  load 阶段以 `PluginError::Invalid` 拒绝（`DEC-007`）。
  C 头常量与 `rhetsim-plugin-abi` Rust 常量由单元测试逐项校验一致。

## 4. Unit / memory vtable（VP1）

`RhUnitOpsV1`（ABI v1）：

- `create` / `destroy` / `validate_config`；
- `realize` / `reset`；
- `mmio_read` / `mmio_write` / `mmio_size`；
- 通过 `RhHostUnitV1` 回调访问 clock/time、trace、DMA read/write 与
  IRQ set；
- config 是 JSON；host 先做 object/null 形态检查并调用插件声明的
  `validate_config`（若提供），再把 config bytes 传给 `create`。

Simple memory vtable：

- v1 的 memory 类组件同样走 Unit vtable + `ADDRESSABLE` capability（MMIO
  window）；独立的 `HostMemory`/simple-memory 专用 vtable 留后续扩展。

不做（留 ABI v2，`DEC-007`）：

- executable / `ExecutionBackend`；
- IRQ sink、quiesce/shutdown/power、metrics/trace/snapshot 专用 vtable 入口；
- timer/async/tick 专用契约（v1 仅通过 host clock 读取时间）；
- PCIe root complex / endpoint / composite；
- `SystemDescriber`/`ComponentBehavior`/`ModelDesc`/evidence 跨 ABI；
- 显式 `DmaPort`/IOMMU 编程句柄（v1 仅按 `<unit-id>.dma` 自动绑定）。

## 5. 注册 / 加载 / 卸载（L1）

- 动态入口（如 `rh_plugin_entry_v1`）接收 host API，返回组件 class
  描述/factory 列表；
- host 注册成 `ComponentClass`（**load**），但不实例化；
- 实例化只由 manifest/控制面 **add** 触发；
- 卸载要求：
  - 零 live instance、零 outstanding handle/factory；
  - 先 quiesce/destroy；host 释放 class/factory 强引用，库在最后一个
    `Arc<PluginLibrary>` 释放时 `dlclose`；
  - 有实例时拒绝 unload（`busy`）；
- 静态插件走同一个 `ComponentClass` 路径，只是 linkme 注册。
- CLI 进程生命周期约定：
  - `--plugin <path>` 是进程级作者/调试注册，没有 CLI 卸载路径；嵌入
    frontend 或测试在丢弃旧 catalog/session 后可调用
    `reset_composition_state()` 释放进程级状态；
  - `--ip <spec>` 启动预加载的强引用所有权移交给首个 `IpSession`，
    composition root 只保留弱引用与记录；因此 dev monitor 的 `ip unload`
    同样移除共享 catalog 中的 class，并在最后一个 `Arc<PluginLibrary>`
    释放时 `dlclose`；
  - 运行期 `ip load/unload` 只改变当前 Session registry/catalog。

## 6. 所有权 / 生命周期（M1）

| 对象 | owner | 规则 |
|---|---|---|
| unit 对象 | 插件 | 通过 vtable destroy/free |
| descriptor 字符串 | 插件 | loaded 期间有效；host 不 free |
| 插件内部状态 | 插件 | 插件自己管理 |
| config JSON buffer | host | 只在 create 调用期间有效；插件必须复制 |
| 输入 buffer | host | 调用期间有效 |
| 错误 message buffer | host | 插件写入，不分配 |
| resource handle/callback | host | unit 生命周期内有效 |
| snapshot blob | 插件分配时 | 提供配套 free |

- **不跨 allocator free**；
- host 分配的 host 释放，插件分配的插件释放；
- destroy 后插件不得再调用 host callback。

## 7. panic / error 隔离（PE1）

- 所有 `extern "C"` ABI 入口**不得 unwind**；
- Rust 插件模板在每个入口包 `catch_unwind`，panic →
  `RH_ERR_PANIC`；
- host 侧 `catch_unwind` 只是防御层；未使用 Plugin API 的插件若让 unwind/exception
  跨 `extern "C"` 边界，不属于 Rust unwind 保证范围（UB/abort）；
- C/C++ 插件不得 throw/longjmp，只能返回错误码；
- host 把插件错误视为**组件失败**（Error/quarantine），默认不 abort
  整个进程；
- ABI 版本/指针/不变量违规在 load 或调用前拒绝；
- 失败实例进 `Error`，证据记录；class 可 quarantine，禁止新实例；
- unload 前确保没有损坏状态/未释放对象。

## 8. 线程安全（TS1）

- class/factory 注册后 immutable，host 可并发查询；
- unit 实例在 MTTCG/free-running 下可能收到**并发调用**；
- 插件必须内部同步，或声明 `host_locked`，由 host 加 per-instance 锁；
- host callback（clock/trace/DMA/IRQ）必须 thread-safe；
- descriptor 带并发能力标记：`thread_safe` / `host_locked` /
  `single_thread`；
- validator：MTTCG/free-running 拒绝 `single_thread`；
  `host_locked` 允许但串行化；
- deterministic backend 可以单线程。

## 9. 版本协商（VN1）

- `abi_version`：major 必须匹配；plugin minor ≤ host minor 才接受；不兼容
  在 load 返回 `PluginError::Version`；
- host API（`RhHostApiV1`/`RhHostUnitV1`）版本同规则，插件侧
  `HostUnit`/`plugin_entry` 在构造时校验；
- C struct/函数表 **append-only**，用 `size` 字段保证旧 host 能读新
  插件的公共前缀；
- plugin/class 的 `version` 必须是严格 SemVer 2.0.0（
  `major.minor.patch` + 可选 pre-release/build）；load 时分别校验
  plugin 与每个 class，非法字符串返回 `PluginError::Invalid`；
- `component_version` SemVer 只用于 manifest pin/场景锁定与 IP 包版本匹配
  （`rhetsim-ip` 要求 plugin version == manifest version），**不作为 ABI
  兼容判断**；
- config schema：只允许追加可选字段；破坏性变更换 kind 或 component
  version；
- load 时返回明确的版本错误，不进入插件。

## 10. Host API（H1）

ABI v1 的 host API：

- `RhHostApiV1`：`abi_major`/`abi_minor`、`log(level, message)`；
- `RhHostUnitV1`（per-unit）：`now_ns`、`trace_emit`、`dma_read`、
  `dma_write`、`irq_set`，均绑定到该 unit 的 host 资源；`userdata` 是
  opaque 的 host-owned token，通过 live registry 查找，不可由插件解引用；
- `RhErrorV1`：错误码 + 固定容量 message buffer；host 回调仅当 `err` 是
  当前 host 调用安装的 buffer 时才写入，伪造/任意指针只返回错误码；
- 声明 IRQ_SOURCE 的插件在 realize 时要求所有 `irq_ports` 已连接；
  缺失连接 fail-closed，未连接 line 的 `irq_set` 返回 `RH_ERR_IRQ`；
- DMA 回调只对声明 `RH_ROLE_DMA_INITIATOR` 的 class 开放；未声明的 class
  调用 `dma_read`/`dma_write` 返回 `RH_ERR_NOT_SUPPORTED`；
- DMA 绑定契约（v1）：host 在 realize 时按 `<qualified-unit-id>.dma` 查找
  boundary `DmaPort`；命中时回调绑定到该 port 的 `DmaPortGuestMem`，地址为
  port 的 IOVA/PA，完整应用 TranslationDomain、stream、权限、security
  world 与 QoS；平台声明了任何 `DmaPort` 或 `TranslationDomain` 但该 unit
  没有匹配 port 时 realize fail-closed；平台没有任何 boundary DMA/翻译域
  时才允许 identity 回退（经域内 MemBus + 组件 world）。v1 不向插件暴露
  TranslationDomain 编程句柄（IOMMU 设备本身由内置/后续 ABI 提供）；
- config/schema：host 对 config 只保证 JSON object/null 形态，并在
  `validate_config_value` 阶段调用插件声明的 `validate_config` 回调（若
  提供）；`RhClassDescV1` 的 `config_schema` 用于工具/发现和 conformance
  的 `additionalProperties` 探针，host 不执行通用 JSON Schema 校验。未提供
  `validate_config` 时 `--plugin` 直接加载会接受任意 object 配置；`ip
  install` 的 conformance 会拒绝 schema 严格但缺少 validator 的插件，因此
  插件作者应提供 `validate_config`。

不提供：

- allocator；
- registry / 控制面；
- 文件系统 / 网络。

所有 handle 是 opaque、host-owned、调用线程规则由并发能力声明约束。

## 11. IP package（PK1）

IP 交付包的布局、生命周期与分发模型见
[`ip-model.md`](ip-model.md) §3–§4。ABI 侧的决策是：`ip.toml` 描述
package/ABI/class/library/version/license；`ip install`/`ip load` 只接受
通过 conformance 的本地包；v1 不做远程 registry/签名/在线分发。

## 12. conformance / ABI 测试（CT1）

- 动态插件 load 后拿到 `ComponentClass`，跑**同一套** Component Kit
  `Conformance`；内置 class 由 `tests/conformance_coverage.toml` +
  `components-conformance-inventory` 测试维持同一覆盖 ratchet（每个 kind
  必须有 Conformance suite 或显式豁免，新增 kind 未登记即失败）；
- ABI 专项：
  - 版本不匹配拒绝；
  - panic → 错误码；
  - config buffer 生命周期；
  - descriptor 字符串生命周期；
  - unload 有实例时拒绝；
  - thread safety（并发 MMIO）；
  - config schema/validator 契约（schema 用于发现/conformance 探针，
    `validate_config` 执行实际校验）；
  - malformed descriptor 安全拒绝（struct_size 截断、null `classes`/`ops`/
    create/destroy、非法 UTF-8、重复 class、超大 class_count、非法 profiles
    JSON）与 host 回调 null/越界参数；
  - host 侧 entry/vtable 调用的 `catch_unwind` panic 隔离（仅防御
    Rust unwind；非 Plugin API 跨 FFI unwind 仍为 UB）、host 回调
    `RH_MAX_TEXT_BYTES`/`RH_MAX_DMA_BYTES`/空指针/地址溢出/伪造 userdata
    校验、伪造 `RhErrorV1` 指针/长度的回退处理，以及未连接 IRQ_SOURCE
    的 fail-closed realize；
  - 严格 SemVer 2.0.0 校验（plugin/class version 非法在 load 拒绝）与 ABI
    major/minor 兼容策略；
  - append-only 兼容：旧版较小 `RhClassDescV1`（无 `profiles` 字段）按
    `struct_size` 步进仍可加载。
- **static/dynamic parity**：同一组件源码分别构建 static 和 cdylib，
  跑同一套 conformance，行为和 metrics 必须一致；
- 提供 C 和 Rust 插件模板；
- 外部作者 trial 走同一套 CI 门禁；
- ABI 测试在根测试包的 `tests/plugin/abi.rs`（target `plugin-abi`）与
  `tests/cli/plugin.rs`（`cli-plugin`）；fixture 在 `tests/fixtures/plugin-timer`，
  模板在 `templates/plugin-timer-{rs,c}`。

## 13. 安全 / 信任（SEC1）

- v1 native plugin 是**受信任的 in-process 代码**；
- `dlopen` 的 library 和 host 同权限，**没有沙箱**；
- H1 不暴露文件/网络/registry，但这只是减少误用，不是安全边界；
- `ip install` / `ip load` 是显式开发者动作（dev audience），本地库；
- 包记录 digest/source/license，evidence 可追溯；
- conformance 是质量门禁，不是安全门禁；
- host 在 `unsafe` 解引用前校验结构大小/ABI/指针/长度上限（见
  [`../design/runtime-safety.md`](../design/runtime-safety.md)）；entry/vtable
  调用有 `catch_unwind` 防御性隔离，host 回调经 live registry 校验
  userdata、error buffer 仅在为 host-owned 当前 buffer 时写入，并有
  C/Rust 插件负向安全测试；`catch_unwind` 不能拦截非 Plugin API `extern "C"`
  unwind，这仍不是沙箱；
- 签名/registry/进程隔离/WASM 以后。

## 14. 控制面集成（IPM1）

IP 管理命令与准入语义见
[`../design/control-plane.md`](../design/control-plane.md)：`ip install/
remove/list` 操作本地库，`ip load/unload` 只改变当前 Session registry，
`component add/del` 映射到预声明 slot 的 plug/unplug；load/unload 是
canonical Session event，有 live unit 时 unload 拒绝（`busy`）。
启动 `--ip` 包预加载到首个 Session 后由 Session 持有强引用；dev monitor
卸载它同样释放共享 catalog 引用并走正常 `dlclose`；`--plugin` 仍是进程
生命周期注册。

## 15. 与其他子系统的关系

- **layering**：Component Kit 是组件/IP 作者套件；foundation 是它的
  稳定契约底座；
- **ComponentClass**：builtin/external 同一种 class，只差链接时刻；
- **control plane**：load/unload/add 是 dev 命令；guest 不接触；
- **evidence**：install/remove audit、load/unload canonical events、
  conformance 结果；
- **CPU/exec**：动态 ABI 留以后；
- **release SDK**：与 IP package 分开；SDK 是下游环境，Component Kit
  是组件作者套件。

## 16. 后续扩展（v1 之外）

- host 平台矩阵：`ip.toml` 支持按 `<os>-<arch>` 声明 library，v1 运行时在
  Linux x86_64 验证；其他宿主平台后续补齐；
- `ModelDesc`/`ModelEvidence`/`RegisterMap`/metrics 的跨 ABI 表示
  （v1 descriptor 只带 fidelities/config schema/IRQ ports，完整模型元数据
  留 ABI v2）。因此 v1 动态插件只能声明 `RH_FIDELITY_FUNCTIONAL`：loader
  在 `convert_class` 阶段即对非 Functional fidelity 返回
  `PluginError::Invalid`；`ComponentClassBuilder::build` 的 `check_models`
  仍作为兜底门禁，`--plugin` 与 `ip install` 都无法把该 class 带入注册表，
  IP install 不会落库；内置与 model-provider 类的证据仍由 `models`
  conformance 用例复核；
- simple-memory/HostMemory 专用 vtable 与 snapshot 可选 ABI；
- **ABI v2（post-v1.0 触发式工作流，`DEC-007`；不阻塞 v1.0/`REL-M8`）**：
  - `ComponentBehavior`/`SystemDescriber` 描述符扩展与外部设备 DT/ACPI；
  - `ModelDesc`/`ModelEvidence`/metrics/trace 跨 ABI；
  - 显式 `DmaPort`/IOMMU 绑定与 TranslationDomain 交互；
  - timer/async/tick 调度与 quiesce/shutdown/reset/FLR/power/snapshot
    生命周期；
  - 必要的 PCIe endpoint/composite/executable/CPU 扩展与更广
    conformance；
  - 版本兼容策略与里程碑在启动时单列决策；触发条件见
    `rhetsim-dev-platform:docs/plans/decisions.md` `DEC-007`；
- IP package 签名/远程 registry；
- CPU/exec ABI（当前仍为内置）；
- 进程隔离/WASM 插件；
- host 平台/协议扩展的安全边界。

## 17. 决策索引

| ID | 决策 |
|---|---|
| CK-A1 | A7 v1 只覆盖设备类组件；CPU/exec/boundary 不做动态 ABI |
| CK-B1 | opaque handle + vtable + versioned C metadata；config JSON |
| CK-VP1 | Unit vtable + simple memory vtable；无 executable/PCIe/composite |
| CK-L1 | dlopen + versioned entry；load ≠ instantiate；unload 零实例 |
| CK-M1 | 严格所有权；不跨 allocator free |
| CK-PE1 | ABI 不 unwind；插件 catch_unwind；错误码/quarantine |
| CK-TS1 | 并发能力声明；MTTCG 要求 thread-safe/host_locked |
| CK-VN1 | ABI major/minor append-only；host API 同规则；schema version |
| CK-H1 | 最小 host API（host log/error + unit clock/trace/DMA/IRQ） |
| CK-PK1 | 本地 IP 包（ip.toml + lib/ + schema/regs/docs/conformance） |
| CK-CT1 | 复用 conformance + ABI 专项 + static/dynamic parity |
| CK-SEC1 | native plugin 受信任，无沙箱 |
| CK-IPM1 | IP 管理是 dev 控制面子系统（install/remove/list/load/unload） |
| CK-ABI1 | ABI v1 外部 IP 仅简单设备（MMIO/IRQ/DMA/简单 memory、Functional）；DPU/GPGPU/Corundum/CPU 首版内置；ABI v2 post-v1.0 触发（DEC-007） |
