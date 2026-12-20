# platforms/

`platforms/` contains the **built-in reference platforms**: the canonical
platform descriptions used by the simulator defaults, tests, documentation and
examples. They are not production or vendor platforms. User and vendor
platforms, including host machine combinations for device projects, belong in
a dev-platform instance or in external configuration; they may reference or
copy these files, or provide their own.

## Layout

```text
platforms/
├── cpu/                       # CPU/SoC reference machines
│   ├── embedded/              # embedded-class platforms
│   │   ├── riscv-virt/        # layered machine
│   │   │   ├── machine.toml
│   │   │   ├── board.toml
│   │   │   └── soc/
│   │   │       └── riscv-virt.{toml,dts,dtb}
│   │   ├── canmv-k230/        # layered K230 CanMV board (K1: Linux on CPU0)
│   │   │   ├── machine.toml
│   │   │   ├── board.toml
│   │   │   ├── profile.toml
│   │   │   └── soc/
│   │   │       └── k230.{toml,dts,dtb}
│   │   ├── c908/         # layered C908 reference machine
│   │   │   ├── machine.toml
│   │   │   ├── board.toml
│   │   │   └── soc/
│   │   │       └── c908.{toml,dts,dtb}
│   │   └── visionfive2/       # layered machine
│   │       ├── machine.toml
│   │       ├── board.toml
│   │       └── soc/
│   │           └── u74.{toml,dts,dtb}
│   └── server/                # server-class platforms
│       ├── riscv-virt-advanced/  # layered machine
│       │   ├── machine.toml
│       │   ├── board.toml
│       │   └── soc/
│       │       └── riscv-virt-advanced.{toml,dts,dtb}
│       └── x86-kvm/           # layered machine (host-driven machine core)
│           ├── machine.toml
│           ├── board.toml
│           └── soc/
│               └── x86-kvm.toml
└── device/                    # device projects (board + soc; machines live in dev-platform)
    ├── gpgpu/
    │   └── hetero/            # GPGPU project board + SoC
    │       ├── board.toml
    │       └── soc/
    │           └── hetero.toml
    └── dpu/
        └── sapphire/          # Sapphire DPU project board + SoC
            ├── board.toml
            └── soc/
                └── sapphire.toml
```

The semantic hierarchy is **machine ⊃ board ⊃ soc** for the layered machine
directories under `cpu/` (`riscv-virt`, `canmv-k230`, `c908`,
`visionfive2`, `riscv-virt-advanced`, `x86-kvm`):

- `machine.toml` is the physical host: it selects the board and owns the boot
  description (firmware, kernel, initrd, DTB, bootargs). It may also declare
  `arch`, `devices` and inline `[board]`/`[soc]` layers.
- `board.toml` (or an inline `[board]` table) is the motherboard: host units,
  DRAM, external devices and board-side address windows. It names the SoC it
  contains with `soc = ...` (a path, an embedded logical name, or an inline
  `[board.soc]` table).
- `soc/<profile>.toml` (or an inline SoC table) is the chip: CPUs, interrupt
  controllers and the chip address map. The adjacent `.dts`/`.dtb` describe the
  same SoC profile.

Layer roles are determined by TOML fields, not by filenames. A layer reference
may be a relative path, an embedded logical name (for example `"x86-kvm"` or
`"sapphire"`), or an inline table; configuration files can be complete
(authoritative) or partial (combined with the architecture's embedded instance
by unit/bus `id`).

Device projects under `device/` declare only the **board and SoC** layers
(for example `device/gpgpu/hetero/board.toml` and `soc/hetero.toml`, SoC name
`hetero`; `device/dpu/sapphire/board.toml` and `soc/sapphire.toml`, SoC name
`sapphire`); they do not carry a machine layer or host units. A host machine
combination such as `x86-kvm-dpu` lives outside this repository (in a
dev-platform instance) and references the embedded CPU platform (`x86-kvm`) and
device project (`sapphire`) by logical name. The `hetero` project declares the
`rhetsim-gpgpu-hetero` device; the `sapphire` project declares the
`rhetsim-dpu-sapphire` endpoint. (The GPGPU project still carries a duplicated
x86 host core from the earlier layout and is scheduled for the same split.)

Machine names include `riscv-virt`, `c908`, `canmv-k230`, `visionfive2`,
`riscv-virt-advanced` and `x86-kvm`; SoC names include `riscv-virt`,
`c908`, `k230`, `u74`, `riscv-virt-advanced`, `x86-kvm`, `hetero` and
`sapphire`.
`x86-kvm` is the host-driven KVM machine preset: its `[boot]` description
declares route, memory, boot assets and boot options, while
`board.toml` declares the `rhetsim-cpu-x86` machine core (`backend = "kvm"`)
and the host units (`kvm-service0`, `pci0`, `com1`, `cmos0`, `pm-timer0`,
`smi0`, `s5`, `reset0`, `fw-cfg0`); `soc/x86-kvm.toml` is a minimal SoC layer
identity. x86 virtio peripherals are separate virtio-pci units declared by the
manifest/provider. `canmv-k230` is the K230 CanMV board with
the real K230 map (DRAM at 0x0, PLIC/CLINT above 4 GiB, UART0/UART3); K1 boots
Linux on CPU0. `cpu_profile` in the SoC layer is the default for CPUs without
their own `cpu_type`; the K230 big core overrides it with `c908v`
(RVV), and each `cpu@N` node's `riscv,isa` must stay within that CPU's
profile. The `c908` reference machine and `visionfive2` profiles reuse
the reference virt device map until vendor board devices are modelled. A
machine may contain multiple SoC profile files under `soc/`, but the reference
boards are deliberately **per machine**, not shared: an embedded board is
designed around its SoC, and a generic "socket" board hides real differences.
Reusing a board across machines is a user-side choice.

## Layered manifests and reference topologies

The flat `Manifest` is a runtime format for the layered machines; generate one
when a tool needs a single file:

```bash
rhetsim-cli platforms/cpu/embedded/riscv-virt/machine.toml --flatten
rhetsim-cli platforms/cpu/embedded/riscv-virt/machine.toml \
  --flatten --manifest-out /tmp/riscv-virt.toml
```

The layered machine can also be passed to the simulator directly; the loader
merges machine, board, SoC and device layers into the same flat manifest.
Embedded logical references resolve against `platforms/cpu` and
`platforms/device` compiled into the simulator; `arch = "riscv64"`/`"x86_64"`
selects the default embedded platform when a machine omits a board.

The schema-v2 domain reference manifests (`em2-mcu-soc`, `dc2-ap-scp`,
`dc3-cxl`, `chiplet-d2d`) now live under `tests/fixtures/manifests/` as
validation fixtures: structural reference topologies whose boundaries are
interface declarations or deterministic test doubles, not complete hardware
models. They are validated and listed by the interop tests, not booted as
full machines.

## Migration notes

The following files existed before the machine-directory layout and have no
replacement at the same path:

- `embedded/riscv-virt.toml`, `embedded/riscv-virt-u74.toml`,
  `embedded/riscv-virt-c908-full.toml` and `server/riscv-virt-advanced.toml`
  were hand-written flat manifests. Their content now lives in the machine,
  board and SoC layers; regenerate a flat form with `--flatten`.
- `embedded/riscv-virt-c908.{toml,dts,dtb}` (the non-full C908 profile) had no
  reference machine and was removed. `canmv-k230` uses the C908 profile.
- `embedded/riscv-soc.toml` was an unused single-CPU example and was removed.
- `server/aarch64-virt.toml` was an unused standalone ARM manifest and was
  removed.
- `platforms/.gitkeep` was removed; the directory is populated.
- `embedded/linux-rv64imac.config` was removed; the reference kernel config is
  maintained by rhetsim-dev-platform at `env/configs/linux/rv64imac_defconfig`.
