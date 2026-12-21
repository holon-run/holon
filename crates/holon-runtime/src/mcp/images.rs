use anyhow::{Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::{fs, io::Write, path::Path};
use uuid::Uuid;

pub(super) fn save_image_content(agent_home: &Path, content: &mut [Value]) -> Result<()> {
    for block in content {
        if block.get("type").and_then(Value::as_str) != Some("image") {
            continue;
        }
        let Some(data) = block.get("data") else {
            continue;
        };
        let bytes = data
            .as_str()
            .and_then(|data| STANDARD.decode(data).ok())
            .context("MCP image data is not valid base64")?;
        let mime = block
            .get("mimeType")
            .and_then(Value::as_str)
            .unwrap_or("application/octet-stream");
        let ext = match mime {
            "image/png" => "png",
            "image/jpeg" => "jpg",
            "image/webp" => "webp",
            "image/gif" => "gif",
            _ => "bin",
        };
        let dir = agent_home.join("tmp");
        match fs::create_dir(&dir) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error).context("could not create the MCP image directory"),
        }
        anyhow::ensure!(
            fs::symlink_metadata(&dir)?.is_dir(),
            "MCP image directory is not a real directory"
        );
        let saved_path = dir.join(format!("mcp-{}.{ext}", Uuid::new_v4()));
        let mut file = tempfile::NamedTempFile::new_in(&dir)?;
        file.write_all(&bytes)?;
        file.persist_noclobber(&saved_path)?;
        *block = json!({
            "type": "image",
            "mime_type": mime,
            "byte_len": bytes.len(),
            "saved_path": saved_path,
        });
    }
    Ok(())
}

#[cfg(all(test, holon_lib_test_shard = "d"))]
mod tests;
