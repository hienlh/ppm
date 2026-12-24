//! KorvaTTS ships two files in Supertonic 3's own formats, which sherpa-onnx's Supertonic does not read. The install
//! converts them inside the staged component, before the probe reads a word with it (ppm/177):
//!
//! - `unicode_indexer.json` (a JSON array, one entry per BMP code point) → `unicode_indexer.bin`, the same numbers as
//!   little-endian int32;
//! - the voice styles `voice_styles/<name>.json` → one `voice.bin`: six little-endian int64 (the ttl shape `[voices, 50,
//!   256]`, then the dp shape `[voices, 8, 16]`), then every voice's ttl as f32, then every voice's dp, voices in the
//!   order of their file names (their sids, [`super::catalog::KORVA_VOICES`]).
//!
//! Byte for byte what `korva_to_sherpa.py` (numpy) writes, which the phase-1 measurements ran: each number is read as a
//! double and rounded to the nearest float, as `np.asarray(..., dtype=np.float32)` does.
use serde::Deserialize;
use std::path::Path;

pub(crate) const INDEXER_JSON: &str = "unicode_indexer.json";
pub(crate) const INDEXER_BIN: &str = "unicode_indexer.bin";
pub(crate) const VOICE_BIN: &str = "voice.bin";
/// 65,536 int32.
const INDEXER_BIN_BYTES: u64 = 65_536 * 4;
/// The header, then ten voices of 50×256 ttl and 8×16 dp floats.
const VOICE_BIN_BYTES: u64 = 6 * 8 + 4 * 10 * (50 * 256 + 8 * 16);

/// Whether `dir` holds both converted files, whole.
pub(crate) fn converted(dir: &Path) -> bool {
    [(INDEXER_BIN, INDEXER_BIN_BYTES), (VOICE_BIN, VOICE_BIN_BYTES)].iter().all(|(f, n)| std::fs::metadata(dir.join(f)).is_ok_and(|m| m.is_file() && m.len() == *n))
}

/// Converts the staged KorvaTTS component in `dir` (its downloads already checked) for sherpa-onnx.
pub(crate) fn convert(dir: &Path) -> Result<(), String> {
    convert_with(dir, &super::catalog::korva_voice_files())?;
    if !converted(dir) {
        return Err("KorvaTTS: the converted files do not have the sizes this version expects".into());
    }
    Ok(())
}

/// [`convert`] for the named voice styles, in that order, without the size check (the tests' small fixtures).
fn convert_with(dir: &Path, voices: &[&str]) -> Result<(), String> {
    let read = |name: &str| std::fs::read(dir.join(name)).map_err(|e| format!("KorvaTTS: cannot read {name}: {e}"));
    let indexer: Vec<i64> = serde_json::from_slice(&read(INDEXER_JSON)?).map_err(|e| format!("KorvaTTS: {INDEXER_JSON}: {e}"))?;
    let mut bin = Vec::with_capacity(indexer.len() * 4);
    for n in indexer {
        // numpy would wrap a number past int32 without a word; such a table is not the pinned one.
        let n = i32::try_from(n).map_err(|_| format!("KorvaTTS: {INDEXER_JSON} holds {n}, outside int32"))?;
        bin.extend_from_slice(&n.to_le_bytes());
    }
    write(dir, INDEXER_BIN, &bin)?;

    if voices.is_empty() {
        return Err("KorvaTTS: no voice styles".into());
    }
    let (mut ttl, mut dp) = (Vec::new(), Vec::new());
    let mut shapes: Option<([usize; 2], [usize; 2])> = None;
    for name in voices {
        let style: Style = serde_json::from_slice(&read(name)?).map_err(|e| format!("KorvaTTS: {name}: {e}"))?;
        let t = style.style_ttl.first(name, "style_ttl")?;
        let d = style.style_dp.first(name, "style_dp")?;
        match shapes {
            None => shapes = Some((t.0, d.0)),
            Some(s) if s == (t.0, d.0) => {}
            Some(_) => return Err(format!("KorvaTTS: {name}'s style has another shape than the voices before it")),
        }
        ttl.extend(t.1);
        dp.extend(d.1);
    }
    let ([t1, t2], [d1, d2]) = shapes.unwrap_or_default();
    let n = voices.len();
    let mut out = Vec::with_capacity(48 + 4 * (ttl.len() + dp.len()));
    for dim in [n, t1, t2, n, d1, d2] {
        out.extend_from_slice(&(dim as i64).to_le_bytes());
    }
    for x in ttl.iter().chain(&dp) {
        out.extend_from_slice(&x.to_le_bytes());
    }
    write(dir, VOICE_BIN, &out)
}

fn write(dir: &Path, name: &str, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(dir.join(name), bytes).map_err(|e| format!("KorvaTTS: cannot write {name}: {e}"))
}

#[derive(Deserialize)]
struct Style {
    style_ttl: Tensor,
    style_dp: Tensor,
}

#[derive(Deserialize)]
struct Tensor {
    /// Nested arrays of `dims`' shape.
    data: serde_json::Value,
    dims: Vec<usize>,
}

impl Tensor {
    /// The first slice along the first axis (`reshape(dims)[0]`) as floats, and its shape.
    fn first(&self, voice: &str, field: &str) -> Result<([usize; 2], Vec<f32>), String> {
        let bad = |why: &str| format!("KorvaTTS: {voice}: {field} {why}");
        let [lead, a, b] = self.dims[..] else { return Err(bad("is not three-dimensional")) };
        if lead == 0 || a == 0 || b == 0 {
            return Err(bad("is empty"));
        }
        let mut flat = Vec::with_capacity(lead * a * b);
        flatten(&self.data, &mut flat).map_err(|_| bad("holds something other than numbers"))?;
        if flat.len() != lead * a * b {
            return Err(bad(&format!("holds {} numbers for dims {:?}", flat.len(), self.dims)));
        }
        flat.truncate(a * b);
        Ok(([a, b], flat))
    }
}

/// Every number of nested arrays, in order, each rounded from its double to the nearest float.
fn flatten(v: &serde_json::Value, out: &mut Vec<f32>) -> Result<(), ()> {
    match v {
        serde_json::Value::Array(items) => items.iter().try_for_each(|i| flatten(i, out)),
        serde_json::Value::Number(n) => {
            out.push(n.as_f64().ok_or(())? as f32);
            Ok(())
        }
        _ => Err(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn fixtures() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/tts/korva")
    }

    /// A staged folder holding the JSON inputs of a folder laid out as the repository is (`onnx/`, `voice_styles/`):
    /// flat, as the install fetches every file under its last name.
    fn staged(from: &Path) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::copy(from.join("onnx").join(INDEXER_JSON), dir.path().join(INDEXER_JSON)).unwrap();
        for e in std::fs::read_dir(from.join("voice_styles")).unwrap() {
            let e = e.unwrap();
            std::fs::copy(e.path(), dir.path().join(e.file_name())).unwrap();
        }
        dir
    }

    fn fixture_voices() -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(fixtures().join("in/voice_styles")).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }

    #[test]
    fn the_conversion_is_byte_for_byte_what_the_python_converter_writes() {
        // `in/` is a small KorvaTTS-shaped folder with awkward numbers (ties between two floats, subnormals, -0, integers
        // written without a point, exponents); `out/` is what `korva_to_sherpa.py` wrote from it (see the README there).
        let dir = staged(&fixtures().join("in"));
        let voices = fixture_voices();
        convert_with(dir.path(), &voices.iter().map(String::as_str).collect::<Vec<_>>()).unwrap();
        for f in [INDEXER_BIN, VOICE_BIN] {
            let got = std::fs::read(dir.path().join(f)).unwrap();
            let want = std::fs::read(fixtures().join("out").join(f)).unwrap();
            assert!(got == want, "{f}: {} bytes against {}; first difference at {:?}", got.len(), want.len(), got.iter().zip(&want).position(|(a, b)| a != b));
        }
    }

    #[test]
    fn real_korva_files_convert_as_python_did_when_a_download_is_named() {
        // Run by the verify script against the pinned download (`PPM_RS_KORVA_SNAPSHOT`, its `onnx/` and
        // `voice_styles/`) and the Python converter's output (`PPM_RS_KORVA_PYTHON_OUT`); skipped otherwise.
        let (Some(snapshot), Some(python)) = (std::env::var_os("PPM_RS_KORVA_SNAPSHOT"), std::env::var_os("PPM_RS_KORVA_PYTHON_OUT")) else {
            eprintln!("skipped: PPM_RS_KORVA_SNAPSHOT / PPM_RS_KORVA_PYTHON_OUT not set");
            return;
        };
        let dir = staged(Path::new(&snapshot));
        convert(dir.path()).unwrap();
        assert!(converted(dir.path()));
        for f in [INDEXER_BIN, VOICE_BIN] {
            assert!(std::fs::read(dir.path().join(f)).unwrap() == std::fs::read(Path::new(&python).join(f)).unwrap(), "{f}");
        }
        println!("REAL_KORVA_BYTE_EXACT=ok");
    }

    #[test]
    fn a_style_of_the_wrong_shape_or_a_table_past_int32_is_refused_and_a_cut_file_is_not_converted() {
        let dir = staged(&fixtures().join("in"));
        let voices = fixture_voices();
        let names: Vec<&str> = voices.iter().map(String::as_str).collect();
        // Another shape in the second voice.
        let second = dir.path().join(names[1]);
        let mut style: serde_json::Value = serde_json::from_slice(&std::fs::read(&second).unwrap()).unwrap();
        style["style_dp"]["dims"][1] = serde_json::json!(1);
        style["style_dp"]["data"][0] = serde_json::json!([style["style_dp"]["data"][0][0].clone()]);
        std::fs::write(&second, style.to_string()).unwrap();
        let err = convert_with(dir.path(), &names).unwrap_err();
        assert!(err.contains("another shape"), "{err}");
        // Numbers that do not fill the dims.
        style["style_dp"]["dims"][1] = serde_json::json!(5);
        std::fs::write(&second, style.to_string()).unwrap();
        assert!(convert_with(dir.path(), &names).unwrap_err().contains("numbers for dims"));
        // A table entry numpy would wrap.
        std::fs::write(dir.path().join(INDEXER_JSON), "[0, 2147483648]").unwrap();
        assert!(convert_with(dir.path(), &names).unwrap_err().contains("outside int32"));
        // The fixture is small, so its output never has the real sizes: `convert` refuses it, and a file of the real
        // size cut by one byte does not count.
        assert!(!converted(dir.path()));
        std::fs::File::create(dir.path().join(INDEXER_BIN)).unwrap().set_len(INDEXER_BIN_BYTES).unwrap();
        std::fs::File::create(dir.path().join(VOICE_BIN)).unwrap().set_len(VOICE_BIN_BYTES - 1).unwrap();
        assert!(!converted(dir.path()));
        std::fs::File::create(dir.path().join(VOICE_BIN)).unwrap().set_len(VOICE_BIN_BYTES).unwrap();
        assert!(converted(dir.path()));
    }
}
