//! Read image snapshots from an existing rollout, never from a viewed file path.
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    io::{BufRead, BufReader, Read},
};

const MAX_LINE: u64 = 24 * 1024 * 1024;
const MAX_SCAN: u64 = 512 * 1024 * 1024;
const MAX_IMAGE: usize = 8 * 1024 * 1024;

fn data_image(value: &str) -> bool {
    value.len() <= MAX_IMAGE
        && ["png", "jpeg", "gif", "webp"]
            .iter()
            .any(|mime| value.starts_with(&format!("data:image/{mime};base64,")))
}

pub(super) fn read(session: &Value, item: &str) -> Result<Value> {
    let path = session["path"]
        .as_str()
        .context("This session has no retained image history")?;
    let file = std::fs::File::open(path).context("Session history is unavailable")?;
    ensure!(
        file.metadata()?.is_file(),
        "Session history is not a regular file"
    );
    let mut reader = BufReader::new(file.take(MAX_SCAN));
    let mut pending: HashSet<String> = HashSet::new();
    let mut selected = None;
    let mut seen = false;
    loop {
        let mut line = Vec::new();
        if reader
            .by_ref()
            .take(MAX_LINE + 1)
            .read_until(b'\n', &mut line)?
            == 0
        {
            break;
        }
        if line.len() as u64 > MAX_LINE {
            // Compaction records can be enormous. Skip without retaining them.
            if line.last() != Some(&b'\n') {
                loop {
                    let buf = reader.fill_buf()?;
                    if buf.is_empty() {
                        break;
                    }
                    let end = buf.iter().position(|b| *b == b'\n');
                    let n = end.map_or(buf.len(), |p| p + 1);
                    reader.consume(n);
                    if end.is_some() {
                        break;
                    }
                }
            }
            continue;
        }
        let Ok(record) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        let p = &record["payload"];
        if record["type"] == "response_item" {
            let kind = p["type"].as_str().unwrap_or("");
            if matches!(kind, "custom_tool_call" | "function_call") {
                if let Some(id) = p["call_id"].as_str() {
                    ensure!(pending.len() < 1024, "Too many unfinished history calls");
                    pending.insert(id.into());
                }
            } else if matches!(kind, "custom_tool_call_output" | "function_call_output") {
                let id = p["call_id"].as_str().unwrap_or("");
                pending.remove(id);
                if selected.as_deref() == Some(id) {
                    let images: Vec<_> = p["output"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|b| b["type"] == "input_image")
                        .filter_map(|b| b["image_url"].as_str())
                        .filter(|url| data_image(url))
                        .take(4)
                        .collect();
                    if !images.is_empty() {
                        return Ok(json!({"images":images,"source":"recordedToolResult"}));
                    }
                    bail!("No image bytes were retained for this view");
                }
            }
        }
        let view = &p["item"];
        if record["type"] == "event_msg"
            && matches!(view["type"].as_str(), Some("ImageView" | "imageView"))
            && matches!(p["type"].as_str(), Some("item_completed" | "item_started"))
            && view["id"] == item
        {
            seen = true;
            // Concurrent native calls don't identify which call owns this
            // event. Refuse to guess or display another call's image.
            ensure!(
                pending.len() == 1,
                "This view cannot be matched unambiguously to a recorded image"
            );
            selected = pending.iter().next().cloned();
        }
    }
    bail!(if seen {
        "No image bytes were retained for this view"
    } else {
        "Image view was not found in retained session history"
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    #[test]
    fn only_matching_recorded_images_are_returned_without_opening_viewed_paths() {
        let dir = crate::test_support::tempdir();
        let path = dir.path().join("rollout.jsonl");
        let png = "data:image/png;base64,aGVsbG8=";
        let records = [
            json!({"type":"response_item","payload":{"type":"custom_tool_call","call_id":"call"}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","item":{"type":"ImageView","id":"view","path":"/missing/or/deleted.png"}}}),
            json!({"type":"response_item","payload":{"type":"custom_tool_call_output","call_id":"call","output":[{"type":"input_image","image_url":png},{"type":"input_image","image_url":"https://example.com/tracker.png"},{"type":"input_image","image_url":"data:image/svg+xml;base64,PHN2Zz4="}]}}),
        ];
        let mut f = std::fs::File::create(&path).unwrap();
        for r in &records {
            writeln!(f, "{r}").unwrap();
        }
        let session = json!({"path":path});
        assert_eq!(read(&session, "view").unwrap()["images"], json!([png]));
        assert!(read(&session, "other-session-item").is_err());
        // Two pending calls make image ownership ambiguous, so don't guess.
        let mut f = std::fs::File::create(&path).unwrap();
        writeln!(
            f,
            "{}",
            json!({"type":"response_item","payload":{"type":"function_call","call_id":"other"}})
        )
        .unwrap();
        for r in &records {
            writeln!(f, "{r}").unwrap();
        }
        assert!(
            read(&session, "view")
                .unwrap_err()
                .to_string()
                .contains("unambiguously")
        );
    }
}
