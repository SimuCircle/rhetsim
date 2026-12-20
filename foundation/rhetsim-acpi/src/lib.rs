//! Generic ACPI table container (RSDP/RSDT/XSDT, pointer fixups and layouts).
//!
//! Architecture components only provide table content and signatures through
//! [`SystemDescSink::add_acpi_table`]; this crate owns the generic ACPI
//! container, checksum handling, memory layout and QEMU fw_cfg linker/loader
//! script generation.

use rhetsim_kit::error::{OmniError, OmniResult};
use rhetsim_kit::system_desc::{PropValue, SystemDescSink};

/// Standard ACPI table header length.
pub const HEADER_LEN: usize = 36;
/// Fixed ACPI Description Table signature.
pub const FADT_SIGNATURE: [u8; 4] = *b"FACP";
/// Differentiated System Description Table signature.
pub const DSDT_SIGNATURE: [u8; 4] = *b"DSDT";
/// Firmware ACPI Control Structure signature.
pub const FACS_SIGNATURE: [u8; 4] = *b"FACS";
/// RSDP location (inside the reserved 0xa0000-0xfffff window).
pub const DEFAULT_MEMORY_BASE: u64 = 0x000e_0000;

/// QEMU fw_cfg loader command entry size.
pub const LOADER_ENTRY_SIZE: usize = 128;
const LOADER_FILE_NAME_SIZE: usize = 56;
const LOADER_ALLOCATE: u32 = 1;
/// AddPointer loader command id.
pub const LOADER_ADD_POINTER: u32 = 2;
/// AddChecksum loader command id.
pub const LOADER_ADD_CHECKSUM: u32 = 3;
const LOADER_ALLOC_HIGH: u8 = 1;

/// ACPI table checksum: byte value that makes the table sum to zero.
pub fn checksum(bytes: &[u8]) -> u8 {
    0u8.wrapping_sub(bytes.iter().fold(0u8, |sum, byte| sum.wrapping_add(*byte)))
}

/// Build a standard 36-byte ACPI table header.
pub fn table_header(signature: &[u8; 4], revision: u8, length: usize) -> Vec<u8> {
    let mut table = vec![0u8; length];
    table[0..4].copy_from_slice(signature);
    put_u32(&mut table, 4, length as u32);
    table[8] = revision;
    table[10..16].copy_from_slice(b"RHETSI");
    table[16..24].copy_from_slice(b"RHETSIM ");
    put_u32(&mut table, 24, 1);
    table[28..32].copy_from_slice(b"RHET");
    put_u32(&mut table, 32, 1);
    table
}

/// Fill a table's checksum field at byte 9.
pub fn finish_table(table: &mut [u8]) {
    if table.len() > 9 {
        table[9] = 0;
        table[9] = checksum(table);
    }
}

fn put_u32(buf: &mut [u8], offset: usize, value: u32) {
    buf[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_u64(buf: &mut [u8], offset: usize, value: u64) {
    buf[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

/// One table supplied by a component.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpiTable {
    /// Table signature (`FACP`, `APIC`, ...).
    pub signature: [u8; 4],
    /// Complete table bytes including its 36-byte header.
    pub data: Vec<u8>,
}

/// Generic ACPI table set populated through [`SystemDescSink::add_acpi_table`].
#[derive(Debug, Clone, Default)]
pub struct AcpiTableSet {
    tables: Vec<AcpiTable>,
}

impl AcpiTableSet {
    /// Create an empty table set.
    pub fn new() -> Self {
        Self::default()
    }

    /// Tables in insertion order.
    pub fn tables(&self) -> &[AcpiTable] {
        &self.tables
    }

    /// Add one table after validating its signature and header length.
    pub fn add_table(&mut self, signature: [u8; 4], data: Vec<u8>) -> OmniResult<()> {
        if data.len() < HEADER_LEN {
            return Err(OmniError::InvalidConfig(format!(
                "ACPI table '{}' is shorter than the {HEADER_LEN}-byte header",
                String::from_utf8_lossy(&signature)
            )));
        }
        if data[0..4] != signature {
            return Err(OmniError::InvalidConfig(format!(
                "ACPI table signature mismatch: expected {}, table header has {}",
                String::from_utf8_lossy(&signature),
                String::from_utf8_lossy(&data[0..4])
            )));
        }
        let declared = u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;
        if declared != data.len() {
            return Err(OmniError::InvalidConfig(format!(
                "ACPI table '{}' declares length {declared}, payload is {} bytes",
                String::from_utf8_lossy(&signature),
                data.len()
            )));
        }
        if self.tables.iter().any(|table| table.signature == signature) {
            return Err(OmniError::InvalidConfig(format!(
                "duplicate ACPI table signature '{}'",
                String::from_utf8_lossy(&signature)
            )));
        }
        self.tables.push(AcpiTable { signature, data });
        Ok(())
    }

    fn is_xsdt_table(table: &AcpiTable) -> bool {
        table.signature != FACS_SIGNATURE
            && table.signature != *b"RSDP"
            && table.signature != *b"RSDT"
            && table.signature != *b"XSDT"
    }

    /// Build a memory-resident ACPI set (RSDP + RSDT + XSDT + tables).
    ///
    /// The returned regions are ready to be loaded at their absolute guest
    /// addresses; `rsdp_addr` is the address to publish to the guest.
    pub fn memory_layout(&self, base: u64) -> OmniResult<MemoryAcpi> {
        let mut tables = self.tables.clone();
        let xsdt_tables: Vec<usize> = tables
            .iter()
            .enumerate()
            .filter(|(_, table)| Self::is_xsdt_table(table))
            .map(|(index, _)| index)
            .collect();
        let entry_count = xsdt_tables.len();

        let align8 = |value: u64| (value + 7) & !7;
        let rsdp_off = 0u64;
        let rsdt_off = align8(rsdp_off + 36);
        let rsdt_len = (HEADER_LEN + 4 * entry_count) as u64;
        let xsdt_off = align8(rsdt_off + rsdt_len);
        let xsdt_len = (HEADER_LEN + 8 * entry_count) as u64;
        let mut cursor = align8(xsdt_off + xsdt_len);
        let mut table_offsets = Vec::with_capacity(tables.len());
        for table in &tables {
            let offset = align8(cursor);
            table_offsets.push(offset);
            cursor = offset + table.data.len() as u64;
        }

        let table_addr = |signature: [u8; 4]| -> Option<u64> {
            tables
                .iter()
                .position(|table| table.signature == signature)
                .map(|index| base + table_offsets[index])
        };
        let dsdt_addr = table_addr(DSDT_SIGNATURE);
        let facs_addr = table_addr(FACS_SIGNATURE);

        // Patch standard FADT pointers after addresses are known.
        if let Some(fadt_index) = tables
            .iter()
            .position(|table| table.signature == FADT_SIGNATURE)
        {
            let fadt = &mut tables[fadt_index].data;
            if fadt.len() >= 0x2c {
                let facs32 = facs_addr.map(|addr| addr as u32).unwrap_or(0);
                let dsdt32 = dsdt_addr.map(|addr| addr as u32).unwrap_or(0);
                put_u32(fadt, 0x24, facs32);
                put_u32(fadt, 0x28, dsdt32);
            }
            if fadt.len() >= 0x8c {
                put_u64(fadt, 0x84, facs_addr.unwrap_or(0));
            }
            if fadt.len() >= 0x94 {
                put_u64(fadt, 0x8c, dsdt_addr.unwrap_or(0));
            }
        }
        for table in &mut tables {
            if table.signature != FACS_SIGNATURE {
                finish_table(&mut table.data);
            }
        }

        let mut rsdt = table_header(b"RSDT", 1, HEADER_LEN + 4 * entry_count);
        let mut xsdt = table_header(b"XSDT", 1, HEADER_LEN + 8 * entry_count);
        for (slot, index) in xsdt_tables.iter().enumerate() {
            let addr = base + table_offsets[*index];
            let addr32 = u32::try_from(addr).map_err(|_| {
                OmniError::InvalidConfig(format!(
                    "ACPI table '{}' address {addr:#x} does not fit the RSDT 32-bit entry",
                    String::from_utf8_lossy(&tables[*index].signature)
                ))
            })?;
            put_u32(&mut rsdt, HEADER_LEN + slot * 4, addr32);
            put_u64(&mut xsdt, HEADER_LEN + slot * 8, addr);
        }
        finish_table(&mut rsdt);
        finish_table(&mut xsdt);

        let rsdt_addr = base + rsdt_off;
        let xsdt_addr = base + xsdt_off;
        let rsdt_addr32 = u32::try_from(rsdt_addr).map_err(|_| {
            OmniError::InvalidConfig(format!("RSDT address {rsdt_addr:#x} does not fit u32"))
        })?;
        let mut rsdp = vec![0u8; 36];
        rsdp[0..8].copy_from_slice(b"RSD PTR ");
        rsdp[9..15].copy_from_slice(b"RHETSI");
        rsdp[15] = 2;
        put_u32(&mut rsdp, 16, rsdt_addr32);
        put_u32(&mut rsdp, 20, 36);
        put_u64(&mut rsdp, 24, xsdt_addr);
        rsdp[8] = checksum(&rsdp[..20]);
        rsdp[32] = checksum(&rsdp);

        let mut regions = Vec::with_capacity(tables.len() + 3);
        regions.push((base + rsdp_off, rsdp));
        regions.push((rsdt_addr, rsdt));
        regions.push((xsdt_addr, xsdt));
        for (table, offset) in tables.into_iter().zip(table_offsets) {
            regions.push((base + offset, table.data));
        }
        Ok(MemoryAcpi {
            rsdp_addr: base,
            regions,
        })
    }

    /// Build the QEMU fw_cfg `etc/acpi/tables` blob and `etc/table-loader`
    /// script for firmware boots.
    pub fn firmware_layout(&self) -> OmniResult<FirmwareAcpi> {
        let tables: Vec<AcpiTable> = self.tables.clone();
        let xsdt_indices: Vec<usize> = tables
            .iter()
            .enumerate()
            .filter(|(_, table)| Self::is_xsdt_table(table))
            .map(|(index, _)| index)
            .collect();
        let entry_count = xsdt_indices.len();
        let align4 = |value: usize| (value + 3) & !3;
        let xsdt_len = HEADER_LEN + 8 * entry_count;
        let mut cursor = align4(xsdt_len);
        let mut offsets = Vec::with_capacity(tables.len());
        for table in &tables {
            let offset = align4(cursor);
            offsets.push(offset);
            cursor = offset + table.data.len();
        }
        let tables_len = cursor;

        // FACS has its own layout (no standard ACPI header checksum byte at
        // offset 9); every other table starts with a zeroed checksum slot
        // that the loader fills after relative pointers are relocated.
        let mut table_data: Vec<Vec<u8>> = tables
            .iter()
            .map(|table| {
                let mut data = table.data.clone();
                if table.signature != FACS_SIGNATURE && data.len() > 9 {
                    data[9] = 0;
                }
                data
            })
            .collect();
        let table_offset = |signature: [u8; 4]| -> Option<u64> {
            tables
                .iter()
                .position(|table| table.signature == signature)
                .map(|index| offsets[index] as u64)
        };
        let dsdt_offset = table_offset(DSDT_SIGNATURE);
        let facs_offset = table_offset(FACS_SIGNATURE);
        let fadt_index = tables
            .iter()
            .position(|table| table.signature == FADT_SIGNATURE);
        if let Some(index) = fadt_index {
            let fadt = &mut table_data[index];
            // In the fw_cfg high allocation the table base is not known until
            // the loader runs, so 64-bit fields carry relative offsets that
            // ADD_POINTER relocates; 32-bit legacy fields stay zero and the
            // OS uses the X_ fields (ACPI 2.0+).
            if fadt.len() >= 0x2c {
                put_u32(fadt, 0x24, 0);
                put_u32(fadt, 0x28, 0);
            }
            if fadt.len() >= 0x8c {
                put_u64(fadt, 0x84, facs_offset.unwrap_or(0));
            }
            if fadt.len() >= 0x94 {
                put_u64(fadt, 0x8c, dsdt_offset.unwrap_or(0));
            }
        }

        let mut xsdt = table_header(b"XSDT", 1, xsdt_len);
        for (slot, index) in xsdt_indices.iter().enumerate() {
            put_u64(&mut xsdt, HEADER_LEN + slot * 8, offsets[*index] as u64);
        }
        xsdt[9] = 0;

        let mut blob = vec![0u8; tables_len];
        blob[..xsdt.len()].copy_from_slice(&xsdt);
        for (index, data) in table_data.iter().enumerate() {
            let offset = offsets[index];
            blob[offset..offset + data.len()].copy_from_slice(data);
        }

        let file = "etc/acpi/tables";
        let mut loader = Vec::new();
        loader.extend_from_slice(&loader_allocate(file, 0x1000, LOADER_ALLOC_HIGH));
        for slot in 0..entry_count {
            loader.extend_from_slice(&loader_add_pointer(
                file,
                file,
                (HEADER_LEN + slot * 8) as u32,
                8,
            ));
        }
        if let Some(index) = fadt_index {
            let fadt_len = table_data[index].len();
            if fadt_len >= 0x8c && facs_offset.is_some() {
                loader.extend_from_slice(&loader_add_pointer(
                    file,
                    file,
                    (offsets[index] + 0x84) as u32,
                    8,
                ));
            }
            if fadt_len >= 0x94 && dsdt_offset.is_some() {
                loader.extend_from_slice(&loader_add_pointer(
                    file,
                    file,
                    (offsets[index] + 0x8c) as u32,
                    8,
                ));
            }
        }
        // The XSDT checksum must run after the XSDT entry pointers have been
        // relocated by the loader, so it cannot be prefilled in the blob.
        loader.extend_from_slice(&loader_add_checksum(file, 9, 0, xsdt_len as u32));
        for (index, table) in tables.iter().enumerate() {
            if table.signature == FACS_SIGNATURE {
                continue;
            }
            loader.extend_from_slice(&loader_add_checksum(
                file,
                (offsets[index] + 9) as u32,
                offsets[index] as u32,
                table.data.len() as u32,
            ));
        }
        Ok(FirmwareAcpi {
            tables: blob,
            loader,
        })
    }
}

impl SystemDescSink for AcpiTableSet {
    fn add_node(&mut self, _path: &str) -> OmniResult<()> {
        Err(OmniError::InvalidConfig(
            "ACPI sink does not accept device-tree nodes".to_string(),
        ))
    }

    fn set_property(&mut self, _path: &str, _name: &str, _value: PropValue) -> OmniResult<()> {
        Err(OmniError::InvalidConfig(
            "ACPI sink does not accept device-tree properties".to_string(),
        ))
    }

    fn add_acpi_table(&mut self, signature: [u8; 4], table: Vec<u8>) -> OmniResult<()> {
        self.add_table(signature, table)
    }
}

/// Memory-resident ACPI regions ready for loading.
#[derive(Debug, Clone)]
pub struct MemoryAcpi {
    /// RSDP address to publish to the guest.
    pub rsdp_addr: u64,
    /// `(address, bytes)` regions. All addresses are absolute guest addresses.
    pub regions: Vec<(u64, Vec<u8>)>,
}

/// Firmware fw_cfg ACPI tables and loader script.
#[derive(Debug, Clone)]
pub struct FirmwareAcpi {
    /// `etc/acpi/tables` contents: XSDT container plus tables.
    pub tables: Vec<u8>,
    /// `etc/table-loader` contents (128-byte QEMU loader commands).
    pub loader: Vec<u8>,
}

fn loader_entry(kind: u32) -> [u8; LOADER_ENTRY_SIZE] {
    let mut entry = [0u8; LOADER_ENTRY_SIZE];
    entry[0..4].copy_from_slice(&kind.to_le_bytes());
    entry
}

fn loader_name(entry: &mut [u8; LOADER_ENTRY_SIZE], offset: usize, name: &str) {
    let bytes = name.as_bytes();
    let length = bytes.len().min(LOADER_FILE_NAME_SIZE - 1);
    entry[offset..offset + length].copy_from_slice(&bytes[..length]);
}

fn loader_allocate(name: &str, alignment: u32, zone: u8) -> [u8; LOADER_ENTRY_SIZE] {
    let mut entry = loader_entry(LOADER_ALLOCATE);
    loader_name(&mut entry, 4, name);
    entry[60..64].copy_from_slice(&alignment.to_le_bytes());
    entry[64] = zone;
    entry
}

fn loader_add_pointer(
    pointer_file: &str,
    pointee_file: &str,
    pointer_offset: u32,
    pointer_size: u8,
) -> [u8; LOADER_ENTRY_SIZE] {
    let mut entry = loader_entry(LOADER_ADD_POINTER);
    loader_name(&mut entry, 4, pointer_file);
    loader_name(&mut entry, 60, pointee_file);
    entry[116..120].copy_from_slice(&pointer_offset.to_le_bytes());
    entry[120] = pointer_size;
    entry
}

fn loader_add_checksum(
    file: &str,
    result_offset: u32,
    start: u32,
    length: u32,
) -> [u8; LOADER_ENTRY_SIZE] {
    let mut entry = loader_entry(LOADER_ADD_CHECKSUM);
    loader_name(&mut entry, 4, file);
    entry[60..64].copy_from_slice(&result_offset.to_le_bytes());
    entry[64..68].copy_from_slice(&start.to_le_bytes());
    entry[68..72].copy_from_slice(&length.to_le_bytes());
    entry
}
