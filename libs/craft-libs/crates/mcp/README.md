# craft-mcp

The MCP plumbing of the Craft apps, shared so a second app is agent-native in a day instead of a
sprint.

The apps are agent-native: each exposes what it can do as **commands** (id, label, parameter
description, enabled state), and an agent drives it through a [Model
Context Protocol](https://modelcontextprotocol.io) server on stdio. This crate holds the part that
is the same in every app:

| module | what it is |
|---|---|
| `jsonrpc` | Newline-delimited JSON-RPC 2.0 framing, the MCP revisions this crate speaks, the bounded line reader. |
| `server` | `Server<H>` over stdio in front of a `Handler` the app implements (its tools, resources, prompts and the calls that run them). |
| `script` | `run --script job.json`: a JSON array or JSON Lines of steps, and the `"$N.path"` references between them. |
| `automation` | The `--automation-read-root` / `--automation-write-root` flags and the containment check they promise, and `PathGrants`, the same for an app that denies by default. |
| `control_auth` | The token every connection to an app's control channel sends first: the server's accept loop and handshake (`Gate`), the per-port token file (`ServerToken`, `TokenDir`), the client's lookup (`TokenSource`) and its errors (`ConnectError`), the `--control-token` and `--control-token-file` flags, and (feature `testing`) what an app's tests need to stay off the user's profile. |
| `remote` | The bridge to a running app over its loopback JSON control channel (`mcp --connect PORT`), with or without the token, and `reach_app`: where `mcp` sends its calls. |

The app still owns its commands, document model, renders and control channel (this crate gives
it the channel's authentication). This crate never
draws anything; its state is one server's connection and, for a control channel, the gate's queue
of waiting connections and its counts.

## Adopting it in an app

1. Vendor this crate at `libs/craft-libs/crates/mcp` (see the suite's `local-libs` protocol) and
   add it to the root `Cargo.toml`:
   ```toml
   craft-mcp = { path = "libs/craft-libs/crates/mcp/" }
   ```
2. Implement `Handler` over what the app already has. `call_tool` is the only required method;
   the tool schemas are the app's own (`tools()` returns them as MCP wants them).
3. Serve it from the app's CLI:
   ```rust
   let mut server = craft_mcp::Server::new(my_handler);
   server.serve(std::io::stdin().lock(), std::io::stdout().lock())?;
   ```
4. Take the same flags as the rest of the suite:
   ```rust
   let (roots, rest) = craft_mcp::automation::RootFlags::take(&args)?;
   ```
5. Read a batch or a job with `script::parse_commands` and substitute `"$N"` with `script::resolve`.
6. Document the server in the app's `docs/mcp.md` and point an MCP client at it; the same client
   configuration shape works for every app of the suite.

`Local Vector` (`local-vector`) is the reference implementation: its `crates/mcp` shows the full
surface (commands, resources, prompts, completion, progress and cancellation) on top of the
same ideas. Its engine already enforces the automation roots process-wide, so it uses
`RootFlags` only to read the command line the same way; an app without that uses `Roots` too.

## Flags (the suite contract)

```text
--automation-read-root DIR   (repeatable; --flag=DIR also works)
--automation-write-root DIR
```

- A path inside any of its kind's folders is allowed; `--root` itself counts as inside.
- A kind left out grants none of its access: read roots grant no writes, write roots grant no reads.
- With no root at all, `RootFlags` confines nothing. An app that denies by default uses
  `PathGrants` in its place (`let (grants, rest) = PathGrants::take(&args)?;`, then
  `grants.roots()?`, which gives the same `Option<Roots>`): with no root every path is refused, the
  error naming the flag that is missing, and `--automation-any-path` confines nothing. That flag
  has no value and is an error together with a root. Until an app makes the change, its behaviour,
  help and errors are the same, and `--automation-any-path` is an option it does not know. An app
  that makes it lists the flag in its help. `take` does not know the app's own options:
  `--connect --automation-any-path`, a value forgotten, grants every path. So the app calls it on
  what is left once its own options with a value were taken out (each refusing a value that starts
  with `--`).
- The folders must exist when given; links are followed; a Windows device name (`NUL`) or an
  alternate data stream (`x.svg:evil`) is refused.
- `mcp --connect PORT` takes a bare port (loopback), `HOST:PORT`, or `localhost:PORT`; a host that
  isn't loopback is refused. The error (`remote::normalize_addr`) says what is expected and never
  repeats what was typed, which may be a token given to the wrong option.
- `mcp` without `--connect` drives the app at the default port (7979) when this app's file for that
  port is there, and is otherwise headless, saying why (table below). `--control-token` and
  `--control-token-file` need `--connect`. `remote::reach_app` is that decision.
- A loopback port is **not authentication**: anything on the machine, and a web page posting to
  `127.0.0.1`, reaches it. A control channel that can write files or run commands requires a token
  (below).

## Authenticated control channel (`control_auth`)

The first line of every connection is
`{"id":…,"method":"auth","params":{"token":"…"}}`. The right token is answered
`{"id":…,"ok":true,"result":{"authenticated":true}}`; anything else (a wrong or missing token, a
line that is not JSON, another method, more than 4096 bytes before the newline, no complete line
within 10 s) gets `{"ok":false,"error":"authentication required"}` and the connection is closed
before anything it sent runs. This is the wire format Local Sheets and Local Slides already speak.
Two refusals say `busy` instead (below); every refusal has no id.

- **The token** (`Token`) has at least 16 bytes of UTF-8 (not characters) and no control
  characters; a generated one is 256 random bits from the operating system (`getrandom`), as 64
  hex characters. `Debug` never shows it (nor does that of `TokenSource`, `ClientTokenFlags` or
  `Remote`), and `==` compares in constant time.
- **Where it comes from** (`ServerToken::establish`): `--control-token VALUE` (`take_token_flag`:
  a missing value, a value starting with `--`, a short one or the flag twice is an error, and
  the message never repeats the value), else the app's variable (`<APP>_CONTROL_TOKEN`, from
  `ChannelName`; an invalid one is an error), else a generated one written to the user's folder:
  `%USERPROFILE%\.<app>` on Windows, `$XDG_RUNTIME_DIR/<app>` or `~/.cache/<app>` elsewhere
  (0700, file 0600), file `control-<port>.token`. The port is the one the listener really has, so
  `--control 0` writes a file the client finds; a listener that is not on loopback is refused. A
  folder or file that is a link (a junction too) is refused for writing and reading; a leftover
  file is replaced, never reused. A chosen token writes no file, and removes the file an earlier
  run left for the same port (a client would send that stale token and be refused).
- **Who can read the file**: on Unix only the user (0600 in a 0700 folder). On Windows the file
  inherits the ACL of the user's profile: the user, and also the machine's administrators and
  `SYSTEM`. It is not "only you".
- **The file's life**: the app keeps the `ServerToken` in its own state, which the main thread
  drops on the way out, and gives the `Gate` a clone of the token. Dropping it removes the file,
  unless another instance has since rewritten it: the file is read again first, and only one that
  still holds this token goes. Between that look and the removal there is an instant, so the token
  is dropped before the accept loop: while the port is held, nobody else writes that file. No destructor runs when the process is killed,
  when the session ends under it, when it leaves by `std::process::exit`, nor on a panic in an app
  that compiles with `panic = "abort"`: the file then stays until the next server on the same port
  replaces it (or, with a chosen token, removes it). An exit path that skips destructors calls
  `ServerToken::remove_file` first. The file is written to a temporary file in the same folder and
  renamed, so a client never reads half a token. A stale file a chosen token cannot remove (a link,
  no permission) does not keep the channel closed: it is in `ServerToken::stale_files`, for the
  app to warn about.
- **The accept loop** (`Gate::spawn`, which returns an `AcceptLoop` whose `stop` or drop ends it,
  or `Gate::accept_loop`, which never returns) admits every connection, runs its handshake on a
  thread of its own, and hands an authenticated one to the app's request loop,
  `serve(reader, writer)`, on that thread. The app keeps its request loop, its line limit and its
  dispatch; the crate keeps the rest:
  - **Waiting connections** have a pool of their own (`AuthLimits::max_pending`, 16) and never
    take a place of the authenticated ones. When a new connection comes with every place taken,
    the one that has waited longest gives way: it is answered
    `{"ok":false,"error":"busy: too many connections waiting to authenticate"}` and closed, unless
    its first line had already arrived (then it is read and answered as usual). A new connection
    always gets a place, so the gate does not turn the token's owner away for silent connections:
    its token, sent as soon as it connects, is read even if its place is taken before its thread
    looks. What a local flood can still fill is the system's queue of connections waiting to be
    accepted: the owner's connection may then time out before the app takes it (`NotListening`;
    without `--connect`, `mcp` goes headless and says the app's queue may be full).
  - **Threads**: a handshake's thread lives at most `AuthLimits::timeout` (10 s, a total, not per
    read; at most `MAX_AUTH_TIMEOUT`) to read the first line, or about 10 ms once it was let go,
    then up to `refused_grace` to write a refusal and `refused_grace` more to drain. Drains have
    `max_handshakes - max_pending` places (`AuthLimits::max_handshakes`, 64, at least
    `max_pending + 1`); a refusal that finds none is answered and closed at once, and its client
    may read a reset instead of the line (it reports `busy` either way). The threads alive are
    `max_handshakes` waiting or draining at most, plus the ones let go or refused in their last
    few milliseconds (about a hundred at the peak of the crate's flood test, on an idle machine).
    A hard ceiling holds them: with four times `max_handshakes` handshakes alive (256), the
    accepting thread takes no new connection until some end, and the rest wait in the system's
    queue. No new connection is closed on the accepting thread, unless no thread can be started
    for it.
  - **Authenticated connections** are limited too (`AuthLimits::max_authenticated`, 8), counted
    before the `authenticated` reply: a client with the right token past the limit is answered
    `{"ok":false,"error":"busy: too many control connections"}` in its place, and nothing it sent
    runs (the client reports "busy… nothing was sent"). The place is held until `serve` returns or
    panics.
  - **Refusals are read** by the client: the refusal, then the FIN, then what the peer had sent or
    sends meanwhile (a pipelined request, the token of a client that was let go before it wrote
    it) is drained for `AuthLimits::refused_grace` (250 ms). A close with unread input resets the
    connection, and on Windows the reset throws away the answer the client had not read yet. The
    app's own refusals after the token (a line too long, not JSON) go through
    `Gate::refuse_and_close`, which drains for the same gate's grace.
  - An authenticated connection is a `ControlStream`: one socket for the reader and the writer,
    never a `TcpStream::try_clone`, whose handle every program the app starts would inherit on
    Windows (the client then saw the app close only when that program ended). It has `Read`,
    `Write` and, through `Deref`, the rest of `TcpStream` (timeouts, `shutdown`); a loop that needs
    another half clones it. An app names it where it named the `TcpStream`:
    `fn serve(reader: BufReader<ControlStream>, writer: ControlStream)`.
  - It is handed over with `idle_timeout` (600 s) as its read timeout and `write_timeout` (30 s).
    One idle that long is closed by the app's loop (the read fails) without a word to the client.
  - **Events** (`Gate::on_event`): a failed accept (the loop waits 50 ms, doubling up to 5 s while
    accepts keep failing; no wait for a connection that went before it was taken), a connection no
    thread could be started for (closed), a refusal closed without the drain, one let go, the end
    of every handshake (`HandshakeOutcome`) and the loop's stop. Never a token, never a byte a
    client sent. The callback runs on the gate's threads, the accepting one included: it must not
    block (`eprintln!` blocks when stderr is a full pipe: an app that does not control its own
    stderr hands the events to a thread of its own, as in the example below), must not panic (a
    panic is caught and the gate goes on, but with `panic = "abort"` the process ends), nor take a
    lock held by the code that stops the loop (the stop waits for the loop's thread).
  - Every limit is the app's to choose (`Gate::with_limits`); its tests choose short ones instead
    of waiting 10 s or 600 s. `Gate::admit`, `Admitted::handshake` and
    `Authenticated::serve`/`into_parts` are the same steps for an app whose accept loop is its own.
- **The client** (`TokenSource::for_app`) reads the file the user named, else the variable (read
  once, when the source is made), else the file for the port (read again at every reconnection,
  so a restarted app's new token is found; on Linux the newer of `$XDG_RUNTIME_DIR/<app>` and
  `~/.cache/<app>`, since the server picked one by its own environment and an orphan may sit in
  the other). The token is a bearer secret: it goes to whoever listens on the port it is sent to.
  So it is only sent to loopback, a host name (`localhost`) only to its IPv4 loopback addresses
  (the apps listen on `127.0.0.1`, and anything on the machine may listen on `[::1]` at the same
  port; `[::1]` is tried when written as such), and a failed connection moves on to the next
  address while the token is written on the first connection made and nowhere else. For the same
  reason `mcp` sends a chosen token (flag or file) only with `--connect`, and without it never
  sends the variable: the default port is the whole suite's.
- **`mcp` without `--connect`** (`reach_app`, connect = none, no token flag), by what is at the
  default port; the token, when one goes, is always the one in this app's file for that port:

  | this app's file for the port | at the port | token sent | result |
  |---|---|---|---|
  | none | anything | none: nothing is dialed | headless ("no control token file … nothing was dialed") |
  | unreadable, a link, no token | anything | none | error `BadToken` |
  | there | nothing, or an app whose queue of connections to accept is full | none | headless (the file was left by an earlier run, or the app's queue is full) |
  | there | this app's server, same token | the file's | the app (`Target::App`); first answer within 1.5 s, later reconnections 30 s |
  | there | this app's server, full | the file's | error `Busy` |
  | there | something that takes the token and closes or resets without a word | the file's | error (`Busy`, or `Io`), naming the file and the ways out: delete it if it is left from an earlier run, or `--headless`, or `--connect PORT` |
  | there | a server that refuses it, an app without a token, a program that does not speak `auth` | the file's | headless, naming the file ("did not accept …") |
  | there | something that does not answer in 1.5 s | the file's | headless, naming the file ("did not answer …", which may also be this app too slow to answer) |

  An invalid `<APP>_CONTROL_TOKEN` is an error in this branch too; a valid one is never sent
  there, and the headless reason says it is only sent with `--connect`. The file is never removed
  by the client. With `--connect PORT` the app there must answer: the token is the flag's, else the
  named file's, else the variable's, else the app's file for that port. A token flag without
  `--connect` is an error.
- **Client errors** (`ConnectError`) are told apart: `NotListening` (where "start the app with
  `--control PORT`" is the hint, `nobody_listening()`; on Windows, which retries a refused
  connection until the timeout, it also comes from a live app whose queue of connections to accept
  is full), `ConnectTimedOut` (outside Windows: something holds the port and does not accept),
  `NoToken`, `BadToken` (the variable, the named file or the port's file is there but unusable),
  `Refused`, `Busy`, `TimedOut` (the port took the connection and did not answer the token),
  `Foreign` (it answered, but not like the control channel), `Address`, `Io`. What the port
  answered appears only as an excerpt of at most 200 characters, control characters replaced, and
  not at all when it holds 8 or more characters in a row of the token that was sent, in any letter
  case (an echo of the token, whole or cut; fewer characters, or ones spread apart, are not looked
  for). Neither `Display` nor `Debug` shows the token itself. A `--control-token-file` that is not
  there, nor the folder it would be in, is not named when the name is long enough to be a token
  (the two flags mixed up); `Debug` of the flags, the source, `Remote` and `Target` says only that a
  file was given (`<given>`).

The server, in the app:

```rust
use craft_mcp::control_auth::{ChannelName, Gate, GateEvent, ServerToken, take_token_flag};

let (flag, args) = take_token_flag(std::env::args().skip(1).collect())?;
let name = ChannelName::new("localsheets")?;
let listener = std::net::TcpListener::bind(("127.0.0.1", port))?;
// Kept in the app's state (here: `main`'s), dropped by the main thread on the way out, which
// removes the file. `variable`: read and removed at the start of `main` (below).
let token = ServerToken::establish_with_variable(&name, &listener, flag, variable)?;
if let Some(file) = token.file() {
    eprintln!("localsheets: control token in {}", file.display()); // never the token itself
}
for stale in token.stale_files() {
    eprintln!("localsheets: {stale}"); // a file an earlier run left, which clients may read
}
// The callback runs on the accepting thread, where a write to stderr blocks when stderr is a full
// pipe: it only hands the events that need the user (the listener failing, the machine out of
// threads) to a thread of the app's, which writes them. A full channel drops the line rather than
// wait. Floods and handshakes are routine; log them only when debugging.
let (report, reports) = std::sync::mpsc::sync_channel::<String>(64);
std::thread::Builder::new().name("control-log".into()).spawn(move || {
    for line in reports {
        eprintln!("localsheets: control: {line}");
    }
})?;
let gate = Gate::new(token.token().clone()).on_event(move |event| match &event {
    GateEvent::AcceptFailed { retry_in, .. } if !retry_in.is_zero() => drop(report.try_send(format!("{event:?}"))),
    GateEvent::NoThread { .. } => drop(report.try_send(format!("{event:?}"))),
    _ => {}
});
let refusing = gate.clone();
// Kept in the app's state too: dropping it stops the loop and closes the port.
let channel = gate.spawn(listener, move |mut reader, mut writer| {
    // The app's own loop, line limit and dispatch. `reader` may already hold a request.
    // A line it will not run: `refusing.refuse_and_close(&mut reader, &mut writer, "request line too long")`.
    serve_requests(&refusing, &mut reader, &mut writer);
})?;
run_the_app(); // returns when the window closes
// The file first, while the port is still this app's: no other instance can have written its own
// there yet. (In a struct, fields drop in the order they are declared: the token above the channel.)
drop(token);
drop(channel);
// An exit path that skips destructors (`std::process::exit`) calls `token.remove_file()` first.
```

The client (`mcp [--connect PORT [--control-token T | --control-token-file F]]`, a CLI):

```rust
use craft_mcp::control_auth::{ChannelName, ClientTokenFlags};
use craft_mcp::remote::{Target, reach_app_with_variable};

let (tokens, rest) = ClientTokenFlags::take(args)?;
// … the app's own flags in `rest`: `--connect`, `--headless`, the automation roots …
if headless || roots.is_some() {
    tokens.refuse_if_chosen("a headless session has no control channel")?;
}
let name = ChannelName::new("localsheets")?;
match reach_app_with_variable(&name, connect.as_deref(), tokens, variable) {
    Ok(Target::App(remote)) => serve_mcp_with(remote),
    Ok(Target::Headless { why }) => { eprintln!("localsheets: headless ({why})"); serve_mcp_headless() }
    Err(e) if e.nobody_listening() => Err(format!("{e} (start the app with `local-sheets --control PORT`)")),
    Err(e) => Err(e.to_string()),
}
```

### Naming an option the app does not know

An argument the app does not know is never repeated whole: `"--control-token VALUE"` in one
argument (one item of an MCP client's `args`, a quoted shortcut) or `--control-token:VALUE` is not
the flag, so it reaches "unknown option", and the message goes to stderr and the log. That message,
and only that one, names the option through `option_name`, which cuts the argument at the first
character no option's name has, and after the token flags (`--control_token` too) even when nothing
stands between:

```rust
use craft_mcp::control_auth::option_name;

other => return Err(format!("unknown mcp option `{}`", option_name(other))),
```

An argument that does not start with `-` and is long enough to be a token comes back as
`(not shown)`. An app that parses with `clap` passes `option_name` what clap says it did not
expect, and drops clap's suggestion, which repeats the argument as it was typed.

A positional argument the app turns down is not an option's name: the message says its position
("argument 3") or what was expected there, never the text.

What `option_name` cannot tell: a name is not hidden for being long, or a mistyped
`--automation-read-root` would not be named. So a token that begins with `-` and stands alone, or
one stuck to any other option with nothing between, is shown as a name.

### Keeping the token variable away from child processes

An app with a window starts processes (the file picker, a link opened in the browser, the
updater's helper), and they inherit its environment, `<APP>_CONTROL_TOKEN` included. So the app
takes the variable out of its environment at once, in both modes, and hands its value over:

```rust
fn main() -> Result<(), Box<dyn std::error::Error>> {
    // First, before any thread: `remove_var` is `unsafe` because another thread could be reading
    // the environment, which is why this is the app's and not the crate's (`unsafe_code = "forbid"`).
    let name = ChannelName::new("localsheets")?;
    let variable = std::env::var_os(name.env_var());
    // SAFETY: no other thread exists yet.
    unsafe { std::env::remove_var(name.env_var()) };
    // … then `ServerToken::establish_with_variable(&name, &listener, flag, variable)` for the
    // window, or `reach_app_with_variable(&name, connect, tokens, variable)` for `mcp`.
}
```

They behave as `establish` and `reach_app` with the variable in the environment (same precedence,
same errors naming the variable, blank as unset, never sent without `--connect`); those two are
these with `var_os` of the environment. `ChannelName::token_from_variable` reads a value the same
way, for an app that needs the token itself. Known limit: on Linux the process's initial
environment stays readable in `/proc/PID/environ` by the same user, whatever the app removes.

`Remote::lazy_authenticated(addr, source)` (and `connect_authenticated`, which reports a
`ConnectError`) is the bridge itself, for a client with its own policy;
`with_handshake_timeout` changes the 30 s the app has to answer the token.

`mcp --connect` starts serving only once the app has answered the token, and a program that takes
the connection and says nothing holds it for those 30 s. A caller that would rather not wait gives
the first connection its own time: `reach_app_within(&name, connect, tokens, variable,
first_answer)` (or `Remote::connect_authenticated_within`). It fails with `TimedOut` after that
long; later reconnections still have 30 s, and without `--connect` the first answer still has
1.5 s.

### Giving up a call

`Remote::call` waits for the app: up to 90 s without a byte of the reply. A server that hears
`notifications/cancelled` (or its transport closing) while a call runs uses `call_cancellable`,
which asks on the same thread, about every 100 ms while nothing moves, whether to go on; no thread of the app's own is
needed around the bridge:

```rust
use craft_mcp::remote::CallError;

match app.call_cancellable(method, params, || token.is_cancelled()) {
    Ok(result) => Ok(result),
    // In the queue, or never connected, or refused: the app ran nothing of it, and never will.
    Err(CallError::NothingRan { given_up, why }) => Err(why),
    // Sent, and given up (`given_up`) or cut by a failure: it may have run, or may still.
    Err(CallError::MayHaveRun { given_up, why }) => Err(why),
    // The app ran it and answered with an error.
    Err(CallError::Answered(why)) => Err(why),
}
```

An app that only passes the message on needs no `match`: `.map_err(|e| e.to_string())` says the
same as `call` ("nothing was sent", "operation may have completed; inspect state before
retrying").

- Giving up does not stop the app: it only ends the wait. The app still answers, and the next call
  first waits for that reply and drops it. That wait is the queue: a call given up there was never
  sent. So calls keep their order and none gets the reply of another.
- The bridge never sends a call twice, whatever happened to it.
- A connection attempt (800 ms for each address) is the only wait that is not interrupted.

**Tests of an app** never read the user's real profile, variable or port 7979. These read them:
`reach_app` (profile, variable, 7979), `reach_app_with_variable` and `reach_app_within` (profile,
7979),
`ClientTokenFlags::source` and `TokenSource::for_app`/`Lookup::for_app` (variable and profile),
`Lookup::port_files` and `TokenDir::for_user` (profile), `ServerToken::establish` (variable and
profile), `ServerToken::establish_with_variable` (profile). A test turns on the feature `testing` in
`[dev-dependencies]` (`craft-mcp = { path = "…", features = ["testing"] }`) and uses
`control_auth::testing::TestTokenDir`, a temporary folder removed on drop:

- the server: `ServerToken::establish_with(listener, chosen, Some(&dir))` with `tmp.tokens()` (or
  `tmp.establish(listener, chosen)`), and `Gate::with_limits` with short limits;
- a client with a known address: `Remote::connect_authenticated(addr, TestTokenDir::lookup(&name, dir))`
  (that folder only, never the variable);
- `mcp`'s decision: `tmp.reach_app(&name, connect, tokens, default_addr, variable)`, a user whose
  folders are inside `tmp` (a server for it writes to `tmp.child_tokens(&name)`), with a free port
  of the test's as the default port and the variable given or unset (`tmp.reach_app_within` also
  takes the time for the first answer);
- the app's own binary as a child: `tmp.isolate(&mut command, &name)` (`USERPROFILE`, `HOME` and
  `XDG_RUNTIME_DIR` inside the folder, `<APP>_CONTROL_TOKEN` removed); it writes its token to
  `tmp.child_tokens(&name)`. The app's own settings folders are the app's to isolate;
- a stand-in app, for the client's side: `control_auth::testing::accept_within(&listener, within)`
  in place of `listener.accept()`, so a client that never connects fails the test (`TimedOut`)
  instead of holding the run for ever.

## Deliberate limits

- The stdio server is single-threaded: one request at a time, answered before the next line is
  read. No cancellation, no progress notifications, no "busy" replies. An app that needs those
  grows them on top (Local Vector's own server is the worked example); a new app should not need
  them on day one.
- The control channel's gate makes idle connections harmless, and a flood of them slow, not
  closed to the owner: every new connection gets a place, the owner's token is read even after its
  place was taken, and the threads are held under four times `max_handshakes`. A flood can still
  fill the system's queue of connections to accept, where the owner's connection may time out;
  refusals past the drain places may reach their clients as resets.
  A process of the same user can also read the token file; the token keeps out other users'
  processes (on Unix) and web pages, not the user's own software.
- `script::resolve` binds at most 256 MiB of copied values per step and walks at most 64 levels
  deep; `parse_commands` takes at most 100 000 steps and `read_source` 64 MiB of text. Scripts are
  untrusted input.

## Provenance and licence

Adapted from **`storytold/vectorcraft`** (`crates/mcp`, `docs/mcp.md`, `docs/control-protocol.md`)
and **`storytold/wordcraft`** (the `mcp --connect` bridge and `run --script`), both
`MIT OR Apache-2.0`. What changed: the app-specific tools, resources, prompts, cancellation and
progress were left behind; the protocol framing, the automation-root containment and the step
references are theirs. `script::resolve` and its tests are Local Vector's
`crates/engine/src/steps.rs`, which is itself vectorcraft's, moved here so every app shares one
implementation.

This crate is `MIT OR Apache-2.0`, as the rest of the suite. The vendored copy is the mirror; the
source of truth is the suite's `local-libs` repository (`crates/mcp`), replicated by `sync.ps1`.
