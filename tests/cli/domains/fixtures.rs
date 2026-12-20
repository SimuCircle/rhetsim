//! Manifest fixtures shared by CLI domain tests.

pub(crate) const TWO_DOMAINS: &str = r#"
schema_version = 2
name = "two-domains"

[[domains]]
id = "root"

[[domains.units]]
id = "uart0"
kind = "rhetsim-io-uart"

[[domains]]
id = "dpu0"
parent = "root"
execution = { local = "host_driven" }

[[domains]]
id = "dpu1"
parent = "root"
execution = "passive"
"#;

pub(crate) const UNORDERED: &str = r#"
schema_version = 2
name = "unordered"

[[domains]]
id = "dpu0"
parent = "root"

[[domains]]
id = "root"
"#;

pub(crate) const SINGLE_ROOT: &str = r#"
schema_version = 2
name = "single-root"

[[domains]]
id = "root"

[[domains.units]]
id = "uart0"
kind = "rhetsim-io-uart"
"#;

pub(crate) const MULTI_BOOT: &str = r#"
schema_version = 2
name = "multi-boot"

[boot]
firmware = "missing.bin"
kernel = "missing.bin"
dtb = "missing.bin"

[[domains]]
id = "root"

[[domains.units]]
id = "dram0"
kind = "rhetsim-mem-dram"

[[domains.units]]
id = "clint0"
kind = "rhetsim-intc-clint"

[[domains.units]]
id = "plic0"
kind = "rhetsim-intc-plic"

[[domains.units]]
id = "rv-core0"
kind = "rhetsim-cpu-riscv"

[[domains]]
id = "dpu0"
parent = "root"
"#;

pub(crate) const PASSIVE_CHILD_BOOT: &str = r#"
schema_version = 2
name = "passive-child-boot"

[boot]
firmware = "missing.bin"
kernel = "missing.bin"
dtb = "missing.bin"

[[domains]]
id = "root"

[[domains.units]]
id = "dram0"
kind = "rhetsim-mem-dram"

[[domains.units]]
id = "clint0"
kind = "rhetsim-intc-clint"

[[domains.units]]
id = "plic0"
kind = "rhetsim-intc-plic"

[[domains.units]]
id = "rv-core0"
kind = "rhetsim-cpu-riscv"

[[domains]]
id = "dpu0"
parent = "root"
execution = "passive"

[[domains.units]]
id = "uart0"
kind = "rhetsim-io-uart"
"#;

pub(crate) const PASSIVE_EXEC_CHILD_BOOT: &str = r#"
schema_version = 2
name = "passive-exec-child-boot"

[boot]
firmware = "missing.bin"
kernel = "missing.bin"
dtb = "missing.bin"

[[domains]]
id = "root"

[[domains.units]]
id = "dram0"
kind = "rhetsim-mem-dram"

[[domains.units]]
id = "clint0"
kind = "rhetsim-intc-clint"

[[domains.units]]
id = "plic0"
kind = "rhetsim-intc-plic"

[[domains.units]]
id = "rv-core0"
kind = "rhetsim-cpu-riscv"

[[domains]]
id = "dpu0"
parent = "root"
execution = "passive"

[[domains.units]]
id = "cpu0"
kind = "rhetsim-cpu-riscv"
"#;

pub(crate) const ACTIVE_CHILD_BOOT: &str = r#"
schema_version = 2
name = "active-child-boot"

[boot]
firmware = "missing.bin"
kernel = "missing.bin"
dtb = "missing.bin"

[[domains]]
id = "root"

[[domains.units]]
id = "dram0"
kind = "rhetsim-mem-dram"

[[domains.units]]
id = "clint0"
kind = "rhetsim-intc-clint"

[[domains.units]]
id = "plic0"
kind = "rhetsim-intc-plic"

[[domains.units]]
id = "rv-core0"
kind = "rhetsim-cpu-riscv"

[[domains]]
id = "dpu0"
parent = "root"
execution = { local = "deterministic" }

[domains.boot]
firmware = "child.bin"
firmware_addr = 0x90000000

[[domains.units]]
id = "dram0"
kind = "rhetsim-mem-dram"
[domains.units.config]
base = 0x90000000
size_mb = 1

[[domains.units]]
id = "clint0"
kind = "rhetsim-intc-clint"
[domains.units.config]
base = 0x94000000
num_harts = 1

[[domains.units]]
id = "plic0"
kind = "rhetsim-intc-plic"
[domains.units.config]
base = 0x95000000
num_sources = 8
num_contexts = 2

[[domains.units]]
id = "uart0"
kind = "rhetsim-io-uart"
[domains.units.config]
base = 0x96000000

[[domains.units]]
id = "cpu0"
kind = "rhetsim-cpu-riscv"
[domains.units.config]
mem_base = 0x90000000

[[domains.buses]]
kind = "mem"
id = "dpu-bus"
initiators = ["cpu0"]
targets = [
  { unit = "dram0", base = 0x90000000, size = 1048576 },
  { unit = "clint0", base = 0x94000000, size = 65536 },
  { unit = "plic0", base = 0x95000000, size = 4194304 },
  { unit = "uart0", base = 0x96000000, size = 4096 },
]

[[domains.buses]]
kind = "irq"
id = "dpu-irq"
connections = [{ from = "uart0", to = "plic0", irq = 1 }]
"#;

pub(crate) const DC1_TOPOLOGY: &str = r#"
schema_version = 2
name = "dc1"

[[domains]]
id = "root"
execution = { local = "host_driven" }

[domains.boot]
route = "platform"
firmware = "/img/OVMF.fd"
memory = { size = 67108864 }

[[domains.units]]
id = "cpu0"
kind = "rhetsim-cpu-x86"
[domains.units.config]
harts = 1

[[domains.units]]
id = "dpu"
kind = "rhetsim-dpu-sapphire"
[domains.units.config]
host = "cpu0"
inner_os = "../inner-os/m5d"
inner_uart_log = "logs/inner-uart.log"
virtio_inner = true
"#;

pub(crate) const BOUNDARY_DOMAINS: &str = r#"
schema_version = 2
name = "boundary-domains"

[[domains]]
id = "root"

[[domains.units]]
id = "plic0"
kind = "rhetsim-intc-plic"

[[domains.buses]]
kind = "mem"
id = "sys-bus"
initiators = []
targets = []

[[domains]]
id = "dpu0"
parent = "root"
execution = "passive"

[[domains.units]]
id = "plic1"
kind = "rhetsim-intc-plic"

[[domains.buses]]
kind = "mem"
id = "dpu-bus"
initiators = []
targets = []

[[boundaries]]
id = "mbox0"
kind = "channel"

[[boundaries.sides]]
domain = "root"
window_base = 0x10000000
irq = 1
irq_sink = "plic0"

[[boundaries.sides]]
domain = "dpu0"
window_base = 0x0
irq = 2
irq_sink = "plic1"
"#;

pub(crate) const BOUNDARY_BOOT: &str = r#"
schema_version = 2
name = "boundary-boot"

[boot]
firmware = "missing.bin"
kernel = "missing.bin"
dtb = "missing.bin"

[[domains]]
id = "root"

[[domains.units]]
id = "dram0"
kind = "rhetsim-mem-dram"

[[domains.units]]
id = "clint0"
kind = "rhetsim-intc-clint"

[[domains.units]]
id = "plic0"
kind = "rhetsim-intc-plic"

[[domains.units]]
id = "rv-core0"
kind = "rhetsim-cpu-riscv"

[[domains.buses]]
kind = "mem"
id = "sys-bus"
initiators = []
targets = []

[[domains]]
id = "dpu0"
parent = "root"
execution = "passive"
always_on = true

[[domains.units]]
id = "plic1"
kind = "rhetsim-intc-plic"

[[domains.buses]]
kind = "mem"
id = "dpu-bus"
initiators = []
targets = []

[[boundaries]]
id = "mbox0"
kind = "channel"

[[boundaries.sides]]
domain = "root"
window_base = 0x10000000
irq = 1
irq_sink = "plic0"

[[boundaries.sides]]
domain = "dpu0"
window_base = 0x0
irq = 2
irq_sink = "plic1"

[[power_grants]]
boundary = "mbox0"
side = "a"
target = "dpu0"
actions = ["on", "reset"]
"#;

pub(crate) const POWER_DOMAINS: &str = r#"
schema_version = 2
name = "power-domains"

[[domains]]
id = "root"

[[domains.buses]]
kind = "mem"
id = "sys-bus"
initiators = []
targets = []

[[domains]]
id = "dpu0"
parent = "root"
execution = { local = "deterministic" }
always_on = true

[[domains.buses]]
kind = "mem"
id = "dpu-bus"
initiators = []
targets = []

[[boundaries]]
id = "mbox0"
kind = "channel"

[[boundaries.sides]]
domain = "root"
window_base = 0x10000000

[[boundaries.sides]]
domain = "dpu0"
window_base = 0x0

[[power_grants]]
boundary = "mbox0"
side = "a"
target = "dpu0"
actions = ["on", "reset"]
"#;

pub(crate) const BOOT_NO_UNITS: &str = r#"
schema_version = 2
name = "boot-no-units"

[boot]
firmware = "missing.bin"

[[domains]]
id = "root"
"#;

pub(crate) const BOOT_MISSING_ASSETS: &str = r#"
schema_version = 2
name = "boot-missing-assets"

[boot]
firmware = "missing.bin"
kernel = "missing.bin"
dtb = "missing.bin"

[[domains]]
id = "root"

[[domains.units]]
id = "dram0"
kind = "rhetsim-mem-dram"

[[domains.units]]
id = "clint0"
kind = "rhetsim-intc-clint"

[[domains.units]]
id = "plic0"
kind = "rhetsim-intc-plic"

[[domains.units]]
id = "rv-core0"
kind = "rhetsim-cpu-riscv"
"#;

pub(crate) const COMPONENT_SCOPE: &str = r#"
schema_version = 2
name = "component-scope"

[[domains]]
id = "root"

[[domains.units]]
id = "cpu0"
kind = "rhetsim-cpu-riscv"
execution = { local = "deterministic" }
"#;

pub(crate) const COMPOSITE_NPU: &str = r#"
schema_version = 2
name = "composite-npu"

[[domains]]
id = "root"

[[domains.units]]
id = "accel0"
kind = "rhetsim-misc-composite-npu"
"#;
