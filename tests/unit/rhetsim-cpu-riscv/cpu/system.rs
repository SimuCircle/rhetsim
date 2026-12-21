//! Sv39 TLB and ELF loader tests.

use super::*;

fn sv39_perm_cpu() -> RiscvCpu {
    let mut cpu = cpu_with_ram("sv39-perm", 0x1_0000, 0);
    // Allow S-mode accesses to the whole address space.
    cpu.csr_mut().pmpaddr[0] = pmp::PMPADDR_MASK;
    cpu.csr_mut().pmpcfg[0] = 0x1F;
    // Sv39 root @ PPN 1, L1 @ PPN 2, L0 @ PPN 3.
    let mut write = |offset: u64, value: u64| {
        cpu.load_binary(&value.to_le_bytes(), offset)
            .expect("load binary")
    };
    write(0x1000, (2 << 10) | 1);
    write(0x2000, (3 << 10) | 1);
    // VA 0x1000 -> PA 0x4000: U page readable/writable.
    write(0x3008, (4 << 10) | 0x1 | 0x2 | 0x4 | 0x10 | 0x40 | 0x80);
    // VA 0x2000 -> PA 0x5000: supervisor execute-only page.
    write(0x3010, (5 << 10) | 0x1 | 0x8 | 0x40 | 0x80);
    cpu.load_binary(&0x1122_3344u32.to_le_bytes(), 0x4000)
        .expect("load data");
    cpu.load_binary(&0x5566_7788u32.to_le_bytes(), 0x5000)
        .expect("load data");
    cpu.csr_mut().satp = (8u64 << 60) | 1;
    cpu
}

#[test]
fn sv39_tlb_rechecks_sum_on_hit() {
    let mut cpu = sv39_perm_cpu();
    cpu.csr_mut().mstatus = csr::MSTATUS_MPRV | (1 << 11) | csr::MSTATUS_SUM;
    let lw_x6_0_x5: u32 = (5 << 15) | (2 << 12) | (6 << 7) | 0x03;
    cpu.load_binary(&lw_x6_0_x5.to_le_bytes(), 0)
        .expect("load lw");
    cpu.set_reg(5, 0x1000);
    cpu.set_pc(0);
    cpu.exec(1).expect("load under SUM");
    assert_eq!(cpu.reg(6), 0x1122_3344);
    assert_eq!(cpu.csr().mcause, 0);

    // Drop SUM directly so the cached TLB entry must be revalidated on hit.
    cpu.csr_mut().mstatus &= !csr::MSTATUS_SUM;
    cpu.set_pc(0);
    cpu.exec(1).expect("faulting load");
    assert_eq!(cpu.csr().mcause, 13);
    assert_eq!(cpu.csr().mtval, 0x1000);
}

#[test]
fn sv39_tlb_rechecks_mxr_on_hit() {
    let mut cpu = sv39_perm_cpu();
    cpu.csr_mut().mstatus = csr::MSTATUS_MPRV | (1 << 11) | csr::MSTATUS_MXR;
    let lw_x6_0_x5: u32 = (5 << 15) | (2 << 12) | (6 << 7) | 0x03;
    cpu.load_binary(&lw_x6_0_x5.to_le_bytes(), 0)
        .expect("load lw");
    cpu.set_reg(5, 0x2000);
    cpu.set_pc(0);
    cpu.exec(1).expect("load under MXR");
    assert_eq!(cpu.reg(6), 0x5566_7788);
    assert_eq!(cpu.csr().mcause, 0);

    // Clear MXR directly: the cached TLB entry must no longer permit a load.
    cpu.csr_mut().mstatus &= !csr::MSTATUS_MXR;
    cpu.set_pc(0);
    cpu.exec(1).expect("faulting load");
    assert_eq!(cpu.csr().mcause, 13);
    assert_eq!(cpu.csr().mtval, 0x2000);
}

fn encode_elf64(entry: u64, segments: &[(u64, u64, &[u8])]) -> Vec<u8> {
    let phoff = 64usize;
    let phentsize = 56usize;
    let data_off = 0x100usize;
    let total_data: usize = segments.iter().map(|(_, _, data)| data.len()).sum();
    let mut buf = vec![0u8; data_off + total_data];
    buf[0..4].copy_from_slice(b"\x7fELF");
    buf[4] = 2; // ELFCLASS64
    buf[5] = 1; // ELFDATA2LSB
    buf[6] = 1; // EV_CURRENT
    buf[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
    buf[18..20].copy_from_slice(&243u16.to_le_bytes()); // EM_RISCV
    buf[20..24].copy_from_slice(&1u32.to_le_bytes());
    buf[24..32].copy_from_slice(&entry.to_le_bytes());
    buf[32..40].copy_from_slice(&(phoff as u64).to_le_bytes());
    buf[52..54].copy_from_slice(&64u16.to_le_bytes());
    buf[54..56].copy_from_slice(&(phentsize as u16).to_le_bytes());
    buf[56..58].copy_from_slice(&(segments.len() as u16).to_le_bytes());
    let mut data_cursor = data_off;
    for (index, (vaddr, memsz, data)) in segments.iter().enumerate() {
        let ph = phoff + index * phentsize;
        buf[ph..ph + 4].copy_from_slice(&1u32.to_le_bytes()); // PT_LOAD
        buf[ph + 4..ph + 8].copy_from_slice(&6u32.to_le_bytes()); // R/W
        buf[ph + 8..ph + 16].copy_from_slice(&(data_cursor as u64).to_le_bytes());
        buf[ph + 16..ph + 24].copy_from_slice(&vaddr.to_le_bytes());
        buf[ph + 24..ph + 32].copy_from_slice(&vaddr.to_le_bytes());
        buf[ph + 32..ph + 40].copy_from_slice(&(data.len() as u64).to_le_bytes());
        buf[ph + 40..ph + 48].copy_from_slice(&memsz.to_le_bytes());
        buf[ph + 48..ph + 56].copy_from_slice(&0x1000u64.to_le_bytes());
        buf[data_cursor..data_cursor + data.len()].copy_from_slice(data);
        data_cursor += data.len();
    }
    buf
}

#[test]
fn elf_loader_zeroes_bss_and_handles_bss_only_segments() {
    use rhetsim_kit::boot::BootProtocol;

    let mut cpu = cpu_with_ram("elf", 0x4000, 0x8000_0000);
    cpu.load_binary(&[0xAA; 32], 0x1000).expect("prefill");
    cpu.load_binary(&[0xAA; 24], 0x1100).expect("prefill");
    let image = encode_elf64(
        0x8000_1000,
        &[(0x8000_1000, 12, &[1, 2, 3, 4]), (0x8000_1100, 8, &[])],
    );
    let entry = cpu.load_aux_image(&image, 0).expect("load ELF firmware");
    assert_eq!(entry, 0x8000_1000);
    for (offset, expected) in [0u64, 1, 2, 3].iter().zip([1u64, 2, 3, 4]) {
        assert_eq!(cpu.phys_read(0x8000_1000 + offset, 1), expected);
    }
    for offset in 4..12u64 {
        assert_eq!(cpu.phys_read(0x8000_1000 + offset, 1), 0);
    }
    for offset in 0..8u64 {
        assert_eq!(cpu.phys_read(0x8000_1100 + offset, 1), 0);
    }
    assert_eq!(cpu.phys_read(0x8000_100C, 1), 0xAA);
}

#[test]
fn loader_reports_bounds_and_elf_validation_errors() {
    use rhetsim_kit::boot::BootProtocol;

    let mut cpu = cpu_with_ram("bounds", 16, 0);
    assert!(cpu.load_binary(&[0xAA; 4], 14).is_err());
    assert_eq!(cpu.phys_read(14, 1), 0);

    let empty_bus = Arc::new(MemBus::new("empty-bus"));
    let mut bus_cpu = RiscvCpu::with_bus("bus-load", empty_bus, 0);
    assert!(bus_cpu.load_binary(&[1], 0).is_err());

    let bad_sizes = encode_elf64(0, &[(0, 2, &[1, 2, 3, 4])]);
    let mut bad_cpu = cpu_with_ram("bad-elf", 0x1000, 0);
    assert!(bad_cpu.load_aux_image(&bad_sizes, 0).is_err());

    let short_file = {
        let mut image = encode_elf64(0, &[(0, 4, &[1])]);
        // Report a filesz larger than the available file bytes.
        let ph = 64usize;
        image[32 + ph..40 + ph].copy_from_slice(&64u64.to_le_bytes());
        image
    };
    assert!(bad_cpu.load_aux_image(&short_file, 0).is_err());
}

#[test]
fn sv39_noncanonical_alias_traps_after_cached_translation() {
    let mut cpu = sv39_perm_cpu();
    // U-mode effective access through MPRV to the U page VA 0x1000.
    cpu.csr_mut().mstatus = csr::MSTATUS_MPRV;
    let lw_x6_0_x5: u32 = (5 << 15) | (2 << 12) | (6 << 7) | 0x03;
    cpu.load_binary(&lw_x6_0_x5.to_le_bytes(), 0)
        .expect("load lw");
    cpu.set_reg(5, 0x1000);
    cpu.set_pc(0);
    cpu.exec(1).expect("canonical load");
    assert_eq!(cpu.reg(6), 0x1122_3344);

    // The 39-bit alias differs only in bits 63:39; it must page fault rather
    // than reuse the cached low-VA translation.
    let alias = (1u64 << 39) | 0x1000;
    cpu.set_reg(5, alias);
    cpu.set_reg(6, 0);
    cpu.set_pc(0);
    cpu.exec(1).expect("noncanonical load traps");
    assert_eq!(cpu.csr().mcause, 13);
    assert_eq!(cpu.csr().mtval, alias);
    assert_eq!(cpu.reg(6), 0);
}

#[test]
fn reserved_mpp_value_cannot_bypass_supervisor_page_check() {
    let mut cpu = sv39_perm_cpu();
    // Corrupt state: MPRV selects the reserved mode 2. Defensive sanitization
    // clamps it to U-mode, so the supervisor-only page VA 0x2000 is denied.
    cpu.csr_mut().mstatus = csr::MSTATUS_MPRV | (2 << 11);
    let lw_x6_0_x5: u32 = (5 << 15) | (2 << 12) | (6 << 7) | 0x03;
    cpu.load_binary(&lw_x6_0_x5.to_le_bytes(), 0)
        .expect("load lw");
    cpu.set_reg(5, 0x2000);
    cpu.set_pc(0);
    cpu.exec(1).expect("faulting load");
    assert_eq!(cpu.csr().mcause, 13);
    assert_eq!(cpu.csr().mtval, 0x2000);
    assert_eq!(cpu.reg(6), 0);
}
