//! BootProtocol implementation and image materialization for the AArch64 CPU.

use crate::machine::state::ArmCpu;
use rhetsim_kit::boot::{AssetKind, BootContext, BootProtocol};
use rhetsim_kit::error::{OmniError, OmniResult};

impl ArmCpu {
    fn mem_offset(&self, addr: u64, label: &str) -> OmniResult<u64> {
        addr.checked_sub(self.mem_base).ok_or_else(|| {
            OmniError::InvalidConfig(format!(
                "AArch64 CPU '{}': {} address 0x{addr:x} is below mem_base 0x{:x}",
                self.id.as_str(),
                label,
                self.mem_base
            ))
        })
    }

    /// Apply the boot handoff recorded by `prepare_boot` at realize time.
    pub(crate) fn apply_boot_handoff(&mut self) {
        if let Some(entry) = self.boot_entry {
            self.pc = entry;
        }
        if let Some(dtb) = self.boot_dtb_addr {
            self.write_gpr(0, dtb);
        }
    }
}

impl BootProtocol for ArmCpu {
    fn prepare_boot(&mut self, ctx: &BootContext) -> OmniResult<()> {
        let image = ctx
            .asset(AssetKind::KERNEL)
            .or_else(|| ctx.asset(AssetKind::FIRMWARE))
            .ok_or_else(|| {
                OmniError::InvalidConfig(format!(
                    "AArch64 CPU '{}': boot requires a kernel or firmware asset",
                    self.id.as_str()
                ))
            })?;
        for kind in [
            AssetKind::FIRMWARE,
            AssetKind::KERNEL,
            AssetKind::INITRD,
            AssetKind::DTB,
        ] {
            if let Some(asset) = ctx.asset(kind) {
                if asset.data.is_empty() {
                    return Err(OmniError::InvalidConfig(format!(
                        "AArch64 CPU '{}': {} asset '{}' is empty",
                        self.id.as_str(),
                        kind,
                        asset.path.display()
                    )));
                }
            }
        }

        let offset = self.mem_offset(image.addr, "kernel")?;
        self.load_binary(&image.data, offset);
        if let Some(dtb) = ctx.asset(AssetKind::DTB) {
            let offset = self.mem_offset(dtb.addr, "dtb")?;
            self.load_binary(&dtb.data, offset);
            self.boot_dtb_addr = Some(dtb.addr);
        }
        if let Some(initrd) = ctx.asset(AssetKind::INITRD) {
            let offset = self.mem_offset(initrd.addr, "initrd")?;
            self.load_binary(&initrd.data, offset);
        }
        self.boot_entry = Some(image.addr);
        Ok(())
    }

    fn load_aux_image(&mut self, data: &[u8], addr: u64) -> OmniResult<u64> {
        let offset = self.mem_offset(addr, "auxiliary image")?;
        self.load_binary(data, offset);
        Ok(addr)
    }
}
