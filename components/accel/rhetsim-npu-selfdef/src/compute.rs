//! NPU compute execution for INT8 GEMM and softmax descriptors.

use super::device::Npu;
use super::regs::{GEMM_MAX_BYTES, GEMM_MAX_MACS, SOFTMAX_MAX_ELEMENTS};
use crate::desc::{completion, dtype, opcode, Descriptor, FLAG_RELU};

impl Npu {
    pub(super) fn execute(&self, descriptor: &Descriptor, mac_budget: &mut u64) -> u32 {
        match descriptor.opcode {
            opcode::NOP | opcode::SYNC => completion::DONE,
            opcode::GEMM_INT8 => self.execute_gemm_int8(descriptor, mac_budget),
            opcode::SOFTMAX => self.execute_softmax(descriptor),
            _ => completion::INVALID_OPCODE,
        }
    }

    fn execute_gemm_int8(&self, descriptor: &Descriptor, mac_budget: &mut u64) -> u32 {
        if descriptor.dtype != dtype::INT8
            || descriptor.flags & !FLAG_RELU != 0
            || descriptor.scale != 0
        {
            return completion::INVALID_OPCODE;
        }

        let m = u64::from(descriptor.m);
        let n = u64::from(descriptor.n);
        let k = u64::from(descriptor.k);
        if m == 0 || n == 0 || k == 0 {
            return completion::OUT_OF_RANGE;
        }
        let Some(macs) = m.checked_mul(n).and_then(|value| value.checked_mul(k)) else {
            return completion::OUT_OF_RANGE;
        };
        if macs > GEMM_MAX_MACS || macs > *mac_budget {
            return completion::OUT_OF_RANGE;
        }
        let Some(a_len) = m.checked_mul(k) else {
            return completion::OUT_OF_RANGE;
        };
        let Some(b_len) = k.checked_mul(n) else {
            return completion::OUT_OF_RANGE;
        };
        let Some(c_len) = m.checked_mul(n).and_then(|value| value.checked_mul(4)) else {
            return completion::OUT_OF_RANGE;
        };
        if c_len > GEMM_MAX_BYTES {
            return completion::OUT_OF_RANGE;
        }
        if descriptor.input_len < a_len.saturating_add(b_len) || descriptor.output_len < c_len {
            return completion::OUT_OF_RANGE;
        }
        let Some(total_len) = a_len.checked_add(b_len) else {
            return completion::OUT_OF_RANGE;
        };
        let Ok(total_len) = usize::try_from(total_len) else {
            return completion::OUT_OF_RANGE;
        };
        if total_len as u64 > GEMM_MAX_BYTES {
            return completion::OUT_OF_RANGE;
        }
        let Ok(m_usize) = usize::try_from(m) else {
            return completion::OUT_OF_RANGE;
        };
        let Ok(n_usize) = usize::try_from(n) else {
            return completion::OUT_OF_RANGE;
        };
        let Ok(k_usize) = usize::try_from(k) else {
            return completion::OUT_OF_RANGE;
        };
        let Some(output_elements) = m.checked_mul(n) else {
            return completion::OUT_OF_RANGE;
        };
        let Ok(output_len) = usize::try_from(output_elements) else {
            return completion::OUT_OF_RANGE;
        };

        let data = match self.read_bytes(descriptor.input_addr, total_len as u64) {
            Ok(data) => data,
            Err(code) => return code,
        };
        let (a, b) = data.split_at(a_len as usize);

        let mut output = Vec::new();
        if output.try_reserve_exact(output_len).is_err() {
            return completion::OUT_OF_RANGE;
        }
        *mac_budget = mac_budget.saturating_sub(macs);
        for i in 0..m_usize {
            for j in 0..n_usize {
                let mut acc = 0i32;
                for kk in 0..k_usize {
                    let av = a[i * k_usize + kk] as i8 as i32;
                    let bv = b[kk * n_usize + j] as i8 as i32;
                    acc = acc.saturating_add(av.saturating_mul(bv));
                }
                if descriptor.flags & FLAG_RELU != 0 {
                    acc = acc.max(0);
                }
                output.push(acc as u32);
            }
        }

        for (index, value) in output.iter().enumerate() {
            let Some(offset) = index.checked_mul(4).and_then(|off| u64::try_from(off).ok()) else {
                return completion::BAD_ADDRESS;
            };
            let Some(addr) = descriptor.output_addr.checked_add(offset) else {
                return completion::BAD_ADDRESS;
            };
            if let Err(code) = self.write_u32(addr, *value) {
                return code;
            }
        }
        completion::DONE
    }

    fn execute_softmax(&self, descriptor: &Descriptor) -> u32 {
        if descriptor.dtype != dtype::FP32 || descriptor.flags != 0 || descriptor.scale != 0 {
            return completion::INVALID_OPCODE;
        }
        let n = descriptor.n as usize;
        if n == 0 || n > SOFTMAX_MAX_ELEMENTS {
            return completion::OUT_OF_RANGE;
        }
        let bytes = match u64::try_from(n).ok().and_then(|n| n.checked_mul(4)) {
            Some(bytes) => bytes,
            None => return completion::OUT_OF_RANGE,
        };
        if descriptor.input_len < bytes || descriptor.output_len < bytes {
            return completion::OUT_OF_RANGE;
        }
        let data = match self.read_bytes(descriptor.input_addr, bytes) {
            Ok(data) => data,
            Err(code) => return code,
        };
        let mut values = Vec::with_capacity(n);
        for chunk in data.as_chunks::<4>().0 {
            values.push(f32::from_le_bytes(*chunk));
        }
        let max = values.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        let exps: Vec<f32> = values.iter().map(|value| (value - max).exp()).collect();
        let sum: f32 = exps.iter().sum();
        for (index, value) in exps.iter().enumerate() {
            let normalized = value / sum;
            let Some(offset) = index.checked_mul(4).and_then(|off| u64::try_from(off).ok()) else {
                return completion::BAD_ADDRESS;
            };
            let Some(addr) = descriptor.output_addr.checked_add(offset) else {
                return completion::BAD_ADDRESS;
            };
            if let Err(code) = self.write_u32(addr, normalized.to_bits()) {
                return code;
            }
        }
        completion::DONE
    }
}
