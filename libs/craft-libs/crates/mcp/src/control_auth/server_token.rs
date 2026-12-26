//! The server's token, and the life of the file it was written to.

use std::ffi::OsString;
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};

use super::token_file::{loopback_port, read_token_file};
use super::{ChannelName, Token, TokenDir, parse_env_value, with_variable};

/// The token a control server requires, and the file it was written to, if any.
///
/// Keep it in the app's own state as long as the listener lives, and give the [`super::Gate`] a
/// copy (`Gate::new(server.token().clone())`). Dropping it removes the file it wrote, as does
/// [`ServerToken::remove_file`]: best effort, and only while the file still holds this token and is
/// not a link, so a newer instance that took the same port keeps its own.
/// Drop it before the [`super::AcceptLoop`] (in a struct, declare it above): while the port is still
/// held no other instance can write that file, not even between the look at it and its removal.
///
/// A destructor only runs where the value is dropped: not in a thread that never ends, nor when
/// the process is killed or leaves by `std::process::exit`. Then the file stays until the next
/// server on the same port replaces it; call [`ServerToken::remove_file`] on such an exit path.
#[derive(Debug)]
pub struct ServerToken {
    token: Token,
    file: Option<PathBuf>,
    /// Files an earlier run left for this port that a chosen token could not remove.
    stale: Vec<std::io::Error>,
}

impl ServerToken {
    /// The token for the server on `listener`: `flag` (from [`super::take_token_flag`]) if given,
    /// else the app's environment variable ([`ChannelName::env_var`]), else a generated one written
    /// to the user's [`TokenDir`] under the listener's real port. An environment variable that holds an invalid token is an error, not a fallback; so is a
    /// listener that is not on loopback. A chosen token writes no file, and removes the one an
    /// earlier server may have left for this port in the user's folder. An app that keeps the
    /// variable from the processes it starts uses [`ServerToken::establish_with_variable`].
    pub fn establish(name: &ChannelName, listener: &TcpListener, flag: Option<Token>) -> std::io::Result<Self> {
        Self::establish_with_variable(name, listener, flag, std::env::var_os(name.env_var()))
    }

    /// [`ServerToken::establish`] with the app's variable given as the app read it
    /// (`std::env::var_os(name.env_var())`) before removing it from its environment, so the
    /// processes it starts do not inherit it. Same precedence, errors and files as `establish`;
    /// the variable is not read from the environment (the user's folders still are).
    pub fn establish_with_variable(
        name: &ChannelName,
        listener: &TcpListener,
        flag: Option<Token>,
        variable: Option<OsString>,
    ) -> std::io::Result<Self> {
        Self::establish_in(name, listener, flag, cfg!(windows), with_variable(name, variable, |var| std::env::var_os(var)))
    }

    /// [`ServerToken::establish`] with the environment read through `var` (tests: never the
    /// process's own). Four parameters: the three of `establish` and the environment seam.
    pub(crate) fn establish_in(
        name: &ChannelName,
        listener: &TcpListener,
        flag: Option<Token>,
        windows: bool,
        var: impl Fn(&str) -> Option<OsString>,
    ) -> std::io::Result<Self> {
        let chosen = match flag {
            Some(token) => Some(token),
            None => {
                let env_var = name.env_var();
                parse_env_value(&env_var, var(&env_var)).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?
            }
        };
        let write = TokenDir::for_user_in(name, windows, &var);
        let clean = TokenDir::client_dirs_in(name, windows, &var);
        Self::establish_at(listener.local_addr()?, chosen, write.as_ref(), &clean)
    }

    /// [`ServerToken::establish`] with the chosen token and the folder given: `chosen` is used as
    /// is (and the file of this port in `dir`, a stale one, is removed); with none, a generated token goes to `dir` (no `dir` is an error, so the app never runs
    /// with a token nobody can read). An app's own tests use this with [`TokenDir::at`] on a
    /// temporary folder: [`TokenDir::for_user`] reads `USERPROFILE`/`HOME`, the user's real ones.
    pub fn establish_with(listener: &TcpListener, chosen: Option<Token>, dir: Option<&TokenDir>) -> std::io::Result<Self> {
        let clean: Vec<TokenDir> = dir.into_iter().cloned().collect();
        Self::establish_at(listener.local_addr()?, chosen, dir, &clean)
    }

    /// [`ServerToken::establish_with`] for a listener bound at `at` (tests: an address no listener
    /// has).
    /// With a chosen token, the port's file is removed from every folder in `clean` (on Linux the
    /// client looks in two); one that cannot be removed does not keep the channel closed, and is
    /// kept in [`ServerToken::stale_files`] for the app to warn about.
    pub(crate) fn establish_at(at: SocketAddr, chosen: Option<Token>, dir: Option<&TokenDir>, clean: &[TokenDir]) -> std::io::Result<Self> {
        loopback_port(at)?;
        if let Some(token) = chosen {
            // A file an earlier server left for this port would send clients its stale token.
            let stale = clean.iter().filter_map(|dir| dir.remove_stale_at(at).err()).collect();
            return Ok(Self { token, file: None, stale });
        }
        let dir = dir.ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no user folder for the control token"))?;
        let token = Token::generate()?;
        let file = dir.write_at(at, &token)?;
        Ok(Self { token, file: Some(file), stale: Vec::new() })
    }

    pub fn token(&self) -> &Token {
        &self.token
    }

    /// The file the generated token was written to; `None` for a chosen token.
    pub fn file(&self) -> Option<&Path> {
        self.file.as_deref()
    }

    /// With a chosen token: the files an earlier run left for this port that could not be removed
    /// (a folder or file that is a link, no permission), each error naming its path. A client
    /// without a token flag may read one and be refused: the app warns about them.
    pub fn stale_files(&self) -> &[std::io::Error] {
        &self.stale
    }
}

impl ServerToken {
    /// Remove the file this token was written to, for an exit path that runs no destructor. Best
    /// effort: a file that is gone, a link, or holds another instance's token stays. The drop does
    /// the same; calling both is harmless.
    pub fn remove_file(&self) {
        let Some(path) = &self.file else { return };
        if read_token_file(path).is_ok_and(|on_disk| on_disk == self.token) {
            // Best effort: nothing to do about a file that cannot be removed on the way out.
            let _ = std::fs::remove_file(path);
        }
    }
}

impl Drop for ServerToken {
    fn drop(&mut self) {
        self.remove_file();
    }
}
