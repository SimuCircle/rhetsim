use rhetsim_core::bus::mem_bus::MemBus;
use rhetsim_core::dma_port::{DmaPortGuestMem, DMA_CHUNK_BYTES, MAX_DMA_BYTES};
use rhetsim_core::error::{RhetError, RhetResult};
use rhetsim_core::host::HostMemory;
use rhetsim_core::mem::GuestMem;
use rhetsim_core::mem::MemAccessSize;
use rhetsim_core::mem::{MemAttrs, MemTarget};
use rhetsim_core::security::SecurityWorld;
use rhetsim_core::unit::RealizeCtx;
use rhetsim_kit::dma::*;
use std::sync::Arc;

struct Ram {
    data: std::sync::RwLock<Vec<u8>>,
}

impl MemTarget for Ram {
    fn target_id(&self) -> u32 {
        1
    }
    fn base(&self) -> u64 {
        0
    }
    fn size(&self) -> u64 {
        self.data.read().expect("ram").len() as u64
    }
    fn read(&self, offset: u64, size: MemAccessSize) -> RhetResult<u64> {
        let data = self.data.read().expect("ram");
        let start = offset as usize;
        let bytes = size as usize;
        let mut value = 0u64;
        for index in 0..bytes {
            value |= u64::from(data[start + index]) << (index * 8);
        }
        Ok(value)
    }
    fn write(&self, offset: u64, size: MemAccessSize, value: u64) -> RhetResult<()> {
        let mut data = self.data.write().expect("ram");
        let start = offset as usize;
        for index in 0..size as usize {
            data[start + index] = (value >> (index * 8)) as u8;
        }
        Ok(())
    }
}

#[test]
fn dma_round_trips_through_the_bus() {
    let mut bus = MemBus::new("dma");
    let ram = Arc::new(Ram {
        data: std::sync::RwLock::new(vec![0u8; 0x100]),
    });
    bus.map(ram, 0x1000, MemAttrs::rw(), None).expect("map");
    let bus = Arc::new(bus);
    let dma = DmaClient::new(Arc::clone(&bus), 5, SecurityWorld::Normal);
    dma.write_bytes(0x1000, &[1, 2, 3, 4]).expect("write");
    assert_eq!(dma.read_bytes(0x1000, 4).expect("read"), vec![1, 2, 3, 4]);
    dma.write_u32(0x1004, 0x1234_5678).expect("u32");
    assert_eq!(dma.read_u32(0x1004).expect("u32 read"), 0x1234_5678);
    assert_eq!(
        bus.read(0x1004, MemAccessSize::U32, 5, SecurityWorld::Normal)
            .expect("bus read"),
        0x1234_5678
    );
}

#[test]
fn from_ctx_requires_a_bus() {
    let mut router = rhetsim_core::bus::irq_bus::IrqRouter::new();
    let registry = rhetsim_core::registry::UnitRegistry::new();
    let ctx = RealizeCtx {
        mem_bus: None,
        hart_id: None,
        initiator_id: 0,
        dma_ports: None,
        translation_domains: None,
        irq_domains: None,
        irq_router: &mut router,
        registry: &registry,
        shared_providers: &[],
        shared_timers: &[],
        world: SecurityWorld::Normal,
    };
    assert!(DmaClient::from_ctx(&ctx, 0).is_none());
}

struct ChunkHostMemory {
    data: std::sync::Mutex<Vec<u8>>,
    read_calls: std::sync::Mutex<Vec<usize>>,
    write_calls: std::sync::Mutex<Vec<usize>>,
}

impl ChunkHostMemory {
    fn new(size: usize) -> Self {
        Self {
            data: std::sync::Mutex::new(vec![0u8; size]),
            read_calls: std::sync::Mutex::new(Vec::new()),
            write_calls: std::sync::Mutex::new(Vec::new()),
        }
    }
}

impl HostMemory for ChunkHostMemory {
    fn base(&self) -> u64 {
        0
    }

    fn size(&self) -> u64 {
        self.data.lock().expect("host mem").len() as u64
    }

    fn read_bytes(&self, offset: u64, out: &mut [u8]) -> RhetResult<()> {
        self.read_calls.lock().expect("calls").push(out.len());
        let data = self.data.lock().expect("host mem");
        let start = offset as usize;
        out.copy_from_slice(&data[start..start + out.len()]);
        Ok(())
    }

    fn write_bytes(&self, offset: u64, data: &[u8]) -> RhetResult<()> {
        self.write_calls.lock().expect("calls").push(data.len());
        let mut memory = self.data.lock().expect("host mem");
        let start = offset as usize;
        memory[start..start + data.len()].copy_from_slice(data);
        Ok(())
    }

    fn host_info(&self) -> (*mut u8, u64, u64) {
        (std::ptr::null_mut(), 0, self.size())
    }

    fn enable_mttcg_raw(&self) -> Option<rhetsim_core::mem::DirectMemory> {
        None
    }
}

#[test]
fn host_backing_rejects_oversized_and_chunks_bounded_accesses() {
    let backing = Arc::new(ChunkHostMemory::new(2 * DMA_CHUNK_BYTES));
    let memory = DmaPortGuestMem::from_host_memory(Arc::clone(&backing) as Arc<dyn HostMemory>);

    let oversized = MAX_DMA_BYTES + 1;
    assert!(matches!(
        memory.read_guest(0, oversized),
        Err(RhetError::InvalidConfig(_))
    ));
    assert!(backing.read_calls.lock().expect("calls").is_empty());

    let oversized_payload = vec![0u8; oversized];
    assert!(matches!(
        memory.write_guest(0, &oversized_payload),
        Err(RhetError::InvalidConfig(_))
    ));
    assert!(backing.write_calls.lock().expect("calls").is_empty());

    let len = DMA_CHUNK_BYTES + 123;
    let payload: Vec<u8> = (0..len).map(|index| (index % 251) as u8).collect();
    memory.write_guest(0, &payload).expect("chunked host write");
    let read = memory.read_guest(0, len).expect("chunked host read");
    assert_eq!(read, payload);
    let write_calls = backing.write_calls.lock().expect("calls").clone();
    assert_eq!(write_calls, vec![DMA_CHUNK_BYTES, len - DMA_CHUNK_BYTES]);
    let read_calls = backing.read_calls.lock().expect("calls").clone();
    assert_eq!(read_calls, vec![DMA_CHUNK_BYTES, len - DMA_CHUNK_BYTES]);
}
