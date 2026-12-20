use rhetsim_npu_selfdef::desc::*;

#[test]
fn descriptor_round_trip() {
    let desc = Descriptor {
        opcode: opcode::GEMM_INT8,
        flags: FLAG_RELU,
        input_addr: 0x1234_5678_9ABC_DEF0,
        input_len: 128,
        output_addr: 0x2000,
        output_len: 64,
        m: 4,
        n: 8,
        k: 4,
        dtype: dtype::INT8,
        scale: 0,
        status: completion::DONE,
    };
    let bytes = desc.encode();
    assert_eq!(Descriptor::decode(&bytes), Some(desc));
}

#[test]
fn short_descriptor_is_rejected() {
    assert!(Descriptor::decode(&[0u8; 32]).is_none());
}
