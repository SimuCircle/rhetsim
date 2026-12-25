//! Adversarial guest-input hardening and deterministic fuzz checks for the
//! closeout GUEST-HARDEN item (NPU, GPGPU, DMA, virtqueue, virtio-iommu).

use rhetsim_component_conformance::TestPlatform;
use rhetsim_dpu_sapphire::blk::SramVirtioBlk;
use rhetsim_dpu_sapphire::DpuMemory;
use rhetsim_gpgpu_sagora::{cmd_proc, Gpgpu};
use rhetsim_io_dma::DmaEngine;
use rhetsim_kit::backend::timing::FidelityLevel;
use rhetsim_kit::backend::transaction::{Request, RequestOp, TransactionEngine};
use rhetsim_kit::bus::mem_bus::MemBus;
use rhetsim_kit::error::{RhetError, RhetResult};
use rhetsim_kit::mem::{GuestMem, MemAccessSize, MemAttrs, MemTarget};
use rhetsim_kit::rhetsim_core::mem_handle::UnitMemTarget;
use rhetsim_kit::security::SecurityWorld;
use rhetsim_kit::unit::Unit;
use rhetsim_mem_dram::Dram;
use rhetsim_npu_selfdef::desc::{completion, dtype, opcode, Descriptor};
use rhetsim_npu_selfdef::{
    Npu, REG_CONTROL, REG_DOORBELL, REG_ERROR, REG_IRQ_ENABLE, REG_QUEUE_BASE_HI,
    REG_QUEUE_BASE_LO, REG_QUEUE_HEAD, REG_QUEUE_SIZE, REG_QUEUE_TAIL,
};
use rhetsim_virtio::iommu::VirtioIommu;
use rhetsim_virtio::virtqueue::{self, VirtQueueRings};
use rhetsim_virtio::{VirtioBackend, VirtioDesc};
use std::sync::{Arc, Mutex};

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn pick<T: Copy>(&mut self, values: &[T]) -> T {
        values[(self.next() as usize) % values.len()]
    }
}

fn bus_with_dram(size: usize) -> Arc<MemBus> {
    let mut bus = MemBus::new("guest-harden-test");
    bus.map(
        Arc::new(Dram::with_base("dram0", size, 0)) as Arc<dyn MemTarget>,
        0,
        MemAttrs::rw(),
        None,
    )
    .expect("map dram");
    Arc::new(bus)
}

// ---------------------------------------------------------------------------
// NPU
// ---------------------------------------------------------------------------

const NPU_BASE: u64 = 0x1000_0000;
const NPU_QUEUE_BASE: u64 = 0x2000;
const NPU_QUEUE_SIZE: u32 = 16;
const NPU_DESC_SIZE: u64 = 64;

fn npu_platform() -> (Arc<MemBus>, Npu) {
    let bus = bus_with_dram(0x10000);
    let npu = Npu::with_bus("npu0", NPU_BASE, Arc::clone(&bus));
    (bus, npu)
}

fn npu_write_bytes(bus: &MemBus, addr: u64, data: &[u8]) {
    for (offset, byte) in data.iter().enumerate() {
        bus.write(
            addr + offset as u64,
            MemAccessSize::U8,
            u64::from(*byte),
            0,
            SecurityWorld::Root,
        )
        .expect("write byte");
    }
}

fn npu_write_descriptor(bus: &MemBus, index: u32, descriptor: &Descriptor) {
    npu_write_bytes(
        bus,
        NPU_QUEUE_BASE + u64::from(index) * NPU_DESC_SIZE,
        &descriptor.encode(),
    );
}

fn npu_configure(npu: &Npu, queue_base: u64) {
    npu.write(
        REG_QUEUE_BASE_LO,
        MemAccessSize::U32,
        queue_base & 0xffff_ffff,
    )
    .expect("queue base lo");
    npu.write(REG_QUEUE_BASE_HI, MemAccessSize::U32, queue_base >> 32)
        .expect("queue base hi");
    npu.write(
        REG_QUEUE_SIZE,
        MemAccessSize::U32,
        u64::from(NPU_QUEUE_SIZE),
    )
    .expect("queue size");
    npu.write(REG_CONTROL, MemAccessSize::U32, 1)
        .expect("enable");
    npu.write(REG_IRQ_ENABLE, MemAccessSize::U32, 3)
        .expect("irq enable");
}

#[test]
fn npu_oversized_output_is_rejected_without_allocating() {
    let (bus, npu) = npu_platform();
    // m*k + k*n = 1 + 33_554_432 fits the 64 MiB input cap, but the output
    // m*n*4 = 128 MiB exceeds the model cap. The old path allocated m*n
    // elements (~16 PiB) before touching guest memory.
    let n = 33_554_432u32;
    npu_write_descriptor(
        &bus,
        0,
        &Descriptor {
            opcode: opcode::GEMM_INT8,
            input_addr: 0x4000,
            input_len: u64::from(1 + n),
            output_addr: 0x5000,
            output_len: u64::from(n) * 4,
            m: 1,
            n,
            k: 1,
            dtype: dtype::INT8,
            ..Descriptor::default()
        },
    );
    npu_configure(&npu, NPU_QUEUE_BASE);
    npu.write(REG_QUEUE_TAIL, MemAccessSize::U32, 1).unwrap();
    npu.write(REG_DOORBELL, MemAccessSize::U32, 1).unwrap();
    assert_eq!(
        npu.read(REG_ERROR, MemAccessSize::U32).unwrap() as u32,
        completion::OUT_OF_RANGE
    );
}

#[test]
fn npu_queue_base_overflow_reports_bad_address() {
    let (_bus, npu) = npu_platform();
    // Aligned queue base near u64::MAX: the second descriptor address
    // overflows and must become a BAD_ADDRESS completion, not a panic.
    let base: u64 = !0x3f;
    npu_configure(&npu, base);
    npu.write(REG_QUEUE_TAIL, MemAccessSize::U32, 2).unwrap();
    npu.write(REG_DOORBELL, MemAccessSize::U32, 1).unwrap();
    assert_eq!(
        npu.read(REG_ERROR, MemAccessSize::U32).unwrap() as u32,
        completion::BAD_ADDRESS
    );
    assert_eq!(
        npu.read(REG_QUEUE_HEAD, MemAccessSize::U32).unwrap() as u32,
        2
    );
}

#[test]
fn npu_self_dma_to_own_mmio_fails_closed_without_deadlock() {
    let bus = bus_with_dram(0x10000);
    let npu = Npu::with_bus("npu0", NPU_BASE, Arc::clone(&bus));
    let unit: Arc<Mutex<Box<dyn Unit>>> = Arc::new(Mutex::new(Box::new(npu)));
    bus.map_dynamic(
        Arc::new(UnitMemTarget::new(unit)),
        NPU_BASE,
        MemAttrs::rw().without_dma(),
        None,
    )
    .expect("map npu mmio");
    let write = |offset: u64, value: u64| {
        bus.write(
            NPU_BASE + offset,
            MemAccessSize::U32,
            value,
            0,
            SecurityWorld::Root,
        )
        .expect("mmio write");
    };
    write(REG_QUEUE_BASE_LO, NPU_BASE);
    write(REG_QUEUE_BASE_HI, 0);
    write(REG_QUEUE_SIZE, u64::from(NPU_QUEUE_SIZE));
    write(REG_CONTROL, 1);
    write(REG_QUEUE_TAIL, 1);
    write(REG_DOORBELL, 1);

    let read = |offset: u64| {
        bus.read(
            NPU_BASE + offset,
            MemAccessSize::U32,
            0,
            SecurityWorld::Root,
        )
        .expect("mmio read") as u32
    };
    assert_eq!(read(REG_ERROR), completion::BAD_ADDRESS);
    assert_eq!(read(REG_QUEUE_HEAD), 1);
}

#[test]
fn npu_gemm_output_to_own_mmio_fails_closed() {
    let bus = bus_with_dram(0x10000);
    let npu = Npu::with_bus("npu0", NPU_BASE, Arc::clone(&bus));
    let unit: Arc<Mutex<Box<dyn Unit>>> = Arc::new(Mutex::new(Box::new(npu)));
    bus.map_dynamic(
        Arc::new(UnitMemTarget::new(unit)),
        NPU_BASE,
        MemAttrs::rw().without_dma(),
        None,
    )
    .expect("map npu mmio");
    let descriptor = Descriptor {
        opcode: opcode::GEMM_INT8,
        input_addr: 0x4000,
        input_len: 8,
        output_addr: NPU_BASE,
        output_len: 16,
        m: 2,
        n: 2,
        k: 2,
        dtype: dtype::INT8,
        ..Descriptor::default()
    };
    npu_write_descriptor(&bus, 0, &descriptor);
    let write = |offset: u64, value: u64| {
        bus.write(
            NPU_BASE + offset,
            MemAccessSize::U32,
            value,
            0,
            SecurityWorld::Root,
        )
        .expect("mmio write");
    };
    write(REG_QUEUE_BASE_LO, NPU_QUEUE_BASE);
    write(REG_QUEUE_BASE_HI, 0);
    write(REG_QUEUE_SIZE, u64::from(NPU_QUEUE_SIZE));
    write(REG_CONTROL, 1);
    write(REG_QUEUE_TAIL, 1);
    write(REG_DOORBELL, 1);
    assert_eq!(
        bus.read(
            NPU_BASE + REG_ERROR,
            MemAccessSize::U32,
            0,
            SecurityWorld::Root
        )
        .expect("error") as u32,
        completion::BAD_ADDRESS
    );
    assert_eq!(
        bus.read(
            NPU_BASE + REG_QUEUE_HEAD,
            MemAccessSize::U32,
            0,
            SecurityWorld::Root
        )
        .expect("head") as u32,
        1
    );
}

#[test]
fn realizer_marks_device_mmio_as_non_dma() {
    let class = rhetsim_npu_selfdef::npu_class().expect("npu class");
    let platform = TestPlatform::new(&class, serde_json::json!({}), FidelityLevel::Functional, 1)
        .expect("conformance platform");
    let write = |offset: u64, value: u64| {
        platform
            .mmio_write(offset, MemAccessSize::U32, value)
            .expect("mmio write");
    };
    write(REG_QUEUE_BASE_LO, rhetsim_component_conformance::DUT_BASE);
    write(REG_QUEUE_BASE_HI, 0);
    write(REG_QUEUE_SIZE, u64::from(NPU_QUEUE_SIZE));
    write(REG_CONTROL, 1);
    write(REG_QUEUE_TAIL, 1);
    write(REG_DOORBELL, 1);
    let error = platform
        .mmio_read(REG_ERROR, MemAccessSize::U32)
        .expect("error") as u32;
    assert_eq!(error, completion::BAD_ADDRESS);
    let head = platform
        .mmio_read(REG_QUEUE_HEAD, MemAccessSize::U32)
        .expect("head") as u32;
    assert_eq!(head, 1);
}

#[test]
fn npu_gemm_mac_budget_rejects_oversized_descriptor() {
    let (bus, npu) = npu_platform();
    // Fits every byte cap, but m*n*k = 1_114_112 exceeds GEMM_MAX_MACS.
    npu_write_descriptor(
        &bus,
        0,
        &Descriptor {
            opcode: opcode::GEMM_INT8,
            input_addr: 0x4000,
            input_len: 8_704,
            output_addr: 0x5000,
            output_len: 262_144,
            m: 256,
            n: 256,
            k: 17,
            dtype: dtype::INT8,
            ..Descriptor::default()
        },
    );
    npu_configure(&npu, NPU_QUEUE_BASE);
    npu.write(REG_QUEUE_TAIL, MemAccessSize::U32, 1).unwrap();
    npu.write(REG_DOORBELL, MemAccessSize::U32, 1).unwrap();
    assert_eq!(
        npu.read(REG_ERROR, MemAccessSize::U32).unwrap() as u32,
        completion::OUT_OF_RANGE
    );
}

#[test]
fn npu_gemm_doorbell_mac_budget_is_cumulative() {
    let (bus, npu) = npu_platform();
    let descriptor = Descriptor {
        opcode: opcode::GEMM_INT8,
        input_addr: 0x4000,
        input_len: 32_768,
        output_addr: 0xC000,
        output_len: 16_384,
        m: 64,
        n: 64,
        k: 256,
        dtype: dtype::INT8,
        ..Descriptor::default()
    };
    for index in 0..5u32 {
        npu_write_descriptor(&bus, index, &descriptor);
    }
    npu_configure(&npu, NPU_QUEUE_BASE);
    npu.write(REG_QUEUE_TAIL, MemAccessSize::U32, 5).unwrap();
    npu.write(REG_DOORBELL, MemAccessSize::U32, 1).unwrap();
    assert_eq!(
        npu.read(REG_ERROR, MemAccessSize::U32).unwrap() as u32,
        completion::OUT_OF_RANGE
    );
    assert_eq!(
        npu.read(REG_QUEUE_HEAD, MemAccessSize::U32).unwrap() as u32,
        5
    );
    let status = |index: u64| {
        bus.read(
            NPU_QUEUE_BASE + index * NPU_DESC_SIZE + 0x3C,
            MemAccessSize::U32,
            0,
            SecurityWorld::Root,
        )
        .expect("status read") as u32
    };
    for index in 0..4 {
        assert_eq!(status(index), completion::DONE, "descriptor {index}");
    }
    assert_eq!(status(4), completion::OUT_OF_RANGE);
}

#[test]
fn npu_randomized_descriptors_do_not_panic() {
    let (bus, npu) = npu_platform();
    npu_configure(&npu, NPU_QUEUE_BASE);
    let mut rng = Rng::new(0x4e50_552d_4841_5244);
    let dims = [0u32, 1, 2, 4, 0xffff, 0x1_0000, u32::MAX];
    let lens = [0u64, 1, 8, 16, 64, 65_536, u64::MAX, u64::MAX - 3];
    let addrs = [
        0u64,
        0x3000,
        0x4000,
        0x8000,
        u64::MAX,
        u64::MAX - 3,
        0xffff_ffff_ffff_ffc0,
    ];
    for step in 0u32..128 {
        let index = step % NPU_QUEUE_SIZE;
        let descriptor = Descriptor {
            opcode: rng.pick(&[
                opcode::NOP,
                opcode::SYNC,
                opcode::GEMM_INT8,
                opcode::SOFTMAX,
                0xdead_beef,
            ]),
            flags: rng.pick(&[0, 1, 2, u32::MAX]),
            input_addr: rng.pick(&addrs),
            input_len: rng.pick(&lens),
            output_addr: rng.pick(&addrs),
            output_len: rng.pick(&lens),
            m: rng.pick(&dims),
            n: rng.pick(&dims),
            k: rng.pick(&dims),
            dtype: rng.pick(&[dtype::INT8, dtype::FP16, dtype::FP32, 9]),
            scale: rng.pick(&[0, 1, u32::MAX]),
            status: 0,
        };
        npu_write_descriptor(&bus, index, &descriptor);
        npu.write(REG_QUEUE_TAIL, MemAccessSize::U32, u64::from(step + 1))
            .unwrap();
        npu.write(REG_DOORBELL, MemAccessSize::U32, 1).unwrap();
        assert_eq!(
            npu.read(REG_QUEUE_HEAD, MemAccessSize::U32).unwrap() as u32,
            step + 1
        );
    }
}

// ---------------------------------------------------------------------------
// GPGPU
// ---------------------------------------------------------------------------

#[test]
fn gpgpu_vram_rejects_overflowing_ranges() {
    let gpu = Gpgpu::new("gpu0", 0x1000);
    let vram = gpu.vram();
    for offset in [
        0u64,
        1,
        0xfff,
        0x1000,
        0x1001,
        u64::MAX,
        u64::MAX - 1,
        u64::MAX - 7,
        u64::MAX - 0x3f,
        1u64 << 63,
    ] {
        for size in [
            MemAccessSize::U8,
            MemAccessSize::U16,
            MemAccessSize::U32,
            MemAccessSize::U64,
            MemAccessSize::U128,
        ] {
            let nbytes = size as u64;
            let expected_ok = size != MemAccessSize::U128
                && offset.checked_add(nbytes).is_some_and(|end| end <= 0x1000);
            assert_eq!(
                vram.read(offset, size).is_ok(),
                expected_ok,
                "read offset={offset:#x} size={size:?}"
            );
            assert_eq!(
                vram.write(offset, size, 0x5a).is_ok(),
                expected_ok,
                "write offset={offset:#x} size={size:?}"
            );
        }
    }
    let mut buf = [0u8; 8];
    assert!(vram.read_bulk(u64::MAX - 3, &mut buf).is_err());
    assert!(vram.write_bulk(u64::MAX - 3, &buf).is_err());
    assert!(vram.read_bulk(0, &mut buf).is_ok());
    assert!(vram.write_bulk(0x1000, &[]).is_ok());

    // Deterministic VRAM fuzz: arbitrary 64-bit offsets must never panic.
    let mut rng = Rng::new(0x5652_414d_4655_5a5a);
    for _ in 0..512 {
        let offset = rng.next();
        let value = rng.next();
        let ok = offset.checked_add(8).is_some_and(|end| end <= 0x1000);
        assert_eq!(vram.read(offset, MemAccessSize::U64).is_ok(), ok);
        assert_eq!(vram.write(offset, MemAccessSize::U64, value).is_ok(), ok);
        let mut buf = [0u8; 8];
        assert_eq!(vram.read_bulk(offset, &mut buf).is_ok(), ok);
        assert_eq!(vram.write_bulk(offset, &buf).is_ok(), ok);
    }
}

#[test]
fn gpgpu_kernel_dimensions_and_vector_lengths_are_bounded() {
    let gpu = Gpgpu::new("gpu0", 0x1000);
    for (grid, block) in [
        ([u32::MAX, 1, 1], [u32::MAX, 1, 1]),
        ([1, 1, 1], [u32::MAX, 1, 1]),
        ([65_537, 1, 1], [1, 1, 1]),
        ([65_536, 1, 1], [2, 1, 1]),
        ([0, 1, 1], [1, 1, 1]),
        ([1, 1, 1], [0, 1, 1]),
    ] {
        let error = gpu
            .submit_kernel(0, grid, block)
            .expect_err("oversized or zero kernel dimensions must be rejected");
        assert!(
            matches!(error, RhetError::InvalidConfig(_)),
            "grid={grid:?} block={block:?}: {error:?}"
        );
    }

    for (len, src_a, src_b, dst) in [
        (u64::MAX, 0, 0, 0),
        (1u64 << 62, 0, 0, 0),
        (2, 0xffc, 0, 0),
        (1, 0, 0, 0x1000),
        (4, 0x1000, 0, 0),
        (1, u64::MAX, 0, 0),
    ] {
        let result = gpu.submit(Request::new(RequestOp::Accel {
            opcode: cmd_proc::OP_VECTOR_ADD,
            args: [len, src_a, src_b, dst],
        }));
        assert!(
            result.is_err(),
            "invalid vector op len={len} src_a={src_a:#x} dst={dst:#x}"
        );
    }
    assert!(gpu
        .submit(Request::new(RequestOp::Accel {
            opcode: cmd_proc::OP_VECTOR_ADD,
            args: [0, u64::MAX, u64::MAX, u64::MAX],
        }))
        .is_ok());
    assert!(gpu
        .submit(Request::new(RequestOp::Accel {
            opcode: cmd_proc::OP_VECTOR_ADD,
            args: [2, 0, 4, 8],
        }))
        .is_ok());
}

#[test]
fn gpgpu_randomized_requests_do_not_panic() {
    let gpu = Gpgpu::new("gpu0", 0x1000);
    let mut rng = Rng::new(0x4750_555f_4655_5a5a);
    let offsets = [
        0u64,
        4,
        8,
        0x100,
        0xff0,
        0x1000,
        u64::MAX,
        u64::MAX - 3,
        1 << 63,
    ];
    let lens = [0u64, 1, 2, 4, u64::MAX, 1 << 40];
    for _ in 0..128 {
        let opcode = rng.pick(&[
            cmd_proc::OP_VECTOR_ADD,
            cmd_proc::OP_VECTOR_MUL,
            cmd_proc::OP_NOP,
            0x99,
        ]);
        let result = gpu.submit(Request::new(RequestOp::Accel {
            opcode,
            args: [
                rng.pick(&lens),
                rng.pick(&offsets),
                rng.pick(&offsets),
                rng.pick(&offsets),
            ],
        }));
        // Valid small ops return Ok; malformed ranges return Err. Neither may
        // panic or allocate from guest dimensions.
        let _ = result;
    }
}

// ---------------------------------------------------------------------------
// io-dma
// ---------------------------------------------------------------------------

#[test]
fn dma_copy_rejects_overflowing_ranges() {
    let bus = bus_with_dram(0x1000);
    let dma = DmaEngine::new("dma0", 0xf000_0000, bus);
    for (src, dst, len) in [
        (u64::MAX - 3, 0, 8),
        (0, u64::MAX - 3, 8),
        (u64::MAX, 0, 1),
        (0, u64::MAX, 1),
        (1u64 << 63, 0, 1u64 << 63),
    ] {
        let completion = dma
            .submit(Request::new(RequestOp::DmaCopy { src, dst, len }))
            .expect("dma submit returns a completion");
        assert!(
            !completion.is_ok(),
            "src={src:#x} dst={dst:#x} len={len} must fail"
        );
    }
    // Register path with an overflowing source range sets the error bit.
    let bus = bus_with_dram(0x1000);
    let dma = DmaEngine::new("dma0", 0xf000_0000, bus);
    dma.write(0x00, MemAccessSize::U64, u64::MAX - 3).unwrap();
    dma.write(0x08, MemAccessSize::U64, 0).unwrap();
    dma.write(0x10, MemAccessSize::U32, 8).unwrap();
    dma.write(0x14, MemAccessSize::U32, 1).unwrap();
    assert!(dma.is_done());
    assert_ne!(dma.read(0x18, MemAccessSize::U32).unwrap() & 2, 0);
}

#[test]
fn dma_randomized_copies_do_not_panic() {
    let bus = bus_with_dram(0x1000);
    let dma = DmaEngine::new("dma0", 0xf000_0000, bus);
    let mut rng = Rng::new(0x444d_415f_4655_5a5a);
    let addrs = [0u64, 0xff0, 0x1000, u64::MAX - 3, u64::MAX, 1 << 63];
    let lens = [0u64, 1, 5, 8, 16, u32::MAX as u64, u64::MAX];
    for _ in 0..128 {
        let src = rng.pick(&addrs);
        let dst = rng.pick(&addrs);
        let len = rng.pick(&lens);
        let completion = dma
            .submit(Request::new(RequestOp::DmaCopy { src, dst, len }))
            .expect("dma submit returns a completion");
        let _ = completion.error_code();
    }
}

// ---------------------------------------------------------------------------
// virtqueue / virtio-iommu
// ---------------------------------------------------------------------------

struct TestMem {
    data: Mutex<Vec<u8>>,
}

impl TestMem {
    fn new(size: usize) -> Self {
        Self {
            data: Mutex::new(vec![0u8; size]),
        }
    }

    fn write_u16(&self, addr: u64, value: u16) {
        self.write_guest(addr, &value.to_le_bytes()).expect("u16");
    }

    fn read_u16(&self, addr: u64) -> u16 {
        let bytes = self.read_guest(addr, 2).expect("u16");
        u16::from_le_bytes([bytes[0], bytes[1]])
    }

    fn write_u32(&self, addr: u64, value: u32) {
        self.write_guest(addr, &value.to_le_bytes()).expect("u32");
    }

    fn write_u64(&self, addr: u64, value: u64) {
        self.write_guest(addr, &value.to_le_bytes()).expect("u64");
    }
}

impl GuestMem for TestMem {
    fn read_guest(&self, addr: u64, len: usize) -> RhetResult<Vec<u8>> {
        let data = self.data.lock().unwrap();
        let start = usize::try_from(addr).map_err(|_| RhetError::AddressNotMapped(addr))?;
        let end = start
            .checked_add(len)
            .ok_or(RhetError::AddressNotMapped(addr))?;
        data.get(start..end)
            .map(|slice| slice.to_vec())
            .ok_or(RhetError::AddressNotMapped(addr))
    }

    fn write_guest(&self, addr: u64, bytes: &[u8]) -> RhetResult<()> {
        let mut data = self.data.lock().unwrap();
        let start = usize::try_from(addr).map_err(|_| RhetError::AddressNotMapped(addr))?;
        let end = start
            .checked_add(bytes.len())
            .ok_or(RhetError::AddressNotMapped(addr))?;
        let slice = data
            .get_mut(start..end)
            .ok_or(RhetError::AddressNotMapped(addr))?;
        slice.copy_from_slice(bytes);
        Ok(())
    }
}

struct RecordingBackend {
    calls: usize,
}

impl VirtioBackend for RecordingBackend {
    fn device_type(&self) -> u16 {
        2
    }

    fn class_code(&self) -> u32 {
        0
    }

    fn features(&self) -> u64 {
        0
    }

    fn num_queues(&self) -> u16 {
        1
    }

    fn config_read(&self, _offset: u64) -> u8 {
        0
    }

    fn handle(
        &mut self,
        _queue: u16,
        _chain: &[VirtioDesc],
        _mem: &dyn GuestMem,
    ) -> RhetResult<Option<u32>> {
        self.calls += 1;
        Ok(Some(4))
    }

    fn reset(&mut self) {}
}

fn write_desc(mem: &TestMem, table: u64, index: u16, desc: &VirtioDesc) {
    let at = table + u64::from(index) * 16;
    mem.write_u64(at, desc.addr);
    mem.write_u32(at + 8, desc.len);
    let mut flags_next = [0u8; 4];
    flags_next[0..2].copy_from_slice(&desc.flags.to_le_bytes());
    flags_next[2..4].copy_from_slice(&0u16.to_le_bytes());
    mem.write_guest(at + 12, &flags_next).expect("flags");
}

fn write_desc_with_next(mem: &TestMem, table: u64, index: u16, desc: &VirtioDesc, next: u16) {
    let at = table + u64::from(index) * 16;
    mem.write_u64(at, desc.addr);
    mem.write_u32(at + 8, desc.len);
    let mut tail = [0u8; 4];
    tail[0..2].copy_from_slice(&desc.flags.to_le_bytes());
    tail[2..4].copy_from_slice(&next.to_le_bytes());
    mem.write_guest(at + 12, &tail).expect("flags/next");
}

#[test]
fn virtqueue_rejects_invalid_sizes_and_overflowing_addresses() {
    let mem = TestMem::new(0x1000);
    let mut backend = RecordingBackend { calls: 0 };
    for size in [0u16, 3, 6, 100] {
        let mut rings = VirtQueueRings {
            queue_index: 0,
            size,
            desc: 0x100,
            avail: 0x400,
            used: 0x500,
        };
        assert_eq!(
            virtqueue::process_available(&mut backend, &mem, rings, 0),
            (0, false)
        );
        rings.desc = 0;
        assert_eq!(
            virtqueue::process_available(&mut backend, &mem, rings, 0),
            (0, false)
        );
    }
    for (desc, avail, used) in [
        (u64::MAX - 7, 0x400, 0x500),
        (0x100, u64::MAX - 1, 0x500),
        (0x100, 0x400, u64::MAX - 1),
        (u64::MAX, u64::MAX, u64::MAX),
    ] {
        let rings = VirtQueueRings {
            queue_index: 0,
            size: 16,
            desc,
            avail,
            used,
        };
        assert_eq!(
            virtqueue::process_available(&mut backend, &mem, rings, 0),
            (0, false)
        );
    }
    assert_eq!(backend.calls, 0);
    assert!(virtqueue::read_chain_with_size(&mem, u64::MAX - 8, 4, 3).is_err());
    assert!(virtqueue::read_chain_with_size(&mem, 0x100, 4, 4).is_err());
    assert!(virtqueue::read_chain_with_size(&mem, 0x100, 3, 0).is_err());
}

#[test]
fn malformed_chains_complete_with_error_and_queue_continues() {
    let mem = TestMem::new(0x1000);
    let mut backend = RecordingBackend { calls: 0 };
    let rings = VirtQueueRings {
        queue_index: 0,
        size: 4,
        desc: 0x100,
        avail: 0x400,
        used: 0x500,
    };
    // Available ring points to head 4, outside queue size 4.
    mem.write_u16(0x402, 1);
    mem.write_u16(0x404, 4);
    assert_eq!(
        virtqueue::process_available(&mut backend, &mem, rings, 0),
        (1, true)
    );
    assert_eq!(backend.calls, 0);
    assert_eq!(mem.read_u16(0x502), 1);
    let entry = mem.read_guest(0x504, 8).expect("used entry");
    assert_eq!(u32::from_le_bytes(entry[0..4].try_into().unwrap()), 4);
    assert_eq!(u32::from_le_bytes(entry[4..8].try_into().unwrap()), 0);

    // head 0 is valid, but its NEXT index 4 is outside the queue.
    write_desc_with_next(
        &mem,
        0x100,
        0,
        &VirtioDesc {
            addr: 0x600,
            len: 4,
            flags: virtqueue::VIRTQ_DESC_F_NEXT,
        },
        4,
    );
    mem.write_u16(0x406, 0);
    mem.write_u16(0x402, 2);
    assert_eq!(
        virtqueue::process_available(&mut backend, &mem, rings, 1),
        (2, true)
    );
    assert_eq!(backend.calls, 0);
    assert_eq!(mem.read_u16(0x502), 2);
    let entry = mem.read_guest(0x50c, 8).expect("used entry");
    assert_eq!(u32::from_le_bytes(entry[0..4].try_into().unwrap()), 0);
    assert_eq!(u32::from_le_bytes(entry[4..8].try_into().unwrap()), 0);

    // The queue keeps draining valid chains after malformed ones.
    write_desc(
        &mem,
        0x100,
        1,
        &VirtioDesc {
            addr: 0x700,
            len: 4,
            flags: 0,
        },
    );
    mem.write_u16(0x408, 1);
    mem.write_u16(0x402, 3);
    assert_eq!(
        virtqueue::process_available(&mut backend, &mem, rings, 2),
        (3, true)
    );
    assert_eq!(backend.calls, 1);
    assert_eq!(mem.read_u16(0x502), 3);
    let entry = mem.read_guest(0x514, 8).expect("used entry");
    assert_eq!(u32::from_le_bytes(entry[0..4].try_into().unwrap()), 1);
    assert_eq!(u32::from_le_bytes(entry[4..8].try_into().unwrap()), 4);
}

struct FailingFirstBackend {
    calls: usize,
}

impl VirtioBackend for FailingFirstBackend {
    fn device_type(&self) -> u16 {
        2
    }
    fn class_code(&self) -> u32 {
        0
    }
    fn features(&self) -> u64 {
        0
    }
    fn num_queues(&self) -> u16 {
        1
    }
    fn config_read(&self, _offset: u64) -> u8 {
        0
    }
    fn handle(
        &mut self,
        _queue: u16,
        _chain: &[VirtioDesc],
        _mem: &dyn GuestMem,
    ) -> RhetResult<Option<u32>> {
        self.calls += 1;
        if self.calls == 1 {
            Err(RhetError::InvalidState("backend rejected request".into()))
        } else {
            Ok(Some(4))
        }
    }
    fn reset(&mut self) {}
}

#[test]
fn backend_errors_complete_with_error_status_and_queue_continues() {
    let mem = TestMem::new(0x1000);
    let mut backend = FailingFirstBackend { calls: 0 };
    let rings = VirtQueueRings {
        queue_index: 0,
        size: 4,
        desc: 0x100,
        avail: 0x400,
        used: 0x500,
    };
    write_desc(
        &mem,
        0x100,
        0,
        &VirtioDesc {
            addr: 0x600,
            len: 8,
            flags: virtqueue::VIRTQ_DESC_F_WRITE,
        },
    );
    write_desc(
        &mem,
        0x100,
        1,
        &VirtioDesc {
            addr: 0x700,
            len: 4,
            flags: 0,
        },
    );
    mem.write_u16(0x402, 2);
    mem.write_u16(0x404, 0);
    mem.write_u16(0x406, 1);
    assert_eq!(
        virtqueue::process_available(&mut backend, &mem, rings, 0),
        (2, true)
    );
    assert_eq!(backend.calls, 2);
    assert_eq!(mem.read_u16(0x502), 2);
    let entry = mem.read_guest(0x504, 8).expect("used entry");
    assert_eq!(u32::from_le_bytes(entry[0..4].try_into().unwrap()), 0);
    assert_eq!(u32::from_le_bytes(entry[4..8].try_into().unwrap()), 1);
    assert_eq!(mem.read_guest(0x604, 1).unwrap(), vec![1]);
    let entry = mem.read_guest(0x50c, 8).expect("used entry");
    assert_eq!(u32::from_le_bytes(entry[0..4].try_into().unwrap()), 1);
    assert_eq!(u32::from_le_bytes(entry[4..8].try_into().unwrap()), 4);
}

struct FaultyMem {
    inner: TestMem,
    fail_write: Mutex<Option<u64>>,
    idx_addr: u64,
    entry_addr: u64,
    entry_before_idx: Mutex<Option<Vec<u8>>>,
}

impl GuestMem for FaultyMem {
    fn read_guest(&self, addr: u64, len: usize) -> RhetResult<Vec<u8>> {
        self.inner.read_guest(addr, len)
    }

    fn write_guest(&self, addr: u64, bytes: &[u8]) -> RhetResult<()> {
        if addr == self.idx_addr {
            *self.entry_before_idx.lock().unwrap() = self.inner.read_guest(self.entry_addr, 8).ok();
        }
        if *self.fail_write.lock().unwrap() == Some(addr) {
            return Err(RhetError::InvalidState("injected guest-write fault".into()));
        }
        self.inner.write_guest(addr, bytes)
    }
}

fn faulty_mem() -> FaultyMem {
    FaultyMem {
        inner: TestMem::new(0x1000),
        fail_write: Mutex::new(None),
        idx_addr: 0x502,
        entry_addr: 0x504,
        entry_before_idx: Mutex::new(None),
    }
}

fn write_single_ring(mem: &FaultyMem) {
    write_desc(
        &mem.inner,
        0x100,
        0,
        &VirtioDesc {
            addr: 0x600,
            len: 4,
            flags: 0,
        },
    );
    mem.inner.write_u16(0x402, 1);
    mem.inner.write_u16(0x404, 0);
    mem.inner.write_u16(0x502, 0);
}

#[test]
fn used_ring_write_failures_do_not_advance_last_avail() {
    let rings = VirtQueueRings {
        queue_index: 0,
        size: 4,
        desc: 0x100,
        avail: 0x400,
        used: 0x500,
    };
    // A failed used-entry write leaves idx and last_avail unchanged.
    let mem = faulty_mem();
    write_single_ring(&mem);
    let mut backend = RecordingBackend { calls: 0 };
    *mem.fail_write.lock().unwrap() = Some(0x504);
    assert_eq!(
        virtqueue::process_available(&mut backend, &mem, rings, 0),
        (0, false)
    );
    assert_eq!(mem.inner.read_u16(0x502), 0);
    *mem.fail_write.lock().unwrap() = None;
    assert_eq!(
        virtqueue::process_available(&mut backend, &mem, rings, 0),
        (1, true)
    );
    assert_eq!(mem.inner.read_u16(0x502), 1);
    let entry = mem.inner.read_guest(0x504, 8).expect("used entry");
    assert_eq!(u32::from_le_bytes(entry[0..4].try_into().unwrap()), 0);
    assert_eq!(u32::from_le_bytes(entry[4..8].try_into().unwrap()), 4);
    let observed = mem
        .entry_before_idx
        .lock()
        .unwrap()
        .clone()
        .expect("used entry must be written before used.idx");
    assert_eq!(observed, entry);

    // A failed used.idx write also leaves last_avail unchanged.
    let mem = faulty_mem();
    write_single_ring(&mem);
    let mut backend = RecordingBackend { calls: 0 };
    *mem.fail_write.lock().unwrap() = Some(0x502);
    assert_eq!(
        virtqueue::process_available(&mut backend, &mem, rings, 0),
        (0, false)
    );
    assert_eq!(mem.inner.read_u16(0x502), 0);
    let observed = mem
        .entry_before_idx
        .lock()
        .unwrap()
        .clone()
        .expect("used entry must be written before used.idx");
    assert_eq!(u32::from_le_bytes(observed[0..4].try_into().unwrap()), 0);
    assert_eq!(u32::from_le_bytes(observed[4..8].try_into().unwrap()), 4);
    *mem.fail_write.lock().unwrap() = None;
    assert_eq!(
        virtqueue::process_available(&mut backend, &mem, rings, 0),
        (1, true)
    );
    assert_eq!(mem.inner.read_u16(0x502), 1);
}

#[test]
fn virtqueue_valid_chain_still_completes() {
    let mem = TestMem::new(0x1000);
    let mut backend = RecordingBackend { calls: 0 };
    let rings = VirtQueueRings {
        queue_index: 0,
        size: 4,
        desc: 0x100,
        avail: 0x400,
        used: 0x500,
    };
    write_desc(
        &mem,
        0x100,
        0,
        &VirtioDesc {
            addr: 0x600,
            len: 4,
            flags: 0,
        },
    );
    mem.write_u16(0x402, 1);
    mem.write_u16(0x404, 0);
    mem.write_u16(0x502, 0);
    assert_eq!(
        virtqueue::process_available(&mut backend, &mem, rings, 0),
        (1, true)
    );
    assert_eq!(backend.calls, 1);
    assert_eq!(mem.read_u16(0x502), 1);
    let entry = mem.read_guest(0x504, 8).expect("used entry");
    assert_eq!(u32::from_le_bytes(entry[0..4].try_into().unwrap()), 0);
    assert_eq!(u32::from_le_bytes(entry[4..8].try_into().unwrap()), 4);
}

#[test]
fn virtqueue_randomized_rings_do_not_panic() {
    let mem = TestMem::new(0x1000);
    let mut backend = RecordingBackend { calls: 0 };
    let mut rng = Rng::new(0x5651_5f46_555a_5a5f);
    let sizes = [0u16, 1, 2, 3, 4, 16, 32_768, 32_769, u16::MAX];
    let addrs = [
        0u64,
        0x100,
        0x400,
        0x500,
        0x1000,
        u64::MAX - 1,
        u64::MAX,
        1 << 63,
    ];
    for _ in 0..256 {
        let rings = VirtQueueRings {
            queue_index: rng.pick(&[0, 1, 2, u16::MAX]),
            size: rng.pick(&sizes),
            desc: rng.pick(&addrs),
            avail: rng.pick(&addrs),
            used: rng.pick(&addrs),
        };
        let _ = virtqueue::process_available(&mut backend, &mem, rings, rng.next() as u16);
        let size = rng.pick(&sizes);
        let head = rng.next() as u16;
        let desc = rng.pick(&addrs);
        let _ = virtqueue::read_chain_with_size(&mem, desc, size, head);
    }
}

#[test]
fn virtio_iommu_rejects_short_or_overflowing_status_descriptors() {
    let mem = TestMem::new(0x1000);
    let state = Arc::new(rhetsim_kit::iommu::TranslationState::new());
    let mut device =
        VirtioIommu::new(Arc::clone(&state) as Arc<dyn rhetsim_kit::iommu::IommuProgram>);
    let request = VirtioDesc {
        addr: 0x100,
        len: 4,
        flags: 0,
    };
    for write_len in [0u32, 1, 2, 3] {
        let chain = [
            request,
            VirtioDesc {
                addr: 0x200,
                len: write_len,
                flags: 2,
            },
        ];
        assert!(
            device.handle(0, &chain, &mem).is_err(),
            "write_len={write_len} must be rejected"
        );
    }
    let chain = [
        request,
        VirtioDesc {
            addr: u64::MAX - 2,
            len: 8,
            flags: 2,
        },
    ];
    assert!(device.handle(0, &chain, &mem).is_err());

    // Valid status tail still lands at write_addr + write_len - 4.
    let chain = [
        request,
        VirtioDesc {
            addr: 0x200,
            len: 4,
            flags: 2,
        },
    ];
    assert_eq!(device.handle(0, &chain, &mem).unwrap(), Some(4));
    let status = mem.read_guest(0x200, 1).expect("status");
    assert_eq!(status[0], 2, "unsupported request kind status");
}

#[test]
fn virtio_iommu_randomized_chains_do_not_panic() {
    let mem = TestMem::new(0x1000);
    let state = Arc::new(rhetsim_kit::iommu::TranslationState::new());
    let mut device =
        VirtioIommu::new(Arc::clone(&state) as Arc<dyn rhetsim_kit::iommu::IommuProgram>);
    let mut rng = Rng::new(0x494f_4d4d_555f_4655);
    let addrs = [
        0u64,
        0x100,
        0x200,
        0x800,
        0x1000,
        u64::MAX - 2,
        u64::MAX,
        1 << 63,
    ];
    let lens = [0u32, 1, 4, 8, 36, 0x400, u32::MAX];
    for _ in 0..128 {
        let mut chain = Vec::new();
        for _ in 0..((rng.next() % 4) + 1) {
            chain.push(VirtioDesc {
                addr: rng.pick(&addrs),
                len: rng.pick(&lens),
                flags: rng.pick(&[0, 1, 2, 3]),
            });
        }
        let _ = device.handle(rng.pick(&[0, 1, u16::MAX]), &chain, &mem);
    }
}

// ---------------------------------------------------------------------------
// DPU virtio-blk
// ---------------------------------------------------------------------------

#[test]
fn dpu_virtio_blk_rejects_oversized_descriptors() {
    let sram = Arc::new(DpuMemory::local("sram", 0x1000, 4096));
    let mut blk = SramVirtioBlk::new(sram);
    let guest = TestMem::new(0x2000);

    // Read request (device-writable): a 4 GiB descriptor must only set the
    // status error byte, never allocate a matching buffer.
    let chain = [
        VirtioDesc {
            addr: 0,
            len: 16,
            flags: 0,
        },
        VirtioDesc {
            addr: 0x100,
            len: u32::MAX,
            flags: virtqueue::VIRTQ_DESC_F_WRITE,
        },
        VirtioDesc {
            addr: 0x800,
            len: 1,
            flags: virtqueue::VIRTQ_DESC_F_WRITE,
        },
    ];
    blk.handle(0, &chain, &guest).expect("handle read");
    assert_eq!(guest.read_guest(0x800, 1).unwrap()[0], 1);

    // Write request (device-readable): same bound on the source descriptor.
    guest.write_u32(0, 1);
    let chain = [
        VirtioDesc {
            addr: 0,
            len: 16,
            flags: 0,
        },
        VirtioDesc {
            addr: 0x100,
            len: u32::MAX,
            flags: 0,
        },
        VirtioDesc {
            addr: 0x800,
            len: 1,
            flags: virtqueue::VIRTQ_DESC_F_WRITE,
        },
    ];
    blk.handle(0, &chain, &guest).expect("handle write");
    assert_eq!(guest.read_guest(0x800, 1).unwrap()[0], 1);
}

#[test]
fn dpu_virtio_blk_rejects_malformed_header_and_status_descriptors() {
    let sram = Arc::new(DpuMemory::local("sram", 0x1000, 4096));
    let mut blk = SramVirtioBlk::new(sram);
    let guest = TestMem::new(0x2000);
    guest.write_u32(0, 1);

    // A writable header would make status_index == 0 and used to panic on
    // chain[1..0]; it must instead be rejected as a protocol error.
    let chain = [
        VirtioDesc {
            addr: 0,
            len: 16,
            flags: virtqueue::VIRTQ_DESC_F_WRITE,
        },
        VirtioDesc {
            addr: 0x200,
            len: 16,
            flags: 0,
        },
    ];
    assert!(blk.handle(0, &chain, &guest).is_err());

    // Short readable header.
    let chain = [
        VirtioDesc {
            addr: 0,
            len: 8,
            flags: 0,
        },
        VirtioDesc {
            addr: 0x200,
            len: 1,
            flags: virtqueue::VIRTQ_DESC_F_WRITE,
        },
    ];
    assert!(blk.handle(0, &chain, &guest).is_err());

    // No writable status descriptor after the header.
    let chain = [
        VirtioDesc {
            addr: 0,
            len: 16,
            flags: 0,
        },
        VirtioDesc {
            addr: 0x200,
            len: 16,
            flags: 0,
        },
    ];
    assert!(blk.handle(0, &chain, &guest).is_err());

    // Zero-length status descriptor.
    let chain = [
        VirtioDesc {
            addr: 0,
            len: 16,
            flags: 0,
        },
        VirtioDesc {
            addr: 0x200,
            len: 0,
            flags: virtqueue::VIRTQ_DESC_F_WRITE,
        },
    ];
    assert!(blk.handle(0, &chain, &guest).is_err());

    // A well-formed flush still completes with status 0.
    guest.write_u32(0, 4);
    let chain = [
        VirtioDesc {
            addr: 0,
            len: 16,
            flags: 0,
        },
        VirtioDesc {
            addr: 0x200,
            len: 1,
            flags: virtqueue::VIRTQ_DESC_F_WRITE,
        },
    ];
    assert_eq!(blk.handle(0, &chain, &guest).unwrap(), Some(1));
    assert_eq!(guest.read_guest(0x200, 1).unwrap()[0], 0);
}
