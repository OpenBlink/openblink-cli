use std::future::Future;
use std::io::{self, Write};
use std::str;
use std::time::Duration;

use anyhow::{ensure, Context, Result};
use futures::{Stream, StreamExt};
use indicatif::ProgressBar;

use crate::ble::{manager, protocol};

pub async fn run(device: Option<&str>, timeout: Duration) -> Result<()> {
    let spinner = ProgressBar::new_spinner();
    spinner.set_message("Searching for device...");
    spinner.enable_steady_tick(Duration::from_millis(100));

    let result = async {
        let peripheral = manager::find_device(timeout, device).await?;
        manager::run_session(peripheral, async |conn| {
            let notifications = conn.notifications().await?;
            ensure!(
                conn.subscribe_console().await?,
                "device console does not support notifications"
            );
            spinner.finish_and_clear();

            let chunks = notifications.filter_map(|notification| async move {
                (notification.uuid == protocol::CONSOLE_CHAR_UUID).then_some(notification.value)
            });
            let mut stdout = io::stdout();
            writeln!(
                stdout,
                "Connected. Streaming console output (press Ctrl-C to stop)..."
            )?;
            stream_console(chunks, tokio::signal::ctrl_c(), stdout).await
        })
        .await
    }
    .await;

    spinner.finish_and_clear();
    result
}

async fn stream_console(
    chunks: impl Stream<Item = Vec<u8>>,
    stop: impl Future<Output = io::Result<()>>,
    mut output: impl Write,
) -> Result<()> {
    tokio::pin!(chunks, stop);
    let mut decoder = Utf8Decoder::default();
    let stopped = loop {
        tokio::select! {
            biased;
            signal = &mut stop => {
                signal.context("failed to listen for Ctrl-C")?;
                break true;
            }
            item = chunks.next() => match item {
                Some(chunk) => {
                    output.write_all(decoder.push(&chunk).as_bytes())?;
                    output.flush()?;
                }
                None => break false,
            }
        }
    };
    output.write_all(decoder.finish().as_bytes())?;
    if stopped {
        writeln!(output, "\nStopping.")?;
    }
    output.flush()?;
    Ok(())
}

#[derive(Default)]
struct Utf8Decoder {
    pending: Vec<u8>,
}

impl Utf8Decoder {
    fn push(&mut self, chunk: &[u8]) -> String {
        self.pending.extend_from_slice(chunk);
        let mut text = String::new();
        let mut remaining = self.pending.as_slice();
        while !remaining.is_empty() {
            match str::from_utf8(remaining) {
                Ok(valid) => {
                    text.push_str(valid);
                    remaining = &[];
                }
                Err(error) => {
                    let (valid, rest) = remaining.split_at(error.valid_up_to());
                    text.push_str(str::from_utf8(valid).expect("valid UTF-8 prefix"));
                    remaining = rest;
                    match error.error_len() {
                        Some(len) => {
                            text.push('\u{FFFD}');
                            remaining = &remaining[len..];
                        }
                        None => break,
                    }
                }
            }
        }
        let consumed = self.pending.len() - remaining.len();
        self.pending.drain(..consumed);
        text
    }

    fn finish(self) -> &'static str {
        if self.pending.is_empty() {
            ""
        } else {
            "\u{FFFD}"
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::{pending, ready};

    #[test]
    fn decodes_empty_ascii_and_complete_multibyte_chunks() {
        let mut decoder = Utf8Decoder::default();
        assert_eq!(decoder.push(b""), "");
        assert_eq!(decoder.push(b"line\n"), "line\n");
        assert_eq!(decoder.push("é日🌍".as_bytes()), "é日🌍");
        assert_eq!(decoder.finish(), "");
    }

    #[test]
    fn joins_multibyte_characters_across_chunks() {
        for character in ["é", "日", "🌍"] {
            let bytes = character.as_bytes();
            for split in 1..bytes.len() {
                let mut decoder = Utf8Decoder::default();
                assert_eq!(decoder.push(&bytes[..split]), "");
                assert_eq!(decoder.push(&[]), "");
                assert_eq!(decoder.push(&bytes[split..]), character);
                assert_eq!(decoder.finish(), "");

                if split + 1 < bytes.len() {
                    let mut decoder = Utf8Decoder::default();
                    assert_eq!(decoder.push(&bytes[..split]), "");
                    assert_eq!(decoder.push(&bytes[split..split + 1]), "");
                    assert_eq!(decoder.push(&bytes[split + 1..]), character);
                    assert_eq!(decoder.finish(), "");
                }
            }
        }
    }

    #[test]
    fn invalid_and_incomplete_bytes_are_replaced_without_losing_valid_text() {
        let mut decoder = Utf8Decoder::default();
        assert_eq!(decoder.push(b"\xFFA\xE2\x82"), "\u{FFFD}A");
        assert_eq!(decoder.push(b"B\x80\xF0\x9F"), "\u{FFFD}B\u{FFFD}");
        assert_eq!(decoder.finish(), "\u{FFFD}");
    }

    #[tokio::test]
    async fn streams_split_text_and_flushes_incomplete_tail() {
        let mut output = Vec::new();
        let chunks = futures::stream::iter([vec![0xC3], vec![0xA9, 0xF0]]);
        stream_console(chunks, pending(), &mut output)
            .await
            .unwrap();
        assert_eq!(output, "é\u{FFFD}".as_bytes());
    }

    #[tokio::test]
    async fn propagates_signal_failure() {
        let signal = ready(Err(io::Error::other("registration failed")));
        let err = stream_console(futures::stream::pending(), signal, Vec::new())
            .await
            .unwrap_err();
        assert_eq!(
            format!("{err:#}"),
            "failed to listen for Ctrl-C: registration failed"
        );
    }

    struct BrokenOutput {
        fail_on_write: bool,
    }

    impl Write for BrokenOutput {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if self.fail_on_write {
                Err(io::Error::other("write failed"))
            } else {
                Ok(buf.len())
            }
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::other("flush failed"))
        }
    }

    #[tokio::test]
    async fn propagates_write_and_flush_failures() {
        for (fail_on_write, message) in [(true, "write failed"), (false, "flush failed")] {
            let output = BrokenOutput { fail_on_write };
            let error = stream_console(futures::stream::iter([b"x".to_vec()]), pending(), output)
                .await
                .unwrap_err();
            assert_eq!(error.to_string(), message);
        }
    }
}
