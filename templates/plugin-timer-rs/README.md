# Dynamic plugin template: Rust timer (ABI v1)

A minimal Rust device plugin using `rhetsim-plugin` to export the stable C ABI
v1 entry (`rh_plugin_entry_v1`). The model implements MMIO registers
(`CTRL=0x00`, `STATUS=0x04`, `COUNT=0x08`, `PERIOD=0x0c`), one IRQ source
line (`irq`), JSON config (`{"period_ns": N}`) and a DMA fixture class.

Build from the simulator repository root:

```bash
cargo build --manifest-path templates/plugin-timer-rs/Cargo.toml
```

The cdylib is written to the active Cargo target directory
(`libplugin_timer_rs.so` under the template's target, or the workspace target
when `CARGO_TARGET_DIR` is set). Inspect/load it with the CLI:

```bash
rhetsim-cli --plugin <target>/libplugin_timer_rs.so --list-units --json
rhetsim-cli --plugin <target>/libplugin_timer_rs.so validate manifest.toml
```

For a C plugin without the Rust SDK, see `templates/plugin-timer-c`.
