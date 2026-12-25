//! Split virtqueue engine shared by the virtio-pci and virtio-mmio transports.
//!
//! Both transports use the same descriptor/avail/used ring layout; the queue
//! state lives in the transport (MMIO registers or PCI common config) and the
//! engine in [`process_available`] walks the available ring, invokes the device
//! backend and publishes completions through the used ring.

use crate::pci::{VirtioBackend, VirtioDesc};
use rhetsim_kit::error::{RhetError, RhetResult};
use rhetsim_kit::mem::GuestMem;
use std::sync::atomic::{fence, Ordering};

pub const VIRTQ_DESC_F_NEXT: u16 = 1;
pub const VIRTQ_DESC_F_WRITE: u16 = 2;
pub const VIRTQ_DESC_F_INDIRECT: u16 = 4;
/// Maximum queue size accepted by the split-virtqueue engine.
pub const VIRTQUEUE_MAX_SIZE: u16 = 32_768;
/// Maximum number of descriptors walked in one chain.
pub const VIRTQUEUE_MAX_CHAIN: usize = 64;

fn invalid(message: impl Into<String>) -> RhetError {
    RhetError::InvalidConfig(message.into())
}

pub fn valid_queue_size(size: u16) -> bool {
    size != 0 && size.is_power_of_two() && size <= VIRTQUEUE_MAX_SIZE
}

/// Read a 16-bit little-endian value from guest memory.
pub fn read_u16(mem: &dyn GuestMem, addr: u64) -> RhetResult<u16> {
    let bytes = mem.read_guest(addr, 2)?;
    Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
}

/// Walk one descriptor chain starting at `head`, bounded by the maximum queue
/// size.
pub fn read_chain(mem: &dyn GuestMem, desc: u64, head: u16) -> RhetResult<Vec<VirtioDesc>> {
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
) -> RhetResult<Vec<VirtioDesc>> {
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
        if descriptor.flags & VIRTQ_DESC_F_INDIRECT != 0 {
            return Err(invalid("virtio indirect descriptors are not supported"));
        }
        if descriptor
            .addr
            .checked_add(u64::from(descriptor.len))
            .is_none()
        {
            return Err(invalid("virtio descriptor address overflows u64"));
        }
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

struct RingAddresses {
    avail_idx: u64,
    avail_ring: u64,
    used_idx: u64,
    used_ring: u64,
}

fn ring_addresses(rings: &VirtQueueRings) -> Option<RingAddresses> {
    let VirtQueueRings {
        size,
        desc,
        avail,
        used,
        ..
    } = *rings;
    if !valid_queue_size(size) || desc == 0 || avail == 0 || used == 0 {
        return None;
    }
    // Split-virtqueue ring alignment and address-range checks.
    if desc % 16 != 0 || avail % 2 != 0 || used % 4 != 0 {
        return None;
    }
    let desc_bytes = u64::from(size).checked_mul(16)?;
    let avail_bytes = u64::from(size).checked_mul(2)?.checked_add(4)?;
    let used_bytes = u64::from(size).checked_mul(8)?.checked_add(4)?;
    desc.checked_add(desc_bytes)?;
    avail.checked_add(avail_bytes)?;
    used.checked_add(used_bytes)?;
    Some(RingAddresses {
        avail_idx: avail.checked_add(2)?,
        avail_ring: avail.checked_add(4)?,
        used_idx: used.checked_add(2)?,
        used_ring: used.checked_add(4)?,
    })
}

/// Write a generic device error status into the last device-writable
/// descriptor of `chain`, returning the used length to publish.
fn complete_chain_error(mem: &dyn GuestMem, chain: &[VirtioDesc]) -> u32 {
    let Some(desc) = chain
        .iter()
        .rev()
        .find(|desc| desc.flags & VIRTQ_DESC_F_WRITE != 0 && desc.len > 0)
    else {
        return 0;
    };
    let status_offset = if desc.len >= 4 {
        u64::from(desc.len - 4)
    } else {
        0
    };
    let Some(addr) = desc.addr.checked_add(status_offset) else {
        return 0;
    };
    if mem.write_guest(addr, &[1u8]).is_ok() {
        1
    } else {
        0
    }
}

/// Publish one used-ring entry before advancing `used.idx`.
///
/// Returns false if guest-memory access fails; callers must not advance
/// `last_avail` in that case.
fn publish_used(
    mem: &dyn GuestMem,
    used_idx_addr: u64,
    used_ring: u64,
    size: u16,
    head: u16,
    used_len: u32,
) -> bool {
    let Ok(used_idx) = read_u16(mem, used_idx_addr) else {
        return false;
    };
    let Some(entry_slot) = u64::from(used_idx % size)
        .checked_mul(8)
        .and_then(|offset| used_ring.checked_add(offset))
    else {
        return false;
    };
    let mut entry = [0u8; 8];
    entry[0..4].copy_from_slice(&u32::from(head).to_le_bytes());
    entry[4..8].copy_from_slice(&used_len.to_le_bytes());
    if mem.write_guest(entry_slot, &entry).is_err() {
        return false;
    }
    // Publish the entry before the index update.
    fence(Ordering::Release);
    if mem
        .write_guest(used_idx_addr, &used_idx.wrapping_add(1).to_le_bytes())
        .is_err()
    {
        return false;
    }
    fence(Ordering::SeqCst);
    true
}

/// Drain the available ring of one queue.
///
/// Returns the updated `last_avail` index and whether any descriptor chain was
/// completed. Malformed descriptor chains and backend errors complete the
/// chain (with an error status where possible) and advance the ring so the
/// queue never wedges; fatal ring-setup/guest-memory errors leave progress
/// unchanged so the transport can retry.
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
        ..
    } = rings;
    let Some(addresses) = ring_addresses(&rings) else {
        return (last_avail, false);
    };
    backend.begin_notify();
    let avail_idx = match read_u16(mem, addresses.avail_idx) {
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
            .and_then(|offset| addresses.avail_ring.checked_add(offset))
        else {
            break;
        };
        let head = match read_u16(mem, slot) {
            Ok(value) => value,
            Err(_) => break,
        };
        let used_len = match read_chain_with_size(mem, desc, size, head) {
            Ok(chain) => match backend.handle(queue_index, &chain, mem) {
                Ok(Some(len)) => len,
                Ok(None) => break,
                Err(_) => complete_chain_error(mem, &chain),
            },
            Err(_) => 0,
        };
        if !publish_used(
            mem,
            addresses.used_idx,
            addresses.used_ring,
            size,
            head,
            used_len,
        ) {
            break;
        }
        last_avail = last_avail.wrapping_add(1);
        processed = true;
    }
    (last_avail, processed)
}
