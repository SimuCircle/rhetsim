# Component taxonomy

Components are grouped by their stable architectural role, not by the
transport they happen to use.

| Directory | Role |
|---|---|
| `cpu/` | Instruction-set execution engines (RISC-V, ARM, x86). |
| `bus/` | PCI/PCIe component class (`rhetsim-bus-pci`); the generic PCI host/config mechanism lives in foundation `rhetsim-pci`. |
| `virtio/` | Virtio transport component (`rhetsim-virtio`: virtqueue, virtio-pci, virtio-mmio, virtio-iommu). Device API and host contracts live in foundation `rhetsim-virtio-api`; backends live in their class directories. |
| `net/` | Network devices (virtio-net today, e1000/nvme-style additions later). |
| `storage/` | Block devices and the shared disk-image support library (`rhetsim-disk-image`, not an IP class crate). |
| `char/` | Character devices: virtio-console and virtio-rng backends; the legacy MMIO console device also lives here. |
| `memory/` | RAM/ROM models. |
| `intc/` | Interrupt controllers (CLINT, PLIC, GICv3). |
| `cache/` | Cache models. |
| `accel/` | Accelerators and models: AI2D/KPU/NPU/GPGPU/DPU; `*-model-api` crates hold shared model semantics; `perf-*` crates are independent model providers. |
| `io/` | MMIO I/O controllers and simple peripherals (UART, DMA, I2C, mailbox, RNG, K230 media). |
| `misc/` | Platform-specific helpers (K230 registers/GPIO, SiFive test finisher, composite NPU, hotplug endpoint). |

## Layering

```text
foundation/
  rhetsim-core        MemTarget / GuestMem / IrqSink / MsiSender / Unit
  rhetsim-component   ComponentClass / catalog / ComponentBuildCtx
  rhetsim-pci         PciFunction / PciConfig / root complex / slot contract
  rhetsim-virtio-api  VirtioBackend / VirtioPciHost / IOMMU contract
        ↑
components/
  classes             IP class crates (register ComponentClass + functional model)
  *-model-api         device-specific model API shared by functional + perf
  perf-*              independent model crates registered via model-provider
  rhetsim-disk-image  shared support library for block transports
        ↑
entry/rhetsim-builtin links classes, model providers and shared transports
```

Rules of thumb:

- An IP class crate depends only on the `rhetsim-component` façade, allowlisted
  foundation crates/contracts, `*-model-api` crates and `rhetsim-disk-image`;
  never directly on `rhetsim-core`, `linkme` or sibling components.
  `scripts/check-component-deps.sh` enforces this for every class/model crate.
- Model crates (`rhetsim-perf-*`) stay independent of the functional class
  crate and plug in through `register_model_provider!`; their model API crate
  holds only shared descriptors/geometry/registers.
- A bus model belongs in `bus/`; virtio is a device/transport family, not a
  bus, and must not be placed under `bus/`.
- A device backend belongs in its class directory (`net/`, `storage/`,
  `char/`); it depends on `rhetsim-virtio-api`, while concrete virtio-pci/
  virtio-mmio transport implementations stay in `virtio/rhetsim-virtio`.
- Disk image formats (memory, raw, qcow2 and the COW overlay) live in
  `storage/rhetsim-disk-image`; block device models such as virtio-blk (and
  future virtio-scsi/NVMe) depend on it instead of owning the format code.
- CPU crates may host a device only as temporary glue; reusable device
  models live in component crates with no KVM dependency.
- Add a new category only when its architectural role is durable; do not
  create empty directories.
