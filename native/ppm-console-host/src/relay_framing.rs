//! How the relay carries frames over a byte stream (the named pipe between PPM and the service):
//! each WebSocket message becomes one record, `u32 big-endian length || frame bytes`. PPM copies
//! records without reading them; the service and the viewer only ever see whole frames.

use std::io::{Read, Write};

/// Same ceiling the relay in PPM enforces, both ways.
pub const MAX_RECORD: usize = 4 * 1024 * 1024;

pub fn encode_record(frame: &[u8]) -> Result<Vec<u8>, String> {
    if frame.is_empty() || frame.len() > MAX_RECORD {
        return Err(format!("relay record of {} bytes", frame.len()));
    }
    let mut out = Vec::with_capacity(4 + frame.len());
    out.extend_from_slice(&(frame.len() as u32).to_be_bytes());
    out.extend_from_slice(frame);
    Ok(out)
}

pub fn write_record(w: &mut impl Write, frame: &[u8]) -> std::io::Result<()> {
    let rec = encode_record(frame).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
    w.write_all(&rec)?;
    w.flush()
}

/// Reads one record. `limit` is the caller's own bound (smaller before authentication).
pub fn read_record(r: &mut impl Read, limit: usize) -> std::io::Result<Vec<u8>> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len)?;
    let len = u32::from_be_bytes(len) as usize;
    if len == 0 || len > limit.min(MAX_RECORD) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, format!("relay record of {len} bytes")));
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body)?;
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_round_trip_and_bounds_hold() {
        let mut buf = Vec::new();
        write_record(&mut buf, b"\x01{}").unwrap();
        assert_eq!(&buf[..4], &[0, 0, 0, 3]);
        let mut r = &buf[..];
        assert_eq!(read_record(&mut r, 100).unwrap(), b"\x01{}");
        let mut r: &[u8] = &[0, 0, 1, 0, 1];
        assert!(read_record(&mut r, 100).is_err(), "over the caller's limit");
        assert!(encode_record(&[]).is_err());
    }
}
