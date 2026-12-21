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
