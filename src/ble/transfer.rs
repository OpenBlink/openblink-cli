// SPDX-FileCopyrightText: Copyright (c) 2025 ViXion Inc. All Rights Reserved.
// SPDX-FileCopyrightText: Copyright (c) 2025-2026 OpenBlink All Rights Reserved.
// SPDX-License-Identifier: BSD-3-Clause

//! Program (bytecode) transfer: Data chunks -> Program -> status -> reLoad.
//!
//! Ported from `openblink-webide` (`public_html/js/state/ble-transfer.js`).

use std::pin::Pin;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use futures::{Stream, StreamExt};
use indicatif::{ProgressBar, ProgressStyle};

use super::crc::crc16;
use super::protocol::{self, MAX_PROGRAM_SIZE};

pub type ProgramStatuses = Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>;

pub trait ProgramTransport {
    fn max_write_len(&self) -> usize;
    async fn program_statuses(&self) -> Result<Option<ProgramStatuses>>;
    async fn subscribe_program(&self) -> Result<()>;
    async fn write_program(&self, packet: &[u8]) -> Result<()>;
}

#[derive(Debug, PartialEq, Eq)]
pub enum TransferOutcome {
    Acknowledged,
    Unconfirmed,
}

/// Validates bytecode independently of the BLE connection.
pub fn validate_program_size(bytecode: &[u8]) -> Result<()> {
    if bytecode.is_empty() {
        bail!("program is empty (0 bytes)");
    }
    if bytecode.len() > MAX_PROGRAM_SIZE {
        bail!(
            "program exceeds {MAX_PROGRAM_SIZE} bytes (got {})",
            bytecode.len()
        );
    }
    Ok(())
}

fn validate_program(bytecode: &[u8], slot: u8, max_write_len: usize) -> Result<()> {
    validate_program_size(bytecode)?;
    if slot != 1 && slot != 2 {
        bail!("slot must be 1 or 2 (got {slot})");
    }
    if max_write_len < protocol::PROGRAM_HEADER_SIZE {
        bail!(
            "BLE write limit {max_write_len} is too small for the {}-byte Program command",
            protocol::PROGRAM_HEADER_SIZE
        );
    }
    Ok(())
}

/// Transfers `bytecode` to the device and issues the reLoad command.
pub async fn transfer(
    conn: &impl ProgramTransport,
    bytecode: &[u8],
    slot: u8,
    status_timeout: Duration,
) -> Result<TransferOutcome> {
    let max_write_len = conn.max_write_len();
    validate_program(bytecode, slot, max_write_len)?;

    let statuses = conn.program_statuses().await?;
    if statuses.is_some() {
        conn.subscribe_program().await?;
    }

    let payload_size = max_write_len - protocol::DATA_HEADER_SIZE;
    let total = bytecode.len();
    let pb = ProgressBar::new(total as u64);
    pb.set_style(
        ProgressStyle::with_template("  transferring [{bar:30}] {bytes}/{total_bytes}")
            .expect("valid template")
            .progress_chars("=>-"),
    );

    for (index, chunk) in bytecode.chunks(payload_size).enumerate() {
        let offset = index * payload_size;
        let cmd = protocol::build_data_chunk(offset as u16, chunk);
        conn.write_program(&cmd)
            .await
            .with_context(|| format!("failed to send program data at offset {offset}"))?;
        pb.set_position((offset + chunk.len()) as u64);
    }
    pb.finish_and_clear();

    let crc = crc16(bytecode);
    let program_cmd = protocol::build_program_command(total as u16, crc, slot);
    conn.write_program(&program_cmd)
        .await
        .context("failed to send Program command")?;

    let outcome = if let Some(mut statuses) = statuses {
        let status = tokio::time::timeout(status_timeout, statuses.next())
            .await
            .context("timed out waiting for program acknowledgement")?
            .context("program notification stream closed before acknowledgement")?;
        let status = String::from_utf8_lossy(&status);
        let status = status.trim();
        if status.starts_with("ERROR") {
            bail!("device reported: {status}");
        }
        if status != format!("OK slot:{slot}") {
            bail!("unexpected program status {status:?} (expected OK slot:{slot})");
        }
        TransferOutcome::Acknowledged
    } else {
        TransferOutcome::Unconfirmed
    };

    let reload_cmd = protocol::build_reload_command();
    conn.write_program(&reload_cmd)
        .await
        .context("failed to send reload command")?;

    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    use futures::channel::mpsc;

    enum Reply {
        Status(&'static [u8]),
        Pending,
        Closed,
        Unsupported,
    }

    struct MockTransport {
        reply: Reply,
        limit: usize,
        fail_at_write: Option<usize>,
        sender: RefCell<Option<mpsc::UnboundedSender<Vec<u8>>>>,
        subscribed: Cell<bool>,
        writes: RefCell<Vec<Vec<u8>>>,
    }

    impl MockTransport {
        fn new(reply: Reply) -> Self {
            Self {
                reply,
                limit: 10,
                fail_at_write: None,
                sender: RefCell::new(None),
                subscribed: Cell::new(false),
                writes: RefCell::new(Vec::new()),
            }
        }

        fn commands(&self) -> Vec<u8> {
            self.writes
                .borrow()
                .iter()
                .map(|packet| packet[1])
                .collect()
        }

        async fn send(&self, program: &[u8], slot: u8) -> Result<TransferOutcome> {
            transfer(self, program, slot, Duration::from_millis(10)).await
        }
    }

    impl ProgramTransport for MockTransport {
        fn max_write_len(&self) -> usize {
            self.limit
        }

        async fn program_statuses(&self) -> Result<Option<ProgramStatuses>> {
            if matches!(self.reply, Reply::Unsupported) {
                return Ok(None);
            }
            assert!(!self.subscribed.get());
            assert!(self.writes.borrow().is_empty());
            let (sender, receiver) = mpsc::unbounded();
            *self.sender.borrow_mut() = Some(sender);
            Ok(Some(Box::pin(receiver)))
        }

        async fn subscribe_program(&self) -> Result<()> {
            assert!(self.sender.borrow().is_some());
            assert!(self.writes.borrow().is_empty());
            self.subscribed.set(true);
            Ok(())
        }

        async fn write_program(&self, packet: &[u8]) -> Result<()> {
            assert!(packet.len() <= self.limit);
            assert_eq!(
                self.subscribed.get(),
                !matches!(self.reply, Reply::Unsupported)
            );
            let mut writes = self.writes.borrow_mut();
            writes.push(packet.to_vec());
            if self.fail_at_write == Some(writes.len()) {
                bail!("link lost");
            }
            if packet[1] == b'P' {
                match self.reply {
                    Reply::Status(status) => self
                        .sender
                        .borrow()
                        .as_ref()
                        .unwrap()
                        .unbounded_send(status.to_vec())
                        .unwrap(),
                    Reply::Closed => {
                        self.sender.borrow_mut().take();
                    }
                    Reply::Pending | Reply::Unsupported => {}
                }
            }
            Ok(())
        }
    }

    #[test]
    fn validation_rules() {
        assert!(validate_program(b"", 1, 20).is_err()); // empty
        assert!(validate_program(b"abc", 3, 20).is_err()); // slot
        assert!(validate_program(b"abc", 1, 6).is_err()); // mtu too small
        assert!(validate_program(b"abc", 1, 20).is_ok());
        assert!(validate_program_size(&vec![0; MAX_PROGRAM_SIZE]).is_ok());
        assert!(validate_program_size(&vec![0; MAX_PROGRAM_SIZE + 1]).is_err());
    }

    #[tokio::test]
    async fn sends_exact_chunks_and_checks_immediate_ack_before_reload() {
        let input = b"123456789";
        for (len, expected_chunks) in [(3, &[3][..]), (9, &[4, 4, 1][..]), (8, &[4, 4][..])] {
            let conn = MockTransport::new(Reply::Status(b"OK slot:2"));
            assert_eq!(
                conn.send(&input[..len], 2).await.unwrap(),
                TransferOutcome::Acknowledged
            );
            let writes = conn.writes.borrow();
            assert_eq!(writes.len(), expected_chunks.len() + 2);
            let mut offset = 0;
            for (packet, &size) in writes.iter().zip(expected_chunks) {
                assert_eq!(&packet[..6], &[1, b'D', offset as u8, 0, size as u8, 0]);
                assert_eq!(&packet[6..], &input[offset..offset + size]);
                offset += size;
            }
            let program = &writes[expected_chunks.len()];
            assert_eq!(&program[..4], &[1, b'P', len as u8, 0]);
            assert_eq!(&program[6..], &[2, 0]);
            if len == 9 {
                assert_eq!(&program[4..6], &[0xDE, 0x97]);
            }
            assert_eq!(writes.last().unwrap(), &[1, b'L']);
        }
    }

    #[tokio::test]
    async fn refuses_reload_without_matching_acknowledgement() {
        for (reply, message) in [
            (Reply::Status(b"OK slot:1"), "expected OK slot:2"),
            (
                Reply::Status(b"OK slot:2 extra"),
                "unexpected program status",
            ),
            (
                Reply::Status(b"ERROR: CRC mismatch"),
                "device reported: ERROR: CRC mismatch",
            ),
            (
                Reply::Pending,
                "timed out waiting for program acknowledgement",
            ),
            (Reply::Closed, "stream closed before acknowledgement"),
        ] {
            let conn = MockTransport::new(reply);
            let err = conn.send(b"abcd", 2).await.unwrap_err().to_string();
            assert!(err.contains(message), "{err}");
            assert_eq!(conn.commands(), b"DP");
        }
    }

    #[tokio::test]
    async fn write_only_transfer_sends_reload_without_claiming_acknowledgement() {
        let mut conn = MockTransport::new(Reply::Unsupported);
        conn.limit = 8;
        assert_eq!(
            conn.send(b"ab", 1).await.unwrap(),
            TransferOutcome::Unconfirmed
        );
        assert_eq!(conn.commands(), b"DPL");
    }

    #[tokio::test]
    async fn write_error_stops_transfer_before_program_or_reload() {
        let mut conn = MockTransport::new(Reply::Pending);
        conn.fail_at_write = Some(2);
        let err = conn.send(b"abcdefgh", 1).await.unwrap_err();
        assert!(format!("{err:#}").contains("offset 4: link lost"));
        assert_eq!(conn.commands(), b"DD");
    }

    #[tokio::test]
    async fn rejects_write_limit_too_small_for_program_before_any_io() {
        let mut conn = MockTransport::new(Reply::Pending);
        conn.limit = 7;
        let err = conn.send(b"ab", 1).await.unwrap_err().to_string();
        assert!(err.contains("8-byte Program command"), "{err}");
        assert!(conn.writes.borrow().is_empty());
        assert!(conn.sender.borrow().is_none());
    }
}
