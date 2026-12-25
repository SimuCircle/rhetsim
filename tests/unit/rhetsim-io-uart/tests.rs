use rhetsim_io_uart::uart_regs::IER;
use rhetsim_io_uart::uart_regs::IIR;
use rhetsim_io_uart::uart_regs::LSR;
use rhetsim_io_uart::uart_regs::MCR;
use rhetsim_io_uart::uart_regs::MSR;
use rhetsim_io_uart::uart_regs::RBR;
use rhetsim_io_uart::uart_regs::THR;
use rhetsim_io_uart::*;
use rhetsim_kit::error::RhetResult;
use rhetsim_kit::mem::MemAccessSize;
use rhetsim_kit::prelude::MemTarget;
use rhetsim_kit::rhetsim_core::irq::IrqLine;
use rhetsim_kit::rhetsim_core::irq::IrqSink;
use rhetsim_kit::unit::Unit;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::sync::Arc;

#[test]
fn uart_write_and_read() {
    let uart = Uart::new("uart0");

    uart.write(THR, MemAccessSize::U8, b'H' as u64).unwrap();
    uart.write(THR, MemAccessSize::U8, b'i' as u64).unwrap();

    let lsr = uart.read(LSR, MemAccessSize::U8).unwrap();
    assert_eq!(lsr, LSR_RESET as u64);

    let out = uart.take_output();
    assert_eq!(out, b"Hi");
}

#[test]
fn uart_reset_clears_output() {
    let mut uart = Uart::new("uart0");
    uart.write(THR, MemAccessSize::U8, b'X' as u64).unwrap();
    assert_eq!(uart.take_output(), b"X");

    Unit::reset(&mut uart).unwrap();
    assert!(uart.take_output().is_empty());
}

#[test]
fn loopback_reflects_mcr_into_msr() {
    let uart = Uart::new("uart0");
    // The 8250 autoconfig loopback test: LOOP|OUT2|RTS -> 0x90.
    uart.write(
        MCR,
        MemAccessSize::U8,
        (MCR_LOOP | MCR_OUT2 | MCR_RTS) as u64,
    )
    .unwrap();
    assert_eq!(uart.read(MSR, MemAccessSize::U8).unwrap() & 0xF0, 0x90);
    // Leaving loopback restores a zero modem status.
    uart.write(MCR, MemAccessSize::U8, 0).unwrap();
    assert_eq!(uart.read(MSR, MemAccessSize::U8).unwrap(), 0);
}

struct MockSink {
    asserted: AtomicBool,
}

impl MockSink {
    fn new() -> Self {
        Self {
            asserted: AtomicBool::new(false),
        }
    }
}

impl IrqSink for MockSink {
    fn raise(&self, _irq_num: u32) -> RhetResult<()> {
        self.asserted.store(true, Ordering::Relaxed);
        Ok(())
    }
    fn lower(&self, _irq_num: u32) -> RhetResult<()> {
        self.asserted.store(false, Ordering::Relaxed);
        Ok(())
    }
    fn irq_count(&self) -> u32 {
        1
    }
}

#[test]
fn uart_irq_line_rx() {
    let uart = Uart::new("uart0");
    let sink = Arc::new(MockSink::new());
    uart.set_irq_line(IrqLine::new(sink.clone(), 10));

    uart.write(IER, MemAccessSize::U8, IER_RDI as u64).unwrap();
    assert!(!sink.asserted.load(Ordering::Relaxed));

    uart.push_input(b"X");
    assert!(sink.asserted.load(Ordering::Relaxed));
    assert_eq!(uart.read(IIR, MemAccessSize::U8).unwrap(), IIR_RDA as u64);

    assert_eq!(uart.read(RBR, MemAccessSize::U8).unwrap(), b'X' as u64);
    assert!(!sink.asserted.load(Ordering::Relaxed));
}

#[test]
fn uart_irq_line_thre() {
    let uart = Uart::new("uart0");
    let sink = Arc::new(MockSink::new());
    uart.set_irq_line(IrqLine::new(sink.clone(), 10));

    uart.write(IER, MemAccessSize::U8, IER_THRI as u64).unwrap();
    assert!(sink.asserted.load(Ordering::Relaxed));
    assert_eq!(uart.read(IIR, MemAccessSize::U8).unwrap(), IIR_THRE as u64);

    uart.write(IER, MemAccessSize::U8, 0).unwrap();
    assert!(!sink.asserted.load(Ordering::Relaxed));
    assert_eq!(uart.read(IIR, MemAccessSize::U8).unwrap(), IIR_NONE as u64);
}

#[test]
fn thre_interrupt_clears_on_iir_read_and_rearms_on_thr_write() {
    let uart = Uart::new("uart0");
    let sink = Arc::new(MockSink::new());
    uart.set_irq_line(IrqLine::new(sink.clone(), 10));

    uart.write(IER, MemAccessSize::U8, IER_THRI as u64).unwrap();
    assert!(sink.asserted.load(Ordering::Relaxed));
    assert_eq!(uart.read(IIR, MemAccessSize::U8).unwrap(), IIR_THRE as u64);
    assert!(
        !sink.asserted.load(Ordering::Relaxed),
        "reading IIR must clear the THRE interrupt"
    );
    assert_eq!(uart.read(IIR, MemAccessSize::U8).unwrap(), IIR_NONE as u64);

    // Writing THR re-arms the THRE interrupt once the byte is sent.
    uart.write(THR, MemAccessSize::U8, b'x' as u64).unwrap();
    assert!(sink.asserted.load(Ordering::Relaxed));
    assert_eq!(uart.read(IIR, MemAccessSize::U8).unwrap(), IIR_THRE as u64);
    assert!(!sink.asserted.load(Ordering::Relaxed));
}

#[test]
fn uart_wake_hook_fires_on_irq_change() {
    use std::sync::atomic::AtomicUsize;

    let uart = Uart::new("uart0");
    let sink = Arc::new(MockSink::new());
    uart.set_irq_line(IrqLine::new(sink, 10));
    let count = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&count);
    uart.set_wake_hook(Some(Arc::new(move || {
        counter.fetch_add(1, Ordering::Relaxed);
    })));

    uart.write(IER, MemAccessSize::U8, IER_RDI as u64).unwrap();
    let before = count.load(Ordering::Relaxed);
    uart.push_input(b"Z");
    assert!(count.load(Ordering::Relaxed) > before);

    let before = count.load(Ordering::Relaxed);
    uart.read(RBR, MemAccessSize::U8).unwrap();
    assert!(count.load(Ordering::Relaxed) > before);
    uart.set_wake_hook(None);
}

struct RecordingTrace {
    events: std::sync::Mutex<Vec<rhetsim_kit::TraceEvent>>,
}

impl rhetsim_kit::TraceSink for RecordingTrace {
    fn emit(&self, event: rhetsim_kit::TraceEvent) {
        self.events.lock().unwrap().push(event);
    }
}

#[test]
fn uart_input_and_output_queues_are_bounded() {
    let uart = Uart::new("uart0");
    let sink = Arc::new(RecordingTrace {
        events: std::sync::Mutex::new(Vec::new()),
    });
    uart.set_trace(rhetsim_kit::Trace::with_sink(
        "rhetsim-io-uart",
        sink.clone(),
    ));

    let mut input = vec![0x41u8; UART_QUEUE_CAPACITY];
    input.extend_from_slice(&[0x42; 4]);
    uart.push_input(&input);
    let mut read = 0usize;
    let mut saw_extra = false;
    while uart.has_input() {
        let byte = uart.read(RBR, MemAccessSize::U8).unwrap();
        if byte == 0x42 {
            saw_extra = true;
        }
        read += 1;
    }
    assert_eq!(read, UART_QUEUE_CAPACITY);
    assert!(!saw_extra, "bytes beyond the queue cap must be dropped");

    for _ in 0..=UART_QUEUE_CAPACITY {
        uart.write(THR, MemAccessSize::U8, b'x' as u64).unwrap();
    }
    assert_eq!(uart.take_output().len(), UART_QUEUE_CAPACITY);
    let events = sink.events.lock().unwrap();
    assert!(
        events
            .iter()
            .any(|event| event.message.contains("rx push") && event.message.contains("dropped=4")),
        "missing RX drop diagnostic: {events:?}"
    );
    assert!(
        events.iter().any(|event| event.message.contains("tx drop")),
        "missing TX drop diagnostic: {events:?}"
    );
}
