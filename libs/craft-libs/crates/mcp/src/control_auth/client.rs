//! The client side: where the token comes from.

use std::ffi::OsString;
use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::token_file::{read_token_file, refuse_link};
use super::{ChannelName, ConnectError, TOKEN_FILE_FLAG, TOKEN_FLAG, Token, TokenDir, parse_env_value};

/// Where a client finds the token of the app it connects to. `Debug` never shows a token. Not
/// `#[non_exhaustive]`: apps build it and may match it, and a new source must stop their build
/// until each decides.
#[derive(Debug, Clone)]
pub enum TokenSource {
    /// A token the caller already has.
    Fixed(Token),
    /// Looked up at every (re)connection, so a restarted app's new token is found.
    Lookup(Lookup),
}

/// The places a [`TokenSource::Lookup`] reads, the first that has a token winning: the file the
/// user named, the app's environment variable (read when the lookup is made), the file the app
/// wrote for the port (in each of the user's token folders, in the server's order). `Debug`
/// never shows a token, nor the file the user named, which may be one given to the wrong flag.
#[derive(Clone)]
pub struct Lookup {
    env_var: String,
    /// The variable, parsed: `Ok(None)` when unset or blank (or never read), `Err` (without the
    /// value) when it is not a token or not valid text.
    env: Result<Option<Token>, String>,
    file: Option<PathBuf>,
    dirs: Vec<TokenDir>,
}

impl fmt::Debug for Lookup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Lookup")
            .field("env_var", &self.env_var)
            .field("env", &self.env)
            .field("file", &self.file.as_ref().map(|_| Given))
            .field("dirs", &self.dirs)
            .finish()
    }
}

/// A file the user named, in `Debug`: that there is one.
pub(super) struct Given;

impl fmt::Debug for Given {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<given>")
    }
}

impl Lookup {
    /// The usual places for `name`: its environment variable and the user's token folders (on
    /// Linux both `$XDG_RUNTIME_DIR/<app>` and `~/.cache/<app>`: the server writes to one of them,
    /// by its own environment).
    pub fn for_app(name: &ChannelName) -> Self {
        Self::for_app_in(name, cfg!(windows), |var| std::env::var_os(var))
    }

    /// [`Lookup::for_app`] with the environment read through `var`, as on Windows when `windows`
    /// (tests: never the process's environment).
    pub(crate) fn for_app_in(name: &ChannelName, windows: bool, var: impl Fn(&str) -> Option<OsString>) -> Self {
        let env_var = name.env_var();
        let env = parse_env_value(&env_var, var(&env_var));
        Self { env, file: None, dirs: TokenDir::client_dirs_in(name, windows, &var), env_var }
    }

    /// Only the files the app writes for each port in the user's folders: never the variable. What a
    /// client uses for a port nobody named (`mcp` without `--connect`), where whoever listens may
    /// not be this app.
    pub fn port_files(name: &ChannelName) -> Self {
        Self::port_files_in(name, cfg!(windows), |var| std::env::var_os(var))
    }

    /// [`Lookup::port_files`] with the environment read through `var`, as on Windows when `windows`.
    pub(crate) fn port_files_in(name: &ChannelName, windows: bool, var: impl Fn(&str) -> Option<OsString>) -> Self {
        Self { env_var: name.env_var(), env: Ok(None), file: None, dirs: TokenDir::client_dirs_in(name, windows, &var) }
    }

    /// Only the folder (and the file, with [`Lookup::with_file`]) given: never the environment
    /// nor the user's own folders. For an app's tests, which must not read the machine's
    /// `<APP>_CONTROL_TOKEN` nor its real token files.
    pub fn files_only(name: &ChannelName, dir: Option<TokenDir>) -> Self {
        Self { env_var: name.env_var(), env: Ok(None), file: None, dirs: dir.into_iter().collect() }
    }

    /// A token file the user named (`--control-token-file`); it wins over the rest.
    pub fn with_file(mut self, file: Option<PathBuf>) -> Self {
        self.file = file;
        self
    }

    /// Another folder for the per-port files (an app's own, a test's temporary one), in place of
    /// the user's.
    pub fn with_dir(mut self, dir: Option<TokenDir>) -> Self {
        self.dirs = dir.into_iter().collect();
        self
    }
}

impl TokenSource {
    /// The usual places for `name`: `file` if given, the app's environment variable, then the
    /// user's token folders for the port.
    pub fn for_app(name: &ChannelName, file: Option<PathBuf>) -> Self {
        Self::Lookup(Lookup::for_app(name).with_file(file))
    }

    /// The token for the app on `port`, or a sentence saying where it was looked for. A variable
    /// that is set to something that is not a token is an error, never a fall back to the file.
    pub fn token_for_port(&self, port: u16) -> Result<Token, String> {
        self.find_token(port).map_err(|e| e.to_string())
    }

    /// [`TokenSource::token_for_port`], telling "no token anywhere" ([`ConnectError::NoToken`]:
    /// no file named, no variable, no file for the port) from "a token that cannot be used"
    /// ([`ConnectError::BadToken`]: the variable, the named file, or a file for the port that is
    /// there but unreadable, a link, or without a token).
    pub fn find_token(&self, port: u16) -> Result<Token, ConnectError> {
        let lookup = match self {
            Self::Fixed(token) => return Ok(token.clone()),
            Self::Lookup(lookup) => lookup,
        };
        if let Some(file) = &lookup.file {
            return read_token_file(file).map_err(|e| ConnectError::BadToken(no_token_in(file, &e)));
        }
        match &lookup.env {
            Ok(Some(token)) => return Ok(token.clone()),
            Ok(None) => {}
            Err(e) => return Err(ConnectError::BadToken(e.clone())),
        }
        match lookup.locate(port)? {
            Some((token, _)) => Ok(token),
            None if lookup.dirs.is_empty() => Err(ConnectError::NoToken(format!("no control token: set {}", lookup.env_var))),
            None => Err(ConnectError::NoToken(format!(
                "no control token: set {}, or start the app on this machine and user (it writes {})",
                lookup.env_var,
                lookup.port_files_for(port).join(" or ")
            ))),
        }
    }
}

/// Why the file the user named gives no token. The name is left out when it may be the token itself
/// (`--control-token-file TOKEN`): nothing is there, nor the folder it would be in, and it is long
/// enough for one. Only a folder with a name counts: the root, `.` and `..` are always there.
fn no_token_in(file: &Path, e: &std::io::Error) -> String {
    let in_a_folder = file.parent().is_some_and(|dir| matches!(dir.components().next_back(), Some(Component::Normal(_))) && dir.is_dir());
    let may_be_a_token = std::fs::symlink_metadata(file).is_err() && !in_a_folder && Token::parse(&file.to_string_lossy()).is_ok();
    if may_be_a_token {
        format!(
            "the file given with {TOKEN_FILE_FLAG} is not there (its name is not shown, as it may be a token: a token itself goes in {TOKEN_FLAG})"
        )
    } else {
        format!("no control token in {}: {e}", file.display())
    }
}

impl Lookup {
    /// Where the files for `port` would be, in the folders' order.
    pub(crate) fn port_files_for(&self, port: u16) -> Vec<String> {
        self.dirs.iter().map(|dir| dir.file_for_port(port).display().to_string()).collect()
    }

    /// The token in the app's file for `port` and the file it came from: of the files there are
    /// (one per folder), the one modified last, since an earlier run killed in one folder leaves
    /// an orphan beside the live server's file in the other. `None` when there is no file; a file
    /// that cannot be read, or a folder or file that is a link, is [`ConnectError::BadToken`].
    pub(crate) fn locate(&self, port: u16) -> Result<Option<(Token, PathBuf)>, ConnectError> {
        let bad = |e: std::io::Error| ConnectError::BadToken(format!("the control token file for port {port}: {e}"));
        let mut newest: Option<(SystemTime, PathBuf)> = None;
        for dir in &self.dirs {
            refuse_link(dir.path()).map_err(bad)?;
            let path = dir.file_for_port(port);
            let meta = match std::fs::symlink_metadata(&path) {
                Ok(meta) => meta,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(bad(std::io::Error::new(e.kind(), format!("{}: {e}", path.display())))),
            };
            // A time the system cannot give counts as the oldest; the file is still read.
            let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            if newest.as_ref().is_none_or(|(when, _)| modified > *when) {
                newest = Some((modified, path));
            }
        }
        let Some((_, path)) = newest else { return Ok(None) };
        let token = read_token_file(&path).map_err(bad)?;
        Ok(Some((token, path)))
    }
}

/// The token a client sends and how long the app has to answer it.
#[derive(Debug, Clone)]
pub(crate) struct ClientAuth {
    pub(crate) source: TokenSource,
    pub(crate) handshake_timeout: Duration,
}
