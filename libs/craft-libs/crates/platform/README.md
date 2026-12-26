# craft-platform

Small platform lifecycle services for Craft applications. Application state, settings, palettes,
document policy and native command routing remain in their current owners. Defaults add no
third-party dependencies. Enable only the services a host uses.

| Feature | Shared responsibility |
| --- | --- |
| default | Typed dialog outcomes; no backend or toolkit. |
| `dialogs` | Reserve waiting workers before eager UI-thread native picker creation; serial requests, failure delivery and completion wakeups. The backend factory belongs to the app. |
| `egui` | Combine with `dialogs` for the deferred-close guard or with `appearance` for native theme mapping. |
| `appearance` | Linux/BSD XDG desktop preference observation, owned cancellable subscriptions, bounded reads/helper capture, legacy compatibility and reconnect. |
| `eframe` | The window's graphics (`graphics`): backends that don't crash the app while loading, a second start, and a message when nothing opens. |
| `browser` | Wasm download link/object URL ownership, cleanup on setup failure or abandonment, and cleanup timer registration before clicking. |


## Native dialogs

`dialogs::wait_prepared(create, deliver)` reserves the worker first. Call it on the native UI thread.
`create` must call `pick_file`, `save_file`, or the equivalent backend method **before returning its
future**. Putting that call inside an async block delays native sheet creation until the worker
polls it. Worker reservation failure never opens the sheet. No live picker has a timeout.

`NativeDialogs<Request, Answer>` provides an optional serial queue. Pump it on the event-loop
thread before consuming answers and after code that can request a picker. Replies become visible
only after the pump releases transport ownership, so a continuation can enqueue the next picker.
Dropping a stale reply does not release the actual picker. A host-specific preflight is optional;
it runs off-thread and must be bounded. Unknown capability permits a picker. Proven absence may
request an application-owned fallback. Custom save-format sheets and portal choices remain intact.

`Outcome::Selected`, explicit `Cancelled`, `Failed` and `Indeterminate` have different evidence.
An rfd `None` is `Indeterminate`; it cannot prove user cancellation rather than backend failure.
Disconnected workers are failures. Apps own localization, document identity/revision checks, filters,
actual save receipts, chained continuations and the decision to close.

Retain the actual parent window through queued requests, preflight, the native picker AND any
unconsumed application continuation. `DeferredClose::update` cancels close during pending work and
returns a request to retry the application's normal close policy afterward. It never grants
permission to discard work. Run those guards before `craft_quit::on_close_request` in `App::logic`.

## Desktop appearance

`appearance::Watcher` caches the desktop preference and wakes only on changes. Subscription precedes
the first read. ReadOne/legacy Read, the standard namespace and GNOME fallback are handled together;
malformed values retain the last valid answer, and explicit no-preference clears it. Disconnection
retains the last valid value until a fresh answer. A later service owner triggers a reread; session
reconnection has bounded backoff. Dropping cancels asynchronous work and waits at most 100 ms
for acknowledgement, joining only an already-finished worker. A synchronously blocked OS call or caller wake callback can outlive
the watcher: that exceptional worker is detached and retains its resources until it returns,
possibly until process exit. Wake callbacks must be nonblocking. No per-helper reader threads
are created.

App-selected Light/Dark/System, custom palettes, window decorations and unknown-theme fallback remain
application policy. `set_active(false)` suppresses wake notifications while continuing to cache.
Four existing custom-palette service hooks retain their current signatures and receive change-only
notifications even in manual mode; they do not change the chosen palette. Never infer Auto from the
egui theme preference when an app implements Auto by explicitly applying a Light/Dark palette.

`sync_native_window_theme(ctx, observed)` forwards the cached Linux/BSD desktop answer to native
decorations when egui's window policy is System, falling back to the current toolkit answer.
Its output hook runs after egui's automatic
window synchronization, including child-window output. Concrete Light/Dark preferences retain
precedence, absence of both answers releases the native pin, and `sync_window_theme = false` opts out.
It does not change styles or theme preference. Hosts whose custom palette is manual but whose
native window follows System keep observation active for the native window. Native decoration
rendering still depends on the window manager and requires visible acceptance testing.

## The window's graphics

`graphics::Launch` opens the window, in the place of `eframe::run_native`:

```rust
let opengl = craft_platform::graphics::answer_opengl_probe();         // the first line of `main`
// … the rest of `main`
craft_platform::graphics::Launch::new(APP.name)                       // the name `run_native` had, unchanged
    .probe_opengl(opengl)                                            // try the OpenGL driver in a copy first
    .automated(control.is_some())                                     // driven by a program: no message box
    .record_in(config_dir.join("graphics.log"))                       // a PathBuf or an Option of one
    .failure_text(FailureText::default().translated(|s| tr(s).into())) // the message in the app's language
    .run_to_exit_code(options, Box::new(move |cc| Ok(Box::new(App::new(cc)))))
```

The name is the one the app already gives `eframe::run_native`, not its id for the desktop
(`with_app_id`): eframe finds the app's saved state by it when the window has no id, so a new one would
leave that state behind.

`run_to_exit_code` ends a `fn main() -> ExitCode`. `run` takes the same arguments and returns the
`eframe::Result`; a `main` that returns that makes Rust print the error once more under the message.

To move an app that calls `graphics::configure(&mut options)` and `eframe::run_native(name, options,
creator)`: delete the first, turn the second into `Launch::new(name).run_to_exit_code(options, creator)`,
make `main` return `ExitCode` (its early `Ok(())` become `ExitCode::SUCCESS`), drop the `mut` of
`options`, and add the lines above that the app has a use for. All of them are optional: an app that gives no
`probe_opengl` never starts a copy of itself.

- **Backends.** On Windows, a DirectX 12-only probe decides: DirectX 12 alone with a GPU that has the
  limits of eframe's device; DirectX 12 and OpenGL when only WARP (drawing on the CPU) has them; OpenGL
  alone when DirectX 12 has nothing that could draw, and on 32-bit builds. With both, the order is
  DirectX 12 on a GPU, OpenGL on a GPU, WARP, and an adapter short of the limits is never picked. Vulkan is never loaded unless asked for. Other platforms keep eframe's default.
- **`WGPU_BACKEND`** (`dx12`, `gl`, `vulkan`, or a list) still chooses, with no probe, no order and no
  second start. A value that names no backend counts as unset; a list keeps the names it got right.
- **Second start.** When the first start fails with a graphics error before the app is created, what is
  left is tried once: after DirectX 12 on a GPU, the computer's other GPU on DirectX 12, OpenGL on a GPU
  or else WARP; after OpenGL, DirectX 12; after both, WARP, unless it is what just failed. An app with an adapter selector of its own keeps it,
  and gets OpenGL alone after DirectX 12. The app's creator runs at most once, and a
  `window_builder` hook is kept (`NativeOptions::clone` drops it). Leave `run_and_return` on.
- **The OpenGL driver, tried in a copy of the app** (Windows, with `probe_opengl`). wgpu loads the
  driver while it creates the instance, and one that faults there (a Radeon older than GCN, a
  hypervisor's) ends the process before the window, with nothing said. So the first time a start is
  about to have OpenGL, the app starts a copy of itself that only loads the driver, lists its adapters
  and says so in one line on its stdout, a pipe. If the copy ends without that line, or has not written it
  after 10 seconds, OpenGL is left out: WARP draws, or the message says what became of the copy. If the copy
  can't be started, OpenGL stays, as without this. The app ends the copy as soon as it answers, and how it
  ends then means nothing: taking OpenGL down may fault with a driver that works (Intel's, now and then).
  - *When:* never with a DirectX 12 GPU that opens the window (nearly every computer), when
    `WGPU_BACKEND` chose, or in an app that brings an instance of its own; at most once per opening. *Cost,*
    where it runs: one more start of the program and one more load of the driver, 0.1 to 0.3 s on an Intel UHD
    630 (the longer one the first time).
  - *The first line of `main`* is `answer_opengl_probe()`, before `craft_update::self_update::finish` (the
    order between the two changes nothing, each has its own argument), the arguments, the single-instance
    lock and the move of a settings folder. In the copy it doesn't return. It returns an `OpenGlProbe`,
    which nothing else makes and without which `Launch` tries nothing: an app that never answers the
    request can't make it, so the copy is never a second window. What an app does before that line, the copy
    does too, with whatever effect it has: an app that reads its arguments first may refuse the copy's (no
    answer, so no OpenGL) or take it for a file to open. So each app
    keeps a test of its own, beside its `main`:

    ```rust
    #[test]
    fn main_answers_the_opengl_probe_first() {
        assert_eq!(craft_platform::graphics::main_answers_first(include_str!("main.rs")), Ok(()));
    }
    ```
  - The request is `--probe-opengl-driver`, alone on the command line. It needs no place in `--help`:
    whoever gives it gets a process that lists adapters, prints one line and ends, with no file read or
    written and nothing sent.
    The copy has `CRAFT_OPENGL_PROBE` in its environment, and a process that has it starts no copy.
- **When nothing opens**, the person is told: what was tried, the errors, and the way out. On stderr
  when it leads somewhere (a terminal, a file, a pipe), so a script gets the text and the exit code and
  never waits for a click; in a message box on Windows when it doesn't: the Explorer, the Start menu, the
  autostart, the restart after an update. `automated` keeps the box away from a program that drives the
  app and gives it no stderr. The null device counts as no stderr, since the restart after an update looks
  the same: a script that throws stderr away (`2>nul`, `Stdio::null()`, `DEVNULL`) needs the app to be
  `automated`, or it gets the box. The exit code is a failure either way. Any other error is printed to stderr by
  `run_to_exit_code`, and comes back from `run` as eframe gives it. The message names the app by its window title.
- **The record** is written over at each opening, line by line, so a driver that takes the process down
  leaves the step it died in: the DirectX 12 adapters (name, driver), the decision, what became of
  the copy that tried OpenGL and how long it took, each start, the
  adapter it passes over and its error, and the adapter that draws. Nothing is written without a path, and a failure to write never
  stops the app. An error of the app itself leaves only its kind. Its folder is made if missing, so an
  app that still moves a settings folder from an old name gives no path while the old folder waits.

The strings of `FailureText::default()` are the keys for the app's catalogs. `{app}` and `{backends}`
are filled in after the translation. An app that wants other words changes the fields of a default:
the struct may gain lines, so it can't be written out whole.

An app that brings a wgpu instance of its own (`WgpuSetup::Existing`) gets the message and the record,
with no choice of backends, no second start and no word about `WGPU_BACKEND`.

The requirement, for the README of each app: "Windows 10 version 1709 or later, 64-bit; without DirectX
12 and without OpenGL 3.3, the window is drawn by the CPU."

## Browser downloads

`PreparedDownload::{bytes,blob}` owns a detached anchor and URL until click or drop. Call `click`
with the application's positive URL lifetime; setup/attachment/timer failure releases resources
without clicking. A successful return means a click was issued, not that the browser saved a file.
Applications own names, MIME types, pacing, capture hooks and user activation. File System Access
and print iframe lifetimes remain separate. This service has no native filesystem semantics.

## Integration

Enable only the services a host uses. Applications retain palettes, settings, document identity,
close policy, filters, names, MIME types and native command routing. Existing craft-settings,
craft-atomic, craft-print, craft-docpath and craft-quit remain canonical. `craft-window` owns
decoration selection and window-button layout; appearance observation and native color hints here
do not choose a frame or draw an application header.
