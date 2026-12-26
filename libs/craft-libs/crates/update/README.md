# craft-update

The in-app updater of the Local apps: the update check (github.com's `releases/latest` redirect and
the release's `SHA256SUMS.txt`), the startup prompt, the download checked against its SHA-256, and
the restart helper that installs once the app has closed. Source of truth: this folder in
`local-libs`; the apps carry mirrored copies (see the repository's README).

## In an app

Once per frame, `tick(ctx)` and then the card, whose answer the app acts on (`Action::Close`: close as
if the user had asked, so its own "save before closing?" still runs; `Action::OpenUrl`: open it):

- An app that can hold unsaved work calls `show_if(ctx, can_start)`, with `can_start` false while it
  does. `show(ctx)` is `show_if(ctx, true)`: with it the update is scheduled first, and a close the
  user then cancels leaves the helper waiting for an app that stays open.
- The offer and the result of a check are `egui::Modal`: the widgets behind them get no click and no
  focus, and the crate keeps the keyboard from the app too (see "The keyboard and the cards").
- An offer nobody asked for waits until the person pauses, and `tick` shows it then: `prompt_open()`
  is false while it waits, and `dismiss_offer()` drops it.
- When the user closes the app's window, both step aside (the offer as with LATER), so the app's "save
  before closing?" comes on a clear screen. It takes the app drawing the card in the pass that sees
  the close request. One that doesn't (it discards that pass, or skips `show` while its window is
  hidden or presenting) calls `dismiss_offer()` when it holds the close back.
- What the crate can't see is a command of the app's own that asks to save: quit (Ctrl+Q), or close
  a document (Ctrl+W), which makes no close request. Before opening an `egui::Window` over an offer,
  call `dismiss_offer()`: the window would stay under it. An `egui::Modal` of the app's goes on top by
  itself, and takes Esc. The result of a check is dismissed with `dismiss_status()`.
- In an app with several windows, closing one document's window dismisses the offer drawn in it for
  the rest of the session. The next start, or a requested check, offers it again.
- An app with a draft that the close the updater asks for would lose (an open form, say) counts it as
  unsaved work in `show_if`: with `show`, `Action::Close` comes in the frame after the download ends.
- Only questions and results are cards. An update that downloads and installs, or that waits for the
  app to close, is the strip in the corner (see "The strip"): the app stays usable, and the
  strip never covers a window in its middle. If the installation fails, the card comes back with the
  reason once the person pauses: a modal, which does cover a dialog the app has open until the user
  answers it.

## The keyboard and the cards

What the crate guarantees, with nothing for the app to call:

- While a card is the top modal of a window, no key press, text, paste, copy, cut or input method
  event of that window reaches the app, in `App::logic` or `App::ui`, whether it draws the card before
  or after its own content. Tab and the arrows walk the card; Enter, Space and Esc act on it alone, and
  the key that closed it stays with it until it goes up. Other windows keep their keyboard.
- A key that was already down when the card came up answers nothing on it.
- An offer nobody asked for (the check at start, `offer()`, an update that failed) waits for 2 seconds
  without a key, text, an open composition or a mouse button, in any window. A requested check answers
  at once, and so does `offer()` while the result dialog is up. If the card of a failed update is
  dropped before it shows, the next offer of a check says why it failed.

What is still the app's:

- Let go of a focus it takes back in every frame (`request_focus` on a canvas) while
  `ctx.memory(|m| m.top_modal_layer())` is some layer, or Tab can't walk the card.
- Count `top_modal_layer()` as an open dialog in its own guards, next to its own dialogs: the pass
  that first draws a card still had its keys, and other modals get no help from this crate.
- `key_down`, a key that goes up and a change of modifiers do pass, so nothing stays held behind the
  card: don't start anything on them while a card is up. An empty preedit passes too.
- What reads keys before egui's pass begins (`raw_input_hook`, a plugin's `input_hook` or a begin-pass
  callback) comes before the crate.
- Zoom and quit by the keyboard stop under a card too, egui's own included: they read the same input.
- The first pass after a card is gone still delivers no keys, since egui only then learns that the modal
  is gone. A test that closes a card and types runs one more step in between.
- A test that clicks or types and then calls `offer()` meets the pause: it offers first, or calls
  `offer_without_a_pause()`, which is there for apps' tests only.
- Put the focus back when the card closes, if that matters: the crate doesn't, because the widget may be
  gone by then.

## Restart arguments

The updated app is started with no arguments unless the app chose some with
`Updater::set_restart_args(args)`, on every platform and after a failed Windows update too. The crate
never reads the process's own arguments: only the app knows which still hold (a file to reopen, yes;
a one-off command, no).

- Give absolute paths. The new process may start in another folder.
- Don't put a secret there that wasn't on the original command line: other programs of the same user
  can read a process's command line. The helper's log records only how many arguments there were.
- Arguments that can't be passed on are an error before the download, never cut: more than about
  24,000 characters on Windows (its limit for the whole command line is 32,767) or 64 KiB elsewhere
  (Linux allows 128 KiB for one argument), or a first argument that is the helper's own
  `--finish-update`.

## Test mode

`CRAFT_UPDATE_TEST_DIR=<absolute path of a folder that exists>` is for running the real program in a
window test. Any other value (relative, not there, a file) counts as not set, and updates work as
usual, so create the folder first.

- **Off:** checking, offering, downloading and installing, at start, by the button and in the Windows
  helper (`--finish-update` refuses and starts nothing). On Linux an AppImage doesn't write its menu
  entry either.
- **Moved** to `<folder>/<the app's folder name>`: the waiting update, the downloads, the helper's log
  and the window lock, a portable copy's included. A test window and a real one don't see each other.
- **Said when asked:** Check for Updates answers `Status::Failed` with a sentence that names the
  variable. The start is quiet (`Status::Idle`, and a warning in the log): some apps open a window for
  a failed check, which would cover the test.

It works in a release build, unlike `CRAFT_UPDATE_DEV` and the pretend versions, because the window
test runs the published program. It can only turn updates off: it takes no address, version or file,
and whoever can set a user's environment can already stop the updates (a proxy that leads nowhere).
What it adds to that is a sentence that says so.

## For an app's tests

- An `Updater` built in a test must get its own folders: `Updater::new(..).with_paths(Paths::under(tempdir))`.
  Without them it uses the app's real folders: it takes the window lock (`<cache>/window.lock`)
  and reads and clears the error the last real update left.
- A test that only needs the prompt can also stand in for the network with `with_source(..)`; with a
  source and no paths, the updater touches no folders at all.

## The window lock

Every window of an app holds a shared lock on `<cache>/window.lock` while it lives (taken by its
`Updater` on the first frame). The restart helper tests it with an exclusive lock: while any window
holds it, nothing is installed under it and no second copy is started. A background agent or an MCP
server of the same program has no `Updater`, so it never counts.

## The strip

From the moment the user accepts an update the prompt is a small strip, not modal and with no
backdrop: as wide as its text (at most about 360 points), at the right edge and 48 points above the
bottom, so it covers neither the app's bottom bar (status bar, tabs) nor the dialogs the app shows in
the middle (the "Unsaved Changes" its close asks). While the update downloads and installs it shows
the progress indicator and CANCEL; once it is scheduled and waits for the app to close, CALL OFF. The
X does the same as the button. A second copy of the app sees the same waiting update and says so; calling it off there calls it off for
every window. It drops the strip once the update is gone (on Linux, a package that now holds the
release is then offered as a restart). An update said to wait while no window holds the window
lock waits for nothing (the app crashed or was killed): the next window calls it off at start.

## Calling the update off from the keyboard

The strip never takes the keyboard focus: the app keeps it. Tab reaches its button (CANCEL or CALL
OFF) and the X (its accessible name is "Cancel the update" or "Call off the update"), and Enter or
Space presses them. Esc never ends an update: it answers only the modal cards (LATER on the offer,
close on a result), and only while the card is the topmost modal. An app can also offer it as a command or menu item that
calls `Updater::call_off()`, which does what CALL OFF does and returns false when no update waits.

## Logs

- Each app's logger must let `craft_update=info` through in its default filter, or the updater's
  lines (the version found, the download and its checksum, scheduled, called off) never reach the
  app's log. Local Sound, for example: `"warn,localsound*=info,craft_update=info"` in
  `apps/localsound/src/logging.rs`. This is set app by app, with the mirror.
- `<data>/logs/self-update.log` is the restart helper's own log, outside the app's logger:
  - Windows: the helper (`--finish-update`) installs the update once the app has closed, and writes
    every step there (installed, not installed and why, called off, started again), keeping the
    last 200 lines.
  - Linux and macOS: the update is installed while the app runs, so its lines are in the app's log.
    The helper there is a small shell script that only starts the app again; it writes one line to
    `self-update.log`, and only when the program it should start isn't there. Nothing else from it
    is logged.

## Linux packages

A deb, rpm or pacman copy can find its release already on the system (another window updated it,
or the system's own upgrade did), when that package owns the running program (`dpkg -S`,
`rpm -qf`, `pacman -Qo`). The card then offers RESTART TO USE <version>, and the update
downloads nothing: it only starts the app again. A program replaced on disk while it runs is named
`<path> (deleted)` by Linux; the updater starts the program at `<path>`.
