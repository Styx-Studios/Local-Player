//! The file being played, read only while someone still wants it.
//!
//! Opening a large file, or one on a slow disk, may take seconds, and the engine's thread does nothing else meanwhile.
//! Every read asks whether the `play` it is for is still the last one: when another file was chosen, or the person
//! stopped, the read fails, and with it the opening (or the extraction of the subtitles) of what nobody waits for any
//! more.

use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use filmcraft_media::SharedReader;
use filmcraft_media::reader::{ByteReader, FileReader};
use symphonia::core::io::MediaSource;

/// The `play` something is for (its number), and the last one there was.
#[derive(Clone, Debug, Default)]
pub struct Wanted {
    of: u64,
    last: Arc<AtomicU64>,
}

impl Wanted {
    pub(super) fn new(of: u64, last: Arc<AtomicU64>) -> Self {
        Self { of, last }
    }

    pub fn still(&self) -> bool {
        self.last.load(Ordering::Acquire) == self.of
    }
}

/// A read this long asks again half way: a whole file may be asked for at once.
const PIECE: usize = 1024 * 1024;

struct Reading {
    file: FileReader,
    wanted: Wanted,
}

impl ByteReader for Reading {
    fn len(&self) -> u64 {
        self.file.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let mut at = offset;
        for piece in buf.chunks_mut(PIECE) {
            if !self.wanted.still() {
                return Err(io::Error::other("another file was chosen"));
            }
            self.file.read_at(at, piece)?;
            at = at.saturating_add(piece.len() as u64);
        }
        Ok(())
    }
}

/// A file open for reading: for the vendored readers as they take it, and as a stream for symphonia.
#[derive(Clone)]
pub struct MediaFile {
    reader: SharedReader,
}

impl MediaFile {
    pub fn open(path: &Path, wanted: Wanted) -> io::Result<Self> {
        Ok(Self { reader: Arc::new(Reading { file: FileReader::open(path)?, wanted }) })
    }

    pub fn reader(&self) -> SharedReader {
        self.reader.clone()
    }

    pub(super) fn stream(&self) -> Stream {
        Stream { reader: self.reader.clone(), at: 0 }
    }

    pub(super) fn len(&self) -> u64 {
        self.reader.len()
    }

    /// The first `len` bytes, or what there is.
    pub(super) fn head(&self, len: usize) -> io::Result<Vec<u8>> {
        filmcraft_media::reader::read_range(&*self.reader, 0, len)
    }
}

pub(super) struct Stream {
    reader: SharedReader,
    at: u64,
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = usize::try_from(self.reader.len().saturating_sub(self.at)).unwrap_or(usize::MAX);
        let len = buf.len().min(left);
        self.reader.read_at(self.at, &mut buf[..len])?;
        self.at += len as u64;
        Ok(len)
    }
}

impl Seek for Stream {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let at = match to {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::End(by) => self.reader.len().checked_add_signed(by),
            SeekFrom::Current(by) => self.at.checked_add_signed(by),
        };
        self.at = at.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "a position before the start"))?;
        Ok(self.at)
    }
}

impl MediaSource for Stream {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        Some(self.reader.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(bytes: &[u8], wanted: Wanted) -> MediaFile {
        let path = crate::scratch::folder("media-file").join("file.bin");
        std::fs::write(&path, bytes).unwrap();
        MediaFile::open(&path, wanted).unwrap()
    }

    #[test]
    fn a_stream_reads_and_seeks_like_a_file() {
        let mut stream = file(b"0123456789", Wanted::default()).stream();
        let mut buf = [0u8; 4];
        assert_eq!(stream.read(&mut buf).unwrap(), 4);
        assert_eq!(&buf, b"0123");
        assert_eq!(stream.seek(SeekFrom::Current(4)).unwrap(), 8);
        assert_eq!(stream.read(&mut buf).unwrap(), 2, "only what is left");
        assert_eq!(stream.read(&mut buf).unwrap(), 0, "the end");
        assert_eq!(stream.seek(SeekFrom::End(-3)).unwrap(), 7);
        let mut rest = String::new();
        stream.read_to_string(&mut rest).unwrap();
        assert_eq!(rest, "789");
        assert_eq!(stream.seek(SeekFrom::Start(50)).unwrap(), 50);
        assert_eq!(stream.read(&mut buf).unwrap(), 0, "past the end");
        assert!(stream.seek(SeekFrom::End(-11)).is_err());
        assert_eq!((stream.byte_len(), stream.is_seekable()), (Some(10), true));
    }

    /// The next file is chosen while this one is being read: the reading stops there, for every reader of it.
    #[test]
    fn nothing_more_is_read_of_a_file_nobody_wants() {
        let last = Arc::new(AtomicU64::new(7));
        let file = file(&[1; 3 * PIECE], Wanted::new(7, last.clone()));
        let mut stream = file.stream();
        let mut buf = vec![0; 2 * PIECE + 5];
        assert!(file.reader().read_at(3, &mut buf).is_ok() && buf.iter().all(|b| *b == 1));
        assert!(stream.read(&mut buf[..10]).is_ok());
        last.store(8, Ordering::Release);
        assert!(file.reader().read_at(3, &mut buf).is_err());
        assert!(stream.read(&mut buf[..10]).is_err());
        assert!(file.head(10).is_err());
    }
}
