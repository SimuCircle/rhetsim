//! Sv39 TLB and ELF loader tests.

use super::*;

fn encode_i(opcode: u32, rd: u32, funct3: u32, rs1: u32, imm: i32) -> u32 {
    ((imm as u32 & 0xFFF) << 20) | (rs1 << 15) | (funct3 << 12) | (rd << 7) | opcode
}

fn encode_jal(rd: u32, offset: i32) -> u32 {
    let imm = offset as u32;
    ((imm >> 20 & 1) << 31)
        | ((imm >> 1 & 0x3FF) << 21)
        | ((imm >> 11 & 1) << 20)
        | ((imm >> 12 & 0xFF) << 12)
        | (rd << 7)
        | 0x6F
}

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

#[test]
fn sfence_vma_invalidates_compiled_blocks_and_refaults_instruction_page() {
    for jit in [false, true] {
        let mut cpu = cpu_with_ram("sfence-vma-revalidate", 0x1_0000, 0);
        cpu.set_jit_enabled(jit);
        cpu.set_jit_hot_threshold(1);
        // Allow S-mode accesses to the whole address space.
        cpu.csr_mut().pmpaddr[0] = pmp::PMPADDR_MASK;
        cpu.csr_mut().pmpcfg[0] = 0x1F;
        // Sv39 root @ PPN 1, L1 @ PPN 2, L0 @ PPN 3.
        let mut write = |offset: u64, value: u64| {
            cpu.load_binary(&value.to_le_bytes(), offset)
                .expect("load page table")
        };
        write(0x1000, (2 << 10) | 1);
        write(0x2000, (3 << 10) | 1);
        // VA 0x1000 -> PA 0x4000: S-mode executable code page.
        // VA 0x2000 -> PA 0x5000: S-mode executable code page.
        let code_pte = (4 << 10) | 0x1 | 0x2 | 0x8 | 0x40;
        let main_pte = (5 << 10) | 0x1 | 0x2 | 0x8 | 0x40;
        write(0x3008, code_pte);
        write(0x3010, main_pte);
        cpu.csr_mut().satp = (8u64 << 60) | 1;

        // Target at VA 0x1000: a0 += 1; ret
        let target = [encode_i(0x13, 10, 0, 10, 1), 0x0000_8067];
        let mut image = Vec::new();
        for insn in target {
            image.extend_from_slice(&insn.to_le_bytes());
        }
        cpu.load_binary(&image, 0x4000).expect("load target");

        // Main at VA 0x2000:
        //   jal ra, 0x1000   (compile and enter the target block)
        //   wfi              (pause after the first call)
        //   sfence.vma x0, x0
        //   jal ra, 0x1000   (must refetch under the updated PTE)
        //   wfi              (would stop cleanly if a stale TB survived)
        let main = [
            encode_jal(1, 0x1000 - 0x2000),
            0x1050_0073,            // wfi
            (0x09u32 << 25) | 0x73, // sfence.vma x0, x0
            encode_jal(1, 0x1000 - 0x200C),
            0x1050_0073, // wfi
        ];
        let mut image = Vec::new();
        for insn in main {
            image.extend_from_slice(&insn.to_le_bytes());
        }
        cpu.load_binary(&image, 0x5000).expect("load main");

        cpu.set_priv_mode(csr::PRV_S);
        cpu.set_pc(0x2000);
        cpu.exec(1000).expect("first call");
        assert!(
            cpu.is_waiting_for_interrupt(),
            "jit={jit} pc={:#x}",
            cpu.pc()
        );
        assert_eq!(cpu.pc(), 0x2008, "jit={jit}");
        assert_eq!(cpu.reg(10), 1, "jit={jit}");
        let invalidation_before = cpu.jit_stats().map_or(0, |stats| stats.2);

        // Host clears PTE.X for VA 0x1000 while keeping V/R/A/D.
        cpu.phys_write(0x3008, 8, (4 << 10) | 0x1 | 0x2 | 0x40);
        cpu.resume_from_wfi();
        cpu.exec(1000).expect("sfence and refetch");

        assert!(cpu.is_halted(), "jit={jit} pc={:#x}", cpu.pc());
        assert_eq!(cpu.csr().mcause, 12, "instruction page fault, jit={jit}");
        assert_eq!(cpu.csr().mtval, 0x1000, "jit={jit}");
        assert_eq!(cpu.reg(10), 1, "stale block must not run, jit={jit}");
        if jit {
            let stats = cpu.jit_stats().expect("jit stats");
            assert!(
                stats.2 > invalidation_before,
                "SFENCE.VMA must invalidate local JIT blocks: {stats:?}"
            );
        }
    }
}

#[test]
fn sv39_page_walk_enforces_smode_pmp_on_pte_reads() {
    for jit in [false, true] {
        let mut cpu = cpu_with_ram("pte-pmp", 0x1_0000, 0);
        cpu.set_jit_enabled(jit);
        cpu.set_jit_hot_threshold(1);
        // TOR PMP: allow [0, 0x3000), deny [0x3000, 0x4000) (page-table root),
        // allow [0x4000, 0x10000). The target page is mapped and accessible,
        // so only the implicit PTE read from the denied root page can fault.
        cpu.csr_mut().pmpaddr[0] = 0x3000 >> 2;
        cpu.csr_mut().pmpaddr[1] = 0x4000 >> 2;
        cpu.csr_mut().pmpaddr[2] = 0x10000 >> 2;
        cpu.csr_mut().pmpcfg[0] = 0x0F | (0x08 << 8) | (0x0F << 16);

        let mut write = |offset: u64, value: u64| {
            cpu.load_binary(&value.to_le_bytes(), offset)
                .expect("load page table");
        };
        // Root @ PPN 3 (0x3000, denied to S-mode), L1 @ PPN 4, L0 @ PPN 5.
        write(0x3000, (4 << 10) | 1);
        write(0x4000, (5 << 10) | 1);
        write(0x5008, (6 << 10) | 0x1 | 0x2 | 0x4 | 0x40 | 0x80);
        cpu.load_binary(&0x1122_3344u32.to_le_bytes(), 0x6000)
            .expect("load data");
        cpu.csr_mut().satp = (8u64 << 60) | 3;
        cpu.csr_mut().mstatus = csr::MSTATUS_MPRV | ((csr::PRV_S as u64) << 11);

        let program = [
            (1 << 12) | (1 << 7) | 0x37, // lui x1, 1 -> VA 0x1000
            encode_i(0x03, 2, 2, 1, 0),  // lw x2, 0(x1)
            0x0000_0073,                 // ecall (halt on trap if reached)
        ];
        for (index, insn) in program.iter().enumerate() {
            cpu.load_binary(&insn.to_le_bytes(), (index * 4) as u64)
                .expect("load program");
        }
        cpu.set_pc(0);
        cpu.exec(100).expect("execute");

        assert!(cpu.is_halted(), "jit={jit} pc={:#x}", cpu.pc());
        assert_eq!(cpu.csr().mcause, 5, "PTE PMP access fault jit={jit}");
        assert_eq!(cpu.csr().mtval, 0x1000, "jit={jit}");
        assert_eq!(cpu.reg(2), 0, "load must not complete jit={jit}");
    }
}
