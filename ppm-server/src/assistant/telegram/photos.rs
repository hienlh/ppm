//! A photo sent to the bot, fetched so it can go into a turn as an image (`assistant-telegram-photos.ts`).
//!
//! Telegram sends every size it made of a photo, smallest first. The largest one that fits is taken — a screenshot of an
//! error is only useful if it can be read — where fitting means under the byte cap and under the API's per-image pixel
//! limit on its longer side: once a request carries several images the API refuses any that large, and that refusal
//! fails every later turn. The download itself refuses anything over the cap whatever the size Telegram declared.
use super::{client::Client, ports::Image};
use base64::Engine;
use serde_json::Value;

pub const MAX_PHOTO_BYTES: u64 = 5 * 1024 * 1024;
/// The longest side, in pixels, at which the API starts refusing an image once a request carries several of them.
pub const MAX_IMAGE_DIMENSION: i64 = 2000;

/// A byte cap and how it is said to a person ("5 MB").
#[derive(Clone, Copy)]
pub struct Cap {
    pub max_bytes: u64,
    pub size_text: &'static str,
}
pub const DEFAULT_CAP: Cap = Cap { max_bytes: MAX_PHOTO_BYTES, size_text: "5 MB" };

pub struct FetchedPhotos {
    pub images: Vec<Image>,
    pub failures: Vec<String>,
    pub dropped: usize,
}

/// The photos of one message or album, at most `max` of them, in order: what was fetched, why each
/// photo that was not failed, and how many were left out over the limit.
pub async fn fetch_photos(client: &Client, photos: &[Vec<Value>], max: usize, cap: Cap) -> FetchedPhotos {
    let mut images = Vec::new();
    let mut failures = Vec::new();
    for sizes in photos.iter().take(max) {
        match fetch_photo(client, sizes, cap).await {
            Ok(img) => images.push(img),
            Err(reason) => failures.push(reason),
        }
    }
    FetchedPhotos { images, failures, dropped: photos.len().saturating_sub(max) }
}

fn media_type(ext: &str) -> Option<&'static str> {
    Some(match ext {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "webp" => "image/webp",
        "gif" => "image/gif",
        _ => return None,
    })
}

/// The size to fetch: the largest under the pixel limit on its longer side that declares itself under the byte cap (or
/// declares no size at all).
pub fn pick_photo_size(sizes: &[Value], max_bytes: u64) -> Option<&Value> {
    let side = |s: &Value, k: &str| s[k].as_i64().unwrap_or(0);
    sizes
        .iter()
        .filter(|s| s["file_size"].as_u64().is_none_or(|n| n <= max_bytes) && side(s, "width").max(side(s, "height")) < MAX_IMAGE_DIMENSION)
        .fold(None, |best: Option<&Value>, s| match best {
            Some(b) if side(s, "width") * side(s, "height") <= side(b, "width") * side(b, "height") => Some(b),
            _ => Some(s),
        })
}

/// The photo as an image, or why it could not be fetched (said to the user).
pub async fn fetch_photo(client: &Client, sizes: &[Value], cap: Cap) -> Result<Image, String> {
    let Some(size) = pick_photo_size(sizes, cap.max_bytes) else {
        let bytes_fit = sizes.iter().any(|s| s["file_size"].as_u64().is_none_or(|n| n <= cap.max_bytes));
        return Err(if bytes_fit {
            format!("The photo is too large: Telegram has no copy under {MAX_IMAGE_DIMENSION} pixels a side.")
        } else {
            format!("The photo is larger than {}.", cap.size_text)
        });
    };
    let file = client.get_file(size["file_id"].as_str().unwrap_or("")).await;
    let Some(path) = file.as_ref().ok().and_then(|f| f["file_path"].as_str()).filter(|p| !p.is_empty()) else {
        return Err("Telegram did not hand over the photo.".into());
    };
    let ext = path.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).filter(|e| e.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')).unwrap_or_else(|| "jpg".into());
    let Some(media) = media_type(&ext) else { return Err("That kind of image is not supported.".into()) };
    match client.download_file(path, cap.max_bytes).await {
        Ok(bytes) => Ok(Image { data: base64::engine::general_purpose::STANDARD.encode(bytes), media_type: media.into() }),
        Err(f) if f.description == "file too large" => Err(format!("The photo is larger than {}.", cap.size_text)),
        Err(_) => Err("The photo could not be downloaded.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::super::client::fake::{client, Fake};
    use super::*;
    use serde_json::json;

    fn size(id: &str, w: i64, h: i64, bytes: Option<u64>) -> Value {
        let mut s = json!({"file_id":id,"width":w,"height":h});
        if let Some(b) = bytes {
            s["file_size"] = json!(b);
        }
        s
    }

    #[test]
    fn the_largest_size_under_both_limits_is_taken() {
        let sizes = [size("a", 90, 90, Some(1000)), size("b", 1280, 720, Some(4_000_000)), size("c", 2560, 1440, Some(4_000_000)), size("d", 1900, 1000, Some(6_000_000))];
        // c is over the pixel limit and d over the byte cap: b is the largest that is neither.
        assert_eq!(pick_photo_size(&sizes, MAX_PHOTO_BYTES).unwrap()["file_id"], "b");
        // A size declaring none counts as fitting; the dimension limit is strict (2000 is already over).
        assert_eq!(pick_photo_size(&[size("n", 1999, 10, None), size("x", 2000, 10, None)], MAX_PHOTO_BYTES).unwrap()["file_id"], "n");
        assert!(pick_photo_size(&[size("x", 2000, 10, Some(1))], MAX_PHOTO_BYTES).is_none());
        // Equal areas keep the first.
        assert_eq!(pick_photo_size(&[size("p", 100, 50, None), size("q", 50, 100, None)], MAX_PHOTO_BYTES).unwrap()["file_id"], "p");
    }

    #[tokio::test]
    async fn a_photo_is_fetched_as_base64_and_each_failure_has_its_own_words() {
        let fake = Fake::new();
        fake.add_file("f1", "photos/file_1.png", &[1, 2, 3]);
        fake.add_file("f2", "photos/file_2.bmp", &[1]);
        fake.add_file("big", "photos/file_3.jpg", &vec![0u8; 20]);
        let c = client(&fake);
        let ok = fetch_photo(&c, &[size("f1", 10, 10, None)], DEFAULT_CAP).await.unwrap();
        assert_eq!((ok.data.as_str(), ok.media_type.as_str()), ("AQID", "image/png"));
        assert_eq!(fetch_photo(&c, &[size("f2", 10, 10, None)], DEFAULT_CAP).await.unwrap_err(), "That kind of image is not supported.");
        assert_eq!(fetch_photo(&c, &[size("nope", 10, 10, None)], DEFAULT_CAP).await.unwrap_err(), "Telegram did not hand over the photo.");
        let tiny = Cap { max_bytes: 10, size_text: "10 bytes" };
        assert_eq!(fetch_photo(&c, &[size("big", 10, 10, None)], tiny).await.unwrap_err(), "The photo is larger than 10 bytes.");
        assert_eq!(fetch_photo(&c, &[size("big", 10, 10, Some(20))], tiny).await.unwrap_err(), "The photo is larger than 10 bytes.");
        assert_eq!(
            fetch_photo(&c, &[size("z", 4000, 3000, Some(5))], DEFAULT_CAP).await.unwrap_err(),
            "The photo is too large: Telegram has no copy under 2000 pixels a side."
        );
    }
}
