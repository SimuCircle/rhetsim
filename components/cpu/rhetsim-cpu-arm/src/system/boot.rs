//! BootProtocol implementation and image materialization for the AArch64 CPU.

use crate::cpu::state::ArmCpu;
use crate::isa::arch::{ExceptionLevel, PState};
use goblin::elf::program_header::PT_LOAD;
use goblin::elf::Elf;
use rhetsim_kit::boot::{AssetKind, BootContext, BootProtocol};
use rhetsim_kit::error::{RhetError, RhetResult};

const ARM64_IMAGE_MAGIC: &[u8; 4] = b"ARM\x64";
const ARM64_IMAGE_HEADER_LEN: usize = 64;

enum ImageFormat {
    Elf,
    Arm64Image { text_offset: u64, image_size: u64 },
    Flat,
}

impl ArmCpu {
    fn mem_offset(&self, addr: u64, label: &str) -> RhetResult<u64> {
        addr.checked_sub(self.mem_base).ok_or_else(|| {
            RhetError::InvalidConfig(format!(
                "AArch64 CPU '{}': {} address 0x{addr:x} is below mem_base 0x{:x}",
                self.id.as_str(),
                label,
                self.mem_base
            ))
        })
    }

    fn classify_image(data: &[u8]) -> RhetResult<ImageFormat> {
        if data.starts_with(b"\x7fELF") {
            return Ok(ImageFormat::Elf);
        }
        if data.len() >= ARM64_IMAGE_HEADER_LEN && &data[56..60] == ARM64_IMAGE_MAGIC {
            let text_offset = u64::from_le_bytes(data[8..16].try_into().expect("8 bytes"));
            let image_size = u64::from_le_bytes(data[16..24].try_into().expect("8 bytes"));
            let flags = u64::from_le_bytes(data[24..32].try_into().expect("8 bytes"));
            if flags & 1 != 0 {
                return Err(RhetError::InvalidConfig(
                    "AArch64 CPU: big-endian ARM64 Image is not supported".to_string(),
                ));
            }
            if image_size < ARM64_IMAGE_HEADER_LEN as u64 {
                return Err(RhetError::InvalidConfig(format!(
                    "AArch64 CPU: ARM64 Image header image_size {image_size} is smaller than the {ARM64_IMAGE_HEADER_LEN} byte header"
                )));
            }
            // Linux arm64 Image sets image_size to the full memory image
            // (including BSS) while the file itself only stores initialized
            // data. The loader loads the file payload and zero-fills the tail.
            return Ok(ImageFormat::Arm64Image {
                text_offset,
                image_size,
            });
        }
        Ok(ImageFormat::Flat)
    }

    /// Load a raw/ARM64-Image/ELF payload at `addr`; returns its entry PC.
    fn load_image_bytes(&mut self, data: &[u8], addr: u64, label: &str) -> RhetResult<u64> {
        match Self::classify_image(data)? {
            ImageFormat::Elf => self.load_elf_bytes(data, label),
            ImageFormat::Arm64Image {
                text_offset,
                image_size,
            } => {
                let entry = addr.checked_add(text_offset).ok_or_else(|| {
                    RhetError::InvalidConfig(format!(
                        "AArch64 CPU '{}': {label} entry address overflows",
                        self.id.as_str()
                    ))
                })?;
                let offset = self.mem_offset(entry, label)?;
                let file_len = u64::try_from(data.len()).map_err(|_| {
                    RhetError::InvalidConfig(format!(
                        "AArch64 CPU '{}': {label} image length overflows u64",
                        self.id.as_str()
                    ))
                })?;
                let loaded_len = file_len.min(image_size);
                let loaded = usize::try_from(loaded_len).map_err(|_| {
                    RhetError::InvalidConfig(format!(
                        "AArch64 CPU '{}': {label} image length does not fit host usize",
                        self.id.as_str()
                    ))
                })?;
                self.load_binary_checked(&data[..loaded], offset, label)?;
                if image_size > loaded_len {
                    let zero_offset = offset.checked_add(loaded_len).ok_or_else(|| {
                        RhetError::InvalidConfig(format!(
                            "AArch64 CPU '{}': {label} zero-fill offset overflows",
                            self.id.as_str()
                        ))
                    })?;
                    self.fill_zero_checked(zero_offset, image_size - loaded_len)?;
                }
                Ok(entry)
            }
            ImageFormat::Flat => {
                let offset = self.mem_offset(addr, label)?;
                self.load_binary_checked(data, offset, label)?;
                Ok(addr)
            }
        }
    }

    fn load_elf_bytes(&mut self, data: &[u8], label: &str) -> RhetResult<u64> {
        let id = self.id.as_str().to_string();
        let elf = Elf::parse(data).map_err(|error| {
            RhetError::InvalidConfig(format!("AArch64 CPU '{id}': parse {label} ELF: {error}"))
        })?;
        for phdr in &elf.program_headers {
            if phdr.p_type != PT_LOAD {
                continue;
            }
            if phdr.p_filesz > phdr.p_memsz {
                return Err(RhetError::InvalidConfig(format!(
                    "AArch64 CPU '{id}': ELF PT_LOAD filesz {} exceeds memsz {}",
                    phdr.p_filesz, phdr.p_memsz
                )));
            }
            if phdr.p_memsz == 0 {
                continue;
            }
            let file_offset = usize::try_from(phdr.p_offset).map_err(|_| {
                RhetError::InvalidConfig(format!(
                    "AArch64 CPU '{id}': ELF segment offset does not fit host usize"
                ))
            })?;
            let file_size = usize::try_from(phdr.p_filesz).map_err(|_| {
                RhetError::InvalidConfig(format!(
                    "AArch64 CPU '{id}': ELF segment filesz does not fit host usize"
                ))
            })?;
            let file_end = file_offset.checked_add(file_size).ok_or_else(|| {
                RhetError::InvalidConfig(format!(
                    "AArch64 CPU '{id}': ELF segment offset overflows"
                ))
            })?;
            if file_end > data.len() {
                return Err(RhetError::InvalidConfig(format!(
                    "AArch64 CPU '{id}': ELF PT_LOAD segment exceeds file size"
                )));
            }
            let offset = self.mem_offset(phdr.p_vaddr, "ELF segment")?;
            if phdr.p_filesz > 0 {
                self.load_binary_checked(&data[file_offset..file_end], offset, label)?;
            }
            let bss_len = phdr.p_memsz - phdr.p_filesz;
            if bss_len > 0 {
                let bss_offset = offset.checked_add(phdr.p_filesz).ok_or_else(|| {
                    RhetError::InvalidConfig(format!(
                        "AArch64 CPU '{id}': ELF BSS offset overflows"
                    ))
                })?;
                self.fill_zero_checked(bss_offset, bss_len)?;
            }
        }
        Ok(elf.entry)
    }

    /// Apply the boot handoff recorded by `prepare_boot` at realize time.
    pub(crate) fn apply_boot_handoff(&mut self) -> RhetResult<()> {
        if let Some(entry) = self.boot_entry {
            self.arch.set_pc(entry);
            self.arch.pstate = PState {
                el: ExceptionLevel::El1,
                sp_sel: true,
                nzcv: 0,
                daif: 0x3C0,
            };
            self.arch.sysregs.sctlr_el1 = 0;
            self.arch.halted = false;
            self.arch.exclusive = None;
            let hart = self.hart_id as usize;
            self.configure_spin_table_hart(hart)?;
        } else if let Some(dtb) = self.boot_dtb_addr {
            self.write_gpr(0, dtb);
        }
        Ok(())
    }

    /// Configure secondary-hart spin-table parking for `hart_index`.
    pub(crate) fn configure_spin_table_hart(&mut self, hart_index: usize) -> RhetResult<()> {
        if self.boot_entry.is_some() && hart_index > 0 {
            let addr = self.spin_table_release_addr(hart_index);
            self.mem_write(addr, 8, 0).map_err(|fault| {
                RhetError::InvalidConfig(format!(
                    "AArch64 CPU '{}': spin-table mailbox write failed at 0x{addr:x}: {fault:?}",
                    self.id.as_str()
                ))
            })?;
            self.spin_table_wait = Some(addr);
            self.arch.x[0] = 0;
            self.arch.halted = false;
        } else {
            self.spin_table_wait = None;
            if self.boot_entry.is_some() && hart_index == 0 {
                if let Some(dtb) = self.boot_dtb_addr {
                    self.write_gpr(0, dtb);
                }
            }
        }
        Ok(())
    }

    /// Poll the spin-table release mailbox; returns true when released.
    pub(crate) fn poll_spin_table_release(&mut self) -> RhetResult<bool> {
        let Some(addr) = self.spin_table_wait else {
            return Ok(true);
        };
        let entry = self.mem_read(addr, 8).map_err(|fault| {
            RhetError::InvalidConfig(format!(
                "AArch64 CPU '{}': spin-table mailbox read failed at 0x{addr:x}: {fault:?}",
                self.id.as_str()
            ))
        })?;
        if entry == 0 {
            return Ok(false);
        }
        self.spin_table_wait = None;
        self.arch.pc = entry;
        self.arch.x[0] = 0;
        self.arch.halted = false;
        Ok(true)
    }
}

impl BootProtocol for ArmCpu {
    fn prepare_boot(&mut self, ctx: &BootContext) -> RhetResult<()> {
        let image = ctx
            .asset(AssetKind::KERNEL)
            .or_else(|| ctx.asset(AssetKind::FIRMWARE))
            .ok_or_else(|| {
                RhetError::InvalidConfig(format!(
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
                    return Err(RhetError::InvalidConfig(format!(
                        "AArch64 CPU '{}': {} asset '{}' is empty",
                        self.id.as_str(),
                        kind,
                        asset.path.display()
                    )));
                }
            }
        }
        let dtb = ctx.asset(AssetKind::DTB).ok_or_else(|| {
            RhetError::InvalidConfig(format!(
                "AArch64 CPU '{}': boot requires a dtb asset",
                self.id.as_str()
            ))
        })?;
        let dtb_offset = self.mem_offset(dtb.addr, "dtb")?;
        self.load_binary_checked(&dtb.data, dtb_offset, "dtb")?;
        if let Some(initrd) = ctx.asset(AssetKind::INITRD) {
            let offset = self.mem_offset(initrd.addr, "initrd")?;
            self.load_binary_checked(&initrd.data, offset, "initrd")?;
        }
        let label = if ctx.asset(AssetKind::KERNEL).is_some() {
            "kernel"
        } else {
            "firmware"
        };
        let entry = self.load_image_bytes(&image.data, image.addr, label)?;
        self.boot_dtb_addr = Some(dtb.addr);
        self.boot_entry = Some(entry);
        Ok(())
    }

    fn load_aux_image(&mut self, data: &[u8], addr: u64) -> RhetResult<u64> {
        self.load_image_bytes(data, addr, "auxiliary image")
    }
}
