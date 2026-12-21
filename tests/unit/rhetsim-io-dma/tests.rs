use rhetsim_io_dma::*;
use rhetsim_kit::backend::transaction::Request;
use rhetsim_kit::backend::transaction::RequestOp;
use rhetsim_kit::backend::TransactionEngine;
use rhetsim_kit::bus::mem_bus::MemBus;
use rhetsim_kit::error::RhetResult;
use rhetsim_kit::mem::MemAccessSize;
use rhetsim_kit::mem::MemAttrs;
use rhetsim_kit::prelude::MemTarget;
use rhetsim_kit::rhetsim_core::irq::IrqLine;
use rhetsim_kit::security::SecurityWorld;
use std::sync::Arc;

fn make_bus_with_dram(base: u64, size: usize) -> Arc<MemBus> {
    let dram = Arc::new(rhetsim_mem_dram::Dram::with_base("dram", size, base));
    let mut bus = MemBus::new("test-bus");
    bus.map(dram as Arc<dyn MemTarget>, base, MemAttrs::rw(), None)
        .unwrap();
    Arc::new(bus)
}

#[test]
fn test_register_readback() {
    let bus = make_bus_with_dram(0x1000_0000, 4096);
    let dma = DmaEngine::new("dma0", 0x0, bus);

    dma.write(0x00, MemAccessSize::U64, 0xDEAD_BEEF).unwrap();
    dma.write(0x08, MemAccessSize::U64, 0xCAFE_BABE).unwrap();
    dma.write(0x10, MemAccessSize::U32, 256).unwrap();
    dma.write(0x1C, MemAccessSize::U32, 1).unwrap();

    assert_eq!(dma.read(0x00, MemAccessSize::U64).unwrap(), 0xDEAD_BEEF);
    assert_eq!(dma.read(0x08, MemAccessSize::U64).unwrap(), 0xCAFE_BABE);
    assert_eq!(dma.read(0x10, MemAccessSize::U32).unwrap(), 256);
    assert_eq!(dma.read(0x1C, MemAccessSize::U32).unwrap(), 1);
}

#[test]
fn test_dma_transfer() {
    let dram_base: u64 = 0;
    let bus = make_bus_with_dram(dram_base, 0x1000);

    // Write source data at offset 0x000
    let src_data: Vec<u64> = vec![0x1111, 0x2222, 0x3333, 0x4444];
    for (i, &val) in src_data.iter().enumerate() {
        bus.write(
            dram_base + (i * 8) as u64,
            MemAccessSize::U64,
            val,
            0,
            SecurityWorld::Normal,
        )
        .unwrap();
    }

    let dma = DmaEngine::new("dma0", 0xF000_0000, bus.clone());

    // Configure: copy 32 bytes from 0x000 to 0x100
    dma.write(0x00, MemAccessSize::U64, dram_base).unwrap();
    dma.write(0x08, MemAccessSize::U64, dram_base + 0x100)
        .unwrap();
    dma.write(0x10, MemAccessSize::U32, 32).unwrap();

    // Trigger
    dma.write(0x14, MemAccessSize::U32, 1).unwrap();

    // Verify done
    assert!(dma.is_done());
    assert_eq!(dma.read(0x18, MemAccessSize::U32).unwrap(), 1); // done=1, error=0

    // Verify destination data
    for (i, &expected) in src_data.iter().enumerate() {
        let val = bus
            .read(
                dram_base + 0x100 + (i * 8) as u64,
                MemAccessSize::U64,
                0,
                SecurityWorld::Normal,
            )
            .unwrap();
        assert_eq!(val, expected, "mismatch at word {}", i);
    }
}

#[test]
fn test_dma_transfer_non_aligned() {
    let dram_base: u64 = 0;
    let bus = make_bus_with_dram(dram_base, 0x1000);

    // Write 5 bytes of source data
    for i in 0u64..5 {
        bus.write(
            dram_base + i,
            MemAccessSize::U8,
            0x10 + i,
            0,
            SecurityWorld::Normal,
        )
        .unwrap();
    }

    let dma = DmaEngine::new("dma0", 0xF000_0000, bus.clone());
    dma.write(0x00, MemAccessSize::U64, dram_base).unwrap();
    dma.write(0x08, MemAccessSize::U64, dram_base + 0x200)
        .unwrap();
    dma.write(0x10, MemAccessSize::U32, 5).unwrap();
    dma.write(0x14, MemAccessSize::U32, 1).unwrap();

    assert!(dma.is_done());
    for i in 0u64..5 {
        let val = bus
            .read(
                dram_base + 0x200 + i,
                MemAccessSize::U8,
                0,
                SecurityWorld::Normal,
            )
            .unwrap();
        assert_eq!(val, 0x10 + i, "byte {} mismatch", i);
    }
}

#[test]
fn test_transaction_sync_and_async_match() {
    let bus = make_bus_with_dram(0, 0x1000);
    for i in 0u64..5 {
        bus.write(i, MemAccessSize::U8, 0x40 + i, 0, SecurityWorld::Normal)
            .unwrap();
    }

    let dma = DmaEngine::new("dma0", 0xF000_0000, bus.clone());

    let sync = dma
        .submit(
            Request::new(RequestOp::DmaCopy {
                src: 0,
                dst: 0x200,
                len: 5,
            })
            .at(100),
        )
        .expect("sync dma");
    assert!(sync.is_ok());
    assert_eq!(sync.work_units, 5);
    assert_eq!(sync.duration_ns, 5);
    assert_eq!(sync.time_ns, 105);

    let async_id = dma
        .submit_async(
            Request::new(RequestOp::DmaCopy {
                src: 0,
                dst: 0x300,
                len: 5,
            })
            .at(200),
        )
        .expect("async dma");
    let async_completion = dma.poll_completion().expect("dma completion");
    assert_eq!(async_completion.id, async_id);
    assert_eq!(async_completion.work_units, sync.work_units);
    assert_eq!(async_completion.duration_ns, sync.duration_ns);
    assert_eq!(async_completion.time_ns, 205);

    for i in 0u64..5 {
        assert_eq!(
            bus.read(0x200 + i, MemAccessSize::U8, 0, SecurityWorld::Normal)
                .unwrap(),
            0x40 + i
        );
        assert_eq!(
            bus.read(0x300 + i, MemAccessSize::U8, 0, SecurityWorld::Normal)
                .unwrap(),
            0x40 + i
        );
    }
}

#[test]
fn test_irq_observes_completed_dma_write() {
    use std::sync::atomic::{AtomicU64, Ordering};

    struct VisibilitySink {
        bus: Arc<MemBus>,
        observed: AtomicU64,
    }

    impl rhetsim_kit::rhetsim_core::irq::IrqSink for VisibilitySink {
        fn raise(&self, _irq_num: u32) -> RhetResult<()> {
            self.observed.store(
                self.bus
                    .read(0x100, MemAccessSize::U8, 0, SecurityWorld::Normal)
                    .unwrap(),
                Ordering::SeqCst,
            );
            Ok(())
        }

        fn lower(&self, _irq_num: u32) -> RhetResult<()> {
            Ok(())
        }

        fn irq_count(&self) -> u32 {
            1
        }
    }

    let bus = make_bus_with_dram(0, 0x1000);
    bus.write(0, MemAccessSize::U8, 0x5A, 0, SecurityWorld::Normal)
        .unwrap();
    let sink = Arc::new(VisibilitySink {
        bus: Arc::clone(&bus),
        observed: AtomicU64::new(0),
    });

    let mut dma = DmaEngine::new("dma0", 0xF000_0000, bus);
    dma.attach_irq(IrqLine::new(sink.clone(), 3));
    dma.write(0x1C, MemAccessSize::U32, 1).unwrap();
    dma.write(0x00, MemAccessSize::U64, 0).unwrap();
    dma.write(0x08, MemAccessSize::U64, 0x100).unwrap();
    dma.write(0x10, MemAccessSize::U32, 1).unwrap();
    dma.write(0x14, MemAccessSize::U32, 1).unwrap();

    assert_eq!(sink.observed.load(Ordering::SeqCst), 0x5A);
}

#[test]
fn test_irq_on_completion() {
    use std::sync::atomic::{AtomicU32, Ordering};

    struct MockSink {
        raised: AtomicU32,
    }
    impl rhetsim_kit::rhetsim_core::irq::IrqSink for MockSink {
        fn raise(&self, irq_num: u32) -> RhetResult<()> {
            self.raised.store(irq_num + 1, Ordering::SeqCst);
            Ok(())
        }
        fn lower(&self, _: u32) -> RhetResult<()> {
            Ok(())
        }
        fn irq_count(&self) -> u32 {
            1
        }
    }

    let bus = make_bus_with_dram(0, 0x1000);
    let sink = Arc::new(MockSink {
        raised: AtomicU32::new(0),
    });
    let line = IrqLine::new(sink.clone(), 7);

    let mut dma = DmaEngine::new("dma0", 0xF000_0000, bus.clone());
    dma.attach_irq(line);

    // Write a byte of source data
    bus.write(0, MemAccessSize::U8, 0xAB, 0, SecurityWorld::Normal)
        .unwrap();

    // Enable IRQ, configure 1-byte transfer, trigger
    dma.write(0x1C, MemAccessSize::U32, 1).unwrap();
    dma.write(0x00, MemAccessSize::U64, 0).unwrap();
    dma.write(0x08, MemAccessSize::U64, 0x100).unwrap();
    dma.write(0x10, MemAccessSize::U32, 1).unwrap();
    dma.write(0x14, MemAccessSize::U32, 1).unwrap();

    assert!(dma.is_done());
    // IRQ 7 was raised → stored as 7+1=8
    assert_eq!(sink.raised.load(Ordering::SeqCst), 8);
}
