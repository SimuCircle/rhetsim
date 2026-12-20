//! Split virtqueue engine shared by the virtio-pci and virtio-mmio transports.
//!
//! Both transports use the same descriptor/avail/used ring layout; the queue
//! state lives in the transport (MMIO registers or PCI common config) and the
//! engine in [`process_available`] walks the available ring, invokes the device
//! backend and publishes completions through the used ring.

use crate::pci::{VirtioBackend, VirtioDesc};
use rhetsim_kit::error::{OmniError, OmniResult};
use rhetsim_kit::mem::GuestMem;
use std::sync::atomic::{fence, Ordering};

pub const VIRTQ_DESC_F_NEXT: u16 = 1;
/// Maximum queue size accepted by the split-virtqueue engine.
pub const VIRTQUEUE_MAX_SIZE: u16 = 32_768;
/// Maximum number of descriptors walked in one chain.
pub const VIRTQUEUE_MAX_CHAIN: usize = 64;

fn invalid(message: impl Into<String>) -> OmniError {
    OmniError::InvalidConfig(message.into())
}

fn valid_queue_size(size: u16) -> bool {
    size != 0 && size.is_power_of_two() && size <= VIRTQUEUE_MAX_SIZE
}

/// Read a 16-bit little-endian value from guest memory.
pub fn read_u16(mem: &dyn GuestMem, addr: u64) -> OmniResult<u16> {
    let bytes = mem.read_guest(addr, 2)?;
    Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
}

/// Walk one descriptor chain starting at `head`, bounded by the maximum queue
/// size.
pub fn read_chain(mem: &dyn GuestMem, desc: u64, head: u16) -> OmniResult<Vec<VirtioDesc>> {
    read_chain_with_size(mem, desc, VIRTQUEUE_MAX_SIZE, head)
}

/// Walk one descriptor chain starting at `head` in a queue of `size`
/// descriptors, rejecting out-of-range indices and overflowing table
/// addresses.
pub fn read_chain_with_size(
    mem: &dyn GuestMem,
    desc: u64,
    size: u16,
    head: u16,
) -> OmniResult<Vec<VirtioDesc>> {
    if !valid_queue_size(size) {
        return Err(invalid(format!("invalid virtio queue size {size}")));
    }
    if head >= size {
        return Err(invalid(format!(
            "virtio descriptor head {head} outside queue size {size}"
        )));
    }
    let mut chain = Vec::new();
    let mut index = head;
    let limit = usize::from(size).min(VIRTQUEUE_MAX_CHAIN);
    for _ in 0..limit {
        let table_entry = desc
            .checked_add(u64::from(index) * 16)
            .ok_or_else(|| invalid("virtio descriptor table address overflow"))?;
        let bytes = mem.read_guest(table_entry, 16)?;
        let descriptor = VirtioDesc {
            addr: u64::from_le_bytes(bytes[0..8].try_into().unwrap()),
            len: u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
            flags: u16::from_le_bytes(bytes[12..14].try_into().unwrap()),
        };
        let next = u16::from_le_bytes(bytes[14..16].try_into().unwrap());
        chain.push(descriptor);
        if descriptor.flags & VIRTQ_DESC_F_NEXT == 0 {
            return Ok(chain);
        }
        if next >= size {
            return Err(invalid(format!(
                "virtio descriptor next index {next} outside queue size {size}"
            )));
        }
        index = next;
    }
    Err(invalid("virtio descriptor chain too long"))
}

/// Split-virtqueue ring geometry and guest addresses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VirtQueueRings {
    pub queue_index: u16,
    pub size: u16,
    pub desc: u64,
    pub avail: u64,
    pub used: u64,
}

/// Drain the available ring of one queue.
///
/// Returns the updated `last_avail` index and whether any descriptor chain was
/// completed. Guest-memory or backend errors stop the walk; the transport can
/// retry on the next notification.
pub fn process_available(
    backend: &mut dyn VirtioBackend,
    mem: &dyn GuestMem,
    rings: VirtQueueRings,
    mut last_avail: u16,
) -> (u16, bool) {
    let VirtQueueRings {
        queue_index,
        size,
        desc,
        avail,
        used,
    } = rings;
    if !valid_queue_size(size) || desc == 0 || avail == 0 || used == 0 {
        return (last_avail, false);
    }
    let Some(avail_idx_addr) = avail.checked_add(2) else {
        return (last_avail, false);
    };
    let Some(used_idx_addr) = used.checked_add(2) else {
        return (last_avail, false);
    };
    let Some(avail_ring) = avail.checked_add(4) else {
        return (last_avail, false);
    };
    let Some(used_ring) = used.checked_add(4) else {
        return (last_avail, false);
    };
    let avail_idx = match read_u16(mem, avail_idx_addr) {
        Ok(value) => value,
        Err(_) => return (last_avail, false),
    };
    let mut processed = false;
    for _ in 0..size {
        if last_avail == avail_idx {
            break;
        }
        let Some(slot) = u64::from(last_avail % size)
            .checked_mul(2)
            .and_then(|offset| avail_ring.checked_add(offset))
        else {
            break;
        };
        let head = match read_u16(mem, slot) {
            Ok(value) => value,
            Err(_) => break,
        };
        let chain = match read_chain_with_size(mem, desc, size, head) {
            Ok(chain) => chain,
            Err(_) => break,
        };
        let used_len = match backend.handle(queue_index, &chain, mem) {
            Ok(Some(len)) => len,
            Ok(None) => break,
            Err(_) => break,
        };
        let used_idx = match read_u16(mem, used_idx_addr) {
            Ok(value) => value,
            Err(_) => break,
        };
        let Some(entry_slot) = u64::from(used_idx % size)
            .checked_mul(8)
            .and_then(|offset| used_ring.checked_add(offset))
        else {
            break;
        };
        let mut entry = [0u8; 8];
        entry[0..4].copy_from_slice(&u32::from(head).to_le_bytes());
        entry[4..8].copy_from_slice(&used_len.to_le_bytes());
        let _ = mem.write_guest(entry_slot, &entry);
        let _ = mem.write_guest(used_idx_addr, &used_idx.wrapping_add(1).to_le_bytes());
        fence(Ordering::SeqCst);
        last_avail = last_avail.wrapping_add(1);
        processed = true;
    }
    (last_avail, processed)
}
