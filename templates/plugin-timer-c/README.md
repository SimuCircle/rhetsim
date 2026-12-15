# Dynamic plugin template: C timer (ABI v1)

A minimal C device plugin implementing the RhetSim ABI v1 timer contract with
MMIO registers (`CTRL=0x00`, `STATUS=0x04`, `COUNT=0x08`, `PERIOD=0x0c`),
one IRQ source line (`irq`) and JSON config (`{"period_ns": N}`).

Build from the simulator repository root:

```bash
cc -shared -fPIC -std=c11 -I foundation/rhetsim-plugin-abi/include \
   templates/plugin-timer-c/timer_plugin.c -o /tmp/librhetsim-timer-c.so
```

Inspect/load it with the CLI:

```bash
rhetsim-cli --plugin /tmp/librhetsim-timer-c.so --list-units --json
rhetsim-cli --plugin /tmp/librhetsim-timer-c.so validate manifest.toml
```

The ABI header is `foundation/rhetsim-plugin-abi/include/rhetsim_plugin.h`.
Plugins are trusted in-process native code; a Rust author template with the
same component is `templates/plugin-timer-rs`.
