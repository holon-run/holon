use super::*;
use std::io::Cursor;
use tempfile::tempdir;

async fn read_output_text(bytes: Vec<u8>, stream: OutputStream) -> (String, u64) {
    let (tx, mut rx) = mpsc::channel(8);
    read_output(Cursor::new(bytes), stream, tx).await;
    let mut output = String::new();
    let mut emitted_bytes = 0;
    while let Some(chunk) = rx.recv().await {
        assert!(matches!(
            (chunk.stream, stream),
            (OutputStream::Stdout, OutputStream::Stdout)
                | (OutputStream::Stderr, OutputStream::Stderr)
        ));
        output.push_str(&chunk.text);
        emitted_bytes += chunk.bytes.len() as u64;
    }
    (output, emitted_bytes)
}

#[tokio::test]
async fn command_output_preserves_utf8_across_the_4096_byte_read_boundary() {
    for stream in [OutputStream::Stdout, OutputStream::Stderr] {
        let mut bytes = vec![b'a'; 4095];
        bytes.extend_from_slice("中".as_bytes());
        let expected_emitted_bytes = bytes.len() as u64;
        let (output, emitted_bytes) = read_output_text(bytes, stream).await;

        assert_eq!(output, format!("{}中", "a".repeat(4095)));
        assert_eq!(emitted_bytes, expected_emitted_bytes);
        assert!(!output.contains('\u{FFFD}'));
    }
}

#[tokio::test]
async fn bounded_output_file_retains_head_and_tail_within_combined_cap() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("bounded-output.log");
    let retention_bytes = 4 * 1024;
    let system = crate::LocalSystem::new();
    let stdout = "A".repeat(3_000);
    let stderr = "Z".repeat(3_000);
    let file = system.open_output_file(&path).await.unwrap();
    let mut output = BoundedOutputFile::new(file, retention_bytes);

    output.write_chunk(stdout.as_bytes()).await.unwrap();
    output.write_chunk(stderr.as_bytes()).await.unwrap();
    let emitted_bytes = (stdout.len() + stderr.len()) as u64;
    let (retained_bytes, truncated) = output.finalize(emitted_bytes).await.unwrap();
    let artifact = tokio::fs::read(&path).await.unwrap();
    let artifact_text = String::from_utf8(artifact.clone()).unwrap();

    assert!(truncated);
    assert!(artifact.len() as u64 <= retention_bytes);
    assert!(artifact_text.starts_with(&"A".repeat(2_816)));
    assert!(artifact_text.ends_with(&"Z".repeat(1_024)));
    assert!(artifact_text.contains("dropped_bytes=2160"));
    assert_eq!(retained_bytes, 3_840);
}

#[tokio::test]
async fn promotion_preserves_raw_bytes_across_the_retention_boundary() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("promoted.log");
    let system = crate::LocalSystem::new();
    let bytes: Vec<_> = (0..6000).map(|i| (i % 251) as u8).collect();

    for split in [0, 2048, 4096, 4097, 5900, 6000] {
        let mut pending = BoundedOutputBuffer::new(4096);
        pending.push(&bytes[..split]);
        let file = system.open_output_file(&path).await.unwrap();
        let mut output = BoundedOutputFile::new(file, 4096);
        output.seed_capture(pending).await.unwrap();
        for chunk in bytes[split..].chunks(317) {
            output.write_chunk(chunk).await.unwrap();
        }
        assert_eq!(output.finalize(6000).await.unwrap(), (3840, true));
        let artifact = tokio::fs::read(&path).await.unwrap();
        assert!(artifact.starts_with(&bytes[..2816]));
        assert!(artifact.ends_with(&bytes[4976..]));
        assert!(artifact.len() <= 4096);
        let marker = &artifact[2816..artifact.len() - 1024];
        assert!(std::str::from_utf8(marker)
            .unwrap()
            .contains("dropped_bytes=2160"));
    }
}

#[tokio::test]
async fn exact_limit_keeps_every_byte_without_a_marker() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("exact.log");
    let file = crate::LocalSystem::new()
        .open_output_file(&path)
        .await
        .unwrap();
    let mut pending = BoundedOutputBuffer::new(4096);
    pending.push(&[0xff; 4095]);
    let mut output = BoundedOutputFile::new(file, 4096);
    output.seed_capture(pending).await.unwrap();
    output.write_chunk(&[0xff]).await.unwrap();
    assert_eq!(output.finalize(4096).await.unwrap(), (4096, false));
    assert_eq!(tokio::fs::read(path).await.unwrap(), vec![0xff; 4096]);
}
