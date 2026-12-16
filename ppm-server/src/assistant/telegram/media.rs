//! What a file is to Telegram, read from its bytes (never its name), and how a list of files is split
//! into the messages Telegram carries them in. Port of `telegram-media-kind.ts`,
//! `telegram-media-limits.ts` and `telegram-media-groups.ts` (TS `f5b0bc1c2` + `5be4b1810`).
//!
//! The picture rule. Telegram re-encodes a photo as a JPEG and shrinks it so its longest side is at
//! most 1280 px, so a 1280×4000 page screenshot arrives at about 410×1280 and its text can no longer
//! be read. A picture goes as a photo only when nothing would be shrunk, and as a document (byte for
//! byte, opened at full size) otherwise: a side over [`PHOTO_MAX_SIDE`], one side [`TALL_RATIO`]
//! times the other or more, over Telegram's 10 MB photo limit, or a size the bytes do not give.
//!
//! The group rule. `sendMediaGroup` takes 2 to [`MAX_TELEGRAM_ALBUM`] items of one family: photos with
//! videos, documents only with documents, audio only with audio. A group is also kept to
//! [`MEDIA_GROUP_MAX_BYTES`] in all, so one refused request never loses ten large files at once; a
//! file too large to share a group goes on its own. A group of one is sent with its kind's own call.

/// 10 MB a photo, 2 to 10 items in one group, 1024 characters of caption.
pub const MAX_TELEGRAM_PHOTO_BYTES: u64 = 10 * 1024 * 1024;
pub const MAX_TELEGRAM_ALBUM: usize = 10;
pub const MAX_TELEGRAM_CAPTION: usize = 1024;
/// What the Bot API takes in one `sendVideo`, `sendAudio` or `sendDocument`.
pub const MAX_TELEGRAM_UPLOAD_BYTES: u64 = 50 * 1024 * 1024;
/// The most bytes one `sendMediaGroup` carries in all.
pub const MEDIA_GROUP_MAX_BYTES: u64 = 20 * 1024 * 1024;
/// Longest side Telegram keeps for a photo; anything larger is shrunk to it.
pub const PHOTO_MAX_SIDE: u32 = 1280;
/// One side this many times the other: too tall (or wide) to read as a photo.
pub const TALL_RATIO: f64 = 2.5;

/// How Telegram shows one file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaAs {
    Photo,
    Video,
    Audio,
    /// A voice note (`sendVoice`): an Ogg/Opus file sent on its own.
    Voice,
    Document,
}

impl MediaAs {
    /// The Bot API's `type` for an item of `sendMediaGroup`.
    pub fn api_type(self) -> &'static str {
        match self {
            Self::Photo => "photo",
            Self::Video => "video",
            Self::Audio => "audio",
            // `sendMediaGroup` has no voice notes: in a group an Ogg/Opus clip goes as a document.
            Self::Voice | Self::Document => "document",
        }
    }
    /// Which items may share a `sendMediaGroup`: photos with videos; audio only with audio; documents
    /// with documents and voice notes (which then go as documents, TS 1aad36382).
    pub fn family(self) -> u8 {
        match self {
            Self::Photo | Self::Video => 0,
            Self::Audio => 1,
            Self::Voice | Self::Document => 2,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PictureSize {
    pub width: u32,
    pub height: u32,
}

fn ascii(b: &[u8], at: usize, len: usize) -> &[u8] {
    b.get(at..at + len).unwrap_or(&[])
}
fn u16be(b: &[u8], at: usize) -> u32 {
    (u32::from(b[at]) << 8) | u32::from(b[at + 1])
}
fn u16le(b: &[u8], at: usize) -> u32 {
    u32::from(b[at]) | (u32::from(b[at + 1]) << 8)
}
fn u24le(b: &[u8], at: usize) -> u32 {
    u32::from(b[at]) | (u32::from(b[at + 1]) << 8) | (u32::from(b[at + 2]) << 16)
}
fn u32be(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// A PNG, JPEG, GIF or WebP picture's size, or None when the bytes do not say.
pub fn picture_size(b: &[u8]) -> Option<PictureSize> {
    let ok = |width: u32, height: u32| (width > 0 && height > 0).then_some(PictureSize { width, height });
    if b.len() >= 24 && b[0] == 0x89 && ascii(b, 1, 3) == b"PNG" && ascii(b, 12, 4) == b"IHDR" {
        return ok(u32be(b, 16), u32be(b, 20));
    }
    if b.len() >= 10 && matches!(ascii(b, 0, 6), b"GIF87a" | b"GIF89a") {
        return ok(u16le(b, 6), u16le(b, 8));
    }
    if b.len() >= 30 && ascii(b, 0, 4) == b"RIFF" && ascii(b, 8, 4) == b"WEBP" {
        return match ascii(b, 12, 4) {
            b"VP8 " => ok(u16le(b, 26) & 0x3fff, u16le(b, 28) & 0x3fff),
            b"VP8L" => {
                let bits = u32::from_le_bytes([b[21], b[22], b[23], b[24]]);
                ok((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1)
            }
            b"VP8X" => ok(u24le(b, 24) + 1, u24le(b, 27) + 1),
            _ => None,
        };
    }
    if b.len() >= 4 && b[0] == 0xff && b[1] == 0xd8 {
        // Walk the segments to the first start-of-frame; every other marker carries its own length.
        let mut at = 2usize;
        while at + 9 < b.len() {
            if b[at] != 0xff {
                return None;
            }
            let marker = b[at + 1];
            if marker == 0xff {
                at += 1;
                continue;
            }
            if marker == 0xd8 || marker == 0x01 || (0xd0..=0xd7).contains(&marker) {
                at += 2;
                continue;
            }
            let is_frame = (0xc0..=0xcf).contains(&marker) && !matches!(marker, 0xc4 | 0xc8 | 0xcc);
            if is_frame {
                return ok(u16be(b, at + 7), u16be(b, at + 5));
            }
            at += 2 + u16be(b, at + 2) as usize;
        }
    }
    None
}

/// Photo or document for a picture of `bytes` bytes; see the module header for the rule.
pub fn picture_send_as(size: Option<PictureSize>, bytes: u64) -> MediaAs {
    let Some(size) = size else { return MediaAs::Document };
    if bytes > MAX_TELEGRAM_PHOTO_BYTES {
        return MediaAs::Document;
    }
    let long = size.width.max(size.height);
    let short = size.width.min(size.height);
    if long > PHOTO_MAX_SIDE || f64::from(long) >= TALL_RATIO * f64::from(short) {
        return MediaAs::Document;
    }
    MediaAs::Photo
}

/// How Telegram plays an audio file a card carries, read from its bytes (`card_files::stage::sniff_audio`),
/// with the MIME type it is uploaded as; None for anything that is not audio, which goes as a document.
///
/// An Ogg/Opus file goes as a voice note (`sendVoice`), the one call that plays Opus with one tap. Telegram
/// refused every audio group of Ogg/Opus clips (TS 1aad36382: "Wrong file identifier/HTTP URL specified"),
/// and `sendMediaGroup` has no voice notes, so several such clips still go as one document group
/// ([`MediaAs::family`]). Every other audio (MP3, M4A, WAV, FLAC, Ogg Vorbis) goes with `sendAudio`; the
/// Bot API documents only MP3 and M4A there, so the refused-audio fallback in `card_relay.rs` sends
/// anything Telegram refuses (400) again as a document.
pub fn telegram_audio(b: &[u8]) -> Option<(MediaAs, &'static str)> {
    let mime = crate::card_files::stage::sniff_audio(b)?;
    let as_ = if crate::card_files::stage::is_ogg_opus(b) { MediaAs::Voice } else { MediaAs::Audio };
    Some((as_, mime))
}

/// Splits items into groups Telegram accepts; each keeps the items' order within its family, and the
/// families come in the order their first item had.
pub fn group_media<T>(items: Vec<T>, kind: impl Fn(&T) -> (MediaAs, u64)) -> Vec<Vec<T>> {
    let mut families: Vec<(u8, Vec<T>)> = Vec::new();
    for item in items {
        let family = kind(&item).0.family();
        match families.iter_mut().find(|(f, _)| *f == family) {
            Some((_, members)) => members.push(item),
            None => families.push((family, vec![item])),
        }
    }
    let mut groups = Vec::new();
    for (_, members) in families {
        let mut current: Vec<T> = Vec::new();
        let mut bytes = 0u64;
        for item in members {
            let size = kind(&item).1;
            if !current.is_empty() && (current.len() >= MAX_TELEGRAM_ALBUM || bytes + size > MEDIA_GROUP_MAX_BYTES) {
                groups.push(std::mem::take(&mut current));
                bytes = 0;
            }
            current.push(item);
            bytes += size;
        }
        if !current.is_empty() {
            groups.push(current);
        }
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1024 * 1024;

    fn png_head(w: u32, h: u32) -> Vec<u8> {
        let mut b = vec![0u8; 33];
        b[..16].copy_from_slice(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, 0x49, 0x48, 0x44, 0x52]);
        b[16..20].copy_from_slice(&w.to_be_bytes());
        b[20..24].copy_from_slice(&h.to_be_bytes());
        b
    }

    fn jpeg_head(w: u16, h: u16) -> Vec<u8> {
        let mut b = vec![0xff, 0xd8, 0xff, 0xe0, 0, 16];
        b.extend([0u8; 14]);
        b.extend([0xff, 0xc0, 0, 17, 8]);
        b.extend(h.to_be_bytes());
        b.extend(w.to_be_bytes());
        b.push(3);
        b.extend([0u8; 9]);
        b
    }

    fn size(width: u32, height: u32) -> Option<PictureSize> {
        Some(PictureSize { width, height })
    }

    #[test]
    fn reads_png_jpeg_gif_and_webp_sizes_and_nothing_from_other_bytes() {
        assert_eq!(picture_size(&png_head(1280, 4000)), size(1280, 4000));
        assert_eq!(picture_size(&jpeg_head(4032, 3024)), size(4032, 3024));
        assert_eq!(picture_size(&[b"GIF89a".as_slice(), &[0x40, 0x01, 0xf0, 0x00]].concat()), size(320, 240));
        let mut vp8x = vec![0u8; 30];
        vp8x[..16].copy_from_slice(b"RIFF\0\0\0\0WEBPVP8X");
        vp8x[24..30].copy_from_slice(&[0x7f, 0x07, 0x00, 0xff, 0x04, 0x00]);
        assert_eq!(picture_size(&vp8x), size(1920, 1280));
        assert_eq!(picture_size(&[1u8; 64]), None);
        assert_eq!(picture_size(&[0xff, 0xd8, 0xff]), None);
    }

    #[test]
    fn a_picture_telegram_would_shrink_goes_as_a_document() {
        assert_eq!(picture_send_as(size(1280, 900), 300_000), MediaAs::Photo);
        assert_eq!(picture_send_as(size(800, 1280), 300_000), MediaAs::Photo);
        // The eVisa page: a full-page screenshot.
        assert_eq!(picture_send_as(size(1280, 4000), 900_000), MediaAs::Document);
        assert_eq!(picture_send_as(size(400, 1000), 50_000), MediaAs::Document);
        assert_eq!(picture_send_as(size(1000, 390), 50_000), MediaAs::Document);
        assert_eq!(picture_send_as(size(400, 999), 50_000), MediaAs::Photo);
        assert_eq!(picture_send_as(size(1281, 900), 300_000), MediaAs::Document);
        assert_eq!(picture_send_as(size(3000, 2000), 2 * MB), MediaAs::Document);
        assert_eq!(picture_send_as(size(1000, 800), 10 * MB + 1), MediaAs::Document);
        assert_eq!(picture_send_as(None, 1000), MediaAs::Document);
    }

    #[test]
    fn audio_is_read_from_the_bytes() {
        use MediaAs::*;
        assert_eq!(telegram_audio(b"ID3\x04\0"), Some((Audio, "audio/mpeg")));
        assert_eq!(telegram_audio(&[0xff, 0xfb, 0x90, 0x64]), Some((Audio, "audio/mpeg")));
        assert_eq!(telegram_audio(b"\0\0\0\x20ftypM4A \0\0\0\0"), Some((Audio, "audio/mp4")));
        assert_eq!(telegram_audio(b"RIFF\0\0\0\0WAVE"), Some((Audio, "audio/wav")));
        assert_eq!(telegram_audio(b"fLaC"), Some((Audio, "audio/flac")));
        let mut ogg = vec![0u8; 40];
        ogg[..4].copy_from_slice(b"OggS");
        ogg[26] = 1;
        ogg[28..36].copy_from_slice(b"OpusHead");
        assert_eq!(telegram_audio(&ogg), Some((Voice, "audio/ogg")), "Ogg/Opus is a voice note");
        ogg[28..36].copy_from_slice(b"\x01vorbis\0");
        assert_eq!(telegram_audio(&ogg), Some((Audio, "audio/ogg")));
        assert_eq!(telegram_audio(b"\0\0\0\x18ftypisom"), None);
        assert_eq!(telegram_audio(&png_head(10, 10)), None);
        assert_eq!(telegram_audio(b"%PDF-1.7"), None);
    }

    fn names(groups: &[Vec<(MediaAs, &'static str, u64)>]) -> Vec<Vec<&'static str>> {
        groups.iter().map(|g| g.iter().map(|i| i.1).collect()).collect()
    }

    #[test]
    fn groups_keep_one_family_ten_items_and_20_mb_at_most() {
        use MediaAs::*;
        let k = |i: &(MediaAs, &'static str, u64)| (i.0, i.2);
        let g = group_media(
            vec![(Document, "brief.pdf", 1000), (Photo, "a.png", 1000), (Audio, "1.m4a", 1000), (Video, "clip.mp4", 1000), (Audio, "2.m4a", 1000), (Document, "shot.png", 1000)],
            k,
        );
        assert_eq!(names(&g), [vec!["brief.pdf", "shot.png"], vec!["a.png", "clip.mp4"], vec!["1.m4a", "2.m4a"]]);
        assert_eq!(group_media((0..6).map(|_| (Audio, "x", 1000)).collect(), k).len(), 1);
        assert_eq!(group_media((0..23).map(|_| (Document, "x", 1000)).collect(), k).iter().map(Vec::len).collect::<Vec<_>>(), [10, 10, 3]);
        let g = group_media(
            vec![(Document, "a", 12 * MB), (Document, "b", 8 * MB), (Document, "c", MB), (Document, "clip", 45 * MB), (Document, "d", MB)],
            k,
        );
        assert_eq!(names(&g), [vec!["a", "b"], vec!["c"], vec!["clip"], vec!["d"]]);
    }
}
