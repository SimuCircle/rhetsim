# Evidence / 可观测 / 门禁（A6）

> 状态：设计决策与契约 · 2026-12-15
>
> 本文记录 A6 的证据、可观测与门禁契约。
>
> 相关文档：`docs/design/cpu.md`、`docs/design/hotplug.md`、
> `docs/architecture/layering.md`、`docs/design/simulator-control-flow.md`、
> `docs/architecture/platform-model.md`、`rhetsim-dev-platform:docs/status/roadmap.md`（A6）。

## 1. 范围与目标

A6 的目标：把“验证与证据、可观测与调试”变成默认能力。

- 每次完整运行产出可校验的 **evidence bundle**；
- canonical timeline / digest 支持确定性 replay；
- checker 成为确定性门禁；
- evidence/replay/coverage/multi-instance/conformance 作为 closeout 门禁
  （`./run.sh test a6-*`）运行；CI 承担 unit/L1/L2 与针对性检查；
- domain 树、metrics、canonical 因果 trace 可用；
- PMU/RAS/error injection 只做接口/声明/test double，明确标 `◐`。

## 2. Evidence bundle（EV1）

产品 Session 的 run dir（见 [`control-plane.md`](control-plane.md) §12）下：

```text
<run-dir>/
├── evidence.json        # schema v1 + digest + 元数据
├── timeline.jsonl       # canonical + observed 事件
├── metrics.json         # descriptors + samples + canonical 标记
├── checker.json         # mode + violations + summary
├── logs/                # guest/console/backend 日志
└── report.md            # 人类可读报告
```

`evidence.json` 记录：

- manifest / scenario 及其 digest；
- 组件 pins、backend、seed、checker mode、关键 env；
- host、start/end、Session 状态、exit status；
- `schema_version`、`digest_alg`、`complete`、`replayable`；
- 各 artifact 的 SHA-256。

规则：

- canonical digest 只覆盖确定性字段；
- observed/host 数据标记为非 canonical；
- **canonical artifact 边界固定**：只有 `timeline.jsonl`、`metrics.json`、
  `checker.json`（按需）和生成的 `report.md` 进入 `artifacts` / canonical
  digest；`logs/` 下文件只作为 `observed.artifacts` 记录原始 bytes/SHA-256，
  不进入 canonical digest；run dir 中其它任意文件不进入 bundle；
- 完整运行（含 batch/CI 与 monitor/session）都写 evidence bundle；batch
  默认 `./rhetsim-runs/<name>-<pid>/`，`--run-dir` 可覆盖；运行失败时写
  partial bundle（`complete=false`、`replayable=false`）；batch evidence
  记录真实执行 steps、启动 IP（`ips`）与 slot `initial/current/history`；
  复用 `--run-dir` 先清理旧 bundle 输出；
- 现有 `report/pipeline` 是基础，扩展成 bundle，不另起一套；
- `shutdown` 落盘；支持 on-demand/partial；
- monitor `evidence` 读 bundle；`ReplayEvidence::load` 校验 bundle 相对路径
  与 canonical/observed artifact 的 bytes/SHA-256；缺失/未登记的 observed
  artifact 视为完整性错误。

## 3. Timeline（TL1）

逻辑上两层：

### 3.1 canonical timeline

- 确定性事件，按 `(step, seq)` 排序；
- 内容：生命周期、控制命令、拓扑/热插拔、boot marker、关键 IRQ/MMIO、
  checker 结果；
- **进入 digest**；
- replay 的输入/对比对象。

### 3.2 observed trace

- host time、KVM host 时间、采样、perf、可选 TCG trace；
- **不进入 digest**；
- 可分级/关闭，量可以很大；
- 完整 TCG 指令 trace 属于这一层。

### 3.3 事件与因果

- 每个事件带 `ClockDomain`（Sim / Inner / KvmHost / Host）；
- 可选 `correlation_id` / `parent_id`；
- 跨域因果用 correlation id 串联：控制命令 → 热插拔状态机 → IRQ → guest；
- 存储上可以是一条 timeline + canonical flag，但语义/API 分两层。

## 4. Digest 与规范化（DG1）

- evidence 使用 **SHA-256**：
  - `evidence.json` 的 canonical 字段；
  - `timeline.jsonl` 的 canonical 事件；
  - 每个 artifact 文件。
- 记录 `digest_alg`、`schema_version`。
- 规范化规则：
  - sorted keys、compact separators；
  - 稳定数字格式；
  - UTF-8；
  - 无时间戳、绝对路径；
  - `digest` 字段自身排除。
- 旧 closeout 的 FNV-1a64 保留为兼容/短摘要，逐步迁移。
- release `manifest.json` 已用 SHA-256，语义一致。

## 5. Metrics（MT1）

- 采样点：shutdown、on-demand（monitor `metrics`）；周期性/timeline 采样
  留以后。
- 每个组件实例采样。
- `MetricSample` 带 canonical 标记，或由 `ModelGuarantees.deterministic`
  推导。
- canonical 样本进 digest；observed（KVM/host 时间、采样抖动）不进。
- `metrics.json` 记录 descriptors（name/unit/kind）+ samples + canonical。
- run-level 聚合按 contract name；invariant metrics 的跨模型比较沿用
  A4 conformance。
- PMU/RAS/error injection 以后在同一 metrics 面扩展。

### 5.1 模型证据（A1 / `A1-ME1`）

- `ModelDesc.evidence` 记录 `kind`（`unverified|analytical|calibrated|rtl_cosim|silicon`）、
  `method`、`reference`、`confidence`（`low|medium|high`）与可选
  `error_bound_pct`；字段规范见 `docs/architecture/ip-model.md` §3.1；
- 准入规则在 `rhetsim-kit::conformance::check_model_evidence` 实现：
  - 非 `Functional` 或带 latency/deferred completion 的模型必须有
    `analytical` 以上证据、非空 method/reference 和显式 confidence；
  - `analytical` 只允许 low 或无 confidence、不得声明误差界；
    `calibrated` 要求 medium + 误差界 + reference；`rtl_cosim`/`silicon`
    要求 medium/high + 误差界 + reference（high 只保留给这两类）；
  - `cycle_accurate` 必须是 `rtl_cosim`/`silicon` + medium/high +
    `error_bound_pct`；
  - 非 `Functional` fidelity 但 `models` 为空直接拒绝（覆盖 ABI v1 动态
    插件无 `ModelDesc` 的情况）；
- `Conformance::run` 的 `models` 用例、组件测试和 `ip install` 门禁执行同一
  检查；证据元数据随 `ComponentDescriptor`/`--print-models` 暴露；
- 内置解析模型如实标记 `analytical` + low confidence，不把 assumption 写成
  校准或 RTL/silicon 证据；后续接入真实校准/RTL/silicon 数据时再提升
  kind/confidence。

## 6. Checker（CK1）

- 每次 run 有 `CheckerMode`：`Off | Warn | Fail`。
- violation 记录 code/source/step/详情。
- `Fail` 模式下任一 violation 让 run/evidence 失败；
  `Warn` 记录但 pass；`Off` 不检查。
- `checker.json` 进 evidence bundle，canonical 部分进 digest。
- monitor `check` 是 dev 命令（v2）。
- closeout gate 要求 checker pass。
- error injection 以后接入同一 violation 面。

## 7. Replay（RP1）

v1 replay = **确定性重跑 + digest/timeline 对比**：

- 用同一 scenario/manifest + config + seed + backend 重跑；
- 比较 canonical digest 和 canonical timeline；
- observed 不参与；
- evidence 记录 replay 输入：实际应用 CLI overrides 后的 manifest/scenario
  digest、`replay.overrides_digest`（有 overrides 时）、组件 pins、seed、
  backend、checker mode、run budget/quantum、max_reboots、关键 env；
- replay 加载 timeline 及 artifact 路径时统一限制在 bundle 内，拒绝绝对路径
  与目录穿越；
- KVM/host-driven、FreeRunning/MTTCG（含 manifest `free_running` scope、
  多 hart boot 与 boot path 附加的 free-running scope）以及包含
  `ExternalDomain` 外部模拟器边界的运行标记 `replayable = false`；
- 全部 scope 为 deterministic、无 KVM/free-running、无外部适配器边界、且
  没有声明为非确定性的模型时 `replayable = true`；
- 未声明 `ModelDesc` 的组件 metrics 默认按 observed（`canonical = false`
  处理），只有显式声明 `ModelGuarantees::deterministic` 的模型才进入
  canonical 证据；
- 首个 canonical event 分歧输出 diff，而不只是 hash mismatch；
- 主 CLI 提供 `--replay <evidence.json>`（`rhetsim run <source> --replay
  ...`），与 `rhetsim-test` 共用同一 replay driver；可 replay 的 deterministic
  batch evidence 通过同一 batch 执行路径重跑，free-running/KVM/非确定性
  evidence 仍标记 `replayable=false` 并以 exit 3 skip；
- `control.command` timeline detail 与 evidence `commands` 记录命令参数
  （canonical JSON 百分号编码），replay 重新提交记录的 JSON 参数而不是
  `Null`；含空格的命令名（`ip list`、`slot plug`、`component add`）按
  规范字段分隔解析；session replay 保留 IP session 与 startup `ip.loaded`
  事件；
- 事件驱动 replay / snapshot replay 留以后。

## 8. Evidence 生命周期（EL1）

- 运行期间 canonical timeline 和 logs **append-only** 写入 run dir。
- session/monitor 路径在 shutdown 时先 finish boot hooks 与 boot verdict，
  再生成 `evidence.json` + `report.md` + `metrics.json` + `checker.json`，
  用 temp + fsync + rename **原子落盘**；batch 路径在 `execute` 完成后同样
  经 Session evidence 写出完整 bundle。
- 崩溃/abort：
  - 保留 partial timeline/logs；
  - `evidence.json` 标记 `complete = false`；
  - 不参与 replay。
- `stop` 不落最终 evidence（Session 还活着）；resume 后继续 append；
  shutdown 才 finalize。
- 自动 finalize 失败（如写权限/IO 错误）时置 `exit_code=1`、保存
  `evidence_error`、发 `session.error` 事件并记录错误日志；显式
  `finalize_evidence` 仍向调用方返回 `Err`。
- monitor `evidence` 能读 complete/partial。
- digest 只对 complete evidence 做 replay 比较。

## 9. Gates 与 CI（G1）

独立 gate + `a6-closeout` 聚合：

### 9.1 a6-closeout

步骤：

1. status / verify-lock / source-pin；
2. fmt / clippy；
3. workspace tests；
4. 依赖规则；
5. 定向测试：evidence / replay / coverage / multi-instance / conformance；
6. 平台回归：boot、dc-1、em-1 等（缺资产 `skipped + partial`）；
7. 输出 `steps.tsv`、`exit_criteria`、JSON/MD、digest。

复用 a5 的 run_step / steps.tsv / exit_criteria / digest /
`--allow-partial` / `--no-build` / source-pin。

### 9.2 独立 gate

- **evidence**：校验 schema v1、SHA-256、`complete`、`replayable`；
  对 deterministic 实例重跑并比较 canonical digest。
- **replay**：确定性重跑匹配、timeline/inputs 首个分歧 diff、
  partial/non-replayable skip（exit 3）与篡改证据拒绝。
- **coverage**：解析覆盖矩阵；P0 无 `✗`，P1 有明确计划。
- **multi-instance**：参考实例集启动并检查 evidence bundle。
- **conformance**：沿用 A3/A4，覆盖 L1 + cross_model + 模型证据准入
  （`models` 用例对高 fidelity 声明校验 `ModelEvidence`，IP install 共用）；
  `cross_model` 按 `docs/design/cross-validation.md`（`A2-CV1`）校验
  canonical MMIO/IRQ/DMA 事件序列、guarantee 消费与 `ModelTolerance` 偏差包络；
  conformance 阶段复用 kit 比较逻辑，`rhetsim-control` 提供可复用的
  `CrossModelChecker`（finding → `Violation`/`CheckerBundle`）并接入
  `--cross-model` 多趟运行（unit 维度观测、执行模式规则区分、Fail 模式
  evidence、每趟 metrics 快照），见 `docs/design/cross-validation.md`。

### 9.3 CI 分层

- 每变更（CI）：unit / L1 / L2（`cargo test --workspace`）、静态门禁与
  ISA/Spike difftest job；
- closeout（`./run.sh test a6-closeout`，本地或受管 runner）：L3 + 平台
  回归 + evidence/replay/coverage/multi-instance/conformance 五项 gate。

## 10. 可观测范围（O1）

A6 v1 范围：

- domain 树内省（`--list-domains --tree`）；
- 逐组件 metrics（MT1）；
- canonical 因果 trace：控制/拓扑/IRQ/MMIO + correlation id（TL1）；
- evidence/replay/gates（EV1/DG1/RP1/EL1/G1）。

声明/test double：

- PMU / RAS / error injection：只做接口/声明/test double；
- 明确标注不是完整硬件模型；覆盖矩阵标 `◐`；
- 完整 TCG 指令 trace 属于 observed/可选。

## 11. Exit criteria

| ID | 标准 |
|---|---|
| `evidence_bundle` | 每次完整 run 产出 schema v1 bundle + SHA-256；crash/abort 有 partial 且 `complete=false` |
| `canonical_determinism` | deterministic 实例重跑后 canonical digest/timeline 一致；KVM/host-driven `replayable=false` |
| `checker_gate` | `Fail` violation 让 run/evidence 失败；`Warn` 记录但 pass；`Off` 不检查 |
| `metrics_contract` | model family 的 canonical metrics 出现在 evidence；observed 不进 digest |
| `model_evidence` | 非 Functional/时序模型带合法 `ModelEvidence`；`cycle_accurate` 需 `rtl_cosim`/`silicon`；conformance 与 IP install 拒绝无证据声明 |
| `cross_model` | 同 unit 跨 fidelity 的 canonical MMIO/IRQ/DMA 序列（仅确定性执行）与 invariant metrics 一致（按 guarantee 消费）；非 invariant metric 落在声明 tolerance 内；conformance 与 `--cross-model` 运行时入口均接入，Fail 模式落盘 evidence |
| `gates` | `a6-closeout` 聚合 evidence/replay/coverage/multi-instance/conformance；CI 运行 unit/L1/L2 与针对性门禁，完整 a6 gate 在 closeout 运行 |
| `coverage_matrix` | P0 无 `✗`；P1 有明确计划；PMU/RAS/error injection 标 `◐` |
| `observability` | domain tree 可查询；canonical 因果 trace 带 correlation id；PMU/RAS/error injection 有接口/test double |
| `multi_instance` | 参考实例集能启动并产出可校验 evidence；缺资产 `skipped + partial` |
| `closeout` | `./run.sh test a6-closeout` 结果 `passed` + digest + steps.tsv/exit_criteria |

## 12. 决策索引

| ID | 决策 |
|---|---|
| A6-EV1 | Evidence bundle 是一等产物，run dir 下统一 evidence/timeline/metrics/checker/logs/report |
| A6-TL1 | canonical timeline + observed trace 两层；canonical 进 digest |
| A6-DG1 | SHA-256 + canonical JSON；observed/host 排除；旧 FNV 逐步迁移 |
| A6-MT1 | metrics shutdown/on-demand；canonical 标记；observed 不进 digest |
| A1-ME1 | `ModelDesc` 携带 `ModelEvidence`；conformance/IP install 按 fidelity/guarantee 准入证据 |
| A2-CV1 | canonical 事件序列 + guarantee 消费 + `ModelTolerance` 偏差包络；conformance/control checker 共用比较契约 |
| A6-CK1 | checker Off/Warn/Fail；Fail 门禁；checker.json 进 evidence |
| A6-RP1 | v1 replay = 确定重跑 + digest/timeline 对比；KVM 不 replayable |
| A6-EL1 | timeline/logs 增量写；最终 evidence 原子落盘；partial 标记 |
| A6-G1 | 独立 gate + a6-closeout 聚合；CI 分层（CI 跑 unit/L1/L2 与针对性门禁，完整 a6 gate 在 closeout） |
| A6-O1 | domain tree/metrics/causal trace 落地；PMU/RAS/error injection 声明 `◐` |
| A6-EXIT | 第 11 节 exit criteria |
