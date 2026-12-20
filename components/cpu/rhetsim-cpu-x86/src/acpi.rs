//! Minimal ACPI tables for an x86 KVM guest.
//!
//! This module only builds the x86 table content (FADT, MADT, MCFG, DSDT,
//! FACS, VIOT and AML). The generic container (RSDP/RSDT/XSDT, pointer
//! fixups, checksums, memory layout and the QEMU fw_cfg loader script) lives
//! in `rhetsim-acpi` and is driven through the `SystemDescriber` contract.
//!
//! The MADT enumerates the local APICs and the in-kernel IOAPIC; the MCFG
//! describes the PCIe ECAM window; the DSDT gives PCI0 its bus, I/O, 32-bit
//! and 64-bit MMIO windows. The FADT advertises the SMI_CMD and PM1 blocks
//! backed by the tiny PM model in `KvmCpu`, which is enough for Linux to
//! enable the ACPI interpreter.

use crate::KvmCpu;
use rhetsim_acpi::{AcpiTableSet, FirmwareAcpi};
use rhetsim_kit::error::{OmniError, OmniResult};
use rhetsim_kit::system_desc::{
    SystemDescCtx, SystemDescFormat, SystemDescFormats, SystemDescSink, SystemDescriber,
};
use rhetsim_pci::{ECAM_BASE, ECAM_BUSES};

pub use rhetsim_acpi::{checksum, LOADER_ADD_CHECKSUM, LOADER_ADD_POINTER, LOADER_ENTRY_SIZE};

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

fn mcfg() -> Vec<u8> {
    let mut table = table_header(b"MCFG", 1, 44 + 16);
    put_u64(&mut table, 44, ECAM_BASE);
    put_u16(&mut table, 52, 0); // PCI segment group
    table[54] = 0; // start bus
    table[55] = (ECAM_BUSES - 1) as u8;
    finish(&mut table);
    table
}

fn dsdt() -> Vec<u8> {
    // Scope(\_SB) { Device(PCI0) { _HID PNP0A08 (PCIe bus), _CID PNP0A03, _UID 0, _OSC
    // (PCIe UUID, revision 1, grants PCIe capability control), _PRT mapping
    // INTA# of the PCIe root ports at 00:04.0-00:1c.0 to GSIs 16-22, _CRS:
    // buses 0-15, 0xCF8 config ports, a small I/O window, a 256 MiB 32-bit
    // MMIO window and a 512 MiB 64-bit MMIO window at 0x100000000 } }, plus
    // Name(\_S5, Package(2) { 0, 0 }). Compiled from ASL with iasl.
    //
    // The _OSC method is the minimal PCIe negotiation Linux needs before it
    // treats the host bridge as a PCIe root complex.
    const AML: [u8; 363] = [
        0x10, 0x40, 0x16, 0x5f, 0x53, 0x42, 0x5f, 0x5b, 0x82, 0x48, 0x15, 0x50, 0x43, 0x49, 0x30,
        0x08, 0x5f, 0x48, 0x49, 0x44, 0x0c, 0x41, 0xd0, 0x0a, 0x08, 0x08, 0x5f, 0x43, 0x49, 0x44,
        0x0c, 0x41, 0xd0, 0x0a, 0x03, 0x08, 0x5f, 0x55, 0x49, 0x44, 0x00, 0x14, 0x44, 0x07, 0x5f,
        0x4f, 0x53, 0x43, 0x0c, 0x8a, 0x6b, 0x00, 0x43, 0x44, 0x57, 0x31, 0xa0, 0x46, 0x05, 0x93,
        0x68, 0x11, 0x13, 0x0a, 0x10, 0x5b, 0x4d, 0xdb, 0x33, 0xf7, 0x1f, 0x1c, 0x40, 0x96, 0x57,
        0x74, 0x41, 0xc0, 0x3d, 0xd7, 0x66, 0xa0, 0x30, 0x93, 0x69, 0x01, 0xa0, 0x1e, 0x93, 0x6a,
        0x0a, 0x03, 0x8a, 0x6b, 0x0a, 0x08, 0x43, 0x44, 0x57, 0x33, 0x7b, 0x43, 0x44, 0x57, 0x33,
        0x0a, 0x10, 0x43, 0x44, 0x57, 0x33, 0x70, 0x00, 0x43, 0x44, 0x57, 0x31, 0xa1, 0x0c, 0x7d,
        0x43, 0x44, 0x57, 0x31, 0x0a, 0x10, 0x43, 0x44, 0x57, 0x31, 0xa1, 0x0c, 0x7d, 0x43, 0x44,
        0x57, 0x31, 0x0a, 0x08, 0x43, 0x44, 0x57, 0x31, 0xa1, 0x0c, 0x7d, 0x43, 0x44, 0x57, 0x31,
        0x0a, 0x04, 0x43, 0x44, 0x57, 0x31, 0xa4, 0x6b, 0x08, 0x5f, 0x50, 0x52, 0x54, 0x12, 0x47,
        0x05, 0x07, 0x12, 0x0b, 0x04, 0x0c, 0xff, 0xff, 0x04, 0x00, 0x00, 0x00, 0x0a, 0x10, 0x12,
        0x0b, 0x04, 0x0c, 0xff, 0xff, 0x08, 0x00, 0x00, 0x00, 0x0a, 0x11, 0x12, 0x0b, 0x04, 0x0c,
        0xff, 0xff, 0x0c, 0x00, 0x00, 0x00, 0x0a, 0x12, 0x12, 0x0b, 0x04, 0x0c, 0xff, 0xff, 0x10,
        0x00, 0x00, 0x00, 0x0a, 0x13, 0x12, 0x0b, 0x04, 0x0c, 0xff, 0xff, 0x14, 0x00, 0x00, 0x00,
        0x0a, 0x14, 0x12, 0x0b, 0x04, 0x0c, 0xff, 0xff, 0x18, 0x00, 0x00, 0x00, 0x0a, 0x15, 0x12,
        0x0b, 0x04, 0x0c, 0xff, 0xff, 0x1c, 0x00, 0x00, 0x00, 0x0a, 0x16, 0x08, 0x5f, 0x43, 0x52,
        0x53, 0x11, 0x40, 0x06, 0x0a, 0x5c, 0x88, 0x0d, 0x00, 0x02, 0x0c, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x0f, 0x00, 0x00, 0x00, 0x10, 0x00, 0x47, 0x01, 0xf8, 0x0c, 0xf8, 0x0c, 0x01, 0x08,
        0x47, 0x01, 0x00, 0x10, 0xfe, 0x10, 0x01, 0xff, 0x86, 0x09, 0x00, 0x01, 0x00, 0x00, 0x00,
        0x80, 0x00, 0x00, 0x00, 0x10, 0x8a, 0x2b, 0x00, 0x00, 0x0c, 0x01, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff,
        0x1f, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x20, 0x00, 0x00, 0x00, 0x00, 0x79, 0x00, 0x08, 0x5f, 0x53, 0x35, 0x5f, 0x12, 0x04,
        0x02, 0x00, 0x00,
    ];
    let mut table = table_header(b"DSDT", 2, 36 + AML.len());
    table[36..].copy_from_slice(&AML);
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
}

impl AcpiDescriber {
    /// Create an ACPI describer for `cpu_count` local APICs.
    pub fn new(cpu_count: usize, viot_iommu_bdf: Option<u16>) -> Self {
        Self {
            cpu_count,
            viot_iommu_bdf,
        }
    }
}

impl SystemDescriber for AcpiDescriber {
    fn supported_formats(&self) -> SystemDescFormats {
        SystemDescFormats::ACPI
    }

    fn describe(
        &mut self,
        _ctx: &SystemDescCtx<'_>,
        out: &mut dyn SystemDescSink,
    ) -> OmniResult<()> {
        if self.cpu_count == 0 || self.cpu_count > 256 {
            return Err(OmniError::InvalidConfig(format!(
                "invalid ACPI CPU count {}",
                self.cpu_count
            )));
        }
        out.add_acpi_table(*b"FACP", fadt())?;
        out.add_acpi_table(*b"APIC", madt(self.cpu_count))?;
        out.add_acpi_table(*b"DSDT", dsdt())?;
        out.add_acpi_table(*b"FACS", facs())?;
        out.add_acpi_table(*b"MCFG", mcfg())?;
        if let Some(bdf) = self.viot_iommu_bdf {
            out.add_acpi_table(*b"VIOT", viot(bdf))?;
        }
        Ok(())
    }
}

/// Collect the x86 ACPI tables through the `SystemDescriber` contract.
pub fn table_set(cpu_count: usize, viot_iommu_bdf: Option<u16>) -> OmniResult<AcpiTableSet> {
    let mut describer = AcpiDescriber::new(cpu_count, viot_iommu_bdf);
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
pub(crate) fn install(
    cpu: &mut KvmCpu,
    cpu_count: usize,
    viot_iommu_bdf: Option<u16>,
) -> OmniResult<u64> {
    let layout = table_set(cpu_count, viot_iommu_bdf)?.memory_layout(RSDP_ADDR)?;
    for (address, bytes) in &layout.regions {
        cpu.load(*address, bytes)?;
    }
    Ok(layout.rsdp_addr)
}

/// Build the ACPI tables and QEMU loader script for an OVMF firmware boot.
pub fn firmware_acpi(cpu_count: usize, viot_iommu_bdf: Option<u16>) -> OmniResult<FirmwareAcpi> {
    table_set(cpu_count, viot_iommu_bdf)?.firmware_layout()
}

/// System description behavior formats for the x86 CPU class.
pub fn behavior_formats() -> Vec<SystemDescFormat> {
    vec![SystemDescFormat::Acpi]
}
