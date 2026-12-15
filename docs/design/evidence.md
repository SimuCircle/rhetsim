# Evidence / 可观测 / 门禁（A6）

> 状态：设计决策与实现契约（A6 收口）· 2026-12-15
>
> 本文记录 A6 的决策与实现契约；实现记录与限制见 §14。
>
> 相关文档：`docs/design/cpu.md`、`docs/design/hotplug.md`、
> `docs/architecture/layering.md`、`docs/design/simulator-control-flow.md`、
> `docs/architecture/platform-model.md`、`rhetsim-dev-platform:docs/status/roadmap.md`（A6）。

## 1. 范围与目标

A6 的目标：把“验证与证据、可观测与调试”变成默认能力。

- 每次完整运行产出可校验的 **evidence bundle**；
- canonical timeline / digest 支持确定性 replay；
- checker 成为确定性门禁；
- evidence/replay/coverage/multi-instance/conformance 进入 CI/closeout；
- domain 树、metrics、canonical 因果 trace 可用；
- PMU/RAS/error injection 只做接口/声明/test double，明确标 `◐`。

## 2. Evidence bundle（EV1）

产品 Session 的 run dir（见控制面 P1）下：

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
- 现有 `report/pipeline` 是基础，扩展成 bundle，不另起一套；
- `shutdown` 落盘；支持 on-demand/partial；
- monitor `evidence` 读 bundle。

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
- evidence 记录 replay 输入：manifest/scenario digest、组件 pins、seed、
  backend、checker mode、关键 env；
- KVM/host-driven 标记 `replayable = false`；
- deterministic 一定 `replayable = true`；
- free-running/MTTCG 取决于 backend 声明；
- 首个 canonical event 分歧输出 diff，而不只是 hash mismatch；
- 事件驱动 replay / snapshot replay 留以后。

## 8. Evidence 生命周期（EL1）

- 运行期间 canonical timeline 和 logs **append-only** 写入 run dir。
- shutdown 时生成 `evidence.json` + `report.md` + `metrics.json` +
  `checker.json`，用 temp + fsync + rename **原子落盘**。
- 崩溃/abort：
  - 保留 partial timeline/logs；
  - `evidence.json` 标记 `complete = false`；
  - 不参与 replay。
- `stop` 不落最终 evidence（Session 还活着）；resume 后继续 append；
  shutdown 才 finalize。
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
- **conformance**：沿用 A3/A4，覆盖 L1 + cross_model。

### 9.3 CI 分层

- 每变更：unit / L1 / L2；
- closeout：L3 + 平台回归 + a6-closeout。

## 10. 可观测范围（O1）

A6 v1 落地：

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
| `gates` | `a6-closeout` + evidence/replay/coverage/multi-instance/conformance 进入 CI/closeout |
| `coverage_matrix` | P0 无 `✗`；P1 有明确计划；PMU/RAS/error injection 标 `◐` |
| `observability` | domain tree 可查询；canonical 因果 trace 带 correlation id；PMU/RAS/error injection 有接口/test double |
| `multi_instance` | 参考实例集能启动并产出可校验 evidence；缺资产 `skipped + partial` |
| `closeout` | `./run.sh test a6-closeout` 结果 `passed` + digest + steps.tsv/exit_criteria |

## 12. 未定项（实现时再定）

- `evidence.json` schema v1 的精确字段；
- canonical JSON 的数字/字符串规范化细节；
- timeline 事件分类与 correlation id 命名空间；
- replay CLI/命令形态与 diff 输出；
- metrics canonical 标记 vs ModelGuarantees 推导；
- checker violation code 注册表；
- coverage matrix 解析器；
- multi-instance 参考集与资产缺失策略；
- PMU/RAS/error injection 接口声明；
- a6-closeout 脚本与 gate 实现；
- FNV → SHA-256 迁移节奏。

## 13. 决策索引

| ID | 决策 |
|---|---|
| A6-EV1 | Evidence bundle 是一等产物，run dir 下统一 evidence/timeline/metrics/checker/logs/report |
| A6-TL1 | canonical timeline + observed trace 两层；canonical 进 digest |
| A6-DG1 | SHA-256 + canonical JSON；observed/host 排除；旧 FNV 逐步迁移 |
| A6-MT1 | metrics shutdown/on-demand；canonical 标记；observed 不进 digest |
| A6-CK1 | checker Off/Warn/Fail；Fail 门禁；checker.json 进 evidence |
| A6-RP1 | v1 replay = 确定重跑 + digest/timeline 对比；KVM 不 replayable |
| A6-EL1 | timeline/logs 增量写；最终 evidence 原子落盘；partial 标记 |
| A6-G1 | 独立 gate + a6-closeout；CI 分层 |
| A6-O1 | domain tree/metrics/causal trace 落地；PMU/RAS/error injection 声明 `◐` |
| A6-EXIT | 第 11 节 exit criteria |

## 14. 实现记录（非规范性）

A6 的实现、门禁、digest 与已知限制见
[a6-closeout](rhetsim-dev-platform:docs/memory/a6-closeout.md)。A7.2/A7.3a/A7.3b 追加的 IP / slot /
边界声明证据分别见 [a7-ip-package](rhetsim-dev-platform:docs/memory/a7-ip-package.md)、
[a7-dynamic-topology](rhetsim-dev-platform:docs/memory/a7-dynamic-topology.md) 与
[a7-external-boundaries](rhetsim-dev-platform:docs/memory/a7-external-boundaries.md)。
