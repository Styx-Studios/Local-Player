# craft-update

The in-app updater of the Local apps: the update check (github.com's `releases/latest` redirect and
the release's `SHA256SUMS.txt`), the startup prompt, the download checked against its SHA-256, and
the restart helper that installs once the app has closed. Source of truth: this folder in
`local-libs`; the apps carry mirrored copies (see the repository's README).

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

## The waiting strip

Once an update is scheduled it waits for the app to close. The prompt is then a small strip, not
modal and with no backdrop: as wide as its text (at most about 340 points), at the right edge and
48 points above the bottom, so it covers neither the app's bottom bar (status bar, tabs) nor the
dialogs the app shows in the middle (the "Unsaved Changes" its close asks). It offers CALL OFF and
the X; Esc calls it off only while CALL OFF has the focus, otherwise Esc stays the app's. A second
copy of the app sees the same waiting update and says so; calling it off there calls it off for
every window. It drops the strip once the update is gone (on Linux, a package that now holds the
release is then offered as a restart). An update said to wait while no window holds the window
lock waits for nothing (the app crashed or was killed): the next window calls it off at start.

## Calling the update off from the keyboard

The strip never takes the keyboard focus: the app keeps it. Tab reaches CALL OFF and the X (its
accessible name is "Call off the update"). An app can also offer it as a command or menu item that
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
