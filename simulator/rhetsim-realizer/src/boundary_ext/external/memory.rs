use super::*;

impl ExternalInner {
    pub(super) fn check_host_window(&self, window: u32, offset: u64, len: u64) -> RhetResult<()> {
        let Some(desc) = self
            .windows
            .iter()
            .find(|candidate| candidate.id == window && candidate.side == WindowSide::A)
        else {
            return Err(RhetError::InvalidConfig(format!(
                "boundary '{}': window {window} is not a side-a window",
                self.id
            )));
        };
        let end = offset
            .checked_add(len)
            .ok_or(RhetError::AddressNotMapped(offset))?;
        if end > desc.size {
            return Err(RhetError::AddressNotMapped(offset));
        }
        Ok(())
    }

    pub(super) fn host_mem_read(
        &mut self,
        window: u32,
        offset: u64,
        len: u32,
    ) -> RhetResult<Vec<u8>> {
        self.ensure_armed()?;
        self.check_host_window(window, offset, u64::from(len))?;
        let time_ns = self.time_ns;
        let results = self.take_event_results();
        let response =
            self.client_call(|client| client.mem_read(time_ns, window, offset, len, results))?;
        let status = response.status;
        let detail = response.detail.clone();
        self.apply_events_or_fault(response.events)?;
        self.next_event_ns = response.next_event_ns;
        self.metrics.bump("mem_read");
        self.metrics.bump(&format!("mem_read.window.{window}"));
        self.metrics
            .bump(&format!("mem_read.status.{}", status.name()));
        if status != ResponseStatus::Ok {
            return Err(self.status_error(status, detail, offset));
        }
        let data = decode_hex(response.data.as_deref().unwrap_or(""))?;
        if data.len() != len as usize {
            let error = RhetError::ProtocolError(format!(
                "mem_read response length {} does not match {len}",
                data.len()
            ));
            return Err(self.record_fault(error));
        }
        self.metrics.add("mem_read_bytes", u64::from(len));
        self.timeline_observed(
            time_ns,
            "boundary.ext.mem_read",
            format!(
                "boundary={} epoch={} window={window} offset={offset:#x} len={len}",
                self.id, self.epoch
            ),
        );
        Ok(data)
    }

    pub(super) fn host_mem_write(
        &mut self,
        window: u32,
        offset: u64,
        data: &[u8],
    ) -> RhetResult<()> {
        self.ensure_armed()?;
        self.check_host_window(window, offset, data.len() as u64)?;
        if data.len() > EXTERNAL_MAX_MEM_BYTES {
            return Err(RhetError::InvalidConfig(format!(
                "mem_write len {} exceeds limit {EXTERNAL_MAX_MEM_BYTES}",
                data.len()
            )));
        }
        let time_ns = self.time_ns;
        let results = self.take_event_results();
        let response =
            self.client_call(|client| client.mem_write(time_ns, window, offset, data, results))?;
        let status = response.status;
        let detail = response.detail.clone();
        self.apply_events_or_fault(response.events)?;
        self.next_event_ns = response.next_event_ns;
        self.metrics.bump("mem_write");
        self.metrics.bump(&format!("mem_write.window.{window}"));
        self.metrics
            .bump(&format!("mem_write.status.{}", status.name()));
        if status != ResponseStatus::Ok {
            return Err(self.status_error(status, detail, offset));
        }
        self.metrics.add("mem_write_bytes", data.len() as u64);
        self.timeline_observed(
            time_ns,
            "boundary.ext.mem_write",
            format!(
                "boundary={} epoch={} window={window} offset={offset:#x} len={}",
                self.id,
                self.epoch,
                data.len()
            ),
        );
        Ok(())
    }

    pub(super) fn host_bulk_write(
        &mut self,
        window: u32,
        offset: u64,
        data: &[u8],
    ) -> RhetResult<()> {
        self.host_bulk_write_chunks(window, &[(offset, data)])
    }

    pub(super) fn host_bulk_write_chunks(
        &mut self,
        window: u32,
        chunks: &[(u64, &[u8])],
    ) -> RhetResult<()> {
        let start = chunks.first().map(|(offset, _)| *offset).unwrap_or(0);
        let mut expected = start;
        let mut total_len = 0usize;
        for (offset, data) in chunks {
            if *offset != expected {
                return Err(RhetError::InvalidConfig(format!(
                    "external write chunks must be contiguous: expected offset {expected:#x}, got {offset:#x}"
                )));
            }
            expected = offset.checked_add(data.len() as u64).ok_or_else(|| {
                RhetError::InvalidConfig("external write chunk offset overflow".into())
            })?;
            total_len = total_len
                .checked_add(data.len())
                .ok_or_else(|| RhetError::InvalidConfig("external write length overflow".into()))?;
        }
        if total_len > MAX_EXTERNAL_WRITE_BYTES {
            return Err(RhetError::NotSupported(
                "external chunked write exceeds MAX_EXTERNAL_WRITE_BYTES",
            ));
        }
        self.ensure_armed()?;
        self.check_host_window(window, start, total_len as u64)?;
        if total_len == 0 {
            return Ok(());
        }
        if chunks.len() == 1 && total_len <= EXTERNAL_MAX_MEM_BYTES {
            return self.host_mem_write(window, start, chunks[0].1);
        }
        let time_ns = self.time_ns;
        let write_id = self.next_write_id;
        self.next_write_id = self.next_write_id.checked_add(1).ok_or_else(|| {
            let error = RhetError::ProtocolError("external write_id overflow".into());
            self.record_fault(error)
        })?;
        let results = self.take_event_results();
        let response = self.client_call(|client| {
            client.mem_write_begin(time_ns, window, start, total_len as u64, write_id, results)
        })?;
        let begin_status = response.status;
        let begin_detail = response.detail.clone();
        self.apply_events_or_fault(response.events)?;
        self.next_event_ns = response.next_event_ns;
        if begin_status != ResponseStatus::Ok {
            self.metrics.bump("mem_write");
            self.metrics
                .bump(&format!("mem_write.status.{}", begin_status.name()));
            return Err(self.status_error(begin_status, begin_detail, start));
        }
        for (chunk_start, data) in chunks {
            let mut within = 0usize;
            while within < data.len() {
                let end = (within + EXTERNAL_MAX_MEM_BYTES).min(data.len());
                let part = &data[within..end];
                let chunk_offset = (*chunk_start - start) as usize + within;
                let results = self.take_event_results();
                let response = self.client_call(|client| {
                    client.mem_write_chunk(time_ns, write_id, chunk_offset as u64, part, results)
                })?;
                let status = response.status;
                let detail = response.detail.clone();
                self.apply_events_or_fault(response.events)?;
                self.next_event_ns = response.next_event_ns;
                if status != ResponseStatus::Ok {
                    self.abort_pending_write(write_id);
                    self.metrics.bump("mem_write");
                    self.metrics
                        .bump(&format!("mem_write.status.{}", status.name()));
                    return Err(self.status_error(status, detail, start + chunk_offset as u64));
                }
                within = end;
            }
        }
        let results = self.take_event_results();
        let response =
            self.client_call(|client| client.mem_write_commit(time_ns, write_id, results))?;
        let status = response.status;
        let detail = response.detail.clone();
        self.apply_events_or_fault(response.events)?;
        self.next_event_ns = response.next_event_ns;
        if status != ResponseStatus::Ok {
            self.abort_pending_write(write_id);
            self.metrics.bump("mem_write");
            self.metrics
                .bump(&format!("mem_write.status.{}", status.name()));
            return Err(self.status_error(status, detail, start));
        }
        self.metrics.bump("mem_write");
        self.metrics.bump(&format!("mem_write.window.{window}"));
        self.metrics.bump("mem_write.status.ok");
        self.metrics.add("mem_write_bytes", total_len as u64);
        self.timeline_observed(
            time_ns,
            "boundary.ext.mem_write",
            format!(
                "boundary={} epoch={} window={window} offset={start:#x} len={total_len} chunked=true",
                self.id, self.epoch
            ),
        );
        Ok(())
    }

    pub(super) fn abort_pending_write(&mut self, write_id: u64) {
        let time_ns = self.time_ns;
        let results = self.take_event_results();
        let call = self
            .client
            .as_mut()
            .map(|client| client.mem_write_abort(time_ns, write_id, results));
        match call {
            Some(Ok(response)) => {
                let _ = self.apply_events(response.events);
            }
            Some(Err(error)) => {
                let _ = self.record_fault(error);
            }
            None => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn host_mem_atomic(
        &mut self,
        window: u32,
        offset: u64,
        access_size: u32,
        atomic_op: &str,
        src: Option<u64>,
        expected: Option<u64>,
        new_value: Option<u64>,
    ) -> RhetResult<u64> {
        self.ensure_armed()?;
        self.check_host_window(window, offset, u64::from(access_size))?;
        let time_ns = self.time_ns;
        let results = self.take_event_results();
        let response = self.client_call(|client| {
            client.mem_atomic(
                time_ns,
                window,
                offset,
                access_size,
                atomic_op,
                src,
                expected,
                new_value,
                results,
            )
        })?;
        let status = response.status;
        let detail = response.detail.clone();
        self.apply_events_or_fault(response.events)?;
        self.next_event_ns = response.next_event_ns;
        self.metrics.bump("mem_atomic");
        self.metrics.bump(&format!("mem_atomic.window.{window}"));
        self.metrics
            .bump(&format!("mem_atomic.status.{}", status.name()));
        if status != ResponseStatus::Ok {
            return Err(self.status_error(status, detail, offset));
        }
        let old = response.old.ok_or_else(|| {
            let error = RhetError::ProtocolError("mem_atomic response missing old".into());
            self.record_fault(error)
        })?;
        self.timeline_observed(
            time_ns,
            "boundary.ext.mem_atomic",
            format!(
                "boundary={} epoch={} window={window} offset={offset:#x} size={access_size} op={atomic_op}",
                self.id, self.epoch
            ),
        );
        Ok(old & atomic_width_mask(access_size))
    }
}
