//! `.npz` reading for VieNeu's heads (`vieneu_v3_heads.npz`): a zip of `.npy` arrays, little-endian `<f4`, `<f8` or
//! `<i8` in C order. Anything else (big-endian, Fortran order, other types) is refused, never guessed at.
use std::io::Read;
use std::path::Path;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Data {
    F32(Vec<f32>),
    F64(Vec<f64>),
    I64(Vec<i64>),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Array {
    pub shape: Vec<usize>,
    pub data: Data,
}

impl Array {
    /// The values as `f32`, as the reference's `.astype(np.float32)` makes them.
    pub(crate) fn into_f32(self) -> Vec<f32> {
        match self.data {
            Data::F32(v) => v,
            Data::F64(v) => v.into_iter().map(|x| x as f32).collect(),
            Data::I64(v) => v.into_iter().map(|x| x as f32).collect(),
        }
    }
}

/// Parses one `.npy` file.
pub(crate) fn parse(bytes: &[u8]) -> Result<Array, String> {
    if bytes.len() < 10 || &bytes[..6] != b"\x93NUMPY" {
        return Err("not a .npy file".into());
    }
    let (header_len, start) = match bytes[6] {
        1 => (u16::from_le_bytes([bytes[8], bytes[9]]) as usize, 10),
        2 | 3 if bytes.len() >= 12 => (u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize, 12),
        v => return Err(format!("unsupported .npy version {v}")),
    };
    let header = bytes.get(start..start + header_len).ok_or("truncated .npy header")?;
    let header = std::str::from_utf8(header).map_err(|_| "the .npy header is not text")?;
    let descr = field(header, "descr").ok_or("the .npy header names no type")?;
    let descr = descr.trim_matches(|c| c == '\'' || c == '"');
    if field(header, "fortran_order").map(str::trim) != Some("False") {
        return Err("only C-order arrays are read".into());
    }
    let shape = shape(header)?;
    let count: usize = shape.iter().product();
    let body = &bytes[start + header_len..];
    let size = match descr {
        "<f4" => 4,
        "<f8" | "<i8" => 8,
        other => return Err(format!("unsupported .npy type {other}")),
    };
    if body.len() != count * size {
        return Err(format!("the .npy body holds {} bytes, {} expected", body.len(), count * size));
    }
    let data = match descr {
        "<f4" => Data::F32(body.chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect()),
        "<f8" => Data::F64(body.chunks_exact(8).map(|c| f64::from_le_bytes(c.try_into().unwrap())).collect()),
        _ => Data::I64(body.chunks_exact(8).map(|c| i64::from_le_bytes(c.try_into().unwrap())).collect()),
    };
    Ok(Array { shape, data })
}

/// The text after `'key':` up to the next top-level comma (tuples kept whole).
fn field<'a>(header: &'a str, key: &str) -> Option<&'a str> {
    let at = header.find(&format!("'{key}'"))? + key.len() + 2;
    let rest = header[at..].trim_start().strip_prefix(':')?.trim_start();
    let mut depth = 0;
    for (i, c) in rest.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' | '}' if depth == 0 => return Some(rest[..i].trim()),
            _ => {}
        }
    }
    None
}

fn shape(header: &str) -> Result<Vec<usize>, String> {
    let raw = field(header, "shape").ok_or("the .npy header names no shape")?;
    let inner = raw.strip_prefix('(').and_then(|s| s.strip_suffix(')')).ok_or("the .npy shape is not a tuple")?;
    inner.split(',').map(str::trim).filter(|s| !s.is_empty()).map(|s| s.parse::<usize>().map_err(|_| format!("bad .npy dimension {s}"))).collect()
}

/// Every array of an `.npz`, by name (the entry's name without `.npy`).
pub(crate) fn read_npz(path: &Path) -> Result<std::collections::HashMap<String, Array>, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut out = std::collections::HashMap::new();
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(|e| e.to_string())?;
        let name = entry.name().map_err(|e| e.to_string())?;
        let Some(name) = name.strip_suffix(".npy").map(str::to_owned) else { continue };
        let mut bytes = Vec::with_capacity(entry.size() as usize);
        entry.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
        let array = parse(&bytes).map_err(|e| format!("{name}: {e}"))?;
        out.insert(name, array);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn npy(descr: &str, shape: &str, fortran: &str, body: &[u8]) -> Vec<u8> {
        let mut header = format!("{{'descr': '{descr}', 'fortran_order': {fortran}, 'shape': {shape}, }}");
        while (10 + header.len() + 1) % 64 != 0 {
            header.push(' ');
        }
        header.push('\n');
        let mut out = b"\x93NUMPY\x01\x00".to_vec();
        out.extend((header.len() as u16).to_le_bytes());
        out.extend(header.as_bytes());
        out.extend(body);
        out
    }

    fn le<T: Copy, const N: usize>(values: &[T], to: fn(T) -> [u8; N]) -> Vec<u8> {
        values.iter().flat_map(|&v| to(v)).collect()
    }

    #[test]
    fn reads_the_three_types_vieneu_uses_with_their_shapes() {
        let a = parse(&npy("<f4", "(2, 3)", "False", &le(&[1.0f32, 2.0, 3.0, 4.0, 5.0, 6.5], f32::to_le_bytes))).unwrap();
        assert_eq!(a, Array { shape: vec![2, 3], data: Data::F32(vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.5]) });
        let scalar = parse(&npy("<f8", "()", "False", &le(&[1e-5f64], f64::to_le_bytes))).unwrap();
        assert_eq!(scalar.shape, Vec::<usize>::new(), "a 0-d array holds one value");
        assert_eq!(scalar.into_f32(), vec![1e-5f32]);
        let ints = parse(&npy("<i8", "(3,)", "False", &le(&[-1i64, 0, 7], i64::to_le_bytes))).unwrap();
        assert_eq!(ints.data, Data::I64(vec![-1, 0, 7]));
    }

    #[test]
    fn refuses_what_it_would_have_to_guess_at() {
        let four = le(&[1.0f32; 4], f32::to_le_bytes);
        assert!(parse(&npy("<f4", "(2, 2)", "True", &four)).unwrap_err().contains("C-order"));
        assert!(parse(&npy(">f4", "(4,)", "False", &four)).unwrap_err().contains(">f4"));
        assert!(parse(&npy("<f2", "(4,)", "False", &four)).unwrap_err().contains("<f2"));
        assert!(parse(&npy("<f4", "(5,)", "False", &four)).unwrap_err().contains("16 bytes, 20 expected"));
        assert!(parse(b"PK\x03\x04 not npy").is_err());
    }

    #[test]
    fn an_npz_is_read_entry_by_entry_stored_or_deflated() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("heads.npz");
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        let stored = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        zip.start_file("text_emb.npy", stored).unwrap();
        zip.write_all(&npy("<f4", "(1, 2)", "False", &le(&[0.5f32, -0.5], f32::to_le_bytes))).unwrap();
        let deflated = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        zip.start_file("xvec_ln_eps.npy", deflated).unwrap();
        zip.write_all(&npy("<f4", "()", "False", &le(&[1e-5f32], f32::to_le_bytes))).unwrap();
        zip.finish().unwrap();
        let arrays = read_npz(&path).unwrap();
        assert_eq!(arrays.len(), 2);
        assert_eq!(arrays["text_emb"].shape, vec![1, 2]);
        assert_eq!(arrays["xvec_ln_eps"].clone().into_f32(), vec![1e-5]);
    }
}
