# 运行时安全与源码卫生策略

> 状态：策略定稿 · 2026-12-18
>
> 本文记录运行时锁 poisoning 策略、插件 ABI `unsafe` 边界验证与热点源文件
> 拆分口径；对应 dev-platform 的 `scripts/lib/check_5a_invariants.py` 门禁。

## 1. 锁 poisoning 与错误处理

RhetSim 的运行时状态大量使用 `std::sync::Mutex`/`RwLock`。单个持有锁的
线程 panic 会 poison 锁；若后续访问使用 `.lock().unwrap()`/`.expect()`，
一次故障会扩散成整个模拟器的二次 panic；若使用 `.lock().ok()`/`if let Ok`
则会静默跳过关键段。统一策略是**恢复内层 guard**：

```rust
use rhetsim_core::sync::{CondvarExt, MutexExt, RwLockExt};

let mut guard = state.lock_or_recover();
let snapshot = config.read_or_recover().clone();
*slot.write_or_recover() = value;
let guard = cvar.wait_or_recover(guard);
let value = exclusive.get_mut_or_recover();
```

- 所有生产代码的 `Mutex`/`RwLock`/`Condvar` 必须经 `rhetsim_core::sync`
  的 `lock_or_recover`/`get_mut_or_recover`/`read_or_recover`/
  `write_or_recover`/`wait_or_recover`/`wait_timeout_or_recover`（扩展 trait
  或自由函数）访问，poison 通过 `PoisonError::into_inner` 恢复；
- 生产代码禁止 `.lock()/.read()/.write()/.get_mut()/.wait()/.wait_timeout()`
  后接 `.unwrap()`、`.expect()`、`.ok()`、`.map()`、`.map_err()`（包括
  跨行写法）；`unwrap_or_else(PoisonError::into_inner)` 是认可的手写恢复
  形式；
- 需要返回 `Result` 的接口不再把锁 poisoning 单独映射为错误：调用方总是
  获得可用的 guard，继续原有错误路径；
- `Condvar::wait`/`wait_timeout` 返回 poisoned guard 时用
  `wait_or_recover`/`wait_timeout_or_recover`（或 `into_inner()`）恢复；
  `Mutex::get_mut` 用 `get_mut_or_recover` 恢复；
- `AtomicMonitor::lock()`、`TimingCoordinator::lock()` 这类自带封装方法在
  内部统一调用 `lock_or_recover`，外部保持原有调用形式；
- 生产源码由 dev-platform `check_5a_invariants.py` 的 lock policy 检查
  （覆盖 `foundation/`、`simulator/`、`components/`、`entry/` 与 `tools/`，
  含 `get_mut`/Condvar 形式，并提供 `--self-test` 负例）；常规
  `./run.sh test sim`、`a6-closeout` 与 CI `source-gates` 都会执行该门禁。

## 2. 插件 ABI `unsafe` 边界与测试

动态插件 v1 是受信任的 in-process 原生代码（见
[`../architecture/component-kit-abi.md`](../architecture/component-kit-abi.md)
§13），但 host 在所有 `unsafe` 解引用前必须做结构/边界校验：

- 校验 plugin/class/ops 的 `struct_size`、ABI major/minor、`ops.create` 与
  `ops.destroy` 非空、`classes` 指针非空、`class_count` 不超过
  `MAX_PLUGIN_CLASSES`（256）；ops 表先按原始字节读取并校验
  `struct_size`（至少为 v1 大小），再以非对齐拷贝转换为 `Option<fn>` 字段，
  null `create`/`destroy` 直接拒绝而不构造非法函数指针；class 表 stride
  不超过 `RH_MAX_CLASS_DESC_BYTES`（64 KiB），且 `class_count * stride`
  经过乘法溢出与 `isize::MAX` 校验；
- v1 role 掩码只接受 C 头 `RH_ROLES_SUPPORTED_V1` 定义的 4 项
  （MMIO device、IRQ source、DMA initiator、memory），保留位与扩展位
  拒绝；C 头与 Rust 常量由 `rhetsim-plugin-abi` 单元测试逐项校验一致；
- 校验 `RhStr`（插件名/版本、class kind/version、`config_schema`、
  `irq_ports`）长度不超过 `RH_MAX_TEXT_BYTES`（1 MiB），且非零长度时
  `data` 非空；UTF-8/空串在转换为字符串时拒绝；
- host 侧所有 entry/vtable 调用（entry、validate_config、create、
  realize、reset、mmio_read/mmio_write、mmio_size、destroy）用
  `catch_unwind` 隔离，捕获到的 panic 转成 `RH_ERR_PANIC`/`RhetError`；
  这只是 host 对 Rust 插件的防御层：插件仍必须在导出边界内捕获 panic，
  未使用 Plugin API 的插件若让 panic/unwind 或 C++ exception 跨 `extern "C"` 边界，
  宿主 `catch_unwind` 无法保护（属于 UB/abort），必须自行捕获或返回错误码；
- host 回调（`log`/`now_ns`/`trace_emit`/`dma_read`/`dma_write`/
  `irq_set`）通过 live `HostEnv` registry 解析 `userdata`，null/伪造/
  已释放指针不会被解引用，而是返回错误或忽略调用；同时校验 null/非法
  `RhStr`、超长文本/DMA 请求（`RH_MAX_DMA_BYTES` = 64 MiB）、
  buffer/地址范围溢出和越界 IRQ line；
- host 回调只写当前调用由 host 安装的 error buffer（TLS 记录）：传入的
  `err` 指针等于该 buffer 且容量不超过 `RH_MAX_ERROR_BYTES` 时写回错误码
  和消息，其他任意指针（含 `(RhErrorV1*)1` 这类伪造地址）保持不透明、只
  返回错误码，绝不解引用；
- host 只从自己传入的局部 error buffer 读取插件写入的 error message：
  指针不是该 buffer 或容量超过 buffer 长度时忽略内容并回退到默认诊断；
- 声明了 IRQ_SOURCE/`irq_ports` 的动态插件在 `realize` 时要求每个端口都有
  实际 IRQ 连接；缺失连接直接 fail-closed 返回 `RhetError::IrqNotFound`，
  未连接的 line 调用 `host_irq_set` 返回 `RH_ERR_IRQ`，不再静默忽略；
- plugin/class `version` 必须是严格 SemVer 2.0.0；ABI 兼容只由
  `abi_major`/`abi_minor` 决定（major 相等，plugin minor ≤ host minor）；
- Plugin API 的 `guard_*`/`unit_mut`/`HostUnit::from_raw` 对 null 参数、panic、
  不匹配的 `struct_size`/ABI 版本与 null userdata 返回错误，错误消息长度
  由 host buffer 截断到 capacity；`HostUnit` 调用 host 回调时以返回状态码
  为准构造 `PluginError`，不依赖插件本地 scratch error buffer 被写入。

安全测试分为三层：

1. `foundation/rhetsim-plugin-abi`：null/非法 UTF-8 字符串视图、错误消息
   截断、FFI 布局；
2. `foundation/rhetsim-plugin`：`guard_*` null 指针/panic、`HostUnit::from_raw`
   无效指针与 ABI 校验；
3. `tests/plugin/abi.rs`：C 插件 descriptor 截断、null class table、缺省
   create/destroy、非法 stride（过小/超过上限）、非法 UTF-8、重复 class、
   超大 class_count 拒绝，以及
   插件用非法参数/超长长度/溢出指针调用全部 host 回调、伪造 userdata/
   error buffer 字段与伪造 `err` 指针、非法 SemVer/ABI minor 不匹配与
   panic error code 的隔离测试；`tests/cli/plugin.rs` 另外覆盖未连接
   IRQ_SOURCE 插件在 realize 时 fail-closed。

## 3. 热点文件拆分

公开 API 与测试行为保持不变，拆分只按内部职责组织子模块：

| 原文件 | 拆分后 |
|---|---|
| `components/cpu/rhetsim-cpu-riscv/src/lib.rs` | `cpu/`、`isa/`、`engine/`、`system/` 子模块 |
| `simulator/rhetsim-manifest/src/pipeline/validator.rs` | `pipeline/validator/{boot,boundaries,units}.rs`（入口保留 `validator.rs`） |
| `components/cpu/rhetsim-cpu-x86/src/kvm.rs` | `kvm/{memory,regs,services,smp}.rs` |
| `simulator/rhetsim-control/src/session.rs` | `session/{commands,evidence}.rs`；测试在 `tests/unit/rhetsim-control/session/tests.rs` |
| `entry/rhetsim-cli/src/boot/platform.rs` | `boot/platform/{prepare,attach,hooks}.rs` |

新增实现应优先落到对应职责子模块，避免把生产逻辑继续堆回入口文件。

## 4. 门禁、skip 与 KVM runner

- `scripts/lib/check_5a_invariants.py`（dev-platform）检查：
  - 入口公共流程与共享 simulator 流程中的机器名隔离；
  - quick/manifest/scenario 来源等价与单一 `run_document -> execute`；
  - backend 选择经 unit/class `execution_backend()` 与 manifest 声明；
  - 每个组件注册 crate 均被 `rhetsim-builtin` 恰好链接一次（依赖 + `pub use`
    anchor + 唯一注册符号），并由 `rhetsim-builtin` 运行时测试复查 catalog；
  - 生产源码锁 poisoning 策略。
- 该脚本接入 `scripts/tests/sim.sh`、`a6-closeout.sh` 与
  `.github/workflows/build.yml` 的 `source-gates` job。
- **统一 skip 语义**：测试跳过统一经 `tests/support::skip(label, reason)`
  记录，打印 `RHETSIM_SKIP <label>: <reason>`，并在 `RHETSIM_SKIP_REPORT`
  指定的文件追加 `<label>\t<reason>` TSV 记录。设置 `RHETSIM_SKIP_ALLOW`
  （逗号分隔 label）后只允许显式白名单内的 skip，未列出的 label 直接 panic
  使测试失败；显式空值 `RHETSIM_SKIP_ALLOW=""` 禁止任何 skip。
  `scripts/check-skip-report.py` 校验报告与白名单（带 `--self-test` 负例）；
  rhetsim CI 的 `check` job 与 dev-platform `mttcg.yml` 设置
  `RHETSIM_SKIP_REPORT`/白名单并在测试后断言报告，托管 runner 上允许的
  KVM/外部资产 skip 必须逐项列出，新增或意外 skip 会失败。
- `isa.sh`/`difftest.sh` 与 rhetsim CI 的 `cpu-compliance` job 以
  `RHETSIM_SKIP_ALLOW=""` 运行 riscv-tests 与 Spike difftest，缺少规范测试
  资产或接线回退会直接失败，不再出现 skip-as-pass。
- KVM 测试在普通主机无 `/dev/kvm` 时仍可显式 skip；需要强制 KVM 校验时设置
  `RHETSIM_REQUIRE_KVM=1`，此时 `/dev/kvm` 缺失/不可访问会直接使测试与
  `x86-smoke.sh` 失败。GitHub 托管 runner 不提供 `/dev/kvm`，其 CI 白名单
  显式列出 KVM skip；x86 KVM smoke 及 `cli-x86_kvm`/`cli-monitor`/x86 组件
  集成测试在具备 `/dev/kvm` 的本地或受管主机以 `RHETSIM_REQUIRE_KVM=1`
  运行。ARM64 资产测试同理通过 `RHETSIM_REQUIRE_ARM64=1` 强制失败。

## 5. 环境变量、诊断与后台线程边界

- 集中登记：`rhetsim-core::diag::env` 列出全部有文档的 `RHETSIM_*` 开关与
  测试变量。运行时组件不再在热路径逐次查环境变量或直接 `eprintln!`；设备
  诊断统一走 `tracing` target（`rhetsim::virtio::*`、`rhetsim::pci`、
  `rhetsim::x86`、`rhetsim::slirp`、`rhetsim::jit`）。
- 旧调试开关兼容：`RHETSIM_VIRTIO_DEBUG`/`RHETSIM_X86_DEBUG`/
  `RHETSIM_INTX_DEBUG`/`RHETSIM_IOMMU_DEBUG`/`RHETSIM_SLIRP_DEBUG`/
  `RHETSIM_JIT_STATS` 由 CLI 启动时一次性映射为对应 tracing target 的
  DEBUG 过滤（`cli::logging::legacy_debug_targets_from`）；也可直接用
  `--log-level debug` / `--trace`。运行时库本身不读这些环境变量。
- 执行/时序开关：`RHETSIM_JIT_HOT` 保留为 `--jit-hot-threshold` 的兼容
  fallback（使用时会告警）；`RHETSIM_RVV_CENSUS` 是显式诊断文件输出。
  影响执行、时序或诊断输出的 `RHETSIM_*` 变量若被设置，会以规范化值
  （路径类只记 `set`，不写宿主绝对路径）进入 evidence `replay.env`。
- 后台线程生命周期：UART/console stdin reader、virtio-net socket/TAP
  reader/writer、slirp worker、x86 serial reader 等由组件或进程生命周期
  管理，使用 stop latch/有界队列在 Drop 或 shutdown 时停止；部分线程为
  detached/进程生命周期内回收（不阻塞 Drop join）。需要显式 join 的长期
  运行/嵌入场景按调用方 drop/shutdown 顺序保证；完整可 join 生命周期改造
  留待后续评审，不把未 join 线程视为数据丢失。
