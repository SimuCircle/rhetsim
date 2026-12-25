//! Optional RVV encoding census (`RHETSIM_RVV_CENSUS=<path>`).
//!
//! The K4 coverage work needs to know exactly which vector encodings a guest
//! executes and which ones trap. Recording is opt-in and costs nothing when
//! the variable is unset: the first sighting of each encoding class appends
//! one line to the file. Operand registers are normalized out of the class so
//! a loop counts once; opcode-extension selectors (`vid`/`viota`,
//! `vmv.x.s`/`vcpop`/`vfirst`, zero/sign-extension widths, `vmvNr`) and the
//! unit-stride `lumop/somop` field are kept.

use rhetsim_kit::sync::MutexExt;
use std::collections::HashSet;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

struct Census {
    path: PathBuf,
    hits: HashSet<u64>,
    traps: HashSet<u32>,
}

impl Census {
    fn append(&self, line: &str) {
        if let Ok(mut file) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            let _ = writeln!(file, "{line}");
        }
    }
}

fn census() -> Option<&'static Mutex<Census>> {
    static CENSUS: OnceLock<Option<Mutex<Census>>> = OnceLock::new();
    CENSUS
        .get_or_init(|| {
            let path = std::env::var_os(rhetsim_kit::diag::env::RVV_CENSUS)?;
            if path.is_empty() {
                return None;
            }
            Some(Mutex::new(Census {
                path: PathBuf::from(path),
                hits: HashSet::new(),
                traps: HashSet::new(),
            }))
        })
        .as_ref()
}

/// Encoding class without operand register numbers.
///
/// For ALU forms the `rs1` field (bits 19:15) is the scalar operand for `.vx`
/// and `.vi` forms and `vs1` for `.vv`; it is part of the opcode only for the
/// groups that use it as a selector. For loads/stores bits 24:20 carry the
/// `lumop/somop` constant for unit stride and the stride/index register
/// otherwise, so they are kept only for `mop == 0`.
pub fn class_key(raw: u32) -> u64 {
    let opcode = raw & 0x7f;
    let funct3 = (raw >> 12) & 0x7;
    let rs1 = (raw >> 15) & 0x1f;
    let field = (raw >> 20) & 0x1f;
    let funct6 = (raw >> 26) & 0x3f;
    let vm = (raw >> 25) & 1;
    let mut key =
        u64::from(opcode) | u64::from(funct3) << 8 | u64::from(funct6) << 16 | u64::from(vm) << 24;
    if opcode == 0x57 {
        let selector = match (funct6, funct3) {
            // vmv.x.s/vcpop/vfirst, the zero/sign-extension widths, vid/
            // viota, vmvNr, the FP conversion selectors and the FP unary
            // selectors (vfsqrt/vfrec7/vfrsqrt7/vfclass).
            (0x10, 2) | (0x12, 2) | (0x14, 2) | (0x27, 3) | (0x12, 1) | (0x13, 1) => u64::from(rs1),
            _ => 0,
        };
        key |= selector << 25;
    } else {
        let mop = (raw >> 26) & 0x3;
        let nf = (raw >> 29) & 0x7;
        let selector = if mop == 0 { field } else { 0 };
        key |= u64::from(selector) << 25 | u64::from(mop) << 32 | u64::from(nf) << 34;
    }
    key
}

/// Record the first execution of a vector encoding class.
pub(crate) fn record_hit(raw: u32, pc: u64) {
    let Some(census) = census() else {
        return;
    };
    let key = class_key(raw);
    let mut state = census.lock_or_recover();
    if !state.hits.insert(key) {
        return;
    }
    let line = format!(
        "HIT op=0x{:02x} f3=0x{:x} f6=0x{:02x} vm={} sel=0x{:02x} field=0x{:02x} mop={} nf={} raw=0x{raw:08x} pc=0x{pc:x}",
        raw & 0x7f,
        (raw >> 12) & 0x7,
        (raw >> 26) & 0x3f,
        (raw >> 25) & 1,
        (raw >> 15) & 0x1f,
        (raw >> 20) & 0x1f,
        (raw >> 26) & 0x3,
        (raw >> 29) & 0x7,
    );
    state.append(&line);
}

/// Record the first illegal-encoding trap for a vector instruction word.
pub(crate) fn record_trap(raw: u32, pc: u64) {
    let Some(census) = census() else {
        return;
    };
    let mut state = census.lock_or_recover();
    if !state.traps.insert(raw) {
        return;
    }
    let line = format!("TRAP raw=0x{raw:08x} pc=0x{pc:x}");
    state.append(&line);
}
