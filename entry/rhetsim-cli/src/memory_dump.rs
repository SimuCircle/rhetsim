//! Guest memory dump option parsing and output.

use crate::cli;
use crate::cli::args::ParsedArgs;
use rhetsim_core::host::HostMemory;
use tracing::{info, warn};

/// Parse repeatable `--dump-mem ADDR:LEN` options; values are hexadecimal and
/// may carry a `0x` prefix.
pub(crate) fn parse_mem_dumps(parsed: &ParsedArgs) -> Result<Vec<(u64, usize)>, cli::CliError> {
    parsed
        .str_all("--dump-mem")
        .iter()
        .map(|spec| parse_mem_dump_spec(spec))
        .collect()
}

/// Parse repeatable `--dump-mem-bin ADDR:LEN:PATH` options; the path names a
/// file that receives the raw guest DRAM bytes at exit.
pub(crate) fn parse_mem_bin_dumps(
    parsed: &ParsedArgs,
) -> Result<Vec<(u64, usize, String)>, cli::CliError> {
    parsed
        .str_all("--dump-mem-bin")
        .into_iter()
        .map(|spec| {
            let mut parts = spec.splitn(3, ':');
            let (Some(addr), Some(len), Some(path)) = (parts.next(), parts.next(), parts.next())
            else {
                return Err(cli::CliError::usage(format!(
                    "invalid --dump-mem-bin '{spec}' (want ADDR:LEN:PATH)"
                )));
            };
            let (addr, len) = parse_mem_dump_spec(&format!("{addr}:{len}"))?;
            Ok((addr, len, path.to_string()))
        })
        .collect()
}

fn parse_mem_dump_spec(spec: &str) -> Result<(u64, usize), cli::CliError> {
    let Some((addr, len)) = spec.split_once(':') else {
        return Err(cli::CliError::usage(format!(
            "invalid --dump-mem '{spec}' (want ADDR:LEN)"
        )));
    };
    let parse = |value: &str| -> Result<u64, cli::CliError> {
        let value = value.trim();
        let digits = value
            .strip_prefix("0x")
            .or_else(|| value.strip_prefix("0X"))
            .unwrap_or(value);
        u64::from_str_radix(digits, 16)
            .map_err(|_| cli::CliError::usage(format!("invalid hex value '{value}' in --dump-mem")))
    };
    Ok((parse(addr)?, parse(len)? as usize))
}

/// Hex-dump guest memory ranges through the DRAM unit at exit.
pub(crate) fn dump_guest_memory(dram: &dyn HostMemory, base: u64, ranges: &[(u64, usize)]) {
    for &(addr, len) in ranges {
        let Some(offset) = addr.checked_sub(base) else {
            warn!(target: "boot", "dump range 0x{addr:X} is below DRAM base 0x{base:X}");
            continue;
        };
        let mut buf = vec![0u8; len];
        if let Err(err) = dram.read_bytes(offset, &mut buf) {
            warn!(target: "boot", "dump of 0x{addr:X}+0x{len:X} failed: {err}");
            continue;
        }
        info!(
            target: "boot",
            "memory dump 0x{:X}..0x{:X}:", addr, addr + len as u64
        );
        for (line, chunk) in buf.chunks(16).enumerate() {
            let mut hex = String::with_capacity(chunk.len() * 3);
            for byte in chunk {
                use std::fmt::Write as _;
                let _ = write!(hex, "{byte:02x} ");
            }
            info!(
                target: "boot",
                "  {:08X}: {}", addr + (line * 16) as u64, hex.trim_end()
            );
        }
    }
}

/// Write raw guest DRAM ranges to files at exit.
pub(crate) fn dump_guest_memory_bin(
    dram: &dyn HostMemory,
    base: u64,
    ranges: &[(u64, usize, String)],
) {
    for (addr, len, path) in ranges {
        let Some(offset) = addr.checked_sub(base) else {
            warn!(target: "boot", "binary dump range 0x{addr:X} is below DRAM base 0x{base:X}");
            continue;
        };
        let mut buf = vec![0u8; *len];
        if let Err(err) = dram.read_bytes(offset, &mut buf) {
            warn!(target: "boot", "binary dump of 0x{addr:X}+0x{len:X} failed: {err}");
            continue;
        }
        match std::fs::write(path, &buf) {
            Ok(()) => info!(
                target: "boot",
                "binary memory dump 0x{:X}..0x{:X} -> {}", addr, addr + *len as u64, path
            ),
            Err(err) => warn!(target: "boot", "writing binary dump '{path}' failed: {err}"),
        }
    }
}
