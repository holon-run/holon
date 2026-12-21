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
