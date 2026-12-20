//! Shared CLI subprocess and boot-endpoint helpers for domain tests.

use super::*;
use crate::fixtures::ACTIVE_CHILD_BOOT;

pub(crate) fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

pub(crate) fn temp_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rhetsim-domains-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

pub(crate) fn fixture(name: &str, contents: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = temp_dir().join(format!("{name}-{id}.toml"));
    std::fs::write(&path, contents).expect("write fixture");
    path
}

pub(crate) fn run(args: &[&str]) -> Output {
    Command::new(support::cli_bin())
        .args(args)
        .output()
        .expect("run rhetsim")
}

pub(crate) fn two_hart_child_manifest() -> String {
    ACTIVE_CHILD_BOOT
        .replace("num_harts = 1", "num_harts = 2")
        .replace("num_contexts = 2", "num_contexts = 4")
        .replace(
            "initiators = [\"cpu0\"]",
            "initiators = [\"cpu0\", \"cpu1\"]",
        )
        .replace(
            "[[domains.buses]]\nkind = \"mem\"",
            "[[domains.units]]\nid = \"cpu1\"\nkind = \"rhetsim-cpu-riscv\"\n\
             [domains.units.config]\nmem_base = 0x90000000\n\n\
             [[domains.buses]]\nkind = \"mem\"",
        )
}

pub(crate) fn rv_lui(rd: u32, imm20: u32) -> u32 {
    (imm20 << 12) | (rd << 7) | 0x37
}

pub(crate) fn rv_addi(rd: u32, rs1: u32, imm: i32) -> u32 {
    (((imm as u32) & 0xfff) << 20) | (rs1 << 15) | (rd << 7) | 0x13
}

pub(crate) fn rv_store(opcode_funct3: u32, rs2: u32, rs1: u32, imm: i32) -> u32 {
    let imm = imm as u32;
    (((imm >> 5) & 0x7f) << 25)
        | (rs2 << 20)
        | (rs1 << 15)
        | (opcode_funct3 << 12)
        | ((imm & 0x1f) << 7)
        | 0x23
}

pub(crate) fn endpoint_firmware(marker: &[u8], finisher: u32) -> Vec<u8> {
    let mut words = vec![
        rv_lui(5, 0x10000), // x5 = UART base 0x10000000
        rv_lui(6, 0x100),   // x6 = SiFive test base 0x100000
    ];
    for &byte in marker {
        words.push(rv_addi(10, 0, i32::from(byte)));
        words.push(rv_store(0, 10, 5, 0)); // sb x10, 0(x5)
    }
    words.push(rv_lui(11, finisher >> 12));
    words.push(rv_addi(11, 11, (finisher & 0xfff) as i32));
    words.push(rv_store(2, 11, 6, 0)); // sw x11, 0(x6)
    words.push(0x0000_006f); // j .
    words
        .into_iter()
        .flat_map(|word| word.to_le_bytes())
        .collect()
}

pub(crate) fn write_endpoint_manifest(dir: &Path, firmware: &[u8]) {
    std::fs::create_dir_all(dir).expect("create endpoint dir");
    std::fs::write(dir.join("fw.bin"), firmware).expect("write firmware");
    std::fs::write(
        dir.join("manifest.toml"),
        r#"name = "baremetal-finish"

[boot]
firmware = "fw.bin"
firmware_addr = 0x80000000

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
cpu_type = "rhetsim-rv64imac"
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
"#,
    )
    .expect("write manifest");
}
