//! Tests of the authenticated control channel. Every file is written under a temporary folder
//! that the test removes; none reads or writes the user's own token folder or environment.

mod client;
mod connect;
mod files;
mod flag;
mod gate;
mod gate_limits;
mod inherit;
mod protocol;
mod reach;
mod serve;
mod server_token;
mod support;
mod testing;
mod variable;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use super::Token;

/// A fresh, empty temporary folder, removed (with what is in it) when dropped.
pub(super) struct TempDir(PathBuf);

impl TempDir {
    pub(super) fn new(name: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("craft-mcp-control-auth-{}-{name}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    pub(super) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A random token made for one test.
pub(super) fn test_token() -> Token {
    Token::generate().unwrap()
}
