// Page-table test addresses spell out the zero offset for readability.
#![allow(clippy::erasing_op)]

use rhetsim_cpu_riscv::mmu::*;

fn make_pte(ppn: u64, flags: u64) -> u64 {
    (ppn << 10) | flags
}

#[test]
fn bare_mode_passthrough() {
    let satp = 0; // mode=0 (Bare)
    let result = translate_sv39(0x1234, satp, AccessType::Load, 1, 0, 0, &|_| 0);
    assert_eq!(result.unwrap(), 0x1234);
}

#[test]
fn m_mode_passthrough() {
    let satp = 8u64 << 60; // Sv39 enabled but M-mode
    let result = translate_sv39(0x1234, satp, AccessType::Load, 3, 0, 0, &|_| 0);
    assert_eq!(result.unwrap(), 0x1234);
}

#[test]
fn sv39_identity_superpage_1g() {
    // 1 GiB superpage: VA 0x8000_0000 → PA 0x8000_0000
    let root_ppn: u64 = 0x1000;
    let root_table_pa = root_ppn * PAGESIZE;
    let satp = (8u64 << 60) | root_ppn;

    // VPN[2] for 0x8000_0000 = 2
    let pte_offset = 2 * PTESIZE;
    let ppn = 0x8000_0000u64 >> 12; // = 0x80000
    let pte = make_pte(ppn, PTE_V | PTE_R | PTE_W | PTE_X | PTE_A | PTE_D);

    let phys_read = |addr: u64| -> u64 {
        if addr == root_table_pa + pte_offset {
            pte
        } else {
            0
        }
    };

    let pa = translate_sv39(0x8000_1234, satp, AccessType::Load, 1, 0, 0, &phys_read).unwrap();
    assert_eq!(pa, 0x8000_1234);
}

#[test]
fn sv39_4k_page() {
    // 3-level walk: VA 0x0000_0000_0040_0000 → PA 0x0000_0000_0050_0000
    // VPN[2]=0, VPN[1]=2, VPN[0]=0
    let l2_ppn: u64 = 0x100;
    let l1_ppn: u64 = 0x200;
    let l0_ppn: u64 = 0x300;
    let target_ppn: u64 = 0x500;

    let satp = (8u64 << 60) | l2_ppn;

    let l2_pte = make_pte(l1_ppn, PTE_V); // non-leaf
    let l1_pte = make_pte(l0_ppn, PTE_V); // non-leaf
    let l0_pte = make_pte(target_ppn, PTE_V | PTE_R | PTE_W | PTE_X | PTE_A | PTE_D);

    let phys_read = move |addr: u64| -> u64 {
        if addr == l2_ppn * PAGESIZE + 0 * PTESIZE {
            l2_pte
        }
        // VPN[2]=0
        else if addr == l1_ppn * PAGESIZE + 2 * PTESIZE {
            l1_pte
        }
        // VPN[1]=2
        else if addr == l0_ppn * PAGESIZE + 0 * PTESIZE {
            l0_pte
        }
        // VPN[0]=0
        else {
            0
        }
    };

    let va = 0x0000_0000_0040_0ABC;
    let pa = translate_sv39(va, satp, AccessType::Load, 1, 0, 0, &phys_read).unwrap();
    assert_eq!(pa, target_ppn * PAGESIZE + 0xABC);
}

#[test]
fn sv39_svnapot_64k_page() {
    let l2_ppn: u64 = 0x100;
    let l1_ppn: u64 = 0x200;
    let l0_ppn: u64 = 0x300;
    let satp = (8u64 << 60) | l2_ppn;

    let l2_pte = make_pte(l1_ppn, PTE_V);
    let l1_pte = make_pte(l0_ppn, PTE_V);
    let l0_pte = make_pte(
        0x508, // low nibble 1000 selects a 64 KiB NAPOT mapping
        PTE_V | PTE_R | PTE_W | PTE_X | PTE_A | PTE_D | PTE_N,
    );

    let phys_read = move |addr: u64| -> u64 {
        if addr == l2_ppn * PAGESIZE {
            l2_pte
        } else if addr == l1_ppn * PAGESIZE {
            l1_pte
        } else if addr == l0_ppn * PAGESIZE + 4 * PTESIZE {
            l0_pte
        } else {
            0
        }
    };

    let va = 0x4ABC; // VPN[0]=4, within the 64 KiB NAPOT region
    let pa = translate_sv39(va, satp, AccessType::Load, 1, 0, 0, &phys_read).unwrap();
    assert_eq!(pa, 0x504000 + 0xABC);
}

#[test]
fn sv39_page_fault_invalid() {
    let satp = (8u64 << 60) | 0x100;
    let result = translate_sv39(0x1000, satp, AccessType::Load, 1, 0, 0, &|_| 0);
    assert!(result.is_err());
    let fault = result.unwrap_err();
    assert_eq!(fault.cause, 13);
}

#[test]
fn sv39_page_fault_no_write_perm() {
    let root_ppn: u64 = 0x100;
    let satp = (8u64 << 60) | root_ppn;
    let pte = make_pte(0x80000, PTE_V | PTE_R | PTE_X | PTE_A | PTE_D); // no W

    let phys_read = move |addr: u64| -> u64 {
        if addr == root_ppn * PAGESIZE + 2 * PTESIZE {
            pte
        } else {
            0
        }
    };

    let result = translate_sv39(0x8000_0000, satp, AccessType::Store, 1, 0, 0, &phys_read);
    assert!(result.is_err());
    assert_eq!(result.unwrap_err().cause, 15);
}

#[test]
fn sv39_page_fault_no_access_bit() {
    let root_ppn: u64 = 0x100;
    let satp = (8u64 << 60) | root_ppn;
    let pte = make_pte(0x80000, PTE_V | PTE_R | PTE_W | PTE_X | PTE_D); // no A

    let phys_read = move |addr: u64| -> u64 {
        if addr == root_ppn * PAGESIZE + 2 * PTESIZE {
            pte
        } else {
            0
        }
    };

    let result = translate_sv39(0x8000_0000, satp, AccessType::Load, 1, 0, 0, &phys_read);
    assert!(result.is_err());
}

#[test]
fn sv39_rejects_noncanonical_virtual_addresses() {
    assert!(canonical_sv39(0));
    assert!(canonical_sv39(0x0000_003F_FFFF_FFFF));
    assert!(canonical_sv39(0xFFFF_FFC0_0000_0000));
    assert!(!canonical_sv39(0x0000_0040_0000_0000));
    assert!(!canonical_sv39(0x0000_0080_0000_1234));
    assert!(!canonical_sv39(0xFFFF_FFBF_FFFF_FFFF));

    let root_ppn: u64 = 1;
    let satp = (8u64 << 60) | root_ppn;
    let pte = make_pte(0, PTE_V | PTE_R | PTE_W | PTE_X | PTE_A | PTE_D);
    let phys_read = move |addr: u64| -> u64 {
        if addr == root_ppn * PAGESIZE {
            pte
        } else {
            0
        }
    };
    // Canonical low VA works with the superpage at VPN[2] = 0.
    assert_eq!(
        translate_sv39(0x1234, satp, AccessType::Load, 1, 0, 0, &phys_read).unwrap(),
        0x1234
    );
    for va in [0x0000_0080_0000_1234u64, 0x0000_0040_0000_1234u64] {
        let load = translate_sv39(va, satp, AccessType::Load, 1, 0, 0, &phys_read).unwrap_err();
        assert_eq!(load.cause, 13);
        assert_eq!(load.tval, va);
        let store = translate_sv39(va, satp, AccessType::Store, 1, 0, 0, &phys_read).unwrap_err();
        assert_eq!(store.cause, 15);
        assert_eq!(store.tval, va);
    }
}

#[test]
fn sv39_4k_page_preserves_high_ppn_bits() {
    let l2_ppn: u64 = 0x100;
    let l1_ppn: u64 = 0x200;
    let l0_ppn: u64 = 0x300;
    let target_ppn: u64 = (1u64 << 27) | 0x123;
    let satp = (8u64 << 60) | l2_ppn;
    let l2_pte = make_pte(l1_ppn, PTE_V);
    let l1_pte = make_pte(l0_ppn, PTE_V);
    let l0_pte = make_pte(target_ppn, PTE_V | PTE_R | PTE_W | PTE_X | PTE_A | PTE_D);
    let phys_read = move |addr: u64| -> u64 {
        if addr == l2_ppn * PAGESIZE {
            l2_pte
        } else if addr == l1_ppn * PAGESIZE {
            l1_pte
        } else if addr == l0_ppn * PAGESIZE {
            l0_pte
        } else {
            0
        }
    };
    let va = 0xABC;
    let pa = translate_sv39(va, satp, AccessType::Load, 1, 0, 0, &phys_read).unwrap();
    assert_eq!(pa, (target_ppn << 12) | va);
}

#[test]
fn sv39_superpage_preserves_high_ppn_bits() {
    let root_ppn: u64 = 0x100;
    let satp = (8u64 << 60) | root_ppn;
    let target_ppn: u64 = 1u64 << 27; // 1 GiB superpage, high PPN bit
    let va = 0x1234_5678;
    let pte = make_pte(target_ppn, PTE_V | PTE_R | PTE_W | PTE_X | PTE_A | PTE_D);
    let phys_read = move |addr: u64| -> u64 {
        if addr == root_ppn * PAGESIZE {
            pte
        } else {
            0
        }
    };
    let pa = translate_sv39(va, satp, AccessType::Store, 1, 0, 0, &phys_read).unwrap();
    assert_eq!(pa, (target_ppn << 12) | (va & 0x3FFF_FFFF));
}
