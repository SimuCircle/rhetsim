# CLI / 人机接口改进计划（CLI-UX）

> 状态：决策与计划记录 · 2026-12-15
>
> 本文是 CLI 人机接口的决策与计划记录；实现、门禁与 digest 记录见 §9。
>
> 范围：`rhetsim-cli` 的用户可见表面——help/version、发现、参数命名、
> 时间预算、输出流与退出码、交互 monitor（与 `docs/design/control-plane.md`
> 对齐）。不包含组件 API/ABI（`docs/architecture/component-kit-abi.md`）。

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

## 2. 现状问题（2026-12-14 评审）

1. **help 是一堵墙**：`options.toml` 106 个选项，72 个都在同一个
   `Manifest options` 段；`--json`、`--schema`、`--print-models`、`--help`
   本身未出现在 help。
2. **`--help` 输出到 stderr**：`build.rs` 的 `print_usage()` 用 `eprint!`；
   实测 stdout 0 字节、stderr 10,463 字节、exit 0，无法 `--help | less`。
3. **没有 `--version`**。
4. **没有 `--list-machines`**：`-machine` 合法值只写在静态 help 文本里；
   provider registry 已存在。
5. **`-nographic` 语义与 QEMU 不一致**：这里
   `interactive = !nographic && !--batch`（`quick.rs:602`），而平台脚本
   与测试大量用 `-nographic` 表示非交互，不能静默改语义。
6. **没有运行时 monitor/QMP**：交互只有 `Ctrl-A X` 退出；QMP server 已
   实现但未接入（`rhetsim-qemu-adapter/src/lib.rs`）。
7. **三套时间预算**：`--time <ns>`（默认 10000）、`--steps <n>`（boot 默认
   1e8）、`--boot-timeout <s>`（x86 默认 120），单位和生效模式不同。
8. **测试/CI 开关与用户选项混排**：`--k230-*`、`--child-stop-marker`、
   `--dump-mem-*`、`--aux-uart-*` 等。
9. **命名不统一**：`--virtio-net`/`--pci-virtio-net`、`--net-backend`/
   `--pci-net-backend`、manifest `config.*` vs CLI flag。
10. **错误/退出码不统一**：usage exit 2；`boot/root.rs` 多处
    `process::exit(1)`/`error!`；错误输出有 `eprintln` 与 tracing 两种。
11. **组件作者循环偏重**：A7.2 已落地 `ip install/list/remove`、
    `--ip` 启动加载与 dev monitor `ip load/unload`。

## 3. 推荐用户路径（命令形态）

> 决策 ID：CLI-UX-PATH。用户可见词控制在 5 个：**场景、实例、组件、
> monitor、证据**；Domain/Boundary/Fidelity/ABI 留在开发文档和 dev 入口。

### 3.1 主路径：`rhetsim run <场景或 manifest>`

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
  `--dev-monitor`、`--run-dir`；`--dry-run` 只解析/校验并打印 boot plan。
- 建议统一二进制名为 `rhetsim`；保留 `rhetsim-cli` alias 兼容现有脚本。

### 3.2 兼容路径：无子命令的 QEMU 风格 quick mode

```bash
rhetsim -machine virt -cpu rv64imac -m 128M -smp 2 \
  -bios fw_jump.bin -kernel Image -initrd initramfs.cpio \
  -append "console=ttyS0" -nographic
```

- 保留 QEMU 用户的肌肉记忆。
- `-nographic` 语义按 `CLI-UX-QEMU` 处理：不静默改，先文档化；非交互
  规范名是 `--batch`。

### 3.3 开发/检查路径：固定子命令

```bash
rhetsim machines                  # machine/provider、别名、默认 CPU
rhetsim units [--json --schema]   # 组件 class、模型、配置 schema
rhetsim inspect <manifest>        # 域/总线/边界/电源/启动计划
rhetsim validate <manifest>       # 只校验
rhetsim conformance <crate>       # 组件 conformance
rhetsim ip install|list|remove ... # A7.2 本地 IP 库
rhetsim evidence show <run-dir>   # 证据摘要
```

- 与现有自省入口（`--list-units --json --schema`、`--print-models`、
  `--print-expanded`、`--list-domains` 等）合并：子命令是用户面，原
  flag 保留为兼容/脚本入口。
- 组件作者：`rhetsim component new <name>`、`rhetsim conformance .`，
  A7.2 的 `ip install/list/remove` 与 dev monitor `ip load/unload`。

### 3.4 交互路径：monitor 是运行中的主界面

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

- 用户 monitor（stdio，少而稳）：`status/list/run/stop/shutdown/console/
  evidence/logs/help`；开发者 monitor（unix，显式 opt-in）：`domain tree`、
  `irq list`、`metrics`、`slot` 家族、`conformance`、`ip` 等；命令与
  audience 以 `docs/design/control-plane.md` 为准。
- 文本给人看，`--json`/JSON-lines 给脚本；同一套命令语义。
- 错误可行动：哪个 unit/字段/路径、为什么、下一步命令；退出码
  `0/1/2` 按 `CLI-UX-IO`。
- 输出通道保持分离：guest 控制台、simulator log、trace；颜色/进度只在
  TTY 打开。

### 3.5 分期映射

| 优先级 | 用户路径落地 |
|---|---|
| P0 | `--version`、help 分组/audience、`--list-machines`、退出码、`-nographic` 文档 |
| P1 | `rhetsim run <scenario\|manifest>` 主路径 + control-plane v1 monitor（依赖 5A；scenario source 按 `CP-SC1`）；时间预算/错误收敛；`rhetsim-test` 骨架（依赖 5A） |
| P2 | `rhetsim-test` 脚本迁移/CLI 清理、`inspect`/`validate`/`conformance`/`component new` 子命令化、`ip install/load`、`evidence show`、JSON 事件流、补全、QMP（按 `CP-Q1` v2/v3） |

### 3.6 测试/CI 路径：`rhetsim-test`（`tools/`）

- 独立于 `rhetsim-cli` 的测试/CI 前端：`tools/rhetsim-test`，二进制
  `rhetsim-test`；与 `rhetsim-cli`（用户）、`rhetsim-dbg`（交互调试）
  并列。不进 SDK release 资产。
- **不是测试端口**：它复用 `rhetsim-control` 的
  Request/MachineProvider/Session/execute，与 `rhetsim-cli` 共享同一套
  执行内核；不复制 manifest/boot/run 路径。
- 示例：

```bash
rhetsim-test run ./manifest.toml --stop-marker ... \
  --dump-mem ... --report out.json
```

- 测试退出码与报告：0 pass、1 fail、2 usage、3 skip/partial（可选）；
  报告复用 A6 的 JSON/Markdown/digest。

## 4. 决策与工作项

**CLI-UX-AUD — audience 与 help 信息架构（P0）**
- `options.toml` 增加 `audience = "user" | "dev"` 与主题 `help_section`：
  Boot/Machine、Devices/Net、Debug/Trace、Fidelity/Perf、K230、
  x86/Hetero、Test hooks 等。
- `--help` 默认只显示 `user`；`--help-all` 显示全部；可选 `--help <topic>`。
- 所有选项（含 `--help`、`--version`、`--json`、`--schema`、
  `--print-models`）在 help 中有条目。

**CLI-UX-IO — 流与退出码（P0）**
- `--help`/`--version` 输出到 stdout（exit 0）；用法/参数错误到 stderr
  （exit 2）；运行/启动失败 exit 1；guest timeout/失败可细分（实现时定）。
- 统一错误前缀与来源；结构化 `--error-json` 留 P2。
- 目标：usage=2、runtime=1、success=0；`boot/root.rs` 的
  `process::exit` 收敛为 control/entry 返回错误。

**CLI-UX-VER — 版本（P0）**
- `--version` 输出版本、构建 commit、模拟器 pin（由 build.rs 注入）。

**CLI-UX-MACH — 发现（P0）**
- `--list-machines`：从 `rhetsim_control::providers::default_registry()`
  生成 name/aliases/default cpu/描述。
- 与 `--list-units [--json --schema]`、`--print-models` 组成发现面。

**CLI-UX-QEMU — QEMU 兼容语义（P0 文档，P1 决策）**
- 现状：`-nographic` 是非交互；平台脚本/测试依赖此行为。
- 决策：不静默改；先文档化差异；把 `--batch` 作为非交互规范名；未来
  版本再评估 QEMU 兼容模式（交互 `-nographic`）并提供迁移期/告警。

**CLI-UX-TIME — 时间预算（P1）**
- 明确 mode→预算：boot 用 `--steps`/`--boot-timeout`；manifest 用
  `--time`/`--quantum`。
- help 说明默认值与单位；重命名/新增 `--run-time` 等保留别名；复核
  manifest 默认 10µs 是否合理。

**CLI-UX-MON — 运行时 monitor（P1，依赖 5A）**
- 按 `docs/design/control-plane.md` 实现 v1：Session 在 `rhetsim-control`；
  stdio 用户 monitor + unix 开发者 monitor；typed registry/audience；
  `status/list/run/stop/shutdown/console/evidence/logs/help`；命令在
  step 边界应用；空闲时响应命令。
- `Ctrl-A c` 在 guest 串口 ↔ 用户 monitor 间切换。
- QMP：按 control-plane `CP-Q1`，v1 不接线；v2/v3 再作为前端接入现有
  QMP server。
- `evidence`/`logs` 命令与 A6 对齐。

**CLI-UX-ERR — 错误收敛（P1）**
- 统一 `OmniError`/控制面错误到退出码与文本；boot 路径不再直接
  `process::exit`；提供稳定的 exit code 表。

**CLI-UX-CMD — 长期形态（P2）**
- 按 `CLI-UX-PATH` 子命令化 `inspect`/`validate`/`conformance`/
  `component new`/`evidence show`；评估 machine-scoped 选项、JSON 事件流、
  shell 补全。
- A7 的 `ip install/load` 进入 dev monitor/CLI，闭环组件作者循环。

**CLI-UX-TEST — `tools/rhetsim-test` 测试前端（P1/P2，依赖 5A）**
- 目标：把测试驱动器职责从 `rhetsim-cli` 拆到独立二进制
  `rhetsim-test`；CLI 只保留用户面。两个前端共享 `rhetsim-control`，
  不开测试端口。
- 前提：5A 收口后 `rhetsim-test` 直接依赖 control 的
  Request/Provider/execute/Session；先抽共享 frontend 库，避免复制
  quick/boot 逻辑。
- 选项表：`options.toml` 增加 `audience` 与 `binary`
  （`rhetsim-cli` / `rhetsim-test` / both），由 build.rs 生成两套
  OPTIONS/help/校验；不维护第二份参数表。
- 迁移清单（从 CLI 迁出）：`--child-stop-marker`、
  `--child-uart-input-at`、`--child-uart-log`、`--k230-media-frames`/
  `--k230-media-jobs`/`--k230-ai-stop-at-done`、`--k230-pipeline-frames`、
  `--k230-*-perf-report`/`-label`、`--dump-mem*`、`--no-init-early-stop`、
  `--uart-input-at`/`--aux-uart-input*`，以及未来的
  `--expect`/`--script`/`--report-json`/`--timeout`。
- 留在 CLI：machine/cpu/mem/smp/bios/kernel/initrd/dtb/append、
  virtio/net/sd/riscv-soc/inner-os/big-core、fidelity/checker/timeline/
  seed/mttcg/no-jit/log/trace、`--print-*`/`--list-*`、help/version/
  list-machines。
- 步骤：
  - P1：`tools/rhetsim-test` 骨架 + 共享库 + options audience/binary；
    先兼容现有测试 flag，减少脚本改动。
  - P2：迁移平台脚本 `scripts/tests/*.sh`、`instance-run.sh` 的测试调用；
    `tests/cli` 拆成“CLI 用户面测试”和“测试驱动器测试”；从 CLI 删除/
    隐藏已迁移 flag；确认 `rhetsim-test` 不进 SDK release。
- 边界：测试 fixture/断言/conformance 仍在 `tests/`、`tests/fixtures`、
  `rhetsim-component-test`；`tools/rhetsim-dbg` 做交互调试客户端；
  `rhetsim-test` 只做测试/CI 前端。

## 5. 分期与验收

| 优先级 | 工作项 | 依赖 | 估计 |
|---|---|---|---|
| P0 | AUD/IO/VER/MACH/QEMU 文档 | 无；与 5A/5B 并行，注意 entry 冲突 | 1–3 天 |
| P1 | TIME、MON、ERR、PATH（run 主路径）、TEST（骨架 + flag 迁移） | 5A；MON 的 evidence 部分依赖 A6 | 2–5 周（MON/run/TEST 为主） |
| P2 | CMD（inspect/validate/evidence show、`--error-json`、JSON monitor 事件流、completion、`component new`/`conformance`、本地 QMP wiring、A7.2 `ip` CLI/dev 控制面已实现）、TEST（脚本迁移/CLI 清理已完成） | A6/A7 | 已完成 |

- 顺序：P0 可在 5A 收口后立即做（或与 5B 并行）；MON/run 在 5A 后启动，
  其 evidence 命令随 A6；QMP 按 `CP-Q1`（v2/v3）。
- 验收：`./run.sh test cli-ux-closeout`（脚本随实现落地）——
  P0：help 流/section/audience golden、`--version`、`--list-machines`、
  退出码、`-nographic` 回归；P1：`run`/monitor 命令、audience、生命周期
  测试、`rhetsim-test` 骨架/退出码/报告；P2：CLI 不含已迁移测试 flag，
  SDK 资产不含 `rhetsim-test`。

## 6. 非目标

- GUI/Web 控制台、多实例 daemon、远程认证（platform-model v3）。
- AI agent API/MCP（等控制 API 与证据 JSON 稳定）。
- 把 QMP 扩成主控制协议或开放远程/TCP；只提供本地 unix 兼容子集（`CP-Q1`）。
- 新增测试专用端口/网络协议；测试前端复用 control/Session（CLI-UX-TEST）。
- 动态 CPU/IP 插件（A7/5B）。

## 7. 相关

`docs/design/control-plane.md`、`docs/architecture/platform-model.md`、
`docs/design/simulator-control-flow.md`、`docs/design/evidence.md`、
`docs/architecture/component-kit-abi.md`。

## 8. 决策索引

| ID | 决策 |
|---|---|
| CLI-UX-AUD | audience + help 分组；默认 user，`--help-all` 显示 dev |
| CLI-UX-IO | help/version 到 stdout；usage=2、runtime=1 |
| CLI-UX-VER | `--version` 带版本/commit/pin |
| CLI-UX-MACH | `--list-machines` 由 provider registry 生成 |
| CLI-UX-QEMU | `-nographic` 差异先文档化，不静默改语义 |
| CLI-UX-TIME | mode→时间预算明确；help 说明单位/默认 |
| CLI-UX-MON | control-plane v1 monitor；QMP 按 CP-Q1 的 v2/v3 |
| CLI-UX-ERR | 统一错误/退出码；boot 路径不再 process::exit |
| CLI-UX-PATH | 推荐用户路径：`run` 场景 + QEMU 兼容 quick + inspect/validate/conformance；5 个用户词 |
| CLI-UX-TEST | `tools/rhetsim-test` 测试前端；共享 control；测试 flag 从 CLI 迁出；不进 SDK |
| CLI-UX-CMD | 长期：inspect/validate/conformance/component new/evidence show 子命令、JSON events、completion、ip CLI（A7.2 已实现） |

## 9. 实现记录（非规范性）

CLI-UX P0–P2 与 A7.2 的实现、门禁、clean digest 和限制记录在 memory：

- P0/P1：[cli-ux-p1-closeout](rhetsim-dev-platform:docs/memory/cli-ux-p1-closeout.md)
- P2.A：[cli-ux-p2a](rhetsim-dev-platform:docs/memory/cli-ux-p2a.md)
- P2.B：[cli-ux-p2b](rhetsim-dev-platform:docs/memory/cli-ux-p2b.md)
- P2.C：[cli-ux-p2c](rhetsim-dev-platform:docs/memory/cli-ux-p2c.md)
- A7.2 IP CLI / 控制面：[a7-ip-package](rhetsim-dev-platform:docs/memory/a7-ip-package.md)

门禁：`./run.sh test cli-ux-closeout`，报告写入
`workspace/instances/riscv-virt/logs/cli-ux-closeout/`。
