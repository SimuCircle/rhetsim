> [中文版](./README.zh-CN.md)

---

# RhetSim

[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](./LICENSE)
[![Rust](https://img.shields.io/badge/rust-1.88%2B-orange.svg)](./Cargo.toml)
[![CI](https://github.com/hetworld/rhetsim/actions/workflows/ci.yml/badge.svg?branch=dev)](https://github.com/hetworld/rhetsim/actions/workflows/ci.yml)

RhetSim is an open-source heterogeneous hardware simulation framework written in Rust. It enables mixed-ISA platform simulation through a declarative Manifest system, pluggable execution backends, and a QEMU-compatible interface layer.

## Features

- **Heterogeneous multi-ISA** — Simulate ARM, RISC-V, and x86 cores side by side in a single platform
- **Declarative platform description** — Define complete hardware topologies in JSON/TOML Manifest files; no code changes required to swap components
- **Pluggable execution backends** — Functional interpreter, Cranelift JIT, opt-in MTTCG and KVM acceleration today; Timing and RTL co-simulation interfaces are on the roadmap
- **Bus contracts** — Memory, IRQ, and Sync buses are wired at runtime; PCIe is implemented by the PCI host-bridge component; Data, Reset, Power, and Interconnect bus types are experimental declaration/API placeholders (not yet wired to the runtime)
- **QEMU-style interface** — QEMU-compatible command line plus a minimal local QMP compatibility frontend; not yet a drop-in libvirt/virt-manager replacement
- **Open and extensible** — Component crates self-register; adding a new hardware model requires no changes to the framework core

## Current status

The `dev` line is exercised end to end by
[rhetsim-dev-platform](https://github.com/hetworld/rhetsim-dev-platform):

- **RISC-V** — OpenSBI + Linux boots with 1, 2, 4 or 8 harts on the interpreter
  or JIT; 4/8-hart configurations use opt-in MTTCG with a divided virtual
  clock. CPU profiles cover `virt`, `u74`, `c908` and `c908v` (T-Head C908 with
  RVV), and layered SoC/Board/Machine manifests are supported.
- **x86-64** — The KVM backend boots a Linux bzImage or flat payload with ACPI,
  a PCIe root complex and modern virtio-pci (blk, net, console, rng), MSI-X/INTx,
  raw/qcow2 disks and socket/TAP networking.
- **Heterogeneous SoC** — A PCIe endpoint (`1af4:5256`) embeds a 4-hart RISC-V
  SoC that can boot its own OpenSBI/Linux and serve virtio-blk through an inner
  Linux dataplane. virtio-iommu + ACPI VIOT provide IOVA translation, and host
  Linux can drive the function through the vDPA subsystem (`vp_vdpa` +
  `virtio_vdpa`). The inner UART accepts host keyboard input.
- **GPGPU** — A functional SIMT prototype executes RV64I kernels over MMIO/VRAM
  and passes its unit/runtime tests. PCIe end-to-end integration and a GPU
  software stack are not implemented.

## Getting Started

**Prerequisites**

```bash
# Rust toolchain 1.88 or later
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
rustup update stable
```

**Build**

```bash
git clone https://github.com/hetworld/rhetsim.git
cd rhetsim
cargo build --workspace
```

**Boot Linux on RISC-V**

Install the RISC-V cross-compilation toolchain:

```bash
# Ubuntu/Debian
sudo apt install gcc-riscv64-linux-gnu

# Arch Linux
sudo pacman -S riscv64-linux-gnu-gcc
```

Build OpenSBI firmware:

```bash
git clone https://github.com/riscv-software-src/opensbi.git ../opensbi
cd ../opensbi
make CROSS_COMPILE=riscv64-linux-gnu- PLATFORM=generic FW_JUMP_ADDR=0x80200000
cd -
```

Build the Linux kernel (the reference config is maintained by the
rhetsim-dev-platform checkout at `env/configs/linux/rv64imac_defconfig`):

```bash
git clone --depth 1 --branch v6.1 https://git.kernel.org/pub/scm/linux/kernel/git/stable/linux.git ../linux-6.1
cd ../linux-6.1
cp /path/to/rhetsim-dev-platform/env/configs/linux/rv64imac_defconfig .config
make ARCH=riscv CROSS_COMPILE=riscv64-linux-gnu- -j$(nproc)
cd -
```

The device tree blobs (`riscv-virt*.dtb`) are already included in the repo.

Start the simulator:

```bash
# Quick start — uses ../opensbi and ../linux-6.1 by default
./run.sh

# Or specify paths explicitly
./run.sh --firmware /path/to/fw_jump.bin --kernel /path/to/Image

# Non-interactive batch mode
./run.sh --batch --steps 100000000
```

You can also override default paths via environment variables:

```bash
RHETSIM_FIRMWARE=/path/to/fw_jump.bin RHETSIM_KERNEL=/path/to/Image ./run.sh
```

**Scenario / manifest run path**

`rhetsim` is the unified CLI entry. It runs a scenario or manifest directly:

```bash
rhetsim run ./manifest.toml
rhetsim run demo                        # ./scenarios/demo.toml or $RHETSIM_SCENARIOS/demo.toml
rhetsim run ./scenario.toml --dry-run   # validate and print the boot plan
```

- A scenario file is a regular manifest TOML (flat, layered or expanded v2)
  with an optional `[scenario]` table. It carries demo metadata
  (`description`, `markers`) and optional default run options:

  ```toml
  [scenario]
  schema_version = 1
  description = "demo scenario"

  [scenario.run]
  run_time_ns = 1000000
  quantum_ns = 100000
  ```

- On a terminal `run` defaults to interactive execution; pipes and CI default
  to batch. Override with `--batch` or `--monitor stdio`. Platform sessions on
  a terminal use the stdio user monitor (`status`, `list`, `run`, `stop`,
  `shutdown`, `console`, `evidence`, `logs`, `help`); `Ctrl-A c` switches
  between the guest console and the monitor, and `--dev-monitor unix:<path>`
  exposes the developer socket. Firmware-boot manifests keep the existing
  interactive guest console and batch behavior.
- `--dry-run` only resolves/validates the source and prints the boot plan.

**Quick mode (QEMU-style)**

For the common "boot a Linux image" case, the CLI builds the platform from
QEMU-style flags and generates a matching DTB from the manifest:

```bash
rhetsim -machine virt -cpu virt -m 64M -smp 2 \
  -bios fw_jump.bin -kernel Image -initrd initramfs.cpio \
  -append "console=ttyS0 earlycon=sbi" -nographic
```

- `-machine` presets: `virt` (default, CPU `virt`), `k230` (CPU `c908` /
  `c908v`) and `visionfive2` (CPU `u74`).
- `-cpu`, `-m` and `-smp` override the preset. `-smp` must match the kernel's
  `CONFIG_NR_CPUS` (the provided kernel boots two harts).
- The DTB is generated from the resulting manifest. Use `--print-dtb` to inspect
  the DTS, `--dtb-out <path>` to write it, or `-dtb <path>` to boot a supplied
  DTB instead; `-append` patches its `/chosen/bootargs`.
- `--print-manifest` prints the flat TOML when you want to move to
  manifest/topology mode. Manifest mode is unchanged:
  `rhetsim <manifest.toml> [options]`.
- `-nographic` is currently equivalent to `--batch` (non-interactive UART
  output); this differs from QEMU, where it only disables the graphical
  display. Use `--batch` as the normative non-interactive flag for scripts and
  CI. See [docs/guides/quick-mode.md](./docs/guides/quick-mode.md).
- Run `rhetsim --help` for user options, `--help-all` for developer and
  test hooks, or `--help <topic>` for one section. `--version` prints the
  version, build commit and simulator pin, and `--list-machines [--json]` lists
  the quick machines with aliases, default CPUs and descriptions. Help and
  version write to stdout; usage errors exit 2 and runtime failures exit 1.

x86-64 guests use the KVM backend instead:

```bash
rhetsim -machine x86-kvm -kernel vmlinuz -initrd initramfs.cpio \
  -m 512M -smp 2 --boot-timeout 30 \
  -append "console=ttyS0 earlycon=uart8250,io,0x3f8,115200n8 nokaslr" \
  -nographic
```

`-machine x86-kvm` requires an x86_64 host with `/dev/kvm`; it boots Linux
bzImages or flat real/protected/long-mode payloads and models ACPI, a PCIe root
complex and virtio-pci devices. See [docs/guides/quick-mode.md](./docs/guides/quick-mode.md).

**CPU profiles**

RISC-V CPU units select a profile with `cpu_type` in the platform manifest:

| `cpu_type` | Extensions | Use |
|---|---|---|
| `virt` (default) | every implemented standard extension, including F/D | Generic standard profile; grows with new extensions; works with the `rv64imac` soft-float and lp64d FP userlands given a matching kernel config |
| `u74` | RV64GC + Zba/Zbb + Sscofpmf | SiFive U74 alignment |
| `c908` | RV64GC + B, CMO/vmem, Sstc, Sscofpmf, Smepmp, XThead vendor extensions | T-Head C908 (aligned with QEMU `thead-c908`) |
| `c908v` | `c908` + RVV 1.0 (128-bit) | K230 big core; partial vector subset, unsupported encodings trap (QEMU `thead-c908v`) |

Reference machines live under `platforms/cpu/embedded/` (`riscv-virt`,
`canmv-k230`, `visionfive2`, `c908`) and `platforms/cpu/server/` (`x86-kvm`).
Device project board/SoC layers live under
`platforms/device/` (GPGPU `sagora`, DPU `sapphire`); host machine
combinations such as `x86-kvm-dpu` live in dev-platform instances and compose
the embedded CPU platform and device project by logical name (or inline
layers).
Each layered machine directory keeps its SoC profile under `soc/`. The
`dc2-ap-scp`, `dc3-cxl`, `chiplet-d2d` and `em2-mcu-soc` declaration-only
manifests live under `tests/fixtures/manifests/` as validation fixtures
(validated and listed, not booted as full machines).
`virt` advertises F/D, but the reference kernel config sets
`CONFIG_FPU=n`; enable FPU in the kernel and use an lp64d userland to run
floating-point code.

**Layered topology**

Flat manifests keep working, and a machine directory can instead compose a
board (which contains its SoC) with a boot description:

```toml
# platforms/cpu/embedded/riscv-virt/machine.toml
name = "riscv-virt"
board = "board.toml"

[boot]
dtb = "soc/riscv-virt.dtb"
```

`board.toml` names the SoC it contains (`soc = "soc/riscv-virt.toml"`); the
loader merges machine, board and SoC into the same flat manifest and validates
duplicate ids, dangling bus references, overlapping memory maps, the SoC CPU
profile and the DTB `riscv,isa` string. Layered reference machines live in
`platforms/cpu/{embedded,server}/<machine>/`; each has its own board and
`soc/` directory. Device projects under `platforms/device/<project>/` declare
board and `soc/` layers without a machine layer. Generate a flat manifest from
a machine with
`rhetsim <machine.toml> --flatten`. Schema-v2 domain reference manifests
are listed in [`platforms/README.md`](./platforms/README.md).

**Heterogeneous RISC-V PCIe endpoint**

The x86 KVM machine can attach a PCIe endpoint (`1af4:5256`) containing a
4-hart RISC-V SoC. With a prepared inner OS bundle it boots OpenSBI/Linux
inside the endpoint and exposes a virtio-blk function to the outer x86 Linux:

```bash
rhetsim -machine x86-kvm -kernel vmlinuz -initrd rootfs.cpio \
  -m 512M -smp 2 --riscv-soc --inner-os /path/to/m5d-bundle \
  --riscv-soc-virtio-inner --riscv-soc-iommu \
  --inner-uart-log inner-uart.log --inner-uart-input inner-uart.in \
  -nographic
```

| Flag | Meaning |
|---|---|
| `--riscv-soc` | Attach the heterogeneous PCIe endpoint with a 4-hart RISC-V SoC |
| `--inner-os <dir>` | Boot the inner OpenSBI/Linux bundle (`fw_jump.bin`, `Image`, `inner.dtb`, `initramfs.cpio`) |
| `--inner-uart-log <path>` | Write the inner SoC UART to a file (default: stdout) |
| `--inner-uart-input <fifo>` | Feed host keyboard bytes to the inner UART (needs `--inner-os`) |
| `--riscv-soc-virtio-blk` | Attach the endpoint virtio-blk function backed by SoC SRAM |
| `--riscv-soc-virtio-inner` | Run endpoint block I/O through the inner Linux service |
| `--riscv-soc-iommu` | Attach virtio-iommu + ACPI VIOT and translate endpoint DMA |
| `--riscv-soc-vdpa` | Hand the endpoint to host Linux vDPA (implies inner + iommu) |

The inner console is interactive when `--inner-uart-input` points at a FIFO the
host writes; `--inner-uart-log` mirrors its output. Manifest mode uses the
matching `riscv_soc`, `riscv_soc_inner_os`, `riscv_soc_inner_uart_log`,
`riscv_soc_inner_uart_input`, `riscv_soc_virtio_blk`, `riscv_soc_virtio_inner`,
`riscv_soc_iommu` and `riscv_soc_vdpa` keys. See
[docs/guides/quick-mode.md](./docs/guides/quick-mode.md) for constraints and the vDPA setup.

CLI options:

| Option | Description |
|--------|-------------|
| `--batch` | Normative non-interactive mode (UART output goes to stdout) |
| `--steps <n>` | Max instruction steps for a non-interactive firmware boot (default: 100000000) |
| `--run-time <ns>` | Platform/manifest simulation budget in nanoseconds (alias `--time`; default 10000, or 10000000000 for x86 bzImage) |
| `--quantum <ns>` | Scheduler/monitor quantum in nanoseconds (default 1000000, or 100000000 for x86 bzImage) |
| `--boot-timeout <s>` | x86 KVM boot deadline in seconds; mapped to `--run-time` |
| `--dry-run` | Validate a `rhetsim run` source and print its boot plan |
| `--help`, `--help-all [topic]` | User help, or all help including developer/test hooks |
| `--version` | Version, build commit and simulator pin |
| `--list-machines [--json]` | List quick machines (aliases, default CPU, description) |
| `--firmware <path>` | Override firmware binary path |
| `--kernel <path>` | Override kernel image path |
| `--dtb <path>` | Override device tree blob path |
| `--uart-log <path>` | Write UART output to a file instead of stdout |
| `--log-level <level>` | Simulator log level: `error`, `warn`, `info` (default), `debug`, `trace` |
| `--log-file <path>` | Write simulator logs to a file (default: stderr) |
| `--trace <items>` | Execution trace categories: `exec,cpu,jit,int,plic,clint,uart,loader,all` |
| `--trace-file <path>` | Write execution trace to a file (default: stderr) |
| `--list-units` | List available hardware unit kinds |

Both ELF and raw binary formats are auto-detected. ELF files are loaded by their PT_LOAD segments with the entry point extracted automatically.

Time budgets use explicit units and route-specific modes: `--steps <n>` bounds
non-interactive firmware boots (instructions, default `100000000`); Platform
runs use `--run-time <ns>` (alias `--time`, default `10000` ns = 10 µs, or
`10000000000` ns = 10 s for x86 Linux bzImage manifests) and `--quantum <ns>`
(default `1000000` ns = 1 ms, or `100000000` ns = 100 ms for x86 bzImage);
x86 KVM runs accept `--boot-timeout <s>` as a seconds-based alias for
`--run-time`. Scenario `[scenario.run]` values supply defaults and CLI flags
override them; interactive monitors have no time limit unless set. See
[docs/guides/quick-mode.md](./docs/guides/quick-mode.md#time-budgets-and-exit-codes).

Exit codes: `0` success, `1` runtime/startup failure, `2` usage/argument error.
Errors go to stderr with a `rhetsim: error:` prefix.

**Test frontend (`rhetsim-test`)**

The `rhetsim-test` binary (`tools/rhetsim-test`) is built from the same shared
frontend library and option table as `rhetsim`; it is not part of the SDK
release assets. Test-only options are exposed by `rhetsim-test` only; `rhetsim` rejects them.

```bash
rhetsim-test run ./manifest.toml --batch \
  --report-json out/report.json --report-md out/report.md
```

`--report-json <path>` (alias `--report`) and `--report-md <path>` write
deterministic reports with an FNV-1a64 digest (no absolute paths or host
timestamps). Test exit codes are `0` pass, `1` fail/runtime, `2` usage and `3`
reserved for skip/partial. `rhetsim-test --help` includes its test hooks by
default. See
[docs/guides/quick-mode.md](./docs/guides/quick-mode.md#test-frontend-rhetsim-test).

### Output channels

Output is split into three independent channels, similar to QEMU:

| Channel | Content | Destination |
|---------|---------|-------------|
| Guest console | OpenSBI / Linux UART output | stdout, or `--uart-log <path>` |
| Simulator log | Boot layout, progress, warnings, errors | stderr, or `--log-file <path>` |
| Execution trace | Instructions, traps, PLIC/CLINT/UART events | off by default; `--trace` + `--trace-file` |

```bash
# Instruction trace to a file while the Linux console stays on the terminal
./run.sh --batch --trace exec,int --trace-file trace.log

# Verbose simulator log
./run.sh --log-level debug
```

`--trace exec` and `--trace cpu` disable the JIT so every instruction retires through the interpreter; this is accurate but slow. Use `--trace jit` to observe JIT basic-block execution instead.

## Documentation

Simulator documentation lives in [`docs/`](./docs/INDEX.md): architecture and
contracts under `docs/architecture/`, subsystem design decisions under
`docs/design/`, and guides under `docs/guides/`. Legacy design drafts are
archived under `docs/archive/legacy/`.

| Area | Document |
|---|---|
| Architecture overview | [`docs/architecture/overview.md`](./docs/architecture/overview.md) |
| Layering and dependencies | [`docs/architecture/layering.md`](./docs/architecture/layering.md) |
| Domain/ExecutionScope/Boundary contract | [`docs/architecture/domain-execution-boundary-contract.md`](./docs/architecture/domain-execution-boundary-contract.md) |
| Component/IP model and ABI | [`docs/architecture/ip-model.md`](./docs/architecture/ip-model.md), [`docs/architecture/component-kit-abi.md`](./docs/architecture/component-kit-abi.md) |
| Subsystem design | [`docs/design/`](./docs/design/) |
| Guides (including quick mode) | [`docs/guides/`](./docs/guides/) |
| Plans, live status, closeouts and history | `rhetsim-dev-platform:docs/README.md` |

## Project Structure

```
rhetsim/
├── foundation/              # Stable contracts and reusable mechanisms
│   ├── rhetsim-core/        # traits and abstractions, zero business deps
│   ├── rhetsim-kit/         # component model, boundaries, scope, power
│   ├── rhetsim-kit-macros/
│   ├── rhetsim-fdt/         # FDT tree, DTS printer and /chosen patcher
│   ├── rhetsim-tcg/         # TCG engine: frontend/backend traits, TB cache
│   ├── rhetsim-acpi/        # generic ACPI table container
│   ├── rhetsim-pci/         # PCI/PCIe contracts and root-complex support
│   ├── rhetsim-virtio-api/  # virtio backend/host/IOMMU contracts
│   ├── rhetsim-riscv-isa/   # shared RV64 instruction decoder (architecture-exclusive)
│   ├── rhetsim-plugin-abi/  # plugin C ABI v1 headers/types
│   ├── rhetsim-plugin-host/ # dlopen plugin loader and host adapter
│   └── rhetsim-plugin/      # Rust Plugin API (ABI v1)
├── simulator/               # Simulator product mechanisms
│   ├── rhetsim-manifest/    # declarative platform description, expander, validator
│   ├── rhetsim-realizer/    # Realizer/Platform, boot preparation, DTB/power runtime
│   ├── rhetsim-runtime/     # scheduler, SimClock, BootSequencer
│   ├── rhetsim-hotplug/     # hotplug controller, slots and lifecycle
│   ├── rhetsim-dtb/         # generic DTB container (DtbWriter/DtbOverlay)
│   ├── rhetsim-control/     # Request/MachineProvider/execute/Session
│   ├── rhetsim-ip/          # local IP packages, library and conformance gate
│   ├── rhetsim-component-conformance/ # component conformance harness
│   ├── rhetsim-external/    # external adapter RHEX protocol, transports, handshake
│   └── rhetsim-qemu-adapter/ # QMP wire types (local frontend in entry/rhetsim-cli)
├── components/              # Hardware component library
│   ├── cpu/                 # ARM, RISC-V, x86 KVM
│   ├── intc/                # GICv3, PLIC, CLINT
│   ├── memory/              # DRAM, SRAM, GDDR
│   ├── bus/                 # PCIe host bridge / ECAM
│   ├── io/                  # UART, DMA, Mailbox, I2C, media helpers
│   ├── virtio/              # virtio transport
│   ├── char/ net/ storage/  # virtio-console/rng, virtio-net/blk, disk images
│   ├── misc/                # composite accelerators, hotplug endpoint, K230/SiFive helpers
│   └── accel/               # AI2D, DPU, GPGPU, KPU, NPU and perf models
├── entry/                   # Product entry points
│   ├── rhetsim-cli/         # CLI entry (rhetsim)
│   └── rhetsim-builtin/     # built-in component registry
├── tests/                   # Unit/integration tests and fixtures (rhetsim-tests)
├── platforms/               # Reference platforms (cpu/device)
├── templates/               # component and plugin author templates
├── tools/                   # Test front-end and KPU VM runner (rhetsim-test, rhetsim-kpu-vm-run)
└── docs/                    # Technical documentation
```

Here `tools/` holds the simulator's test front-ends; the dev-platform
repository's `tools/` is optional maintainer tooling instead.

## Contributing

> 🚧 Contributing guidelines are coming soon. See [CONTRIBUTING.md](./CONTRIBUTING.md) for the current placeholder.

We welcome issues, discussions, and pull requests. The project follows standard Rust conventions enforced by `cargo fmt`, `cargo clippy`, and the dependency/architecture gates under `scripts/`.

## License

RhetSim is licensed under the [Apache License 2.0](./LICENSE).

Copyright 2026 OpenFunTech. RhetSim is developed in the
[HetWorld Community](https://github.com/hetworld); see [NOTICE](./NOTICE).
