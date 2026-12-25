# 外部模拟器适配器（ExternalDomain 进程传输）设计规格

> 状态：设计规格（proposed，待评审）· 2026-12-24
>
> 本文定义 `ExternalDomain` 边界与外部模拟器进程（QEMU / SystemC / RTL）之间
> 的传输与协议契约：endpoint/进程生命周期、帧格式与消息协议、握手协商、
> 窗口数据面、IRQ 路由、时间同步、错误与证据模型、适配器 profile、分层落点、
> 实现阶段与验收标准。它落实 A7.3b 的声明/接口/loopback test double
> （`rhetsim-dev-platform:docs/memory/a7-external-boundaries.md`），不改变
> `docs/architecture/domain-execution-boundary-contract.md` 的冻结核心不变量。
> 规范用语：**MUST** / **MUST NOT** / **SHOULD** / **MAY**。
>
> 不在本文范围：CXL/coherency 数据面（见 `docs/design/cxl-coherency.md`）、
> Chiplet die-to-die 协议、周期精确同步/时间膨胀算法、具体 QEMU/SystemC/RTL
> 适配器进程的内部实现与构建、mailbox/DOE/IDE 等专用协议。
>
> 相关文档：`docs/design/memory-dma-iommu.md`（MEM-*）、
> `docs/design/timing-qos.md`（A3-TQ*）、`docs/design/evidence.md`、
> `docs/design/interrupt.md`、`docs/design/simulator-control-flow.md`、
> `docs/architecture/domain-execution-boundary-contract.md`。

## 1. 范围与目标

v1 目标是 **functional 正确、确定、可校验** 的外部模拟器进程传输，而不是
完整联合仿真周期模型：

- 为 `kind = "external_domain"` 的 boundary 提供真实进程传输：连接或拉起
  `qemu` / `systemc` / `rtl` 适配器进程，按统一线上协议交互；
- 严格请求/响应配对的有界帧协议（`protocol_version = 1`），含 arm 握手、
  能力/窗口/IRQ 协商、错误码与进程故障处理；
- 本地地址窗口与外部模拟器地址空间的双向内存/MMIO/原子事务转发；
- 外部 → 本地 IRQ 路由；时间同步、确定性排序与 canonical 证据；
- `test_double` 保留为进程内确定性传输/协议测试替身，并作为适配器契约的
  参考实现；
- 保持 `MEM-M1` 平台 SC、冻结的 Boundary 契约（I2/I7/I11/I12）与安全加固
  原则（不可信进程输入、有界内存、无 panic、fail-closed）。

功能保真度下外部模拟器的内部周期/时序由外部负责；RhetSim 只观察协议内的
虚拟时间、事务结果与事件。周期精确联合仿真与自由运行模式不在 v1。

## 2. 术语与方向约定

| 术语 | 含义 |
|---|---|
| **ExternalDomain boundary** | `kind = "external_domain"` 的 Platform-owned 边界 |
| **Adapter（适配器）** | `qemu` / `systemc` / `rtl` / `test_double` 之一；线上协议对所有真实适配器一致 |
| **Adapter 进程** | 实现线上协议的外部进程（外部模拟器或其 bridge） |
| **Endpoint** | 连接地址：`unix:<path>`、`stdio`、`inproc` |
| **Transport** | 承载帧的字节流（Unix socket / 子进程 stdio / 进程内） |
| **Frame** | 带 16 字节帧头的线上消息单元（请求或响应） |
| **Epoch** | 一次 arm 握手建立的事务纪元；reset/re-arm 后递增 |
| **Window** | 地址窗口 `{ side, base, size, target_base }` |
| **Event** | 外部侧在响应中携带的、由 RhetSim 在模拟时间上应用的动作 |
| **`next_event_ns`** | 外部侧声明的下一个待发生事件时间，用于限制空闲时间推进 |

**方向约定（v1 强制）：** 对 `kind = "external_domain"` 的 boundary：

- **side A** 是本地 RhetSim 域（非 Passive，提供时钟与本地 MemBus）；
- **side B** 是外部模拟器侧的占位域，MUST 为 `execution = "passive"`
  （无执行、无本地时钟；其单元不参与数据面，外部侧状态由适配器进程负责）。

**窗口方向：** 每条 `[[boundaries.external.windows]]` 条目
`{ side, base, size, target_base }` 表示：**暴露侧**（`side`）地址空间中
`[base, base + size)` 的访问译码到对端侧地址空间
`[target_base, target_base + size)`：

- `side = "a"`：本地访存经 boundary 转发到外部地址空间（`base` 在本地
  side A 总线上映射；`target_base` 是外部侧地址）；
- `side = "b"`：外部访存经 boundary 转发到本地地址空间（`base` 是外部侧
  地址；`target_base` 在本地 side A 总线上）。

## 3. 总体结构与能力

`ExternalDomainBoundary` 由真实进程传输驱动（`test_double` 使用进程内
transport）；boundary 仍是 Platform-owned、恰好两个 side A/B，唯一拥有：

- transport 连接/子进程句柄与收发的帧状态；
- 握手/协商结果（协议版本、能力、窗口与 IRQ 表、epoch）；
- 待应用的入站事件队列与待回传的 `event_results`；
- 计数与证据钩子（handshake、事务、事件、协议错误）。

```text
本地 RhetSim（side A）                         外部模拟器进程（side B）
  CPU / DMA ── MemBus ── ExternalDomainBoundary ══ transport ══ adapter bridge
  IRQ sink ── irq routes ──┘   (frames: request/response + events)
```

Capability（按声明动态推导）：

- `SYNC`：始终声明（同步边界，`sync = "synchronous"`）；
- `ADDRESS_WINDOW`：声明了至少一个 window 时；
- `IRQ_ROUTE`：声明了至少一个 `external.irqs` 条目时；
- `DMA_PORT`：声明了 `dma_ports` 时；
- 不再宣称 `DECLARATIVE_PATH`（A7.3b 声明-only 语义退场，§13 决策点）。

Adapter kind 只作为选择/诊断元数据；**所有真实适配器 MUST 使用同一线上
协议与语义**，不得按 adapter kind 分叉消息语义。boundary 无全局可变状态；
多实例各自独立（I7 / 多实例规则）。

## 4. 传输与进程生命周期（EXT-TR1）

### 4.1 Endpoint 与启动

| Endpoint | 语义 | 启动 |
|---|---|---|
| `unix:<path>` | RhetSim **client** 连接外部进程监听的 Unix stream socket | 省略 `command` 时假设外部进程已启动；提供 `command` 时 RhetSim 拉起后再连接（有界重试） |
| `stdio` | 子进程 stdin/stdout 承载帧；stderr 进 observed 日志，不属于协议 | MUST 提供 `command` |
| `inproc` | 进程内 transport | 仅 `test_double` 允许 |

- `ExternalDomainDesc` 新增可选字段：
  - `command: Option<Vec<String>>`：直接 exec 的 argv（不做 shell 解析，
    `argv[0]` 为程序）；空列表非法；
  - `timeout_ms: Option<u64>`：宿主监督超时（握手与单帧读写），默认 `5000`，
    `0` 非法；
  - `irqs: Vec<ExternalIrqDesc>`（§8）。
- 实际适配器（`qemu`/`systemc`/`rtl`）MUST 有 endpoint；`test_double` MUST
  使用 `inproc`（或省略 endpoint），MUST NOT 带 `command`。
- `protocol_version`：v1 仅支持 `1`；其它值（含 0）为 validation error。
- Unix socket 路径 MUST 为本地文件系统路径且非空；连接失败、子进程 exec
  失败或握手超时 → `arm` 失败（`RealizeFailed` / `Timeout`），并清理已创建
  的子进程/连接。

### 4.2 子进程与故障监督

- 子进程生命周期跟随 boundary：arm 时拉起（如有 `command`）；unrealize/
  shutdown 时先发 `shutdown` 请求并关闭连接，在宿主宽限超时内等待退出，
  超时则 terminate/kill 并 reap，MUST NOT 留下僵尸/孤儿进程。
- 帧读写 MUST 受 `timeout_ms` 宿主超时约束，超时返回 `Timeout` 并把 boundary
  标记为故障（§10）；超时只用于**故障检测**，MUST NOT 决定模拟事件顺序（I11）。
- 对端 EOF、短帧、非法帧、子进程崩溃 → 传输故障；boundary MUST NOT 静默
  重启或换端，后续请求返回错误并记录 evidence（§10、§11）。
- 写端可配置有界缓冲；协议为严格的一问一答（§5.4），不需要并发写线程。

## 5. 帧格式与消息协议（EXT-FR1）

### 5.1 帧头（16 字节，网络字节序 = 大端）

| 偏移 | 长度 | 字段 | 说明 |
|---|---|---|---|
| 0 | 4 | `magic` | ASCII `RHEX` |
| 4 | 1 | `version` | `protocol_version`（v1 = 1） |
| 5 | 1 | `frame_type` | `1` = request（RhetSim→adapter），`2` = response（adapter→RhetSim） |
| 6 | 2 | `flags` | u16，保留，MUST 为 0；非 0 拒绝 |
| 8 | 4 | `request_id` | u32，单调递增（每次握手 epoch 从 1 开始）；response MUST 原样回显 |
| 12 | 4 | `payload_len` | u32，`<= MAX_FRAME_PAYLOAD`（1 MiB） |

- 多字节整数在帧头为大端；payload 为 UTF-8 JSON。
- 接收方 MUST 在分配缓冲区前校验 `payload_len <= MAX_FRAME_PAYLOAD` 与
  `version == 1`、`flags == 0`、合法 `frame_type`；违规立即 `ProtocolError`，
  MUST NOT panic 或按声明长度无界分配。
- 协议严格半双工：RhetSim 每次只发一个请求，必须收完对应响应后才能发下一个；
  adapter MUST NOT 发送未经请求的帧，也不得流水线化；收到乱序/错误
  `request_id`、类型错配、尾随字节 → `ProtocolError`。

### 5.2 负载编码与通用约束

- Payload MUST 是 JSON object（`{"op": ...}` / `{"status": ...}`），UTF-8，
  无尾随垃圾；数字一律为整数（MUST NOT 使用浮点），值域按字段 u32/u64；
  payload 数据采用**小写十六进制字符串**（`data` 字段，偶数长度）。
- 请求/响应 schema 严格：MUST 拒绝未知字段、缺失必填字段、类型/长度/范围
  违规；字符串长度与数组长度有界（§5.4）。
- 规范化（用于可比对/证据/digest 的编码）：按 key 排序、紧凑分隔符、无
  多余空白、整数十进制、UTF-8——与 `docs/design/evidence.md` 规范化规则一致。
- 每次请求通用字段：`op`、`time_ns`（u64，边界虚拟时间，§9）、可选
  `event_results`（§5.3）。每次响应通用字段：`status`、可选 `events`、
  可选 `next_event_ns`。
- `status` 取值：`ok`、`unmapped`、`permission_denied`、`target_off`、
  `invalid_state`、`not_supported`、`protocol_error`、`internal_error`。
  `protocol_error`/`internal_error` 时可带 `detail` 诊断字符串（不进
  canonical digest）。

### 5.3 消息集

| 请求 `op` | 字段 | 响应 |
|---|---|---|
| `hello` | `protocol_version`, `boundary_id`, `adapter`, `capabilities`, `windows[{id,side,base,size,target_base}]`, `irqs[{id,line,kind}]`, `epoch` | `ok` + `adapter_name`、`adapter_version`；或 `protocol_error` |
| `mem_read` | `window`(u32), `offset`(u64), `len`(u32) | `ok` + `data`(hex)；或错误 status |
| `mem_write` | `window`, `offset`, `len`, `data`(hex) | `status`（单帧原子写，`len <= EXTERNAL_MAX_MEM_BYTES`） |
| `mem_write_begin` | `window`, `offset`, `len`, `write_id`(u64) | `ok`（保留缓冲，校验范围/上限） |
| `mem_write_chunk` | `write_id`, `chunk_offset`(u64), `data`(hex) | `ok`（校验偏移/长度） |
| `mem_write_commit` | `write_id` | `ok`（一次性原子提交） |
| `mem_write_abort` | `write_id` | `ok`（丢弃缓冲） |
| `mem_atomic` | `window`, `offset`, `access_size`(1/2/4/8), `atomic_op`(见下，非请求分派 `op`), `src`/`expected`/`new_value` | `ok` + `old`(u64)；或 `not_supported` 等 |
| `sync` | `time_ns` | `ok` + `events` + `next_event_ns` |
| `quiesce` | — | `ok`（adapter 停止接受新工作，保持状态） |
| `reset` | `epoch` | `ok`（adapter 清空域内状态/队列，§10） |
| `shutdown` | — | `ok`（adapter 准备退出） |

- `mem_atomic` 的原子操作名在线上字段为 `atomic_op`（与请求分派字段 `op = "mem_atomic"` 区分；设计早期稿写过 `op`，现按实现保留 `atomic_op` 兼容），取值与 `foundation/rhetsim-core` 的 `AtomicOp` 对齐：
  `swap`、`add`、`xor`、`and`、`or`、`min`、`max`、`minu`、`maxu`，以及
  `cas`（字段 `expected`/`new_value`）；请求字段为 `src`（cas 除外）与
  `access_size`；响应 `old` 为旧值。未实现某原子操作时 adapter MUST 返回
  `not_supported`，不得伪造成功。
- `mem_read`/`mem_write` 单帧数据上限 `EXTERNAL_MAX_MEM_BYTES = 256 KiB`
  （hex 后 ≤ 512 KiB，留出 envelope 余量）；更大传输由 boundary 分块：
  - 读：按 ≤256 KiB 顺序发多个 `mem_read` 并拼接结果；
  - 写：MUST 使用 `mem_write_begin`/`mem_write_chunk`/`mem_write_commit`，
    使失败/中止/连接断开不产生部分写（对齐 `MEM-DA1` 无部分写要求）；
    单次逻辑写上限 `MAX_EXTERNAL_WRITE_BYTES = 64 MiB`（与
    `MAX_DMA_BYTES` 一致），超限在本地拒绝（`NotSupported`/`InvalidConfig`）。
    `MemBus` 按 1 MiB 分块的同一逻辑写经 `MemTarget::write_bulk_chunks`
    归入同一个 boundary 事务（一次 begin、连续 chunk、一次 commit），后续
    分块失败时 abort，不产生部分提交。
- `events` 数组元素（外部 → 本地，见下）：
  - `local_mem`：`{id, time_ns, seq, kind:"local_mem", window, offset, op:"read"|"write"|"atomic", len, data/src/atomic_op/...}`
    —— 外部经 side-b 窗口访问本地地址空间；其中 `op` 是读写/原子类别，原子操作名使用 `atomic_op`（与 `mem_atomic` 请求一致）；RhetSim 应用后把结果放入下一次
    请求的 `event_results`（`{event_id, status, data|old}`）；
  - `irq`：`{id, time_ns, seq, kind:"irq", irq_id, action:"raise"|"lower"|"pulse"}`
    —— 驱动声明在 `external.irqs` 中的本地 IRQ line（§8）。
- adapter MUST 在任何响应的 `events` 中交付截至该请求 `time_ns` 应发生的全部
  事件；`next_event_ns`（若存在）MUST > 请求 `time_ns`，给出 adapter 内部
  下一个待发生事件时间，供平台限制空闲推进（§9）。
- `event_results` 只回传此前已由 RhetSim 应用的 `local_mem` 事件结果；adapter
  MUST 接受结果在**下一次请求**到达，不得假设即刻返回；结果不可重复或丢失。
  `arm` 会先把旧 `event_results` 放入 hello，握手失败时恢复队列重试
  （at-least-once）；hello/reset 响应中的 `local_mem` 事件产生的新回执保留到
  下一请求，不在应用后丢弃。reset 清空旧 epoch 的待回执与本地状态，但保留
  reset 响应事件的回执供下一 epoch 首次请求回传。

### 5.4 状态机与上限

- 每连接状态机：`Connecting → Handshaking → Armed ⇄ Quiesced → Faulted/Closed`；
  除 `hello` 外任何请求在未 Armed 时发送/接收均 `ProtocolError`。
- 上限常量（超出 → `ProtocolError`，不得截断/扩容）：
  `MAX_FRAME_PAYLOAD = 1 MiB`、`EXTERNAL_MAX_MEM_BYTES = 256 KiB`、
  `MAX_EXTERNAL_WRITE_BYTES = 64 MiB`、
  `MAX_EVENTS_PER_RESPONSE = 1024`、`MAX_EVENT_RESULTS = 1024`、
  `MAX_EVENT_RESULTS_BYTES = 384 KiB`（单请求 `event_results` 累计序列化
  字节预算，超限按协议错误处理）、`MAX_DETAIL_BYTES = 4 KiB`、
  `MAX_ADAPTER_NAME_BYTES = 256`、`MAX_IRQ_ID_BYTES = 256`、
  `MAX_HELLO_CAPABILITIES = 64`、`MAX_HELLO_WINDOWS = 256`、
  `MAX_HELLO_IRQS = 256`；
  `windows`/`irqs` 数量由 manifest 声明，握手时以声明表为权威。
- JSON 解析 MUST 拒绝对象重复键；请求编码前 MUST 先按帧长上限做尺寸检查，
  不得先分配超限 payload。
- `request_id`、事件 `id`、`seq`、`write_id` 单调递增且不可回绕复用；
  `events[].time_ns` 在同一连接内非递减且 ≤ 请求 `time_ns`；违规 →
  `ProtocolError` 并终止连接（§10）。事件 `id` 在同 epoch/连接内严格递增
  （重复/回退拒绝），每个响应内 `seq` 从 0 开始逐项递增（重复/乱序拒绝）。
- 帧流严格半双工：响应读取后或发送下一请求前若发现额外可读字节/未请求帧，
  MUST 以 `ProtocolError` 关闭连接。

## 6. Arm 握手与协商（EXT-HS1）

- `arm` MUST：解析 endpoint → 建立连接（或拉起进程并连接）→ 发送 `hello`
  （`epoch` 从 0 开始，reset 后递增）→ 校验响应：
  - `status == "ok"`；`protocol_version == 1`；`adapter_name`、
    `adapter_version` 非空；
  - adapter 对 `windows`/`irqs`/`capabilities` 声明不兼容时 MUST 返回
    `protocol_error`（附 `detail`），由 boundary 转为 arm/realize 失败；
  - 超时、EOF、坏帧 → `Timeout` / `ProtocolError`，清理连接/子进程，状态保持
    `Created`，不得进入 `Armed`。
- 握手成功后状态 `Created → Armed`；`arm` 在 `Armed` 重复调用仍返回
  `InvalidState`（与既有 Boundary 语义一致）。
- `reset` 之后再次 `arm` MUST 重新执行 `hello`（新 epoch）；quiesce 后 re-arm
  可复用连接或重连，按 adapter 实现一致处理，但 MUST 重新校验握手状态；
  RhetSim boundary 的 quiesce → re-arm 会递增 epoch，避免复用连接时沿用旧
  握手纪元的 `request_id` 序列。
- 握手成功/失败、adapter_name/version、epoch、窗口/IRQ 表进入 evidence 与
  canonical 生命周期事件（§11）。

## 7. 窗口数据面（EXT-MEM1）

### 7.1 Manifest 语义与总线绑定

- 窗口方向见 §2；窗口条目 `{side, base, size, target_base}`：
  - side-a 窗口：本地 `base..base+size` 映射到 boundary `MemTarget` 视图
    （在 side A MemBus 上以 strict overlap 注册），访问转发到外部
    `target_base + offset`；
  - side-b 窗口：外部 `base..base+size`（外部地址）访问转发到本地
    `target_base + offset`；`target_base..+size` MUST 在 realize 时被 side A
    MemBus 上的映射完整覆盖，否则 realize 失败。
- 总线绑定：`external_domain` 的 `[[boundaries.sides]]` side A 允许可选
  `bus = "<mem bus id>"`（域内 `mem` 总线）；省略时仅当 side A 所在域恰好有
  一条 `mem` 总线时取之，否则 validation error；side B 是外部占位 Passive 域，
  MUST NOT 带 `bus`/`irq`/`irq_sink`；两侧 `window_base`/`window_size` MUST
  为 0（窗口由 `external.windows` 表达）。
- 校验（fail-closed）：
  - 零长、u64 溢出、同侧重叠（沿用 `check_declared_windows`）；
  - `base`、`size`、`target_base` MUST 4 KiB 对齐；
  - side B 域 MUST 为 Passive；side A 域 MUST 为非 Passive（提供时钟）；
  - 非 `test_double` 适配器要求 non-empty `windows` 或 `irqs`（否则边界无
    数据面，validation error）；
  - 所有窗口的暴露侧与对端目标按 §2 方向解释，不得出现 self-overlap；
  - 跨 external boundary：任何 boundary 的 side-b target 区间不得与同一
    side-A 域/总线上另一 external boundary 的 side-a window 区间重叠
    （cross-boundary alias；validator 与 realize 双层 fail-closed 拒绝，防止
    external→external 窗口互访造成 ABBA 死锁）。

### 7.2 访问、原子与错误

- realize：注册 side-a 窗口视图到 side A MemBus（strict overlap 冲突 →
  `AddressOverlap` realize 失败）；校验 side-b 目标覆盖；解析 `external.irqs`
  的本地 sink（§8）并绑定。
- 访问路径：本地 MemBus 访问 → boundary 视图 `MemTarget` → `mem_read` /
  `mem_write` / `mem_atomic` 请求（携带 boundary 虚拟时间）→ 校验响应 →
  返回结果。两侧权限/属性/安全检查在本地 MemBus 照常执行；boundary 在本地
  总线/外部侧使用稳定 initiator 身份。
- 对齐、宽度、原子、分块沿用 MemBus 规则：对齐访问原子；1/2/4/8 字节；
  U128 拒绝；零长 bulk 访问仍执行 armed 与 side-A 电源状态检查；大块传输按
  §5.3 分块，写采用两阶段提交，失败/中止/断连 MUST NOT 留下部分写。
- `mem_atomic` 返回与 `local_mem` atomic 结果中的 `old` 必须按 `access_size`
  宽度掩码；事件 `offset + len` 溢出按未映射结果处理，不得回绕。
- 窗口外偏移、未协商窗口 id、越界长度 → 本地 `AddressNotMapped`/
  `InvalidConfig`（不发送请求或按协议错误处理）；外部响应错误映射：
  `unmapped`→`AddressNotMapped`、`permission_denied`→`PermissionDenied`、
  `target_off`→`TargetOff`、`invalid_state`→`InvalidState`、
  `not_supported`→`NotSupported`、`protocol_error`→`ProtocolError`、
  `internal_error`→`Internal`（保留 detail 到日志，不进 canonical digest）。
- 声明 `dma_ports` 时，DMA 继续走 `DmaPort`/`TranslationDomain`；跨域 DMA 的
  窗口传输使用同一协议路径与分块规则，不另建 DMA transport。
- 外部侧未映射的窗口区域可由 adapter 返回 `unmapped`（MMIO 设备稀疏地址空间
  与 RAM 窗口均可表达）；`execute` 访问沿用 MemBus 属性检查。

## 8. IRQ 路由（EXT-IRQ1）

- Manifest：`ExternalDomainDesc` 新增 `irqs: Vec<ExternalIrqDesc>`，每条
  `{ id: String, line: u32, sink: String, kind: "level" | "edge" }`
  （`kind` 默认 `level`）：
  - `id` 为外部侧线名（唯一，非空）；`sink` 是 side A 域内的 IRQ sink unit；
    `line` 是该 sink 上的本地 IRQ 号；
  - realize 时解析 sink 并绑定 line（解析失败 → realize 失败）；`sink` 在
    side A 域内解析，不跨域直接持句柄（I2）。
- 外部事件 `irq {irq_id, action}`：
  - `level` 线：允许 `raise`/`lower`（重复 raise/lower 幂等）；boundary 跟踪
    latch 状态；
  - `edge` 线：仅允许 `pulse`；与声明 kind 不符 → `ProtocolError`；
  - 未声明的 `irq_id` → `ProtocolError` 并记 checker 违例。
- 应用顺序：按所属响应的 `events` 数组顺序在事件 `time_ns` 上应用；raise/
  lower/pulse 进入 canonical timeline（若此时 side A 域 Off/Suspended，按
  契约 §3.5 丢弃且不产生 canonical 事件，并记录指标/检查器，结果在
  `event_results`/下次请求中回 `target_off`）。
- `reset`/`quiesce` 时对已 raise 的 level 线执行 `lower` 去断言（Boundary
  契约 reset 语义）；不残留旧中断状态。
- v1 只支持外部 → 本地 IRQ；本地 → 外部的通知使用窗口 MMIO 写（doorbell）
  语义，独立于 `irqs`；本地 IRQ source 直连外部线留待后续（§16）。

## 9. 时间同步与确定性（EXT-SYNC1）

- **时间轴**：协议 `time_ns` 为 side A 所在 ExecutionScope 的虚拟时钟本地
  纳秒时间（Deterministic scope 为虚拟时间；HostDriven/FreeRunning 为
  其 scope 时间轴上的 observed 值）；MUST 单调非递减，MUST NOT 使用宿主
  墙钟决定事件顺序（I11）。
- **同步点**：平台/运行时在每个调度 quantum/step 边界，以及推进空闲虚拟
  时间前，按 manifest 声明顺序调用已 armed 外部 boundary 的同步
  （`sync` 请求，携带目标 `time_ns`）；同一时间点重复调用必须幂等。若响应
  给出 `next_event_ns`，平台 MUST NOT 越过该时间推进空闲时间，而应在该
  时间点再次同步（与设备 `TimingModel::next_event_ns` 同构）。
- **单一权威时钟**：boundary 同步只由调度器 `SimClock` 驱动（quantum/step
  边界一次）；timer-tick 轮询器（`SerializedTimingPoller`）只推进 QoS 计时
  协调器，MUST NOT 驱动 boundary sync；`BoundarySyncPoller` 对过期/重复快照
  按 no-op 处理，`ExternalInner` 按 `(epoch, time_ns)` 幂等去重。这样全部
  hart 停等外部 IRQ、timer ticks 停滞时不会向 boundary 发送含倒退时间的 sync。
- **外部不得超前**：adapter MUST NOT 将其内部时间推进超过请求的 `time_ns`；
  响应中的事件 `time_ns` MUST ≤ 请求 `time_ns` 且按非递减排列。
- **单回合因果序**：一次请求 `time_ns = T` 内，adapter 先处理所有
  `time_ns < T` 的内部事件并产出事件，再执行本次请求操作，并交付
  `time_ns == T` 且由该操作/后续外部进展产生的事件；RhetSim 在本地操作完成
  后按数组顺序应用响应 `events`。因此同一时间点的因果顺序由协议单回合定义，
  不依赖 threading/调度。
- **确定性**：严格一问一答 + 单 boundary 事务锁 + 稳定事件顺序，使
  Deterministic scope 下的 canonical 事件序列与 digest 可复现；adapter 必须
  对相同请求序列产生相同响应/事件。`epoch`/`request_id`/事件 `id` 使用
  确定性计数器，不使用随机数或宿主时间戳。
- HostDriven/FreeRunning scope 下时间轴标记 observed/best-effort（`replayable
  = false` 规则不变）；协议仍保证边界内顺序确定。
- v1 仅支持 `sync = "synchronous"`（validator 已拒绝其它模式）；`Event`/
  `Handshake` 异步模式与周期精确同步留待后续。

## 10. 生命周期、复位、电源与故障（EXT-LIFE1）

- **arm**：§6 握手成功后才进入 `Armed`；失败保持 `Created` 并清理。
- **quiesce**：`Armed → Quiesced`；发送 `quiesce` 请求（adapter 停止接受新
  工作并保持状态）；此后本地访问返回 `InvalidState`；re-arm 递增 epoch 并
  重新握手。
- **reset**：先 quiesce/排空（v1 同步单请求，无在途）；发送 `reset` 请求并
  校验 `ok`；清空旧 epoch 的本地事件队列、待回传结果、IRQ latch（lower 已
  raise 的 level 线）并递增 epoch；reset 响应中的事件仍被应用且其回执保留
  供下一请求回传；状态回 `Created`，下一次 arm 重新握手。reset 失败或对端
  无响应 → 故障处理。
- **Domain reset / 电源**：域 Reset 触发 touching boundary 的 `reset`；
  side A 域 Off/Suspended 时窗口访问返回 `TargetOff`，入站事件被丢弃并记录
  检查器/指标（不产生 canonical guest 事件），结果报告 `target_off`；
  Platform-owned boundary 与共享状态在对端掉电期间保持（I12），恢复后重新
  可用。`set_power_state` 更新边界侧电源状态。
- **unrealize / shutdown**：发 `shutdown`（受 `timeout_ms` 约束，携带待回传的
  旧 `event_results`）→ 关闭连接 → 必要时 terminate/kill 并 reap 子进程；
  幂等；Drop 也要尽力清理（无僵尸）。shutdown 响应中的事件仍会应用，但连接
  随后关闭，协议上无法再发送其回执；adapter 不应依赖 shutdown 响应事件的
  ack（需要 ack 的事件应在 shutdown 之前交付）。
- **故障**：EOF、子进程崩溃、超时、非法帧/协议违例使 boundary 进入
  functional faulted 状态（Boundary trait 无独立 Faulted 状态时以内部标志
  表示）：后续调用返回稳定错误（`InvalidState`/`ProtocolError`/`Timeout`），
  MUST NOT 静默重连或继续当作正常；证据/checker 记录一次性故障事件；会话
  按现有错误路径失败/停止。v1 不支持自动重启外部进程。

## 11. 错误模型、检查器与证据（EXT-EV1）

- 错误模型沿用 Boundary 契约 §5.7 术语（`InvalidState`、`TargetOff`、
  `ProtocolError`、`Timeout` 等）；`RhetError` 当前未包含 `TargetOff`/
  `ProtocolError` 变体时，实现阶段 MUST 增补或提供稳定映射，并在日志/checker
  保留原始分类。典型映射：

| 场景 | 错误 |
|---|---|
| 未 arm / quiesced 访问 | `InvalidState` |
| side 域 Off/Suspended | `TargetOff` |
| spawn/connect 失败、sink/窗口解析失败 | `RealizeFailed` / `InvalidConfig` |
| 握手/读帧超时 | `Timeout` |
| 版本/flags/长度/JSON/schema/乱序/未知窗口等违规 | `ProtocolError` |
| 本地映射越界/重叠 | `AddressNotMapped` / `AddressOverlap` |
| 外部 status 错误 | 按 §7.2 映射，保留 detail |
| 未声明协议/原子操作 | `NotSupported` |

- **Checker**：协议违例（坏帧、超时/崩溃后继续访问、未声明 irq/窗口、时间
  回退）、域 Off 事件丢弃、窗口越界/未映射、握手不匹配。
- **Metrics**（每 boundary 实例）：`handshake_ok/failed`、事务计数按
  op/window/status（`mem_read`/`mem_write`/`mem_atomic`、bytes）、`sync`
  次数、`events_received/applied/dropped`、`irq_raise/lower/pulse`、
  `protocol_errors`、`timeouts`、`faults`；canonical 判定沿用 metrics 契约。
- **Timeline**：canonical 事件包含握手/arm、quiesce、reset、shutdown、
  故障与 checker 结果，以及入站 IRQ 变更和外部发起的本地内存变更；宿主发起
  的逐事务窗口访问属于 observed trace/可选调试级别，避免无界进入 canonical
  digest。关联 id：boundary id（+ epoch）。
- **Evidence**：`evidence.json` 记录 adapter kind、`adapter_name`/
  `adapter_version`、`protocol_version`、endpoint scheme（路径/argv 可裁剪为
  observed 元数据，不泄敏感环境）、epoch、窗口/IRQ 表、协议计数与故障状态；
  外部进程/适配器版本与请求序列一致性是确定性 replay 的前提。适配器
  `detail` 仅作诊断输出，canonical timeline/checker/evidence 只使用稳定错误
  类别与脱敏后的 fault 摘要，不包含适配器 detail 原文。

## 12. 适配器 Profile（QEMU / SystemC / RTL / test_double）

所有适配器共享 §4–§9 的传输与协议；profile 只约定适配器侧语义映射：

- **test_double**：进程内、无子进程、确定性；支持全部消息（内存后备窗口、
  可配置事件注入/IRQ、错误注入），用于 conformance、回归与协议测试；也是
  A7.3b `LoopbackTransport` 的替代测试替身（回显语义保留为测试模式）。
- **qemu**：外部 bridge/插件进程将 RhetSim 窗口事务映射到 QEMU 地址空间/
  设备 MMIO，IRQ 事件映射到 QEMU IRQ 线，`sync` 使用 QEMU 虚拟时钟推进；
  `command` 可负责拉起 QEMU 及桥接进程。RhetSim 不依赖 QEMU 内部 API。
- **systemc**：bridge 进程把请求映射到 TLM/`sc_time`；`sync` 对应推进到
  目标模拟时间；IRQ 事件映射到 `sc_signal`/port；响应中事件时间按 §9 排序。
- **rtl**：bridge/DPI 或厂商仿真器代理；窗口事务对应寄存器/存储器读写，
  `sync` 推进外部循环/周期直至目标时间；不支持的事务/原子返回
  `not_supported`，不做静默近似。
- 任一真实适配器 MUST 能通过协议一致性测试（握手、帧解析、边界长度、
  错误 status、畸形 JSON/超大帧头/重复键、chunk 校验、IRQ 事件与
  `next_event_ns` 定时、事件排序、reset/shutdown 清理）；适配器实现可位于
  Rhetsim 仓库之外，但 MUST 通过同一 conformance 套件并记录版本。

## 13. Manifest 与校验变更汇总

- `ExternalDomainDesc` 新增：`command: Option<Vec<String>>`、
  `timeout_ms: Option<u64>`（默认 5000，允许 `1..=60000`）、
  `irqs: Vec<ExternalIrqDesc>`
  `{ id, line, sink, kind }`；保留 `adapter`、`endpoint`、
  `protocol_version`、`windows`。
- `[[boundaries.sides]]`（`kind = "external_domain"`）：side A 允许
  `bus = "<mem bus>"`；side B MUST NOT 带 `bus`/`irq`/`irq_sink`；
  `window_base`/`window_size` MUST 为 0；两侧不得声明 `view`
  （external_domain 为 viewless，窗口视图由 `external.windows` 派生）；
  side B 域 MUST 为 Passive，side A 域 MUST 非 Passive。
- owner：`external_domain` MUST 为 Platform-owned；validator 与 realizer
  拒绝 composite-owned `external_domain`。
- Validation 规则（fail-closed）：
  - `adapter ∈ {qemu, systemc, rtl, test_double}`；真实适配器必须有非空
    endpoint；`stdio` 必须有非空 `command`；`inproc` 仅 `test_double`；
    `test_double` 禁止 `command`；`unix:<path>` 路径非空；`command` argv 非空；
  - `protocol_version` 仅支持 `1`（其它值含 0 报错）；
  - `timeout_ms` 必须非零且不超过 `60000`；
  - 非 `test_double` 必须有至少一个 window 或 irq；windows 零长/溢出/同侧
    重叠/非 4 KiB 对齐拒绝；irqs `id` 非空唯一、`line` 与 `sink` 合法、
    `kind ∈ {level, edge}`；
  - side A bus 解析失败/歧义、side-b 目标未覆盖（realize）拒绝；
  - 不再输出 A7.3b 的 "external adapter ... is a declaration only in A7.3b;
    deterministic loopback test double runtime is used" 警告；
  - **决策点**：`declarative = true` 用于 `external_domain` 在 v1 推荐改为
    validation error（声明-only 运行时退场）；如保留声明模式需显式语义与文档。
- 参考 fixture：`tests/fixtures/manifests/dc3-cxl/` 的 `ext0` 保持 qemu/
  `unix:` 声明（validate/inspect 不连接进程）；实现阶段新增
  `external-domain` 数据面 fixture（`test_double` 内存窗口 + irq + 故障
  注入场景）。

## 14. 分层落点与实现阶段

| 层 / crate | 实际内容（与实现对齐） |
|---|---|
| `foundation/rhetsim-core` | 共享 `RhetError`（含 `TargetOff`/`ProtocolError` 语义）、timeline/checker/qos 与时钟契约；不引入进程 I/O |
| `foundation/rhetsim-kit` | `Boundary`/`BoundaryKind`/`BoundaryCapabilities`/`BoundaryState` 与 domain/power 契约、`ExternalDomain` 边界能力的声明面；不定义 RHEX 线协议类型 |
| `simulator/rhetsim-external` | **已落地 crate**：RHEX 帧编解码、strict JSON schema（`message.rs`）、`ExternalClient` 握手/状态机、Unix/stdio/inproc `Transport`、子进程监督与超时、`TestDoubleTransport` 与 `run_conformance`；依赖 foundation（`rhetsim-core`）+ serde/serde_json/libc；测试已迁至根 `tests/unit/rhetsim-external/` |
| `simulator/rhetsim-manifest` | `ExternalDomainDesc` / `ExternalWindowDesc` / `ExternalIrqDesc` 与 expanded schema、adapter/endpoint/timeout/window validation |
| `simulator/rhetsim-realizer` | `ExternalDomainBoundary` / `ExternalBoundaryShared`（已按 kind 拆分到 `boundary_ext/external/{boundary,events,memory}.rs`）：握手/生命周期、窗口 `MemTarget` 视图、事件应用与 `event_results`、IRQ sink 绑定、故障状态、metrics/timeline/checker 接入 |
| `simulator/rhetsim-runtime` / control | 同步点（quantum/step 边界与空闲推进前）调用 armed 外部 boundary；`next_event_ns` 参与空闲推进上界；`rhetsim-control/src/boundary_report.rs` 做 CLI 发现面报告 |
| `entry/rhetsim-cli` | `validate`/`inspect --list-boundaries`/`--json`/monitor 展示 adapter、endpoint scheme、command、windows、irqs、协议版本与运行时握手状态 |
| `tests/` | 根 `rhetsim-tests` 包内的帧/schema 负向单测、mock 外部进程（unix + stdio）协议测试、`test_double` 数据面集成、确定性 digest、多实例、故障/超时/shutdown 清理；`tests/fixtures/external/mock_adapter.py`；门禁脚本与 `./run.sh test external-adapters` |

实现阶段（工作包；EXT-1/EXT-2 已按 B2–B4 落地，EXT-3 的 QEMU/SystemC/RTL bridge 实现按 §16 留在外部仓）：

1. **EXT-1（协议/传输与握手，已落地）**：新协议 crate + 帧/消息 schema 与限制、
   Unix/stdio/inproc transport、`command` 拉起与监督、握手协商、manifest/
   validation 更新、`test_double` 进程内实现、mock 外部进程测试、CLI 展示。
2. **EXT-2（窗口/IRQ/时间同步与生命周期，已落地）**：side-a 窗口 `MemTarget`
   转发与分块写提交、side-b 外部访问事件与 `event_results`、`external.irqs`
   与事件应用、平台同步点/`next_event_ns`、reset/quiesce/power/故障、
   checker/metrics/timeline/evidence、确定性/多实例/并发测试。
3. **EXT-3（适配器 profile 与收口；bridge 实现 defer）**：adapter 协议一致性测试套件与
   `test_double` 参考实现完善、QEMU/SystemC/RTL bridge 对照验证（bridge
   实现可在后续/外部仓）、coverage/文档收口与 `./run.sh test external-adapters`
   固化。

每阶段退出前运行 `cargo fmt --all -- --check`、相关 crate tests、workspace
clippy（`-D warnings`）、`./run.sh test external-adapters`，以及
`./run.sh test sim --instance riscv-virt`（或评审批准的等价门禁）。

## 15. 验收标准

1. **Manifest/校验**：非法输入被拒绝——未知 adapter、真实适配器缺 endpoint、
   `stdio` 缺 command、非 `test_double` 用 `inproc`、`test_double` 带 command、
   非法 endpoint scheme、`protocol_version != 1`、side B 非 Passive、含
   `bus`/`irq` 的 side B、side A bus 歧义/缺失、窗口零长/溢出/重叠/非 4 KiB
   对齐、irq `id` 重复/空/kind 非法；合法 `test_double` 与 qemu 声明通过且
   无 A7.3b 声明-only 警告。
2. **握手与传输**：`test_double` inproc 与 mock 外部进程（`unix:`、`stdio`）
   可 arm 成功；版本/flags/长度/JSON/schema/乱序/未知字段/未知窗口请求被
   fail-closed 拒绝且无 panic/无界分配；连接失败/exec 失败/握手超时返回既定
   错误并清理子进程/连接。
3. **窗口数据面**：本地读/写/原子（含两阶段分块写）正确到达外部偏移并在错误
   status/中止/断连时不产生部分写；窗口外/未映射错误符合 §11；外部经 side-b
   窗口读写本地内存，结果经下一次请求 `event_results` 正确回传；无部分写。
4. **IRQ 与时间同步**：level raise/lower、edge pulse、reset 去断言、未声明
   irq/kind 错配拒绝；`sync` 单调、外部事件按 `(time_ns, seq)` 顺序应用、
   `next_event_ns` 限制空闲推进；Deterministic scope 两次运行 canonical
   digest 一致；多实例互不影响。
5. **生命周期与故障**：quiesce/reset/re-arm/shutdown/unrealize 清理完整
   （无僵尸进程）、reset 后无旧事件/旧 line 状态；EOF/崩溃/超时后 boundary
   稳定报错并记录 evidence/checker；side 域 Off 返回 `TargetOff` 且事件按
   契约丢弃。
6. **回归**：fmt/clippy 通过；`manifest-interop`/`cli-interop` 与既有 A6/A7
   门禁回归通过；`external-adapters` 门禁与 `./run.sh test sim` 通过；
   dev-platform 覆盖矩阵中 ExternalDomain/DC-3 真实进程限制说明更新（按
   v1 范围保留非目标）。

## 16. 开放决策与演进

评审时需确认的决策点（当前文本按推荐值书写）：

1. **默认数据面 vs 声明模式**：推荐 `kind = "external_domain"` 真实适配器
   默认走进程传输，移除 A7.3b declaration-only 运行时/警告；`declarative =
   true` 用于 external 建议改为 validation error。
2. **协议编码**：推荐 16B RHEX 二进制帧头 + 严格 JSON（hex 二进制数据），
   便于调试与跨语言 bridge；如需要更高吞吐可后续升版为二进制 payload
   （`protocol_version` 递增）。
3. **进程启动归属**：推荐“连接 endpoints（外部先启动）或 manifest `command`
   由 RhetSim 拉起”两种并存；不做 shell 解释。
4. **IRQ 方向**：v1 仅外部→本地 `irqs` 路由；本地→外部用窗口 MMIO
   doorbell，本地 IRQ source 直连留待后续。
5. **时间同步粒度**：v1 同步边界 + quantum/step 同步点 + `next_event_ns`
   限制空闲推进；周期精确同步/异步 Event 模式在 timing 阶段决定。
6. **适配器 bridge 实现位置**：Rhetsim 仓只定义协议、边界运行时与
   conformance；QEMU/SystemC/RTL bridge 实现可作为独立工具/仓库交付。

后续方向（非 v1）：`Event`/`Handshake` 异步边界模式与自由运行联合仿真、
周期精确时间同步/延迟注入、共享内存零拷贝窗口、本地→外部 IRQ source
绑定、热插拔外部域、Chiplet die-to-die 复用该进程传输协议。

## 17. 决策索引

| ID | 决策 |
|---|---|
| `EXT-TR1` | endpoint（`unix:`/`stdio`/`inproc`）+ 可选 `command` 直接 exec + `timeout_ms` 宿主监督；子进程清理 reap，超时不决定事件顺序 |
| `EXT-FR1` | 16B `RHEX` 帧头 + 严格 JSON 负载（hex 数据）；严格一问一答半双工、`request_id` 回显、有界长度/事件数、fail-closed 解析 |
| `EXT-HS1` | arm 时必须 `hello` 握手协商 protocol_version/能力/窗口/IRQ/epoch；失败清理并保持 Created |
| `EXT-MEM1` | 窗口语义与边界方向一致（side A 本地/外部、side B 外部/本地）；side A MemBus 绑定；读分块、写 begin/chunk/commit 无部分写；原子与错误映射 |
| `EXT-IRQ1` | `external.irqs` 声明外部→本地 level/edge 线；事件确定性应用、reset 去断言、未声明拒绝 |
| `EXT-SYNC1` | 虚拟时间 `time_ns` 单调、外部不超前；平台在 quantum/step/空闲推进前同步并按 `next_event_ns` 限界；单回合因果序与确定性 |
| `EXT-LIFE1` | arm/quiesce/reset/re-arm/shutdown、域电源与 Off 处理、故障稳定报错不自动重启、子进程与连接清理 |
| `EXT-EV1` | 契约错误分类与 RhetError 映射、checker 违例、boundary metrics、canonical 生命周期/IRQ/外部变更与 observed 逐事务 trace、evidence 记录 adapter/协议/epoch |
| `EXT-PROF1` | 所有真实适配器共享同一线上协议；`qemu`/`systemc`/`rtl` 仅作 profile 元数据，`test_double` 为进程内参考/测试实现 |
