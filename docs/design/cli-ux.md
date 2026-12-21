# CLI / 人机接口设计决策（CLI-UX）

> 状态：设计决策 · 2026-12-15
>
> 本文记录 `rhetsim` 的用户可见表面决策：help/version、
> 发现、参数命名、时间预算、输出流与退出码、交互 monitor 的接口体验
> （运行时语义见 `docs/design/control-plane.md`）。不包含组件 API/ABI
> （见 `docs/architecture/component-kit-abi.md`）。
>
> 范围：`rhetsim` 的用户可见表面——help/version、发现、参数命名、
> 时间预算、输出流与退出码、交互 monitor。计划阶段与实现收口记录在
> dev-platform。

## 1. 目标与原则

- 对齐 `docs/architecture/platform-model.md` 的两类用户与两个试金石：
  - 软件用户：只读 README，10 分钟内跑起 demo 场景；
  - 组件开发者：只读 Component API 文档，一天内写出 UART IP 并通过
    conformance。
- `options.toml` 仍是选项单一事实源：help、校验、别名、audience 都从它
  生成。
- audience 分层：`user` 默认可见；`dev`（测试/内部开关）默认隐藏，
  `--help-all` 或 dev 入口显示。
- 不破坏现有自动化：平台脚本与 CI 依赖的语义变更必须有迁移方案。

## 2. 推荐用户路径

> 决策 ID：CLI-UX-PATH。用户可见词控制在 5 个：**场景、实例、组件、
> monitor、证据**；Domain/Boundary/Fidelity/ABI 留在开发文档和 dev 入口。

### 2.1 主路径：`rhetsim run <场景或 manifest>`

- 用户默认入口，一条命令跑起来：

```bash
rhetsim run ca-k230
rhetsim run x86-kvm-dpu
rhetsim run x86-kvm-gpgpu
rhetsim run ./manifest.toml
```

- 场景/manifest 都是 Manifest source，最后进同一个 `execute`（`CP-SC1`）。
- 场景绑定资产（firmware/kernel/initrd/dtb/SD 镜像），用户不手拼路径。
- 默认按终端选择：TTY 交互式（guest 控制台 + 用户 monitor）；管道/CI
  自动 batch；显式覆盖用 `--batch` / `--monitor stdio`。
- 少量常用覆盖项：`--fidelity`、`--checker`、`--timeline`、`--monitor`、
  `--dev-monitor`、`--run-dir`（batch 与 monitor 均可指定）；`--replay
  <evidence.json>` 在主 CLI 重放并比对 evidence；`--dry-run` 只解析/校验并
  打印 boot plan。
- 统一二进制名为 `rhetsim`；不提供 `rhetsim-cli` 兼容二进制（`entry/rhetsim-cli` 仅为 crate 路径名）。

### 2.2 兼容路径：无子命令的 QEMU 风格 quick mode

```bash
rhetsim -machine virt -cpu virt -m 128M -smp 2 \
  -bios fw_jump.bin -kernel Image -initrd initramfs.cpio \
  -append "console=ttyS0" -nographic
```

- 保留 QEMU 用户的肌肉记忆；machine/provider 由 `--list-machines` 发现。

### 2.3 开发/检查路径：固定子命令

```bash
rhetsim --list-machines           # machine/provider、别名、默认 CPU
rhetsim --list-units [--json] [--schema] # 组件 class、模型、配置 schema
rhetsim --print-models            # 组件支持的模型族与保证
rhetsim inspect <manifest>        # 域/总线/边界/电源/启动计划
rhetsim validate <manifest>       # 只校验
rhetsim conformance <crate>       # 组件 conformance
rhetsim ip install|list|remove ... # 本地 IP 库
rhetsim evidence show <run-dir>   # 证据摘要
```

- 与现有自省入口（`--list-units --json --schema`、`--print-models`、
  `--print-expanded`、`--list-domains` 等）合并：子命令是用户面，原
  flag 保留为兼容/脚本入口。
- 组件作者：`rhetsim component new <name>`、`rhetsim conformance .`，
  本地 IP 库 `ip install/list/remove` 与 dev monitor `ip load/unload`。

### 2.4 交互路径：monitor 是运行中的主界面

```text
$ rhetsim run ca-k230
[guest console...]
Ctrl-A c  ->  (rhetsim) status
state=running  sim_time=...  domains=...
(rhetsim) stop
(rhetsim) list
(rhetsim) evidence
(rhetsim) shutdown
```

- 命令集合、audience 与生命周期以 `docs/architecture/platform-model.md` §3
  和 `docs/design/control-plane.md` 为准；本节不重复维护命令表。
- 文本给人看，`--json`/JSON-lines 给脚本；同一套命令语义。
- 错误可行动：哪个 unit/字段/路径、为什么、下一步命令；退出码
  `0/1/2` 按 `CLI-UX-IO`。
- 输出通道保持分离：guest 控制台、simulator log、trace；颜色/进度只在
  TTY 打开。

### 2.5 测试/CI 路径：`rhetsim-test`

- 独立于用户 CLI `rhetsim` 的测试/CI 前端，二进制 `rhetsim-test`；与
  `rhetsim`（用户）、`rhetsim-dbg`（保留的交互调试接口）并列。不进
  SDK release 资产。
- **不是测试端口**：它复用 `rhetsim-control` 的
  Request/MachineProvider/Session/execute，与 `rhetsim` 共享同一套
  执行内核；不复制 manifest/boot/run 路径。
- 示例：

```bash
rhetsim-test run ./manifest.toml --batch \
  --report-json out/report.json --report-md out/report.md
```

- 测试退出码与报告：0 pass、1 fail、2 usage、3 skip/partial（可选）；
  报告复用 A6 的 JSON/Markdown/digest。
- 测试专用选项只在 `rhetsim-test` 可见；用户 CLI 拒绝测试 flag。

## 3. 决策与工作项

**CLI-UX-AUD — audience 与 help 信息架构**
- `options.toml` 增加 `audience = "user" | "dev"` 与主题 `help_section`：
  Boot/Machine、Devices/Net、Debug/Trace、Fidelity/Perf、Platform、
  x86/Hetero、Test hooks 等。
- `--help` 默认只显示 `user`；`--help-all` 显示全部；可选 `--help <topic>`。
- 所有选项（含 `--help`、`--version`、`--json`、`--schema`、
  `--print-models`）在 help 中有条目。

**CLI-UX-IO — 流与退出码**
- `--help`/`--version` 输出到 stdout（exit 0）；用法/参数错误到 stderr
  （exit 2）；运行/启动失败 exit 1；guest timeout/失败可细分。
- 统一错误前缀与来源；结构化 `--error-json` 为开发者/脚本入口。
- 目标：usage=2、runtime=1、success=0；boot 路径不直接 `process::exit`。

**CLI-UX-VER — 版本**
- `--version` 输出版本、构建 commit、模拟器 pin（由 build.rs 注入）。

**CLI-UX-MACH — 发现**
- `--list-machines`：从 `rhetsim_control::builtin_presets::default_registry()`
  生成 name/aliases/default cpu/描述。
- 与 `--list-units [--json --schema]`、`--print-models` 组成发现面。

**CLI-UX-QEMU — QEMU 兼容语义**
- RhetSim 的 `-nographic` 是非交互；平台脚本/测试依赖此行为。
- 决策：不静默改 QEMU 的交互式 `-nographic`；把 `--batch` 作为非交互规范名；
  差异写入文档，未来版本再评估 QEMU 兼容模式并提供迁移期/告警。

**CLI-UX-TIME — 时间预算**
- 明确 mode→预算：boot 用 `--steps`/`--boot-timeout`；manifest 用
  `--time`/`--quantum`。
- help 说明默认值与单位；`--run-time` 为规范名并保留 `--time` 别名；
  manifest 默认 10µs 为兼容值，用户可显式覆盖。

**CLI-UX-MON — 运行时 monitor**
- 按 `docs/design/control-plane.md`：Session 在 `rhetsim-control`；
  stdio 用户 monitor + unix 开发者 monitor；typed registry/audience；
 命令在 step 边界应用；空闲时响应命令。
- `Ctrl-A c` 在 guest 串口 ↔ 用户 monitor 间切换。
- SIGINT/SIGTERM（含 Ctrl-C）在 monitor 会话中 latch 成优雅收尾：跳出
  会话循环、调用 Session shutdown/finish 并落 evidence，不直接杀进程。
- QMP：按 control-plane `CP-Q1`，作为本地 unix 兼容前端，不扩成主协议。
- `evidence`/`logs` 命令与 evidence 契约对齐。

**CLI-UX-ERR — 错误收敛**
- 统一 `RhetError`/控制面错误到退出码与文本；boot 路径不直接
  `process::exit`；提供稳定的 exit code 表。

**CLI-UX-CMD — 子命令形态**
- 按 `CLI-UX-PATH` 子命令化 `inspect`/`validate`/`conformance`/
  `component new`/`evidence show`；评估 machine-scoped 选项、JSON 事件流、
  shell 补全。
- 本地 IP 库 `ip install/list/remove` 与 dev monitor `ip load/unload`
  闭环组件作者循环。

**CLI-UX-TEST — `rhetsim-test` 测试前端**
- 目标：把测试驱动器职责从 `rhetsim` 拆到独立二进制
  `rhetsim-test`；CLI 只保留用户面。两个前端共享 `rhetsim-control`，
  不开测试端口。
- 选项表：`entry/rhetsim-cli/options.toml` 保留用户选项（`audience` 分层），
  `tools/rhetsim-test/src/test_options.rs` 追加测试专用选项；不维护第二份参数表。
- 测试专用选项（例如停机器标记、dump-mem、UART/child 注入、K230 workload
  与报告、测试报告路径等）只在测试前端暴露；用户 CLI 拒绝。
- 留在 CLI：machine/cpu/mem/smp/bios/kernel/initrd/dtb/append、
  virtio/net/sd/riscv-soc/inner-os/big-core、fidelity/checker/timeline/
  seed/mttcg/no-jit/log/trace、`--print-*`/`--list-*`、help/version/
  list-machines。
- 边界：测试 fixture/断言/conformance 仍在 `tests/`、`tests/fixtures/`、
  `simulator/rhetsim-component-conformance/`；`tools/rhetsim-dbg` 当前是保留的交互调试接口
  （仅帮助输出与 `DebugSession` 基础能力，未接入运行会话）；
  `rhetsim-test` 只做测试/CI 前端。

## 4. 非目标

- GUI/Web 控制台、多实例 daemon、远程认证（platform-model v3）。
- AI agent API/MCP（等控制 API 与证据 JSON 稳定）。
- 把 QMP 扩成主控制协议或开放远程/TCP；只提供本地 unix 兼容子集（`CP-Q1`）。
- 新增测试专用端口/网络协议；测试前端复用 control/Session（CLI-UX-TEST）。
- 动态 CPU 插件（CPU 模块化是编译期接缝）。

## 5. 相关

`docs/design/control-plane.md`、`docs/architecture/platform-model.md`、
`docs/design/simulator-control-flow.md`、`docs/design/evidence.md`、
`docs/architecture/component-kit-abi.md`。

## 6. 决策索引

| ID | 决策 |
|---|---|
| CLI-UX-AUD | audience + help 分组；默认 user，`--help-all` 显示 dev |
| CLI-UX-IO | help/version 到 stdout；usage=2、runtime=1 |
| CLI-UX-VER | `--version` 带版本/commit/pin |
| CLI-UX-MACH | `--list-machines` 由 provider registry 生成 |
| CLI-UX-QEMU | `-nographic` 差异文档化，不静默改语义 |
| CLI-UX-TIME | mode→时间预算明确；help 说明单位/默认 |
| CLI-UX-MON | control-plane monitor；QMP 按 CP-Q1 |
| CLI-UX-ERR | 统一错误/退出码；boot 路径不直接 process::exit |
| CLI-UX-PATH | 推荐用户路径：`run` 场景 + QEMU 兼容 quick + inspect/validate/conformance；5 个用户词 |
| CLI-UX-TEST | `rhetsim-test` 测试前端；共享 control；测试 flag 从 CLI 迁出；不进 SDK |
| CLI-UX-CMD | 子命令化 inspect/validate/conformance/component new/evidence show、JSON events、completion、ip CLI |
