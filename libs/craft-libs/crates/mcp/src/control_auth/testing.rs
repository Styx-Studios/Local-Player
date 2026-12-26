//! For an app's own tests of its control channel (feature `testing`, in the app's
//! `[dev-dependencies]`): a temporary token folder that goes when dropped, a child process kept off
//! the user's profile and variable, and an `accept` that does not wait for ever.
//!
//! [`TokenDir::for_user`] reads `USERPROFILE`/`HOME`/`XDG_RUNTIME_DIR` and [`Lookup::for_app`] the
//! machine's `<APP>_CONTROL_TOKEN`: a test that used them would write into the user's real folder
//! and send the user's real token. Nothing here touches either.

use std::io::ErrorKind;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use super::{ChannelName, ClientTokenFlags, ConnectError, Lookup, ServerToken, Token, TokenDir, TokenSource};
use crate::remote::{FirstAnswer, Target, reach_app_waiting};

/// The next connection of `listener`, waiting `within` at most: a client that never comes fails the
/// test ([`ErrorKind::TimedOut`]) instead of holding it, and the whole run, for ever. The connection
/// and the listener come back blocking.
pub fn accept_within(listener: &TcpListener, within: Duration) -> std::io::Result<(TcpStream, SocketAddr)> {
    listener.set_nonblocking(true)?;
    let accepted = next_connection(listener, within);
    listener.set_nonblocking(false)?;
    let (stream, from) = accepted?;
    // On Windows it takes the listener's mode.
    stream.set_nonblocking(false)?;
    Ok((stream, from))
}

/// The next connection of a `listener` that does not block.
fn next_connection(listener: &TcpListener, within: Duration) -> std::io::Result<(TcpStream, SocketAddr)> {
    let started = Instant::now();
    loop {
        match listener.accept() {
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
                if started.elapsed() >= within {
                    let at = listener.local_addr()?;
                    return Err(std::io::Error::new(ErrorKind::TimedOut, format!("no connection to {at} within {within:?}")));
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            outcome => return outcome,
        }
    }
}

/// A fresh temporary folder for one test's token files, removed with what is in it when dropped.
#[derive(Debug)]
pub struct TestTokenDir {
    root: PathBuf,
}

impl TestTokenDir {
    /// A new, empty folder under the system's temporary folder; `tag` goes into its name.
    pub fn new(tag: &str) -> std::io::Result<Self> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
        let tag: String = tag.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect();
        let root = std::env::temp_dir().join(format!("craft-mcp-test-{tag}-{}-{n}-{nanos}", std::process::id()));
        std::fs::create_dir(&root)?;
        Ok(Self { root })
    }

    /// The folder itself (for the test's other files).
    pub fn path(&self) -> &Path {
        &self.root
    }

    /// The token folder of a server in this process ([`ServerToken::establish_with`]).
    pub fn tokens(&self) -> TokenDir {
        TokenDir::at(self.root.join("tokens"))
    }

    /// The server's token for `listener` in [`TestTokenDir::tokens`]: `chosen`, else a generated
    /// one written there.
    pub fn establish(&self, listener: &TcpListener, chosen: Option<Token>) -> std::io::Result<ServerToken> {
        ServerToken::establish_with(listener, chosen, Some(&self.tokens()))
    }

    /// A client's lookup of the files in `dir` only ([`Lookup::files_only`]): never the variable.
    pub fn lookup(name: &ChannelName, dir: TokenDir) -> TokenSource {
        TokenSource::Lookup(Lookup::files_only(name, Some(dir)))
    }

    /// Run `command` (the app's own binary) with its user folders under this folder: `USERPROFILE`,
    /// `HOME` and `XDG_RUNTIME_DIR` point here and `<APP>_CONTROL_TOKEN` is removed. The app's
    /// generated token then lands in [`TestTokenDir::child_tokens`]. Other folders the app reads
    /// (its settings) are the app's to isolate.
    pub fn isolate<'a>(&self, command: &'a mut Command, name: &ChannelName) -> &'a mut Command {
        command
            .env("USERPROFILE", self.root.join("home"))
            .env("HOME", self.root.join("home"))
            .env("XDG_RUNTIME_DIR", self.root.join("run"))
            .env_remove(name.env_var())
    }

    /// Where an app started through [`TestTokenDir::isolate`] writes its token files; also the user
    /// folder [`TestTokenDir::reach_app`] reads.
    pub fn child_tokens(&self, name: &ChannelName) -> TokenDir {
        // Always some: the folder variables are set.
        TokenDir::for_user_in(name, cfg!(windows), self.user_env(None))
            .unwrap_or_else(|| TokenDir::at(self.root.join("home").join(format!(".{}", name.as_str()))))
    }

    /// [`crate::remote::reach_app`] as a user whose folders are inside this one
    /// ([`TestTokenDir::child_tokens`]), with `default_addr` as the suite's default port (a free
    /// port of the test's) and `variable` as the app's `<APP>_CONTROL_TOKEN` (`None`: unset). The
    /// process's own profile, variable and port 7979 are never read.
    pub fn reach_app(
        &self,
        name: &ChannelName,
        connect: Option<&str>,
        tokens: ClientTokenFlags,
        default_addr: &str,
        variable: Option<&str>,
    ) -> Result<Target, ConnectError> {
        crate::remote::reach_app_in(name, connect, tokens, default_addr, self.user_env(variable.map(|v| (name.env_var(), v.to_string()))))
    }

    /// [`TestTokenDir::reach_app`] with the time the app at `--connect` has for its first answer, as
    /// [`crate::remote::reach_app_within`] takes it.
    pub fn reach_app_within(
        &self,
        name: &ChannelName,
        connect: Option<&str>,
        tokens: ClientTokenFlags,
        default_addr: &str,
        variable: Option<&str>,
        first_answer: Duration,
    ) -> Result<Target, ConnectError> {
        let waits = FirstAnswer { named: first_answer, ..FirstAnswer::default() };
        reach_app_waiting(name, connect, tokens, default_addr, waits, self.user_env(variable.map(|v| (name.env_var(), v.to_string()))))
    }

    /// The environment of a user whose folders are inside this one, with the app's variable if
    /// given.
    fn user_env(&self, variable: Option<(String, String)>) -> impl Fn(&str) -> Option<std::ffi::OsString> + use<> {
        let home = self.root.join("home").into_os_string();
        let run = self.root.join("run").into_os_string();
        move |v: &str| match v {
            "USERPROFILE" | "HOME" => Some(home.clone()),
            "XDG_RUNTIME_DIR" => Some(run.clone()),
            other => variable.as_ref().filter(|(name, _)| name == other).map(|(_, value)| value.into()),
        }
    }
}

impl Drop for TestTokenDir {
    fn drop(&mut self) {
        // Best effort: a folder a test could not remove is left in the temporary folder.
        let _ = std::fs::remove_dir_all(&self.root);
    }
}
