use rhetsim_core::error::RhetResult;
use rhetsim_core::irq::IrqSink;
use rhetsim_core::irq::MsiDesc;
use rhetsim_core::irq::MsiSender;
use rhetsim_pci::*;

#[derive(Default)]
struct SinkLog {
    raises: std::sync::Mutex<Vec<u32>>,
    pulses: std::sync::Mutex<Vec<u32>>,
}

impl IrqSink for SinkLog {
    fn raise(&self, irq_num: u32) -> RhetResult<()> {
        self.raises.lock().unwrap().push(irq_num);
        Ok(())
    }
    fn lower(&self, _irq_num: u32) -> RhetResult<()> {
        Ok(())
    }
    fn pulse(&self, irq_num: u32) -> RhetResult<()> {
        self.pulses.lock().unwrap().push(irq_num);
        Ok(())
    }
    fn irq_count(&self) -> u32 {
        64
    }
}

#[test]
fn irq_sink_msi_sender_delivers_msix_vectors() {
    let sink = std::sync::Arc::new(SinkLog::default());
    let sender = IrqSinkMsiSender::new(sink.clone() as std::sync::Arc<dyn IrqSink>, None);
    sender
        .send_msi(&MsiDesc {
            addr: 0xFEE0_0000,
            data: 0x33,
            vector: 3,
        })
        .expect("send");
    assert_eq!(&*sink.pulses.lock().unwrap(), &[0x33]);
    assert!(sink.raises.lock().unwrap().is_empty());
    // A pinned line requires the MSI data word to name that same line.
    let pinned = IrqSinkMsiSender::new(sink.clone() as std::sync::Arc<dyn IrqSink>, Some(42));
    pinned
        .send_msi(&MsiDesc {
            addr: 0xFEE0_0000,
            data: 42,
            vector: 3,
        })
        .expect("send");
    assert_eq!(&*sink.pulses.lock().unwrap(), &[0x33, 42]);
    assert!(pinned
        .send_msi(&MsiDesc {
            addr: 0xFEE0_0000,
            data: 0x40,
            vector: 3,
        })
        .is_err());
    // The generic MSI address window is enforced.
    assert!(sender
        .send_msi(&MsiDesc {
            addr: 0x1000,
            data: 0x33,
            vector: 3,
        })
        .is_err());
    assert!(sender
        .send_msi(&MsiDesc {
            addr: 0xFEE0_0000,
            data: 0,
            vector: 3,
        })
        .is_err());
    assert!(sink.raises.lock().unwrap().is_empty());

    // Legacy INTx lines remain level-driven raise/lower operations.
    let intx = IrqSinkMsiSender::new(sink.clone() as std::sync::Arc<dyn IrqSink>, None);
    intx.set_irq_line(9, true).expect("raise");
    intx.set_irq_line(9, false).expect("lower");
    assert_eq!(&*sink.raises.lock().unwrap(), &[9]);
}

#[test]
fn bar_sizing_and_assignment() {
    let mut config = PciConfig::new(0x1af4, 0x1042, 1, 0x010000, 0x4000);
    assert_eq!(config.read(0x10, 4), 0);
    config.write(0x10, 4, 0xffff_ffff);
    assert_eq!(config.read(0x10, 4), 0xffff_c000);
    config.write(0x10, 4, 0x8000_1234);
    assert_eq!(config.bar0_base(), 0x8000_0000);
}

#[test]
fn function_level_reset_latches_and_self_clears() {
    let mut config = PciConfig::new(0x1af4, 0x1042, 1, 0x010000, 0x4000);
    let data = config.data_mut();
    data[0x34] = 0x50;
    data[0x50] = 0x10;
    data[0x52] = 0x02;
    config.enable_flr(0x50).expect("enable FLR");
    assert_ne!(config.read(0x54, 4) & (1 << 28), 0, "FLR capability");

    config.write(0x04, 2, 0x2); // memory enable
    config.write(0x58, 2, 0x8000); // Device Control FLR bit
    assert!(config.flr_pending());
    assert_eq!(config.read(0x58, 2) & 0x8000, 0, "FLR bit self-clears");
    assert_eq!(config.read(0x04, 2) & 0x2, 0, "command register resets");

    assert!(config.take_flr());
    assert!(!config.flr_pending());
    config.write(0x58, 2, 0x0000);
    assert!(!config.flr_pending(), "plain writes do not latch");
}

#[test]
fn config_round_trip() {
    let config = PciConfig::new(0x1af4, 0x1042, 1, 0x010000, 0x4000);
    assert_eq!(config.read(0x00, 2), 0x1af4);
    assert_eq!(config.read(0x02, 2), 0x1042);
    assert_eq!(config.read(0x0b, 1), 0x01); // mass storage base class
    assert_eq!(config.read(0x09, 1), 0x00);
}

#[test]
fn bar64_sizing_and_assignment() {
    let mut config = PciConfig::new_64(0x1af4, 0x1042, 1, 0x010000, 0x4000);
    config.write(0x10, 4, 0xffff_ffff);
    assert_eq!(config.read(0x10, 4), 0xffff_c00c);
    config.write(0x14, 4, 0xffff_ffff);
    assert_eq!(config.read(0x14, 4), 0);
    config.write(0x10, 4, 0x8000_0000);
    config.write(0x14, 4, 0x0000_0001);
    assert_eq!(config.bar0_base(), 0x1_8000_0000);
    assert_eq!(config.read(0x10, 4) & 0xf, 0xc);
}

#[test]
fn ecam_config_access() {
    let mut host = PciHost::new();
    let mut id = [0u8; 4];
    assert!(host.ecam_read(ECAM_BASE, &mut id));
    assert_eq!(u32::from_le_bytes(id) & 0xffff, 0x8086);
    assert!(host.ecam_write(ECAM_BASE + 4, &[0x02, 0x00]));
    let mut command = [0u8; 2];
    assert!(host.ecam_read(ECAM_BASE + 4, &mut command));
    assert_eq!(command, [0x02, 0x00]);
    let mut outside = [0u8; 4];
    assert!(!host.ecam_read(ECAM_BASE + ECAM_SIZE, &mut outside));
}

struct TestEndpoint {
    bdf: (u8, u8, u8),
    config: PciConfig,
    value: u32,
    bar0_size: u32,
}

impl TestEndpoint {
    fn new(bdf: (u8, u8, u8)) -> Self {
        Self {
            bdf,
            config: PciConfig::new(0x1234, 0x5678, 0, 0x020000, 0x1000),
            value: 0,
            bar0_size: 0x1000,
        }
    }

    fn new_64(bdf: (u8, u8, u8)) -> Self {
        Self {
            bdf,
            config: PciConfig::new_64(0x1234, 0x5678, 0, 0x020000, 0x4000),
            value: 0,
            bar0_size: 0x4000,
        }
    }
}

impl PciFunction for TestEndpoint {
    fn bdf(&self) -> (u8, u8, u8) {
        self.bdf
    }

    fn config_read(&mut self, offset: usize, size: usize) -> u32 {
        self.config.read(offset, size)
    }

    fn config_write(&mut self, offset: usize, size: usize, value: u32) {
        self.config.write(offset, size, value);
    }

    fn bar0(&self) -> Option<(u64, u64)> {
        let base = self.config.bar0_base();
        (base != 0).then_some((base, u64::from(self.bar0_size)))
    }

    fn bar0_is_64(&self) -> bool {
        self.config.bar0_is_64()
    }

    fn mmio_read(&mut self, _offset: u64, data: &mut [u8]) -> bool {
        for (index, byte) in data.iter_mut().enumerate() {
            *byte = (self.value >> (8 * index.min(3))) as u8;
        }
        true
    }

    fn mmio_write(&mut self, _offset: u64, data: &[u8]) -> bool {
        let mut value = 0u32;
        for (index, byte) in data.iter().enumerate().take(4) {
            value |= (*byte as u32) << (8 * index);
        }
        self.value = value;
        true
    }

    fn sriov_vf_bdf(&self, index: usize) -> Option<(u8, u8, u8)> {
        self.config.sriov_vf_bdf(index)
    }

    fn sriov_vf_config_read(&mut self, index: usize, offset: usize, size: usize) -> u32 {
        self.config.sriov_vf_config_read(index, offset, size)
    }

    fn sriov_vf_config_write(&mut self, index: usize, offset: usize, size: usize, value: u32) {
        let _ = self
            .config
            .sriov_vf_config_write(index, offset, size, value);
    }

    fn sriov_vf_bar0(&self, index: usize) -> Option<(u64, u64)> {
        self.config.sriov_vf_bar0_aperture(index)
    }

    fn clear_sriov_vf_bar0(&mut self) {
        self.config.clear_sriov_vf_bar0();
    }

    fn sriov_vf_mmio_read(&mut self, _index: usize, _offset: u64, data: &mut [u8]) -> bool {
        for (index, byte) in data.iter_mut().enumerate() {
            *byte = (self.value >> (8 * index.min(3))) as u8;
        }
        true
    }

    fn sriov_vf_mmio_write(&mut self, _index: usize, _offset: u64, data: &[u8]) -> bool {
        let mut value = 0u32;
        for (index, byte) in data.iter().enumerate().take(4) {
            value |= (*byte as u32) << (8 * index);
        }
        self.value = value;
        true
    }
}

#[test]
fn root_port_config_and_endpoint_routing() {
    let mut host = PciHost::new();
    let bdf = host.next_bdf().expect("first root port");
    assert_eq!(bdf, (1, 0, 0));
    host.add_device(Box::new(TestEndpoint::new(bdf))).unwrap();

    // Root port at 00:1c.0.
    let root_port = ECAM_BASE + (u64::from(ROOT_PORT_DEVICES[0]) << 15);
    let mut data = [0u8; 4];
    assert!(host.ecam_read(root_port, &mut data));
    assert_eq!(u32::from_le_bytes(data) & 0xffff, 0x8086);
    let mut header = [0u8; 2];
    assert!(host.ecam_read(root_port + 0x0e, &mut header));
    assert_eq!(header[0], 0x01);
    assert!(host.ecam_read(root_port + 0x18, &mut header));
    assert_eq!(header[0], 0x00); // primary bus
    assert_eq!(header[1], 0x01); // secondary bus
    let mut cap = [0u8; 8];
    assert!(host.ecam_read(root_port + 0x40, &mut cap));
    assert_eq!(cap[0], 0x10); // PCIe capability
    assert_eq!(cap[2], 0x42); // version 2, root port
    let mut link = [0u8; 2];
    assert!(host.ecam_read(root_port + 0x52, &mut link));
    assert_eq!(u16::from_le_bytes(link), 0x2012);

    // Endpoint behind the port at 01:00.0.
    let endpoint = ECAM_BASE + (1 << 20);
    let mut id = [0u8; 4];
    assert!(host.ecam_read(endpoint, &mut id));
    assert_eq!(u32::from_le_bytes(id), 0x5678_1234);

    // Bus numbers are host-assigned and immutable: guest renumbering must
    // neither move nor orphan the endpoint behind the root port.
    assert!(host.ecam_write(root_port + 0x19, &[0x03]));
    assert!(host.ecam_write(root_port + 0x1a, &[0x03]));
    let mut buses = [0u8; 3];
    assert!(host.ecam_read(root_port + 0x18, &mut buses));
    assert_eq!(buses, [0x00, 0x01, 0x01]);
    assert!(host.ecam_read(ECAM_BASE + (3 << 20), &mut id));
    assert_eq!(u32::from_le_bytes(id), 0xffff_ffff);
    assert!(host.ecam_read(endpoint, &mut id));
    assert_eq!(u32::from_le_bytes(id), 0x5678_1234);

    assert_eq!(host.next_bdf(), Some((2, 0, 0)));
}

#[test]
fn multifunction_config_and_mmio_routing() {
    let mut host = PciHost::new();
    let bdf = host.next_bdf().expect("first root port");
    let mut function0 = TestEndpoint::new(bdf);
    function0.config.set_multifunction();
    host.add_device(Box::new(function0)).unwrap();
    let function1_bdf = (bdf.0, 0, 1);
    let mut function1 = TestEndpoint::new(function1_bdf);
    function1.config.set_multifunction();
    host.add_device(Box::new(function1)).unwrap();

    // The second function is visible through ECAM and has its own config.
    let endpoint = ECAM_BASE + (u64::from(bdf.0) << 20) + (1 << 12);
    let mut id = [0u8; 4];
    assert!(host.ecam_read(endpoint, &mut id));
    assert_eq!(u32::from_le_bytes(id), 0x5678_1234);
    let mut header = [0u8; 1];
    assert!(host.ecam_read(endpoint + 0x0e, &mut header));
    assert_eq!(header[0], 0x80);

    // Program distinct BARs and verify MMIO reaches the right function.
    let endpoint0 = ECAM_BASE + (u64::from(bdf.0) << 20);
    assert!(host.ecam_write(endpoint0 + 0x10, &0x7000_0000u32.to_le_bytes()));
    assert!(host.ecam_write(endpoint + 0x10, &0x7000_1000u32.to_le_bytes()));
    // BAR routing also requires COMMAND.MEMORY_ENABLE.
    assert!(host.ecam_write(endpoint0 + 0x04, &2u16.to_le_bytes()));
    assert!(host.ecam_write(endpoint + 0x04, &2u16.to_le_bytes()));
    let mut value = [0u8; 4];
    assert!(host.mmio_read(0x7000_0000, &mut value));
    assert_eq!(u32::from_le_bytes(value), 0);
    assert!(host.mmio_write(0x7000_1000, &0x1122_3344u32.to_le_bytes()));
    assert!(host.mmio_read(0x7000_1000, &mut value));
    assert_eq!(u32::from_le_bytes(value), 0x1122_3344);
    assert!(host.mmio_read(0x7000_0000, &mut value));
    assert_eq!(u32::from_le_bytes(value), 0);

    // A second function at an occupied slot is rejected.
    assert!(host
        .add_device(Box::new(TestEndpoint::new(function1_bdf)))
        .is_err());
}

#[test]
fn sriov_capability_and_vf_config_round_trip() {
    let mut config = PciConfig::new(0x1b36, 0x5256, 1, 0x000b_4000, 0x1000);
    config
        .enable_sriov((1, 0, 0), 2, 0x5257, 0x1000)
        .expect("enable SR-IOV");

    // Extended capability header: ID 0x0010, version 1.
    let header = config.read(0x100, 4);
    assert_eq!(header & 0xffff, 0x0010);
    assert_eq!((header >> 16) & 0xf, 1);
    assert_eq!(config.read(0x10c, 2), 2); // InitialVFs
    assert_eq!(config.read(0x10e, 2), 2); // TotalVFs
    assert_eq!(config.sriov_vf_device_id(), Some(0x5257));
    assert_eq!(config.sriov_enabled_vfs(), 0);

    config.write(0x110, 2, 2); // NumVFs
    config.write(0x108, 2, 1); // VF Enable
    assert_eq!(config.sriov_num_vfs(), 2);
    assert_eq!(config.sriov_enabled_vfs(), 2);
    // PF RID 0x100 + VF offset 1 + index * stride 1.
    assert_eq!(config.sriov_vf_bdf(0), Some((1, 0, 1)));
    assert_eq!(config.sriov_vf_bdf(1), Some((1, 0, 2)));
    assert_eq!(config.sriov_vf_bdf(2), None);

    // VF config: VF device ID, command register and BAR0 aperture.
    assert_eq!(config.sriov_vf_config_read(0, 0x02, 2), 0x5257);
    let _ = config.sriov_vf_config_write(0, 0x04, 2, 0x0002);
    assert_eq!(config.sriov_vf_config_read(0, 0x04, 2), 2);

    config.write(0x124, 4, 0xffff_ffff); // size the VF BAR
    assert_eq!(config.read(0x124, 4), 0xffff_f000);
    config.write(0x124, 4, 0x7000_2000);
    assert_eq!(config.sriov_vf_config_read(0, 0x10, 4), 0x7000_2000);
    assert_eq!(config.sriov_vf_config_read(1, 0x10, 4), 0x7000_3000);

    // FLR (Device Control bit 15) clears the VF command register.
    assert!(config.sriov_vf_config_write(0, 0x58, 2, 0x8000));
    assert_eq!(config.sriov_vf_config_read(0, 0x04, 2), 0);

    // Disabling VFs hides every VF config space.
    config.write(0x108, 2, 0);
    assert_eq!(config.sriov_enabled_vfs(), 0);
    assert_eq!(config.sriov_vf_config_read(0, 0x00, 4), 0xffff_ffff);
    assert_eq!(config.sriov_vf_bdf(0), None);
}

#[test]
fn pci_host_routes_vf_config_space() {
    let mut host = PciHost::new();
    let bdf = host.next_bdf().expect("first root port");
    let mut endpoint = TestEndpoint::new(bdf);
    endpoint
        .config
        .enable_sriov(bdf, 1, 0x5679, 0x1000)
        .expect("enable SR-IOV");
    host.add_device(Box::new(endpoint)).unwrap();

    let pf = ECAM_BASE + (u64::from(bdf.0) << 20);
    assert!(host.ecam_write(pf + 0x110, &1u16.to_le_bytes())); // NumVFs
    assert!(host.ecam_write(pf + 0x108, &1u16.to_le_bytes())); // VF Enable

    // VF0 is PF RID + 1: bus 1, device 0, function 1.
    let vf = pf + (1 << 12);
    let mut id = [0u8; 4];
    assert!(host.ecam_read(vf, &mut id));
    assert_eq!(u32::from_le_bytes(id), 0x5679_1234);

    assert!(host.ecam_write(vf + 0x04, &2u16.to_le_bytes()));
    let mut command = [0u8; 2];
    assert!(host.ecam_read(vf + 0x04, &mut command));
    assert_eq!(u16::from_le_bytes(command), 2);

    assert!(host.ecam_write(vf + 0x58, &0x8000u16.to_le_bytes())); // FLR
    assert!(host.ecam_read(vf + 0x04, &mut command));
    assert_eq!(u16::from_le_bytes(command), 0);

    // Turning VF Enable off removes the function from the bus.
    assert!(host.ecam_write(pf + 0x108, &0u16.to_le_bytes()));
    assert!(host.ecam_read(vf, &mut id));
    assert_eq!(u32::from_le_bytes(id), 0xffff_ffff);
}

#[test]
fn sriov_vfs_follow_slot_presence_and_power() {
    let mut host = PciHost::with_ecam_base(0x3000_0000);
    let bdf = (1, 0, 0);
    host.declare_slot(bdf, None, false).unwrap();
    let mut endpoint = TestEndpoint::new(bdf);
    endpoint
        .config
        .enable_sriov(bdf, 1, 0x5679, 0x1000)
        .expect("enable SR-IOV");
    host.bind_slot_function(bdf, Box::new(endpoint)).unwrap();
    host.set_slot_presence(bdf, true).unwrap();
    host.set_slot_power(bdf, true).unwrap();

    let pf = 0x3000_0000 + (1 << 20);
    assert!(host.ecam_write(pf + 0x110, &1u16.to_le_bytes())); // NumVFs
    assert!(host.ecam_write(pf + 0x108, &1u16.to_le_bytes())); // VF Enable
    assert!(host.ecam_write(pf + 0x124, &0x7000_2000u32.to_le_bytes()));
    let vf = pf + (1 << 12);
    let mut id = [0u8; 4];
    assert!(host.ecam_read(vf, &mut id));
    assert_eq!(u32::from_le_bytes(id), 0x5679_1234);
    // VF BAR routing is gated by the VF's COMMAND.MEMORY_ENABLE bit.
    assert!(!host.mmio_write(0x7000_2000, &0x1122_3344u32.to_le_bytes()));
    assert!(host.ecam_write(vf + 0x04, &2u16.to_le_bytes()));
    let mut value = [0u8; 4];
    assert!(host.mmio_write(0x7000_2000, &0x1122_3344u32.to_le_bytes()));
    assert!(host.mmio_read(0x7000_2000, &mut value));
    assert_eq!(u32::from_le_bytes(value), 0x1122_3344);

    // Power off hides both VF config and VF MMIO.
    host.set_slot_power(bdf, false).unwrap();
    assert!(host.ecam_read(vf, &mut id));
    assert_eq!(u32::from_le_bytes(id), 0xffff_ffff);
    assert!(host.ecam_write(vf + 0x04, &2u16.to_le_bytes()));
    assert!(host.ecam_read(vf + 0x04, &mut value[..2]));
    assert_eq!(u16::from_le_bytes([value[0], value[1]]), 0xffff);
    assert!(!host.mmio_read(0x7000_2000, &mut value));
    assert!(!host.mmio_write(0x7000_2000, &0x5566_7788u32.to_le_bytes()));

    // Presence also gates VFs independently of power.
    host.set_slot_power(bdf, true).unwrap();
    assert!(host.ecam_read(vf, &mut id));
    assert_eq!(u32::from_le_bytes(id), 0x5679_1234);
    host.set_slot_presence(bdf, false).unwrap();
    assert!(host.ecam_read(vf, &mut id));
    assert_eq!(u32::from_le_bytes(id), 0xffff_ffff);
    assert!(!host.mmio_read(0x7000_2000, &mut value));

    host.set_slot_presence(bdf, true).unwrap();
    assert!(host.ecam_read(vf, &mut id));
    assert_eq!(u32::from_le_bytes(id), 0x5679_1234);
    assert!(host.mmio_read(0x7000_2000, &mut value));
    assert_eq!(u32::from_le_bytes(value), 0x1122_3344);
}

#[test]
fn bridge_windows_are_writable() {
    let mut host = PciHost::new();
    let bdf = host.next_bdf().unwrap();
    host.add_device(Box::new(TestEndpoint::new(bdf))).unwrap();
    let root_port = ECAM_BASE + (u64::from(ROOT_PORT_DEVICES[0]) << 15);
    assert!(host.ecam_write(root_port + 0x20, &[0x01, 0x00]));
    assert!(host.ecam_write(root_port + 0x22, &[0x02, 0x00]));
    let mut base = [0u8; 2];
    assert!(host.ecam_read(root_port + 0x20, &mut base));
    assert_eq!(base, [0x01, 0x00]);
    let mut limit = [0u8; 2];
    assert!(host.ecam_read(root_port + 0x22, &mut limit));
    assert_eq!(limit, [0x02, 0x00]);
}
#[test]
fn declared_slot_exposes_native_hotplug_registers_and_gates_visibility() {
    let mut host = PciHost::with_ecam_base(0x3000_0000);
    let bdf = (1, 0, 0);
    host.declare_slot(bdf, Some((0x4000_0000, 0x4000)), true)
        .unwrap();
    host.bind_slot_function(bdf, Box::new(TestEndpoint::new(bdf)))
        .unwrap();
    let root_port = 0x3000_0000 + (u64::from(ROOT_PORT_DEVICES[0]) << 15);
    let endpoint = 0x3000_0000 + (1 << 20);

    // Slot implemented + slot capability bits.
    let mut data = [0u8; 4];
    assert!(host.ecam_read(root_port + 0x40, &mut data));
    assert_ne!(u32::from_le_bytes(data) & (1 << 24), 0, "slot implemented");
    assert!(host.ecam_read(root_port + 0x54, &mut data));
    let sltcap = u32::from_le_bytes(data);
    assert_ne!(sltcap & 0x40, 0, "hotplug capable");
    assert_ne!(sltcap & 0x8, 0, "attention indicator");
    assert_ne!(sltcap & 0x10, 0, "power indicator");
    assert_ne!(sltcap & 0x40000, 0, "no command completed");

    // Absent/powered off: endpoint config reads all ones.
    assert!(host.ecam_read(endpoint, &mut data));
    assert_eq!(u32::from_le_bytes(data), 0xffff_ffff);
    let slot = host.slot_state(bdf).unwrap();
    assert!(!slot.present && !slot.power_on);

    // Presence changes status and asserts INTx once the guest enables it.
    let irq = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let irq_sink = std::sync::Arc::clone(&irq);
    host.set_root_port_irq_handler(Box::new(move |gsi, level| {
        irq_sink.lock().unwrap().push((gsi, level));
    }));
    let mut sltctl = [0u8; 2];
    assert!(host.ecam_read(root_port + 0x58, &mut sltctl));
    let enable = (u16::from_le_bytes(sltctl) | 0x0028 | 0x1000).to_le_bytes();
    assert!(host.ecam_write(root_port + 0x58, &enable));
    host.set_slot_presence(bdf, true).unwrap();
    assert_eq!(
        irq.lock().unwrap().last().copied(),
        Some((ROOT_PORT_GSI_BASE, true)),
        "hotplug interrupt asserted"
    );
    assert!(host.ecam_read(root_port + 0x5a, &mut sltctl));
    let status = u16::from_le_bytes(sltctl);
    assert_ne!(status & 0x40, 0, "presence detect state");
    assert_ne!(status & 0x08, 0, "presence detect changed");

    // Still gated while powered off.
    assert!(host.ecam_read(endpoint, &mut data));
    assert_eq!(u32::from_le_bytes(data), 0xffff_ffff);
    host.set_slot_power(bdf, true).unwrap();
    assert!(host.ecam_read(endpoint, &mut data));
    assert_eq!(u32::from_le_bytes(data), 0x5678_1234);

    // BAR must fall inside the declared window.
    assert!(host.ecam_write(endpoint + 0x10, &0x7000_0000u32.to_le_bytes()));
    assert!(host.ecam_read(endpoint + 0x10, &mut data));
    assert_eq!(u32::from_le_bytes(data) & !0xf, 0);
    assert!(host.ecam_write(endpoint + 0x10, &0x4000_1000u32.to_le_bytes()));
    assert!(host.ecam_read(endpoint + 0x10, &mut data));
    assert_eq!(u32::from_le_bytes(data) & !0xf, 0x4000_1000);

    // Guest W1C clears change bits.
    let clear = 0x0108u16.to_le_bytes();
    assert!(host.ecam_write(root_port + 0x5a, &clear));
    assert_eq!(
        irq.lock().unwrap().last().copied(),
        Some((ROOT_PORT_GSI_BASE, false)),
        "hotplug interrupt deasserted after W1C"
    );
    assert!(host.ecam_read(root_port + 0x5a, &mut sltctl));
    assert_eq!(u16::from_le_bytes(sltctl) & 0x08, 0);

    // Power off hides config and MMIO again; detach + presence removes it.
    host.set_slot_power(bdf, false).unwrap();
    assert!(host.ecam_read(endpoint, &mut data));
    assert_eq!(u32::from_le_bytes(data), 0xffff_ffff);
    host.detach_slot_function(bdf).unwrap();
    host.set_slot_presence(bdf, false).unwrap();
    assert!(!host.slot_state(bdf).unwrap().present);
}

#[test]
fn guest_slot_control_writes_are_mediated_requests() {
    let mut host = PciHost::with_ecam_base(0x3000_0000);
    let bdf = (1, 0, 0);
    host.declare_slot(bdf, None, true).unwrap();
    host.set_slot_presence(bdf, true).unwrap();
    let root_port = 0x3000_0000 + (u64::from(ROOT_PORT_DEVICES[0]) << 15);
    // Guest requests power on (PCC=0) after previously being off.
    let control = 0x0028u16.to_le_bytes();
    assert!(host.ecam_write(root_port + 0x58, &control));
    let requests = host.take_guest_slot_requests();
    assert!(requests.iter().any(|request| request.bdf == bdf
        && request.action == GuestSlotAction::PowerOn
        && request.allowed));
    assert!(!host.slot_state(bdf).unwrap().power_on);
    // Platform applies it; then a guest power-off request is queued.
    host.set_slot_power(bdf, true).unwrap();
    let control = (0x0028u16 | 0x0400).to_le_bytes();
    assert!(host.ecam_write(root_port + 0x58, &control));
    let requests = host.take_guest_slot_requests();
    assert!(requests
        .iter()
        .any(|request| request.action == GuestSlotAction::PowerOff));
    // Guest requests disabled: the write is reported as a denied request
    // instead of being silently dropped.
    let mut guest_off = PciHost::with_ecam_base(0x3000_0000);
    guest_off.declare_slot(bdf, None, false).unwrap();
    guest_off.set_slot_presence(bdf, true).unwrap();
    assert!(guest_off.ecam_write(root_port + 0x58, &0u16.to_le_bytes()));
    let denied = guest_off.take_guest_slot_requests();
    assert_eq!(denied.len(), 1);
    assert_eq!(denied[0].action, GuestSlotAction::PowerOn);
    assert!(!denied[0].allowed);
}

#[test]
fn msix_table_capability_and_pba_use_device_offsets() {
    let mut config = PciConfig::new(0x1af4, 0x1042, 1, 0x010000, 0x4000);
    let mut table = MsixTable::new(2, 0x800, 0x900);
    table.write_capability(&mut config, 0x40, 0x50);

    assert_eq!(config.read(0x40, 1), 0x11);
    assert_eq!(config.read(0x41, 1), 0x50);
    assert_eq!(config.read(0x42, 2), 1);
    assert_eq!(config.read(0x44, 4), 0x800);
    assert_eq!(config.read(0x48, 4), 0x900);
    assert_eq!(config.msix_control(), 1);

    let mut entry = [0u8; 16];
    entry[0..8].copy_from_slice(&0xFEE0_0000u64.to_le_bytes());
    entry[8..12].copy_from_slice(&0x40u32.to_le_bytes());
    table.write_table_bytes(0, &entry);
    assert_eq!(table.entry(0).expect("entry").address, 0xFEE0_0000);
    assert!(!table.is_masked(0));
    assert!(!table.is_masked(1));

    table.set_pending(1);
    assert_eq!(table.read_pba_byte(0), 0x02);
    assert_eq!(table.descriptor(0).expect("desc").data, 0x40);
    // The PBA is read-only to the guest; guest writes do not clear pending.
    table.write_pba_byte(0, 0x02);
    assert_eq!(table.pending(), 0x02);

    table.write_table_byte(12, 1);
    assert!(table.is_masked(0));
    table.reset();
    assert_eq!(table.entry(0), Some(MsixEntry::default()));
}

struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

#[test]
fn randomized_config_ecam_and_mmio_accesses_do_not_panic() {
    let mut rng = Lcg(0x7063_695f_6675_7a7a);
    let mut config = PciConfig::new(0x1af4, 0x1042, 1, 0x010000, 0x4000);
    let mut host = PciHost::new();
    let bdf = host.next_bdf().expect("root port");
    host.add_device(Box::new(TestEndpoint::new(bdf))).unwrap();
    let endpoint = ECAM_BASE + (u64::from(bdf.0) << 20);
    assert!(host.ecam_write(endpoint + 0x10, &0x7000_0000u32.to_le_bytes()));
    let sizes = [1usize, 2, 4];
    for _ in 0..512 {
        let size = sizes[(rng.next() as usize) % sizes.len()];
        match rng.next() % 5 {
            0 => {
                let offset = (rng.next() as usize) % 0x1000;
                let _ = config.read(offset, size);
            }
            1 => {
                let offset = (rng.next() as usize) % 0x1000;
                config.write(offset, size, rng.next() as u32);
            }
            2 => {
                let addr = ECAM_BASE + rng.next() % (ECAM_SIZE + 0x1000);
                let mut data = [0u8; 4];
                let _ = host.ecam_read(addr, &mut data[..size.min(4)]);
                let _ = host.ecam_write(addr, &data[..size.min(4)]);
            }
            3 => {
                let offset = rng.next() % 0x2000;
                let mut data = [0u8; 4];
                let _ = host.mmio_read(0x7000_0000 + offset, &mut data[..size.min(4)]);
            }
            _ => {
                let offset = rng.next() % 0x2000;
                let mut data = [0u8; 4];
                for byte in &mut data[..size.min(4)] {
                    *byte = rng.next() as u8;
                }
                let _ = host.mmio_write(0x7000_0000 + offset, &data[..size.min(4)]);
            }
        }
    }
}

#[test]
fn command_memory_enable_gates_bar_mmio_routing() {
    let mut host = PciHost::new();
    let bdf = host.next_bdf().expect("first root port");
    host.add_device(Box::new(TestEndpoint::new(bdf))).unwrap();
    let endpoint = ECAM_BASE + (u64::from(bdf.0) << 20);
    assert!(host.ecam_write(endpoint + 0x10, &0x7000_0000u32.to_le_bytes()));

    // Memory decoding is disabled after reset: BAR is not routed.
    let mut value = [0u8; 4];
    assert!(!host.mmio_write(0x7000_0000, &0x1122_3344u32.to_le_bytes()));
    assert!(!host.mmio_read(0x7000_0000, &mut value));

    // Enable memory space decoding; the BAR now routes.
    assert!(host.ecam_write(endpoint + 0x04, &2u16.to_le_bytes()));
    assert!(host.mmio_write(0x7000_0000, &0x1122_3344u32.to_le_bytes()));
    assert!(host.mmio_read(0x7000_0000, &mut value));
    assert_eq!(u32::from_le_bytes(value), 0x1122_3344);

    // Clearing MEMORY_ENABLE stops routing again.
    assert!(host.ecam_write(endpoint + 0x04, &0u16.to_le_bytes()));
    assert!(!host.mmio_read(0x7000_0000, &mut value));

    // Truncated/overflowing BAR windows never match.
    assert!(!host.mmio_read(u64::MAX, &mut value));
    assert!(!host.mmio_write(u64::MAX - 1, &[0u8; 4]));
}

#[test]
fn config_write_mask_protects_read_only_capability_fields() {
    let mut config = PciConfig::new(0x1af4, 0x1042, 1, 0x010000, 0x4000);
    config.data_mut()[0x34] = 0x40;
    let msix = MsixTable::new(2, 0x1000, 0x1800);
    msix.write_capability(&mut config, 0x40, 0x50);
    config.data_mut()[0x50] = 0x10;
    config.data_mut()[0x52] = 0x02;
    config.enable_flr(0x50).expect("enable FLR");

    let cap_header = config.read(0x40, 4);
    let table_pba = config.read(0x44, 4);
    let device_caps = config.read(0x54, 4);
    assert_ne!(device_caps & (1 << 28), 0, "FLR capable bit");

    // Capability ID/next/table/PBA fields and Device Capabilities are RO.
    config.write(0x40, 4, 0xffff_ffff);
    config.write(0x44, 4, 0);
    config.write(0x54, 4, 0);
    assert_eq!(config.read(0x40, 4) & 0x0000_ffff, cap_header & 0x0000_ffff);
    assert_eq!(config.read(0x44, 4), table_pba);
    assert_ne!(config.read(0x54, 4) & (1 << 28), 0);
    assert_eq!(config.read(0x42, 2) & 0x03ff, 1, "table size preserved");

    // MSI-X Message Control only accepts enable/function-mask bits.
    config.write(0x42, 2, 0xffff);
    assert_eq!(config.read(0x42, 2), 0xc001);
    // PCIe Device Control remains writable.
    config.write(0x58, 2, 0x0001);
    assert_eq!(config.read(0x58, 2), 0x0001);
}

#[test]
fn pci_host_commits_64bit_bar_at_high_dword_and_rejects_out_of_window() {
    let mut host = PciHost::new();
    let bdf = host.next_bdf().expect("root port");
    host.add_device(Box::new(TestEndpoint::new_64(bdf)))
        .unwrap();
    let endpoint = ECAM_BASE + (u64::from(bdf.0) << 20);
    host.ecam_write(endpoint + 0x04, &2u16.to_le_bytes());

    // Low dword is staged; the old (zero) BAR stays effective.
    host.ecam_write(endpoint + 0x10, &0x5000_0000u32.to_le_bytes());
    let mut value = [0u8; 4];
    assert!(!host.mmio_read(0x5000_0000, &mut value));

    // High dword commits the in-window pair atomically.
    host.ecam_write(endpoint + 0x14, &0u32.to_le_bytes());
    assert!(host.mmio_read(0x5000_0000, &mut value));

    // Out-of-window high dword clears the BAR instead of shadowing MMIO.
    host.ecam_write(endpoint + 0x14, &1u32.to_le_bytes());
    assert!(!host.mmio_read(0x5000_0000, &mut value));
    assert!(!host.mmio_read(0x1_5000_0000, &mut value));
    assert!(host.ecam_read(endpoint + 0x10, &mut value));
    assert_eq!(u32::from_le_bytes(value), 0xC);
    assert!(host.ecam_read(endpoint + 0x14, &mut value));
    assert_eq!(u32::from_le_bytes(value), 0);
}

#[test]
fn legacy_cf8_cfc_partial_width_accesses_are_byte_accurate() {
    let mut host = PciHost::new();
    let bdf = host.next_bdf().expect("root port");
    host.add_device(Box::new(TestEndpoint::new(bdf))).unwrap();
    assert_eq!(bdf, (1, 0, 0));

    // Address register reads expose the addressed byte lane.
    assert!(host.io_write(0xcf8, &0x8001_0000u32.to_le_bytes()));
    let mut byte = [0u8; 1];
    for (port, expected) in [(0xcf8, 0x00), (0xcf9, 0x00), (0xcfa, 0x01), (0xcfb, 0x80)] {
        assert!(host.io_read(port, &mut byte), "read {port:#x}");
        assert_eq!(byte[0], expected, "byte lane at {port:#x}");
    }

    // Partial address writes preserve untouched bytes and clear reserved bits.
    assert!(host.io_write(0xcfa, &[0x05]));
    let mut address = [0u8; 4];
    assert!(host.io_read(0xcf8, &mut address));
    assert_eq!(u32::from_le_bytes(address), 0x8005_0000);
    assert!(host.io_write(0xcfa, &[0x01]));
    assert!(host.io_write(0xcf8, &[0xff, 0xff, 0x00, 0x80]));
    assert!(host.io_read(0xcf8, &mut address));
    assert_eq!(
        u32::from_le_bytes(address) & 0x3,
        0,
        "reserved bits stay zero"
    );

    // Data register reads/writes honor the port byte offset (1/2/4 widths).
    assert!(host.io_write(0xcf8, &0x8001_0000u32.to_le_bytes()));
    let mut word = [0u8; 4];
    assert!(host.io_read(0xcfc, &mut word));
    assert_eq!(u32::from_le_bytes(word), 0x5678_1234);
    assert!(host.io_read(0xcfd, &mut byte));
    assert_eq!(
        byte[0], 0x12,
        "byte read at CFC+1 must select vendor high byte"
    );
    let mut half = [0u8; 2];
    assert!(host.io_read(0xcfe, &mut half));
    assert_eq!(u16::from_le_bytes(half), 0x5678);

    // Command register at 0x04: update low/high bytes independently.
    assert!(host.io_write(0xcf8, &0x8001_0004u32.to_le_bytes()));
    assert!(host.io_write(0xcfc, &[0x02]));
    let mut command = [0u8; 2];
    assert!(host.io_read(0xcfc, &mut command));
    assert_eq!(u16::from_le_bytes(command), 0x0002);
    assert!(host.io_write(0xcfd, &[0x04]));
    assert!(host.io_read(0xcfc, &mut command));
    assert_eq!(u16::from_le_bytes(command), 0x0402);
    assert!(host.io_write(0xcfe, &[0xff, 0xff]));
    // High byte write at CFF is out of alignment for a 2-byte command write;
    // use a byte write at CFF (register 0x05) to clear it.
    assert!(host.io_write(0xcff, &[0x00]));
    assert!(host.io_read(0xcfc, &mut command));
    assert_eq!(u16::from_le_bytes(command), 0x0402);

    // Disabled config-address bit reads all-ones from the data window.
    assert!(host.io_write(0xcfb, &[0x00]));
    assert!(host.io_read(0xcfc, &mut word));
    assert_eq!(u32::from_le_bytes(word), 0xffff_ffff);

    // Accesses outside CF8h-CFFh or crossing the window end are not claimed.
    assert!(!host.io_read(0xcf7, &mut word));
    assert!(!host.io_read(0xcfd, &mut [0u8; 4]));
    assert!(!host.io_write(0xcf7, &[0]));
}
