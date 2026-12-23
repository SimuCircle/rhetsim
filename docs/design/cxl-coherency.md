# CXL / Coherency 数据面设计规格

> 状态：设计规格（proposed，待评审）· 2026-12-24
>
> 本文定义 CXL.io / CXL.mem / CXL.cache 与缓存一致性域（CoherencyDomain）的
> 数据面契约：Manifest 语义、Realizer 行为、生命周期、错误与证据模型、
> 分层落点、实现阶段与验收标准。它落实 A7.3b 的声明/接口/test double，
> 不改变 `docs/architecture/domain-execution-boundary-contract.md` 的冻结
> 核心不变量。规范用语：**MUST** / **MUST NOT** / **SHOULD** / **MAY**。
>
> 不在本文范围：CXL IDE/TSP 加密与完整性、CXL switch/多级 fabric/设备池化、
> mailbox/DOE 命令集、周期精确链路时序、真实 QEMU/SystemC/RTL 进程适配器、
> Chiplet die-to-die 数据面（`ChipletDesc.qos` 等保持声明）。
>
> 相关文档：`docs/design/memory-dma-iommu.md`（MEM-*）、
> `docs/design/timing-qos.md`（A3-TQ*）、`docs/design/interrupt.md`、
> `docs/design/hotplug.md`、`docs/design/evidence.md`、
> `docs/architecture/domain-execution-boundary-contract.md`、
> `rhetsim-dev-platform:docs/status/coverage.md`。

## 1. 范围与目标

v1 目标是 **functional 正确、确定、可校验** 的 CXL/coherency 数据面，而不是
CXL 协议一致性或周期精确模型：

- **CXL.io**：复用既有 PCIe 数据路径（config/BAR/MMIO/MSI-X/DMA/FLR），
  通过显式绑定把 CXL 设备接到 `pcie_function` boundary；
- **CXL.mem + HDM decode**：宿主侧地址窗口经 HDM decoder 译码到对端域内存，
  真实读/写/原子访问，越界或未映射 fail-closed；
- **CXL.cache + CoherencyDomain**：设备侧经一致性窗口访问宿主内存，boundary
  拥有一致性域与目录，对显式缓存模型参与者执行确定性 snoop/写回协议；
- 生命周期/复位/电源、错误模型、checker/metrics/timeline/evidence、Manifest
  校验与 CLI 检查面；
- 保持平台级 SC（`MEM-M1`）与冻结的 Boundary 契约：跨域只经 Boundary（I2）、
  共享状态由 Boundary 唯一拥有（I7）、不依赖宿主墙钟（I11）。

功能保真度下缓存默认 functional/no-op；只有显式注册的参与者才持有缓存行
状态（§6）。timing/QoS 不在 v1 验收范围，只保留 `QosModel` 接入点（§12）。

## 2. 术语与方向约定

| 术语 | 含义 |
|---|---|
| **CXL.io** | CXL 的 PCIe 语义数据面：config/BAR/MMIO/MSI-X/DMA/FLR |
| **CXL.mem** | 宿主访问 CXL 设备内存的路径（经 HDM decode） |
| **CXL.cache** | 设备以带一致性的方式访问宿主内存的路径 |
| **HDM decoder / HDM 窗口** | Host-managed Device Memory 译码器及其地址窗口（`CxlHdmDesc`） |
| **Home memory** | 一致性窗口中宿主侧的后备内存；权威存储 |
| **Coherent line** | 一致性跟踪单位，固定 64 字节对齐行 |
| **CoherenceDomain** | 由一个 CXL boundary 拥有的一致性域：目录、参与者与 snoop 引擎 |
| **Participant** | 显式注册到 CoherenceDomain 的缓存模型（持有缓存行状态） |
| **Snoop** | boundary 向参与者发出的 `ReadShared`/`ReadUnique`/`Invalidate` 请求 |
| **HPA / DPA** | 宿主物理地址 / 设备域地址 |

**方向约定（v1 强制）：** 对 `kind = "cxl"` 的 boundary，side A 是宿主/根域
（HPA 侧），side B 是 CXL 设备/内存域（DPA 侧）。

**窗口方向：** 每条 `[[boundaries.cxl.hdm]]` 条目
`{ side, base, size, target_base }` 表示：**暴露侧**（`side`）地址空间中
`[base, base + size)` 的访问译码到对端侧地址空间
`[target_base, target_base + size)`。

- `side = "a"`：宿主 HPA → 设备 DPA，属于 **CXL.mem**，要求 `cxl.mem = true`；
- `side = "b"`：设备地址 → 宿主 HPA，属于 **CXL.cache** 一致性窗口，要求
  `cxl.cache = true`。

## 3. 总体结构与能力

`kind = "cxl"` 的 boundary 运行时由 A7.3b 的 `DeclarativeBoundary` 替换为真实的
`CxlBoundary`（Platform-owned，恰好两个 side A/B），由它唯一拥有：

- HDM decode 表（side 窗口 → 对端目标）；
- 一致性域（目录、参与者注册表、snoop 引擎、coherence 行状态）；
- 计数与证据钩子；
- 到 `PcieFunctionRouting` 的 CXL.io/FLR 绑定（§4、§7）。

```text
side A 宿主域（HPA）                          side B 设备域（DPA）
  CPU / DMA ── MemBus ── CxlBoundary 视图 ──┐   ┌── CxlBoundary 视图 ── MemBus ── 设备内存
  coherent home 视图 ───────────────────────┼───┼── HDM decode / 一致性域
  PCIe function（CXL.io）── PciHost ── DmaPort / IrqDomain ── 设备单元
```

Capability：

- 任一协议（`io`/`mem`/`cache`）：`ADDRESS_WINDOW | SYNC`；声明 `dma_ports`
  时增加 `DMA_PORT`；不再宣称 `DECLARATIVE_PATH`（声明-only 语义退场）。
- `cache = true`：增加 `COHERENCY`。
- `ide`/`tsp` 仍是声明字段，不产生 capability，保留 declaration-only 警告。

boundary 无全局可变状态；多实例各自独立（I7 / 多实例规则）。

## 4. CXL.io 数据面（CXL-IO1）

- CXL.io MUST 复用既有 PCIe 数据路径：`PciHost` + `PcieFunctionBoundary`
  提供 config/BAR/MMIO、MSI-X 经 `IrqDomain`、DMA 经
  `DmaPort`/`TranslationDomain`、FLR 经 `PcieFunctionRouting`。MUST NOT 为
  CXL.io 另建 config/MMIO/MSI/DMA 路径。
- Manifest 绑定：`CxlDesc` 增加可选 `pcie_function: Option<String>`。
  - `io = true` 时 MUST 绑定一个同两侧域（side A/B 对应一致）的
    `pcie_function` boundary；省略时仅当恰好存在一个候选时自动绑定，否则
    validation error。
  - `io = false` 时 MUST NOT 设置 `pcie_function`。
  - 1:1 绑定：一个 `pcie_function` boundary 最多被一个 CXL boundary 绑定。
- v1 **不建模** CXL 专用配置面（CXL DVSEC、HDM decoder 编程寄存器、
  mailbox/DOE）；HDM 窗口以 Manifest 静态声明为准，guest 动态编程 decoder
  列为后续扩展（§12）。
- FLR、中断与 DMA 语义沿用 PCIe 路径（§7）。

## 5. HDM decode 与 CXL.mem 数据面（CXL-HDM1 / CXL-MEM1）

### 5.1 Manifest 语义

- `side = "a"` 的 hdm 条目是 CXL.mem HDM 窗口：宿主 HPA
  `base..base+size` → 设备 DPA `target_base..target_base+size`。
- 同一 bridge 可声明多条不重叠窗口（对应多级/多段 HDM decoder 的功能等价）。
- `mem = true` 要求至少一条 side-a 条目；side-a 条目要求 `mem = true`。
- DC-3 参考 manifest 升级为真实数据面拓扑：`root` 与 `cxl-mem` 都声明
  `mem` 总线；`cxl-mem` 的 `mem0` 作为 HDM 目标后备。

### 5.2 总线绑定与校验

- `cxl` boundary 的 `[[boundaries.sides]]` 允许可选 `bus = "<mem bus id>"`
  （side 所在域内的 `mem` 总线）；仍 MUST NOT 带 `irq`/`irq_sink`；
  `window_base`/`window_size` MUST 为 0（窗口由 hdm 表达）。
- 每侧 bus 解析：显式 `bus` 优先；省略时仅当该 side 所在域恰好有一条
  `mem` 总线时取之；无或多于一条 → validation error。
- 校验（fail-closed）：
  - 零长、u64 溢出、同侧重叠（沿用 `check_declared_windows`）；
  - `base`、`size`、`target_base` MUST 4 KiB 对齐；
  - side-b 条目要求 `cache = true`；side-a 条目要求 `mem = true`；
  - `mem = true` 要求至少一条 side-a 条目；`cache = true` 要求至少一条
    side-b 条目；
  - side-b 窗口的宿主目标范围 MUST 与 side A bus 上恰好一个 memory target
    映射完全一致（base、size 均一致，§6.3）；不满足 → realize error。

### 5.3 解码与访问语义（CXL-MEM1）

- realize：为每个定义侧窗口创建 `MemTarget` 视图并映射到该侧 MemBus 的
  `base`/`size`（走既有 bus strict overlap 检查；与其它映射重叠 → realize
  失败）。每条窗口的对端目标范围在 realize 时 MUST 在 peer bus 上有映射覆盖，
  否则 realize 失败。
- 访问：`offset = addr - base`；`peer_addr = target_base + offset`
  （checked 加法）；转发到 peer bus 同步 read/write/atomic。两侧 MemBus 的
  权限、可见性与安全检查都必须执行；boundary 在对端 bus 上有稳定 initiator
  身份，`visible_to` 与 `MemAttrs` 过滤照常生效。
- 对齐、宽度、原子与分块沿用 MemBus 规则：对齐访问原子；1/2/4/8 字节；
  U128 拒绝；大块传输由 DMA/MemBus 分块（`MEM-DA1`），boundary 失败 MUST NOT
  留下部分写。
- 平台 SC：单次跨域访问对其它 CPU/DMA/MMIO 访问原子可见（单 boundary 事务锁
  + 同步完成，无 in-flight/async）。
- CXL.mem 不要求与设备私有缓存一致（符合 CXL.mem 语义）：设备侧内部缓存模型
  由设备自身维护；功能保真度下默认缓存 no-op，内存访问因此天然一致
  （`MEM-M1`）。

### 5.4 错误

| 场景 | 错误 |
|---|---|
| boundary 未 armed / 处于 quiesced | `InvalidState` |
| 对端域 Off / Suspended | `TargetOff` |
| 对端 bus 无映射或目标无响应 | `AddressNotMapped` / 底层错误透传 |
| 安全 / 权限检查失败 | `PermissionDenied` / `SecurityViolation` |
| 未对齐 / 非法宽度 | 沿用 MemBus 规则（`InvalidAccessSize` 等） |
| 映射重叠 | `AddressOverlap`（realize 失败） |

所有错误 MUST 可观测（timeline/日志/checker），MUST NOT 静默改变状态
（Boundary 契约 §5.7）。

## 6. CXL.cache 与 CoherencyDomain（CXL-CACHE1 / COH-M1 / COH-SN1）

### 6.1 CoherenceDomain 契约（COH-M1）

- 每个 `cache = true` 的 `cxl` boundary 拥有唯一一个 CoherenceDomain：id =
  boundary id，protocol = `CxlBi`；状态由 boundary 唯一拥有（I7），无全局
  可变状态，多实例隔离。
- 一致性行大小固定 **64 字节**（`COHERENCE_LINE_BYTES = 64`）；目录与参与者
  状态按 64B 对齐行跟踪，同一行内任意宽度访问都映射到该行。
- **参与者**：位于两侧域内的显式缓存模型组件，实现
  `CoherenceParticipant` 风格的请求与 snoop 回调接口；仅在 realize 时注册到
  boundary 的 CoherenceDomain。缺省没有参与者（CPU/DMA/普通内存无建模缓存，
  平台 SC 即一致）。注册顺序由 manifest 声明/realize 顺序决定且稳定，用于
  确定 snoop 顺序。
- 宿主侧缓存默认 functional/no-op；v1 不建模宿主 CPU cache 参与者。
- `foundation/rhetsim-core/src/coherence.rs` 的占位类型
  （`CoherenceProtocol::CxlBi`、`SnoopOp`、`SnoopResp`、`CacheOp`、
  `CoherenceParticipant`）在此契约下补全；`SnoopResp` MUST 能携带脏行数据
  或提供等价的写回通道。
- 参与者发现：`RealizeCtx` 增加按 boundary id 查询的一致性域视图（类比
  `translation_domains`），组件在 realize 时注册；`evidence.json` 记录
  participants 列表与协议/行大小。

### 6.2 缓存状态与事务规则（COH-SN1）

参与者缓存行状态集合：`I`、`S`、`E`、`M`（MOESI 的 `O` 保留，v1 不要求；
若实现 `O` MUST 满足与 `M` 相同的写回/失效规则）。

不变量：

1. 任一行在任一时刻至多一个参与者持有 `M`（或从 `E` 升级的独占所有权）；
   持有 `M` 期间其它参与者不得持有有效副本。
2. `M`/脏副本是唯一可能使 home 内存过期的状态；**该一致性窗口范围内的所有
   访问（宿主与设备）都经过 boundary**（§6.3），boundary 在服务前依据目录
   snoop 脏持有者并完成写回/转发，因此不出现过期读。
3. 事务在 boundary 单事务锁内同步完成；冲突请求按到达顺序在锁上串行，
   平台 SC 保持（`MEM-M1`）。
4. 目录记录每个参与者的有效行与状态；参与者响应是数据权威，目录用于确定性
   snoop 选择与 checker 校验。

操作语义（宿主在 side A 一致窗口内读/写，设备经 side B 窗口读/写）：

- **Read（共享读）**：若存在 `M` 持有者，先以 `ReadShared` snoop 该持有者，
  要求脏数据写回 home（或转发给请求者，但完成前 home MUST 更新）；必要时
  snoop 其它持有者降级为 `S`；从 home 读取并返回；请求者获 `S`（无其它
  副本且请求独占时获 `E`）。
- **ReadOwn / Write**：snoop 所有其它持有者 `ReadUnique`/`Invalidate`；
  脏持有者先写回 home；无其它持有者时请求者获 `M`。宿主写（宿主无缓存状态）
  在失效全部设备副本后直接写 home，完成即对后续访问可见。
- **WriteBack / Evict / Flush**：持有 `M` 的参与者 MUST 在释放前把脏行写回
  home；写回完成后 boundary 更新目录并允许其它访问；`Flush` 后按请求降级为
  `I` 或 `S`；非脏行直接释放目录项。
- 部分行写（< 64B）：按行获取所有权/失效其它副本后修改 home 对应字节；
  v1 不要求字节级共享状态。
- Snoop 响应冲突（如 `HitDirty` 但无数据/无写回通道）→ `ProtocolError` 并记
  checker 违例，MUST NOT 静默继续。

协议转换摘要（实现按上述不变量展开）：

| 当前持有状态 | 新请求 | 动作 |
|---|---|---|
| `M`（owner） | 其它 Read | snoop `ReadShared`(owner) → 写回 home → 服务读 → `S`/`E` |
| `M`（owner） | 其它 Write / ReadOwn | snoop `ReadUnique`/`Invalidate` → 写回 → `M` 转移或写 home |
| `S`/`E`（holders） | 其它 Write | snoop `Invalidate` 所有持有者 → 写 home → 请求者 `M` |
| `S`（holders） | 其它 Read | 从 home 读，保持 `S` |
| `I` | Read / Write | 从 home 服务或写，并授予相应状态 |

### 6.3 宿主内存拦截（coherent home view）

- side-b 窗口的宿主目标范围（HPA）是 coherent home window：
  - 该范围 MUST 由 side A bus 上恰好一个 memory target 映射完全匹配
    （§5.2），否则 realize error；
  - realizer MUST 把该范围上的宿主访问路由到 boundary 的一致性 home 视图
    （boundary 拥有 `MemTarget`：读前按目录 snoop 脏持有者并写回/转发，写前
    失效所有设备副本再落 home，最后委托给后备 memory target）；MUST NOT
    留下绕过 boundary 直接访问后备目标的路径；
  - 该范围由 boundary 视图以 strict overlap 注册，不得存在其它映射。
- 设备侧经 side B 总线映射的 boundary 视图访问同一 home 视图，两条路径共用
  同一目录与事务锁。
- 范围外的宿主内存不进入一致性域，直接走既有 MemBus 路径。
- 若窗口没有任何缓存参与者，home 视图 MUST 行为等价于直接 pass-through 到
  后备 target（语义零变化，仍走 SC 串行化）。

### 6.4 确定性与并发

- 单 boundary 事务锁内完成：查目录 → 按稳定顺序 snoop 参与者 → 更新 home →
  更新目录 → 返回。不同 boundary 相互独立（多实例不共享状态、不互相阻塞）。
- Snoop 顺序 = 参与者注册顺序（稳定）；同一行的竞争访问按锁获取顺序串行；
  Deterministic scope 下产生 canonical 事件与可复现 digest。
- 锁规则：boundary 事务锁不得与组件私有锁交叉持锁；参与者在 `on_snoop`
  回调期间 MUST NOT 重入同一 boundary 事务 API（防自锁/死锁）；MTTCG/
  FreeRunning 下所有参与者回调 MUST 线程安全且不依赖宿主墙钟（I11）。
- 无 in-flight/outstanding：v1 事务同步完成（`MEM-DA1`）；async/延迟留到
  timing 阶段。

## 7. 生命周期、复位与电源（CXL-LIFE1）

- 遵循 Boundary 契约 §5.6：
  - **realize**：两侧域与 MemBus 就绪 → 校验窗口/后备目标/绑定 → 注册 side
    视图映射与 coherent home 视图 → arm；绑定错误 MUST 使 realize 失败。
  - **quiesce / reset**：先 quiesce 排空（v1 同步事务无在途）→ 清空并重建
    目录与参与者缓存行状态 → 解码表恢复为 manifest 声明值。
  - **断电**：side 域 Off/Suspended 期间该侧访问返回 `TargetOff`（契约
    §3.5）；Platform-owned boundary 与其共享状态保持（I12），恢复后重新
    可用；always_on 域不得被对端断电。
- **FLR**：绑定 `pcie_function` 的 function-level reset MUST 经
  `PcieFunctionRouting`/`FunctionResetSink` 通知 CxlBoundary：失效该设备
  参与者缓存行（含脏行，丢弃未提交数据，符合 FLR 复位语义）、清空该设备
  目录项、恢复 manifest 解码窗口；不得影响同一边界上其它未复位参与者或
  对端域内存。FLR 与一致性事务在事务锁上串行，不允许复位过程中完成新事务。
- **Domain warm/cold reset** 同步清空一致性域并恢复声明窗口；reset 后无旧
  消息/旧目录项残留（Boundary 契约 §5.4）。
- **热插拔** CXL 设备/动态 HDM 窗口不在 v1；静态拓扑 realize 后不变。

## 8. 错误模型、检查器与证据（CXL-EV1）

- 运行时错误映射见 §5.4 与 §6.2；补充：
  - `ProtocolError`：一致性协议违例（冲突响应、无写回通道的脏响应、窗口外
    一致性访问等）；
  - `InvalidConfig`：validation/realize 绑定或后备不匹配；
  - `NotSupported`：未声明对应协议时发起该协议操作（如未声明 `cache` 却发起
    CXL.cache）；
  - 所有错误 MUST 可观测（timeline/日志/checker），MUST NOT 静默改变状态
    （Boundary 契约 §5.7）。
- **Checker**：记录 decode miss/越界、未声明协议访问、对端 Off 访问、一致性
  协议违例、目录与参与者状态不一致、窗口范围外的一致访问。
- **Metrics**（每 boundary 实例，遵循 metrics 契约，canonical 由确定性 scope
  判定）：`hdm_decode_hits`/`hdm_decode_misses`、
  `cxl_mem_reads/writes/bytes`、`cxl_cache_reads/read_owns/writes/evicts`、
  `snoop_sent/hit/miss/hit_dirty`、`writebacks`、`flr_resets`、`errors`
  分类计数。
- **Timeline**：canonical 事件包含 boundary 生命周期、FLR/reset、错误与
  checker 结果；逐事务 trace（每次 CXL.mem/cache 访问、每次 snoop）默认属于
  observed trace/可选调试级别，避免无界进入 canonical digest。
- **Evidence**：`evidence.json` 记录 boundary 的协议声明、窗口、PCIe 绑定、
  participants、line size、协议版本；多实例分别记录。

## 9. Manifest 与校验变更汇总

- `CxlDesc` 新增：`pcie_function: Option<String>`（CXL.io 绑定，§4）以及
  **决策点** 所指的可选数据面开关（见下）。
- `[[boundaries.sides]]`（`kind = "cxl"`）：允许 `bus = "<mem bus>"`；禁止
  `irq`/`irq_sink`；`window_base`/`window_size` MUST 为 0。
- 新增 validation/realize 错误（§5.2、§6.3）：
  - `mem` ⇔ 至少一条 side-a hdm；`cache` ⇔ 至少一条 side-b hdm；
  - hdm 4 KiB 对齐、零长、溢出、同侧重叠；
  - side bus 必须存在且唯一（显式 `bus` 或域内唯一 `mem` 总线）；
  - `io` ⇔ 绑定唯一同两侧域的 `pcie_function` boundary；
  - 每个 side-b 窗口宿主范围与 side A bus 上唯一 memory target 映射完全一致；
  - 所有 hdm 目标范围在 peer bus 有映射覆盖（realize 失败关闭）。
- 不再输出 A7.3b 的 "CXL.io/mem/cache data paths are declarations only" 与
  "CXL.cache coherency is a declaration only" 警告；IDE/TSP 保留声明警告。
- 参考 manifest：`tests/fixtures/manifests/dc3-cxl/manifest.toml` 升级为
  数据面拓扑（侧 bus、真实后备内存、可选缓存参与者），`platforms/` 同步；
  实现阶段新增 CXL.mem、CXL.cache 与 combined 三个 fixture。
- **兼容性决策点**：本文按「`kind = "cxl"` 默认启用数据面、移除 declaration
  only 运行时」推进；若评审要求保留纯声明模式，则新增显式开关字段，不以
  隐式缺省兼容旧 fixture。

## 10. 分层落点与实现阶段

| 层 / crate | 内容 |
|---|---|
| `foundation/rhetsim-core` | 补全 coherence 契约（协议/状态/snoop 数据类型、参与者 trait、可复用目录或纯契约）；必要的最小 MemBus/MemTarget 支持 |
| `foundation/rhetsim-kit` | `BoundaryKind::Cxl` capability 更新（`ADDRESS_WINDOW`/`SYNC`/`COHERENCY`，移除 `DECLARATIVE_PATH` 宣称）；公开 manifest 类型 |
| `simulator/rhetsim-manifest` | `CxlDesc` 字段、side bus、validation 规则与错误信息 |
| `simulator/rhetsim-realizer` | `CxlBoundary` 运行时：HDM decode 视图、CXL.mem 转发、CoherenceDomain/目录/snoop、coherent home 视图、PCIe 绑定与 FLR 钩子、metrics/timeline/checker 接入 |
| `entry/rhetsim-cli` | `validate`、`inspect --list-boundaries`、`--json` 展示协议、窗口、绑定、参与者 |
| `tests/` | 单测（解码/状态机/snoop/锁）、`manifest-interop`/`cli-interop` 正反例、数据面集成 fixture、确定性 digest、并发/MTTCG、多实例、FLR/reset；门禁脚本与 `./run.sh test cxl-coherency` |

实现阶段（工作包，按依赖顺序，可分批评审落地）：

1. **CXL-1（解码与 CXL.mem）**：契约类型 + manifest/校验 + side bus/HDM 视图 +
   CXL.mem 读写/原子/错误 + DC-3 fixture 升级 + 门禁脚本。
2. **CXL-2（CXL.cache 与一致性）**：CoherenceDomain/目录/参与者注册 + coherent
   home 视图 + snoop/写回协议 + 缓存参与者 test double + FLR/reset +
   并发/确定性测试。
3. **CXL-3（CXL.io 绑定与证据面）**：`pcie_function` 绑定校验 + CLI 展示 +
   metrics/checker/timeline/evidence + coverage/文档收口；QoS 接入点评估。

每阶段退出前运行 `cargo fmt --all -- --check`、相关 crate tests、workspace
clippy（`-D warnings`）、`./run.sh test cxl-coherency`，以及 `./run.sh test sim
--instance riscv-virt`（或评审批准的等价门禁）。

## 11. 验收标准

1. **Manifest/校验**：合法 DC-3 数据面 manifest 通过 `validate`/realize；下列
   非法输入被拒绝：side-a hdm 但 `mem = false`、`mem = true` 无 side-a、
   side-b hdm 但 `cache = false`、`cache = true` 无 side-b、非 4 KiB 对齐、
   零长/溢出/重叠、缺 side bus 或多条歧义、`io = true` 无/多候选
   `pcie_function`、`io = false` 却带 `pcie_function`、side-b 窗口无匹配
   后备 target、peer 目标未覆盖。
2. **CXL.mem 数据路径**：宿主 CPU/DMA 经 HDM 窗口读写落在设备域正确偏移
   （含原子与边界大小）；窗口外/越界错误；对端 Off 返回 `TargetOff`；与
   其它总线映射重叠 realize 失败；两次确定性运行 canonical digest 一致。
3. **CXL.cache 一致性**：使用测试缓存参与者覆盖：设备读/写宿主 home、宿主
   写使设备缓存失效（不读到过期数据）、脏持有者冲突写回、snoop 顺序与目录
   记录确定、单写者/多读者不变量；无参与者时行为等价 pass-through；两个
   CXL boundary 多实例互不影响；FLR/reset 清空行状态并恢复窗口；MTTCG/
   并发下无死锁、无数据竞争。
4. **错误与证据**：`ProtocolError`/checker 违例可构造并可观测；metrics 计数
   与 canonical timeline 事件符合 §8；evidence 记录 boundary 元数据与参与者。
5. **回归**：fmt/clippy 通过；`manifest-interop`/`cli-interop` 及既有 A6/A7
   门禁回归通过；dev-platform 覆盖矩阵 DC-3 行更新为 `✅`（按 v1 范围）并
   保留非目标限制说明。

## 12. 开放决策与演进

评审时需确认的决策点（当前文本按推荐值书写）：

1. **默认数据面 vs 声明模式**（§9）：推荐 `kind = "cxl"` 直接进入数据面，
   移除 A7.3b declaration-only 运行时/警告；若保留需显式字段。
2. **一致性模型**（§6）：推荐 home-authoritative、boundary 目录 + 显式缓存
   参与者 + 宿主一致窗口拦截的同步功能模型；不做周期精确 snoop 总线或硬件
   缓存协议；`O` 状态可选。
3. **HDM 编程**：v1 静态 manifest 声明；guest 编程 HDM decoder 寄存器后续。
4. **窗口粒度**：v1 要求 side-b 宿主范围与单一 memory target 映射完全一致；
   后续可放宽为子范围拦截/多 target 组合。
5. **QoS/时序**：v1 仅保留 `QosModel`/`TimedQosAdapter` 接入点（不改变同步
   API）；CXL 延迟/带宽整形与 `CxlDesc.qos` 在 timing 阶段决定。
6. **安全模型**：v1 沿用 MemBus world/attrs 检查；CXL IDE/TSP、专用加密/
   完整性属后续。

后续方向（非 v1）：HDM decoder 动态编程与 commit 语义、CXL switch/多级
fabric/多级 decoder、热插拔 CXL 设备与动态窗口、async/in-flight 事务与
timing/QoS、Chiplet d2d 一致性复用 CoherenceDomain、mailbox/DOE 命令集。

## 13. 决策索引

| ID | 决策 |
|---|---|
| `CXL-IO1` | CXL.io 复用 `pcie_function` 数据路径，通过 `CxlDesc.pcie_function` 1:1 绑定；不建模 CXL DVSEC/mailbox/动态 decoder |
| `CXL-HDM1` | HDM 窗口方向由 `side` 决定：side A = CXL.mem（HPA→DPA），side B = CXL.cache（设备→HPA）；4 KiB 对齐；side bus 显式或域内唯一 |
| `CXL-MEM1` | CXL.mem 为同步 HDM decode 转发 + peer MemBus 权限/安全检查；平台 SC、无 in-flight；与设备私有缓存不要求一致 |
| `CXL-CACHE1` | CXL.cache 经 side-b 窗口访问宿主 home；宿主一致窗口范围经 boundary home 视图拦截，范围外直连 |
| `COH-M1` | 每 CXL boundary 拥有唯一 CoherenceDomain（`CxlBi`、64B 行、目录 + 显式参与者、无全局状态） |
| `COH-SN1` | 功能 MOESI 子集（I/S/E/M）：单写者、home 权威、脏持有者写回、稳定 snoop 顺序、同步单锁事务 |
| `CXL-LIFE1` | 生命周期跟随 Boundary 契约；FLR 经 `FunctionResetSink` 清设备行/目录并恢复声明窗口；Off/Suspended 返回 `TargetOff` |
| `CXL-EV1` | 错误可观测、checker 违例、boundary metrics、canonical 生命周期/错误事件与 observed 逐事务 trace、evidence 记录 boundary 元数据 |
