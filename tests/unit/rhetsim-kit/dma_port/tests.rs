use rhetsim_core::dma_port::DmaFault;
use rhetsim_core::dma_port::DmaPortLookup;
use rhetsim_core::security::SecurityWorld;
use rhetsim_kit::dma_port::*;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

struct MockLookup(AtomicU64);

impl DmaPortLookup for MockLookup {
    fn dma_read(
        &self,
        port: &str,
        iova: u64,
        len: usize,
        _world: SecurityWorld,
    ) -> Result<(Vec<u8>, u64), DmaFault> {
        self.0.fetch_add(1, Ordering::SeqCst);
        assert_eq!(port, "dev0.dma0");
        Ok((vec![0u8; len], iova))
    }

    fn dma_write(
        &self,
        port: &str,
        iova: u64,
        data: &[u8],
        _world: SecurityWorld,
    ) -> Result<u64, DmaFault> {
        self.0.fetch_add(1, Ordering::SeqCst);
        assert_eq!(port, "dev0.dma0");
        assert_eq!(data.len(), 4);
        Ok(iova)
    }

    fn dma_reset(&self, port: &str) -> Result<(), DmaFault> {
        self.0.fetch_add(1, Ordering::SeqCst);
        assert_eq!(port, "dev0.dma0");
        Ok(())
    }
}

#[test]
fn client_forwards_to_the_lookup() {
    let lookup: Arc<dyn DmaPortLookup> = Arc::new(MockLookup(AtomicU64::new(0)));
    let client = DmaPortClient::new(lookup, "dev0.dma0");
    assert_eq!(client.id(), "dev0.dma0");
    let data = client
        .read_bytes(0x1000, 8, SecurityWorld::Normal)
        .expect("read");
    assert_eq!(data.len(), 8);
    let pa = client
        .write_bytes(0x2000, &[1, 2, 3, 4], SecurityWorld::Normal)
        .expect("write");
    assert_eq!(pa, 0x2000);
    assert_eq!(
        client.read_u32(0x3000, SecurityWorld::Normal).expect("u32"),
        0
    );
    client
        .write_u32(0x4000, 7, SecurityWorld::Normal)
        .expect("u32 write");
    client.reset().expect("reset");
}
