use rhetsim_dbg::debugger::*;

#[test]
fn test_breakpoint_add_remove() {
    let mut session = DebugSession::new();
    assert!(session.add_breakpoint(0x1000));
    assert!(session.add_breakpoint(0x2000));
    assert!(!session.add_breakpoint(0x1000)); // duplicate
    assert!(session.has_breakpoint(0x1000));
    assert!(session.has_breakpoint(0x2000));
    assert!(!session.has_breakpoint(0x3000));
    assert_eq!(session.breakpoints().len(), 2);

    assert!(session.remove_breakpoint(0x1000));
    assert!(!session.has_breakpoint(0x1000));
    assert!(!session.remove_breakpoint(0x9999));

    session.clear_breakpoints();
    assert!(session.breakpoints().is_empty());
}

#[test]
fn test_format_memory() {
    let data: Vec<u8> = (0x41..=0x50).collect(); // 'A'..'P'
    let formatted = DebugSession::format_memory(0x1000, &data);
    assert!(formatted.contains("00001000:"));
    assert!(formatted.contains("41 "));
    assert!(formatted.contains("|ABCDEFGH"));
}

#[test]
fn test_format_regs() {
    let mut regs = [0u64; 32];
    regs[1] = 0xDEAD;
    regs[10] = 42;
    let formatted = DebugSession::format_regs_rv64(&regs, 0x8000_0000);
    assert!(formatted.contains("pc  = 0x0000000080000000"));
    assert!(formatted.contains("ra"));
    assert!(formatted.contains("a0"));
    assert!(formatted.contains("0x000000000000dead"));
    assert!(formatted.contains("0x000000000000002a"));
}
