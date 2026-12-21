use rhetsim_kpu_k230_model_api::isa;
use rhetsim_kpu_k230_perf::analyze::*;

fn program(instructions: &[(&str, &[(&str, u32)])]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for (mnemonic, fields) in instructions {
        bytes.extend(isa::encode(mnemonic, fields).expect("encode"));
    }
    bytes
}

fn trace(program: Vec<u8>, table: Vec<u8>, steps: u64) -> KpuJobTrace {
    KpuJobTrace {
        start_pc: 0x100,
        end_pc: 0x1000,
        functional_steps: steps,
        program,
        tensor_table: table,
    }
}

fn table() -> Vec<u8> {
    vec![0u8; 512]
}

#[test]
fn replays_scalar_program_and_cross_checks_steps() {
    let bytes = program(&[
        ("ADDI", &[("rd", 1), ("rs", 0), ("imm", 42)]),
        ("ADD", &[("rd", 2), ("rs1", 1), ("rs2", 1)]),
        ("END", &[("rs", 0)]),
    ]);
    let analysis = analyze(&[trace(bytes, table(), 3)]).expect("analysis");
    assert_eq!(analysis.jobs, 1);
    assert_eq!(analysis.functional_steps, 3);
    assert_eq!(analysis.replay_steps, 3);
    assert_eq!(analysis.work.instructions, 3);
    assert_eq!(analysis.work.instruction_classes.control, 3);
    assert_eq!(analysis.work.jobs, 1);
    assert_eq!(
        analysis.work.ddr_read_bytes, 512,
        "tensor-table mirror is modeled per job"
    );
    assert_eq!(analysis.work.l2_write_bytes, 512);
}

#[test]
fn replay_without_oracle_returns_steps_and_work() {
    let bytes = program(&[
        ("ADDI", &[("rd", 1), ("rs", 0), ("imm", 1)]),
        ("END", &[("rs", 0)]),
    ]);
    let replay = replay_job(0, &bytes, &table(), 0x100, 0x1000, 100).expect("replay");
    assert_eq!(replay.steps, 2);
    assert_eq!(replay.work.instructions, 2);
    assert_eq!(replay.work.ddr_read_bytes, 512);
    assert_eq!(replay.work.l2_write_bytes, 512);
}

#[test]
fn replay_step_limit_is_reported() {
    let bytes = program(&[
        ("ADDI", &[("rd", 1), ("rs", 1), ("imm", 1)]),
        ("BEQ", &[("rs1", 0), ("rs2", 0), ("offset", 0xffc)]),
    ]);
    let err = replay_job(0, &bytes, &table(), 0x100, 0x1000, 10).expect_err("limit");
    match err {
        AnalyzeError::StepLimit { steps, .. } => assert_eq!(steps, 10),
        other => panic!("unexpected error: {other}"),
    }
}

#[test]
fn step_mismatch_is_rejected() {
    let bytes = program(&[
        ("ADDI", &[("rd", 1), ("rs", 0), ("imm", 1)]),
        ("END", &[("rs", 0)]),
    ]);
    let err = analyze(&[trace(bytes, table(), 3)]).expect_err("mismatch");
    match err {
        AnalyzeError::StepMismatch {
            functional, replay, ..
        } => {
            assert_eq!(functional, 3);
            assert_eq!(replay, 2);
        }
        other => panic!("unexpected error: {other}"),
    }
}

#[test]
fn branch_control_flow_is_replayed() {
    // ADDI x1, x0, 1; BEQ x1, x0, +0 (not taken, falls through);
    // ADDI x2, x0, 2; END.
    let bytes = program(&[
        ("ADDI", &[("rd", 1), ("rs", 0), ("imm", 1)]),
        ("BEQ", &[("rs1", 1), ("rs2", 0), ("offset", 0)]),
        ("ADDI", &[("rd", 2), ("rs", 0), ("imm", 2)]),
        ("END", &[("rs", 0)]),
    ]);
    let analysis = analyze(&[trace(bytes, table(), 4)]).expect("analysis");
    assert_eq!(analysis.replay_steps, 4);
    assert_eq!(analysis.work.instruction_classes.scalar, 1, "BEQ");
}

#[test]
fn l2_transfer_bytes_are_counted() {
    let bytes = program(&[
        ("LUI", &[("rd", 1), ("imm", 0x10000)]),
        ("LUI", &[("rd", 2), ("imm", 2)]),
        ("ADDI", &[("rd", 3), ("rs", 0), ("imm", 16)]),
        ("ADDI", &[("rd", 4), ("rs", 0), ("imm", 1)]),
        ("ADDI", &[("rd", 5), ("rs", 0), ("imm", 1)]),
        ("ADDI", &[("rd", 6), ("rs", 0), ("imm", 1)]),
        (
            "SS_PACK_SHAPE",
            &[("rn", 4), ("rc", 5), ("rh", 6), ("rw", 3), ("rss", 1)],
        ),
        (
            "L2_LOAD_CONF",
            &[
                ("rstride_d", 0),
                ("rstride_s", 0),
                ("l2_datatype", 0),
                ("ddr_datatype", 0),
            ],
        ),
        ("L2_LOAD", &[("raddr_d", 1), ("raddr_s", 2), ("rshape", 1)]),
        ("END", &[("rs", 0)]),
    ]);
    let analysis = analyze(&[trace(bytes, table(), 10)]).expect("analysis");
    assert_eq!(analysis.work.ddr_read_bytes, 512 + 16);
    assert_eq!(analysis.work.l2_write_bytes, 512 + 16);
    assert_eq!(analysis.work.instruction_classes.l2, 1);
}

#[test]
fn l2_load_w_layout_and_bytes_are_counted() {
    let bytes = program(&[
        ("LUI", &[("rd", 1), ("imm", 0x10000)]),
        ("LUI", &[("rd", 2), ("imm", 2)]),
        ("ADDI", &[("rd", 4), ("rs", 0), ("imm", 4)]),
        (
            "L2_LOAD_W_CONF",
            &[
                ("rlen_compressed", 4),
                ("rlen_decompressed", 4),
                ("l2_datatype", 1),
                ("ddr_datatype", 1),
                ("enable_decompress", 0),
            ],
        ),
        (
            "L2_LOAD_W",
            &[("raddr_d", 1), ("raddr_s", 2), ("rvalid_c_num", 0)],
        ),
        ("END", &[("rs", 0)]),
    ]);
    let replay = replay_job(0, &bytes, &table(), 0x100, 0x1000, 64).expect("replay");
    assert_eq!(replay.steps, 6);
    assert_eq!(replay.work.instruction_classes.l2, 1);
    // 4 fp16 weights read from DDR; the packed 24-byte weight rows occupy
    // (3 / 1) * 24 + 1 = 73 elements of 2 bytes in L2.
    assert_eq!(replay.work.ddr_read_bytes, 512 + 8);
    assert_eq!(replay.work.l2_read_bytes, 146);
    assert_eq!(replay.work.l2_write_bytes, 512 + 146);
}

#[test]
fn conv_replay_counts_macs_act_and_l2_traffic() {
    let bytes = program(&[
        ("ADDI", &[("rd", 1), ("rs", 0), ("imm", 1)]),
        ("ADDI", &[("rd", 2), ("rs", 0), ("imm", 1)]),
        ("ADDI", &[("rd", 3), ("rs", 0), ("imm", 1)]),
        ("ADDI", &[("rd", 4), ("rs", 0), ("imm", 1)]),
        ("ADDI", &[("rd", 5), ("rs", 0), ("imm", 24)]),
        (
            "SS_PACK_SHAPE",
            &[("rn", 1), ("rc", 2), ("rh", 3), ("rw", 4), ("rss", 1)],
        ),
        (
            "SS_PACK_SHAPE",
            &[("rn", 1), ("rc", 2), ("rh", 3), ("rw", 4), ("rss", 2)],
        ),
        (
            "L2_LOAD_W",
            &[("raddr_d", 1), ("raddr_s", 2), ("rvalid_c_num", 0)],
        ),
        ("DM_LOAD_L1_CONF", &[("datatype", 0), ("rstride_s", 0)]),
        ("DM_LOAD_L1", &[("raddr_s", 4), ("rshape", 1)]),
        (
            "DM_LOAD_W_CONF",
            &[("kernel_h", 1), ("kernel_w", 1), ("rstride_oc", 5)],
        ),
        ("DM_LOAD_W_CONF2", &[("rgroups", 1), ("rgoc", 1)]),
        (
            "DM_LOAD_W",
            &[("raddr_s", 4), ("raddr_bw", 4), ("dest_type", 0)],
        ),
        ("DM_STORE_OF_CONF", &[("rstride_d", 0), ("datatype", 0)]),
        (
            "DM_STORE_OF",
            &[("raddr_d", 4), ("rshape", 2), ("src_channel", 0)],
        ),
        ("ACT0_SRC1_CONF", &[("channel", 0), ("rshift_bits", 0)]),
        (
            "ACT0_COMPUTE",
            &[("channel", 0), ("target", 1), ("dest_datatype", 0)],
        ),
        ("PU_FETCHIF_CONF1", &[("stride_w", 1), ("stride_h", 1)]),
        ("PU_OF_CONF1", &[("rgoc", 1)]),
        ("PU_OF_CONF2", &[("rshape_d", 2)]),
        ("PU_COMPUTE_CONF", &[("mode", 0), ("dest_target", 1)]),
        ("PU_COMPUTE", &[("tcu_id", 0)]),
        ("END", &[("rs", 0)]),
    ]);
    let replay = replay_job(0, &bytes, &table(), 0x100, 0x1000, 64).expect("replay");
    assert_eq!(replay.work.macs, 1);
    assert_eq!(replay.work.act0_elements, 1);
    assert_eq!(replay.work.mfu_elements, 0);
    assert_eq!(replay.work.pdp_elements, 0);
    // 1-byte input + 24-byte weight row + 1-byte zero point + 14-byte ACT0
    // params + 1-byte store read; one byte written.
    assert_eq!(replay.work.l2_read_bytes, 41);
    assert_eq!(replay.work.l2_write_bytes, 512 + 1);
    assert!(replay.work.instruction_classes.conv > 0);
}

#[test]
fn pdp_maxpool_replay_counts_elements_and_store_traffic() {
    let bytes = program(&[
        ("ADDI", &[("rd", 1), ("rs", 0), ("imm", 1)]),
        ("ADDI", &[("rd", 2), ("rs", 0), ("imm", 2)]),
        ("ADDI", &[("rd", 3), ("rs", 0), ("imm", 2)]),
        (
            "SS_PACK_SHAPE",
            &[("rn", 1), ("rc", 1), ("rh", 2), ("rw", 3), ("rss", 1)],
        ),
        (
            "SS_PACK_SHAPE",
            &[("rn", 1), ("rc", 1), ("rh", 1), ("rw", 1), ("rss", 2)],
        ),
        ("PU_PDP0_W_CONF", &[("kernel_h", 2), ("kernel_w", 2)]),
        ("PU_PDP0_MODE_CONF", &[("mode", 2)]),
        ("PU_PDP0_FETCHIF_CONF1", &[("stride_w", 2), ("stride_h", 2)]),
        ("PU_PDP0_FETCHIF_CONF3", &[("rshape", 1)]),
        ("PU_PDP0_FETCHIF_CONF4", &[("sspad", 0)]),
        ("PU_PDP0_OF_CONF", &[("rshape_d", 2)]),
        (
            "ACT0_COMPUTE",
            &[("channel", 1), ("target", 1), ("dest_datatype", 0)],
        ),
        ("PU_PDP0_COMPUTE", &[("tcu_id", 0)]),
        ("END", &[("rs", 0)]),
    ]);
    let replay = replay_job(0, &bytes, &table(), 0x100, 0x1000, 64).expect("replay");
    assert_eq!(replay.work.instruction_classes.pdp, 7);
    assert_eq!(replay.work.pdp_elements, 4);
    assert_eq!(replay.work.macs, 0);
    assert_eq!(replay.work.act0_elements, 1);
    // 1-byte store + 14-byte ACT0 params; one byte written.
    assert_eq!(replay.work.l2_read_bytes, 15);
    assert_eq!(replay.work.l2_write_bytes, 512 + 1);
}

#[test]
fn pdp_channel_count_scales_work_counters() {
    let bytes = program(&[
        ("ADDI", &[("rd", 1), ("rs", 0), ("imm", 1)]),
        ("ADDI", &[("rd", 2), ("rs", 0), ("imm", 2)]),
        ("ADDI", &[("rd", 3), ("rs", 0), ("imm", 2)]),
        ("ADDI", &[("rd", 5), ("rs", 0), ("imm", 2)]),
        (
            "SS_PACK_SHAPE",
            &[("rn", 1), ("rc", 5), ("rh", 2), ("rw", 3), ("rss", 1)],
        ),
        (
            "SS_PACK_SHAPE",
            &[("rn", 1), ("rc", 1), ("rh", 1), ("rw", 1), ("rss", 2)],
        ),
        ("PU_PDP0_W_CONF", &[("kernel_h", 2), ("kernel_w", 2)]),
        ("PU_PDP0_MODE_CONF", &[("mode", 2)]),
        ("PU_PDP0_FETCHIF_CONF1", &[("stride_w", 2), ("stride_h", 2)]),
        ("PU_PDP0_FETCHIF_CONF3", &[("rshape", 1)]),
        ("PU_PDP0_FETCHIF_CONF4", &[("sspad", 0)]),
        ("PU_PDP0_OF_CONF", &[("rshape_d", 2)]),
        (
            "ACT0_COMPUTE",
            &[("channel", 1), ("target", 1), ("dest_datatype", 0)],
        ),
        ("PU_PDP0_COMPUTE", &[("tcu_id", 0)]),
        ("END", &[("rs", 0)]),
    ]);
    let replay = replay_job(0, &bytes, &table(), 0x100, 0x1000, 64).expect("replay");
    assert_eq!(replay.work.pdp_elements, 8, "2 channels x 4 taps");
    assert_eq!(replay.work.act0_elements, 2);

    let bytes = program(&[
        ("ADDI", &[("rd", 1), ("rs", 0), ("imm", 1)]),
        ("ADDI", &[("rd", 2), ("rs", 0), ("imm", 2)]),
        ("ADDI", &[("rd", 3), ("rs", 0), ("imm", 2)]),
        ("ADDI", &[("rd", 5), ("rs", 0), ("imm", 2)]),
        ("ADDI", &[("rd", 6), ("rs", 0), ("imm", 4)]),
        (
            "SS_PACK_SHAPE",
            &[("rn", 1), ("rc", 5), ("rh", 2), ("rw", 3), ("rss", 1)],
        ),
        (
            "SS_PACK_SHAPE",
            &[("rn", 1), ("rc", 1), ("rh", 1), ("rw", 1), ("rss", 2)],
        ),
        (
            "DM_LOAD_W_CONF",
            &[("kernel_h", 2), ("kernel_w", 2), ("rstride_oc", 6)],
        ),
        ("PU_PDP0_W_CONF", &[("kernel_h", 2), ("kernel_w", 2)]),
        ("PU_PDP0_MODE_CONF", &[("mode", 0)]),
        ("PU_PDP0_FETCHIF_CONF1", &[("stride_w", 2), ("stride_h", 2)]),
        ("PU_PDP0_FETCHIF_CONF3", &[("rshape", 1)]),
        ("PU_PDP0_OF_CONF", &[("rshape_d", 2)]),
        (
            "ACT0_COMPUTE",
            &[("channel", 1), ("target", 1), ("dest_datatype", 0)],
        ),
        ("PU_PDP0_COMPUTE", &[("tcu_id", 0)]),
        ("END", &[("rs", 0)]),
    ]);
    let replay = replay_job(0, &bytes, &table(), 0x100, 0x1000, 64).expect("replay");
    assert_eq!(replay.work.macs, 8, "2 channels x 4 taps");
    assert_eq!(replay.work.pdp_elements, 0);
}

#[test]
fn pdp_depthwise_replay_counts_macs_and_weight_reads() {
    let bytes = program(&[
        ("ADDI", &[("rd", 1), ("rs", 0), ("imm", 1)]),
        ("ADDI", &[("rd", 2), ("rs", 0), ("imm", 2)]),
        ("ADDI", &[("rd", 3), ("rs", 0), ("imm", 2)]),
        ("ADDI", &[("rd", 6), ("rs", 0), ("imm", 4)]),
        (
            "SS_PACK_SHAPE",
            &[("rn", 1), ("rc", 1), ("rh", 2), ("rw", 3), ("rss", 1)],
        ),
        (
            "SS_PACK_SHAPE",
            &[("rn", 1), ("rc", 1), ("rh", 1), ("rw", 1), ("rss", 2)],
        ),
        (
            "DM_LOAD_W_CONF",
            &[("kernel_h", 2), ("kernel_w", 2), ("rstride_oc", 6)],
        ),
        ("PU_PDP0_W_CONF", &[("kernel_h", 2), ("kernel_w", 2)]),
        ("PU_PDP0_MODE_CONF", &[("mode", 0)]),
        ("PU_PDP0_FETCHIF_CONF1", &[("stride_w", 2), ("stride_h", 2)]),
        ("PU_PDP0_FETCHIF_CONF3", &[("rshape", 1)]),
        ("PU_PDP0_OF_CONF", &[("rshape_d", 2)]),
        (
            "ACT0_COMPUTE",
            &[("channel", 1), ("target", 1), ("dest_datatype", 0)],
        ),
        ("PU_PDP0_COMPUTE", &[("tcu_id", 0)]),
        ("END", &[("rs", 0)]),
    ]);
    let replay = replay_job(0, &bytes, &table(), 0x100, 0x1000, 64).expect("replay");
    assert_eq!(replay.work.instruction_classes.pdp, 6);
    assert_eq!(replay.work.pdp_elements, 0);
    assert_eq!(replay.work.macs, 4);
    assert_eq!(replay.work.act0_elements, 1);
    // 2x2 kernel with a 1-byte row (4 bytes weights) + 1 zero point, then
    // 1-byte store + 14-byte ACT0 params; one byte written.
    assert_eq!(replay.work.l2_read_bytes, 4 + 1 + 1 + 14);
    assert_eq!(replay.work.l2_write_bytes, 512 + 1);
}

#[test]
fn mfu_replay_counts_elements_and_parameter_reads() {
    let bytes = program(&[
        ("ADDI", &[("rd", 1), ("rs", 0), ("imm", 1)]),
        ("ADDI", &[("rd", 2), ("rs", 0), ("imm", 1)]),
        ("ADDI", &[("rd", 3), ("rs", 0), ("imm", 1)]),
        ("ADDI", &[("rd", 9), ("rs", 0), ("imm", 2)]),
        ("ADDI", &[("rd", 10), ("rs", 0), ("imm", 2)]),
        ("ADDI", &[("rd", 11), ("rs", 0), ("imm", 4)]),
        ("ADDI", &[("rd", 12), ("rs", 0), ("imm", 2)]),
        ("ADDI", &[("rd", 13), ("rs", 0), ("imm", 8)]),
        (
            "SS_PACK_SHAPE",
            &[("rn", 1), ("rc", 2), ("rh", 3), ("rw", 10), ("rss", 1)],
        ),
        (
            "SS_PACK_SHAPE",
            &[("rn", 1), ("rc", 2), ("rh", 12), ("rw", 11), ("rss", 2)],
        ),
        ("LUI", &[("rd", 4), ("imm", 0x10004)]),
        ("LUI", &[("rd", 5), ("imm", 0x10000)]),
        ("LUI", &[("rd", 6), ("imm", 0x60000)]),
        (
            "MFU_ACT1_CONF_STRIDE",
            &[("rstride_s1", 0), ("rstride_s2", 0), ("rstride_d1", 0)],
        ),
        (
            "MFU_ACT1_CONF_SRC1",
            &[
                ("rslice", 10),
                ("rright_repeats", 9),
                ("rslice_repeats", 9),
                ("sid", 0),
                ("slice_loc", 1),
            ],
        ),
        (
            "MFU_ACT1_CONF_SRC2",
            &[
                ("rleft_repeats", 1),
                ("rshape", 1),
                ("sid", 0),
                ("source_type", 0),
            ],
        ),
        ("MFU_ACT1_CONF_DEST", &[("rlen", 13), ("rshape", 2)]),
        (
            "MFU_ACT1_CONF_DEQ",
            &[
                ("rscale", 0),
                ("rbias", 0),
                ("quant_type", 0),
                ("sid", 0),
                ("rshift_bits", 0),
            ],
        ),
        (
            "MFU_ACT1_CONF_DEQ",
            &[
                ("rscale", 0),
                ("rbias", 0),
                ("quant_type", 0),
                ("sid", 1),
                ("rshift_bits", 0),
            ],
        ),
        (
            "MFU_ACT1_CONF_QUANT",
            &[("quant_type", 3), ("rshift_bits", 0)],
        ),
        (
            "MFU_ACT1_CONF",
            &[("funct4", 0), ("is_by_channel", 1), ("is_16_segments", 0)],
        ),
        (
            "MFU_ACT1_COMPUTE",
            &[
                ("raddr_d1", 4),
                ("raddr_s1", 5),
                ("raddr_s2", 0),
                ("raddr_arg", 6),
            ],
        ),
        ("END", &[("rs", 0)]),
    ]);
    let replay = replay_job(0, &bytes, &table(), 0x100, 0x1000, 64).expect("replay");
    assert_eq!(replay.work.instruction_classes.mfu, 9);
    assert_eq!(replay.work.mfu_elements, 8);
    // 8 fp16 inputs (16 bytes) + one channel's 14-byte parameters read, and
    // 8 i16 outputs (16 bytes) written.
    assert_eq!(replay.work.l2_read_bytes, 30);
    assert_eq!(replay.work.l2_write_bytes, 512 + 16);
}

#[test]
fn missing_tensor_table_is_rejected() {
    let bytes = program(&[("END", &[("rs", 0)])]);
    let err = analyze(&[trace(bytes, Vec::new(), 1)]).expect_err("table");
    assert!(matches!(err, AnalyzeError::MissingTensorTable { .. }));
}

#[test]
fn replay_rejects_oversized_l2_transfer() {
    let bytes = program(&[
        ("ADDI", &[("rd", 1), ("rs", 0), ("imm", 1)]),
        ("ADDI", &[("rd", 2), ("rs", 0), ("imm", 1024)]),
        ("ADDI", &[("rd", 3), ("rs", 0), ("imm", 1024)]),
        ("ADDI", &[("rd", 4), ("rs", 0), ("imm", 1024)]),
        (
            "SS_PACK_SHAPE",
            &[("rn", 1), ("rc", 2), ("rh", 3), ("rw", 4), ("rss", 1)],
        ),
        (
            "L2_LOAD_CONF",
            &[
                ("rstride_d", 0),
                ("rstride_s", 0),
                ("l2_datatype", 0),
                ("ddr_datatype", 0),
            ],
        ),
        ("L2_LOAD", &[("raddr_d", 1), ("raddr_s", 2), ("rshape", 1)]),
        ("END", &[("rs", 0)]),
    ]);
    let err = replay_job(0, &bytes, &table(), 0x100, 0x1000, 100).expect_err("oversized L2");
    match err {
        AnalyzeError::BadConfig { reason, .. } => {
            assert!(reason.contains("L2 transfer"), "{reason}");
        }
        other => panic!("unexpected error: {other}"),
    }
}

#[test]
fn replay_rejects_oversized_mfu_destination() {
    let bytes = program(&[
        ("ADDI", &[("rd", 1), ("rs", 0), ("imm", 1)]),
        ("LUI", &[("rd", 2), ("imm", 0x10000)]),
        (
            "SS_PACK_SHAPE",
            &[("rn", 1), ("rc", 1), ("rh", 1), ("rw", 1), ("rss", 1)],
        ),
        ("MFU_ACT1_CONF_DEST", &[("rlen", 2), ("rshape", 1)]),
        (
            "MFU_ACT1_CONF",
            &[("funct4", 0), ("is_by_channel", 1), ("is_16_segments", 0)],
        ),
        (
            "MFU_ACT1_COMPUTE",
            &[
                ("raddr_d1", 1),
                ("raddr_s1", 0),
                ("raddr_s2", 0),
                ("raddr_arg", 0),
            ],
        ),
        ("END", &[("rs", 0)]),
    ]);
    let err = replay_job(0, &bytes, &table(), 0x100, 0x1000, 100).expect_err("oversized MFU");
    match err {
        AnalyzeError::BadConfig { reason, .. } => {
            assert!(reason.contains("MFU output"), "{reason}");
        }
        other => panic!("unexpected error: {other}"),
    }
}

#[test]
fn replay_rejects_oversized_pdp_work() {
    let bytes = program(&[
        ("ADDI", &[("rd", 1), ("rs", 0), ("imm", 1024)]),
        (
            "SS_PACK_SHAPE",
            &[("rn", 0), ("rc", 1), ("rh", 1), ("rw", 1), ("rss", 1)],
        ),
        (
            "SS_PACK_SHAPE",
            &[("rn", 0), ("rc", 1), ("rh", 1), ("rw", 1), ("rss", 2)],
        ),
        ("PU_PDP0_W_CONF", &[("kernel_h", 3), ("kernel_w", 3)]),
        ("PU_PDP0_FETCHIF_CONF3", &[("rshape", 1)]),
        ("PU_PDP0_OF_CONF", &[("rshape_d", 2)]),
        ("PU_PDP0_COMPUTE", &[("tcu_id", 0), ("raddr_s", 0)]),
        ("END", &[("rs", 0)]),
    ]);
    let err = replay_job(0, &bytes, &table(), 0x100, 0x1000, 100).expect_err("oversized PDP");
    match err {
        AnalyzeError::BadConfig { reason, .. } => {
            assert!(reason.contains("PDP exceeds"), "{reason}");
        }
        other => panic!("unexpected error: {other}"),
    }
}
