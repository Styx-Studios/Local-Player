//! The socket of one control connection, shared by its two halves.

use std::io::{IoSlice, IoSliceMut, Read, Write};
use std::net::TcpStream;
use std::ops::Deref;
use std::sync::Arc;

/// The socket of one control connection: what the [`super::Gate`] hands to the app's request loop,
/// as the reading half (in a `BufReader`) and the writing half. Both are the same socket, which
/// closes when the last of them (and of their clones) is dropped.
///
/// Not a pair of `TcpStream`s: [`TcpStream::try_clone`] makes a second handle, which on Windows is
/// inheritable. Every program the app started while a client was connected kept a copy of the
/// connection, and the client saw the app close only when that program ended. Everything a
/// `TcpStream` does by reference (timeouts, `shutdown`, `peer_addr`) is here through `Deref`; a
/// timeout set on one half holds for the other, as on any single socket. Do not reach for
/// `TcpStream::try_clone` through it: [`ControlStream::try_clone`] is the safe one.
#[derive(Debug, Clone)]
pub struct ControlStream(Arc<TcpStream>);

impl ControlStream {
    /// Another half of the same socket. Never fails and makes no new handle; the `Result` is that
    /// of [`TcpStream::try_clone`], which this stands in for (a plain `clone` is the same).
    pub fn try_clone(&self) -> std::io::Result<Self> {
        Ok(self.clone())
    }
}

impl From<TcpStream> for ControlStream {
    fn from(stream: TcpStream) -> Self {
        Self(Arc::new(stream))
    }
}

impl Deref for ControlStream {
    type Target = TcpStream;

    fn deref(&self) -> &TcpStream {
        &self.0
    }
}

impl Read for &ControlStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        (&*self.0).read(buf)
    }

    fn read_vectored(&mut self, bufs: &mut [IoSliceMut<'_>]) -> std::io::Result<usize> {
        (&*self.0).read_vectored(bufs)
    }
}

impl Write for &ControlStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        (&*self.0).write(buf)
    }

    fn write_vectored(&mut self, bufs: &[IoSlice<'_>]) -> std::io::Result<usize> {
        (&*self.0).write_vectored(bufs)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        (&*self.0).flush()
    }
}

impl Read for ControlStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        (&*self.0).read(buf)
    }

    fn read_vectored(&mut self, bufs: &mut [IoSliceMut<'_>]) -> std::io::Result<usize> {
        (&*self.0).read_vectored(bufs)
    }
}

impl Write for ControlStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        (&*self.0).write(buf)
    }

    fn write_vectored(&mut self, bufs: &[IoSlice<'_>]) -> std::io::Result<usize> {
        (&*self.0).write_vectored(bufs)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        (&*self.0).flush()
    }
}
