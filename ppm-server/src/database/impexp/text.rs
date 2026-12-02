//! Each preview has its own offset, including concurrent readers of the same upload.
use std::{
    fs::File,
    io::{self, BufRead, BufReader, Read},
};

pub(super) struct Positioned<'a> {
    pub file: &'a File,
    pub offset: u64,
}
impl Read for Positioned<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = crate::storage::platform_win::read_at(self.file, buf, self.offset)?;
        self.offset += n as u64;
        Ok(n)
    }
}

enum Encoding {
    Utf8,
    Little,
    Big,
}
pub(super) struct Text<R: Read> {
    reader: BufReader<R>,
    encoding: Encoding,
    peeked: Option<char>,
}
impl<R: Read> Text<R> {
    pub fn new(reader: R) -> Result<Self, String> {
        let mut reader = BufReader::with_capacity(32768, reader);
        let head = reader.fill_buf().map_err(|e| e.to_string())?;
        let (encoding, skip) = if head.starts_with(&[0xff, 0xfe]) {
            (Encoding::Little, 2)
        } else if head.starts_with(&[0xfe, 0xff]) {
            (Encoding::Big, 2)
        } else {
            (
                Encoding::Utf8,
                if head.starts_with(&[0xef, 0xbb, 0xbf]) {
                    3
                } else {
                    0
                },
            )
        };
        reader.consume(skip);
        Ok(Self {
            reader,
            encoding,
            peeked: None,
        })
    }
    fn invalid(&self) -> String {
        match self.encoding{
        Encoding::Utf8=>"The file is not UTF-8 text: save it as UTF-8, or as UTF-16 with a byte order mark, and add it again",
        Encoding::Little=>"The file is not UTF-16LE text, though its byte order mark says it is",
        Encoding::Big=>"The file is not UTF-16BE text, though its byte order mark says it is",
    }.into()
    }
    fn byte(&mut self) -> Result<Option<u8>, String> {
        let buf = self.reader.fill_buf().map_err(|e| e.to_string())?;
        let first = buf.first().copied();
        if first.is_some() {
            self.reader.consume(1);
        }
        Ok(first)
    }
    fn unit(&mut self, first: u8) -> Result<u16, String> {
        let second = self.byte()?.ok_or_else(|| self.invalid())?;
        Ok(match self.encoding {
            Encoding::Little => u16::from_le_bytes([first, second]),
            _ => u16::from_be_bytes([first, second]),
        })
    }
    fn decode(&mut self) -> Result<Option<char>, String> {
        let Some(first) = self.byte()? else {
            return Ok(None);
        };
        let c = match self.encoding {
            Encoding::Utf8 => {
                if first < 128 {
                    return Ok(Some(first as char));
                }
                let n = match first {
                    0xc2..=0xdf => 2,
                    0xe0..=0xef => 3,
                    0xf0..=0xf4 => 4,
                    _ => return Err(self.invalid()),
                };
                let mut buf = [first; 4];
                for b in &mut buf[1..n] {
                    *b = self.byte()?.ok_or_else(|| self.invalid())?;
                }
                std::str::from_utf8(&buf[..n])
                    .ok()
                    .and_then(|s| s.chars().next())
            }
            _ => {
                let high = self.unit(first)?;
                if (0xd800..=0xdbff).contains(&high) {
                    let b = self.byte()?.ok_or_else(|| self.invalid())?;
                    let low = self.unit(b)?;
                    if !(0xdc00..=0xdfff).contains(&low) {
                        return Err(self.invalid());
                    }
                    char::from_u32(
                        0x10000 + (((high - 0xd800) as u32) << 10) + (low - 0xdc00) as u32,
                    )
                } else {
                    char::from_u32(high as u32)
                }
            }
        };
        c.map(Some).ok_or_else(|| self.invalid())
    }
    pub fn peek(&mut self) -> Result<Option<char>, String> {
        if self.peeked.is_none() {
            self.peeked = self.decode()?;
        }
        Ok(self.peeked)
    }
    pub fn next(&mut self) -> Result<Option<char>, String> {
        if self.peeked.is_some() {
            Ok(self.peeked.take())
        } else {
            self.decode()
        }
    }
}
