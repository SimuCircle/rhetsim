# Monitor / Control Plane 设计决策

> 状态：设计决策与 v1 契约 · 2026-12-15
>
> 本文是 Monitor / Control Plane 的**决策与契约记录**；命令/事件与
> evidence 字段与对应子系统契约保持一致。
>
> 讨论中的单字母简称（P1/S1/L1/...）在本文统一加 `CP-` 前缀，避免与
> 其他文档的 ID 冲突。
>
> 相关文档：`docs/architecture/platform-model.md`、`docs/architecture/layering.md`、
> `docs/design/hotplug.md`、`docs/design/evidence.md`、
> `docs/architecture/component-kit-abi.md`、`docs/design/simulator-control-flow.md`。

## 1. 范围与目标

- `Session` 对象与 ownership；
- 命令进入、排队、在 step 边界应用；
- typed command registry 与 audience；
- 用户/开发者前端与传输；
- `run / stop / shutdown` 生命周期；
- scenario 作为 Manifest source；
- 异步 `slot` 命令与 Session 事件流；
- QMP 定位；
- 产品 run dir；
- v1/v2/v3 范围；
- 命令准入矩阵；
- 控制面安全边界。

v1 目标是单实例、单进程、QEMU 式的本地工具：一条命令启动实例，
一套命令语义，两个前端；不做常驻 daemon。

## 2. Session 与 placement（CP-P1 / CP-S1）

- 命令引擎 + `Session` 在 **`rhetsim-control`**；`entry` 只放前端；
  QMP adapter 也是前端，不拥有语义。
- `Session` 是完整运行时对象，拥有：
  - realized platform graph；
  - runtime 执行引擎；
  - hotplug service；
  - 确定性命令/事件队列；
  - timeline / evidence；
  - 生命周期状态。
- Session 生命周期状态与产品层实例生命周期一致，见
  `../architecture/platform-model.md` §4。
- v1 一个进程一个 Session。
- frontends 只持有命令提交/事件订阅句柄，不直接碰 platform/runtime。
- 命令在 step 边界由 Session 应用。
- 实现结构（2026-12-25 B10b）：`session/` 拆分为 runtime/events/lifecycle/
  timeline/evidence/commands 子模块，公共 `Session` API 不变；批处理与
  `SchedulerRuntime` 共用 `execute/scheduler.rs::SchedulerCore`；monitor/replay
  共用 Session/IP/run-dir/console/metadata 装配 helper；`Session`/
  `SessionRuntime`/`PlatformHooks` 等编排边界返回
  `rhetsim_core::error::OrchestrationError`（插件 ABI、external wire 与组件
  validator/conformance 的字符串契约 staged defer）。

## 3. 命令进入与应用（CP-L1）

- **单线程 Session + 命令队列**：frontends（stdio/unix/QMP）把命令
  提交到队列；Session 在 quantum/step 边界 drain，原子应用，再通过
  订阅通道发 response/event。
- 执行和命令处理**从不并发**。
- response/event 带 `RequestId`，前端按 ID 渲染。
- timed command 可带 `apply_at`（模拟时间）；monitor 命令默认下一个
  边界应用。
- console 数据不走控制队列，走 UART/virtio console 的数据面。

## 4. 命令 API（CP-C1）

- typed command + registry + audience 元数据。
- 每个命令有 `name`、`audience`（user/dev）、typed args、typed output、
  handler；handler 接收 `&mut Session`。
- registry 生成 help/补全，并按 audience 过滤。
- 文本/JSON 由前端渲染（output 同时实现 `Serialize` 和 text renderer）。
- QMP adapter 把 QMP 命令映射到同一套 typed command。
- Session 强制通道权限：user 通道不能执行 dev 命令。

## 5. 命令集与 v1 子集（CP-CMD1）

基础用户/开发者 monitor 命令集由
[`../architecture/platform-model.md`](../architecture/platform-model.md) §3
定义；本文只记录运行时语义与 v1 子集。补充的 IP/component 管理命令：

- **dev**：`ip list|install|remove|load|unload`、`component add|del`。

热插拔命令面（dev audience）：

- `slot list`
- `slot plug <slot> <template>`
- `slot unplug <slot> [--force]`
- `slot power <slot> on|off`
- `slot attention <slot> assert|clear`

当前命令集：

- 用户 monitor：`status`、`list`、`run`、`stop`、`shutdown`、`console`、
  `evidence`、`logs`、`help`；
- dev monitor：`metrics`、`timeline`、
  `slot list|status|plug|unplug|power|attention`、
  `component add|del`、`ip list|install|remove|load|unload`；
- 其余规划命令（`bus list|map`、`irq list`、`trace`、`check`、
  `conformance run`、`domain tree`、`registry`、`schema`）后续按需补齐。

## 6. 前端与传输（CP-F1）

- 用户 monitor：stdio，默认 text，可选 `--monitor-json`；
- 开发 monitor：unix socket，默认 JSON-lines，可选 text；
- 两者都在 `entry/`，共享 `rhetsim-control` 的 typed command registry；
- `Ctrl-a c` 和 guest 控制台复用由 entry 的 console/monitor
  多路复用器处理；
- QMP adapter 以后作为另一个前端，不拥有语义。

## 7. run / stop / shutdown（CP-SD1）

- `stop`：在 step 边界冻结，保留内存/设备/时间线；命令仍可处理；
  `run` 恢复。
- `shutdown`：
  - running 时先通过 `SessionRuntime::request_guest_poweroff` 请求 guest
    poweroff（架构无 host 发起路径时返回 `false` 直接 force），在
    **确定性 step timeout**（`SHUTDOWN_TIMEOUT_STEPS = 100` 个 step）内
    等待 guest 退出；guest `PowerOff`/`Failure` 通过
    `SessionRuntime::take_exit_request` 暴露并结束会话；生产
    `BootPlatformHooks` 接收 host poweroff 请求并以 latch 的
    `PowerOff` exit 收尾，使 monitor/QMP `shutdown`/`system_powerdown`
    走正常 finish/dump/evidence 路径而非 force；
  - 超时则记录 `mode=force reason=timeout` 并 force stop；随后调用
    `SessionRuntime::finish` 收尾平台 hooks（boot 统计、profile、dump），
    停止并释放 runtime；
  - 然后落 evidence、`Destroyed`；stopped 时跳过 guest poweroff，直接
    finish/evidence/destroy；
  - guest 失败或 checker fail 设置非零 exit code；start/stop/finish 失败
    回传调用方，启动失败保持原状态而非切换为 `Running`；
  - 自动 `finalize_evidence` 失败时置 `exit_code=1`、保存
    `evidence_error`、发 `session.error` 事件并记录错误日志；显式
    `finalize_evidence` 仍返回 `Err`，不让失败静默通过；
  - session/monitor 路径在写 evidence 前调用 boot `RunPreparation::finish`
    （记录 `boot.exit`、dump 与 verdict），guest poweroff/failure 在交互
    会话中自动结束；
  - exit/reset 请求通过 `PlatformHooks::take_exit_request` /
    `reset_requested` 一次性消费，不缓存重放；`Stopped` scope 不被
    `SessionRuntime::start()` 冷启动（重新上电由显式 power/reset 路径
    经 `restart_scope` 驱动）。
- 幂等：重复 `stop`/`shutdown` 返回当前状态，不报错；`shutdown` 只落
  一次证据。
- Session 状态机与产品层实例生命周期一致（`../architecture/platform-model.md`
  §4）：`Created → Running ↔ Stopped → ShuttingDown → Destroyed`。

## 8. Scenario 作为 Manifest source（CP-SC1）

- `scenario.toml` = author/layered/expanded manifest + 可选 `[scenario]`
  表（schema v1）；`[scenario]` 携带 `description`、`markers`、`ips` 与
  `[scenario.run]` 默认 `run_time_ns`/`quantum_ns`/`max_reboots`；
- `ScenarioProvider` 已在 `rhetsim-control` 实现（`src/scenario.rs`），
  产出 `ManifestDocument` + `ScenarioMeta`；CLI 在解析后应用显式覆盖；
- `markers` 判定：guest console 按行匹配，去掉行尾 `
`/`
` 后整行精确
  字节比较；跨 chunk 拼接、末尾无换行行在 flush 时匹配；每个 marker 首次
  命中写 canonical `boot.marker` 事件（correlation `boot`，detail
  `marker=<marker>`），重复忽略。marker 是检查点而非停止条件；
  `--child-stop-marker` 与 profile marker 走各自路径；
- `ips = ["name@version", ...]` 锁定外部 IP 版本：v1 由启动参数
  `--ip name@version` 预加载并在 realize 前校验；缺失则在运行前报错，
  不回退版本；证据 `ips.loaded`/`packages`/`audit` 记录实际版本与 digest；
- CLI `rhetsim run <scenario>` 创建 Session；monitor 的 `run` 只做
  “恢复 stopped Session”，不重新创建；
- quick / manifest / scenario 都是一等 source，最后都进同一个 `execute`；
- 场景字段/判定细节与组合优先级见 `docs/architecture/platform-model.md`
  §2.1 与 [`manifest-composition.md`](../architecture/manifest-composition.md)。

数据与 schema 分工：

- **模拟器仓库**：`scenario.toml` 的 schema、parser、`ScenarioProvider`、
  校验，以及 `tests/fixtures/` 的最小测试 scenario；
- **dev-platform**：reference/demo scenario 数据，放
  `env/instances/<name>/scenarios/`；`rhetsim-sdk-env` 打包并记录
  digest/checksum；
- **software-dev-platform**：用户/团队 scenario 开发与发布。

schema 是模拟器契约，数据在 dev-platform；dev-platform 不定义 Rust
类型/解析器。

## 9. 异步 slot 命令（CP-H1）

- mutating `slot` 命令异步：返回 `Accepted { request_id }` 或
  `Denied { reason }`。
- 进度/完成通过 Session 事件流推送：`slot.ready`、
  `slot.plug.completed`、`slot.unplug.completed`、`slot.error`。
- `slot list` / `slot status` 同步返回当前状态。
- `power`/`attention` 即使很快也走事件，语义统一；内部触发/初始化的
  `slot.ready`/自动上电事件 `request_id` 为空，不占用用户命令 ID 空间，
  也不与 `cmd-0` 关联。
- 单线程 Session 不被长操作阻塞（等 child domain ready 不能阻塞
  handler）。

## 10. Session 事件流（CP-E1）

- `SessionEvent { seq, step, audience, request_id?, kind }`。
- 事件在 step 边界广播给订阅的 frontends（user/dev/QMP）。
- canonical 事件（生命周期、热插拔、拓扑变更）同时写进 timeline，
  供 evidence/digest。
- 控制事件量小，用有界队列；慢前端只断开/报错，**绝不阻塞仿真**。
- 命令队列上限 `MAX_PENDING_COMMANDS = 256`，满时 `submit` 立即返回
  `CommandError::QueueFull { limit }`，不阻塞仿真；事件缓冲上限
  `MAX_SESSION_EVENTS = 4096`，满时丢弃最旧事件并累计
  `events_dropped`（`status` 查询可见），不阻塞前端或仿真。
- 实时流不负责 replay；replay/证据走 timeline/evidence（A6）。
- QMP adapter 把 `SessionEvent` 映射成 QMP event，不另立语义。

## 11. QMP 定位（CP-Q1）

- QMP 是**兼容前端**，不是主控制协议。
- v1 映射子集：`qmp_capabilities`、`query-version`、`query-status`、
  `query-commands`、`stop`、`cont`、`quit`、`system_powerdown`；以后再加
  slot/`device_add`/`device_del`。
- `system_reset` 不在命令表内；显式调用返回 `CommandNotFound` 错误，
  不广播 `RESET`（交互式 guest 重启尚未实现）。
- 事件映射：`STOP`/`RESUME`/`SHUTDOWN`/`POWERDOWN`/
  `DEVICE_DELETED` 等，来源是同一个 `SessionEvent`。
- QMP 客户端按 dev audience 处理。
- 已接入为本地 unix-socket 前端（`--qmp unix:<path>`），复用
  `rhetsim-qemu-adapter` 的消息类型；不提供 TCP/远程服务。

## 12. 产品 run dir（CP-RD1）

- 产品 Session 使用独立 run dir：默认 `./rhetsim-runs/<session-id>/`
  （或 scenario 名），`--run-dir` 可覆盖。
- 内含 `evidence.json`、`timeline.jsonl`、`metrics.json`、`checker.json`、`logs/`、`report.md`（按 A6 扩展）；批处理运行同样使用 run dir（默认相同命名）。
- 复用同一 `--run-dir` 时，`Session::set_run_dir` 先清理旧 bundle 输出
  （evidence/timeline/metrics/checker/report、`.tmp` 与 `logs/`），再创建
  新布局；非 bundle 文件保留且仍不进入 digest。
- `shutdown` 在这里落 evidence；目录保留用于 post-mortem/replay。
- monitor 的 `evidence`/`logs` 命令读这个目录。
- dev-platform 的 `workspace/instances` 继续只做构建环境，不混。

## 13. v1 / v2 / v3 范围（CP-PH1）

- **v1**：命令引擎 + Session + 用户 monitor（stdio）+ 开发者 monitor
  （unix）+ 生命周期命令 + status/list/console/evidence/logs/help +
  metrics/timeline + run dir/evidence + quick/manifest/scenario source +
  slot/ip/component dev 命令 + JSON-lines 事件流 + 本地 QMP 兼容前端 +
  命令补全。
- **v2/后续**：规划中的 dev monitor 查询/分析命令（`bus list|map`、
  `irq list`、`trace`、`check`、`conformance run`、`domain tree`、
  `registry`、`schema` 等）与扩展拓扑能力。
- **v3**：多实例、Web、远程认证。

## 14. 命令准入矩阵（CP-A1）

| Session 状态 | 允许 | 拒绝 / 规则 |
|---|---|---|
| Running | 查询、生命周期、slot 变更、console、evidence/logs | — |
| Stopped | 查询、`run`、`shutdown`、evidence/logs | slot 变更 `Denied(Stopped)` |
| ShuttingDown | 查询、幂等 `shutdown`/`stop` | mutating 拒绝；已排队的 mutating **Abort** |
| Created / Destroyed | 查询/help | Destroyed 不能再 `run` |

- `stop` 在 Stopped 幂等；`shutdown` 在 Destroyed 幂等。
- `run` 在 Running 是 no-op 或明确错误（建议 no-op + 当前状态）。

## 15. 控制面安全边界（CP-SEC1）

- local-only + OS 权限，v1 不做认证：
  - 用户 monitor 走 stdio，天然本地；
  - dev monitor 走 unix socket，文件权限 0600、owner 是运行用户；
    `--dev-monitor` 显式 opt-in；
  - v1 不开 TCP/远程；QMP 以后也只 local；
  - guest 不能访问控制面（构造上没有通道）；
  - audience 由 Session 强制：user 通道不能提交 dev 命令；
  - 不做 token/密码，OS 文件权限就是边界。
- 远程/多用户是 v3 的产品问题，届时单独设计认证/授权。

## 16. 与其他子系统的关系

### platform-model
- 本文是 platform-model 的 v1 控制面落地：单实例、双前端、audience、
  生命周期、run dir。

### hotplug
- `slot` 家族映射到 `HotplugController`；异步命令 + 事件与 H1/Q1/
  X1/H2-P1 一致。

### evidence / A6
- SessionEvent 的 canonical 部分进 timeline；run dir 承载
  evidence/metrics/checker；`shutdown` finalize。

### Component Kit
- `ip list|install|remove|load|unload` 是 v2 的 dev 命令；install/remove
  是持久本地库操作，load/unload 是 Session registry 操作。

### layering
- 命令引擎/Session 在 `simulator/rhetsim-control`；前端在 `entry/`；
  QMP adapter 是前端。

### control flow
- quick/manifest/scenario 都是 Manifest source，共用 `execute`；
  monitor 的 `run` 只恢复 Session。

### cli-ux
- CLI 的 help/version/发现/退出码与 monitor 前端体验见
  `docs/design/cli-ux.md`；monitor 语义以本文为准。

## 17. 后续扩展

- `scenario.toml` schema 扩展（v2；v1 已冻结）；
- `apply_at` timed command 的边界语义；
- 规划中的 dev monitor 查询/分析命令（`bus list|map`、`irq list`、
  `trace`、`check`、`conformance run`、`domain tree`、`registry`、
  `schema` 等）；
- 完整 QMP 兼容扩展（当前为本地 unix 兼容前端）；
- 多实例、Web 与远程认证（v3）。

## 18. 决策索引

| ID | 决策 |
|---|---|
| CP-P1 | 命令引擎 + `Session` 在 `rhetsim-control`；entry 只放前端 |
| CP-S1 | `Session` 拥有 platform/runtime/hotplug/queue/evidence/生命周期 |
| CP-L1 | 单线程 Session + 命令队列，step 边界原子应用 |
| CP-C1 | typed command registry + audience；text/JSON renderer |
| CP-CMD1 | user 命令 + dev `slot` 家族、`ip`/`component` 管理命令；其余查询命令按需扩展 |
| CP-F1 | stdio 用户 monitor + unix dev monitor；共享 registry |
| CP-SD1 | graceful shutdown；stop 冻结；timeout/force/evidence；幂等 |
| CP-SC1 | scenario 是 Manifest source；schema 在模拟器，数据在 dev-platform |
| CP-H1 | mutating slot 异步；Accepted/Denied + request_id；事件推送 |
| CP-E1 | typed SessionEvent + 边界广播 + canonical timeline |
| CP-Q1 | QMP 兼容前端，本地 unix 子集已接入；完整协议扩展后续 |
| CP-RD1 | 产品 Session 独立 run dir，默认 `./rhetsim-runs/<id>/` |
| CP-PH1 | v1/v2/v3 范围 |
| CP-A1 | 显式命令准入矩阵；状态/幂等/Abort |
| CP-SEC1 | local-only + OS 权限；Session 强制 audience |
