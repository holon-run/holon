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
mod tests {
    use super::*;

    #[test]
    fn image_payload_is_replaced_with_an_agent_local_file() {
        let home = tempfile::tempdir().unwrap();
        let text = json!({ "type": "text", "text": "unchanged" });
        let mut content = [
            text.clone(),
            json!({ "type": "image", "mimeType": "image/png", "data": "AQID" }),
            json!({ "type": "image", "mimeType": "image/svg+xml", "data": "BAU=" }),
        ];
        save_image_content(home.path(), &mut content).unwrap();
        assert_eq!(content[0], text);
        for (block, ext, expected) in [
            (&content[1], "png", &[1, 2, 3][..]),
            (&content[2], "bin", &[4, 5][..]),
        ] {
            assert_eq!(block["type"], "image");
            assert_eq!(block["byte_len"], expected.len());
            assert!(block.get("data").is_none());
            let path = Path::new(block["saved_path"].as_str().unwrap());
            assert_eq!(path.parent(), Some(home.path().join("tmp").as_path()));
            assert_eq!(path.extension().unwrap(), ext);
            assert_eq!(fs::read(path).unwrap(), expected);
        }
    }
}
