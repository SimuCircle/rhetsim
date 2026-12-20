use rhetsim_ai2d_k230_model_api::job::decode;
use rhetsim_ai2d_k230_model_api::work_counters::*;

/// 4x4 two-channel source, scale 2; tile at the origin.
fn base_words() -> [u32; 36] {
    let mut w = [0u32; 36];
    w[0] = 0x1000;
    w[1] = 0x1010;
    w[2] = 0x1020;
    w[3] = 0x1030;
    w[4] = 0x2000;
    w[5] = 0x2004;
    w[6] = 0x2008;
    w[7] = 0x200c;
    w[8] = 4 | (4 << 16);
    w[10] = 2 | (2 << 16);
    w[12] = 2048.0f32.to_bits();
    w[15] = 2048.0f32.to_bits();
    w[18] = 2 | (2 << 3) | (1 << 8) | (3 << 24) | (3 << 28);
    w[31] = 2 | (2 << 16);
    w[34] = 0;
    w[35] = 0x8000_0000;
    w
}

#[test]
fn measure_counts_a_plain_tile() {
    let cfg = decode(&base_words()).expect("config");
    let work = measure(&cfg);
    assert_eq!(work.jobs, 1);
    assert_eq!(work.output_pixels, 8);
    assert_eq!(work.pad_pixels, 0);
    assert_eq!(work.taps, 32);
    assert_eq!(work.src_bytes, 32);
    assert_eq!(work.dst_bytes, 8);
    assert_eq!(work.dma_reads, 8);
    assert_eq!(work.dma_writes, 4);
}

#[test]
fn measure_counts_top_and_bottom_padding() {
    // 8x4 two-channel source, scale 2 -> 4x2 content in a 4x4 frame with
    // one constant row above and below.  One 2x2 tile covers the content.
    let mut w = [0u32; 36];
    w[0] = 0x1000;
    w[1] = 0x1020;
    w[2] = 0x1040;
    w[3] = 0x1060;
    w[4] = 0x2000;
    w[5] = 0x2010;
    w[6] = 0x2020;
    w[7] = 0x2030;
    w[8] = 8 | (8 << 16);
    w[10] = 4 | (4 << 16);
    w[12] = 2048.0f32.to_bits(); // scale_x = 2
    w[15] = 2048.0f32.to_bits(); // scale_y = 2
    w[18] = 2 | (2 << 3) | (1 << 8) | (3 << 24) | (3 << 28);
    w[28] = 1 | (1 << 16); // pad_top = pad_bottom = 1
    w[31] = 2 | (2 << 16);
    w[34] = 0; // src_x/src_y
    w[35] = 0x8000_0000 | (1 << 16); // dst_y = 1 (content origin)
    let cfg = decode(&w).expect("padded config");
    let work = measure(&cfg);
    assert_eq!(work.output_pixels, 2 * 2 * 2);
    assert_eq!(work.pad_pixels, 2 * 2 * 2);
    assert_eq!(work.dst_bytes, work.output_pixels + work.pad_pixels);
    assert_eq!(work.dma_writes, 2 * (2 + 1 + 1));
}

#[test]
fn accumulate_sums_jobs_and_saturates() {
    let one = Ai2dWorkCounters {
        jobs: 1,
        output_pixels: 8,
        taps: 32,
        ..Ai2dWorkCounters::default()
    };
    let mut total = Ai2dWorkCounters::default();
    total.accumulate(&one);
    total.accumulate(&one);
    assert_eq!(total.jobs, 2);
    assert_eq!(total.output_pixels, 16);
    assert_eq!(total.taps, 64);
    let mut maxed = Ai2dWorkCounters {
        src_bytes: u64::MAX,
        ..Ai2dWorkCounters::default()
    };
    maxed.accumulate(&Ai2dWorkCounters {
        src_bytes: 1,
        ..Ai2dWorkCounters::default()
    });
    assert_eq!(maxed.src_bytes, u64::MAX);
}
