//! The `--control-token VALUE` argument, and the client's `--control-token-file FILE`.

use std::path::PathBuf;

use super::{ChannelName, Lookup, Token, TokenSource};

/// The flag that carries a token chosen by the user.
pub const TOKEN_FLAG: &str = "--control-token";
/// The client's flag that names a file holding the app's token.
pub const TOKEN_FILE_FLAG: &str = "--control-token-file";

/// The token a client was told to use on its command line: [`TOKEN_FLAG`] or [`TOKEN_FILE_FLAG`],
/// at most one of them. `Debug` never shows a token.
#[derive(Debug, Default)]
pub struct ClientTokenFlags {
    token: Option<Token>,
    file: Option<PathBuf>,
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
