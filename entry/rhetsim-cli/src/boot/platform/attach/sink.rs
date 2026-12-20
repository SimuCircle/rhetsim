//! Console sink writer for root and child free-running scopes.

use super::super::*;
use rhetsim_core::sync::MutexExt;

/// Console writer that tees engine-drained UART bytes into the platform
/// output buffers and the configured log/stdout sink.
struct ChildSink {
    index: usize,
    child_sink: Option<SharedSink>,
    root_sink: SharedSink,
}

pub(super) struct SinkWriter {
    buffers: Arc<Mutex<OutputBuffers>>,
    target: SharedSink,
    child: Option<ChildSink>,
}

impl SinkWriter {
    pub(super) fn root(buffers: Arc<Mutex<OutputBuffers>>, target: SharedSink) -> Self {
        Self {
            buffers,
            target,
            child: None,
        }
    }

    pub(super) fn child(
        buffers: Arc<Mutex<OutputBuffers>>,
        index: usize,
        child_sink: SharedSink,
        root_sink: SharedSink,
    ) -> Self {
        Self {
            buffers,
            target: Arc::clone(&child_sink),
            child: Some(ChildSink {
                index,
                child_sink: Some(child_sink),
                root_sink,
            }),
        }
    }
}

impl IoWrite for SinkWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut wrote_child_log = false;
        {
            let mut target = self.target.lock_or_recover();
            if let Some(writer) = target.as_mut() {
                writer.write_all(buf)?;
                let _ = writer.flush();
                wrote_child_log = true;
            }
        }
        let mut mirror_root = false;
        if let Some(child) = &self.child {
            // A child without --child-uart-log shares the primary sink so its
            // console output is visible (boot-sequence SCP output).
            let has_log = child
                .child_sink
                .as_ref()
                .is_some_and(|sink| sink.lock_or_recover().is_some());
            if !has_log {
                let mut root = child.root_sink.lock_or_recover();
                if let Some(writer) = root.as_mut() {
                    let _ = writer.write_all(buf);
                    let _ = writer.flush();
                }
                mirror_root = true;
            }
            {
                let mut buffers = self.buffers.lock_or_recover();
                if let Some(bytes) = buffers.children.get_mut(child.index) {
                    bytes.extend_from_slice(buf);
                }
                if mirror_root {
                    buffers.root.extend_from_slice(buf);
                }
            }
            let _ = wrote_child_log;
        } else {
            let mut buffers = self.buffers.lock_or_recover();
            buffers.root.extend_from_slice(buf);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        {
            let mut target = self.target.lock_or_recover();
            if let Some(writer) = target.as_mut() {
                writer.flush()?;
            }
        }
        Ok(())
    }
}
