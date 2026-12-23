//! The images of a queued message the person edits in place. Edit gives the composer only the message's text, in which a
//! marker line names each image sent with it (`[Attached image (contents included in this message): <path>]`, written by
//! the web's `buildMessageWithAttachments`); the pictures themselves (`images`, and `imagePaths` / `mediaPaths` beside
//! them) do not come back to the composer. So the edit keeps each original image whose marker line is still in the new
//! text, and drops one whose line the person deleted. An image with no marker line at all (a photo sent from Telegram)
//! cannot be deleted from the composer, so it always stays. An image added in the edit has its marker in front of the
//! text, so its payload goes first. The markers are the text's own: nothing is added to the text.

use serde_json::Value;

const INLINE_MARKER: &str = "[Attached image (contents included in this message): ";

/// The paths of the inline image markers in `text`, in order: the order of the message's `images`.
fn inline_paths(text: &str) -> Vec<&str> {
    text.match_indices(INLINE_MARKER)
        .filter_map(|(at, _)| {
            let rest = &text[at + INLINE_MARKER.len()..];
            rest.find(']').map(|end| &rest[..end])
        })
        .collect()
}

/// Gives the edit (`new`) the original's images whose markers it still has, after its own.
pub(crate) fn keep_images(original: &Value, new: &mut Value) {
    let text = new["content"].as_str().unwrap_or("").to_owned();
    let still = |path: &str| text.contains(&format!("{INLINE_MARKER}{path}]"));
    let marked = inline_paths(original["content"].as_str().unwrap_or(""));
    let images: Vec<&Value> = original["images"].as_array().into_iter().flatten().collect();
    let kept: Vec<Value> = images
        .iter()
        .enumerate()
        .filter(|(i, _)| marked.get(*i).is_none_or(|path| still(path)))
        .map(|(_, image)| (*image).clone())
        .collect();
    append(new, "images", kept);
    for key in ["imagePaths", "mediaPaths"] {
        let kept: Vec<Value> = original[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|p| p.as_str().is_some_and(|p| !p.is_empty() && text.contains(p)))
            .cloned()
            .collect();
        append(new, key, kept);
    }
}

/// Puts `kept` after what `new[key]` already has, leaving out what is there already.
fn append(new: &mut Value, key: &str, kept: Vec<Value>) {
    if kept.is_empty() {
        return;
    }
    let mut list = new[key].as_array().cloned().unwrap_or_default();
    for item in kept {
        if !list.contains(&item) {
            list.push(item);
        }
    }
    new[key] = Value::Array(list);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn markers_are_read_in_order_and_a_path_is_kept_only_while_named() {
        let text = format!("{INLINE_MARKER}/a.png]\n{INLINE_MARKER}/b.png]\n\nhello");
        assert_eq!(inline_paths(&text), vec!["/a.png", "/b.png"]);
        let original = json!({"content": text, "images": ["A", "B"], "imagePaths": ["/a.png", "/b.png"], "mediaPaths": ["/clip.mp4"]});
        let mut new = json!({"content": format!("{INLINE_MARKER}/b.png]\n\nhello again")});
        keep_images(&original, &mut new);
        assert_eq!(new["images"], json!(["B"]));
        assert_eq!(new["imagePaths"], json!(["/b.png"]));
        assert!(new.get("mediaPaths").is_none(), "{new}");
    }
}
