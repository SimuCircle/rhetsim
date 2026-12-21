use rhetsim_core::backend::transaction::*;
use rhetsim_core::bus::mem_bus::MemBus;
use rhetsim_core::error::RhetError;
use rhetsim_core::error::RhetResult;
use rhetsim_core::irq::IrqLine;
use rhetsim_core::irq::IrqSink;
use rhetsim_core::mem::MemAccessSize;
use rhetsim_core::mem::{MemAttrs, MemTarget};
use rhetsim_core::security::SecurityWorld;
use std::sync::atomic::AtomicU32;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::sync::Mutex;

struct TestRam {
    data: Mutex<Vec<u8>>,
}

impl TestRam {
    fn new(size: usize) -> Self {
        Self {
            data: Mutex::new(vec![0; size]),
        }
    }
}

impl MemTarget for TestRam {
    fn target_id(&self) -> u32 {
        1
    }

    fn base(&self) -> u64 {
        0x1000
    }

    fn size(&self) -> u64 {
        self.data.lock().expect("test ram poisoned").len() as u64
    }

    fn read(&self, offset: u64, size: MemAccessSize) -> RhetResult<u64> {
        let data = self.data.lock().expect("test ram poisoned");
        let width = size as usize;
        let start = offset as usize;
        if start + width > data.len() {
            return Err(RhetError::AddressNotMapped(offset));
        }
        let mut value = 0u64;
        for (i, byte) in data[start..start + width].iter().enumerate() {
            value |= (*byte as u64) << (8 * i);
        }
        Ok(value)
    }

    fn write(&self, offset: u64, size: MemAccessSize, val: u64) -> RhetResult<()> {
        let mut data = self.data.lock().expect("test ram poisoned");
        let width = size as usize;
        let start = offset as usize;
        if start + width > data.len() {
            return Err(RhetError::AddressNotMapped(offset));
        }
        for i in 0..width {
            data[start + i] = (val >> (8 * i)) as u8;
        }
        Ok(())
    }
}

fn test_bus() -> Arc<MemBus> {
    let mut bus = MemBus::new("transaction-test");
    bus.map(
        Arc::new(TestRam::new(0x1000)) as Arc<dyn MemTarget>,
        0x1000,
        MemAttrs::rw(),
        None,
    )
    .expect("map test ram");
    Arc::new(bus)
}

#[test]
fn mem_transaction_sync_and_async_match() {
    let engine = MemTransaction::new(test_bus());

    let write = Request::new(RequestOp::MemWrite {
        addr: 0x1000,
        size: MemAccessSize::U32,
        value: 0xDEAD_BEEF,
        initiator: 0,
        world: SecurityWorld::Normal,
    })
    .at(10);
    let sync_write = engine.submit(write).expect("sync write");
    assert!(sync_write.is_ok());
    assert_eq!(sync_write.time_ns, 10);
    assert_eq!(sync_write.work_units, 4);

    let read = Request::new(RequestOp::MemRead {
        addr: 0x1000,
        size: MemAccessSize::U32,
        initiator: 0,
        world: SecurityWorld::Normal,
    })
    .at(20);
    let async_id = engine.submit_async(read).expect("async read");
    let async_read = engine.poll_completion().expect("async completion");
    assert_eq!(async_read.id, async_id);
    assert_eq!(async_read.value, 0xDEAD_BEEF);
    assert_eq!(async_read.time_ns, 20);
    assert_eq!(engine.pending(), 0);

    let sync_read = engine.submit(read).expect("sync read");
    assert_eq!(sync_read.value, async_read.value);
    assert_eq!(sync_read.work_units, async_read.work_units);
    assert_eq!(sync_read.duration_ns, async_read.duration_ns);
}

#[test]
fn mem_transaction_reports_unmapped() {
    let engine = MemTransaction::new(test_bus());
    let completion = engine
        .submit(Request::new(RequestOp::MemRead {
            addr: 0,
            size: MemAccessSize::U32,
            initiator: 0,
            world: SecurityWorld::Normal,
        }))
        .expect("completion");
    assert_eq!(
        completion.status,
        CompletionStatus::Error(TransactionError::Unmapped(0))
    );
    assert_eq!(completion.duration_ns, 0);
}

#[derive(Default)]
struct MockSink {
    raised: AtomicU32,
}

impl IrqSink for MockSink {
    fn raise(&self, irq_num: u32) -> RhetResult<()> {
        self.raised.store(irq_num + 1, Ordering::SeqCst);
        Ok(())
    }

    fn lower(&self, _irq_num: u32) -> RhetResult<()> {
        self.raised.store(0, Ordering::SeqCst);
        Ok(())
    }

    fn irq_count(&self) -> u32 {
        8
    }
}

#[test]
fn irq_transaction_sync_and_async_match() {
    let sink = Arc::new(MockSink::default());
    let engine = IrqTransaction::new(IrqLine::new(sink.clone(), 7));

    let raise = engine
        .submit(Request::new(RequestOp::Irq { level: true }))
        .expect("raise");
    assert!(raise.is_ok());
    assert_eq!(raise.value, 7);
    assert_eq!(raise.work_units, 1);
    assert_eq!(sink.raised.load(Ordering::SeqCst), 8);

    let async_id = engine
        .submit_async(Request::new(RequestOp::Irq { level: false }))
        .expect("async lower");
    let lower = engine.poll_completion().expect("lower completion");
    assert_eq!(lower.id, async_id);
    assert_eq!(lower.value, 7);
    assert_eq!(sink.raised.load(Ordering::SeqCst), 0);
}

#[test]
fn completion_queue_ids_are_monotonic() {
    let queue = CompletionQueue::new();
    assert_eq!(queue.next_id(), 1);
    assert_eq!(queue.next_id(), 2);
    assert_eq!(queue.pending(), 0);
}
