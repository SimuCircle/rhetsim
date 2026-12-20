//! x86 segment descriptor and MMIO-size helpers.

use super::*;

pub(super) fn real_mode_segment(seg_type: u8) -> kvm_segment {
    kvm_segment {
        base: 0,
        limit: 0xffff,
        selector: 0,
        type_: seg_type,
        present: 1,
        dpl: 0,
        db: 0,
        s: 1,
        l: 0,
        g: 0,
        avl: 0,
        unusable: 0,
        padding: 0,
    }
}

pub(super) fn protected_mode_segment(selector: u16, seg_type: u8) -> kvm_segment {
    kvm_segment {
        base: 0,
        limit: 0xffff_ffff,
        selector,
        type_: seg_type,
        present: 1,
        dpl: 0,
        db: 1,
        s: 1,
        l: 0,
        g: 1,
        avl: 0,
        unusable: 0,
        padding: 0,
    }
}

pub(super) fn long_mode_segment(selector: u16, seg_type: u8, code: bool) -> kvm_segment {
    kvm_segment {
        base: 0,
        limit: 0xffff_ffff,
        selector,
        type_: seg_type,
        present: 1,
        dpl: 0,
        db: if code { 0 } else { 1 },
        s: 1,
        l: if code { 1 } else { 0 },
        g: 1,
        avl: 0,
        unusable: 0,
        padding: 0,
    }
}

/// Encode a flat GDT descriptor (base 0, 4 KiB granularity).
pub(super) fn gdt_entry(access: u8, flags: u8, limit: u32) -> u64 {
    let limit_low = (limit & 0xffff) as u64;
    let access = (access as u64) << 40;
    let limit_flags = (((limit >> 16) & 0xf) as u64) << 48;
    let flags = (flags as u64) << 52;
    limit_low | access | limit_flags | flags
}

pub(super) fn mmio_size(len: usize) -> Option<MemAccessSize> {
    match len {
        1 => Some(MemAccessSize::U8),
        2 => Some(MemAccessSize::U16),
        4 => Some(MemAccessSize::U32),
        8 => Some(MemAccessSize::U64),
        _ => None,
    }
}
