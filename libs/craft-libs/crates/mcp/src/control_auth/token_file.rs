//! The server's token and the per-port file clients read it from.

use std::ffi::OsString;
use std::io::Read;
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};

use super::{ChannelName, Token};

/// The folder an app's token files live in, readable by the user only: `$XDG_RUNTIME_DIR/<app>`,
/// else `~/.cache/<app>` (made 0700); on Windows `%USERPROFILE%\.<app>`, inside the profile that
/// only the user (and administrators) can read. Each file is `control-<port>.token`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenDir(PathBuf);

impl TokenDir {
    /// The user's folder for `name`, or `None` when the environment names no home.
    pub fn for_user(name: &ChannelName) -> Option<Self> {
        Self::for_user_in(name, cfg!(windows), |var| std::env::var_os(var))
    }

    /// [`TokenDir::for_user`] with the environment read through `var`, as on Windows when `windows`.
    pub(crate) fn for_user_in(name: &ChannelName, windows: bool, var: impl Fn(&str) -> Option<OsString>) -> Option<Self> {
        let set = |v: &str| var(v).filter(|v| !v.is_empty()).map(PathBuf::from);
        let app = name.as_str();
        let dir = if windows {
            set("USERPROFILE")?.join(format!(".{app}"))
        } else if let Some(run) = set("XDG_RUNTIME_DIR") {
            run.join(app)
        } else {
            set("HOME")?.join(".cache").join(app)
        };
        Some(Self(dir))
    }

    /// Every folder a client looks in for `name`'s files, in the server's order: on Windows the
    /// one of [`TokenDir::for_user_in`]; elsewhere `$XDG_RUNTIME_DIR/<app>` and `~/.cache/<app>`,
    /// each when its variable is set. A server picks one of the two by its own environment, and a
    /// client started from another (a service, `sudo -u`, an editor) may see the other.
    pub(crate) fn client_dirs_in(name: &ChannelName, windows: bool, var: impl Fn(&str) -> Option<OsString>) -> Vec<Self> {
        let set = |v: &str| var(v).filter(|v| !v.is_empty()).map(PathBuf::from);
        let app = name.as_str();
        if windows {
            return set("USERPROFILE").map(|home| Self(home.join(format!(".{app}")))).into_iter().collect();
        }
        [set("XDG_RUNTIME_DIR").map(|run| run.join(app)), set("HOME").map(|home| home.join(".cache").join(app))]
            .into_iter()
            .flatten()
            .map(Self)
            .collect()
    }

    /// A folder of the caller's choosing (a test's temporary folder, an app's own data folder).
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self(path.into())
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    /// The file for `port`: `control-<port>.token`.
    pub fn file_for_port(&self, port: u16) -> PathBuf {
        self.0.join(format!("control-{port}.token"))
    }

    /// Write `token` to the file of the port `listener` is bound to (never the port that was
    /// asked for, which may be 0). Returns the file.
    ///
    /// The folder is created private (0700 on Unix). The token is written to a new temporary file
    /// in the same folder, readable by the user only (0600), and renamed over the port's file, so a
    /// client never reads a half-written file and a leftover is replaced, never reused. A folder or
    /// leftover that is a link is refused, and nothing is written.
    pub fn write_for(&self, listener: &TcpListener, token: &Token) -> std::io::Result<PathBuf> {
        self.write_at(listener.local_addr()?, token)
    }

    /// [`TokenDir::write_for`] for a listener bound at `at` (tests: an address no listener has).
    pub(crate) fn write_at(&self, at: SocketAddr, token: &Token) -> std::io::Result<PathBuf> {
        use std::io::Write;
        let port = loopback_port(at)?;
        refuse_link(&self.0)?;
        std::fs::create_dir_all(&self.0)?;
        refuse_link(&self.0)?;
        if !std::fs::symlink_metadata(&self.0)?.is_dir() {
            return Err(std::io::Error::other(format!("{} is not a folder", self.0.display())));
        }
        // Only the folder's owner (or root) may change its mode, so this also refuses a folder
        // that someone else made first.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700))?;
        }
        let path = self.file_for_port(port);
        // A leftover that is a link is refused (replacing it would hide a plant).
        refuse_link(&path)?;
        let mut opts = std::fs::OpenOptions::new();
        // `create_new` fails on anything already at the temporary path, a link included.
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        // A name already taken (a leftover of a run with the same process id) is skipped.
        let mut attempt = 0;
        let (temp, opened) = loop {
            let temp = self.0.join(format!("control-{port}.token.{}-{}.tmp", std::process::id(), next_temp()));
            match opts.open(&temp) {
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempt < 16 => attempt += 1,
                opened => break (temp, opened),
            }
        };
        let failed = |e: std::io::Error| std::io::Error::new(e.kind(), format!("cannot write the control token file {}: {e}", path.display()));
        // Not ours to remove when it could not be created.
        let mut file = opened.map_err(failed)?;
        let written = file.write_all(token.as_str().as_bytes()).and_then(|()| file.write_all(b"\n")).and_then(|()| file.sync_all());
        drop(file);
        // The rename replaces a leftover in one step (on Windows too: `MoveFileEx` with
        // `MOVEFILE_REPLACE_EXISTING`).
        match written.and_then(|()| std::fs::rename(&temp, &path)) {
            Ok(()) => Ok(path),
            Err(e) => {
                // Best effort: the error being returned is the one that matters.
                let _ = std::fs::remove_file(&temp);
                Err(failed(e))
            }
        }
    }

    /// Remove the file of the port a listener bound at `at` has, left by an earlier server on that
    /// port (one that was killed): the port is this server's now, and a client would send that
    /// file's token and be refused. Nothing there is fine; a folder or file that is a link is
    /// refused, and nothing is removed.
    pub(crate) fn remove_stale_at(&self, at: SocketAddr) -> std::io::Result<()> {
        let port = loopback_port(at)?;
        refuse_link(&self.0)?;
        let path = self.file_for_port(port);
        refuse_link(&path)?;
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(std::io::Error::new(e.kind(), format!("cannot remove the stale control token file {}: {e}", path.display()))),
        }
    }

    /// The token the app wrote for `port`. A folder or file that is a link, or a file that is
    /// not a regular one, is refused.
    pub fn read_port(&self, port: u16) -> std::io::Result<Token> {
        refuse_link(&self.0)?;
        read_token_file(&self.file_for_port(port))
    }
}

/// A number for each temporary file this process makes.
fn next_temp() -> usize {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Longest token file read, in bytes: a token is a line, and nothing larger is buffered.
const MAX_TOKEN_FILE: u64 = 512;

/// The port of a listener the control token may be written for: a loopback one, with a port.
pub(crate) fn loopback_port(at: SocketAddr) -> std::io::Result<u16> {
    if !at.ip().is_loopback() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("the control channel listens on loopback only, not {}", at.ip())));
    }
    if at.port() == 0 {
        return Err(std::io::Error::other("the control listener has no port"));
    }
    Ok(at.port())
}

/// The token in the file at `path`: a link, something that is not a regular file, a file over
/// [`MAX_TOKEN_FILE`] bytes or one without a valid token is an error.
pub(crate) fn read_token_file(path: &Path) -> std::io::Result<Token> {
    let at = |e: std::io::Error| std::io::Error::new(e.kind(), format!("{}: {e}", path.display()));
    refuse_link(path)?;
    if !std::fs::symlink_metadata(path).map_err(at)?.is_file() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("{} is not a regular file", path.display())));
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path).map_err(at)?.take(MAX_TOKEN_FILE + 1).read_to_end(&mut bytes).map_err(at)?;
    // The size first: a large file cut in the middle of a character is too large, not bad text.
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_TOKEN_FILE {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{} is too large for a control token", path.display())));
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{} is not valid UTF-8", path.display())))?;
    Token::parse(&text).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{}: {e}", path.display())))
}

/// An error when `path` is a link (a junction on Windows counts); nothing there is fine.
pub(crate) fn refuse_link(path: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{} is a link; the control token is never written or read through one", path.display()),
        )),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}
