//! BootProtocol implementation and image loading for the RISC-V CPU.

use crate::machine::state::RiscvCpu;
use goblin::elf::program_header::PT_LOAD;
use goblin::elf::Elf;
use rhetsim_kit::boot::{AssetKind, BootContext, BootProtocol};
use rhetsim_kit::error::{OmniError, OmniResult};

impl RiscvCpu {
    /// Guest-address to memory-offset conversion for asset materialization.
    fn mem_offset(&self, addr: u64, label: &str) -> OmniResult<u64> {
        addr.checked_sub(self.mem_base).ok_or_else(|| {
            OmniError::InvalidConfig(format!(
                "RISC-V CPU '{}': {} address 0x{addr:x} is below mem_base 0x{:x}",
                self.id.as_str(),
                label,
                self.mem_base
            ))
        })
    }

    /// Load a raw or ELF image at `addr`; returns `(entry, is_elf)`.
    fn load_image_bytes(&mut self, data: &[u8], addr: u64) -> OmniResult<(u64, bool)> {
        if data.len() >= 4 && &data[..4] == b"\x7fELF" {
            let elf = Elf::parse(data).map_err(|error| {
                OmniError::InvalidConfig(format!(
                    "RISC-V CPU '{}': parse firmware ELF: {error}",
                    self.id.as_str()
                ))
            })?;
            for phdr in &elf.program_headers {
                if phdr.p_type != PT_LOAD {
                    continue;
                }
                if phdr.p_filesz > phdr.p_memsz {
                    return Err(OmniError::InvalidConfig(format!(
                        "RISC-V CPU '{}': ELF PT_LOAD filesz {} exceeds memsz {}",
                        self.id.as_str(),
                        phdr.p_filesz,
                        phdr.p_memsz
                    )));
                }
                if phdr.p_memsz == 0 {
                    continue;
                }
                let file_offset = usize::try_from(phdr.p_offset).map_err(|_| {
                    OmniError::InvalidConfig(format!(
                        "RISC-V CPU '{}': ELF segment offset does not fit host usize",
                        self.id.as_str()
                    ))
                })?;
                let file_size = usize::try_from(phdr.p_filesz).map_err(|_| {
                    OmniError::InvalidConfig(format!(
                        "RISC-V CPU '{}': ELF segment filesz does not fit host usize",
                        self.id.as_str()
                    ))
                })?;
                let file_end = file_offset.checked_add(file_size).ok_or_else(|| {
                    OmniError::InvalidConfig(format!(
                        "RISC-V CPU '{}': ELF segment offset overflows",
                        self.id.as_str()
                    ))
                })?;
                if file_end > data.len() {
                    return Err(OmniError::InvalidConfig(format!(
                        "RISC-V CPU '{}': ELF PT_LOAD segment exceeds file size",
                        self.id.as_str()
                    )));
                }
                let offset = self.mem_offset(phdr.p_vaddr, "ELF segment")?;
                self.validate_load_range(offset, phdr.p_memsz)?;
                if phdr.p_filesz > 0 {
                    self.load_binary(&data[file_offset..file_end], offset)?;
                }
                let bss_len = phdr.p_memsz - phdr.p_filesz;
                if bss_len > 0 {
                    let bss_offset = offset.checked_add(phdr.p_filesz).ok_or_else(|| {
                        OmniError::InvalidConfig(format!(
                            "RISC-V CPU '{}': ELF BSS offset overflows",
                            self.id.as_str()
                        ))
                    })?;
                    self.fill_zero(bss_offset, bss_len)?;
                }
            }
            Ok((elf.entry, true))
        } else {
            let offset = self.mem_offset(addr, "firmware")?;
            self.load_binary(data, offset)?;
            Ok((addr, false))
        }
    }
}

impl BootProtocol for RiscvCpu {
    /// A RISC-V domain boots bare-metal firmware, optionally with a kernel
    /// image the firmware (OpenSBI) loads and a device tree blob. The
    /// protocol validates every declared asset, materializes it into this
    /// hart's memory view and records the entry PC and DTB address for the
    /// realize-time handoff.
    fn prepare_boot(&mut self, ctx: &BootContext) -> OmniResult<()> {
        let firmware = ctx.asset(AssetKind::FIRMWARE).ok_or_else(|| {
            OmniError::InvalidConfig(format!(
                "RISC-V CPU '{}': boot requires a firmware asset",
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
                        "RISC-V CPU '{}': {} asset '{}' is empty",
                        self.id.as_str(),
                        kind,
                        asset.path.display()
                    )));
                }
            }
        }

        // Firmware (and the kernel image OpenSBI loads) may be raw or ELF;
        // the entry comes from the ELF header when present.
        let (entry, _) = self.load_image_bytes(&firmware.data, firmware.addr)?;
        if let Some(kernel) = ctx.asset(AssetKind::KERNEL) {
            let _ = self.load_image_bytes(&kernel.data, kernel.addr)?;
        }
        if let Some(dtb) = ctx.asset(AssetKind::DTB) {
            self.load_binary(&dtb.data, self.mem_offset(dtb.addr, "dtb")?)?;
            self.boot_dtb_addr = Some(dtb.addr);
        }
        if let Some(initrd) = ctx.asset(AssetKind::INITRD) {
            self.load_binary(&initrd.data, self.mem_offset(initrd.addr, "initrd")?)?;
        }
        self.boot_entry = Some(entry);
        Ok(())
    }

    fn load_aux_image(&mut self, data: &[u8], addr: u64) -> OmniResult<u64> {
        self.load_image_bytes(data, addr).map(|(entry, _)| entry)
    }
}
