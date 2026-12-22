//! CK conformance suite for the DPU Sapphire composite endpoint.

use rhetsim_component_conformance::Conformance;
use rhetsim_core::dma_port::DmaPortGuestMem;
use rhetsim_core::error::{RhetError, RhetResult};
use rhetsim_core::irq::{MsiDesc, MsiSender};
use rhetsim_core::mem::GuestMem;
use rhetsim_core::unit::{unit_capabilities, Unit, UnitId};
use rhetsim_dpu_sapphire::{
    dpu_class, dpu_doorbell_class, dpu_hostwin_class, dpu_service_class, dpu_soc_class,
};
use rhetsim_kit::backend::timing::FidelityLevel;
use rhetsim_kit::class::{
    ComponentCategory, ComponentClass, ComponentRole, ModelDesc, ModelGuarantees,
};
use rhetsim_kit::ComponentBuildCtx;
use rhetsim_virtio_api::host::{
    PcieEndpointAttach, PcieEndpointAttached, PcieEndpointBuilder, PcieEndpointContext,
    VirtioPciAttach, VirtioPciAttached, VirtioPciHost, VirtioPciHostHandle,
};
use rhetsim_virtio_api::{NullKicker, RxKicker, VirtioBackend};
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
        let end = start
            .checked_add(len)
            .ok_or(RhetError::AddressNotMapped(addr))?;
        let data = self.data.lock().expect("guest lock");
        data.get(start..end)
            .map(|slice| slice.to_vec())
            .ok_or(RhetError::AddressNotMapped(addr))
    }

    fn write_guest(&self, addr: u64, bytes: &[u8]) -> RhetResult<()> {
        let start = addr as usize;
        let end = start
            .checked_add(bytes.len())
            .ok_or(RhetError::AddressNotMapped(addr))?;
        let mut data = self.data.lock().expect("guest lock");
        let slice = data
            .get_mut(start..end)
            .ok_or(RhetError::AddressNotMapped(addr))?;
        slice.copy_from_slice(bytes);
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
    guest: Arc<dyn GuestMem>,
    guest_size: u64,
}

impl TestPciHost {
    fn new() -> Arc<Self> {
        let guest = TestGuest::new(0x1_0000);
        Arc::new(Self {
            guest: guest as Arc<dyn GuestMem>,
            guest_size: 0x1_0000,
        })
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
        _program: Arc<dyn rhetsim_core::iommu::IommuProgram>,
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
        let _functions = build(&context)?;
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
        "conformance-pci-host"
    }
}

unit_capabilities! {
    TestHostUnit {
        shared<VirtioPciHostHandle>: |this| {
            Some(Arc::new(VirtioPciHostHandle(
                Arc::clone(&this.host) as Arc<dyn VirtioPciHost>,
            )))
        },
    }
}

fn test_host_class(host: Arc<TestPciHost>) -> ComponentClass {
    ComponentClass::builder("conformance-pci-host", ComponentCategory::Bus)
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

#[test]
fn dpu_sapphire_conformance() {
    let host = TestPciHost::new();
    Conformance::new(dpu_class().expect("DPU class"))
        .config(serde_json::json!({"host": "host0"}))
        .companion("host0", test_host_class(host), serde_json::json!({}))
        .catalog_class(dpu_soc_class().expect("DPU soc class"))
        .catalog_class(dpu_service_class().expect("DPU service class"))
        .catalog_class(dpu_doorbell_class().expect("DPU doorbell class"))
        .catalog_class(dpu_hostwin_class().expect("DPU hostwin class"))
        .catalog_class(rhetsim_cpu_riscv::riscv_cpu_class().expect("RISC-V CPU class"))
        .catalog_class(rhetsim_mem_dram::dram_class().expect("DRAM class"))
        .catalog_class(rhetsim_mem_sram::sram_class().expect("SRAM class"))
        .catalog_class(rhetsim_intc_clint::clint_class().expect("CLINT class"))
        .catalog_class(rhetsim_intc_plic::plic_class().expect("PLIC class"))
        .catalog_class(rhetsim_io_uart::uart_class().expect("UART class"))
        .case("child_domain_units", |platform| {
            let child_path = rhetsim_kit::DomainPath::new("dev0");
            let child = platform
                .platform()
                .domain(&child_path)
                .ok_or("DPU child domain missing")?;
            for id in ["dev0.soc0", "dev0.service0", "dev0.doorbell0"] {
                if child.units.get(&UnitId::new(id)).is_none() {
                    return Err(format!("DPU child unit '{id}' missing"));
                }
            }
            Ok(())
        })
        .run_with_evidence()
        .assert_ok();
}
