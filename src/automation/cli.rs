//! The agent-native command line of Local Player: `mcp` (the MCP server on stdio), `run` (a script
//! of commands, headless), `commands` (the catalogue) and their usage. Everything else belongs to
//! the window or to the diagnostic CLI (`--probe`, `--bench`, `--help`, `--version`).
//!
//! The plumbing is the suite's `craft-mcp`: the server, the script steps with `"$N"` references and
//! the `--automation-read-root`/`--automation-write-root` flags. The commands are Local Player's
//! ([`super::catalogue`]), so the CLI, the MCP server and the palette reach the same ids.

use std::ffi::OsString;
use std::io::Write;

use craft_mcp::automation::RootFlags;
use craft_mcp::control_auth::{ChannelName, ClientTokenFlags, ConnectError, option_name};
use craft_mcp::remote::{Target, reach_app_with_variable};
use serde_json::{Value, json};

use super::catalogue;
use super::control::channel_name;
use super::launch::{is_option, roots};
use super::mcp::{Automation, Backend};
use super::session::Session;
use crate::cli::output;

/// How the agent-native command line is used (the window's own help is `--help` of [`crate::cli`]).
pub const USAGE: &str = "\
local-player-rs — Local Player automation

USAGE:
  local-player-rs mcp [--connect PORT|HOST:PORT [--control-token TOKEN | --control-token-file FILE] | --headless]
                      [--automation-read-root DIR]... [--automation-write-root DIR]...
      Run the MCP server on stdio. --connect takes PORT (loopback) or HOST:PORT; a host that isn't
      loopback is refused, and the app there must answer. Its token is TOKEN, else the one in FILE,
      else LOCALPLAYER_CONTROL_TOKEN, else the file the app generated for that port (the same user
      on this machine needs no flag). The token flags need --connect.
      Without --connect: the app at 127.0.0.1:7979 when its generated file for that port is there
      (only that file's token is sent; never the flags or the variable). Otherwise a headless
      session, with the reason on stderr: no such file, nothing listening there, or something there
      that is not this app's channel. It is an error instead when LOCALPLAYER_CONTROL_TOKEN is not
      a token, the file cannot be read, or the app is busy (or takes the token and closes without a
      word). Errors go to stderr; stdout carries only JSON-RPC.
      The root flags confine the files the commands read (a kind left out grants none of its
      access) and imply a headless session: a running app enforces its own.
  local-player-rs run [--cmd ID [--params JSON] | --script FILE|-]...
      Headless: run the commands in order and print one JSON result per step. --script (or
      --commands) reads a JSON array of {\"command\": ID, \"params\": {…}} objects, or one per line;
      a parameter that is exactly \"$N.path\" takes that value from step N's result.
  local-player-rs commands [--search TEXT]
      Print the command catalogue as JSON; --search keeps the ids, labels or menus containing TEXT.

An option it does not know is an error (exit code 2), and nothing runs; so is anything else that is
not an option. A command that ran and failed is exit code 1.

Playing needs the window: start it with `local-player-rs --control PORT [--control-token TOKEN]`
and point an MCP client at `local-player-rs mcp --connect PORT`. A headless session manages the
playlist and probes media. The window's channel listens on 127.0.0.1 only and runs nothing for a
connection that does not send its token first: TOKEN (at least 16 bytes; LOCALPLAYER_CONTROL_TOKEN
also sets it and, unlike an argument, does not show in the process list), else a random one the
app writes to control-PORT.token in %USERPROFILE%\\.localplayer on Windows (readable by you, the
administrators and SYSTEM), else in $XDG_RUNTIME_DIR/localplayer or ~/.cache/localplayer (yours
only). The app removes the file when it closes; after a crash or a kill it stays until the next
run on that port replaces it. Without a token the channel does not open.
";

/// Why a command line did not do what it asked.
#[derive(Debug, PartialEq, Eq)]
enum Failure {
    /// The line itself is wrong, and nothing of it ran: exit code 2.
    Usage(String),
    /// It ran and failed: exit code 1.
    Failed(String),
}

impl Failure {
    fn code(&self) -> u8 {
        match self {
            Self::Usage(_) => 2,
            Self::Failed(_) => 1,
        }
    }
}

impl From<String> for Failure {
    fn from(why: String) -> Self {
        Self::Failed(why)
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (Self::Usage(why) | Self::Failed(why)) = self;
        f.write_str(why)
    }
}

/// The refusal of an argument that `command` does not take: an option by its name alone and anything
/// else unsaid, as either may carry the control token.
fn unexpected(command: &str, arg: &str) -> Failure {
    if is_option(arg) {
        Failure::Usage(format!("unknown {command} option `{}` (`local-player-rs mcp --help` lists them)", option_name(arg)))
    } else {
        only_options(command)
    }
}

fn only_options(command: &str) -> Failure {
    Failure::Usage(format!("`{command}` takes only options (`local-player-rs mcp --help` lists them)"))
}

/// The options of `command`: what comes before `--`, with nothing after it. (Looked at before the
/// suite's parsers, one of which takes the `--` out and leaves what follows among the options.)
fn options<'a>(command: &str, args: &'a [String]) -> Result<&'a [String], Failure> {
    match args.iter().position(|arg| arg == "--") {
        None => Ok(args),
        Some(end) if end + 1 == args.len() => Ok(&args[..end]),
        Some(_) => Err(only_options(command)),
    }
}

/// The value after `flag`.
fn value<'a>(it: &mut std::slice::Iter<'a, String>, needs: &str) -> Result<&'a String, Failure> {
    it.next().ok_or_else(|| Failure::Usage(needs.into()))
}

/// The same, for a value that is no option: with its own left out, `flag` would take the one that comes next, which may
/// carry the control token, and the refusal of that as a command or a file repeats it.
fn plain_value<'a>(it: &mut std::slice::Iter<'a, String>, needs: &str) -> Result<&'a String, Failure> {
    value(it, needs).and_then(|value| if is_option(value) { Err(Failure::Usage(needs.into())) } else { Ok(value) })
}

/// Run the agent-native command line when `args` ask for it, and return its exit code; `None` means the
/// window or the diagnostic CLI (the default). `--help` wins over what is wrong elsewhere on the line.
/// `token_variable` is the value of `LOCALPLAYER_CONTROL_TOKEN`, which `main` took out of the
/// environment (`mcp --connect` sends it).
pub fn run(args: &[OsString], token_variable: Option<OsString>) -> Option<u8> {
    let command = args.first()?.to_str().filter(|first| ["mcp", "run", "commands"].contains(first))?;
    if args.iter().take_while(|arg| *arg != "--").any(|arg| arg == "-h" || arg == "--help") {
        let _ = write!(output(), "{USAGE}");
        return Some(0);
    }
    let outcome = text(&args[1..]).and_then(|args| match command {
        "mcp" => mcp(&args, token_variable),
        "run" => batch(&args),
        _ => commands(&args),
    });
    let Err(failure) = outcome else { return Some(0) };
    // `mcp`'s stdout is its client's JSON-RPC channel: its errors go to stderr, as its other
    // messages do.
    let mut out: Box<dyn Write> = if command == "mcp" { Box::new(std::io::stderr()) } else { output() };
    let _ = writeln!(out, "local-player-rs: {failure}");
    Some(failure.code())
}

/// The arguments after the command, which are all text; one that is not is told by its place.
fn text(args: &[OsString]) -> Result<Vec<String>, Failure> {
    let place = |n: usize| Failure::Usage(format!("argument {} is not valid text", n + 2));
    args.iter().enumerate().map(|(n, arg)| arg.to_str().map(str::to_owned).ok_or_else(|| place(n))).collect()
}

/// `mcp [--connect … [--control-token …|--control-token-file …] | --headless] [roots…]`: the
/// MCP server on stdio.
fn mcp(args: &[String], token_variable: Option<OsString>) -> Result<(), Failure> {
    let chosen = backend(args, |name, connect, tokens| reach_app_with_variable(name, connect, tokens, token_variable))?;
    let mut out = std::io::stderr();
    if let Some(why) = &chosen.headless_because {
        let _ = writeln!(out, "local-player-rs: headless ({why})");
    }
    let _ = writeln!(out, "local-player-rs: MCP server on stdio ({})", chosen.backend.describe());
    let mut server = craft_mcp::Server::new(Automation::new(chosen.backend));
    server.serve(std::io::stdin().lock(), std::io::stdout().lock()).map_err(|e| Failure::Failed(e.to_string()))
}

/// Where `mcp`'s calls go.
struct Chosen {
    backend: Box<dyn Backend>,
    /// Why there is no app to drive, when `mcp` went headless on its own (not for `--headless`).
    headless_because: Option<String>,
}

/// `mcp`'s backend from its arguments, the app reached through `reach` (the suite's
/// [`reach_app_with_variable`]; tests give the same decision over a temporary folder and a free port).
fn backend(
    args: &[String],
    reach: impl FnOnce(&ChannelName, Option<&str>, ClientTokenFlags) -> Result<Target, ConnectError>,
) -> Result<Chosen, Failure> {
    let (tokens, args) = ClientTokenFlags::take(options("mcp", args)?.to_vec()).map_err(Failure::Usage)?;
    let (flags, rest) = RootFlags::take(&args).map_err(Failure::Usage)?;
    let mut connect: Option<String> = None;
    let mut headless = false;
    let mut it = rest.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--connect" => connect = Some(value(&mut it, "--connect needs an address")?.clone()),
            "--headless" => headless = true,
            other => match other.strip_prefix("--connect=") {
                Some(address) => connect = Some(address.to_string()),
                None => return Err(unexpected("mcp", other)),
            },
        }
    }
    let roots = roots(&flags).map_err(Failure::Usage)?;
    if headless && connect.is_some() {
        return Err(Failure::Usage("use either --connect or --headless".into()));
    }
    if roots.is_some() && connect.is_some() {
        return Err(Failure::Usage("--automation-read-root and --automation-write-root confine the headless server; a running app enforces its own roots: start it with `local-player-rs --control PORT --automation-read-root DIR`".into()));
    }
    if headless || roots.is_some() {
        tokens.refuse_if_chosen("a headless session has no control channel").map_err(Failure::Usage)?;
        return Ok(Chosen { backend: Box::new(Session::new(roots)), headless_because: None });
    }
    match reach(&channel_name()?, connect.as_deref(), tokens) {
        Ok(Target::App(remote)) => Ok(Chosen { backend: Box::new(remote), headless_because: None }),
        Ok(Target::Headless { why }) => Ok(Chosen { backend: Box::new(Session::new(None)), headless_because: Some(why) }),
        Err(e) if e.nobody_listening() => Err(Failure::Failed(format!("{e} (start the app with `local-player-rs --control PORT`)"))),
        Err(e) => Err(Failure::Failed(e.to_string())),
    }
}

/// `run [--cmd ID [--params JSON] | --script FILE|-]…`: a headless script of commands.
fn batch(args: &[String]) -> Result<(), Failure> {
    let (flags, rest) = RootFlags::take(options("run", args)?).map_err(Failure::Usage)?;
    let mut session = Session::new(roots(&flags).map_err(Failure::Usage)?);
    let mut steps: Vec<(String, Value)> = vec![];
    // The step of the `--cmd` just given, which the next `--params` fills.
    let mut params_for: Option<usize> = None;
    let mut stdin_read = false;
    let mut it = rest.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--cmd" | "-c" => {
                steps.push((plain_value(&mut it, "--cmd needs a command id")?.clone(), json!({})));
                params_for = Some(steps.len() - 1);
            }
            "--params" | "-p" => {
                let raw = value(&mut it, "--params needs JSON")?;
                let params: Value = serde_json::from_str(raw).map_err(|e| Failure::Usage(format!("--params is not JSON: {e}")))?;
                if !params.is_object() {
                    return Err(Failure::Usage("--params must be a JSON object".into()));
                }
                match params_for.and_then(|i| steps.get_mut(i)) {
                    Some((_, slot)) => *slot = params,
                    None => return Err(Failure::Usage("--params must follow a --cmd".into())),
                }
            }
            "--script" | "--commands" => {
                let flag = arg.clone();
                let source = plain_value(&mut it, &format!("{flag} needs a file, or - for standard input"))?;
                if source == "-" && std::mem::replace(&mut stdin_read, true) {
                    return Err(Failure::Usage(format!("{flag} - is given twice: standard input is read once")));
                }
                let text = craft_mcp::script::read_source(source, craft_mcp::script::MAX_SOURCE_BYTES).map_err(|e| format!("{flag} {e}"))?;
                let parsed = craft_mcp::script::parse_commands(&format!("{flag} {source}"), &text, steps.len())?;
                steps.extend(parsed.into_iter().map(|c| (c.id, c.params)));
                params_for = None;
            }
            other => return Err(unexpected("run", other)),
        }
    }
    let mut out = output();
    let mut results: Vec<Value> = vec![];
    for (n, (id, params)) in steps.into_iter().enumerate() {
        let params = craft_mcp::script::resolve(&params, &results).map_err(|e| format!("step {n} ({id}): {e}"))?;
        let result = session.call("command.execute", &json!({"command": id, "params": params})).map_err(|e| format!("step {n} ({id}): {e}"))?;
        let _ = writeln!(out, "{}", json!({"step": "cmd", "command": id, "result": result}));
        results.push(result);
    }
    Ok(())
}

/// `commands [--search TEXT]`: the catalogue as JSON.
fn commands(args: &[String]) -> Result<(), Failure> {
    let mut search: Option<String> = None;
    let mut it = options("commands", args)?.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--search" => search = Some(value(&mut it, "--search needs text")?.clone()),
            other => return Err(unexpected("commands", other)),
        }
    }
    let list = Value::Array(catalogue::search(search.as_deref(), false));
    let mut out = output();
    let _ = writeln!(out, "{}", serde_json::to_string_pretty(&list).unwrap_or_default());
    Ok(())
}

#[cfg(test)]
#[path = "cli_tests.rs"]
mod tests;
