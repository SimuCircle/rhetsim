# Quick Mode and DTB Generation

`rhetsim` has two entry points over the same manifest, validation and boot
path:

- **Manifest mode** — `rhetsim <manifest.toml> [options]` loads a flat
  manifest or a layered SoC/Board/Machine composition.
- **Quick mode** — QEMU-style flags select a `MachineProvider` preset in
  `rhetsim-control`, apply overrides to a manifest, generate/patch a matching
  DTB and run through the same `execute` path.

## Usage

```bash
rhetsim -machine virt -cpu virt -m 64M -smp 2 \
  -bios fw_jump.bin -kernel Image -initrd initramfs.cpio \
  -append "console=ttyS0 earlycon=sbi" -nographic --steps 200000000
```

| Flag | Meaning |
|---|---|
| `--arch <riscv64\|x86_64>` | required when `-machine` is omitted; selects the default machine for the architecture (`riscv64` → `riscv-virt`, `x86_64` → `x86-kvm`) |
| `-machine <virt\|canmv-k230\|visionfive2\|x86-kvm>` | preset; required unless `--arch` is given |
| `-cpu <profile>` | CPU profile; overrides the preset |
| `-m <size>` | DRAM size (`64M`, `128M`, `1G`, …; default 64M) |
| `-smp <n>[,sockets=<n>]` | hart count (default 2); `sockets=S` adds an S-socket cpu-map |
| `-bios`, `-firmware` | OpenSBI/firmware image |
| `-kernel`, `-initrd` | Linux image and initrd |
| `-dtb <path>` | external DTB (default: machine reference DTB, or generated when topology is overridden) |
| `-append <args>` | kernel command line |
| `-nographic` | non-interactive UART output |
| `--dtb-out <path>` | write the generated (or patched) DTB |
| `--print-dtb` | print the DTS and exit |
| `--print-manifest` | print the flat manifest and exit |

Existing runtime flags (`--steps`, `--run-time`, `--quantum`, `--uart-log`,
`--no-jit`, `--trace`, `--log-level`, …) are accepted unchanged.

### Non-interactive mode and `-nographic`

RhetSim's `-nographic` currently has the same meaning as `--batch`: it selects
non-interactive execution and writes guest UART output to stdout. This differs
from QEMU, where `-nographic` disables the graphical display but may keep the
serial console interactive. The historical RhetSim behavior is intentionally
unchanged so existing scripts keep working; use `--batch` as the normative
non-interactive flag for scripts and CI.

### Discovery and version

`rhetsim --help` prints user-facing options grouped by topic;
`--help-all` adds developer options and test hooks; `--help <topic>` shows one
section (`general`, `boot`, `devices`, `debug`, `fidelity`, `platform`, `x86`,
`test`, `inspection`; developer topics `test` and `inspection` require
`--help-all`). `--list-machines` lists the quick machines from the
machine-provider registry (name, aliases, default CPU, description), with
`--json` for scripts. `--version` prints the CLI version, build commit and
simulator pin. Help and version write to stdout and exit 0; usage/argument
errors write to stderr and exit 2; runtime/startup failures exit 1.

### Time budgets and exit codes

Time budget flags are route-specific and use explicit units:

| Flag | Unit | Default | Effective mode |
|---|---|---|---|
| `--steps <n>` | instructions | `100000000` | Non-interactive firmware boot (`-bios`/`[boot] firmware`); interactive firmware boot has no step limit. Ignored on Platform/manifest runs. |
| `--boot-timeout <s>` | seconds | follows `--run-time` | x86 KVM platform runs only; mapped to the `--run-time` budget and cannot be combined with `--run-time`. |
| `--run-time <ns>` (alias `--time`) | nanoseconds | `10000` (10 µs) for manifest/Platform runs; `10000000000` (10 s) for x86 KVM manifests (flat payloads and Linux bzImage) | Platform/manifest scheduler budget. `[scenario.run] run_time_ns` supplies a scenario default; CLI flags win. Interactive monitors have no time limit unless set explicitly. Ignored on firmware boot. |
| `--quantum <ns>` | nanoseconds | `1000000` (1 ms), or `100000000` (100 ms) for x86 Linux bzImage manifests | Scheduler/monitor quantum. `[scenario.run] quantum_ns` supplies a scenario default; CLI flags win. |

The manifest/Platform default of `10000` ns (10 µs) is preserved for
compatibility; pass `--run-time` (or a scenario default) for longer runs.

Exit codes are stable for `rhetsim`:

| Code | Meaning |
|---:|---|
| `0` | success |
| `1` | runtime or startup failure |
| `2` | usage or argument error |

Runtime and usage errors are reported on stderr with the `rhetsim: error:`
prefix.

## Run path and scenarios

The unified `rhetsim` binary adds the main run path:

```bash
rhetsim run ./manifest.toml
rhetsim run demo --dry-run
rhetsim run ./demo.toml --monitor stdio
```

A scenario file is a normal manifest TOML (flat, layered or expanded v2) plus
an optional `[scenario]` table:

```toml
[scenario]
schema_version = 1
description = "demo scenario"
markers = ["RHETSIM_INIT_OK"]

[scenario.run]
run_time_ns = 1000000
quantum_ns = 100000
max_reboots = 0
```

`[scenario.run]` supplies default run options; CLI flags override them.
Bare scenario names resolve from `$RHETSIM_SCENARIOS` (colon-separated
directories), `./scenarios/<name>.toml` and `./<name>.toml`; paths work
directly.

`run` chooses a terminal-dependent default: a TTY starts interactive (the
stdio user monitor for Platform manifests, or the existing interactive guest
console for firmware boots), while a pipe/CI starts batch. Use `--batch`,
`--monitor stdio` or `--dev-monitor unix:<path>` to override. `--dry-run`
only validates the source and prints the boot plan.

The stdio user monitor exposes `status`, `list`, `run`, `stop`, `shutdown`,
`console`, `evidence`, `logs` and `help` commands. `Ctrl-A c` toggles between
the guest console and the monitor; `console` switches to the guest console
from the monitor when one is attached.

## Test frontend (`rhetsim-test`)

`rhetsim-test` is built from `tools/rhetsim-test` and shares the same frontend
library and option table as `rhetsim`; it is not part of the SDK release
assets. Test-only options are exposed by `rhetsim-test` only; `rhetsim`
rejects them. The test binary provides deterministic reports:

```bash
rhetsim-test run ./manifest.toml --batch \
  --report-json out/report.json --report-md out/report.md
```

- `--report-json <path>` (alias `--report`) writes a deterministic JSON report;
  `--report-md <path>` writes a Markdown summary.
- Reports contain only execution metadata (`report`, `schema_version`,
  `manifest`, `source`, `route`, `checker`, `status`, `exit_code`, `executed`,
  `run_time_ns`, `quantum_ns`) and an FNV-1a64 digest over the compact
  canonical JSON with the digest fields removed (no absolute paths or host
  timestamps).
- Test exit codes: `0` pass, `1` fail/runtime, `2` usage, `3` reserved for
  skip/partial.
- `rhetsim-test --help` shows its applicable options including test hooks by
  default; `--help-all` remains accepted.
- Usage errors do not write a report; runtime failures write a `failed` report
  when possible; report write errors exit `1`.

## Device tree sources

1. **Machine reference DTB (preset default)** — each quick machine embeds
   the same DTB configured by its reference machine manifest. With no CPU,
   memory or SMP override, quick mode uses that DTB directly; at boot the
   platform patches `/chosen` and overlays missing component-described nodes
   without overwriting existing board properties.
2. **Generated (topology override or machine without a reference DTB)** —
   `rhetsim-realizer::system_desc` assembles the tree from the manifest: it
   adds generic root, `/memory` and `/chosen` nodes, then invokes each
   component class's `SystemDescriber` to contribute `/cpus`, `/soc` (CLINT,
   PLIC, UART with the manifest IRQ and register shift) and console
   properties. `-cpu`, `-m` and `-smp` change the manifest, so the device tree
   stays in sync.
3. **External (`-dtb`)** — used as the base tree. Quick mode checks it against
   the manifest: CPU count vs the configured CPUs, memory size vs the
   configured DRAM, and the presence of `/chosen/linux,initrd-start/end` when
   `-initrd` is used. At boot the platform patches `/chosen` (including
   `-append`), applies explicit memory overrides and overlays missing
   component-described nodes (`DtbOverlay`) without overwriting board
   properties.
4. **Embedded in firmware/kernel** — planned. OpenSBI built with
   `FW_FDT_PATH`, or a kernel with a built-in/appended DTB, will be able to
   take precedence over generated/external trees.

Precedence: external `-dtb` > machine reference DTB > generated.

## Generated nodes

| Node | Source |
|---|---|
| `/cpus/cpu@N` | `rhetsim-cpu-riscv` describer: one per CPU; `riscv,isa` from the CPU profile |
| `/cpus/cpu-map` | `rhetsim-cpu-riscv` describer: socketN/cluster0/coreN per socket when the CPU units declare one; absent otherwise |
| `/memory@base` | generic platform memory node from manifest `rhetsim-mem-dram` base/size |
| `/soc/clint@base` | `rhetsim-intc-clint` describer: per-hart software/timer interrupts |
| `/soc/interrupt-controller@base` | `rhetsim-intc-plic` describer: M/S contexts |
| `/soc/serial@base` | `rhetsim-io-uart` describer: IRQ/target from the manifest (reg-shift from config) |
| `/chosen` | generic platform scaffolding (bootargs, initrd placeholders) plus console describer (`stdout-path`) |

`--print-dtb` shows the generated DTS; `--dtb-out` writes the DTB so that the
printed manifest (`--print-manifest`) can be booted in manifest mode.

## CPU sockets

A `rhetsim-cpu-riscv` unit may declare `socket = <id>` in its `[units.config]`
(manifest mode). Either every CPU declares one or none does, and ids must be
contiguous from 0. When present, the `rhetsim-cpu-riscv` describer adds a
standard `/cpus/cpu-map`:

- multiple sockets → `cpu-map/socketN/cluster0/coreN`, with each core's `cpu`
  property pointing at its `cpu@N` phandle;
- a single socket → `cpu-map/cluster0/coreN`, the binding's canonical
  single-socket form;
- no `socket` keys → no `cpu-map`, and Linux keeps its flat fallback topology.

Linux maps this hierarchy to `physical_package_id` (socket), `cluster_id` and
`core_id`; the device-tree binding has no die level. Quick mode exposes the same
layout with `-smp <n>,sockets=<n>` (n must be divisible by sockets) and assigns
CPUs to sockets contiguously. Only socket grouping is modelled today: `cores=`
and `threads=` are rejected. A manifest-mode boot that passes an external
`-dtb` keeps that tree; regenerate the DTB (`--dtb-out`) to pick up the
cpu-map.

## x86 KVM mode

`-machine x86-kvm` runs x86 guests on `/dev/kvm` (x86_64 host only). The
`-kernel` argument accepts a flat payload or a Linux bzImage; bzImages use the
32-bit boot protocol, an in-kernel irqchip/PIT and minimal ACPI tables.

```bash
# 2-vCPU Linux bzImage with ACPI and an initramfs
rhetsim -machine x86-kvm -kernel vmlinuz -initrd initramfs.cpio \
  -m 512M -smp 2 --boot-timeout 30 \
  -append "console=ttyS0 earlycon=uart8250,io,0x3f8,115200n8 nokaslr" \
  -nographic

# Flat real-mode payload
rhetsim -machine x86-kvm -kernel payload.bin --mode real16 -nographic
```

- Flat payloads: `--mode real16|protected32|long64`, `--load-addr`, `--entry`,
  `--stack`.
- bzImages: `-smp 1..64`, `-initrd`, `-append`; ACPI is on by default and the
  kernel boots through the in-kernel irqchip and PIT.
- `--boot-timeout <s>` bounds an x86 KVM boot in seconds; it maps to the
  Platform `--run-time` budget (and cannot be combined with `--run-time`). When
  omitted, the bzImage `--run-time` default of 10 s applies. A guest that
  powers off through ACPI S5 stops earlier.
- `--max-reboots <n>` rebuilds the VM and reboots the guest up to N times on
  an ACPI reset (the default 0 ends the run). The console stdin queue and the
  UART log survive the reboot; disk images are reopened.
- `--virtio-blk <image>` attaches a raw or qcow2 disk image through a modern
  virtio-pci block device; repeat the flag to attach several disks. Raw
  images are written in place (non-empty, a
  multiple of 512 bytes); qcow2 images are opened read-only and guest writes
  go to a sibling `<image>.cow` overlay that persists across runs. An ext4
  rootfs image can boot without an initrd:
  `-append "... root=/dev/vda rw rootwait rootfstype=ext4 init=/init"`.
  `--virtio-net` attaches a virtio-net NIC.
  `--net-backend null` (default) drops all traffic; `loopback` feeds
  transmitted frames back into the RX queue; `socket-connect:HOST:PORT` and
  `socket-listen:HOST:PORT` exchange 32-bit length-prefixed Ethernet frames
  over TCP; `tap[:NAME]` uses a Linux TAP device (requires `CAP_NET_ADMIN`).
- `--virtio-console` attaches a single-port virtio-console (`/dev/hvc0`);
  guest output is mirrored to stdout and host stdin is delivered to the
  receive queue, so `console=hvc0` is interactive. `--virtio-rng` attaches a virtio-rng device
  backed by `/dev/urandom`; the guest needs its virtio-rng driver (built in or
  loaded as a module) to expose `/dev/hwrng`.
- `--uart-log` captures COM1 instead of stdout; `--max-exits` guards flat
  payloads.

Manifest mode declares a `rhetsim-cpu-x86` machine-core unit whose config only
carries CPU sizing (`harts`); boot assets and guest memory live in the domain
`[boot]` description. COM1, CMOS/RTC, PM timer, SMI, S5, reset, fw_cfg, the
KVM service and the PCI host are explicit ComponentClass units; the author
expander synthesizes them for domains that only declare `rhetsim-cpu-x86`,
while reference TOMLs list them directly. Virtio peripherals are separate
`*-pci` component units wired to the core over an IRQ bus:

```toml
name = "x86-kvm"

[boot]
route = "platform"
memory = { size = 536870912 }
kernel = "vmlinuz"          # bzImage, or a flat payload image
initrd = "initramfs.cpio"
append = "console=ttyS0 earlycon=uart8250,io,0x3f8,115200n8 nokaslr"
acpi = true
console = true

[[units]]
id = "cpu0"
kind = "rhetsim-cpu-x86"
backend = "kvm"

[units.config]
harts = 2

[[units]]
id = "virtio-blk0"
kind = "rhetsim-io-virtio-blk-pci"

[units.config]
host = "cpu0"
backend = "auto"            # file/auto detect raw vs qcow2 by magic; or memory
path = "disk.img"

[[units]]
id = "virtio-net0"
kind = "rhetsim-io-virtio-net-pci"

[units.config]
host = "cpu0"
backend = "loopback"        # null, loopback, socket-*, or tap[:NAME]

[[buses]]
kind = "irq"
id = "pci-irq"
[[buses.connections]]
from = "virtio-blk0"
to = "cpu0"
port = "irq"
irq = 16
[[buses.connections]]
from = "virtio-net0"
to = "cpu0"
port = "irq"
irq = 17
```

The same shape comes from the reference machine
(`platforms/cpu/server/x86-kvm` machine/board/SoC layers) or the
`x86-kvm` quick provider. Additional unit kinds are
`rhetsim-io-virtio-console-pci`, `rhetsim-io-virtio-rng-pci` and
`rhetsim-io-virtio-iommu-pci`; the iommu unit is named by the other
devices' `iommu` config. Expansion synthesizes an explicit
`TranslationDomain` boundary plus a `<unit>.dma` DmaPort for every
referencing device; expanded manifests must declare both explicitly. Relative paths resolve against the manifest
directory. KVM manifests default to `--run-time 10000000000` (10 s); bzImage
manifests also use `--quantum 100000000` (100 ms). Flat KVM payloads run in
bounded host slices tied to the scheduler budget, retaining the `VcpuFd` and
`max_exits` across slices and freezing on pause at step boundaries. Other
manifest/Platform runs keep the `--run-time 10000` (10 µs) and `--quantum
1000000` (1 ms) defaults unless overridden. `mode/load_addr/entry/stack` are flat-payload only; `harts`
sizes the bzImage guest (flat payloads run a single vCPU).

The model covers COM1 (16550 with IRQ4), the in-kernel PIC/IOAPIC/LAPIC and
PIT (declared by the `rhetsim-x86-kvm-service` unit), the ACPI PM timer/SMI_CMD,
S5 poweroff and the FADT reset register (0xCF9); these devices are explicit
ComponentClass units attached to the KVM host through the PIO contract. A PCI
host bridge unit with the legacy 0xCF8/0xCFC configuration mechanism and an
MCFG/ECAM window hosts modern virtio-pci devices (MSI-X) with 64-bit
BARs: virtio-blk over a raw image file
(persistent writes) or a qcow2 image (read-only base, persisted `<image>.cow`
overlay), both with `VIRTIO_BLK_F_FLUSH`; a virtio-net NIC with a 12-byte
virtio-net header, TX gathering and RX delivery; a single-port virtio-console
that mirrors TX to stdout and receives host stdin; and a virtio-rng device
filled from `/dev/urandom`. The net backend is selected
per device: `null` drops traffic, `loopback` returns transmitted frames to the
RX queue, the `socket-*` modes exchange length-prefixed frames over TCP, and
`tap[:NAME]` bridges to a Linux TAP interface (the interface must be configured
externally and creating it requires `CAP_NET_ADMIN`). Socket and TAP readers
wake the vCPU so RX packets are delivered while the guest is idle. When MSI-X
is disabled (for example with `pci=nomsi`), virtio functions fall back to
INTA# through the ACPI `_PRT`, which routes devices 1-4 to GSIs 17-20. Raw
images are accessed in place and qcow2 overlays are persisted, so an ext4
rootfs on
`/dev/vda` keeps its writes across runs. There is no PCI hotplug or HPET;
qcow2 v2/v3 images (including compressed clusters) must be unencrypted and
self-contained (no backing files). With `--max-reboots N` an ACPI reset
rebuilds the VM and boots the image again (up to N times); otherwise the
reset ends the run. x86 KVM tests skip when `/dev/kvm` is
unavailable.

## Heterogeneous RISC-V SoC endpoint

Quick mode can attach the accelerator-class PCIe endpoint (`1af4:5256`) to the
x86 KVM machine. The endpoint contains a 4-hart RISC-V SoC; `--riscv-soc` alone
exposes its bare-metal job interface and loads the platform firmware image
(`--riscv-soc-firmware` or `RHETSIM_RISCV_SOC_FIRMWARE`), while `--inner-os
<dir>` boots OpenSBI and Linux inside it from a bundle containing
`fw_jump.bin`, `Image`, `inner.dtb` and `initramfs.cpio`.

```bash
rhetsim -machine x86-kvm -kernel vmlinuz -initrd rootfs.cpio \
  -m 512M -smp 2 --riscv-soc --inner-os /path/to/m5d-bundle \
  --riscv-soc-virtio-inner --riscv-soc-iommu \
  --inner-uart-log inner-uart.log --inner-uart-input inner-uart.in \
  -nographic
```

| Flag | Meaning |
|---|---|
| `--riscv-soc` | Attach the PCIe endpoint with a 4-hart RISC-V SoC |
| `--riscv-soc-firmware <path>` | Bare-metal inner SoC firmware (default: `$RHETSIM_RISCV_SOC_FIRMWARE`) |
| `--inner-os <dir>` | Boot the inner OpenSBI/Linux bundle (needs a bzImage payload) |
| `--inner-uart-log <path>` | Write the inner SoC UART to a file (default: stdout) |
| `--inner-uart-input <fifo>` | Feed host keyboard bytes to the inner UART (needs `--inner-os`) |
| `--riscv-soc-virtio-blk` | Attach the endpoint virtio-blk function, backed by SoC SRAM |
| `--riscv-soc-virtio-inner` | Run endpoint block I/O through the inner Linux service (needs `--inner-os`) |
| `--riscv-soc-iommu` | Attach virtio-iommu + ACPI VIOT and translate endpoint DMA (needs a block backend) |
| `--riscv-soc-vdpa` | Hand the endpoint to host Linux vDPA (implies inner + iommu; needs `--inner-os`) |

The inner console becomes interactive when `--inner-uart-input` points at a FIFO
that the host writes: the simulator opens it non-blocking and pushes each byte
into the inner 16550 receive queue. `--inner-uart-log` mirrors the inner UART so
a host-side relay can display it while forwarding keyboard input.

The host vDPA flow is set up from the outer Linux guest: unbind the endpoint
function from `virtio-pci`, load `vdpa.ko`/`vp_vdpa.ko`/`virtio_vdpa.ko`, bind
`vp-vdpa`, run `vdpa dev add name blk0 mgmtdev pci/<bdf>`, and let
`virtio_vdpa` + `virtio_blk` create `/dev/vdb`. The outer rootfs must provide
those modules and the `vdpa` tool.

Manifest mode declares the endpoint as a composite `rhetsim-dpu-sapphire` unit;
expansion adds the endpoint child domain and its `<id>.pf` `pcie_function`
boundary. `iommu` names a `rhetsim-io-virtio-iommu-pci` unit:

```toml
[[units]]
id = "dpu"
kind = "rhetsim-dpu-sapphire"

[units.config]
host = "cpu0"
firmware = "hetero.bin"       # bare-metal firmware (or env fallback)
inner_os = "m5d"              # bundle directory
inner_uart_log = "inner.log"
inner_uart_input = "inner.in"
virtio_blk = true
virtio_inner = true           # requires inner_os
iommu = "virtio-iommu0"       # requires a block backend
# vdpa = true                 # implies inner + blk and requires iommu
```

## Limitations

- `riscv-virt` and `visionfive2` use the reference virt
  board device map; `canmv-k230` uses the real K230 memory map, CLINT/PLIC above
  4 GiB, UART0/UART3 and the modelled K230 media/accelerator devices.
- `-smp` must not exceed the guest kernel's `CONFIG_NR_CPUS`. The
  rhetsim-dev-platform kernels carry the platform maximum (64); its
  `scripts/build-smp-kernel.sh` builds the shared benchmark variant with the
  same budget, so any hart count up to 64 works.
- Manifest-mode boots now reject a DTB that describes fewer CPUs than the
  manifest harts (quick mode already requires an external DTB's CPU count to
  equal `-smp`); this prevents silently bringing up fewer Linux harts than the
  simulator runs.
- Quick mode covers DRAM, CLINT, PLIC and UART on the RISC-V presets; RISC-V
  PCIe and heterogeneous topologies use manifest mode. The x86 KVM machine
  exposes virtio-pci and the heterogeneous endpoint through the flags above.
- The heterogeneous endpoint is x86 KVM only and needs a prepared inner OS
  bundle; the vDPA flow additionally needs matching host modules and the `vdpa`
  tool in the outer rootfs.
- x86 KVM requires host `/dev/kvm`; its machine devices (COM1, CMOS/RTC,
  PM timer, SMI, S5, reset, fw_cfg, KVM service and PCI host) are explicit
  ComponentClass units over the foundation PIO contract, with the in-kernel
  PIC/IOAPIC/LAPIC/PIT declared by the KVM service unit. It models ACPI and a
  CF8/CFC + MCFG/ECAM PCI host bridge with 64-bit BARs and MSI-X virtio devices
  (INTx fallback through `_PRT`), but not hotplug or HPET. A
  raw or qcow2 ext4 image can be the root
  filesystem; qcow2 writes go to a `<image>.cow` overlay. ACPI resets reboot
  up to `--max-reboots N` times (default 0 ends the run); manifest mode still
  ends the run. virtio-net supports null,
  loopback, TCP socket and TAP backends; TAP needs `CAP_NET_ADMIN` and the
  socket backend has no authentication or QEMU vnet-header support.
  `/dev/hwrng` requires the guest kernel to load its virtio-rng driver.

## Implementation

- `foundation/rhetsim-fdt` — generic FDT tree, parser, serializer, DTS printer and
  `/chosen` patcher.
- `simulator/rhetsim-dtb` — generic DTB container: `DtbWriter` and board-tree
  overlay `DtbOverlay`, implementing
  `rhetsim_kit::system_desc::SystemDescSink`; no architecture or device
  knowledge.
- `simulator/rhetsim-realizer/src/system_desc.rs` — platform-side DTB assembly:
  invokes each component class's `SystemDescriber`, adds generic root,
  `/chosen` and `/memory` nodes, and applies board-tree overlays in
  `boot_prepare.rs`.
- component describers — architecture/device nodes contributed by components,
  e.g. `components/cpu/rhetsim-cpu-riscv/src/system/description.rs` (`/cpus`,
  cpu-map), `components/intc/rhetsim-intc-{clint,plic}/src/system_desc.rs`
  (`/soc` controllers) and `components/io/rhetsim-io-uart/src/system_desc.rs`
  (`/soc/serial`, `/chosen/stdout-path`).
- `simulator/rhetsim-control/src/builtin_presets.rs` — built-in `MachineProvider`
  presets (reference machine + overrides) for RISC-V, K230 and x86 KVM; x86
  quick manifest/typed overrides and declarative boot-payload/profile data live
  in `rhetsim-manifest::data::{x86_quick,quick_presets}` +
  `simulator/rhetsim-manifest/src/data/quick_presets.toml`.
- `simulator/rhetsim-control/src/execute.rs` — unified `Realizer -> Scheduler`
  execution and Session runtime shared by quick, manifest and scenario runs.
- `simulator/rhetsim-manifest` — declaration schema/expander/validator; owns
  slot schema and does not depend on realizer or hotplug controller.
- `entry/rhetsim-cli/src/quick.rs` — flag parsing, DTB source selection and
  external-DTB validation; no per-machine boot assembly.
- `entry/rhetsim-builtin` — production `ComponentCatalog` link anchor and boot
  adapter facade; test fixtures are not linked into the production catalog.
