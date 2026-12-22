//! P3 Fixture C: a same-ISA CPU profile registered through a test catalog.
//!
//! The synthetic profile is not part of the production `RiscvCpuType` enum:
//! it is added to the component-owned profile table, and the class's config
//! validation, system describer and CPU factory all read that same table.

use rhetsim_control::execute::build_platform;
use rhetsim_control::{RunOptions, SchedulerRuntime, SessionRuntime};
use rhetsim_core::checker::CheckerMode;
use rhetsim_core::host::{ExitKind, ExitRequest};
use rhetsim_core::sync::MutexExt;
use rhetsim_core::unit::UnitId;
use rhetsim_cpu_riscv::{
    riscv_cpu_class_with_profiles, RiscvCpuProfile, RiscvCpuType, RiscvProfileTable,
};
use rhetsim_kit::{ComponentCatalog, DomainPath};
use rhetsim_manifest::{load_from_str, DomainView, Expander, ManifestDocument, Validator};
use rhetsim_realizer::system_desc::{generate_dtb_tree, SystemDtbOptions};
use rhetsim_realizer::{plan_boot_assets, validate_boot_requirements};
use std::path::PathBuf;

const PROFILE_NAME: &str = "rhetsim-rv64-test";
const PROFILE_DTS_ISA: &str = "rv64imac_zicsr_zifencei_rhetsim_test";

const MANIFEST: &str = r#"name = "profile-soc"

[boot]
firmware = "fw.bin"
firmware_addr = 0x80000000
kernel = "kernel.bin"

[[units]]
id = "dram0"
kind = "rhetsim-mem-dram"
[units.config]
base = 0x80000000
size_mb = 16

[[units]]
id = "clint0"
kind = "rhetsim-intc-clint"
[units.config]
base = 0x02000000
num_harts = 1

[[units]]
id = "plic0"
kind = "rhetsim-intc-plic"
[units.config]
base = 0x0c000000
num_sources = 64
num_contexts = 2

[[units]]
id = "cpu0"
kind = "rhetsim-cpu-riscv"
[units.config]
cpu_type = "rhetsim-rv64-test"
mem_base = 0x80000000

[[units]]
id = "uart0"
kind = "rhetsim-io-uart"
[units.config]
base = 0x10000000

[[units]]
id = "test0"
kind = "rhetsim-misc-sifive-test"
[units.config]
base = 0x00100000

[[buses]]
kind = "mem"
id = "sys-bus"
initiators = ["cpu0"]
targets = [
  { unit = "dram0", base = 0x80000000, size = 16777216 },
  { unit = "clint0", base = 0x02000000, size = 65536 },
  { unit = "plic0", base = 0x0c000000, size = 4194304 },
  { unit = "uart0", base = 0x10000000, size = 4096 },
  { unit = "test0", base = 0x00100000, size = 4096 },
]
"#;

fn temp_dir(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "rhetsim-cpu-profiles-{tag}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn profile_table() -> RiscvProfileTable {
    let baseline = RiscvCpuType::Virt.profile();
    let synthetic = RiscvCpuProfile::new(
        PROFILE_NAME,
        PROFILE_DTS_ISA,
        RiscvCpuType::Virt,
        baseline.implemented,
    )
    .with_aliases(&["rv64-test"])
    .with_summary("synthetic same-ISA test profile");
    RiscvProfileTable::builtin().with_profile(synthetic)
}

fn catalog() -> ComponentCatalog {
    let mut catalog = ComponentCatalog::new();
    catalog
        .insert(riscv_cpu_class_with_profiles(profile_table()).expect("CPU class"))
        .expect("insert CPU");
    catalog
        .insert(rhetsim_mem_dram::dram_class().expect("DRAM class"))
        .expect("insert DRAM");
    catalog
        .insert(rhetsim_intc_clint::clint_class().expect("CLINT class"))
        .expect("insert CLINT");
    catalog
        .insert(rhetsim_intc_plic::plic_class().expect("PLIC class"))
        .expect("insert PLIC");
    catalog
        .insert(rhetsim_io_uart::uart_class().expect("UART class"))
        .expect("insert UART");
    catalog
        .insert(rhetsim_misc_sifive_test::sifive_test_class().expect("SiFive test class"))
        .expect("insert SiFive test");
    catalog
}

fn rv_lui(rd: u32, imm20: u32) -> u32 {
    (imm20 << 12) | (rd << 7) | 0x37
}

fn rv_addi(rd: u32, rs1: u32, imm: i32) -> u32 {
    (((imm as u32) & 0xfff) << 20) | (rs1 << 15) | (rd << 7) | 0x13
}

fn rv_store(funct3: u32, rs2: u32, rs1: u32, imm: i32) -> u32 {
    let imm = imm as u32;
    (((imm >> 5) & 0x7f) << 25)
        | (rs2 << 20)
        | (rs1 << 15)
        | (funct3 << 12)
        | ((imm & 0x1f) << 7)
        | 0x23
}

fn firmware(marker: &[u8]) -> Vec<u8> {
    let mut words = vec![
        rv_lui(5, 0x10000), // x5 = UART base 0x10000000
        rv_lui(6, 0x100),   // x6 = SiFive test base 0x100000
    ];
    for &byte in marker {
        words.push(rv_addi(10, 0, i32::from(byte)));
        words.push(rv_store(0, 10, 5, 0)); // sb x10, 0(x5)
    }
    words.push(rv_lui(11, 0x5));
    words.push(rv_addi(11, 11, 0x555)); // 0x5555 poweroff
    words.push(rv_store(2, 11, 6, 0)); // sw x11, 0(x6)
    words.push(0x0000_006f); // j .
    words
        .into_iter()
        .flat_map(|word| word.to_le_bytes())
        .collect()
}

#[test]
fn synthetic_same_isa_profile_runs_end_to_end() {
    let dir = temp_dir("end-to-end");
    let marker = b"RV64_TEST_PROFILE_OK\n";
    std::fs::write(dir.join("fw.bin"), firmware(marker)).expect("write firmware");
    std::fs::write(dir.join("kernel.bin"), [0u8; 4]).expect("write kernel placeholder");
    let manifest = load_from_str(MANIFEST).expect("parse manifest");
    let catalog = catalog();

    let cpu_class = catalog.get("rhetsim-cpu-riscv").expect("CPU class");
    assert!(cpu_class.profiles.iter().any(|p| p.name == PROFILE_NAME));
    assert!(cpu_class
        .validate_config_value(&serde_json::json!({"cpu_type": PROFILE_NAME}))
        .is_ok());
    assert!(cpu_class
        .validate_config_value(&serde_json::json!({"cpu_type": "nope"}))
        .is_err());

    let report = Validator::new()
        .validate_with_catalog(&manifest, &catalog)
        .expect("validate");
    assert!(report.is_ok(), "{:?}", report.errors);

    let expanded = Expander::new()
        .expand_with_catalog(&manifest, &catalog)
        .expect("expand");
    validate_boot_requirements(&DomainView::root(&expanded).expect("root view"), &catalog)
        .expect("boot requirements");
    let plan = plan_boot_assets(&expanded, &dir, &catalog).expect("boot plan");
    let root = plan.domain(&DomainPath::root()).expect("root plan");
    assert!(root.runnable, "{:?}", root.reason);
    assert!(root.dtb_generated, "root should generate a DTB");

    let dtb = generate_dtb_tree(
        &manifest,
        &catalog,
        &SystemDtbOptions {
            model: None,
            bootargs: None,
            initrd: None,
        },
    )
    .expect("generate DTB");
    let cpu = dtb.find("/cpus/cpu@0").expect("CPU node");
    assert_eq!(cpu.string("riscv,isa"), Some(PROFILE_DTS_ISA));

    let built = build_platform(
        &ManifestDocument::Author(manifest),
        &dir,
        CheckerMode::Off,
        None,
        catalog,
        None,
        None,
    )
    .expect("realize platform");
    let options = RunOptions {
        run_time_ns: 10_000,
        quantum_ns: 1_000,
        steps: None,
        free_running_max_steps: None,
        max_reboots: 0,
        checker_mode: CheckerMode::Off,
        timeline: None,
    };
    let mut runtime = SchedulerRuntime::new(built, &options, 0);
    runtime.start().expect("start scopes");
    runtime.step(10_000).expect("step platform");

    assert_eq!(
        runtime.built().take_exit_request(),
        Some(ExitRequest {
            kind: ExitKind::PowerOff,
            code: None,
        })
    );
    let uart = runtime
        .built()
        .platform
        .root()
        .units
        .get(&UnitId::new("uart0"))
        .expect("UART unit");
    let console = {
        let guard = uart.lock_or_recover();
        guard
            .capability_owned::<rhetsim_kit::unit::ConsoleIoCapability>()
            .expect("UART console")
    };
    assert_eq!(console.take_output(), marker);
    drop(runtime);
    let _ = std::fs::remove_dir_all(&dir);
}
