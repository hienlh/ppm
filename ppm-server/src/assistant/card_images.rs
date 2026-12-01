//! Images on the user's reply to a PPM Assistant card, from PPM or from Telegram (TS `card-reply-images.ts`).
//!
//! The caller hands over payloads only — base64 and a media type — and never a path: the server decides where each
//! image is written, under a name it generates, so a reply cannot point the manager chat at any file of its choosing.
//! Validation is pure and runs before anything is written; a reply refused for any reason leaves nothing on disk. The
//! bytes are checked against the declared type by their signature, not trusted from the label.
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub const MAX_REPLY_IMAGES: usize = 5;
/// The longest base64 one image may be: the API measures its 5 MB per image on the base64, not on the bytes.
pub const MAX_REPLY_IMAGE_BASE64_CHARS: usize = 5_000_000;
pub const REPLY_IMAGE_SIZE_TEXT: &str = "3.7 MB";
/// Each side of an image must be under this once a request carries several.
pub const MAX_IMAGE_DIMENSION: u32 = 2000;

/// A payload that passed every check, with its decoded bytes kept for the write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidImage {
    pub data: String,
    pub media_type: String,
    pub bytes: Vec<u8>,
}

/// An image as it is forwarded: the payload for Claude, the server-written file for Codex.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WrittenImage {
    pub data: String,
    pub media_type: String,
    pub path: PathBuf,
}

fn extension(media_type: &str) -> Option<&'static str> {
    match media_type {
        "image/png" => Some("png"),
        "image/jpeg" => Some("jpg"),
        "image/gif" => Some("gif"),
        "image/webp" => Some("webp"),
        _ => None,
    }
}

fn matches_type(bytes: &[u8], media_type: &str) -> bool {
    match media_type {
        "image/png" => bytes.starts_with(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
        "image/jpeg" => bytes.starts_with(&[0xff, 0xd8, 0xff]),
        "image/gif" => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
        "image/webp" => bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"),
        _ => false,
    }
}

fn strict_base64(data: &str) -> bool {
    let body = data.trim_end_matches('=');
    data.len() % 4 == 0 && data.len() - body.len() <= 2 && body.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
}

/// Checks the `images` of a reply body: absent or empty is fine; otherwise at most five, each a supported type, at most
/// [`MAX_REPLY_IMAGE_BASE64_CHARS`] of base64 that decodes cleanly to bytes that really are that type, under
/// [`MAX_IMAGE_DIMENSION`] pixels on its longer side. Only `data` and `mediaType` are read from each entry.
pub fn validate_reply_images(raw: &Value) -> Result<Vec<ValidImage>, String> {
    if raw.is_null() {
        return Ok(vec![]);
    }
    let Some(list) = raw.as_array() else { return Err("images must be a list".into()) };
    if list.len() > MAX_REPLY_IMAGES {
        return Err(format!("A reply may carry at most {MAX_REPLY_IMAGES} images"));
    }
    let mut images = Vec::new();
    for (i, entry) in list.iter().enumerate() {
        let n = format!("Image {}", i + 1);
        if !entry.is_object() {
            return Err(format!("{n} is not an image"));
        }
        let Some((media_type, ext)) = entry["mediaType"].as_str().and_then(|m| extension(m).map(|e| (m, e))) else {
            return Err(format!("{n} must be a PNG, JPEG, GIF or WebP image"));
        };
        let Some(data) = entry["data"].as_str().filter(|d| !d.is_empty()) else { return Err(format!("{n} has no data")) };
        if data.len() > MAX_REPLY_IMAGE_BASE64_CHARS {
            return Err(format!("{n} is larger than {REPLY_IMAGE_SIZE_TEXT}"));
        }
        if !strict_base64(data) {
            return Err(format!("{n} is not valid base64"));
        }
        let bytes = STANDARD.decode(data).map_err(|_| format!("{n} is not valid base64"))?;
        // Round-tripping catches what the pattern lets through (stray bits after the last byte).
        if STANDARD.encode(&bytes) != data {
            return Err(format!("{n} is not valid base64"));
        }
        if !matches_type(&bytes, media_type) {
            return Err(format!("{n} is not the {} image it says it is", ext.to_uppercase()));
        }
        let Some((w, h)) = crate::basic::chat_misc::dimensions(&bytes).filter(|(w, h)| *w > 0 && *h > 0) else {
            return Err(format!("{n}'s size in pixels cannot be read"));
        };
        if w.max(h) >= MAX_IMAGE_DIMENSION {
            return Err(format!("{n} is {w}×{h} pixels; each side must be under {MAX_IMAGE_DIMENSION} pixels"));
        }
        images.push(ValidImage { data: data.to_owned(), media_type: media_type.to_owned(), bytes });
    }
    Ok(images)
}

/// Writes each image into PPM's uploads folder under a name the server makes up (`card-<8 hex>.<ext>`), where the chat's
/// history can draw it from later. All or nothing: a write that fails removes the ones already written.
pub fn write_reply_images(images: &[ValidImage], dir: &Path) -> std::io::Result<Vec<WrittenImage>> {
    let mut written: Vec<WrittenImage> = Vec::new();
    std::fs::create_dir_all(dir)?;
    for image in images {
        let name = format!("card-{}.{}", &uuid::Uuid::new_v4().to_string()[..8], extension(&image.media_type).unwrap_or("png"));
        let path = dir.join(name);
        // `create_new`: a name that already exists is never overwritten.
        let result = std::fs::OpenOptions::new().write(true).create_new(true).open(&path).and_then(|mut f| std::io::Write::write_all(&mut f, &image.bytes));
        if let Err(e) = result {
            for w in &written {
                let _ = std::fs::remove_file(&w.path);
            }
            return Err(e);
        }
        written.push(WrittenImage { data: image.data.clone(), media_type: image.media_type.clone(), path });
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A 1x1 PNG.
    pub const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

    #[test]
    fn a_good_png_passes_and_a_wrong_label_or_bad_base64_is_told_why() {
        assert_eq!(validate_reply_images(&json!([{"data":PNG,"mediaType":"image/png"}])).unwrap()[0].bytes.len(), 70);
        assert_eq!(validate_reply_images(&json!([{"data":PNG,"mediaType":"image/jpeg"}])).unwrap_err(), "Image 1 is not the JPG image it says it is");
        assert_eq!(validate_reply_images(&json!([{"data":"abc","mediaType":"image/png"}])).unwrap_err(), "Image 1 is not valid base64");
        assert_eq!(validate_reply_images(&json!([{"data":PNG,"mediaType":"image/bmp"}])).unwrap_err(), "Image 1 must be a PNG, JPEG, GIF or WebP image");
        assert_eq!(validate_reply_images(&json!("x")).unwrap_err(), "images must be a list");
        assert!(validate_reply_images(&Value::Null).unwrap().is_empty());
    }

    #[test]
    fn writing_keeps_the_server_chosen_names_and_the_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let images = validate_reply_images(&json!([{"data":PNG,"mediaType":"image/png","path":"/etc/passwd"}])).unwrap();
        let written = write_reply_images(&images, dir.path()).unwrap();
        assert!(written[0].path.starts_with(dir.path()) && written[0].path.extension().unwrap() == "png");
        assert_eq!(std::fs::read(&written[0].path).unwrap(), images[0].bytes);
    }
}
