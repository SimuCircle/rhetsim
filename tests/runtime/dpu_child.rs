//! Step 6: DPU composite child domain contains real units and is driven by
//! the unified Scheduler free-running scope, with Off/On power semantics.

#[path = "../support/mod.rs"]
mod support;

use rhetsim_core::backend::timing::FidelityLevel;
use rhetsim_core::dma_port::DmaPortGuestMem;
use rhetsim_core::error::{RhetError, RhetResult};
use rhetsim_core::iommu::IommuProgram;
use rhetsim_core::irq::{MsiDesc, MsiSender};
use rhetsim_core::mem::GuestMem;
use rhetsim_core::unit::{Unit, UnitId};
use rhetsim_kit::class::{ComponentCategory, ComponentClass};
use rhetsim_kit::{ComponentBuildCtx, ComponentCatalog, ComponentRole, ModelDesc, ModelGuarantees};
use rhetsim_manifest::{load_from_str, ManifestDocument};
use rhetsim_pci::PciFunction;
use rhetsim_virtio as _;
use rhetsim_virtio_api::host::{
    PcieEndpointAttach, PcieEndpointAttached, PcieEndpointBuilder, PcieEndpointContext,
    VirtioPciAttach, VirtioPciAttached, VirtioPciHost, VirtioPciHostHandle,
};
use rhetsim_virtio_api::{NullKicker, RxKicker, VirtioBackend};
use rhetsim_virtio_net as _;
use std::path::Path;
use std::sync::{Arc, Mutex};

struct TestGuest {
    data: Mutex<Vec<u8>>,
}

impl TestGuest {
    fn new(size: usize) -> Arc<Self> {
        Arc::new(Self {
            data: Mutex::new(vec![0u8; size]),
        })
    }
}

impl GuestMem for TestGuest {
    fn read_guest(&self, addr: u64, len: usize) -> RhetResult<Vec<u8>> {
        let start = addr as usize;
        let end = start + len;
        let data = self.data.lock().unwrap();
        data.get(start..end)
            .map(|slice| slice.to_vec())
            .ok_or(RhetError::AddressNotMapped(addr))
    }

    fn write_guest(&self, addr: u64, data: &[u8]) -> RhetResult<()> {
        let start = addr as usize;
        let end = start + data.len();
        let mut mem = self.data.lock().unwrap();
        let dst = mem
            .get_mut(start..end)
            .ok_or(RhetError::AddressNotMapped(addr))?;
        dst.copy_from_slice(data);
        Ok(())
    }
}

struct TestMsi;

impl MsiSender for TestMsi {
    fn send_msi(&self, _desc: &MsiDesc) -> RhetResult<()> {
        Ok(())
    }
}

struct TestPciHost {
    functions: Mutex<Vec<Box<dyn PciFunction>>>,
    guest: Arc<dyn GuestMem>,
    guest_size: u64,
}

impl TestPciHost {
    fn new() -> Arc<Self> {
        let guest = TestGuest::new(0x1_0000);
        let size = 0x1_0000;
        Arc::new(Self {
            functions: Mutex::new(Vec::new()),
            guest: guest as Arc<dyn GuestMem>,
            guest_size: size,
        })
    }

    fn control_write(&self, offset: u64, data: &[u8]) -> bool {
        let mut functions = self.functions.lock().unwrap();
        functions
            .first_mut()
            .map(|function| function.mmio_write(offset, data))
            .unwrap_or(false)
    }
}

impl VirtioPciHost for TestPciHost {
    fn prepare_host_io(&self) {}
    fn rx_kicker(&self) -> Arc<dyn RxKicker> {
        Arc::new(NullKicker)
    }
    fn claim_host_stdin(&self) {}
    fn attach_virtio_pci(
        &self,
        _id: &str,
        _backend: Box<dyn VirtioBackend>,
        _attach: &VirtioPciAttach,
    ) -> RhetResult<VirtioPciAttached> {
        Err(RhetError::NotSupported("test host"))
    }
    fn attach_virtio_iommu(
        &self,
        _id: &str,
        _program: Arc<dyn IommuProgram>,
        _attach: &VirtioPciAttach,
    ) -> RhetResult<VirtioPciAttached> {
        Err(RhetError::NotSupported("test host"))
    }
    fn attach_pcie_endpoint(
        &self,
        _id: &str,
        _attach: &PcieEndpointAttach,
        build: PcieEndpointBuilder,
    ) -> RhetResult<PcieEndpointAttached> {
        let context = PcieEndpointContext {
            bdf: (1, 0, 0),
            interrupt_line: 16,
            guest_mem: Arc::new(DmaPortGuestMem::from_guest_mem(Arc::clone(&self.guest))),
            guest_size: self.guest_size,
            msi: Arc::new(TestMsi),
            rx_kicker: Arc::new(NullKicker),
            translation: None,
        };
        let functions = build(&context)?;
        self.functions.lock().unwrap().extend(functions);
        Ok(PcieEndpointAttached {
            bus: 1,
            device: 0,
            function: 0,
            gsi: 16,
        })
    }
}

struct TestHostUnit {
    id: UnitId,
    host: Arc<TestPciHost>,
}

impl Unit for TestHostUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        "test-pci-host"
    }
}

rhetsim_kit::unit::unit_capabilities! {
    TestHostUnit {
        shared<VirtioPciHostHandle>: |this| {
            Some(Arc::new(VirtioPciHostHandle(
                Arc::clone(&this.host) as Arc<dyn VirtioPciHost>,
            )))
        },
    }
}

fn test_host_class(host: Arc<TestPciHost>) -> ComponentClass {
    ComponentClass::builder("test-pci-host", ComponentCategory::Bus)
        .version("0.1.0")
        .roles(&[ComponentRole::Composite])
        .models(&[ModelDesc::new("functional", FidelityLevel::Functional)
            .guarantees(ModelGuarantees::FUNCTIONAL)])
        .unit_factory(move |ctx: &ComponentBuildCtx<'_>| {
            Ok(Box::new(TestHostUnit {
                id: ctx.id.clone(),
                host: Arc::clone(&host),
            }) as Box<dyn Unit>)
        })
        .build()
        .expect("test host class")
}

fn catalog(host: Arc<TestPciHost>) -> ComponentCatalog {
    let mut catalog = ComponentCatalog::new();
    let classes = vec![
        test_host_class(host),
        rhetsim_dpu_sapphire::dpu_class().unwrap(),
        rhetsim_dpu_sapphire::dpu_soc_class().unwrap(),
        rhetsim_dpu_sapphire::dpu_service_class().unwrap(),
        rhetsim_dpu_sapphire::dpu_doorbell_class().unwrap(),
        rhetsim_dpu_sapphire::dpu_hostwin_class().unwrap(),
        rhetsim_cpu_riscv::riscv_cpu_class().unwrap(),
        rhetsim_mem_dram::dram_class().unwrap(),
        rhetsim_mem_sram::sram_class().unwrap(),
        rhetsim_intc_clint::clint_class().unwrap(),
        rhetsim_intc_plic::plic_class().unwrap(),
        rhetsim_io_uart::uart_class().unwrap(),
    ];
    for class in classes {
        catalog.insert(class).expect("insert class");
    }
    catalog
}

#[test]
fn dpu_child_domain_uses_real_units_and_scheduler_power_cycle() {
    let dir = std::env::temp_dir().join(format!("rhetsim-dpu-child-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let firmware = dir.join("loop.bin");
    std::fs::write(&firmware, [0x6f, 0x00, 0x00, 0x00]).expect("write firmware");
    let manifest = format!(
        r#"name = "dpu-child-test"

[[units]]
id = "host0"
kind = "test-pci-host"

[[units]]
id = "dpu"
kind = "rhetsim-dpu-sapphire"
[units.config]
host = "host0"
firmware = "{}"
"#,
        firmware.display()
    );
    let manifest = load_from_str(&manifest).expect("parse manifest");
    let host = TestPciHost::new();
    let mut built = rhetsim_control::execute::build_platform(
        &ManifestDocument::Author(manifest),
        &dir,
        rhetsim_core::checker::CheckerMode::Off,
        None,
        catalog(Arc::clone(&host)),
        None,
        None,
    )
    .expect("build platform");

    // The child domain exists with its real units and memory views.
    let child_path = rhetsim_kit::DomainPath::new("dpu");
    let child = built
        .platform
        .domain(&child_path)
        .expect("DPU child domain");
    for id in [
        "dpu.soc0",
        "dpu.service0",
        "dpu.doorbell0",
        "dpu.dram0",
        "dpu.clint0",
        "dpu.plic0",
        "dpu.uart0",
        "dpu.virtio_sram0",
    ] {
        assert!(
            child.units.get(&UnitId::new(id)).is_some() || child.host_memory.contains_key(id),
            "missing child unit {id}"
        );
    }
    let dram = child
        .host_memory
        .get("dpu.dram0")
        .expect("child DRAM host memory")
        .clone();
    let mut image = [0u8; 4];
    dram.read_bytes(0, &mut image).expect("read firmware");
    assert_eq!(image, [0x6f, 0x00, 0x00, 0x00]);

    // The CPU units are consumed into exactly one free-running Scheduler scope.
    assert_eq!(built.free_running.len(), 1);
    let child_scope = child.execution.scope.expect("child scope");
    assert_eq!(built.free_running[0].0, child_scope);
    assert_eq!(built.free_running[0].1.harts.len(), 4);
    assert_eq!(built.free_running[0].1.platform.num_harts(), 4);
    assert!(built.free_running_lifecycles.contains_key(&child_scope));

    let mut scheduler = rhetsim_runtime::Scheduler::new(1_000_000);
    for (scope_id, spec) in std::mem::take(&mut built.free_running) {
        scheduler.add_scope(scope_id);
        scheduler.attach_free_running(scope_id, spec);
    }
    for (scope_id, lifecycle) in std::mem::take(&mut built.free_running_lifecycles) {
        scheduler.attach_lifecycle(scope_id, lifecycle);
    }
    scheduler.start_scope(child_scope).unwrap();
    scheduler.run_quantum_with_slice(1_000_000, 10_000).unwrap();
    let stats = scheduler
        .free_running_scope(child_scope)
        .and_then(|spec| spec.last_stats.as_ref())
        .expect("stats");
    assert!(stats.steps > 0, "harts executed through the scheduler");

    // Off discards child memory state; On cold-boots and reloads the firmware.
    let dram = built
        .platform
        .domain(&child_path)
        .unwrap()
        .host_memory
        .get("dpu.dram0")
        .unwrap()
        .clone();
    dram.write_bytes(0x10_0000, b"dirty").expect("dirty DRAM");
    scheduler.stop_scope(child_scope).unwrap();
    let mut check = [0u8; 5];
    dram.read_bytes(0x10_0000, &mut check).unwrap();
    assert_eq!(&check, b"\0\0\0\0\0", "Off must discard child state");
    dram.clear().unwrap();
    scheduler.restart_scope(child_scope).unwrap();
    let mut firmware_after = [0u8; 4];
    dram.read_bytes(0, &mut firmware_after).unwrap();
    assert_eq!(
        firmware_after,
        [0x6f, 0x00, 0x00, 0x00],
        "On reloads assets"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn dpu_child_runs_baremetal_firmware_through_scheduler() {
    let firmware_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../../../../software/hetero/firmware/hetero.bin");
    if !firmware_path.is_file() {
        support::skip(
            "dpu_child",
            &format!("firmware asset unavailable: {}", firmware_path.display()),
        );
        return;
    }
    let dir = std::env::temp_dir().join(format!("rhetsim-dpu-fw-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let manifest = format!(
        r#"name = "dpu-child-fw"

[[units]]
id = "host0"
kind = "test-pci-host"

[[units]]
id = "dpu"
kind = "rhetsim-dpu-sapphire"
[units.config]
host = "host0"
firmware = "{}"
"#,
        firmware_path.display()
    );
    let manifest = load_from_str(&manifest).expect("parse manifest");
    let host = TestPciHost::new();
    let mut built = rhetsim_control::execute::build_platform(
        &ManifestDocument::Author(manifest),
        &dir,
        rhetsim_core::checker::CheckerMode::Off,
        None,
        catalog(Arc::clone(&host)),
        None,
        None,
    )
    .expect("build platform");
    let child_path = rhetsim_kit::DomainPath::new("dpu");
    let child_scope = built
        .platform
        .domain(&child_path)
        .expect("child domain")
        .execution
        .scope
        .expect("child scope");
    let dram = built
        .platform
        .domain(&child_path)
        .unwrap()
        .host_memory
        .get("dpu.dram0")
        .expect("child DRAM")
        .clone();
    let mut scheduler = rhetsim_runtime::Scheduler::new(1_000_000);
    for (scope_id, spec) in std::mem::take(&mut built.free_running) {
        scheduler.add_scope(scope_id);
        scheduler.attach_free_running(scope_id, spec);
    }
    for (scope_id, lifecycle) in std::mem::take(&mut built.free_running_lifecycles) {
        scheduler.attach_lifecycle(scope_id, lifecycle);
    }
    scheduler.start_scope(child_scope).unwrap();

    let window_base = 0x100000u64;
    let read_u64 = |offset: u64| -> u64 {
        let mut bytes = [0u8; 8];
        dram.read_bytes(window_base + offset, &mut bytes).unwrap();
        u64::from_le_bytes(bytes)
    };
    let read_u32 = |offset: u64| -> u32 {
        let mut bytes = [0u8; 4];
        dram.read_bytes(window_base + offset, &mut bytes).unwrap();
        u32::from_le_bytes(bytes)
    };
    let mut done = false;
    for _ in 0..50 {
        scheduler.run_quantum_with_slice(1_000_000, 20_000).unwrap();
        if read_u64(0x00) == 0x5253_4f44 {
            done = true;
            break;
        }
    }
    assert!(done, "firmware did not publish DONE");
    for hart in 0..4u64 {
        assert_eq!(read_u64(0x10 + 8 * hart), 1, "hart {hart} slot");
    }

    // Legacy ring: write one ADD request through the shared window and ring
    // the host doorbell; the scheduler-driven inner harts must complete it.
    let mut entry = Vec::new();
    entry.extend_from_slice(&1u64.to_le_bytes()); // op ADD
    entry.extend_from_slice(&7u64.to_le_bytes());
    entry.extend_from_slice(&8u64.to_le_bytes());
    entry.extend_from_slice(&0u64.to_le_bytes());
    dram.write_bytes(window_base + 0x40, &entry).unwrap();
    dram.write_bytes(window_base + 0x34, &1u32.to_le_bytes())
        .unwrap();
    assert!(
        host.control_write(0x08, &0x1234_5678u32.to_le_bytes()),
        "host doorbell write"
    );
    let mut echo = 0u64;
    for _ in 0..50 {
        scheduler.run_quantum_with_slice(1_000_000, 20_000).unwrap();
        echo = read_u64(0x08);
        if echo == 0x1234_5678 && read_u32(0x3c) >= 1 {
            break;
        }
    }
    assert_eq!(echo, 0x1234_5678, "firmware doorbell echo");
    assert!(read_u32(0x3c) >= 1, "completion tail");
    assert_eq!(read_u64(0x240), 15, "add result");
    assert_eq!(read_u64(0x248), 0, "status");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn dpu_child_inner_virtio_bridge_builds_when_bundle_is_provided() {
    let Some(bundle) = std::env::var_os("RHETSIM_INNER_OS_DIR") else {
        support::skip("dpu_child", "RHETSIM_INNER_OS_DIR is not set");
        return;
    };
    let bundle = Path::new(&bundle);
    if !bundle.join("fw_jump.bin").is_file() {
        support::skip(
            "dpu_child",
            &format!("{} is not an inner OS bundle", bundle.display()),
        );
        return;
    }
    let dir = std::env::temp_dir().join(format!("rhetsim-dpu-inner-virtio-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let log = dir.join("inner-uart.log");
    let manifest = format!(
        r#"name = "dpu-child-inner-virtio"

[[units]]
id = "host0"
kind = "test-pci-host"

[[units]]
id = "dpu"
kind = "rhetsim-dpu-sapphire"
[units.config]
host = "host0"
inner_os = "{}"
inner_uart_log = "{}"
virtio_inner = true
"#,
        bundle.display(),
        log.display()
    );
    let manifest = load_from_str(&manifest).expect("parse manifest");
    let host = TestPciHost::new();
    let mut built = rhetsim_control::execute::build_platform(
        &ManifestDocument::Author(manifest),
        &dir,
        rhetsim_core::checker::CheckerMode::Off,
        None,
        catalog(Arc::clone(&host)),
        None,
        None,
    )
    .expect("build platform with inner virtio bridge");
    let child = built
        .platform
        .domain(&rhetsim_kit::DomainPath::new("dpu"))
        .expect("child domain");
    assert!(child.units.get(&UnitId::new("dpu.service0")).is_some());
    assert!(child.units.get(&UnitId::new("dpu.hostwin0")).is_some());
    assert_eq!(host.functions.lock().unwrap().len(), 2);
    let child_scope = child.execution.scope.expect("child scope");
    let mut scheduler = rhetsim_runtime::Scheduler::new(1_000_000);
    for (scope_id, spec) in std::mem::take(&mut built.free_running) {
        scheduler.add_scope(scope_id);
        scheduler.attach_free_running(scope_id, spec);
    }
    for (scope_id, lifecycle) in std::mem::take(&mut built.free_running_lifecycles) {
        scheduler.attach_lifecycle(scope_id, lifecycle);
    }
    scheduler.start_scope(child_scope).unwrap();
    scheduler.run_quantum_with_slice(1_000_000, 10_000).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn dpu_child_inner_os_boots_when_bundle_is_provided() {
    let Some(bundle) = std::env::var_os("RHETSIM_INNER_OS_DIR") else {
        support::skip("dpu_child", "RHETSIM_INNER_OS_DIR is not set");
        return;
    };
    let bundle = Path::new(&bundle);
    if !bundle.join("fw_jump.bin").is_file() {
        support::skip(
            "dpu_child",
            &format!("{} is not an inner OS bundle", bundle.display()),
        );
        return;
    }
    let dir = std::env::temp_dir().join(format!("rhetsim-dpu-inneros-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let log = dir.join("inner-uart.log");
    let manifest = format!(
        r#"name = "dpu-child-inner-os"

[[units]]
id = "host0"
kind = "test-pci-host"

[[units]]
id = "dpu"
kind = "rhetsim-dpu-sapphire"
[units.config]
host = "host0"
inner_os = "{}"
inner_uart_log = "{}"
"#,
        bundle.display(),
        log.display()
    );
    let manifest = load_from_str(&manifest).expect("parse manifest");
    let host = TestPciHost::new();
    let mut built = rhetsim_control::execute::build_platform(
        &ManifestDocument::Author(manifest),
        &dir,
        rhetsim_core::checker::CheckerMode::Off,
        None,
        catalog(Arc::clone(&host)),
        None,
        None,
    )
    .expect("build platform");
    let child_path = rhetsim_kit::DomainPath::new("dpu");
    let child_scope = built
        .platform
        .domain(&child_path)
        .expect("child domain")
        .execution
        .scope
        .expect("child scope");
    let mut scheduler = rhetsim_runtime::Scheduler::new(1_000_000);
    for (scope_id, spec) in std::mem::take(&mut built.free_running) {
        scheduler.add_scope(scope_id);
        scheduler.attach_free_running(scope_id, spec);
    }
    for (scope_id, lifecycle) in std::mem::take(&mut built.free_running_lifecycles) {
        scheduler.attach_lifecycle(scope_id, lifecycle);
    }
    scheduler.start_scope(child_scope).unwrap();
    let mut booted = false;
    for _ in 0..300 {
        scheduler
            .run_quantum_with_slice(1_000_000, 200_000)
            .unwrap();
        let output = std::fs::read(&log).unwrap_or_default();
        if output
            .windows(b"Next Address".len())
            .any(|window| window == b"Next Address")
        {
            booted = true;
            break;
        }
        if scheduler.is_free_running_completed(child_scope) {
            break;
        }
    }
    let output = std::fs::read(&log).unwrap_or_default();
    let text = String::from_utf8_lossy(&output);
    assert!(
        booted,
        "inner OS did not reach the OpenSBI S-mode handoff; log tail:\n{}",
        text.chars()
            .rev()
            .take(2000)
            .collect::<String>()
            .chars()
            .rev()
            .collect::<String>()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn dpu_vf_virtio_net_sets_endpoint_interrupt_line() {
    let dir = std::env::temp_dir().join(format!("rhetsim-dpu-vf-intx-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let firmware = dir.join("loop.bin");
    std::fs::write(&firmware, [0x6f, 0x00, 0x00, 0x00]).expect("write firmware");
    let manifest = format!(
        r#"name = "dpu-vf-intx"

[[units]]
id = "host0"
kind = "test-pci-host"

[[units]]
id = "dpu"
kind = "rhetsim-dpu-sapphire"
[units.config]
host = "host0"
firmware = "{}"
vf_net = "null"
"#,
        firmware.display()
    );
    let manifest = load_from_str(&manifest).expect("parse manifest");
    let host = TestPciHost::new();
    let _built = rhetsim_control::execute::build_platform(
        &ManifestDocument::Author(manifest),
        &dir,
        rhetsim_core::checker::CheckerMode::Off,
        None,
        catalog(Arc::clone(&host)),
        None,
        None,
    )
    .expect("build platform");
    let mut functions = host.functions.lock().unwrap();
    let pf = functions.first_mut().expect("DPU PF function");
    pf.config_write(0x110, 2, 1); // NumVFs
    pf.config_write(0x108, 2, 1); // VF Enable
    assert_eq!(pf.sriov_vf_bdf(0), Some((1, 0, 2)));
    assert_eq!(
        pf.sriov_vf_config_read(0, 0x3c, 1),
        16,
        "VF virtio-net must load the endpoint INTx line"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
