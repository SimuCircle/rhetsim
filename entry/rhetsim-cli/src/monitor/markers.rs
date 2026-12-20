//! Boot-marker line scanner.

use rhetsim_control::Session;
use std::collections::BTreeSet;

#[derive(Default)]
pub struct MarkerScanner {
    pending: Vec<u8>,
    seen: BTreeSet<String>,
}

impl MarkerScanner {
    pub fn feed(&mut self, bytes: &[u8], markers: &[String], session: &mut Session) {
        if markers.is_empty() {
            return;
        }
        self.pending.extend_from_slice(bytes);
        while let Some(position) = self.pending.iter().position(|byte| *byte == b'\n') {
            let mut line: Vec<u8> = self.pending.drain(..=position).collect();
            if line.last() == Some(&b'\n') {
                line.pop();
            }
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            self.match_line(&line, markers, session);
        }
        if self.pending.len() > 65_536 {
            let keep = self.pending.len().saturating_sub(4_096);
            self.pending.drain(..keep);
        }
    }

    pub fn flush(&mut self, markers: &[String], session: &mut Session) {
        if markers.is_empty() || self.pending.is_empty() {
            return;
        }
        let mut line = std::mem::take(&mut self.pending);
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        self.match_line(&line, markers, session);
    }

    fn match_line(&mut self, line: &[u8], markers: &[String], session: &mut Session) {
        for marker in markers {
            if !self.seen.contains(marker) && line == marker.as_bytes() {
                self.seen.insert(marker.clone());
                session.record_event_correlated("boot.marker", "boot", format!("marker={marker}"));
            }
        }
    }
}
