# Manifest 组合与优先级（B2 / `B2-MC1`）

> 状态：当前契约 · 2026-12-20
>
> 本文是 RhetSim manifest 多层组合的唯一优先级事实源：文档形式、分层
> `machine → board → soc/device`、embedded provider 预设、scenario 包装与 CLI
> 覆盖如何合并，以及 validator 在每层的拒绝规则。作者面概念见
> `docs/architecture/platform-model.md` §2；场景 schema/判定语义见同文
> §2.1 与 `docs/design/control-plane.md` §8。

## 1. 文档形式（单一入口）

`rhetsim-manifest::loader` 在读入后先判定文档形式，再进入对应合并路径：

| 输入特征 | 形式 | 处理 | 拒绝规则 |
|---|---|---|---|
| 有 `schema_version` 或 `domains` | **expanded v2** | 直接解析/校验 `ExpandedManifest` | 同时出现 `units`/`templates` 顶层；与 `soc`/`board`/`devices`/`arch` 混用；边界/电源 grant 只允许在此形式 |
| 有 `soc`、`board`、`devices` 或 `arch`（TOML） | **layered** | 按字段解析 machine/board/SoC/device 组合并合并为 flat `Manifest`；支持文件、逻辑引用和内联表 | JSON 拒绝；machine 与 board 同时/都未指定 soc 拒绝（`arch` 可提供默认 CPU 平台） |
| 其余顶层 `units`/`buses`/`boot` | **flat author** | 直接校验 `Manifest` | 声明 `boundaries`/`power_grants` 提示需要 expanded v2 |

- 判定顺序：expanded 优先；expanded 与 layered 同时出现报错；
  未识别为上述形式时按 flat author 处理。
- flat author 经 `Expander` 包成 `schema_version = 2` 的 root Domain，
  `count` 展开为 `id[i]`，`templates/slots` 转 slot template；
  `expand_with_catalog` 再展开组件声明的 composite 子域。
- composite 展开递归至不动点：root 子域 id 保持 `unit.id`，嵌套子域使用
  单段 id（`"{parent_id}-{unit_id}"`，层级由 `parent` 字段表达），与已有
  域/boundary id 冲突时报错；展开深度上限 `MAX_COMPOSITE_DEPTH = 16`，
  自引用模板在达到上限时显式失败。已展开输入（同父同 id 子域）保持幂等。
- 手写 expanded v2 按原样使用；不重新进行 machine/board/soc 分层合并。

## 2. 分层 `machine → board → soc/device`（layered）优先级

声明位置由 `simulator/rhetsim-manifest/src/data/layers.rs` 固定。层由字段 role
决定而不是文件名：`board`/`soc`/`devices` 可写逻辑名、相对路径或内联 TOML
表；`arch` 用于选择内嵌 CPU 平台默认值。

| 字段/对象 | 生效来源与优先级 | 合并/拒绝规则 |
|---|---|---|
| `name` | **machine.name**（最高） | board/soc/device 的 `name` 只作各自层元数据，不覆盖输出 manifest name |
| `extends` | machine 可选：继承另一个 machine TOML | 当前文件的标量/boot 字段覆盖基文件；`devices`/`slots` 追加到基文件之后；检测 extends 循环与过深嵌套 |
| `arch` | machine 可选；`riscv64` / `x86_64` | 与解析出的平台/CPU 单元架构不一致报错；无 `board` 时用架构默认内嵌平台（`riscv64 → riscv-virt`，`x86_64 → x86-kvm`） |
| `board` / `soc` | 逻辑引用、相对路径或内联表 | `machine` 与 `board` 不能同时命名 SoC；内联 board 无 `soc` 时按 `arch` 叠加到内嵌 board 默认值 |
| `devices` | machine/board 列表：逻辑名或内联 device 表 | 设备层并入 manifest；`id` 相同项覆盖、新项追加 |
| `boot` | **仅 machine `[boot]`** | board/soc/device 层使用 `deny_unknown_fields`，不能声明 boot；boot 资产路径相对 machine 文件解析 |
| `profile` / `profile_file` | **仅 machine** | `profile_file` 需要同时有 `profile` selector；profile 文件 `name` 必须等于 selector；机器选择 profile 后 profile 数据嵌入 flat/expanded manifest |
| `scenario` | **仅 machine**（TOML 顶层 `[scenario]`） | board/soc 不接受 `scenario`；由 `rhetsim-control::ScenarioProvider` 读取，layered loader 忽略 |
| `isa` / `cpu_profile`（层元数据） | soc 与 board 都可声明；**必须一致** | 一方缺省用另一方；双方不同报错 `SoC and board layers disagree on '<field>'`；仅作兼容元数据保留，不注入 CPU unit，也不被平台解释或与 DTB 交叉校验 |
| CPU 单元 `cpu_type`/`isa` | **单元显式 config** | 原样保留，层 `cpu_profile` 不改写单元 config；profile 名称由 CPU 组件 class 的 `validate_config` 校验 |
| `units` / `templates` | **soc 在前，board 追加，device 最后** | 同 `id` 后出现项覆盖先出现项并移到该层末尾（声明顺序即最终设备顺序，影响 x86 PCIe root-port/GSI 分配）；新 `id` 追加；machine 无 units/templates |
| `slots` | **machine → soc → board → device** 串联 | 重复 slot/template id 由 validator 拒绝 |
| `buses` | **soc 在前，board 同 id 合并** | 见 §2.1；不同类型同 id 报错；内联 overlay 的同 id bus 直接覆盖 |
| 外部全量配置 | 外部 machine/board 已给出完整定义时以外部配置为准 | 不再用架构默认内嵌实例注入未声明单元；仅在缺项时按 `id` 补齐 |

合并优先级：**CLI 覆盖 > 外部配置文件（显式字段/同 id 项）> 对应架构的内嵌实例默认值**。
内嵌逻辑名来自 `simulator/rhetsim-manifest/src/data/embedded_platforms.rs`
（`platforms/cpu` 与 `platforms/device` 的编译期内容）。

### 2.1 Bus 同 id 合并规则

只有 id 相同且类型相同才合并；类型不同立即报错
`bus '<id>' is declared as both '<kind>' and '<kind>'`。

| Bus kind | 合并语义 |
|---|---|
| `mem` | `initiators` 取并集（保持首次出现顺序）；`overlap` 逻辑 OR；`targets` 按 soc→board 顺序拼接（validator 再检查范围/重叠） |
| `irq` / `reset` / `power` | `connections` 按 soc→board 顺序拼接 |
| `data` | `producers`、`consumers` 分别取并集 |
| `sync` | `participants` 取并集；`time_quantum_ns = max(soc, board)` |
| `interconnect` | `nodes` 取并集；`addr_mode` 不一致报错 `conflicting interconnect address modes` |

### 2.2 Validator 检查点

- flat/layered 合并后：`Validator::validate` 检查重复 unit/bus id、
  dangling 引用、bus 目标重叠等；带 catalog 校验时通过组件 class 的
  `validate_config` 校验 unit/template config（包括 CPU profile 名称）；
- layered 额外检查：machine/board/soc 路径与 schema、soc/board `isa`/
  `cpu_profile` 声明冲突；不解释 CPU profile，也不读取 DTB ISA；
- expanded v2：`Validator::validate_expanded` 检查域树/引用/边界/电源
  grant/slot 等；composite expansion 后再校验子域。
- 对应回归测试：`tests/manifest/topology.rs`
  （`layered_composition_order_and_merge_rules_are_frozen`、
  `layered_composition_conflicts_are_rejected`、layer 元数据与未知 profile
  延迟到组件校验的用例）、`tests/manifest/profile.rs`、
  `tests/manifest/expanded_load.rs`。

## 3. Quick provider 的 embedded 层

内置 `MachineProvider`（`riscv-virt`、`canmv-k230`、`x86-kvm` 等）把
`platforms/cpu/.../{machine,board,soc}.toml` 通过 `include_str!` 编译
进二进制，并由 `load_layered_from_strs` 走与文件 layered 完全相同的合并
规则。quick 模式没有全局无参数默认值：必须给出 `--arch`
（`riscv64`/`x86_64`，可映射到该架构默认 machine）或显式 `-machine`。
优先级：

1. **embedded machine/board/soc 层**：先按 §2 合并成相对完整的预设；
2. **provider 自身的构建/预设逻辑**（如 x86 bzImage 默认内存、composite
   machine unit 合成）：按 `Overrides` 调整该预设；
3. **不支持/未声明的 quick 选项** 由 provider 报错，不在 CLI 层分支。

embedded 文件与 `platforms/cpu/` 是源码级同构；quick 模式不会读取
另一套运行期 machine 拓扑。

## 4. Scenario 包装与 CLI 覆盖

`[scenario]` 是 manifest 之外的元数据层，不提供拓扑覆盖：

| 项 | 优先级（高 → 低） | 说明 |
|---|---|---|
| `run_time_ns` | CLI `--run-time`/`--time`（及 x86 `--boot-timeout` 映射） → `[scenario.run].run_time_ns` → 模式默认（generic 10 µs / x86 bzImage 10 s） | `--run-time` 与 `--boot-timeout` 互斥；scenario 默认仅在无 CLI 时生效 |
| `quantum_ns` | CLI `--quantum` → `[scenario.run].quantum_ns` → 模式默认 | |
| `max_reboots` | CLI `--max-reboots` → `[scenario.run].max_reboots` → 0 | |
| `markers` | `[scenario].markers`（仅见 §2.1 判定语义） | 只作为 console 检查点事件，不覆盖停止条件 |
| `ips` | `[scenario].ips`（必需 `name@version`）+ 启动 `--ip` 列表 | 缺失版本在 realize 前拒绝；证据 `ips.loaded` 记录实际版本/digest |
| 拓扑/boot 资产 | scenario 文件内的 manifest | `[scenario]` 不含拓扑字段；CLI `-m`/`-smp`/`-cpu`/`--kernel` 等由 provider/overrides 处理 |

Manifest/CLI 覆盖顺序（`entry/rhetsim-cli`）：

1. 解析 source（quick/scenario/manifest）得到 `ManifestDocument`；
2. `frontend::apply_document_overrides` 依次应用：
   - `--fidelity`：设置所有 unit/template fidelity；
   - `--fidelity-for kind=level`：按 kind 覆盖上一步（对同 kind 优先于
     `--fidelity`）；
   - `--kpu-model` / `--ai2d-model`：仅匹配 catalog 中
     `behavior.model_family` 对应 family 的 unit/template，只映射到
     `FidelityRequest`（`functional` → `Functional`；其余按 unit config 的
     `timing_profile`：`accurate`/`approximate` → `Accurate`，其他 →
     `Balanced`），不再写 `config.model`，并输出 deprecated warning 提示改用
     `--fidelity-for`；
3. 需要 boot 时，`RunPreparation` 在 expand 后的 root 上应用
   `apply_boot_overrides`（`-m` 改 DRAM/bus target、`--sd-image`、legacy
   virtio 规范化；`--virtio-blk` 仅在 manifest 未声明 virtio-blk 时作为
   fallback 生成单元）；
4. Realizer 按最终 manifest 的声明构建 Domain/Scope/Boundary，CLI 不做
   machine-specific 分支。

## 5. 失败即显式（不静默回退）

- 同一 bus id 跨层不同类型、interconnect `addr_mode` 冲突、soc/board
  声明冲突、未知/不匹配的 arch 或逻辑引用、重复 unit/slot/bus id、
  expanded/layered 混用均在加载/校验阶段报错；配置与内嵌默认值中的
  同 id unit 按后者覆盖合并，不报重复；
- 显式 fidelity level（非 preset）不在 class 支持列表时直接报错；preset
  (`fast`/`balanced`/`accurate`) 可降级到最近支持级别并记录 warning
  （`rhetsim-realizer::resolve_fidelity`）；
- scenario `schema_version != 1`、非法/重复 marker 或非法 `ips` 格式、
  缺失待加载 IP 版本均在运行前失败；
- 校验警告（如 Passive 域声明 boot 资产不可运行）保留在 `ValidationReport`
  与 CLI 输出，不静默升级为执行。
- manifest 输入结构 fail-closed：`Manifest`、`BusDesc`（含各 bus 变体字段）、
  `MemTargetDesc`、`IrqConnectionDesc`、`ResetConnectionDesc`、
  `PowerConnectionDesc`、`CountSpec`、`BootDesc`/`BootStep` 以及
  expanded/layered/profile 结构均启用 `deny_unknown_fields`，拼错字段在解析期
  报错；flat scenario 顶层 `[scenario]` 表由 `Manifest.scenario` 接受并由
  `ScenarioProvider` 单独解析，不进入 manifest 拓扑。
- 语义校验错误在加载路径带源位置：`file:line: <message>`；layered 错误定位到
  实际声明的 layer 文件，in-memory 文档使用 `<manifest>:line`。
- Realizer fail-closed：未知 unit kind、IRQ 连接缺少 `irq` 行号、目标不暴露
  `IrqSink` 或源没有 IRQ source port、MemBus 目标未注册或映射失败（重叠/溢出等）
  均返回错误并中止 realize，不再退化为 warning 或静默跳过。
- 层 `isa` / `cpu_profile` 只作兼容元数据并做一致性检查，不注入 CPU unit
  config；CPU profile 名称只由 CPU 组件 class 的 typed config/validator 校验。

## 6. 决策索引

| ID | 决策 |
|---|---|
| B2-MC1 | 冻结 document form → layered（machine/board/soc）→ embedded provider → scenario/CLI 覆盖的唯一优先级与 bus 合并规则；validator 回归覆盖于 `tests/manifest/topology.rs` 与 `tests/cli/test_driver.rs` |
| FAIL-CLOSED | 输入结构 `deny_unknown_fields` 全覆盖、语义 diagnostics 带 `file:line`、Realizer 未知 kind/漏 IRQ/map 失败为硬错误；回归覆盖于 `tests/manifest/topology.rs`、`tests/manifest/realize.rs`、`tests/manifest/child_domains.rs` 与 validator unit tests |
