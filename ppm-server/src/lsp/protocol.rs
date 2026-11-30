use serde_json::Value;
use std::io::{self, ErrorKind};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const MAX_HEADER: u64 = 4096;
const MAX_BODY: usize = 64 * 1024 * 1024;

pub async fn write(writer: &mut (impl AsyncWrite + Unpin), message: &Value) -> io::Result<()> {
    let bytes = serde_json::to_vec(message)?;
    writer
        .write_all(format!("Content-Length: {}\r\n\r\n", bytes.len()).as_bytes())
        .await?;
    writer.write_all(&bytes).await?;
    writer.flush().await
}

// A single reader task must own the pipe throughout the session. Cancelling read_exact
// midway through a frame would leave the next reader inside a JSON body.
pub async fn read(reader: &mut (impl AsyncBufRead + Unpin)) -> io::Result<Value> {
    loop {
        let mut remaining = MAX_HEADER;
        let mut size = None;
        let mut line = Vec::new();
        loop {
            line.clear();
            let count = (&mut *reader)
                .take(remaining)
                .read_until(b'\n', &mut line)
                .await?;
            if count == 0 {
                return Err(io::Error::new(
                    ErrorKind::UnexpectedEof,
                    "truncated LSP header",
                ));
            }
            remaining -= count as u64;
            if line == b"\r\n" {
                break;
            }
            if remaining == 0 {
                return Err(io::Error::new(
                    ErrorKind::InvalidData,
                    "oversized LSP header",
                ));
            }
            if let Some((name, value)) = std::str::from_utf8(&line)
                .ok()
                .and_then(|s| s.split_once(':'))
            {
                if name.trim().eq_ignore_ascii_case("Content-Length") && size.is_none() {
                    size = Some(
                        value
                            .trim()
                            .parse::<usize>()
                            .ok()
                            .filter(|n| *n <= MAX_BODY)
                            .ok_or_else(|| {
                                io::Error::new(ErrorKind::InvalidData, "invalid LSP length")
                            })?,
                    );
                }
            }
        }
        let mut bytes =
            vec![
                0;
                size.ok_or_else(|| io::Error::new(ErrorKind::InvalidData, "missing LSP length"))?
            ];
        reader.read_exact(&mut bytes).await?;
        if let Ok(message) = serde_json::from_slice(&bytes) {
            return Ok(message);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::io::BufReader;

    #[tokio::test]
    async fn fragmented_utf8_survives_an_unreadable_previous_message() {
        let expected = json!({"id":1,"result":"Chào Thăng 👋"});
        let mut frames = b"content-length: 1\r\n\r\n?".to_vec();
        write(&mut frames, &expected).await.unwrap();
        let mut reader = BufReader::with_capacity(1, &frames[..]);
        assert_eq!(read(&mut reader).await.unwrap(), expected);
    }

    #[tokio::test]
    async fn rejects_unbounded_headers_and_bodies() {
        for frame in [
            vec![b'x'; 4097],
            b"Content-Length: 67108865\r\n\r\n".to_vec(),
        ] {
            assert_eq!(
                read(&mut &frame[..]).await.unwrap_err().kind(),
                ErrorKind::InvalidData
            );
        }
    }
}
