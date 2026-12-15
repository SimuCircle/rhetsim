# Component Kit ABI（A7）设计决策

> 状态：讨论定稿 · 2026-12-11
>
> 本文是 **Component Kit ABI** 的决策记录，不是实现方案。C 头文件/函数
> 命名、结构体字段、host 平台矩阵留到实现时再定。
>
> 相关文档：`docs/architecture/ip-model.md`、`docs/architecture/platform-model.md`、
> `docs/architecture/layering.md`、`docs/design/evidence.md`、`docs/design/cpu.md`、
> `docs/design/hotplug.md`、`docs/design/interrupt.md`。

## 1. 范围与目标

A7 的目标：让组件/IP 可以被外部作者编写、打包、安装、加载，而不改
模拟器核心/CLI。

v1 只做**设备类组件**的动态 ABI；CPU/exec/boundary 仍保持内置。

## 2. 覆盖范围（A1）

v1 覆盖：

- MMIO / IRQ / DMA / 简单 memory 设备；
- UART、timer、accelerator、DMA engine、SRAM 等。

v1 不做：

- CPU / `CpuExec` / `ExecutionBackend` 动态 ABI；
- Boundary / TranslationDomain / IOMMU / fabric 插件（平台机制，不是 IP）；
- 总线、复杂 memory controller；
- executable / PCIe RC / endpoint / composite 的动态 ABI。

builtin 和 external 共用同一个 `ComponentClass` 模型，只差链接时刻；
外部动态来源标 `ComponentSource::External`。

## 3. ABI 边界（B1）

- 组件入口注册 `rh_component_api_v1` 函数表；
- descriptor 查询：kind/version/caps/roles/config schema/registers，
  用 versioned C struct + `(ptr,len)` 字符串；
- config 用 **JSON bytes + schema**，不把每个组件的 typed config 映射成
  C struct；
- unit 用 opaque handle + vtable；
- 资源（MemBus/IRQ/Clock/Trace/DMA）由 host 以 opaque handle +
  callback vtable 注入；
- 错误用 code + message buffer；不跨 ABI 抛 Rust 类型；
- 分配/释放由插件自己的 destroy 负责，不跨 allocator free；
- `abi_version` / `component_version` / `schema_version` 协商。

## 4. Unit / memory vtable（VP1）

Unit vtable：

- MMIO `MemTarget` read/write；
- IRQ source raise/lower；
- IRQ sink（中断控制器类设备）；
- DMA initiator（通过 host 注入的 MemBus/DmaPort handle）；
- reset / quiesce / shutdown；
- metrics / trace。

Simple memory vtable：

- `MemTarget`；
- 可选 `HostMemory`（host 侧访问/加载/导出）。

可选：

- snapshot。

不做：

- executable / `ExecutionBackend`；
- PCIe root complex / endpoint / composite；
- 这些留 v2/A8。

## 5. 注册 / 加载 / 卸载（L1）

- 动态入口（如 `rh_plugin_entry_v1`）接收 host API，返回组件 class
  描述/factory 列表；
- host 注册成 `ComponentClass`（**load**），但不实例化；
- 实例化只由 manifest/控制面 **add** 触发；
- 卸载要求：
  - 零 live instance；
  - 零 outstanding handle/factory；
  - 先 quiesce/destroy，再调插件 unload，最后 `dlclose`；
  - 有实例时拒绝 unload；
- 静态插件走同一个 `ComponentClass` 路径，只是 linkme 注册。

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
- host callback（MemBus/IRQ/Clock/Trace）必须 thread-safe；
- descriptor 带并发能力标记：`thread_safe` / `host_locked` /
  `single_thread`；
- validator：MTTCG/free-running 拒绝 `single_thread`；
  `host_locked` 允许但串行化；
- deterministic backend 可以单线程。

## 9. 版本协商（VN1）

- `abi_version`：major 必须匹配；plugin minor ≤ host minor 才接受；
- host API 版本同规则；
- C struct/函数表 **append-only**，用 `size` 字段保证旧 host 能读新
  插件的公共前缀；
- `component_version` semver：用于 manifest pin/场景锁定，不作为 ABI
  兼容判断；
- `schema_version` per class：config JSON schema 只允许追加可选字段；
  破坏性变更换 kind/version；
- load 时返回明确的版本错误，不进入插件。

## 10. Host API（H1）

最小 host API v1：

- `log` / `error`（message buffer）；
- `MemBus` read/write（绑定该设备的 initiator/attrs/security）；
- `IRQ` raise/lower（绑定该设备的 line）；
- `clock`/`time`（ticks）；
- `trace` 事件；
- `DMA port` read/write（绑定该设备的 port）；
- config/schema（host 先校验 JSON，再传给插件）。

不提供：

- allocator；
- registry / 控制面；
- 文件系统 / 网络。

所有 handle 是 opaque、host-owned、thread-safe。

## 11. IP package（PK1）

IP 交付包的布局、生命周期与分发模型见
[`ip-model.md`](ip-model.md) §3–§4。ABI 侧的决策是：`ip.toml` 描述
package/ABI/class/library/version/license；`ip install`/`ip load` 只接受
通过 conformance 的本地包；v1 不做远程 registry/签名/在线分发。
## 12. conformance / ABI 测试（CT1）

- 动态插件 load 后拿到 `ComponentClass`，跑**同一套** Component Kit
  `Conformance`；
- ABI 专项：
  - 版本不匹配拒绝；
  - panic → 错误码；
  - config buffer 生命周期；
  - descriptor 字符串生命周期；
  - unload 有实例时拒绝；
  - thread safety（并发 MMIO）；
  - schema 校验。
- **static/dynamic parity**：同一组件源码分别构建 static 和 cdylib，
  跑同一套 conformance，行为和 metrics 必须一致；
- 提供 C 和 Rust 插件模板；
- 外部作者 trial 走同一套 CI 门禁；
- ABI 测试放 `tests/l1` 或独立 ABI target。

## 13. 安全 / 信任（SEC1）

- v1 native plugin 是**受信任的 in-process 代码**；
- `dlopen` 的 library 和 host 同权限，**没有沙箱**；
- H1 不暴露文件/网络/registry，但这只是减少误用，不是安全边界；
- `ip install` / `ip load` 是显式开发者动作（dev audience），本地库；
- 包记录 digest/source/license，evidence 可追溯；
- conformance 是质量门禁，不是安全门禁；
- 签名/registry/进程隔离/WASM 以后。

## 14. 控制面集成（IPM1）

IP 管理命令与准入语义见
[`../design/control-plane.md`](../design/control-plane.md)：`ip install/
remove/list` 操作本地库，`ip load/unload` 只改变当前 Session registry，
`component add/del` 映射到预声明 slot 的 plug/unplug；load/unload 是
canonical Session event，有 live unit 时 unload 拒绝（`busy`）。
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

## 16. 未定项（实现时再定）

- cdylib 符号/头文件命名、`rh_component_api_v1` 具体字段；
- host 平台矩阵（Linux x86_64/RISC-V，其他平台）；
- `ModelDesc`/`RegisterMap`/metrics 的跨 ABI 表示；
- snapshot 的可选 ABI；
- IP package 签名/远程 registry；
- CPU/exec ABI；
- 进程隔离/WASM；
- `component add/del` 动态拓扑；
- unload 的引用计数实现。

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
| CK-H1 | 最小 host API（MemBus/IRQ/clock/trace/DMA/log/error/config） |
| CK-PK1 | 本地 IP 包（ip.toml + lib/ + schema/regs/docs/conformance） |
| CK-CT1 | 复用 conformance + ABI 专项 + static/dynamic parity |
| CK-SEC1 | native plugin 受信任，无沙箱 |
| CK-IPM1 | IP 管理是 dev 控制面子系统，v2 |

## 18. 实现记录（非规范性）

A7.1 动态插件 ABI/loader/SDK 与 A7.2 IP 包/本地库的实现、门禁、digest
和限制分别记录在 [a7-plugin-abi](rhetsim-dev-platform:docs/memory/a7-plugin-abi.md) 与
[a7-ip-package](rhetsim-dev-platform:docs/memory/a7-ip-package.md)。A7.3/A7.4 的动态拓扑、外部边界
与 guest hotplug 记录见 [a7-dynamic-topology](rhetsim-dev-platform:docs/memory/a7-dynamic-topology.md)、
[a7-external-boundaries](rhetsim-dev-platform:docs/memory/a7-external-boundaries.md)、
[a7-slot-resources](rhetsim-dev-platform:docs/memory/a7-slot-resources.md) 与
[a7-guest-hotplug](rhetsim-dev-platform:docs/memory/a7-guest-hotplug.md)。
