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

#[test]
fn dma_rejects_transfers_above_cap() {
    let bus = make_bus_with_dram(0, 0x1000);
    let dma = DmaEngine::new("dma0", 0xF000_0000, bus);
    let completion = dma
        .submit(Request::new(RequestOp::DmaCopy {
            src: 0,
            dst: 8,
            len: MAX_DMA_BYTES + 1,
        }))
        .expect("submit");
    assert!(!completion.is_ok());

    dma.write(0x00, MemAccessSize::U64, 0).unwrap();
    dma.write(0x08, MemAccessSize::U64, 8).unwrap();
    dma.write(0x10, MemAccessSize::U32, u64::from(u32::MAX))
        .unwrap();
    dma.write(0x14, MemAccessSize::U32, 1).unwrap();
    assert!(dma.is_done());
    assert_ne!(dma.read(0x18, MemAccessSize::U32).unwrap() & 2, 0);
}

#[test]
fn dma_uses_configured_initiator_for_visibility() {
    let dram = Arc::new(rhetsim_mem_dram::Dram::with_base("dram", 0x1000, 0));
    let mut bus = MemBus::new("dma-visibility");
    bus.map(dram as Arc<dyn MemTarget>, 0, MemAttrs::rw(), Some(vec![7]))
        .unwrap();
    let bus = Arc::new(bus);
    bus.write(0, MemAccessSize::U8, 0x5A, 7, SecurityWorld::Normal)
        .unwrap();

    let mut dma = DmaEngine::new("dma0", 0xF000_0000, Arc::clone(&bus));
    let denied = dma
        .submit(Request::new(RequestOp::DmaCopy {
            src: 0,
            dst: 0x100,
            len: 1,
        }))
        .expect("submit");
    assert!(
        !denied.is_ok(),
        "initiator 0 must not see a visible_to[7] mapping"
    );

    dma.set_initiator(7);
    let allowed = dma
        .submit(Request::new(RequestOp::DmaCopy {
            src: 0,
            dst: 0x100,
            len: 1,
        }))
        .expect("submit");
    assert!(allowed.is_ok());
    assert_eq!(
        bus.read(0x100, MemAccessSize::U8, 7, SecurityWorld::Normal)
            .unwrap(),
        0x5A
    );
}

#[test]
fn dma_routes_through_attached_dma_port() {
    use rhetsim_kit::rhetsim_core::dma_port::{DmaFault, DmaPortLookup};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    struct TestPort {
        data: Mutex<Vec<u8>>,
        reads: AtomicUsize,
        writes: AtomicUsize,
    }

    impl DmaPortLookup for TestPort {
        fn dma_read(
            &self,
            port: &str,
            iova: u64,
            len: usize,
            _world: SecurityWorld,
        ) -> Result<(Vec<u8>, u64), DmaFault> {
            assert_eq!(port, "dma0.port");
            let data = self.data.lock().unwrap();
            let start = usize::try_from(iova).map_err(|_| DmaFault::Translation(iova))?;
            let end = start.checked_add(len).ok_or(DmaFault::Permission)?;
            let slice = data.get(start..end).ok_or(DmaFault::Permission)?;
            self.reads.fetch_add(1, Ordering::SeqCst);
            Ok((slice.to_vec(), iova))
        }

        fn dma_write(
            &self,
            port: &str,
            iova: u64,
            data: &[u8],
            _world: SecurityWorld,
        ) -> Result<u64, DmaFault> {
            assert_eq!(port, "dma0.port");
            let mut memory = self.data.lock().unwrap();
            let start = usize::try_from(iova).map_err(|_| DmaFault::Translation(iova))?;
            let end = start.checked_add(data.len()).ok_or(DmaFault::Permission)?;
            let slice = memory.get_mut(start..end).ok_or(DmaFault::Permission)?;
            slice.copy_from_slice(data);
            self.writes.fetch_add(1, Ordering::SeqCst);
            Ok(iova)
        }

        fn dma_reset(&self, _port: &str) -> Result<(), DmaFault> {
            Ok(())
        }
    }

    let port = Arc::new(TestPort {
        data: Mutex::new(vec![0u8; 0x2000]),
        reads: AtomicUsize::new(0),
        writes: AtomicUsize::new(0),
    });
    port.data.lock().unwrap()[..4].copy_from_slice(&[0x11, 0x22, 0x33, 0x44]);

    let bus = make_bus_with_dram(0, 0x1000);
    let mut dma = DmaEngine::new("dma0", 0xF000_0000, bus);
    dma.attach_dma_port(port.clone(), "dma0.port", SecurityWorld::Normal);
    dma.write(0x00, MemAccessSize::U64, 0).unwrap();
    dma.write(0x08, MemAccessSize::U64, 0x100).unwrap();
    dma.write(0x10, MemAccessSize::U32, 4).unwrap();
    dma.write(0x14, MemAccessSize::U32, 1).unwrap();
    assert_eq!(dma.read(0x18, MemAccessSize::U32).unwrap(), 1);
    assert_eq!(
        &port.data.lock().unwrap()[0x100..0x104],
        &[0x11, 0x22, 0x33, 0x44]
    );
    assert!(port.reads.load(Ordering::SeqCst) > 0);
    assert!(port.writes.load(Ordering::SeqCst) > 0);

    dma.write(0x00, MemAccessSize::U64, 0x2000).unwrap();
    dma.write(0x08, MemAccessSize::U64, 0x100).unwrap();
    dma.write(0x10, MemAccessSize::U32, 1).unwrap();
    dma.write(0x14, MemAccessSize::U32, 1).unwrap();
    assert_ne!(dma.read(0x18, MemAccessSize::U32).unwrap() & 2, 0);
}
