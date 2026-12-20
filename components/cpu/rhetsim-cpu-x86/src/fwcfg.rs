//! Minimal QEMU fw_cfg device (I/O port interface).
//!
//! OVMF probes selector 0 for the `"QEMU"` signature, reads the revision from
//! selector 1 and looks files up in the directory at selector 0x19. The ACPI
//! platform driver then downloads `etc/table-loader` and `etc/acpi/tables`
//! through the data port, patches the tables and installs them.

/// fw_cfg selector port (16-bit).
pub const SELECTOR_PORT: u16 = 0x510;
/// fw_cfg data port (8-bit, accessible with wider I/O too).
pub const DATA_PORT: u16 = 0x511;
/// PIO window covering the selector and wide data-port accesses.
///
/// OVMF reads the data port with 32-bit I/O at `0x511..0x515`, so the
/// registered PIO region must span more than the two selector bytes.
pub const IO_PORT_SIZE: u16 = 8;

const SIGNATURE: &[u8] = b"QEMU";
static REVISION: [u8; 4] = 1u32.to_be_bytes();
pub const FILE_DIR_SELECT: u16 = 0x0019;
const FIRST_FILE_SELECT: u16 = 0x0020;
const NAME_LEN: usize = 56;

pub(crate) struct FwCfgFile {
    name: String,
    select: u16,
    data: Vec<u8>,
}

/// A small fw_cfg item collection with the I/O register semantics.
pub struct FwCfg {
    files: Vec<FwCfgFile>,
    directory: Vec<u8>,
    selector: u16,
    offset: usize,
}

impl Default for FwCfg {
    fn default() -> Self {
        Self::new()
    }
}

impl FwCfg {
    pub fn new() -> Self {
        Self {
            files: Vec::new(),
            directory: Vec::new(),
            selector: 0,
            offset: 0,
        }
    }

    /// Add a file; selectors are assigned in insertion order.
    pub fn add_file(&mut self, name: &str, data: Vec<u8>) {
        let select = FIRST_FILE_SELECT + self.files.len() as u16;
        self.files.push(FwCfgFile {
            name: name.to_string(),
            select,
            data,
        });
        self.rebuild_directory();
    }

    fn rebuild_directory(&mut self) {
        let mut directory = Vec::with_capacity(4 + self.files.len() * 64);
        // fw_cfg integers are big-endian on the wire.
        directory.extend_from_slice(&(self.files.len() as u32).to_be_bytes());
        for file in &self.files {
            directory.extend_from_slice(&(file.data.len() as u32).to_be_bytes());
            directory.extend_from_slice(&file.select.to_be_bytes());
            directory.extend_from_slice(&0u16.to_le_bytes());
            let mut name = [0u8; NAME_LEN];
            let bytes = file.name.as_bytes();
            let length = bytes.len().min(NAME_LEN - 1);
            name[..length].copy_from_slice(&bytes[..length]);
            directory.extend_from_slice(&name);
        }
        self.directory = directory;
    }

    fn select(&mut self, item: u16) {
        self.selector = item;
        self.offset = 0;
    }

    fn item(&self) -> &[u8] {
        match self.selector {
            0 => SIGNATURE,
            1 => &REVISION,
            FILE_DIR_SELECT => &self.directory,
            _ => self
                .files
                .iter()
                .find(|file| file.select == self.selector)
                .map(|file| file.data.as_slice())
                .unwrap_or(&[]),
        }
    }

    /// Handle an I/O read; returns false for unrelated ports.
    pub fn read(&mut self, port: u16, data: &mut [u8]) -> bool {
        match port {
            SELECTOR_PORT => {
                data.fill(0);
                true
            }
            DATA_PORT => {
                let start = self.offset;
                let bytes = self.item();
                for (index, byte) in data.iter_mut().enumerate() {
                    *byte = bytes.get(start + index).copied().unwrap_or(0);
                }
                self.offset = start + data.len();
                true
            }
            _ => false,
        }
    }

    /// Handle an I/O write; returns false for unrelated ports.
    pub fn write(&mut self, port: u16, data: &[u8]) -> bool {
        match port {
            SELECTOR_PORT => {
                let mut value = [0u8; 2];
                for (index, byte) in data.iter().take(2).enumerate() {
                    value[index] = *byte;
                }
                self.select(u16::from_le_bytes(value));
                true
            }
            DATA_PORT => {
                if let Some(file) = self
                    .files
                    .iter_mut()
                    .find(|file| file.select == self.selector)
                {
                    let end = self.offset + data.len();
                    if file.data.len() < end {
                        file.data.resize(end, 0);
                    }
                    file.data[self.offset..end].copy_from_slice(data);
                }
                self.offset += data.len();
                true
            }
            _ => false,
        }
    }
}
