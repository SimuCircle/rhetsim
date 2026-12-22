//! Endpoint time bridge, IRQ remap, FLR and virtio SRAM tests.

use super::*;
use crate::helpers::*;

#[test]
fn inner_time_bridge_is_monotonic() {
    let recorder = Arc::new(Recorder::default());
    let mut device = test_device((1, 0, 9), recorder).expect("device");
    let timeline = Timeline::handle(0);
    device.attach_timeline(Some(Arc::clone(&timeline)));

    let mut previous = 0;
    for step in 1..=3 {
        device
            .local_mtime
            .fetch_add(10_000 * step, Ordering::Relaxed);
        let inner = device.sample_time_bridge("test").expect("time sample");
        assert!(inner > previous, "inner time must advance");
        previous = inner;
    }

    let timeline = timeline.lock().expect("timeline");
    assert_eq!(timeline.len(), 3);
    assert!(timeline.domain_monotonic(ClockDomain::Inner));
    assert!(timeline.is_monotonic());
    assert!(timeline.events().iter().all(|event| event.observed));
}

#[test]
fn irq_remap_overrides_the_guest_table_and_flr_invalidates_it() {
    let recorder = Arc::new(Recorder::default());
    let mut device = test_device((1, 0, 9), recorder.clone()).expect("device");
    program_msix(&mut device, 0, 0xFEE0_0000, 0xAA, false);
    enable_msix(&mut device);

    let remapped = MsiDesc {
        addr: 0xFEED_0000,
        data: 0xBB,
        vector: 0,
    };
    device
        .program_irq_remap(0, remapped)
        .expect("program remap");
    let entry = device.irq_remap(0).expect("lookup");
    assert_eq!(
        (entry.addr, entry.data, entry.vector),
        (remapped.addr, remapped.data, remapped.vector)
    );
    assert!(device
        .program_irq_remap(MSIX_VECTORS as u32, remapped)
        .is_err());

    device.raise_msi_vector(0).expect("raise remapped");
    {
        let sent = recorder.sent.lock().expect("sent");
        assert_eq!(sent.len(), 1);
        assert_eq!(
            (sent[0].addr, sent[0].data, sent[0].vector),
            (remapped.addr, remapped.data, remapped.vector)
        );
    }

    device.reset_function().expect("FLR");
    assert!(device.irq_remap(0).is_err());
    device.raise_msi_vector(0).expect("raise fallback");
    let sent = recorder.sent.lock().expect("sent");
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[1].addr, 0xFEE0_0000);
    assert_eq!(sent[1].data, 0xAA);
}

struct CountingSink {
    resets: std::sync::atomic::AtomicU32,
}

impl FunctionResetSink for CountingSink {
    fn reset_function(&self) -> RhetResult<()> {
        self.resets.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[test]
fn guest_pf_flr_resets_the_function_and_signals_the_sink() {
    let recorder = Arc::new(Recorder::default());
    let sink = Arc::new(CountingSink {
        resets: std::sync::atomic::AtomicU32::new(0),
    });
    let mut device = RiscvSocDevice::new_with_options(
        (1, 0, 9),
        recorder,
        RiscvSocOptions {
            flr_sink: Some(Arc::clone(&sink) as Arc<dyn FunctionResetSink>),
            firmware: test_firmware(),
            ..RiscvSocOptions::default()
        },
    )
    .expect("device");
    assert_ne!(device.config_read(0x54, 4) & (1 << 28), 0, "FLR cap");
    device
        .program_irq_remap(
            0,
            MsiDesc {
                addr: 0xFEED_0000,
                data: 0xBB,
                vector: 0,
            },
        )
        .expect("program remap");
    assert!(device.irq_remap(0).is_ok());

    device.config_write(0x58, 2, 0x8000);
    assert_eq!(device.config_read(0x58, 2) & 0x8000, 0, "self-clearing");
    assert_eq!(device.config_read(0x04, 2), 0, "command register resets");
    assert!(device.irq_remap(0).is_err(), "remap invalidated by FLR");
    assert_eq!(sink.resets.load(Ordering::SeqCst), 1);

    device.config_write(0x58, 2, 0x8000);
    assert_eq!(sink.resets.load(Ordering::SeqCst), 2, "latch re-arms");
}

#[test]
fn endpoint_virtio_sram_and_multifunction_header() {
    let recorder = Arc::new(Recorder::default());
    let mut device = test_device((1, 0, 11), recorder).unwrap();
    let sram = device.virtio_sram();
    assert_eq!(sram.base(), VIRTIO_SRAM_BASE);
    assert_eq!(sram.size(), VIRTIO_SRAM_SIZE as u64);
    sram.write_bulk(0x1000, b"virtio").unwrap();
    let mut data = [0u8; 6];
    sram.read_bulk(0x1000, &mut data).unwrap();
    assert_eq!(&data, b"virtio");

    assert_eq!(device.config_read(0x0e, 1) & 0x80, 0);
    device.set_multifunction();
    assert_eq!(device.config_read(0x0e, 1) & 0x80, 0x80);
}

fn translate_chain_case_chain() -> Vec<rhetsim_virtio_api::VirtioDesc> {
    vec![
        rhetsim_virtio_api::VirtioDesc {
            addr: 0x1000,
            len: 16,
            flags: 0,
        },
        rhetsim_virtio_api::VirtioDesc {
            addr: 0x1100,
            len: 8,
            flags: 2,
        },
    ]
}

fn translate_chain_map(
    state: &rhetsim_kit::iommu::TranslationState,
    domain: rhetsim_kit::iommu::DomainId,
    start: u64,
    end: u64,
    phys: u64,
    read: bool,
    write: bool,
) {
    rhetsim_kit::iommu::IommuProgram::map(
        state,
        domain,
        start,
        end,
        phys,
        IommuPerms { read, write },
    )
    .unwrap();
}

#[test]
fn translate_chain_is_mandatory_and_direction_aware() {
    use rhetsim_kit::iommu::{DomainId, IommuProgram, TranslationState};

    let state = Arc::new(TranslationState::new());
    state.attach(7, DomainId(1)).unwrap();
    // Write-only mapping: the read descriptor must fail.
    translate_chain_map(&state, DomainId(1), 0x1000, 0x2000, 0x8000, false, true);
    let program: Arc<dyn IommuProgram> = state.clone();
    let translation = (program, 7);
    let error = translate_chain(&translate_chain_case_chain(), Some(&translation)).unwrap_err();
    assert!(
        matches!(error, RhetError::PermissionDenied(_)),
        "read descriptor on write-only mapping must fail: {error:?}"
    );

    // Read+write mapping translates both descriptors and keeps flags.
    translate_chain_map(&state, DomainId(2), 0x1000, 0x2000, 0xa000, true, true);
    state.attach(7, DomainId(2)).unwrap();
    let translated = translate_chain(&translate_chain_case_chain(), Some(&translation)).unwrap();
    assert_eq!(translated[0].addr, 0xa000);
    assert_eq!(translated[1].addr, 0xa100);
    assert_eq!(translated[1].flags, 2);

    // Without translation the helper keeps identity addresses.
    let identity = translate_chain(&translate_chain_case_chain(), None).unwrap();
    assert_eq!(identity[0].addr, 0x1000);
    assert_eq!(identity[1].addr, 0x1100);
}

#[test]
fn translate_chain_requires_write_permission_for_writable_descriptor() {
    use rhetsim_kit::iommu::{DomainId, IommuProgram, TranslationState};

    let state = Arc::new(TranslationState::new());
    state.attach(3, DomainId(2)).unwrap();
    translate_chain_map(&state, DomainId(2), 0x4000, 0x5000, 0x9000, true, false);
    let program: Arc<dyn IommuProgram> = state;
    let translation = (program, 3);
    let descs = vec![
        rhetsim_virtio_api::VirtioDesc {
            addr: 0x4000,
            len: 8,
            flags: 0,
        },
        rhetsim_virtio_api::VirtioDesc {
            addr: 0x4010,
            len: 8,
            flags: 2,
        },
    ];
    let error = translate_chain(&descs, Some(&translation)).unwrap_err();
    assert!(
        matches!(error, RhetError::PermissionDenied(_)),
        "writable descriptor on read-only mapping must fail: {error:?}"
    );
    let read_only = translate_chain(&descs[..1], Some(&translation)).unwrap();
    assert_eq!(read_only[0].addr, 0x9000);
}
