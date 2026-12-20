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
│   │   ├── c908-full/         # layered C908-full reference machine
│   │   │   ├── machine.toml
│   │   │   ├── board.toml
│   │   │   └── soc/
│   │   │       └── c908-full.{toml,dts,dtb}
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
directories under `cpu/` (`riscv-virt`, `canmv-k230`, `c908-full`,
`visionfive2`, `riscv-virt-advanced`, `x86-kvm`):

- `machine.toml` is the physical host: it selects the board and owns the boot
  description (firmware, kernel, initrd, DTB, bootargs).
- `board.toml` is the motherboard: DRAM, external devices and board-side
  address windows. It names the SoC it contains with `soc = "soc/<profile>.toml"`.
- `soc/<profile>.toml` is the chip: CPUs, interrupt controllers and the chip
  address map. The adjacent `.dts`/`.dtb` describe the same SoC profile.

Device projects under `device/` declare only the **board and SoC** layers
(for example `device/gpgpu/hetero/board.toml` and `soc/hetero.toml`, SoC name
`hetero`; `device/dpu/sapphire/board.toml` and `soc/sapphire.toml`, SoC name
`sapphire`); they do not carry a machine layer. A host machine combination such
as `x86-kvm-gpgpu` lives outside this repository (in a dev-platform instance)
and references the project's board. The `hetero` SoC declares the x86 KVM
machine core plus the `rhetsim-accel-gpgpu` unit; the `sapphire` SoC declares
the x86 KVM machine core plus the `rhetsim-accel-dpu` endpoint.

Machine names include `riscv-virt`, `c908-full`, `canmv-k230`, `visionfive2`,
`riscv-virt-advanced` and `x86-kvm`; SoC names include `riscv-virt`,
`c908-full`, `k230`, `u74`, `riscv-virt-advanced`, `x86-kvm`, `hetero` and
`sapphire`.
`x86-kvm` is the host-driven KVM machine preset: its `[boot]` description
declares route, memory, boot assets and boot options, while
`soc/x86-kvm.toml` declares the `rhetsim-cpu-x86` machine core
(`backend = "kvm"`). x86 virtio peripherals are separate virtio-pci units
declared by the manifest/provider. `canmv-k230` is the K230 CanMV board with
the real K230 map (DRAM at 0x0, PLIC/CLINT above 4 GiB, UART0/UART3); K1 boots
Linux on CPU0. `cpu_profile` in the SoC layer is the default for CPUs without
their own `cpu_type`; the K230 big core overrides it with `thead-c908-v`
(RVV), and each `cpu@N` node's `riscv,isa` must stay within that CPU's
profile. The `c908-full` reference machine and `visionfive2` profiles reuse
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
merges machine, board and SoC into the same flat manifest.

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
  reference machine and was removed. `canmv-k230` uses the C908-full profile.
- `embedded/riscv-soc.toml` was an unused single-CPU example and was removed.
- `server/aarch64-virt.toml` was an unused standalone ARM manifest and was
  removed.
- `platforms/.gitkeep` was removed; the directory is populated.
- `embedded/linux-rv64imac.config` was removed; the reference kernel config is
  maintained by rhetsim-dev-platform at `env/configs/linux/rv64imac_defconfig`.
