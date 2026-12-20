//! Atomic memory operation helpers shared by the interpreter and JIT.

use crate::isa::decode::AtomicOp;

pub(crate) fn size_mask(size: u8) -> u64 {
    if size >= 8 {
        u64::MAX
    } else {
        (1u64 << (size * 8)) - 1
    }
}

fn sign_extend(value: u64, bits: u32) -> i64 {
    let shift = 64 - bits;
    ((value << shift) as i64) >> shift
}

pub(crate) fn apply_atomic(op: AtomicOp, old: u64, operand: u64, size: u8) -> u64 {
    let mask = size_mask(size);
    let old = old & mask;
    let operand = operand & mask;
    let result = match op {
        AtomicOp::Add => old.wrapping_add(operand),
        AtomicOp::Clr => old & !operand,
        AtomicOp::Eor => old ^ operand,
        AtomicOp::Set => old | operand,
        AtomicOp::Swap => operand,
        AtomicOp::SMax | AtomicOp::SMin | AtomicOp::UMax | AtomicOp::UMin => {
            let bits = u32::from(size) * 8;
            let signed = matches!(op, AtomicOp::SMax | AtomicOp::SMin);
            let (a, b) = if signed {
                (sign_extend(old, bits), sign_extend(operand, bits))
            } else {
                (old as i64, operand as i64)
            };
            let take_operand = match op {
                AtomicOp::SMax | AtomicOp::UMax => b > a,
                AtomicOp::SMin | AtomicOp::UMin => b < a,
                _ => unreachable!(),
            };
            if take_operand {
                operand
            } else {
                old
            }
        }
    };
    result & mask
}
