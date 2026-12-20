use rhetsim_cpu_x86::uart::*;

#[test]
fn loopback_scratch_and_thre() {
    let mut uart = Serial8250::new();
    // IER scratch test.
    uart.write(1, 0x0f);
    assert_eq!(uart.read(1), 0x0f);
    uart.write(1, 0);
    assert_eq!(uart.read(1), 0);

    // MCR loopback drives CTS/DCD.
    uart.write(4, UART_MCR_LOOP | 0x0a);
    assert_eq!(uart.read(6) & 0xf0, 0x90);

    // Loopback data does not reach the output.
    uart.write(0, b'X');
    assert_eq!(uart.read(5) & 0x01, 0x01);
    assert_eq!(uart.read(0), b'X');
    assert!(uart.output().is_empty());

    // Normal transmit raises THRE when enabled (OUT2 routes the IRQ).
    uart.write(4, 0x0b);
    uart.write(1, UART_IER_THRI);
    assert!(uart.irq_asserted());
    uart.write(0, b'A');
    assert_eq!(uart.output(), b"A");
    let iir = uart.read(2);
    assert_eq!(iir & 0x0f, 0x02);
    assert!(!uart.irq_asserted());
}
