//! virtio-console device backend.
//!
//! A single-port console: queue 0 is the receive queue (host to guest) and
//! queue 1 is the transmit queue (guest to host). Transmit buffers are
//! written to the configured host output; host input is queued by
//! [`ConsoleInput`] and delivered to receive buffers when the guest polls.

use rhetsim_kit::class::{ComponentCategory, ComponentClass, ComponentError, ComponentRole};
use rhetsim_kit::error::{RhetError, RhetResult};
use rhetsim_kit::mem::GuestMem;
use rhetsim_kit::sync::MutexExt;
use rhetsim_kit::unit::{unit_capabilities, RealizeCtx, Unit, UnitId};
use rhetsim_virtio_api::host::{
    attach_generic_virtio_pci_bound, find_generic_pci_host, find_virtio_pci_host,
    generic_pci_msi_sender, VirtioPciAttach,
};
use rhetsim_virtio_api::{RxKicker, VirtioBackend, VirtioDesc, VIRTIO_F_VERSION_1};
use std::collections::VecDeque;
use std::io::{ErrorKind, Read, Write};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;

pub const VIRTQ_DESC_F_WRITE: u16 = 2;
pub const VIRTIO_CONSOLE_F_SIZE: u64 = 1 << 0;
const VIRTIO_CONSOLE_COLS: u16 = 80;
const VIRTIO_CONSOLE_ROWS: u16 = 24;
const RX_QUEUE: u16 = 0;
const TX_QUEUE: u16 = 1;
/// Input is dropped beyond this many queued bytes if the guest never reads.
const INPUT_LIMIT: usize = 64 * 1024;

/// Host input queued for the guest receive queue.
///
/// The queue and its stdin reader can outlive one VM, so a reboot loop can
/// replace the kicker with the new vCPU threads.
/// Guest-controllable per-descriptor cap (C4 hardening).
const MAX_DESC_LEN: usize = 1 << 20;

pub struct ConsoleInput {
    bytes: Mutex<VecDeque<u8>>,
    kicker: Mutex<Option<Arc<dyn RxKicker>>>,
}

impl ConsoleInput {
    pub fn new() -> Self {
        Self {
            bytes: Mutex::new(VecDeque::new()),
            kicker: Mutex::new(None),
        }
    }

    pub fn with_kicker(kicker: Arc<dyn RxKicker>) -> Self {
        let input = Self::new();
        input.set_kicker(kicker);
        input
    }

    /// Replace the vCPU wake-up callback (for example after a guest reboot).
    pub fn set_kicker(&self, kicker: Arc<dyn RxKicker>) {
        let mut current = self.kicker.lock_or_recover();
        *current = Some(kicker);
    }

    /// Queue bytes and wake a vCPU so receive buffers are processed.
    pub fn push(&self, data: &[u8]) {
        let mut bytes = self.bytes.lock_or_recover();
        let room = INPUT_LIMIT.saturating_sub(bytes.len());
        bytes.extend(data.iter().take(room).copied());
        drop(bytes);
        let kicker = self.kicker.lock_or_recover().clone();
        if let Some(kicker) = kicker {
            kicker.kick();
        }
    }

    fn take(&self, target: &mut [u8]) -> usize {
        let mut bytes = self.bytes.lock_or_recover();
        let count = target.len().min(bytes.len());
        for (destination, byte) in target.iter_mut().zip(bytes.drain(..count)) {
            *destination = byte;
        }
        count
    }
}

impl Default for ConsoleInput {
    fn default() -> Self {
        Self::new()
    }
}

/// Read standard input and feed it to a console receive queue.
pub fn spawn_stdin(input: Arc<ConsoleInput>) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin();
        let mut buffer = [0u8; 256];
        loop {
            match stdin.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => input.push(&buffer[..count]),
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
    })
}

/// Process-wide host stdin queue shared across VM rebuilds.
///
/// One reader thread outlives individual VMs; a newly realized console unit
/// only replaces the kicker so input is never split between readers.
pub fn shared_console_input() -> Arc<ConsoleInput> {
    static INPUT: OnceLock<Arc<ConsoleInput>> = OnceLock::new();
    INPUT
        .get_or_init(|| {
            let input = Arc::new(ConsoleInput::new());
            spawn_stdin(Arc::clone(&input));
            input
        })
        .clone()
}

/// virtio-console (device ID 3, single port, no multiport/control queue).
pub struct VirtioConsole {
    input: Option<Arc<ConsoleInput>>,
    output: Box<dyn Write + Send>,
    _stdin: Option<JoinHandle<()>>,
}

impl VirtioConsole {
    /// Output-only console mirroring guest output to stdout.
    pub fn new() -> Self {
        Self::with_output(Box::new(std::io::stdout()))
    }

    /// Console with host stdin as input; guest output goes to stdout.
    pub fn with_stdin(kicker: Arc<dyn RxKicker>) -> Self {
        let input = Arc::new(ConsoleInput::with_kicker(kicker));
        let stdin = spawn_stdin(Arc::clone(&input));
        let mut console = Self::with_input(input, Box::new(std::io::stdout()));
        console._stdin = Some(stdin);
        console
    }

    /// Console over a caller-owned stdin queue; guest output goes to stdout.
    pub fn with_shared_stdin(input: Arc<ConsoleInput>) -> Self {
        Self::with_input(input, Box::new(std::io::stdout()))
    }

    pub fn with_output(output: Box<dyn Write + Send>) -> Self {
        Self {
            input: None,
            output,
            _stdin: None,
        }
    }

    pub fn with_input(input: Arc<ConsoleInput>, output: Box<dyn Write + Send>) -> Self {
        Self {
            input: Some(input),
            output,
            _stdin: None,
        }
    }

    pub fn receive(&self, chain: &[VirtioDesc], mem: &dyn GuestMem) -> RhetResult<Option<u32>> {
        let Some(input) = self.input.as_ref() else {
            return Ok(None);
        };
        let mut written = 0u32;
        for desc in chain {
            if desc.flags & VIRTQ_DESC_F_WRITE == 0 {
                continue;
            }
            if desc.len as usize > MAX_DESC_LEN {
                return Err(RhetError::InvalidState(
                    "virtio-console descriptor exceeds the 1MiB cap".to_string(),
                ));
            }
            let cap = (desc.len as usize).min(INPUT_LIMIT);
            let mut data = vec![0u8; cap];
            let count = input.take(&mut data);
            if count == 0 {
                break;
            }
            mem.write_guest(desc.addr, &data[..count])?;
            written = written.saturating_add(count as u32);
        }
        if written == 0 {
            Ok(None)
        } else {
            Ok(Some(written))
        }
    }
}

impl Default for VirtioConsole {
    fn default() -> Self {
        Self::new()
    }
}

impl VirtioBackend for VirtioConsole {
    fn device_type(&self) -> u16 {
        3
    }

    fn class_code(&self) -> u32 {
        0x07_80_00
    }

    fn features(&self) -> u64 {
        VIRTIO_F_VERSION_1 | VIRTIO_CONSOLE_F_SIZE
    }

    fn num_queues(&self) -> u16 {
        2
    }

    fn rx_queue(&self) -> Option<u16> {
        Some(RX_QUEUE)
    }

    fn config_read(&self, offset: u64) -> u8 {
        match offset {
            0..=3 => (1u32 >> (offset * 8)) as u8, // max_nr_ports
            4..=5 => (VIRTIO_CONSOLE_COLS >> ((offset - 4) * 8)) as u8,
            6..=7 => (VIRTIO_CONSOLE_ROWS >> ((offset - 6) * 8)) as u8,
            _ => 0,
        }
    }

    fn handle(
        &mut self,
        queue: u16,
        chain: &[VirtioDesc],
        mem: &dyn GuestMem,
    ) -> RhetResult<Option<u32>> {
        match queue {
            RX_QUEUE => self.receive(chain, mem),
            TX_QUEUE => {
                for desc in chain {
                    if desc.flags & VIRTQ_DESC_F_WRITE != 0 {
                        continue;
                    }
                    if desc.len as usize > MAX_DESC_LEN {
                        return Err(RhetError::InvalidState(
                            "virtio-console TX descriptor exceeds the 1MiB cap".to_string(),
                        ));
                    }
                    let data = mem.read_guest(desc.addr, desc.len as usize)?;
                    let _ = self.output.write_all(&data);
                }
                let _ = self.output.flush();
                Ok(Some(0))
            }
            _ => Ok(Some(0)),
        }
    }

    fn reset(&mut self) {}
}

/// Component class kind for a host-attached virtio-console PCI function.
pub const VIRTIO_CONSOLE_PCI_KIND: &str = "rhetsim-io-virtio-console-pci";

/// Typed manifest configuration for a host-attached virtio-console.
#[derive(Debug, Clone, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
#[config(validate = "validate_virtio_console_pci_config")]
pub struct VirtioConsolePciConfig {
    /// Machine-core host unit id.
    pub host: String,
    /// Optional virtio-iommu unit id.
    #[serde(default)]
    pub iommu: Option<String>,
    /// Optional IrqDomain boundary id for MSI/MSI-X routing.
    #[serde(default)]
    pub irq_domain: Option<String>,
    /// Stream id used with `irq_domain` routes (defaults to 0).
    #[serde(default)]
    pub stream_id: Option<u32>,
}

fn validate_virtio_console_pci_config(config: &VirtioConsolePciConfig) -> Result<(), String> {
    if config.host.is_empty() {
        return Err("virtio-console requires a non-empty host".to_string());
    }
    if config.iommu.as_deref().is_some_and(str::is_empty) {
        return Err("virtio-console iommu must not be empty".to_string());
    }
    if config.irq_domain.as_deref().is_some_and(str::is_empty) {
        return Err("virtio-console irq_domain must not be empty".to_string());
    }
    Ok(())
}

/// Catalog-built host-attached virtio-console function.
pub struct VirtioConsolePciUnit {
    id: UnitId,
    host_id: String,
    iommu: Option<String>,
    irq_domain: Option<String>,
    stream_id: Option<u32>,
}

impl VirtioConsolePciUnit {
    pub fn new(id: &str, host_id: impl Into<String>, iommu: Option<String>) -> Self {
        Self {
            id: UnitId::new(id),
            host_id: host_id.into(),
            iommu,
            irq_domain: None,
            stream_id: None,
        }
    }

    /// Route MSI/MSI-X through manifest IrqDomain `irq_domain` for `stream`.
    pub fn with_irq_route(mut self, irq_domain: Option<String>, stream_id: Option<u32>) -> Self {
        self.irq_domain = irq_domain;
        self.stream_id = stream_id;
        self
    }
}

impl Unit for VirtioConsolePciUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        VIRTIO_CONSOLE_PCI_KIND
    }

    fn realize(&mut self, ctx: &mut RealizeCtx) -> RhetResult<()> {
        if let Some(host) = find_virtio_pci_host(ctx.registry, &self.host_id) {
            host.prepare_host_io();
            host.claim_host_stdin();
            let line = ctx.irq_router.get_line(&self.id, "irq")?;
            let input = shared_console_input();
            input.set_kicker(host.rx_kicker());
            let backend = VirtioConsole::with_shared_stdin(input);
            let dma_port = if self.iommu.is_some() {
                let lookup = ctx.dma_ports.as_ref().cloned().ok_or_else(|| {
                    RhetError::InvalidConfig(format!(
                        "virtio-pci unit '{}': iommu requires a boundary DmaPort",
                        self.id
                    ))
                })?;
                Some(rhetsim_kit::rhetsim_core::dma_port::DmaPortGuestMem::new(
                    lookup,
                    format!("{}.dma", self.id),
                    rhetsim_kit::security::SecurityWorld::Normal,
                ))
            } else {
                None
            };
            host.attach_virtio_pci(
                self.id.as_str(),
                Box::new(backend),
                &VirtioPciAttach {
                    gsi: Some(line.irq_num),
                    iommu: self.iommu.clone(),
                    dma_port,
                },
            )?;
            return Ok(());
        }
        if let Some(pci_host) = find_generic_pci_host(ctx.registry, &self.host_id) {
            let line = ctx.irq_router.get_line(&self.id, "irq")?;
            let route = match self.irq_domain.as_deref() {
                Some(domain) => {
                    let stream = self.stream_id.unwrap_or(0);
                    Some(ctx.irq_domain_msi_sender(domain, stream).ok_or_else(|| {
                        RhetError::InvalidConfig(format!(
                            "virtio-console '{}': IrqDomain boundary '{}' is not realized",
                            self.id, domain
                        ))
                    })?)
                }
                None => None,
            };
            let msi = generic_pci_msi_sender(&line, route);
            let input = shared_console_input();
            input.set_kicker(Arc::new(rhetsim_virtio_api::NullKicker));
            let backend: Box<dyn VirtioBackend> = Box::new(VirtioConsole::with_shared_stdin(input));
            let mut identity_mem: Option<Arc<dyn GuestMem>> = None;
            let mut dma_port: Option<rhetsim_kit::rhetsim_core::dma_port::DmaPortGuestMem> = None;
            let mem: Arc<dyn GuestMem> = if let Some(iommu_id) = self.iommu.as_deref() {
                let lookup = ctx.dma_ports.as_ref().cloned().ok_or_else(|| {
                    RhetError::InvalidConfig(format!(
                        "virtio-console '{}': iommu '{}' requires a boundary DmaPort",
                        self.id, iommu_id
                    ))
                })?;
                let bus = ctx.mem_bus.clone().ok_or_else(|| {
                    RhetError::InvalidConfig(format!(
                        "virtio-console '{}' requires a memory bus for DMA",
                        self.id
                    ))
                })?;
                identity_mem = Some(Arc::new(
                    rhetsim_kit::rhetsim_core::dma_port::DmaPortGuestMem::from_mem_bus(
                        bus, ctx.world,
                    ),
                ));
                let port = rhetsim_kit::rhetsim_core::dma_port::DmaPortGuestMem::new(
                    lookup,
                    format!("{}.dma", self.id),
                    rhetsim_kit::security::SecurityWorld::Normal,
                );
                dma_port = Some(port.clone());
                Arc::new(port)
            } else {
                let bus = ctx.mem_bus.clone().ok_or_else(|| {
                    RhetError::InvalidConfig(format!(
                        "virtio-console '{}' requires a memory bus for DMA",
                        self.id
                    ))
                })?;
                Arc::new(
                    rhetsim_kit::rhetsim_core::dma_port::DmaPortGuestMem::from_mem_bus(
                        bus, ctx.world,
                    ),
                )
            };
            let backend: Box<dyn VirtioBackend> = if let Some(identity) = identity_mem {
                Box::new(rhetsim_virtio_api::AccessPlatformBackend::with_identity(
                    backend, identity,
                ))
            } else {
                backend
            };
            attach_generic_virtio_pci_bound(
                &pci_host,
                line.irq_num,
                backend,
                mem,
                msi,
                self.iommu.as_deref(),
                dma_port.as_ref(),
            )?;
            return Ok(());
        }
        Err(RhetError::InvalidConfig(format!(
            "virtio-console '{}': host unit '{}' does not expose a virtio-pci host interface",
            self.id, self.host_id
        )))
    }
}

unit_capabilities! {
    VirtioConsolePciUnit {
    }
}

/// Component class metadata and factory for a host-attached virtio-console.
pub fn virtio_console_pci_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder(VIRTIO_CONSOLE_PCI_KIND, ComponentCategory::Char)
        .version(env!("CARGO_PKG_VERSION"))
        .unit_caps::<VirtioConsolePciUnit>()
        .roles(&[ComponentRole::MmioDevice])
        .config::<VirtioConsolePciConfig>()
        .unit_factory(|ctx| {
            let config = ctx.config::<VirtioConsolePciConfig>()?;
            Ok(Box::new(
                VirtioConsolePciUnit::new(ctx.id.as_str(), config.host, config.iommu)
                    .with_irq_route(config.irq_domain, config.stream_id),
            ))
        })
        .build()
}

rhetsim_kit::register_component!(
    virtio_console_pci_class,
    VIRTIO_CONSOLE_PCI_CLASS_REGISTRATION
);
