use rhetsim_core::error::RhetResult;
use rhetsim_core::irq::IrqLine;
use rhetsim_core::irq::IrqSink;
use rhetsim_kit::irq::*;
use std::sync::Arc;
use std::sync::Mutex;

#[derive(Default)]
struct RecordingSink {
    raised: Mutex<Vec<u32>>,
    lowered: Mutex<Vec<u32>>,
}

impl IrqSink for RecordingSink {
    fn raise(&self, irq_num: u32) -> RhetResult<()> {
        self.raised.lock().expect("raised").push(irq_num);
        Ok(())
    }

    fn lower(&self, irq_num: u32) -> RhetResult<()> {
        self.lowered.lock().expect("lowered").push(irq_num);
        Ok(())
    }

    fn irq_count(&self) -> u32 {
        32
    }
}

#[test]
fn raise_forwards_and_set_deduplicates() {
    let sink = Arc::new(RecordingSink::default());
    let irq = IrqOutput::new(Some(IrqLine::new(sink.clone(), 7)));
    irq.raise().expect("raise");
    irq.raise().expect("raise again");
    assert_eq!(*sink.raised.lock().expect("raised"), vec![7, 7]);
    assert!(!irq.set(true).expect("already raised"));
    assert!(irq.set(false).expect("lower"));
    assert!(!irq.set(false).expect("already lowered"));
    assert_eq!(*sink.lowered.lock().expect("lowered"), vec![7]);
    assert_eq!(irq.irq_num(), Some(7));
}
