//! Observer wire serialization helpers.
use super::*;

pub fn observer_json_bytes<T: serde::Serialize>(value: &T) -> Result<tokio_util::bytes::Bytes> {
    Ok(tokio_util::bytes::Bytes::from(serde_json::to_vec(value)?))
}

pub fn observer_json_bytes_with_sources<T: serde::Serialize>(
    value: &T,
) -> Result<tokio_util::bytes::Bytes> {
    observer_json_bytes(value)
}

pub fn observer_hint_bytes(agent_id: &str) -> Result<tokio_util::bytes::Bytes> {
    use std::io::Write;
    #[derive(serde::Serialize)]
    struct Hint<'a> {
        agent_id: &'a str,
    }
    let value = Hint { agent_id };
    let mut bytes = Vec::with_capacity(64 + agent_id.len());
    bytes.write_all(b"event: agent_roster_hint\ndata: ")?;
    serde_json::to_writer(&mut bytes, &value)?;
    bytes.write_all(b"\n\n")?;
    Ok(tokio_util::bytes::Bytes::from(bytes))
}
