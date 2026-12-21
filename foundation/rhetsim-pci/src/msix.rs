//! Shared MSI-X capability, table, and PBA handling for PCIe functions.
//!
//! Devices choose their vector count and BAR-relative table/PBA offsets; this
//! module owns the 16-byte table entry layout, the pending bit array, and the
//! MSI-X capability fields in PCI configuration space. Interrupt delivery
//! policy (global enable, masking, remapping) remains with each function.

use rhetsim_core::irq::MsiDesc;

use crate::config::PciConfig;

/// PCI capability ID for MSI-X.
pub const MSIX_CAP_ID: u8 = 0x11;
/// Maximum number of vectors representable by the 64-bit pending bit array.
pub const MAX_MSIX_VECTORS: usize = 64;

/// One 16-byte MSI-X table entry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MsixEntry {
    /// Message address.
    pub address: u64,
    /// Message data.
    pub data: u32,
    /// Vector control; bit 0 masks the vector.
    pub control: u32,
}

impl MsixEntry {
    /// Whether bit 0 of the vector control word masks this entry.
    pub fn masked(&self) -> bool {
        self.control & 1 != 0
    }

    /// Serialize the entry into the 16-byte MSI-X table layout.
    pub fn to_bytes(&self) -> [u8; 16] {
        let mut bytes = [0u8; 16];
        bytes[0..8].copy_from_slice(&self.address.to_le_bytes());
        bytes[8..12].copy_from_slice(&self.data.to_le_bytes());
        bytes[12..16].copy_from_slice(&self.control.to_le_bytes());
        bytes
    }

    /// Parse an entry from the 16-byte MSI-X table layout.
    pub fn from_bytes(bytes: &[u8; 16]) -> Self {
        Self {
            address: u64::from_le_bytes([
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
            ]),
            data: u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
            control: u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]),
        }
    }

    /// Build the MSI descriptor for this entry at `vector`.
    pub fn descriptor(&self, vector: u32) -> MsiDesc {
        MsiDesc {
            addr: self.address,
            data: self.data,
            vector,
        }
    }
}

/// MSI-X table and PBA state for one PCIe function.
#[derive(Debug, Clone)]
pub struct MsixTable {
    vectors: usize,
    bar: u8,
    table_offset: u64,
    pba_offset: u64,
    entries: Vec<MsixEntry>,
    pending: u64,
}

impl MsixTable {
    /// Create MSI-X state in BAR 0 with `vectors` entries.
    ///
    /// `table_offset` and `pba_offset` are BAR-relative byte offsets.
    pub fn new(vectors: usize, table_offset: u64, pba_offset: u64) -> Self {
        Self::with_bar(vectors, 0, table_offset, pba_offset)
    }

    /// Create MSI-X state in an explicit BAR with `vectors` entries.
    pub fn with_bar(vectors: usize, bar: u8, table_offset: u64, pba_offset: u64) -> Self {
        assert!(
            (1..=MAX_MSIX_VECTORS).contains(&vectors),
            "MSI-X vector count must be 1..={MAX_MSIX_VECTORS}"
        );
        assert!(bar < 8, "MSI-X BAR index must be 0..7");
        Self {
            vectors,
            bar,
            table_offset,
            pba_offset,
            entries: vec![MsixEntry::default(); vectors],
            pending: 0,
        }
    }

    /// Number of implemented vectors.
    pub fn vectors(&self) -> usize {
        self.vectors
    }

    /// BAR index containing the table and PBA.
    pub fn bar(&self) -> u8 {
        self.bar
    }

    /// BAR-relative table offset.
    pub fn table_offset(&self) -> u64 {
        self.table_offset
    }

    /// BAR-relative PBA offset.
    pub fn pba_offset(&self) -> u64 {
        self.pba_offset
    }

    /// Size of the table region in bytes.
    pub fn table_bytes(&self) -> u64 {
        (self.vectors * 16) as u64
    }

    /// Message Control table-size field (`vectors - 1`).
    pub fn table_size_field(&self) -> u16 {
        (self.vectors as u16) - 1
    }

    /// Copy of the entry for `vector`, if in range.
    pub fn entry(&self, vector: usize) -> Option<MsixEntry> {
        self.entries.get(vector).copied()
    }

    /// All table entries.
    pub fn entries(&self) -> &[MsixEntry] {
        &self.entries
    }

    /// Whether `vector` is masked (bit 0 of its control word).
    pub fn is_masked(&self, vector: usize) -> bool {
        self.entries.get(vector).is_some_and(MsixEntry::masked)
    }

    /// Build the MSI descriptor for `vector` from its table entry.
    pub fn descriptor(&self, vector: usize) -> Option<MsiDesc> {
        self.entries
            .get(vector)
            .map(|entry| entry.descriptor(vector as u32))
    }

    /// Read a byte from the table region at BAR-relative `offset`.
    pub fn read_table_byte(&self, offset: u64) -> u8 {
        let index = (offset / 16) as usize;
        let Some(entry) = self.entries.get(index) else {
            return 0;
        };
        entry.to_bytes()[(offset % 16) as usize]
    }

    /// Write a byte to the table region at BAR-relative `offset`.
    pub fn write_table_byte(&mut self, offset: u64, value: u8) {
        let index = (offset / 16) as usize;
        let Some(entry) = self.entries.get_mut(index) else {
            return;
        };
        let mut bytes = entry.to_bytes();
        bytes[(offset % 16) as usize] = value;
        *entry = MsixEntry::from_bytes(&bytes);
    }

    /// Write a byte slice to the table region at BAR-relative `offset`.
    pub fn write_table_bytes(&mut self, offset: u64, data: &[u8]) {
        for (index, byte) in data.iter().enumerate() {
            self.write_table_byte(offset + index as u64, *byte);
        }
    }

    /// Current pending bit array.
    pub fn pending(&self) -> u64 {
        self.pending
    }

    /// Set the pending bit for `vector`.
    pub fn set_pending(&mut self, vector: usize) {
        if vector < self.vectors {
            self.pending |= 1u64 << vector;
        }
    }

    /// Clear the pending bit for `vector`.
    pub fn clear_pending(&mut self, vector: usize) {
        if vector < self.vectors {
            self.pending &= !(1u64 << vector);
        }
    }

    /// Clear all pending bits.
    pub fn clear_all_pending(&mut self) {
        self.pending = 0;
    }

    /// Read a PBA byte at BAR-relative `offset`.
    pub fn read_pba_byte(&self, offset: u64) -> u8 {
        if offset >= 8 {
            return 0;
        }
        (self.pending >> (offset * 8)) as u8
    }

    /// Write a PBA byte at BAR-relative `offset`.
    ///
    /// The Pending Bit Array is read-only to the guest (PCIe MSI-X spec); the
    /// device clears a pending bit only when it delivers the message. Guest
    /// writes are ignored.
    pub fn write_pba_byte(&mut self, _offset: u64, _value: u8) {}

    /// Clear table entries and pending bits.
    pub fn reset(&mut self) {
        for entry in &mut self.entries {
            *entry = MsixEntry::default();
        }
        self.pending = 0;
    }

    /// Write the MSI-X capability in a `PciConfig` at `cap_offset`.
    ///
    /// `cap_offset` is the standard capability header offset in config space
    /// and `next` is the next capability pointer. The table and PBA offsets,
    /// BAR index, vector count, and capability ID are taken from this table.
    pub fn write_capability(&self, config: &mut PciConfig, cap_offset: usize, next: u8) {
        let data = config.data_mut();
        assert!(
            cap_offset + 12 <= data.len(),
            "MSI-X capability offset out of range"
        );
        data[cap_offset] = MSIX_CAP_ID;
        data[cap_offset + 1] = next;
        data[cap_offset + 2..cap_offset + 4]
            .copy_from_slice(&self.table_size_field().to_le_bytes());
        let table = (self.table_offset as u32 & !0x7) | u32::from(self.bar);
        data[cap_offset + 4..cap_offset + 8].copy_from_slice(&table.to_le_bytes());
        let pba = (self.pba_offset as u32 & !0x7) | u32::from(self.bar);
        data[cap_offset + 8..cap_offset + 12].copy_from_slice(&pba.to_le_bytes());
    }
}
