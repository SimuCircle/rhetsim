// Test instruction encodings spell out zero fields for readability.
#![allow(clippy::identity_op, clippy::eq_op)]

use rhetsim_gpgpu_sagora::sm::*;
use rhetsim_gpgpu_sagora::vram_ctrl::GpgpuVram;
use rhetsim_kit::mem::MemAccessSize;
use rhetsim_kit::prelude::MemTarget;
use std::sync::Arc;

fn write_insn(vram: &GpgpuVram, offset: u64, insn: u32) {
    vram.write(offset, MemAccessSize::U32, insn as u64).unwrap();
}

#[test]
fn test_single_thread_addi() {
    let vram = Arc::new(GpgpuVram::new(4096));

    // ADDI x1, x0, 42; ECALL
    write_insn(&vram, 0, 0x02A00093);
    write_insn(&vram, 4, 0x00000073);

    let hart = SimtHart::new(0, 0, 0, 1, 1);
    let warp = Warp::new(vec![hart]);

    let mut sm = StreamingMultiprocessor::new(0, vram);
    sm.add_warp(warp);

    while !sm.is_done() {
        sm.step();
    }

    assert!(sm.warps[0].threads[0].is_halted());
    assert_eq!(sm.warps[0].threads[0].regs[1], 42);
}

#[test]
fn test_simt_parallel_add() {
    let vram = Arc::new(GpgpuVram::new(0x10000));

    // Write input data: vec_a at 0x4000, vec_b at 0x5000
    let vec_a: [u32; 4] = [10, 20, 30, 40];
    let vec_b: [u32; 4] = [1, 2, 3, 4];
    for (i, &v) in vec_a.iter().enumerate() {
        vram.write_u32(0x4000 + (i as u64) * 4, v).unwrap();
    }
    for (i, &v) in vec_b.iter().enumerate() {
        vram.write_u32(0x5000 + (i as u64) * 4, v).unwrap();
    }

    // Kernel: result[tid] = vec_a[tid] + vec_b[tid]
    // a0=tid, a1=block_id, a2=block_dim, a3=grid_dim
    let kernel: Vec<u32> = vec![
        0x00251093, // SLLI x1, x10, 2       ; x1 = tid * 4
        0x000042B7, // LUI  x5, 0x4           ; x5 = 0x4000
        0x001282B3, // ADD  x5, x5, x1        ; x5 = &vec_a[tid]
        0x0002A103, // LW   x2, 0(x5)         ; x2 = vec_a[tid]
        0x00005337, // LUI  x6, 0x5           ; x6 = 0x5000
        0x00130333, // ADD  x6, x6, x1        ; x6 = &vec_b[tid]
        0x00032183, // LW   x3, 0(x6)         ; x3 = vec_b[tid]
        0x00310233, // ADD  x4, x2, x3        ; x4 = a + b
        0x000063B7, // LUI  x7, 0x6           ; x7 = 0x6000
        0x001383B3, // ADD  x7, x7, x1        ; x7 = &result[tid]
        0x0043A023, // SW   x4, 0(x7)         ; result[tid] = sum
        0x00000073, // ECALL
    ];
    for (i, &insn) in kernel.iter().enumerate() {
        write_insn(&vram, (i * 4) as u64, insn);
    }

    // Create 4 threads, 1 warp
    let threads: Vec<SimtHart> = (0..4).map(|tid| SimtHart::new(0, tid, 0, 4, 1)).collect();
    let warp = Warp::new(threads);

    let mut sm = StreamingMultiprocessor::new(0, vram.clone());
    sm.add_warp(warp);

    let mut steps = 0u64;
    while !sm.is_done() {
        sm.step();
        steps += 1;
        assert!(steps < 1000, "SM didn't converge");
    }

    // Verify results at 0x6000
    let expected: [u32; 4] = [11, 22, 33, 44];
    for (i, &exp) in expected.iter().enumerate() {
        let val = vram.read_u32(0x6000 + (i as u64) * 4).unwrap();
        assert_eq!(val, exp, "mismatch at thread {}", i);
    }
}

#[test]
fn test_warp_round_robin() {
    let vram = Arc::new(GpgpuVram::new(4096));

    // Simple kernel: store tid to result[tid]
    // SLLI x1, x10, 2; LUI x5, 0; ADD x5, x5, x1; SW x10, 512(x5); ECALL
    //
    // Store to offset 512 + tid*4
    // Encode the kernel:
    // ADDI x1, x0, 0x200: 0x20000093
    // SLLI x2, x10, 2:    0x00251113
    // ADD  x1, x1, x2:    0x002080B3
    // SW   x10, 0(x1):    Store funct3=2, rs1=1, rs2=10
    //   = (0 << 25) | (10 << 20) | (1 << 15) | (2 << 12) | (0 << 7) | 0x23
    //   = 0x00A0A023
    // ECALL: 0x00000073
    let kernel: Vec<u32> = vec![
        0x20000093, // ADDI x1, x0, 0x200
        0x00251113, // SLLI x2, x10, 2
        0x002080B3, // ADD  x1, x1, x2
        0x00A0A023, // SW   x10, 0(x1)
        0x00000073, // ECALL
    ];
    for (i, &insn) in kernel.iter().enumerate() {
        write_insn(&vram, (i * 4) as u64, insn);
    }

    // 2 warps of 2 threads each
    let warp0 = Warp::new(vec![
        SimtHart::new(0, 0, 0, 4, 1),
        SimtHart::new(0, 1, 0, 4, 1),
    ]);
    let warp1 = Warp::new(vec![
        SimtHart::new(0, 2, 0, 4, 1),
        SimtHart::new(0, 3, 0, 4, 1),
    ]);

    let mut sm = StreamingMultiprocessor::new(0, vram.clone());
    sm.add_warp(warp0);
    sm.add_warp(warp1);

    let mut steps = 0u64;
    while !sm.is_done() {
        sm.step();
        steps += 1;
        assert!(steps < 1000);
    }

    // All 4 threads wrote their tid to 0x200 + tid*4
    for tid in 0u32..4 {
        let val = vram.read_u32(0x200 + (tid as u64) * 4).unwrap();
        assert_eq!(val, tid, "thread {} didn't write correctly", tid);
    }
}

#[test]
fn test_multi_block_kernel() {
    let vram = Arc::new(GpgpuVram::new(0x10000));

    // Kernel: global_tid = block_id * block_dim + thread_id
    //         result[global_tid] = global_tid * 10
    //
    // a0=tid, a1=block_id, a2=block_dim
    // MUL x1, x11, x12          ; x1 = block_id * block_dim
    // ADD x1, x1, x10           ; x1 = global_tid
    // ADDI x2, x0, 10           ; x2 = 10
    // MUL x3, x1, x2            ; x3 = global_tid * 10
    // SLLI x4, x1, 2            ; x4 = global_tid * 4
    // LUI x5, 0x8               ; x5 = 0x8000
    // ADD x5, x5, x4            ; x5 = &result[global_tid]
    // SW x3, 0(x5)              ; store
    // ECALL
    let mul_x1_x11_x12 = (0x01 << 25) | (12 << 20) | (11 << 15) | (0 << 12) | (1 << 7) | 0x33;
    let add_x1_x1_x10 = (0 << 25) | (10 << 20) | (1 << 15) | (0 << 12) | (1 << 7) | 0x33;
    let mul_x3_x1_x2 = (0x01 << 25) | (2 << 20) | (1 << 15) | (0 << 12) | (3 << 7) | 0x33;
    let sw_x3_0_x5 = (0 << 25) | (3 << 20) | (5 << 15) | (2 << 12) | (0 << 7) | 0x23;
    let kernel: Vec<u32> = vec![
        mul_x1_x11_x12, // MUL  x1, x11, x12
        add_x1_x1_x10,  // ADD  x1, x1, x10
        0x00A00113,     // ADDI x2, x0, 10
        mul_x3_x1_x2,   // MUL  x3, x1, x2
        0x00209213,     // SLLI x4, x1, 2
        0x000082B7,     // LUI  x5, 0x8
        0x004282B3,     // ADD  x5, x5, x4
        sw_x3_0_x5,     // SW   x3, 0(x5)
        0x00000073,     // ECALL
    ];
    for (i, &insn) in kernel.iter().enumerate() {
        write_insn(&vram, (i * 4) as u64, insn);
    }

    // 2 blocks × 2 threads, warp_size = 2
    let mut sm = StreamingMultiprocessor::new(0, vram.clone());
    for block_id in 0u32..2 {
        let threads: Vec<SimtHart> = (0..2)
            .map(|tid| SimtHart::new(0, tid, block_id, 2, 2))
            .collect();
        sm.add_warp(Warp::new(threads));
    }

    let mut steps = 0u64;
    while !sm.is_done() {
        sm.step();
        steps += 1;
        assert!(steps < 1000);
    }

    // global_tid 0,1,2,3 → values 0,10,20,30
    for gtid in 0u32..4 {
        let val = vram.read_u32(0x8000 + (gtid as u64) * 4).unwrap();
        assert_eq!(val, gtid * 10, "global thread {} wrong", gtid);
    }
}
