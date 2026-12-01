//! The one way a memory file is opened and read, for the index's scan and for a tool's read by id: only a regular file (never a link
//! followed, never a pipe waited on), and never more than `LIMIT` bytes, refused by its size before any byte is read.
use std::{
    fs,
    io::{self, ErrorKind, Read},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

pub(super) const LIMIT: u64 = 50 * 1024 * 1024;
pub(super) const TOO_BIG: &str = "Memory file exceeds 50 MiB";

/// The open file and its metadata, or `None` when there is no such file or it is not a regular one (a folder, a pipe). A symlink is
/// an error, not followed.
pub(super) fn open_regular(path: &Path) -> io::Result<Option<(fs::File, fs::Metadata)>> {
    let file = match fs::File::options()
        .read(true)
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .open(path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let meta = file.metadata()?;
    Ok(meta.is_file().then_some((file, meta)))
}

/// The whole file as text, or `TOO_BIG` when it holds more than `LIMIT` bytes (by its size, and again by what was read).
pub(super) fn read_bounded(file: fs::File, meta: &fs::Metadata) -> io::Result<String> {
    if meta.len() > LIMIT {
        return Err(io::Error::new(ErrorKind::InvalidData, TOO_BIG));
    }
    let mut text = String::new();
    file.take(LIMIT + 1).read_to_string(&mut text)?;
    if text.len() as u64 > LIMIT {
        return Err(io::Error::new(ErrorKind::InvalidData, TOO_BIG));
    }
    Ok(text)
}
