//! Raw command output and incremental text for a caller-managed process.

use crate::utf8::IncrementalUtf8LossyDecoder;
use std::io::SeekFrom;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    sync::mpsc,
};

const PERSISTED_TAIL_BYTE_LIMIT: usize = 256 * 1024;
const PERSISTED_TRUNCATION_MARKER_RESERVE: u64 = 256;

#[derive(Debug, Clone, Copy)]
pub enum OutputStream {
    Stdout,
    Stderr,
}

pub struct OutputChunk {
    pub stream: OutputStream,
    pub text: String,
    pub bytes: Vec<u8>,
}

pub async fn read_output<R>(mut reader: R, stream: OutputStream, tx: mpsc::Sender<OutputChunk>)
where
    R: AsyncRead + Unpin + Send + 'static,
{
    let mut buffer = [0u8; 4096];
    let mut decoder = IncrementalUtf8LossyDecoder::new();
    loop {
        match reader.read(&mut buffer).await {
            Ok(0) => break,
            Ok(read) => {
                let text = decoder.push(&buffer[..read]);
                if tx
                    .send(OutputChunk {
                        stream,
                        text,
                        bytes: buffer[..read].to_vec(),
                    })
                    .await
                    .is_err()
                {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let text = decoder.finish();
    if !text.is_empty() {
        let _ = tx
            .send(OutputChunk {
                stream,
                text,
                bytes: Vec::new(),
            })
            .await;
    }
}

/// Bounded raw capture while a foreground command may still be promoted.
#[derive(Debug)]
pub struct BoundedOutputBuffer {
    retention_limit_bytes: u64,
    retained: Vec<u8>,
    tail: Vec<u8>,
    truncated: bool,
}

impl BoundedOutputBuffer {
    pub fn new(retention_limit_bytes: u64) -> Self {
        Self {
            retention_limit_bytes,
            retained: Vec::new(),
            tail: Vec::new(),
            truncated: false,
        }
    }

    pub fn push(&mut self, bytes: &[u8]) {
        let tail_limit = persisted_tail_limit(self.retention_limit_bytes);
        push_rolling_bytes(&mut self.tail, bytes, tail_limit);
        if !self.truncated {
            let remaining = self
                .retention_limit_bytes
                .saturating_sub(self.retained.len() as u64);
            let retain = remaining.min(bytes.len() as u64) as usize;
            self.retained.extend_from_slice(&bytes[..retain]);
            if retain < bytes.len() {
                self.truncated = true;
                self.retained
                    .truncate(persisted_head_limit(self.retention_limit_bytes));
            }
        }
    }
}

/// A combined stdout/stderr artifact with a bounded raw head and rolling tail.
pub struct BoundedOutputFile {
    file: tokio::fs::File,
    retention_bytes: u64,
    tail_limit: usize,
    head_limit: u64,
    retained_bytes: u64,
    rolling_tail: Vec<u8>,
    truncated: bool,
}

impl BoundedOutputFile {
    /// Use the frozen command retention limit (at least 4 KiB) and a fresh, empty file.
    pub fn new(file: tokio::fs::File, retention_bytes: u64) -> Self {
        let tail_limit = persisted_tail_limit(retention_bytes);
        let head_limit = persisted_head_limit(retention_bytes) as u64;
        Self {
            file,
            retention_bytes,
            tail_limit,
            head_limit,
            retained_bytes: 0,
            rolling_tail: Vec::with_capacity(tail_limit),
            truncated: false,
        }
    }

    pub async fn write_chunk(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        push_rolling_bytes(&mut self.rolling_tail, bytes, self.tail_limit);
        if self.truncated {
            return Ok(());
        }

        let remaining = self.retention_bytes.saturating_sub(self.retained_bytes);
        let write_len = remaining.min(bytes.len() as u64) as usize;
        if write_len > 0 {
            self.file.write_all(&bytes[..write_len]).await?;
            self.retained_bytes = self.retained_bytes.saturating_add(write_len as u64);
        }
        if write_len < bytes.len() {
            self.activate_truncation().await?;
        }
        Ok(())
    }

    /// Transfer the raw bytes collected before the command acquired an output file.
    pub async fn seed_capture(&mut self, pending: BoundedOutputBuffer) -> std::io::Result<()> {
        if pending.retention_limit_bytes != self.retention_bytes || self.retained_bytes != 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "command output requires an empty sink with the original retention limit",
            ));
        }
        if pending.retained.is_empty() {
            return Ok(());
        }
        self.write_chunk(&pending.retained).await?;
        if pending.truncated {
            self.rolling_tail = pending.tail;
            self.activate_truncation().await?;
        }
        Ok(())
    }

    /// Payload bytes written before an I/O failure, excluding marker bytes.
    pub fn partial_retention(&self) -> (u64, bool) {
        (self.retained_bytes, self.truncated)
    }

    async fn activate_truncation(&mut self) -> std::io::Result<()> {
        self.truncated = true;
        self.file.set_len(self.head_limit).await?;
        self.retained_bytes = self.head_limit;
        self.file.seek(SeekFrom::Start(self.head_limit)).await?;
        self.file
            .write_all(b"\n\n[holon: command output truncated; final dropped_bytes are recorded in task metadata]\n\n")
            .await?;
        Ok(())
    }

    /// Returns retained payload bytes (excluding any marker) and whether truncation occurred.
    pub async fn finalize(&mut self, emitted_bytes: u64) -> std::io::Result<(u64, bool)> {
        if self.truncated {
            let retained_bytes = self
                .head_limit
                .saturating_add(self.rolling_tail.len() as u64);
            let dropped_bytes = emitted_bytes.saturating_sub(retained_bytes);
            let marker = format!(
                "\n\n[holon: command output truncated; dropped_bytes={dropped_bytes}; retained bounded head and tail]\n\n"
            );
            self.file.set_len(self.head_limit).await?;
            self.file.seek(SeekFrom::Start(self.head_limit)).await?;
            self.file.write_all(marker.as_bytes()).await?;
            self.file.write_all(&self.rolling_tail).await?;
            self.file
                .set_len(
                    self.head_limit
                        .saturating_add(marker.len() as u64)
                        .saturating_add(self.rolling_tail.len() as u64),
                )
                .await?;
            self.file.flush().await?;
            return Ok((retained_bytes, true));
        }
        self.file.flush().await?;
        Ok((self.retained_bytes, self.truncated))
    }
}

fn persisted_tail_limit(retention_bytes: u64) -> usize {
    let quarter = usize::try_from(retention_bytes / 4).unwrap_or(usize::MAX);
    PERSISTED_TAIL_BYTE_LIMIT.min(quarter).max(1)
}

fn persisted_head_limit(retention_bytes: u64) -> usize {
    let tail_limit = persisted_tail_limit(retention_bytes) as u64;
    usize::try_from(
        retention_bytes
            .saturating_sub(tail_limit)
            .saturating_sub(PERSISTED_TRUNCATION_MARKER_RESERVE),
    )
    .unwrap_or(usize::MAX)
}

fn push_rolling_bytes(buffer: &mut Vec<u8>, bytes: &[u8], limit: usize) {
    if bytes.len() >= limit {
        buffer.clear();
        buffer.extend_from_slice(&bytes[bytes.len() - limit..]);
        return;
    }
    let overflow = buffer
        .len()
        .saturating_add(bytes.len())
        .saturating_sub(limit);
    if overflow > 0 {
        buffer.drain(..overflow);
    }
    buffer.extend_from_slice(bytes);
}

#[cfg(test)]
mod tests;
