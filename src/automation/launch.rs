//! The window's arguments, split from the ones the rest of the command line reads: the media files
//! and the diagnostic flags (`--probe`, `--bench`) stay in `args` for [`crate::cli`], while
//! `--control PORT`, the token its clients must send (`--control-token`) and the automation roots
//! belong to the control channel.

use std::ffi::OsString;

use craft_mcp::automation::{RootFlags, Roots};
use craft_mcp::control_auth::{Token, option_name, take_token_flag};

/// What the window was started with.
#[derive(Debug, Default)]
pub struct Launch {
    /// Everything else, in order: media paths and the diagnostic flags of `crate::cli`.
    pub args: Vec<OsString>,
    /// What came after `--`: files, whatever their names look like.
    pub files: Vec<OsString>,
    /// The loopback control channel's port (`--control PORT`).
    pub control: Option<u16>,
    /// The token the user chose for that channel (`--control-token`); none: the variable, else a
    /// generated one ([`super::control::Control::start`]).
    pub token: Option<Token>,
    /// The folders the control channel's commands may read.
    pub roots: RootFlags,
}

/// Whether `arg` begins with `-` and says more than that.
pub fn is_option(arg: &str) -> bool {
    arg.len() > 1 && arg.starts_with('-')
}

/// The roots of `flags`. What begins with `-` is no folder but the next option, whose flag had none, and is not
/// repeated: its value may be the control token.
pub fn roots(flags: &RootFlags) -> Result<Option<Roots>, String> {
    if flags.read.iter().chain(&flags.write).any(|folder| folder.starts_with('-')) {
        return Err("--automation-read-root and --automation-write-root need a folder (`./-name` for one that begins with `-`)".into());
    }
    flags.roots()
}

/// Split `--control`, `--control-token` and the suite's root flags out of `args`; the rest goes on
/// untouched, for [`crate::cli::parse`] to refuse what it does not know. The root flags and
/// `--control-token` are the suite's (they may come before or after `--control`, and as
/// `--flag=VALUE`), so one client configuration works in every Craft app.
///
/// After `--` everything is a file. A file's name need not be valid text. No error here repeats a
/// value: one in the wrong place may be the control token.
pub fn parse(args: &[OsString]) -> Result<Launch, String> {
    let end = args.iter().position(|arg| arg == "--").unwrap_or(args.len());
    let (options, files) = args.split_at(end);
    // The suite's flags are taken out of text. A name that is not text goes among them as its place,
    // after a NUL, which no argument can have.
    let mut typed = Vec::with_capacity(options.len());
    for (n, arg) in options.iter().enumerate() {
        typed.push(match arg.to_str() {
            Some(text) => text.to_owned(),
            None if arg.as_encoded_bytes().starts_with(b"--") => {
                return Err(format!("`{}` is not valid text", option_name(&arg.to_string_lossy())));
            }
            None => format!("\0{n}"),
        });
    }
    let named = |typed: &str| typed.strip_prefix('\0').and_then(|n| options.get(n.parse::<usize>().ok()?)).cloned();
    let (token, rest) = take_token_flag(typed)?;
    let (roots, rest) = RootFlags::take(&rest)?;
    if roots.read.iter().chain(&roots.write).any(|folder| named(folder).is_some()) {
        return Err("--automation-read-root and --automation-write-root need a folder whose name is valid text".into());
    }
    let mut kept = Vec::with_capacity(rest.len());
    let mut control = None;
    let mut it = rest.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--control" => control = Some(port(it.next().ok_or("--control needs a port")?)?),
            other => match other.strip_prefix("--control=") {
                Some(inline) => control = Some(port(inline)?),
                None => kept.push(named(other).unwrap_or_else(|| other.into())),
            },
        }
    }
    if control.is_none() && !roots.is_empty() {
        return Err("--automation-read-root and --automation-write-root confine the control channel: start the app with `--control PORT`".into());
    }
    if control.is_none() && token.is_some() {
        return Err("--control-token is the control channel's token: start the app with `--control PORT`".into());
    }
    Ok(Launch { args: kept, files: files.iter().skip(1).cloned().collect(), control, token, roots })
}

fn port(raw: &str) -> Result<u16, String> {
    raw.parse().ok().filter(|port| *port != 0).ok_or_else(|| "--control needs a port: 1 to 65535".into())
}

/// A file name that is not valid text (tests).
#[cfg(test)]
pub fn not_text(before: &str) -> OsString {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        OsString::from_wide(&before.encode_utf16().chain([0xD800]).collect::<Vec<u16>>())
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::ffi::OsStringExt;
        OsString::from_vec(before.bytes().chain([0xFF]).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(v: &[&str]) -> Vec<OsString> {
        v.iter().map(OsString::from).collect()
    }

    #[test]
    fn media_and_diagnostic_flags_are_left_for_the_rest_of_the_command_line() {
        let launch = parse(&args(&["--probe", "a.mkv", "b.mp4"])).expect("a probe");
        assert_eq!(launch.args, ["--probe", "a.mkv", "b.mp4"]);
        assert!(launch.control.is_none());
    }

    #[test]
    fn control_takes_a_port_and_leaves_the_media_paths() {
        let launch = parse(&args(&["--control", "7979", "a.mkv"])).expect("a control port");
        assert_eq!(launch.control, Some(7979));
        assert_eq!(launch.args, ["a.mkv"]);
        assert_eq!(parse(&args(&["--control=7980"])).expect("inline").control, Some(7980));
        for bad in ["0", "65536", "abc", "-1"] {
            assert!(parse(&args(&["--control", bad])).is_err(), "{bad}");
        }
        assert!(parse(&args(&["--control"])).is_err());
    }

    #[test]
    fn the_roots_belong_to_the_control_channel() {
        let launch = parse(&args(&["--control", "7979", "--automation-read-root", "in"])).expect("roots with control");
        assert_eq!(launch.roots.read, ["in"]);
        let e = parse(&args(&["--automation-read-root", "in"])).unwrap_err();
        assert!(e.contains("confine the control channel") && e.contains("--control"), "{e}");
    }

    #[test]
    fn the_control_token_belongs_to_the_control_channel() {
        let chosen = "a-token-the-user-chose-0123456789";
        let launch = parse(&args(&["--control-token", chosen, "--control", "7979", "a.mkv"])).expect("a token with control");
        assert_eq!(launch.token, Some(Token::parse(chosen).expect("a token")));
        assert_eq!(launch.control, Some(7979));
        assert_eq!(launch.args, ["a.mkv"]);
        let inline = parse(&args(&["--control=7979", &format!("--control-token={chosen}")])).expect("inline");
        assert!(inline.token.is_some());
        assert!(inline.args.is_empty(), "the token never reaches the diagnostic CLI or the playlist: {:?}", inline.args);
        assert!(parse(&args(&["--control", "7979"])).expect("no token").token.is_none());
        let e = parse(&args(&["--control-token", chosen])).unwrap_err();
        assert!(e.contains("--control PORT") && !e.contains(chosen), "{e}");
    }

    #[test]
    fn an_invalid_control_token_is_refused_without_repeating_it() {
        for bad in [
            &["--control", "7979", "--control-token", "short"][..],
            &["--control", "7979", "--control-token"],
            &["--control", "7979", "--control-token", "--automation-read-root", "in"],
        ] {
            let e = parse(&args(bad)).unwrap_err();
            assert!(e.contains("--control-token"), "{e}");
            assert!(!e.contains("short"), "{e}");
        }
        let twice = ["--control", "7979", "--control-token", "a-token-the-user-chose-0123456789", "--control-token=another-token-0123456789"];
        assert!(parse(&args(&twice)).unwrap_err().contains("twice"));
    }

    /// The value of an option in the wrong place may be the token.
    #[test]
    fn no_error_repeats_a_value() {
        let token = "a-token-the-user-chose-0123456789";
        let refused = |line: &[&str]| parse(&args(line)).unwrap_err();
        for line in [vec!["--control", token], vec!["--control=a-token-the-user-chose-0123456789"]] {
            let e = refused(&line);
            assert!(e.contains("--control needs a port") && !e.contains(token), "{e}");
        }
        for flag in ["--automation-read-root", "--automation-write-root"] {
            let launch = parse(&args(&["--control=7979", flag, &format!("--control-tokn={token}")])).expect("a folder, so far");
            let e = roots(&launch.roots).unwrap_err();
            assert!(e.contains(flag) && !e.contains(token), "{e}");
        }
    }

    #[test]
    fn two_dashes_end_the_options() {
        let launch = parse(&args(&["a.mkv", "--control", "7979", "--", "--control-token", "-b.mkv"])).expect("a port and files");
        assert_eq!((launch.control, launch.token.is_some()), (Some(7979), false));
        assert_eq!((launch.args, launch.files), (args(&["a.mkv"]), args(&["--control-token", "-b.mkv"])));
        assert!(parse(&args(&["--"])).expect("nothing").files.is_empty());
    }

    /// A file whose name is not valid text goes on whole; in the place of a value it is an error.
    #[test]
    fn a_file_name_that_is_not_text_is_taken_whole() {
        let name = not_text("film");
        let launch = parse(&["a.mkv".into(), name.clone(), "--control=7979".into(), "--".into(), name.clone()]).expect("files");
        assert_eq!((launch.args, launch.files), (vec!["a.mkv".into(), name.clone()], vec![name.clone()]));
        for (line, said) in [
            (vec!["--control".into(), name.clone()], "--control needs a port"),
            (vec!["--control=7979".into(), "--automation-read-root".into(), name], "valid text"),
            (vec!["--control=7979".into(), "--control-token".into(), not_text("short")], "--control-token"),
            (vec![not_text("--control-token=short")], "`--control-token` is not valid text"),
        ] {
            let e = parse(&line).unwrap_err();
            assert!(e.contains(said) && !e.contains("short") && !e.contains('\0'), "{e:?}");
        }
    }
}
