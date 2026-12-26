//! The `--control-token VALUE` argument, and the client's `--control-token-file FILE`.

use std::fmt;
use std::path::PathBuf;

use super::client::Given;
use super::{ChannelName, Lookup, MIN_TOKEN_LEN, Token, TokenSource};

/// The flag that carries a token chosen by the user.
pub const TOKEN_FLAG: &str = "--control-token";
/// The client's flag that names a file holding the app's token.
pub const TOKEN_FILE_FLAG: &str = "--control-token-file";

/// The token a client was told to use on its command line: [`TOKEN_FLAG`] or [`TOKEN_FILE_FLAG`],
/// at most one of them. `Debug` never shows a token, nor the file, which may be one given to the
/// wrong flag.
#[derive(Default)]
pub struct ClientTokenFlags {
    token: Option<Token>,
    file: Option<PathBuf>,
}

impl fmt::Debug for ClientTokenFlags {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientTokenFlags").field("token", &self.token).field("file", &self.file.as_ref().map(|_| Given)).finish()
    }
}

impl ClientTokenFlags {
    /// Take `--control-token[=]VALUE` ([`take_token_flag`]) and `--control-token-file[=]FILE`
    /// out of `args`, returning them and the other arguments in order. Both flags, either one
    /// twice, or a file flag without a file (nothing, or the next flag) is an error that never
    /// repeats a token. Arguments after a bare `--` are passed through untouched.
    pub fn take(args: Vec<String>) -> Result<(Self, Vec<String>), String> {
        let (token, args) = take_token_flag(args)?;
        let mut file: Option<PathBuf> = None;
        let mut rest = Vec::with_capacity(args.len());
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            let value = if arg == TOKEN_FILE_FLAG {
                args.next()
            } else if let Some(value) = arg.strip_prefix(TOKEN_FILE_FLAG).and_then(|v| v.strip_prefix('=')) {
                Some(value.to_string())
            } else {
                let end = arg == "--";
                rest.push(arg);
                if end {
                    rest.extend(args.by_ref());
                }
                continue;
            };
            let value = value.filter(|v| !v.is_empty() && !v.starts_with("--")).ok_or(format!("{TOKEN_FILE_FLAG} needs a file"))?;
            if file.replace(PathBuf::from(value)).is_some() {
                return Err(format!("{TOKEN_FILE_FLAG} given twice"));
            }
        }
        if token.is_some() && file.is_some() {
            return Err(format!("use either {TOKEN_FLAG} or {TOKEN_FILE_FLAG}"));
        }
        Ok((Self { token, file }, rest))
    }

    /// Flags that say which token to use: a token or a file was given.
    pub fn chosen(&self) -> bool {
        self.token.is_some() || self.file.is_some()
    }

    /// An error when a token flag was given where there is no running app to send it to (a
    /// headless session, the automation roots): `context` says why, e.g. "a headless session has
    /// no control channel".
    pub fn refuse_if_chosen(&self, context: &str) -> Result<(), String> {
        if self.chosen() {
            return Err(format!("{TOKEN_FLAG} and {TOKEN_FILE_FLAG} are the running app's token, for `--connect`: {context}"));
        }
        Ok(())
    }

    /// Where the client finds the token: the one given; else the file given, the app's variable and
    /// the app's file for the port ([`TokenSource::for_app`]).
    pub fn source(self, name: &ChannelName) -> TokenSource {
        match self.token {
            Some(token) => TokenSource::Fixed(token),
            None => TokenSource::Lookup(Lookup::for_app(name).with_file(self.file)),
        }
    }

    /// [`ClientTokenFlags::source`] with the environment read through `var` (tests).
    pub(crate) fn source_in(self, name: &ChannelName, var: impl Fn(&str) -> Option<std::ffi::OsString>) -> TokenSource {
        match self.token {
            Some(token) => TokenSource::Fixed(token),
            None => TokenSource::Lookup(Lookup::for_app_in(name, cfg!(windows), var).with_file(self.file)),
        }
    }
}

/// Take `--control-token VALUE` (or `--control-token=VALUE`) out of `args`, returning the token
/// and the other arguments in order. A missing value, a value that starts with `--` (the next
/// flag), a value that is not a [`Token`], or the flag given twice is an error: never a random
/// token in silence. Arguments after a bare `--` are passed through untouched.
pub fn take_token_flag(args: Vec<String>) -> Result<(Option<Token>, Vec<String>), String> {
    let mut token = None;
    let mut rest = Vec::with_capacity(args.len());
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let value = if arg == TOKEN_FLAG {
            args.next().ok_or_else(|| format!("{TOKEN_FLAG} needs a value"))?
        } else if let Some(value) = arg.strip_prefix(TOKEN_FLAG).and_then(|v| v.strip_prefix('=')) {
            value.to_string()
        } else {
            let end = arg == "--";
            rest.push(arg);
            if end {
                rest.extend(args.by_ref());
            }
            continue;
        };
        if value.starts_with("--") {
            return Err(format!("{TOKEN_FLAG} needs a value, not another flag (a value starting with `--`)"));
        }
        if token.is_some() {
            return Err(format!("{TOKEN_FLAG} given twice"));
        }
        token = Some(Token::parse(&value).map_err(|e| format!("{TOKEN_FLAG}: {e}"))?);
    }
    Ok((token, rest))
}

/// What [`option_name`] gives for an argument that may be a token as a whole.
pub const NOT_SHOWN: &str = "(not shown)";

/// The name of the option in `arg`, an argument as it was typed, for the message about one the app
/// does not know: never what came stuck to the name, which may be a token (`"--control-token
/// VALUE"` as a single argument, `--control-token:VALUE`).
///
/// The name ends at the first character no option's name has (anything but an ASCII letter, a
/// digit, `-` or `_`), whatever stands between it and its value: `=`, `:`, a space, a tab, a line's
/// end. With nothing in between, only the two token flags can be told from what follows: the name
/// is then the flag's, whatever its letter case and with or without its `-` (`--control_token`), also
/// when a `-` or `_` follows it and what comes with it is long enough to be a token
/// ([`MIN_TOKEN_LEN`]).
///
/// An argument that does not start with `-` is no option: a short one is cut the same way (an
/// unknown subcommand), and one long enough to be a token, its flag forgotten, is
/// [`NOT_SHOWN`].
///
/// What it cannot tell: a name is never hidden for being long, or an option typed wrong
/// (`--automation-read-rot`) would not be named. So a token that begins with `-` and stands alone,
/// and one stuck, with nothing between, to any other option (`--conect` and the token), come back
/// as if they were a name.
///
/// It is for the "unknown option" message only. A positional argument the app turns down is told by
/// its position ("argument 3") or by what was expected in its place.
pub fn option_name(arg: &str) -> &str {
    if !arg.starts_with('-') && arg.len() >= MIN_TOKEN_LEN {
        return NOT_SHOWN;
    }
    let end = arg.find(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_').unwrap_or(arg.len());
    let name = arg.get(..end).unwrap_or_default();
    // The longer flag first: it begins with the other one.
    for flag in [TOKEN_FILE_FLAG, TOKEN_FLAG] {
        let Some((typed, stuck)) = end_of(flag, name).and_then(|end| name.split_at_checked(end)) else { continue };
        // A `-` may begin another option's name, unless what follows could be a whole token.
        let value = arg.get(typed.len()..).unwrap_or_default();
        let value = value.split_once('=').map_or(value, |(before, _)| before);
        let another = stuck.starts_with(['-', '_']) && value.len() < MIN_TOKEN_LEN;
        return if another { name } else { typed };
    }
    name
}

/// Where `flag` ends in `name`, when `name` begins with it: in any letter case, `-` and `_` not
/// counting.
fn end_of(flag: &str, name: &str) -> Option<usize> {
    let mut letters = flag.chars().filter(|c| *c != '-').peekable();
    for (at, typed) in name.char_indices() {
        let Some(letter) = letters.peek() else { return Some(at) };
        if matches!(typed, '-' | '_') {
            continue;
        }
        if !typed.eq_ignore_ascii_case(letter) {
            return None;
        }
        letters.next();
    }
    letters.peek().is_none().then_some(name.len())
}
