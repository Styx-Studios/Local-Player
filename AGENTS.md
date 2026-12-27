# AGENTS.md - Local Player

100% local and offline media player in pure Rust — João's daily driver (the
predecessor `local-player` used mpv + IPC). Pure Rust + egui, single-crate app.
No account, no telemetry, no dependency on third-party servers, no
external playback process.

## How work reaches `main` (common to every Local app)

This repository is one of the Local apps. The suite-wide rules live in the maintainer's private
`dev-notes` repository (`AGENTS.md`, `MEMORY.md`, `docs/git-protocol.md`, `docs/planos/padrao-craft.md`).
**If you are an agent and that repository is not on this machine, stop and ask the maintainer before
changing anything:** the rules below are the summary, not the whole.

- **Never in the main checkout.** Work in a worktree `<root>/worktree-claude/<repo>-<topic>` on a
  branch `claude/<topic>`, created from an up-to-date `origin/main`; push the branch. The main
  checkout stays clean on `main`. Nothing is committed directly to `main`.
- **Commits:** in Portuguese, one intent per commit, no `Co-Authored-By`. Everything published in the
  repository (README, ROADMAP, docs, code comments, this file) is in English.
- **Local gate before every push:** `cargo xtask ci` (format, clippy with `-D warnings` over the whole
  workspace, build, the layering gate, unit and kittest tests, the app's own checks, `cargo deny`,
  the `local-libs` mirror check). Never
  `cargo fmt --all`: it reformats the vendored code in `libs/`. Changed `packaging/`? The gate still
  runs: tests read the `.wxs`, `.desktop` and metainfo files.
- **Release only through `release.sh`** (`Styx-Studios-Crates/scripts/release.sh <app> <branch> <X.Y.Z>`
  in `dev-notes`): it merges the green branch, bumps the version, waits for CI on `main` and pushes
  the tag; GitHub Actions builds and publishes. Never create a tag or a release by hand. Changes that
  do not alter the binary (docs, this file, README, workflows, `deny.toml`) need no release: open a
  pull request from the `claude/<topic>` branch, wait for green CI and merge it; no version bump, no tag.
- **Delivery standard** for code and UI:
  - a clean-context review of each unit before the next one;
  - a test that fails without the change for every bug, and a test for every new function;
    `cargo test` never reads or writes the user's real settings, files or AI connections;
  - UI: a visual pass in light and dark, at the window's minimum width and at about 1100 px, using
    mouse **and** keyboard;
  - accessibility: every new or touched control has a name, the right role and works from the
    keyboard (visible focus, Tab order, Enter/Space, Esc), with an automatic kittest check on the
    AccessKit tree;
  - docs that the change made false (README, ROADMAP, this file) fixed in the same change.
- **Dependencies:** every added, removed or updated dependency needs the committed `Cargo.lock` and a
  line in the suite's dependency inventory (kept in a private repository of the organization). No git dependencies.
- **Shared code** (`craft-a11y`, `craft-desktop-theme`, `craft-i18n`, `craft-icons`, `craft-mcp`,
  `craft-media`, `craft-palette`, `craft-platform`, `craft-update`, under `libs/craft-libs/crates/`):
  these are mirrors of `Styx-Studios/local-libs`. Change them at the source and sync;
  `scripts/check-mirror.sh` fails otherwise.
- **Secrets:** never read, copy or print keys, keystores, passphrases or `.env` files.

## Rules
- **No git sources:** no dependency may point to `git+` (CI checks this).
  Everything comes from crates.io (pinned by the lock) or from `libs/` (vendored).
- **Disk:** on the maintainer's workstation the `target/` policy of `dev-notes` (`MEMORY.md` §4) applies; elsewhere, `cargo clean` when done.

## Structure
- `src/` — single-crate app (`i18n.rs`, `prefs.rs`, `theme.rs`: the app's language, preferences and theme); `src/engine/` is the playback engine (its own
  threads: symphonia/filmcraft decode, SPSC ring and cpal output); `src/pickers.rs`:
  native async picker via rfd + pollster (XDG portal on Linux)
- `src/system.rs`: whatever reaches the person's computer (settings and log folders, updater, opening a page, file
  dialogs, hardware decoders, the engine with its sound output) is in `src/system/real.rs`, which the test program does
  not compile; the tests get `src/system/double.rs`, and `src/engine/output_double.rs` in the place of the sound output.
  `src/system_tests.rs` refuses a way to the system anywhere else, and a test that starts a program, opens the real
  channel, changes the environment or makes a temporary folder outside `src/scratch.rs` (whose folders go with the
  test, also when it fails). A new way to the system goes into both files
- `src/main.rs`: the first statement of `main` is `let opengl = craft_platform::graphics::answer_opengl_probe();`, and
  nothing goes before it: to try the OpenGL driver, the app starts a copy of itself, and that copy runs whatever comes
  first. `main_answers_the_opengl_probe_first` refuses anything else there, and `tests/opengl_probe_copy.rs`
  (Windows) runs the program as that copy. The window opens through `craft_platform::graphics::Launch` (`opening()`),
  never `eframe::run_native`: backends, second start, translated message and a non-zero exit code when nothing opens,
  and `graphics.log` in the settings folder. `creator()` owns the settings, the files, the metrics, the control channel
  and the roots: `Launch` runs it once at most, and drops it, with the channel and its token file, when no window opens
- `src/video/gpu.rs` draws the video on whatever `Launch` opens: DirectX 12, OpenGL or the CPU (WARP). The 16-bit
  textures are asked of each adapter that has them (`with_16_bit_textures`) and never required; without them 10-bit
  video goes to 8-bit ones. A shader or pipeline the device refuses is an `Err`, with sound and a status line, never a
  panic. `src/video/gpu_tests.rs` (Windows) draws frames on WARP and compares them with `src/video/tone.rs`, the same
  arithmetic on the CPU: a change to the shader goes into both
- Command line: `src/automation/launch.rs` (`--control`, the token, the roots), `src/cli.rs` (`--probe`, `--bench`,
  help, version, the files) and `src/automation/cli.rs` (`mcp`, `run`, `commands`). Arguments are `OsString`: a file
  name need not be text (the playlist takes text alone, so such a file is left out, and the window says so). What
  begins with `-` is an option until `--`; one the app does not have is exit code 2 and no window (with a single `-`, a
  file of that name in the current folder comes first)
- What the app remembers: `config.json` (`src/prefs.rs`), `player.json`, `playlist.json` and `resume.json`
  (`src/resume.rs`), all through `store::update`: only what changed in this window, over what the file has now, under
  `<name>.lock`, through `files::replace` (temporary file in the same folder, flushed to the disk, and rename: a power cut
  leaves the old file or the new one). What this version doesn't know in a file stays there, and an unreadable one is
  copied to `<name>.unreadable.json` first. Positions merge file by file; the list of `playlist.json` is one choice, and
  of two windows that change it the last one's stays. The save of the position every 5 seconds runs on one thread
  (`src/writer.rs`), as the flush of a slow disk would be a late frame; a stop, the end of a track, closing and the end
  of the session save on the UI thread after `Writer::overtake`, so the older position never lands on the newer one. A
  failed save stays pending and goes with the next one; a choice says so in the status line, a position in the session log
- A picture that is late: the sound never waits, and `engine/catch_up.rs` says which picture to decode next. The picture
  never stops to catch up: what is skipped at once is limited by the pace the decoder has shown, and only a keyframe that
  the file tells of (`MediaSource::keyframe_between`) is jumped to. A skip only pays when the decoder leaves a picture out
  (`gop_stats().skipped`); in a film with none to leave out each one skipped is decoded and not shown, so it stops after a
  few. The first picture after a seek is always the exact one
- Minimized: `eframe` calls `App::logic` alone. Whatever has to go on with no window (the engine's events, the playlist,
  the saves, the control channel) is in `PlayerApp::step`, and what draws or reads the person's input is in `frame`. No
  picture is decoded meanwhile (`VideoPipeline::watch`). winit does not say on Windows that a window is covered by
  another: only a minimized one counts
- Which decoder opens a file is told by its content (`engine/formats.rs`), and the extension only decides what the content
  doesn't. When the first one can't open it the other is tried, but the sound reader (symphonia) finds MPEG audio in
  anything: it never gets a Matroska, AVI, MPEG, MXF or Y4M, nor a file with the name of a film and no mark, unless that
  one starts with a frame of MPEG audio or AAC. MP4 is for both, as only the sound reader has ALAC. `MEDIA_EXTS`
  (`src/main.rs`) has only the formats that a real file was seen playing in: the same list goes to the `.desktop` file,
  the MSI and the README
- "This player does not have the format" (`ErrorKind::Unsupported`) is said of a file that has the mark of one we lack
  (AC-3, DTS, TrueHD, ASF: `is_missing`), of one that a reader knew and refused for its codec, and of one that nobody
  knows, whose name is of nothing that plays either. A file that plays by its name and has no mark, or that was cut
  before the first picture, is damaged: `ErrorKind::Open`. A film whose sound has no decoder plays without it
  (`open_sound`, or `go_on_silent` when that is found out half way). A film that nobody hears, for that or for lack of a
  sound output, ends with its picture (`VideoPipeline::has_audio`)
- A file gets into the playlist through `is_playable`, whichever way it comes (dialog, drop, "Open with", folder, agent):
  a `.ts` is looked into, as it may be TypeScript. What the person chose is looked at outside the UI thread
  (`PlayerApp::add_files`), and one chosen alone that stays out says why
- A burst (the arrow held, N pressed ten times): the engine's thread takes every command that is waiting and keeps the
  last of each kind, nothing before the last file (`gather`). What is being done for the file before is given up: each
  read of a file goes through `MediaFile` (`engine/file.rs`), which fails once another `play` or `stop` came, and a
  seek or the end of the pipeline cancels the picture being decoded (`VideoPipeline::cancel`). From the moment the UI
  moves the clock (`Clock::leap`: a play, a stop, a seek) until the engine has done it (`Clock::landed`), the clock stands
  at the new place: what the engine plays and publishes meanwhile is of the old one, and the video would run after it. Whatever reads the file
  being played, for whatever reason, reads it through `MediaFile` with `PlayerEngine::wanted`
- A position is remembered only while the engine has the file open (`PlayerApp::opened`): a file that does not open, and
  a window closed after a stop, leave the saved one alone. Only `Event::TrackEnded` (and the `End` of a film with no
  sound) sets it back to 0; a track that fails is `Event::TrackFailed`, and keeps the position it had; so is a file of
  sound that ends well before the length it declares (`cut_short`). In the first
  seconds of a file (`RESUME_MIN_SECS`) the position already saved stays (`place_to_remember`). Each `play` and
  `stop` has a number that the engine's events carry (`Sent`), and `poll` leaves out those of the file before: a late
  `DurationKnown` would open the next one
- Closing: the updater closes the app without asking, so its card is drawn by `update_step` with
  `show_if(ctx, !self.work_in_progress())`. Anything new that a close would cut goes into `work_in_progress`, with a
  test in `src/ui_tests/closing.rs`; today: a file dialog, a folder being read (2 minutes at most), a reply of the
  control channel (10 seconds at most). `on_session_end` (Windows signing out or shutting down) saves everything in
  `Query` and again in `Ending`, and stops nothing: another app may cancel. It opens no dialog and must not panic
- Keyboard: under a modal (`top_modal_layer()`: the update card, the Settings) the app reads no key and `Ctrl+K` opens
  nothing. A new shortcut goes after that check, in `handle_shortcuts`, and into `src/ui_tests/keys.rs`. A key held down
  acts once, except `KEYS_THAT_REPEAT` (arrows, `Z`, `X`), and those only if they went down
  with nothing in front and during the same file
- stderr: `say!` (`src/main.rs`), never `eprintln!`, which panics when nobody reads
- Suite shell = `src/shell.rs` + craft-icons + craft-palette + craft-desktop-theme
  (mirrors of local-libs)
- `icons/` — app icons (only `icon.png` 128×128; the larger master PNG is still pending)
- `assets/app-icon/hicolor/` — committed icon tree (generated by `packaging/icons.sh`)
- `libs/` — vendored, `exclude`d from the app's workspace:
  - `egui/` + `winit/` — craft standard forks
  - `craft-libs/` — desktop-theme, icons, palette (the shell), i18n, update and
    `craft-media`/`craft-docpath`
  - `filmcraft/` — its own workspace (`libs/filmcraft/Cargo.toml`) with the FilmCraft
    container/codec crates used by the engine; `crates/hwdec`
    (`filmcraft-hwdec`) is the cut-down of the upstream `filmcraft-platform`: hardware
    decoders for Windows (Media Foundation/DXVA) and Linux (VA-API/NVDEC) with
    transparent SW fallback. What we changed in it is marked `// fork local-player-rs:` and listed in
    `docs/upstream/fork-patches.md`
- `packaging/windows/package.ps1` + `local-player-rs.wxs` — per-machine MSI (WiX v5,
  Program Files\Local Player RS) and portable zip
- `packaging/linux/` — `package.sh` (AppImage + FHS tar + install.sh + deb/rpm),
  `local-player-rs.desktop`, `local-player-rs.metainfo.xml.in`, `nfpm.yaml`, `postinst.sh`
- `packaging/arch/PKGBUILD` — Arch package built from the release's FHS tarball

## Build
```
cargo check                                # engine + shell (no target/ afterwards: cargo clean)
cargo build --locked                       # debug
cargo test --locked                        # tests
cargo xtask ci                             # the local gate: the same as CI (fmt, clippy, build, assets, layers, tests, cargo-deny,
                                           # local-libs mirrors)
                                           # except the tests of libs/filmcraft, which only the CI runs: see ci.yml
cargo xtask assets                         # every image/icon/font file is attributed in assets/ATTRIBUTION.md; no Adobe assets
cargo xtask layers                         # the crate layering rule (xtask/src/layers.rs)
cargo xtask version set X.Y.Z              # bump (Cargo.toml + lock); release.sh runs it
cargo xtask check                          # checks that the versions are in sync
```

## Agent-native (MCP)
Every app command is reachable by an agent. The server is `local-player-rs mcp` (stdio), on top of the
suite's `craft-mcp` (`libs/craft-libs/crates/mcp`, source `local-libs` — mirror, do not edit), with
three tools: `command_list` (the catalogue: id, label, menu, `appOnly` and the parameter schema),
`command_run` (one id with `params`) and `command_batch` (steps in order, with `"$N.path"` pulling the
result of an earlier step). Without an MCP client: `local-player-rs commands [--search TEXT]` prints
the catalogue and `local-player-rs run --script job.json` runs the same steps. The catalogue is
`src/automation/catalogue.rs` — the palette commands plus `media.probe`, which the app already had as
`--probe`. No new actions.

Playing needs the window (audio output, GPU): headless does what is the player's document — the
playlist (`playlist.add_file`/`add_folder`/`clear`) — and reads container metadata (`media.probe`);
transport, seek, volume, subtitles, viewport, dialogs and quit say `appOnly` and headless refuses them,
pointing to live mode (`src/automation/session.rs`, the same commands in the window through `src/live.rs`).

Live mode: `local-player-rs --control PORT` (1 to 65535) opens the JSON channel on `127.0.0.1` and
`local-player-rs mcp --connect PORT` attaches MCP to it (bare port = loopback; a host that is not loopback
is refused before connecting). The channel is authenticated with the suite's `craft_mcp::control_auth`
(`src/automation/control.rs`; the rules are the README of `libs/craft-libs/crates/mcp`):

- **Handshake.** The first line of every connection must be `{"id":…,"method":"auth","params":{"token":"…"}}`.
  A wrong or missing token, or no line within 10 s, is answered `authentication required` and closed before any
  line it sent runs. Two refusals say `busy` instead: a connection still waiting when the gate needs its place
  (16 waiting at once; the oldest gives way), and a ninth authenticated connection (8 are served at once).
- **The token.** `--control-token TOKEN` (at least 16 bytes of UTF-8), else `LOCALPLAYER_CONTROL_TOKEN`, else a
  random one written to `control-PORT.token` for the port the listener really has, in
  `%USERPROFILE%\.localplayer` on Windows (the profile's ACL: the user, the administrators and `SYSTEM` can read
  it) or `$XDG_RUNTIME_DIR/localplayer` / `~/.cache/localplayer` elsewhere (0600 in a 0700 folder). The channel
  name is `localplayer` (`control::CHANNEL`): the product's name, without the binary's hyphen and `-rs`. When no
  token can be set up (an invalid variable, no user folder, a folder that is a link) the app does not start, as
  with a taken port; the reason goes to stderr.
- **The variable never reaches a child.** `main` takes `LOCALPLAYER_CONTROL_TOKEN` out of its own environment as
  the first thing after the OpenGL probe, in every mode (the update helper's too: `var_os` and `remove_var`, before any
  thread of the program exists), and hands the value over: to the window's channel
  (`ServerToken::establish_with_variable`) and to `mcp` (`reach_app_with_variable`). The system's opener
  (`ShellExecuteW`, `xdg-open`, which also gets `env_remove`), the updater's helper, the file picker and the
  decoders' native libraries never inherit it. An invalid value is an error only where the suite's lib reads it:
  with `--control` and no `--control-token`, and in `mcp` without `--connect` or with `--connect` and no token
  flag; `--headless`, a root flag, `--control-token` and `--control-token-file` never read it. On Linux the
  process's initial environment stays readable in `/proc/PID/environ` by the same user.
- **The file's life.** The `Control` (in `PlayerApp::control`) owns the `ServerToken` and the gate's
  `AcceptLoop`; the main thread drops it when the window closes, which removes the file and then stops the channel (in
  that order: with the port free first, another run could take it and have its own file removed). When no window opens,
  `Launch` drops what would have made the app, and the file goes too. Nothing removes it when the process is killed, the session ends under it, or a panic does not unwind to the
  app's state (the release profile keeps `panic = "unwind"` for the engine's `catch_unwind`): the file then stays
  until the next run on the same port replaces it (or, with a chosen token, removes it). `main` leaves by returning an
  `ExitCode`, and nothing calls `std::process::exit`; an exit path added after the channel opens must drop the
  `Control` first.
- **Idle connections.** An authenticated connection that sends nothing for 600 s is closed by the app without a
  word; `Remote` (the `mcp` bridge) notices and reconnects, with the token, at its next call.
- **The client.** `mcp --connect PORT` sends `--control-token TOKEN`, else the token in `--control-token-file FILE`,
  else `LOCALPLAYER_CONTROL_TOKEN`, else the file the app generated for that port, so an agent of the same user
  needs no flag when the app's token was generated (a token chosen with the flag or the variable writes no file:
  the client then needs it too). The token flags need `--connect`. `mcp` without `--connect` drives the app at
  127.0.0.1:7979 only when this app's generated file for that port is there, sending only that file's token.
  Otherwise it runs headless, with the reason on stderr (`local-player-rs: headless (…)`): no such file, nothing
  listening there, or something there that is not this app's channel. It is an error instead when the variable
  is not a token, the file cannot be read, or the app is busy (or takes the token and closes without a word).
  Every `mcp` error goes to stderr: stdout is the client's JSON-RPC channel. "start the app with
  `--control PORT`" is said only when nothing listens at a port given with `--connect`.
- **Gate events** (`on_event`) run on the gate's threads, the accepting one included: the callback only
  `try_send`s the two worth saying (a failing listener, no thread for a connection) to a bounded channel, and a
  `control-log` thread writes them, so a full stderr pipe never blocks the accept loop (nor the window's close,
  which waits for it). Every message of the app uses `say!`, so a closed stderr never panics.
- **Unknown options** are told by `control_auth::option_name`, in `mcp`, `run`, `commands` and the window's line, with
  exit code 2; a stray argument, a port, a token, `--params`, `--seconds`, `--hw` or a root that begins with `-` is
  refused without repeating it: it may be the control token.
- **Tests** never touch the real profile, variable or port 7979: `craft_mcp::control_auth::testing::TestTokenDir`
  (dev-dependency feature `testing`) for the server's token, the client's lookup, `mcp`'s decision
  (`TestTokenDir::reach_app`, with a free port as the default one) and the isolated child in
  `tests/agent_native.rs`, whose `binary()` is always isolated (the token's folders, and the settings, resume and
  log folders through `APPDATA`, `LOCALAPPDATA`, `XDG_CONFIG_HOME` and `XDG_DATA_HOME`); the gate's limits are short in tests. The window's
  own binary is never started with a file or an option it does not have: the parser is tested as a function. It is
  started with `--control` only on the two paths that end before the window (an invalid variable;
  a port the test holds, where the app stops before any token is set up and prints nothing of the variable),
  each under a deadline that kills it if it goes on. Before the channel, the window's path reads no settings,
  preferences or media (those come after it), so the isolated `binary()` is enough there. A channel that opens
  leads to the window, so the binary's open channel is left to the pass in a window.

`--automation-read-root DIR`/`--automation-write-root DIR`
(repeatable, `--flag=DIR`) confine the files the commands read and write; a kind without a
root grants none of that access and, with no flag at all, there is no confinement. With an app running, the
flags go to the app (`local-player-rs --control PORT --automation-read-root DIR …`). `--probe`, `--bench`,
`--help` and `--version` stay in the diagnostic CLI. All three paths have tests in `tests/agent_native.rs`. On
Windows the release binary is a GUI-subsystem binary: the control channel's messages on stderr have no console
(a token that cannot be set up is not shown in a window).

## Upstream and the `<root>/storytold` folder

Mentions of `storytold/*` in code, docs and attributions (NOTICE/ATTRIBUTION) are historical reference and
a license obligation — nothing is read from that folder in build, test or release.

Mismatches between the vendored craft-libs and what FilmCraft expects are resolved
**in the fork** (`libs/filmcraft`), never in `libs/craft-libs`.
