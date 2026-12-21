//! Minimal ACPI tables for an x86 KVM guest.
//!
//! This module builds the x86 table content (FADT, MADT, MCFG, DSDT, FACS,
//! VIOT and AML) and owns the x86 firmware boot policy: the QEMU fw_cfg
//! `etc/acpi/tables` blob and `etc/table-loader` script. The generic container
//! (RSDP/RSDT/XSDT, pointer fixups, checksums and memory layout) lives in
//! `rhetsim-acpi` and is driven through the `SystemDescriber` contract.
//!
//! The MADT enumerates the local APICs and the in-kernel IOAPIC; the MCFG
//! describes the PCIe ECAM window; the DSDT gives PCI0 its bus, I/O, 32-bit
//! and 64-bit MMIO windows. The FADT advertises the SMI_CMD and PM1 blocks
//! backed by the tiny PM model in `KvmCpu`, which is enough for Linux to
//! enable the ACPI interpreter.

use crate::KvmCpu;
use rhetsim_acpi::{
    AcpiTable, AcpiTableSet, DSDT_SIGNATURE, FACS_SIGNATURE, FADT_SIGNATURE, HEADER_LEN,
};
use rhetsim_kit::error::{RhetError, RhetResult};
use rhetsim_kit::system_desc::{
    SystemDescCtx, SystemDescFormat, SystemDescFormats, SystemDescSink, SystemDescriber,
};
use rhetsim_pci::{PciHostWindows, ROOT_PORT_DEVICES, ROOT_PORT_GSI_BASE};

pub use rhetsim_acpi::checksum;

/// QEMU fw_cfg loader command entry size.
pub const LOADER_ENTRY_SIZE: usize = 128;
const LOADER_FILE_NAME_SIZE: usize = 56;
const LOADER_ALLOCATE: u32 = 1;
/// AddPointer loader command id.
pub const LOADER_ADD_POINTER: u32 = 2;
/// AddChecksum loader command id.
pub const LOADER_ADD_CHECKSUM: u32 = 3;
const LOADER_ALLOC_HIGH: u8 = 1;

/// Default RSDP location (inside the reserved 0xa0000-0xfffff window).
pub const RSDP_ADDR: u64 = 0x000e_0000;
const IOAPIC_ADDR: u32 = 0xfec0_0000;
const LOCAL_APIC_ADDR: u32 = 0xfee0_0000;

fn put_u16(buf: &mut [u8], offset: usize, value: u16) {
    buf[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn put_u32(buf: &mut [u8], offset: usize, value: u32) {
    buf[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_u64(buf: &mut [u8], offset: usize, value: u64) {
    buf[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

fn table_header(signature: &[u8; 4], revision: u8, length: usize) -> Vec<u8> {
    rhetsim_acpi::table_header(signature, revision, length)
}

fn finish(table: &mut [u8]) {
    rhetsim_acpi::finish_table(table);
}

fn gas(buf: &mut [u8], offset: usize, width: u8, access: u8, address: u64) {
    buf[offset] = 1; // System I/O
    buf[offset + 1] = width;
    buf[offset + 2] = 0;
    buf[offset + 3] = access;
    put_u64(buf, offset + 4, address);
}

fn fadt() -> Vec<u8> {
    // ACPI 5.0 FADT (268 bytes).
    let mut table = table_header(b"FACP", 5, 268);
    put_u16(&mut table, 0x2e, 9); // SCI_INT
    put_u32(&mut table, 0x30, 0xb2); // SMI_CMD
    table[0x34] = 0xf1; // ACPI_ENABLE
    table[0x35] = 0xf0; // ACPI_DISABLE
    put_u32(&mut table, 0x38, 0x600); // PM1a_EVT_BLK
    put_u32(&mut table, 0x40, 0x604); // PM1a_CNT_BLK
    put_u32(&mut table, 0x4c, 0x608); // PM_TMR_BLK
    table[0x58] = 4; // PM1_EVT_LEN
    table[0x59] = 2; // PM1_CNT_LEN
    table[0x5b] = 4; // PM_TMR_LEN
    put_u32(&mut table, 0x70, (1 << 8) | (1 << 10)); // TMR_VAL_EXT | RESET_REG_SUP
    gas(&mut table, 0x74, 8, 1, 0xcf9); // RESET_REG (System I/O, byte access)
    table[0x80] = 0x06; // RESET_VALUE (SYS_RST | RST_CPU)
    gas(&mut table, 0x94, 32, 3, 0x600); // X_PM1a_EVT_BLK
    gas(&mut table, 0xac, 16, 2, 0x604); // X_PM1a_CNT_BLK
    gas(&mut table, 0xd0, 32, 3, 0x608); // X_PM_TMR_BLK
    finish(&mut table);
    table
}

fn facs() -> Vec<u8> {
    let mut table = vec![0u8; 64];
    table[0..4].copy_from_slice(b"FACS");
    put_u32(&mut table, 4, 64);
    table[32] = 2; // version
    table
}

fn madt(cpu_count: usize) -> Vec<u8> {
    let entries = cpu_count * 8 + 12 + 10;
    let mut table = table_header(b"APIC", 5, 44 + entries);
    put_u32(&mut table, 36, LOCAL_APIC_ADDR);
    put_u32(&mut table, 40, 1); // PCAT_COMPAT

    let mut offset = 44;
    for cpu in 0..cpu_count {
        table[offset] = 0; // Processor Local APIC
        table[offset + 1] = 8;
        table[offset + 2] = cpu as u8; // ACPI processor ID
        table[offset + 3] = cpu as u8; // APIC ID
        put_u32(&mut table, offset + 4, 1); // enabled
        offset += 8;
    }

    table[offset] = 1; // IOAPIC
    table[offset + 1] = 12;
    table[offset + 2] = 0; // IOAPIC ID
    put_u32(&mut table, offset + 4, IOAPIC_ADDR);
    put_u32(&mut table, offset + 8, 0); // GSI base
    offset += 12;

    // ISA IRQ0 is wired to GSI2 on a PC.
    table[offset] = 2; // Interrupt Source Override
    table[offset + 1] = 10;
    table[offset + 2] = 0; // bus 0 (ISA)
    table[offset + 3] = 0; // source IRQ0
    put_u32(&mut table, offset + 4, 2); // GSI2
    put_u16(&mut table, offset + 8, 0); // conforms to bus
    finish(&mut table);
    table
}

/// Number of 1 MiB ECAM bus windows described by `ecam_size`.
fn ecam_bus_count(windows: &PciHostWindows) -> u16 {
    let buses = windows.ecam_size.saturating_add(0x000f_ffff) >> 20;
    buses.clamp(1, 256) as u16
}

fn mcfg(windows: PciHostWindows) -> Vec<u8> {
    let mut table = table_header(b"MCFG", 1, 44 + 16);
    put_u64(&mut table, 44, windows.ecam_base);
    put_u16(&mut table, 52, 0); // PCI segment group
    table[54] = 0; // start bus
    table[55] = (ecam_bus_count(&windows) - 1) as u8;
    finish(&mut table);
    table
}

/// Append an AML PkgLength for `content_len` bytes following the length
/// field. The encoded value includes the length field itself.
fn push_pkg_length(out: &mut Vec<u8>, content_len: usize) {
    let mut extra = 0usize;
    loop {
        let total = content_len + 1 + extra;
        let needed = if total <= 0x3f {
            0
        } else if total <= 0xfff {
            1
        } else if total <= 0xf_ffff {
            2
        } else {
            3
        };
        if needed == extra {
            match extra {
                0 => out.push(total as u8),
                1 => {
                    out.push(0x40 | (total & 0x0f) as u8);
                    out.push((total >> 4) as u8);
                }
                2 => {
                    out.push(0x80 | (total & 0x0f) as u8);
                    out.push((total >> 4) as u8);
                    out.push((total >> 12) as u8);
                }
                _ => {
                    out.push(0xC0 | (total & 0x0f) as u8);
                    out.push((total >> 4) as u8);
                    out.push((total >> 12) as u8);
                    out.push((total >> 20) as u8);
                }
            }
            return;
        }
        extra = needed;
    }
}

fn push_aml_const(out: &mut Vec<u8>, value: u32) {
    if value == 0 {
        out.push(0x00); // ZeroOp
    } else if value <= 0xff {
        out.push(0x0a); // BytePrefix
        out.push(value as u8);
    } else if value <= 0xffff {
        out.push(0x0b); // WordPrefix
        out.extend_from_slice(&(value as u16).to_le_bytes());
    } else {
        out.push(0x0c); // DWordPrefix
        out.extend_from_slice(&value.to_le_bytes());
    }
}

/// `_PRT` mapping each PCIe root port INTA# to its GSI.
fn dsdt_prt() -> Vec<u8> {
    let mut entries = Vec::new();
    for (index, device) in ROOT_PORT_DEVICES.iter().enumerate() {
        let address = (u32::from(*device) << 16) | 0xffff;
        let gsi = u32::from(ROOT_PORT_GSI_BASE) + index as u32;
        let mut entry = Vec::new();
        entry.push(0x04); // Package(4) element count
        entry.push(0x0c); // DWordPrefix
        entry.extend_from_slice(&address.to_le_bytes());
        entry.push(0x00); // pin
        entry.push(0x00); // source index
        push_aml_const(&mut entry, gsi);
        let mut package = Vec::new();
        package.push(0x12);
        push_pkg_length(&mut package, entry.len());
        package.extend_from_slice(&entry);
        entries.push(package);
    }
    let mut inner = Vec::new();
    inner.push(entries.len() as u8);
    for entry in entries {
        inner.extend_from_slice(&entry);
    }
    let mut body = vec![0x12]; // PackageOp
    push_pkg_length(&mut body, inner.len());
    body.extend_from_slice(&inner);
    body
}

/// AML resource template for `_CRS`.
fn dsdt_crs(windows: PciHostWindows) -> Vec<u8> {
    let mut descriptors = Vec::new();
    // WordBusNumber: bus 0..(ecam_buses-1), length = ecam_buses.
    let bus_count = ecam_bus_count(&windows);
    descriptors.extend_from_slice(&[
        0x88, 0x0d, 0x00, // WordBusNumber, length 13
        0x02, // bus number range
        0x0c, // ResourceProducer | MinFixed | MaxFixed | PosDecode
        0x00,
    ]);
    descriptors.extend_from_slice(&0u16.to_le_bytes()); // granularity
    descriptors.extend_from_slice(&0u16.to_le_bytes()); // min bus
    descriptors.extend_from_slice(&(bus_count - 1).to_le_bytes()); // max bus
    descriptors.extend_from_slice(&0u16.to_le_bytes()); // translation
    descriptors.extend_from_slice(&bus_count.to_le_bytes()); // length

    // Legacy CF8/CFC config I/O ports and the small PCIe I/O window.
    descriptors.extend_from_slice(&[0x47, 0x01, 0xf8, 0x0c, 0xf8, 0x0c, 0x01, 0x08]);
    descriptors.extend_from_slice(&[0x47, 0x01, 0x00, 0x10, 0xfe, 0x10, 0x01, 0xff]);

    let push_qword_memory = |out: &mut Vec<u8>, base: u64, size: u64| {
        out.extend_from_slice(&[0x8a, 0x2b, 0x00]); // QWordMemory, length 43
        out.extend_from_slice(&[0x00, 0x0c, 0x01]);
        out.extend_from_slice(&0u64.to_le_bytes()); // granularity
        out.extend_from_slice(&base.to_le_bytes());
        let max = base.saturating_add(size).saturating_sub(1);
        out.extend_from_slice(&max.to_le_bytes());
        out.extend_from_slice(&0u64.to_le_bytes()); // translation
        out.extend_from_slice(&size.to_le_bytes());
    };

    let mmio_end = windows.mmio_base.saturating_add(windows.mmio_size);
    if windows.mmio_size <= u64::from(u32::MAX)
        && windows.mmio_base <= u64::from(u32::MAX)
        && mmio_end <= 0x1_0000_0000
    {
        // Memory32Fixed.
        descriptors.extend_from_slice(&[0x86, 0x09, 0x00, 0x01]);
        descriptors.extend_from_slice(&(windows.mmio_base as u32).to_le_bytes());
        descriptors.extend_from_slice(&(windows.mmio_size as u32).to_le_bytes());
    } else {
        push_qword_memory(&mut descriptors, windows.mmio_base, windows.mmio_size);
    }
    if let (Some(base), Some(size)) = (windows.mmio64_base, windows.mmio64_size) {
        push_qword_memory(&mut descriptors, base, size);
    }
    descriptors.extend_from_slice(&[0x79, 0x00]); // EndTag; checksum 0

    let mut crs = vec![0x08, 0x5f, 0x43, 0x52, 0x53, 0x11]; // Name(_CRS, Buffer
    let mut buffer = Vec::new();
    if descriptors.len() <= 0xff {
        buffer.push(0x0a);
        buffer.push(descriptors.len() as u8);
    } else if descriptors.len() <= 0xffff {
        buffer.push(0x0b);
        buffer.extend_from_slice(&(descriptors.len() as u16).to_le_bytes());
    } else {
        buffer.push(0x0c);
        buffer.extend_from_slice(&(descriptors.len() as u32).to_le_bytes());
    }
    buffer.extend_from_slice(&descriptors);
    push_pkg_length(&mut crs, buffer.len());
    crs.extend_from_slice(&buffer);
    crs
}

fn dsdt(windows: PciHostWindows) -> Vec<u8> {
    // Scope(\_SB) { Device(PCI0) { _HID, _CID, _UID, _OSC, _PRT, _CRS } }
    // plus root-level Name(\_S5, Package(2) { 0, 0 }). The _OSC method is
    // fixed AML compiled from ASL with iasl; all topology-dependent tables
    // are generated from the active PciHostWindows configuration.
    const HID_CID_UID: &[u8] = &[
        0x08, 0x5f, 0x48, 0x49, 0x44, 0x0c, 0x41, 0xd0, 0x0a, 0x08, 0x08, 0x5f, 0x43, 0x49, 0x44,
        0x0c, 0x41, 0xd0, 0x0a, 0x03, 0x08, 0x5f, 0x55, 0x49, 0x44, 0x00,
    ];
    const OSC_METHOD: &[u8] = &[
        0x14, 0x44, 0x07, 0x5f, 0x4f, 0x53, 0x43, 0x0c, 0x8a, 0x6b, 0x00, 0x43, 0x44, 0x57, 0x31,
        0xa0, 0x46, 0x05, 0x93, 0x68, 0x11, 0x13, 0x0a, 0x10, 0x5b, 0x4d, 0xdb, 0x33, 0xf7, 0x1f,
        0x1c, 0x40, 0x96, 0x57, 0x74, 0x41, 0xc0, 0x3d, 0xd7, 0x66, 0xa0, 0x30, 0x93, 0x69, 0x01,
        0xa0, 0x1e, 0x93, 0x6a, 0x0a, 0x03, 0x8a, 0x6b, 0x0a, 0x08, 0x43, 0x44, 0x57, 0x33, 0x7b,
        0x43, 0x44, 0x57, 0x33, 0x0a, 0x10, 0x43, 0x44, 0x57, 0x33, 0x70, 0x00, 0x43, 0x44, 0x57,
        0x33, 0xa1, 0x0c, 0x7d, 0x43, 0x44, 0x57, 0x31, 0x0a, 0x10, 0x43, 0x44, 0x57, 0x33, 0xa1,
        0x0c, 0x7d, 0x43, 0x44, 0x57, 0x31, 0x0a, 0x08, 0x43, 0x44, 0x57, 0x33, 0xa1, 0x0c, 0x7d,
        0x43, 0x44, 0x57, 0x31, 0x0a, 0x04, 0x43, 0x44, 0x57, 0x33, 0xa4, 0x6b,
    ];
    const S5: &[u8] = &[0x08, 0x5f, 0x53, 0x35, 0x5f, 0x12, 0x04, 0x02, 0x00, 0x00];

    let mut prt = vec![0x08, 0x5f, 0x50, 0x52, 0x54]; // Name(_PRT,
    prt.extend_from_slice(&dsdt_prt());
    let mut device_body = b"PCI0".to_vec();
    device_body.extend_from_slice(HID_CID_UID);
    device_body.extend_from_slice(OSC_METHOD);
    device_body.extend_from_slice(&prt);
    device_body.extend_from_slice(&dsdt_crs(windows));

    let mut device = vec![0x5b, 0x82]; // DeviceOp
    push_pkg_length(&mut device, device_body.len());
    device.extend_from_slice(&device_body);

    let mut scope_body = b"_SB_".to_vec();
    scope_body.extend_from_slice(&device);
    let mut aml = vec![0x10]; // ScopeOp
    push_pkg_length(&mut aml, scope_body.len());
    aml.extend_from_slice(&scope_body);
    aml.extend_from_slice(S5);

    let mut table = table_header(b"DSDT", 2, 36 + aml.len());
    table[36..].copy_from_slice(&aml);
    finish(&mut table);
    table
}

pub fn viot(iommu_bdf: u16) -> Vec<u8> {
    // VIOT: a PCI range covering the buses after the IOMMU's own bus, plus
    // the virtio-iommu PCI node. The IOMMU and devices attached before it
    // (boot disks) must stay outside its scope.
    let start_bus = (iommu_bdf >> 8).wrapping_add(1);
    let mut table = table_header(b"VIOT", 0, 88);
    put_u16(&mut table, 36, 2); // node_count
    put_u16(&mut table, 38, 48); // node_offset

    // acpi_viot_pci_range at table offset 48.
    table[48] = 0x01;
    put_u16(&mut table, 50, 24);
    put_u32(&mut table, 52, 0); // endpoint_start
    put_u16(&mut table, 56, 0); // segment_start
    put_u16(&mut table, 58, 0); // segment_end
    put_u16(&mut table, 60, start_bus << 8); // BDF start
    put_u16(&mut table, 62, 0x0fff); // BDF end: bus 15, all dev/fn
    put_u16(&mut table, 64, 72); // output IOMMU node offset

    // acpi_viot_virtio_iommu_pci at table offset 72.
    table[72] = 0x03;
    put_u16(&mut table, 74, 16);
    put_u16(&mut table, 76, 0); // segment
    put_u16(&mut table, 78, iommu_bdf);
    finish(&mut table);
    table
}

/// ACPI table contributor for the x86 machine core.
pub struct AcpiDescriber {
    cpu_count: usize,
    viot_iommu_bdf: Option<u16>,
    pci_windows: Option<PciHostWindows>,
}

impl AcpiDescriber {
    /// Create an ACPI describer for `cpu_count` local APICs.
    pub fn new(cpu_count: usize, viot_iommu_bdf: Option<u16>) -> Self {
        Self {
            cpu_count,
            viot_iommu_bdf,
            pci_windows: None,
        }
    }

    /// Override the PCIe ECAM/MMIO windows described by MCFG and DSDT.
    pub fn with_pci_windows(mut self, windows: PciHostWindows) -> Self {
        self.pci_windows = Some(windows);
        self
    }
}

/// Derive PCI host windows from a manifest PCI host unit config in `ctx`.
fn pci_windows_from_ctx(ctx: &SystemDescCtx<'_>) -> Option<PciHostWindows> {
    for unit in ctx.units {
        let Some(object) = unit.config.as_object() else {
            continue;
        };
        if ![
            "ecam_base",
            "ecam_size",
            "mmio_base",
            "mmio_size",
            "mmio64_base",
            "mmio64_size",
            "x86_lpc",
        ]
        .iter()
        .any(|key| object.contains_key(*key))
        {
            continue;
        }
        let value = |key: &str, default: u64| {
            object
                .get(key)
                .and_then(|value| value.as_u64())
                .unwrap_or(default)
        };
        let mmio64_base = object.get("mmio64_base").and_then(|value| value.as_u64());
        let mmio64_size = object.get("mmio64_size").and_then(|value| value.as_u64());
        return Some(PciHostWindows {
            ecam_base: value("ecam_base", 0x3000_0000),
            ecam_size: value("ecam_size", 0x0100_0000),
            mmio_base: value("mmio_base", 0x4000_0000),
            mmio_size: value("mmio_size", 0x4000_0000),
            mmio64_base,
            mmio64_size,
        });
    }
    None
}

impl SystemDescriber for AcpiDescriber {
    fn supported_formats(&self) -> SystemDescFormats {
        SystemDescFormats::ACPI
    }

    fn describe(
        &mut self,
        ctx: &SystemDescCtx<'_>,
        out: &mut dyn SystemDescSink,
    ) -> RhetResult<()> {
        if self.cpu_count == 0 || self.cpu_count > 256 {
            return Err(RhetError::InvalidConfig(format!(
                "invalid ACPI CPU count {}",
                self.cpu_count
            )));
        }
        let windows = self
            .pci_windows
            .or_else(|| pci_windows_from_ctx(ctx))
            .unwrap_or_default();
        out.add_acpi_table(*b"FACP", fadt())?;
        out.add_acpi_table(*b"APIC", madt(self.cpu_count))?;
        out.add_acpi_table(*b"DSDT", dsdt(windows))?;
        out.add_acpi_table(*b"FACS", facs())?;
        out.add_acpi_table(*b"MCFG", mcfg(windows))?;
        if let Some(bdf) = self.viot_iommu_bdf {
            out.add_acpi_table(*b"VIOT", viot(bdf))?;
        }
        Ok(())
    }
}

/// Collect the x86 ACPI tables through the `SystemDescriber` contract.
pub fn table_set(cpu_count: usize, viot_iommu_bdf: Option<u16>) -> RhetResult<AcpiTableSet> {
    table_set_with_windows(cpu_count, viot_iommu_bdf, None)
}

/// Collect x86 ACPI tables using explicit PCI host windows when provided.
pub fn table_set_with_windows(
    cpu_count: usize,
    viot_iommu_bdf: Option<u16>,
    windows: Option<PciHostWindows>,
) -> RhetResult<AcpiTableSet> {
    let mut describer = match windows {
        Some(windows) => AcpiDescriber::new(cpu_count, viot_iommu_bdf).with_pci_windows(windows),
        None => AcpiDescriber::new(cpu_count, viot_iommu_bdf),
    };
    let mut tables = AcpiTableSet::new();
    let ctx = SystemDescCtx {
        units: &[],
        board: Default::default(),
    };
    describer.describe(&ctx, &mut tables)?;
    Ok(tables)
}

/// Build and load the ACPI tables for `cpu_count` local APICs.
///
/// When `viot_iommu_bdf` is set, a VIOT table associates PCI buses 2-15 with
/// that virtio-iommu PCI function. Returns the RSDP address to store in
/// `boot_params.acpi_rsdp_addr`.
pub(crate) fn install_with_windows(
    cpu: &mut KvmCpu,
    cpu_count: usize,
    viot_iommu_bdf: Option<u16>,
    windows: Option<PciHostWindows>,
) -> RhetResult<u64> {
    let layout =
        table_set_with_windows(cpu_count, viot_iommu_bdf, windows)?.memory_layout(RSDP_ADDR)?;
    for (address, bytes) in &layout.regions {
        cpu.load(*address, bytes)?;
    }
    Ok(layout.rsdp_addr)
}

/// Firmware fw_cfg ACPI tables and loader script.
#[derive(Debug, Clone)]
pub struct FirmwareAcpi {
    /// `etc/acpi/tables` contents: XSDT container plus tables.
    pub tables: Vec<u8>,
    /// `etc/table-loader` contents (128-byte QEMU loader commands).
    pub loader: Vec<u8>,
}

fn is_xsdt_table(table: &AcpiTable) -> bool {
    table.signature != FACS_SIGNATURE
        && table.signature != *b"RSDP"
        && table.signature != *b"RSDT"
        && table.signature != *b"XSDT"
}

/// Build the QEMU fw_cfg `etc/acpi/tables` blob and `etc/table-loader`
/// script for firmware boots from a generic ACPI table set.
pub fn firmware_layout(set: &AcpiTableSet) -> RhetResult<FirmwareAcpi> {
    let tables: Vec<AcpiTable> = set.tables().to_vec();
    let xsdt_indices: Vec<usize> = tables
        .iter()
        .enumerate()
        .filter(|(_, table)| is_xsdt_table(table))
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

/// Build the ACPI tables and QEMU loader script for an OVMF firmware boot.
pub fn firmware_acpi(cpu_count: usize, viot_iommu_bdf: Option<u16>) -> RhetResult<FirmwareAcpi> {
    firmware_layout(&table_set(cpu_count, viot_iommu_bdf)?)
}

/// Build firmware ACPI tables using explicit PCI host windows.
pub fn firmware_acpi_with_windows(
    cpu_count: usize,
    viot_iommu_bdf: Option<u16>,
    windows: PciHostWindows,
) -> RhetResult<FirmwareAcpi> {
    firmware_layout(&table_set_with_windows(
        cpu_count,
        viot_iommu_bdf,
        Some(windows),
    )?)
}

/// System description behavior formats for the x86 CPU class.
pub fn behavior_formats() -> Vec<SystemDescFormat> {
    vec![SystemDescFormat::Acpi]
}
