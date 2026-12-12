//! How a voice reply is found again (TS `shared/voice-reply-events.ts`): under the recording that opened the turn, the
//! turn's id and the answer's text. The browser works the text key out from the answer it shows, so
//! [`answer_text_hash`] must give exactly what the web's `answerTextHash` gives: cyrb53 over the UTF-16 code units of
//! the NFC text with every JavaScript `\s` character removed.
use icu_normalizer::ComposingNormalizerBorrowed;

pub fn key_for_voice(path: &str) -> String {
    format!("voice:{path}")
}
pub fn key_for_turn(turn_id: &str) -> String {
    format!("turn:{turn_id}")
}
pub fn key_for_text(text: &str) -> String {
    format!("text:{}", answer_text_hash(text))
}

/// JavaScript's `\s`: Unicode `White_Space` without U+0085, plus U+FEFF.
fn is_js_space(c: char) -> bool {
    c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}')
}

pub fn answer_text_hash(text: &str) -> String {
    let nfc = ComposingNormalizerBorrowed::new_nfc().normalize(text);
    let squeezed: String = nfc.chars().filter(|c| !is_js_space(*c)).collect();
    let (mut h1, mut h2): (u32, u32) = (0xdead_beef, 0x41c6_ce57);
    for ch in squeezed.encode_utf16() {
        let ch = u32::from(ch);
        h1 = (h1 ^ ch).wrapping_mul(2_654_435_761);
        h2 = (h2 ^ ch).wrapping_mul(1_597_334_677);
    }
    h1 = (h1 ^ (h1 >> 16)).wrapping_mul(2_246_822_507) ^ (h2 ^ (h2 >> 13)).wrapping_mul(3_266_489_909);
    h2 = (h2 ^ (h2 >> 16)).wrapping_mul(2_246_822_507) ^ (h1 ^ (h1 >> 13)).wrapping_mul(3_266_489_909);
    let value = (u64::from(h2 & 2_097_151) << 32) | u64::from(h1);
    format!("{value:x}")
}

/// Every key one answer's reply is stored under (`voiceReplyKeysOf`).
pub fn keys_of(text: &str, voice_path: Option<&str>, turn_id: Option<&str>) -> Vec<String> {
    let mut keys = Vec::new();
    if let Some(p) = voice_path.filter(|p| !p.is_empty()) {
        keys.push(key_for_voice(p));
    }
    if let Some(t) = turn_id.filter(|t| !t.is_empty()) {
        keys.push(key_for_turn(t));
    }
    if text.chars().any(|c| !is_js_space(c)) {
        keys.push(key_for_text(text));
    }
    keys
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Values from the web's own `answerTextHash` (Bun, `src/shared/voice-reply-events.ts`).
    #[test]
    fn the_text_key_is_the_one_the_browser_works_out() {
        assert_eq!(answer_text_hash(""), "bdcb81aee8d83");
        assert_eq!(answer_text_hash("Hello world"), "17fd461aa36556");
        assert_eq!(answer_text_hash("Hello\n  world\u{a0}"), "17fd461aa36556");
        assert_eq!(answer_text_hash("Dạ, em đã xem xong"), "3c0e6f834fb2d");
        assert_eq!(answer_text_hash("Da\u{323}, em đa\u{303} xem xong"), "3c0e6f834fb2d");
        // U+0085 is no `\s` in JavaScript, U+FEFF is; an emoji is two code units.
        assert_eq!(answer_text_hash("emoji 😀 x\u{85}y"), "1a3721198e1541");
        assert_eq!(answer_text_hash("\u{feff}a"), "1c2ba782c97901");
    }

    #[test]
    fn keys_come_in_the_order_the_web_reads_them() {
        assert_eq!(keys_of("hi", Some("/u/a-voice-1.webm"), Some("t1")), ["voice:/u/a-voice-1.webm", "turn:t1", &key_for_text("hi")]);
        assert_eq!(keys_of("  \n", None, None), Vec::<String>::new());
    }
}
