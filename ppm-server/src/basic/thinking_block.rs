//! ppm/319: what a Claude thinking block was. Its `signature` is base64 protobuf, and field 2 → field 1 →
//! field 8 says "thinking" (the model's own reasoning) or "narration" (a sentence written for the user before
//! a tool call). The browser never gets the signature: a `thinking` event gets flags instead.
//!
//! - `end: true`: the block has ended. With text it is that block; with empty content it closes the text
//!   streamed just before it (a live turn learns the kind only once the block is over).
//! - `narration: true`: the signature said exactly "narration". Everything unsure stays thinking, so that
//!   private reasoning is never shown as prose.
//! - `ms`: how long it took, when Claude Code recorded it.

use base64::Engine;
use serde_json::{json, Map, Value};

use crate::android::h2_grpc::{pb_read_field, PbVal};

/// The longest signature seen is 97,400 characters. A longer one than this is not read.
pub(crate) const SIGNATURE_MAX: usize = 256 * 1024;

pub(crate) fn is_narration(signature: &str) -> bool {
    if signature.len() > SIGNATURE_MAX {
        return false;
    }
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(signature) else { return false };
    field(&bytes, 2).and_then(|b| field(b, 1)).and_then(|b| field(b, 8)) == Some(b"narration".as_slice())
}

/// The first length-delimited field `number` of a protobuf message.
fn field(message: &[u8], number: u32) -> Option<&[u8]> {
    let mut pos = 0;
    while let Some((at, _, value)) = pb_read_field(message, &mut pos) {
        if at == number {
            return match value {
                PbVal::Bytes(bytes) => Some(bytes),
                _ => None,
            };
        }
    }
    None
}

/// Puts the flags of a block that has ended on its `thinking` event.
pub(crate) fn mark_ended(event: &mut Map<String, Value>, signature: Option<&str>, ms: Option<u64>) {
    event.insert("end".into(), json!(true));
    if signature.is_some_and(is_narration) {
        event.insert("narration".into(), json!(true));
    }
    if let Some(ms) = ms {
        event.insert("ms".into(), json!(ms));
    }
}

/// The marker for a block whose kind nothing said: it was thinking.
pub(crate) fn plain_end() -> Value {
    json!({"type": "thinking", "content": "", "end": true})
}

fn has_text(block: &Value) -> bool {
    block["type"] == "thinking" && block["thinking"].as_str().is_some_and(|t| !t.is_empty())
}

/// `ms` belongs to a record's block only when the record holds one thinking block.
pub(crate) fn only_ms(content: &Value, ms: &Value) -> Option<u64> {
    let blocks = content.as_array()?.iter().filter(|b| b["type"] == "thinking").count();
    ms.as_u64().filter(|_| blocks == 1)
}

/// The marker for the block just streamed, from the CLI's `assistant` record that follows it. `None`
/// when the record holds no thinking text, so it is not that block's.
pub(crate) fn live_end(frame: &Value) -> Option<Value> {
    let content = &frame["message"]["content"];
    let block = content.as_array()?.iter().rev().find(|b| has_text(b))?;
    let mut event = plain_end().as_object().cloned()?;
    mark_ended(&mut event, block["signature"].as_str(), only_ms(content, &frame["thinking_duration_ms"]));
    Some(Value::Object(event))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A length-delimited protobuf field, for signatures made up in the shape of the real ones.
    fn ld(number: u8, value: &[u8]) -> Vec<u8> {
        let mut out = vec![(number << 3) | 2];
        let mut len = value.len();
        while len >= 0x80 {
            out.push((len as u8 & 0x7f) | 0x80);
            len >>= 7;
        }
        out.push(len as u8);
        out.extend_from_slice(value);
        out
    }
    fn encode(bytes: &[u8]) -> String {
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }
    fn signed(kind: &[u8], padding: usize) -> String {
        let inner = [vec![0x30, 1], ld(8, kind)].concat();
        let middle = [ld(1, &inner), ld(3, &vec![b'x'; padding])].concat();
        encode(&[vec![0x08, 2], ld(2, &middle), ld(5, b"abc")].concat())
    }

    #[test]
    fn only_the_exact_word_is_narration() {
        assert!(is_narration(&signed(b"narration", 0)));
        for other in [&b"thinking"[..], b"narrations", b"Narration", b"", b"summary"] {
            assert!(!is_narration(&signed(other, 0)), "{}", String::from_utf8_lossy(other));
        }
    }

    #[test]
    fn a_long_signature_is_read_and_one_past_the_cap_is_not() {
        assert!(is_narration(&signed(b"narration", 70_000)));
        let over = signed(b"narration", SIGNATURE_MAX);
        assert!(over.len() > SIGNATURE_MAX);
        assert!(!is_narration(&over));
    }

    #[test]
    fn anything_broken_is_thinking() {
        let good = signed(b"narration", 0);
        let whole = base64::engine::general_purpose::STANDARD.decode(&good).unwrap();
        for bytes in [
            // Cut inside the field that holds the kind.
            whole[..8].to_vec(),
            // A length far past what is there, and one past usize.
            vec![0x12, 0xff, 0xff, 0xff, 0x0f, 1],
            vec![0x12, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01, 1],
            // A varint that never ends.
            vec![0xff; 40],
            // Field 2 as a number, and field 8 as one.
            vec![0x10, 5],
            ld(2, &ld(1, &[0x40, 5])),
            // Wire types nothing here reads.
            vec![0x13, 0x14],
            Vec::new(),
        ] {
            assert!(!is_narration(&encode(&bytes)), "{bytes:?}");
        }
        for text in ["", "not base64 !", "c2ln", &good[..good.len() - 1]] {
            assert!(!is_narration(text), "{text:?}");
        }
    }

    #[test]
    fn the_live_marker_takes_the_last_block_and_no_duration_when_there_are_two() {
        let block = |text: &str, kind: &[u8]| json!({"type": "thinking", "thinking": text, "signature": signed(kind, 0)});
        let frame = |content: Value| json!({"type": "assistant", "thinking_duration_ms": 900, "message": {"content": content}});
        assert_eq!(
            live_end(&frame(json!([block("a", b"narration")]))),
            Some(json!({"type": "thinking", "content": "", "end": true, "narration": true, "ms": 900}))
        );
        assert_eq!(
            live_end(&frame(json!([block("a", b"narration"), block("b", b"thinking")]))),
            Some(json!({"type": "thinking", "content": "", "end": true}))
        );
        assert_eq!(live_end(&frame(json!([block("", b"thinking")]))), None);
        assert_eq!(live_end(&frame(json!([{"type": "text", "text": "hi"}]))), None);
    }
}
