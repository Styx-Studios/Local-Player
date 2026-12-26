//! The update flow of an egui app in one place: a check at start or on request, the startup prompt,
//! and the self-update worker. An app creates one [`Updater`], calls [`Updater::tick`] and
//! [`Updater::show`] each frame, and acts on the [`Action`] it returns, so every app gets the same
//! handling of failures, dropped workers, repaints and quitting.

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::Duration;

use crate::card_keys;
use crate::dialog::{StartupPrompt, StartupPromptResponse, window_closing};
use crate::protocol::CANCELLED;
use crate::release::Release;
use crate::{App, Http, Paths, Platform, Stop, check_for_update, self_update};

/// Asks for the newest release (blocking; it runs on its own thread). Tests stand in for the network
/// with one; without it the check asks GitHub.
pub type CheckSource = Arc<dyn Fn() -> Result<Option<Release>, String> + Send + Sync>;

/// What a requested check came to, for a window that answers Help ▸ Check for Updates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// Nothing to report.
    Idle,
    /// A requested check is running.
    Checking,
    /// A requested check found nothing newer.
    UpToDate,
    /// A requested check failed.
    Failed(String),
}

/// What the app should do after [`Updater::show`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    None,
    /// Open this page in the browser.
    OpenUrl(String),
    /// Close the app through its normal close path (which asks about unsaved work): the update is
    /// installed and a helper restarts the app once it has exited.
    Close,
}

type Checked = Result<Option<Release>, String>;

/// A card nobody asked for, until the person pauses.
struct Postponed {
    prompt: StartupPrompt,
    /// It is a check's offer, not an update that failed or a release of the app's own finding.
    from_check: bool,
}

pub struct Updater {
    app: &'static App,
    version: String,
    source: Option<CheckSource>,
    status: Status,
    /// The check running (or queued behind it) was asked for by the user.
    requested: bool,
    started: bool,
    /// The check's answer, and whether the system already holds the release it offers.
    check: Option<Receiver<(Checked, bool)>>,
    install: Option<(Receiver<Result<(), String>>, Release)>,
    /// Stops the running installation: closing the card (its X, CANCEL or Esc) cancels the
    /// download, or the restart it would schedule, instead of only hiding it.
    stop: Arc<Stop>,
    prompt: Option<StartupPrompt>,
    /// Never at the same time as `prompt`.
    postponed: Option<Postponed>,
    /// The context of the last frame: [`Updater::offer`] asks it whether the person is typing.
    ctx: Option<egui::Context>,
    restart: bool,
    /// An update is installed and waits for the app to exit; nothing starts a second one.
    installed: bool,
    /// Where the restart helper leaves a failed update's error; `None`: the app's own folders.
    paths: Option<Paths>,
    /// The error the last update left (read at start), until the prompt shows it.
    failure: Option<String>,
    /// When the pending update ([`self_update::pending_until`]) was last looked at.
    pending_checked: Option<std::time::Instant>,
    /// The window lock ([`self_update::hold_window_lock`]), held while this window lives: the
    /// restart helper tells an open window from a background process of the same program by it.
    window_lock: Option<std::fs::File>,
    lock_tried: bool,
    /// The waiting update's time, as last read: when its file goes, whether its time was up.
    pending_deadline: Option<i64>,
    /// The waiting update was scheduled by another window of the app: this one only shows it.
    observing: bool,
    /// See [`Updater::set_restart_args`].
    restart_args: Vec<OsString>,
}

/// What the card says while an installed update waits for the app to close. On Windows nothing is
/// installed yet: the helper runs the installer once the app has closed.
fn waiting_text(app: &str) -> String {
    if cfg!(windows) {
        format!("The update will be installed when you close {app}; it reopens by itself. Call it off to keep this version.")
    } else {
        format!("The update is installed. Close {app} to finish; it restarts by itself.")
    }
}

/// A recorded error as the card shows it: its first line, cut to about 300 characters (the full
/// text is in the log).
fn card_line(error: &str) -> String {
    let line = error.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
    sentence(&crate::release::truncate(line, 300))
}

/// An error as the card shows it: a sentence, its first letter a capital.
fn sentence(error: &str) -> String {
    let mut chars = error.chars();
    chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

impl Updater {
    pub fn new(app: &'static App, version: impl Into<String>) -> Self {
        let version = version.into();
        let version = self_update::current_version(app, &version).map_or(version, |v| v.to_string());
        // Desktop integration (Linux): an app launched from outside a package
        // manager (AppImage anywhere, bare binary) registers its menu entry.
        // No-op on other platforms; opt out with CRAFT_NO_DESKTOP_INTEGRATION=1.
        #[cfg(target_os = "linux")]
        crate::desktop_register::ensure_registered(app, &version);
        Self {
            app,
            version,
            source: None,
            status: Status::Idle,
            requested: false,
            started: false,
            check: None,
            install: None,
            stop: Arc::default(),
            prompt: None,
            postponed: None,
            ctx: None,
            restart: false,
            installed: false,
            paths: None,
            failure: None,
            pending_checked: None,
            window_lock: None,
            lock_tried: false,
            pending_deadline: None,
            observing: false,
            restart_args: Vec::new(),
        }
    }

    /// The arguments the app is started again with after an update (none unless set). The updater
    /// never reads the process's own: the app decides which of them still hold, and may set them
    /// again whenever that changes. They count from the moment the user accepts an update.
    ///
    /// Give absolute paths: the new process may start in another folder. Don't put a secret here
    /// that wasn't on the original command line: any program of this user can read a command line.
    pub fn set_restart_args(&mut self, args: Vec<OsString>) {
        self.restart_args = args;
    }

    /// Reads a failed update's error from `paths` instead of the app's own folders (tests).
    pub fn with_paths(mut self, paths: Paths) -> Self {
        self.paths = Some(paths);
        self
    }

    /// Why the last update didn't finish, when it didn't: read once, by the check at start. The
    /// startup prompt shows it when it offers the update again; an app may show it otherwise.
    pub fn last_failure(&self) -> Option<&str> {
        self.failure.as_deref()
    }

    /// The app's folders for the helper's files; a test without its own never touches the real ones.
    fn own_paths(&self) -> Option<Paths> {
        match &self.paths {
            Some(paths) => Some(paths.clone()),
            None if self.source.is_none() => Paths::for_app(self.app).ok(),
            None => None,
        }
    }

    /// The error the restart helper left, taken so it's told once.
    fn take_failure(&self) -> Option<String> {
        let paths = self.own_paths()?;
        let failure = self_update::take_failure(&paths)?;
        log::warn!("{}: the last update didn't finish: {failure}", self.app.name);
        Some(failure)
    }

    /// Replaces the network with `source` (tests).
    pub fn with_source(mut self, source: CheckSource) -> Self {
        self.source = Some(source);
        self
    }

    /// Does nothing: the upstream launcher's version-choice file is no longer read, so no file
    /// or variable can keep an app from checking. Kept so callers written for it still compile.
    pub fn with_pins_path(self, _path: impl Into<PathBuf>) -> Self {
        self
    }

    /// The check at start, once. Later calls do nothing. Nobody asked for the offer it may come to, so
    /// the card waits until the person pauses: no key, text, input method or mouse button in the last
    /// 2 seconds, in any window. [`Self::tick`] shows it then, and wakes the interface for it.
    pub fn check_at_start(&mut self, ctx: &egui::Context) {
        self.remember(ctx);
        if !std::mem::replace(&mut self.started, true) {
            // First: an orphaned waiting update is called off before the rest reads it.
            self.hold_window_lock();
            self.failure = self.take_failure();
            if let Some(paths) = self.own_paths() {
                self_update::clean_helper(&paths);
            }
            self.begin(ctx, false);
        }
    }

    /// Help ▸ Check for Updates: a check whose outcome [`Self::status`] reports. A check already
    /// running becomes a requested one; nothing starts while an update installs. A release it finds
    /// is offered at once.
    pub fn check_now(&mut self, ctx: &egui::Context) {
        self.remember(ctx);
        self.started = true;
        self.begin(ctx, true);
    }

    /// Opens the startup prompt for a release the app found itself. Not in test mode
    /// ([`crate::test_mode`]).
    ///
    /// At once when the person is idle, when a [`crate::CheckResultDialog`] is up (they asked, and
    /// wait for this) or when it replaces an offer that is showing. Otherwise it waits for a pause
    /// like the offer of [`Self::check_at_start`], and [`Self::prompt_open`] is false until then.
    pub fn offer(&mut self, release: Release) {
        if self.prompt.is_some() || self.ctx.as_ref().is_some_and(card_keys::card_up) {
            self.offer_without_a_pause(release);
        } else if self.can_offer() {
            self.show_in_a_pause(StartupPrompt::new(self.app, release, self.version.clone()), false);
        }
    }

    /// [`Self::offer`] that never waits. For an app's own tests only: a test that clicked or typed a
    /// moment ago wants the card on the screen now. An app that ships calls [`Self::offer`].
    #[doc(hidden)]
    pub fn offer_without_a_pause(&mut self, release: Release) {
        if self.can_offer() {
            self.drop_postponed();
            self.prompt = Some(StartupPrompt::new(self.app, release, self.version.clone()));
        }
    }

    fn can_offer(&self) -> bool {
        self.install.is_none() && !self.installed && crate::test_mode::dir().is_none()
    }

    /// Called with each context the app gives: the cards' keyboard and the pauses are read from it.
    fn remember(&mut self, ctx: &egui::Context) {
        card_keys::install(ctx);
        self.ctx = Some(ctx.clone());
    }

    /// Shows a card nobody asked for: now if the person is idle, otherwise once they pause.
    fn show_in_a_pause(&mut self, prompt: StartupPrompt, from_check: bool) {
        self.drop_postponed();
        self.postponed = Some(Postponed { prompt, from_check });
        self.show_postponed();
    }

    /// Forgets the card that waits for a pause; false when there is none. Why an update failed, which
    /// nobody has read yet, stays for the next offer.
    fn drop_postponed(&mut self) -> bool {
        let Some(Postponed { prompt, from_check }) = self.postponed.take() else { return false };
        if !from_check && prompt.status_message.is_some() {
            self.failure = prompt.status_message;
        }
        true
    }

    /// Shows the card that waits for a pause, if this is one; if not, wakes the interface for the next.
    fn show_postponed(&mut self) {
        if self.postponed.is_none() {
            return;
        }
        if let Some(ctx) = &self.ctx
            && let Some(wait) = card_keys::wait_for_pause(ctx)
        {
            ctx.request_repaint_after(wait);
            return;
        }
        if let Some(Postponed { prompt, from_check }) = self.postponed.take() {
            if from_check {
                self.open_offer(prompt);
            } else {
                self.prompt = Some(prompt);
            }
        }
    }

    /// Shows a check's offer; or, when another copy of the app scheduled the update (perhaps while
    /// the offer waited), the strip that says so: it installs once that copy closes.
    fn open_offer(&mut self, mut prompt: StartupPrompt) {
        if self.waiting_elsewhere() {
            prompt.status_message =
                Some(format!("An update is waiting for {0} to close. Calling it off here calls it off for every {0} window.", self.app.name));
            prompt.waiting = true;
            prompt.restart_only = false;
            self.installed = true;
            self.observing = true;
        } else {
            // Offered again because the last try failed: say why, once.
            prompt.status_message = self.failure.take().map(|e| format!("The last update didn't finish: {}", card_line(&e)));
        }
        self.prompt = Some(prompt);
    }

    pub fn status(&self) -> &Status {
        &self.status
    }

    /// Dismisses the outcome of a requested check. One still running carries on, and reports
    /// like the check at start (a prompt if there is a release, otherwise nothing).
    pub fn dismiss_status(&mut self) {
        self.requested = false;
        self.status = Status::Idle;
    }

    /// Dismisses an update that is offered, as its LATER does: nothing is recorded, and the next
    /// start or requested check offers it again. The same goes for an offer that still waits for the
    /// person to pause, which would otherwise come up over what the app is about to ask. An update that
    /// installs or waits for the app to close is left alone, so it can be called at any time. An app
    /// calls it:
    ///
    /// - before it opens an [`egui::Window`] of its own, which the offer would cover (a quit or
    ///   close-document command that asks to save first);
    /// - when it holds back a close in a pass where it draws no card, or that it discards: the card
    ///   steps aside by itself only in the pass that sees the request.
    ///
    /// The result of a requested check is another card: [`Self::dismiss_status`] ends that one.
    /// The answer, whether an offer was there, is only information.
    pub fn dismiss_offer(&mut self) -> bool {
        let offered = self.install.is_none() && self.prompt.as_ref().is_some_and(|prompt| !prompt.waiting);
        if offered {
            self.prompt = None;
        }
        self.drop_postponed() || offered
    }

    /// Whether the startup prompt is showing: the card or the strip. False while an offer waits for
    /// the person to pause, when there is nothing on the screen yet.
    pub fn prompt_open(&self) -> bool {
        self.prompt.is_some()
    }

    fn begin(&mut self, ctx: &egui::Context, requested: bool) {
        // Said only to who asks: the check at start keeps this to the log, as its other failures,
        // so that no app opens a window over the test (`test_mode::dir` logs it).
        if let Err(off) = crate::test_mode::refuse() {
            if requested {
                self.status = Status::Failed(sentence(&off));
            }
            return;
        }
        if self.install.is_some() || self.installed {
            return;
        }
        if requested {
            self.requested = true;
            self.status = Status::Checking;
            // Its answer takes the place of an offer nobody has seen.
            self.drop_postponed();
        }
        if self.check.is_some() {
            return;
        }
        let (tx, rx) = channel();
        let (source, app, version, ctx) = (self.source.clone(), self.app, self.version.clone(), ctx.clone());
        let real = source.is_none();
        let spawned = std::thread::Builder::new().name("update-check".into()).spawn(move || {
            let ask = || match source {
                Some(ask) => ask(),
                None => Http::new(&format!("{}/Update", app.name)).and_then(|http| check_for_update(app, &http, &version)),
            };
            let answer =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(ask)).unwrap_or_else(|_| Err("the update check failed unexpectedly".into()));
            // Asked here, off the UI thread: the package manager answers it.
            let held = real && matches!(&answer, Ok(Some(release)) if self_update::held_by_system(app, release));
            let _ = tx.send((answer, held));
            ctx.request_repaint();
        });
        match spawned {
            Ok(_) => self.check = Some(rx),
            Err(e) => self.finish_check(Err(format!("couldn't start the update check ({e})")), false),
        }
    }

    /// `held`: the system already holds the release offered (Linux packages), which then only
    /// needs a restart.
    fn finish_check(&mut self, answer: Checked, held: bool) {
        let requested = std::mem::take(&mut self.requested);
        match answer {
            Ok(Some(release)) => {
                self.status = Status::Idle;
                log::info!("{}: {} is available (running {})", self.app.name, release.version_label(), self.version);
                if self.prompt.is_none() && self.install.is_none() && !self.installed {
                    let mut prompt = StartupPrompt::new(self.app, release, self.version.clone());
                    prompt.restart_only = held;
                    // The strip of an update scheduled elsewhere interrupts nobody.
                    if requested || self.waiting_elsewhere() {
                        self.drop_postponed();
                        self.open_offer(prompt);
                    } else {
                        self.show_in_a_pause(prompt, true);
                    }
                }
            }
            Ok(None) => self.status = if requested { Status::UpToDate } else { Status::Idle },
            Err(e) => {
                log::warn!("{} update check failed: {e}", self.app.name);
                self.status = if requested { Status::Failed(e) } else { Status::Idle };
            }
        }
    }

    /// Picks up a finished check or installation, and shows the offer that waited for the person to
    /// pause. Call once per frame, before [`Self::show`]. It keeps the UI awake while a check or an
    /// installation is running, and wakes it when the pause comes.
    pub fn tick(&mut self, ctx: &egui::Context) {
        self.remember(ctx);
        self.hold_window_lock();
        self.watch_pending(ctx);
        if let Some(rx) = &self.check {
            match rx.try_recv() {
                Ok((answer, held)) => {
                    self.check = None;
                    self.finish_check(answer, held);
                }
                Err(TryRecvError::Empty) => ctx.request_repaint_after(Duration::from_millis(100)),
                Err(TryRecvError::Disconnected) => {
                    self.check = None;
                    self.finish_check(Err("the update check stopped unexpectedly".into()), false);
                }
            }
        }
        if let Some((rx, _)) = &self.install {
            let outcome = match rx.try_recv() {
                Ok(outcome) => Some(outcome),
                Err(TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(100));
                    None
                }
                Err(TryRecvError::Disconnected) => Some(Err("the update stopped unexpectedly".into())),
            };
            if let Some(outcome) = outcome {
                let release = self.install.take().map(|(_, release)| release);
                match outcome {
                    // The user closed the card: the update stops there, with nothing to report.
                    Err(e) if e == CANCELLED => log::info!("{} update cancelled", self.app.name),
                    Ok(()) => {
                        log::info!("{}: the update is scheduled; it finishes when the app closes", self.app.name);
                        self.installed = true;
                        self.restart = true;
                        if let Some(prompt) = &mut self.prompt {
                            prompt.is_installing = false;
                            prompt.status_message = Some(waiting_text(self.app.name));
                            prompt.waiting = true;
                        }
                    }
                    Err(e) => {
                        log::warn!("{} self-update failed: {e}", self.app.name);
                        // The prompt may have been dismissed meanwhile: bring it back with the reason.
                        let prompt = self.prompt.take().or_else(|| release.map(|r| StartupPrompt::new(self.app, r, self.version.clone())));
                        if let Some(mut prompt) = prompt {
                            prompt.is_installing = false;
                            // A copy it cannot tell apart can only be updated by its own installer:
                            // the prompt keeps the reason and stops offering the restart.
                            prompt.download_only |= crate::msi_copy::is_ambiguity(&e);
                            prompt.status_message = Some(sentence(&e));
                            // The strip becomes a card again, in the middle of what the person does.
                            self.show_in_a_pause(prompt, false);
                        }
                    }
                }
            }
        }
        self.show_postponed();
    }

    /// Draws the startup prompt and starts what it asks for. For an app that never holds unsaved
    /// work; any other calls [`Self::show_if`].
    ///
    /// The offer is an [`egui::Modal`]: an [`egui::Window`] the app opens while it is up stays under
    /// it, so the app calls [`Self::dismiss_offer`] first. Not when the user closes the app's window:
    /// the offer steps aside by itself. An update that installs, or waits for the app to close, is a
    /// strip in the corner, not modal.
    pub fn show(&mut self, ctx: &egui::Context) -> Action {
        self.show_if(ctx, true)
    }

    /// Like [`Self::show`], but an installation only starts when `can_start` is true. An app passes
    /// `false` while it holds unsaved work: the restart helper is scheduled before the app closes,
    /// and a close that the user then cancels would leave it waiting for an exit that never comes.
    pub fn show_if(&mut self, ctx: &egui::Context, can_start: bool) -> Action {
        // An offer that still waits steps aside too, or it would come up over "save before closing?".
        if window_closing(ctx) {
            self.drop_postponed();
        }
        // The close waits for the app to hold no unsaved work: the user may have edited while the
        // update installed, and a close they cancel is asked again once the work is saved.
        if self.restart && can_start {
            self.restart = false;
            return Action::Close;
        }
        let Some(prompt) = &mut self.prompt else { return Action::None };
        match prompt.show(ctx) {
            StartupPromptResponse::Pending => Action::None,
            StartupPromptResponse::UpdateAndRestart => {
                self.request_install(ctx, can_start);
                Action::None
            }
            StartupPromptResponse::Download => {
                let url = prompt.release.html_url.clone();
                self.prompt = None;
                Action::OpenUrl(url)
            }
            StartupPromptResponse::Later => {
                // Closing the card while an update runs cancels it: the download stops and no
                // restart is scheduled (see `cancel_unless_scheduled`). One already scheduled
                // carries on and reports through `tick`.
                if self.install.is_some() {
                    self.stop.cancel();
                }
                self.prompt = None;
                self.call_off_waiting();
                Action::None
            }
        }
    }

    /// Whether an update scheduled by another copy of the app waits for it to close.
    fn waiting_elsewhere(&self) -> bool {
        self.own_paths().is_some_and(|paths| self_update::pending_until(&paths).is_some())
    }

    /// Takes the window lock once, on the first frame.
    fn hold_window_lock(&mut self) {
        if std::mem::replace(&mut self.lock_tried, true) {
            return;
        }
        if let Some(paths) = self.own_paths() {
            // An update waiting while no window holds the lock waits for nothing (its app crashed
            // or was killed, or its helper is gone): it's called off before this window counts.
            if self_update::pending_until(&paths).is_some() && self_update::window_open(&paths) == Some(false) {
                log::info!("{}: a waiting update with no window open was called off", self.app.name);
                self_update::cancel_pending(&paths);
            }
            self.window_lock = self_update::hold_window_lock(&paths);
        }
    }

    /// Calls off the update that waits for the app to close, as the strip's CALL OFF does: for an
    /// app's own command or menu item (the keyboard's way to it). False when none waits.
    pub fn call_off(&mut self) -> bool {
        // Elsewhere a called-off update stays installed: what's left to call off is the waiting file.
        let waits = match self.own_paths() {
            Some(paths) => self_update::pending_until(&paths).is_some(),
            None => self.restart || self.observing,
        };
        if !self.installed || self.install.is_some() || !waits {
            return false;
        }
        self.prompt = None;
        self.call_off_waiting();
        true
    }

    /// Closing the card while an installed update waits for the app to close calls it off: the
    /// helper starts nothing. On Windows the update wasn't installed yet, so it can be tried again.
    fn call_off_waiting(&mut self) {
        if !self.installed {
            return;
        }
        if let Some(paths) = self.own_paths() {
            self_update::cancel_pending(&paths);
        }
        log::info!("{}: the waiting update was called off", self.app.name);
        self.restart = false;
        // Elsewhere the update is already in place: only the restart is called off.
        if cfg!(windows) {
            self.installed = false;
        }
    }

    /// While an installed update waits for the app to close: once it's gone (called off, or its
    /// time is up without the app closing), a Windows update can be tried again.
    fn watch_pending(&mut self, ctx: &egui::Context) {
        // Elsewhere an update this window installed is in place: only another window's is watched.
        if !self.installed || !(cfg!(windows) || self.observing) {
            return;
        }
        ctx.request_repaint_after(Duration::from_secs(1));
        if self.pending_checked.is_some_and(|at| at.elapsed() < Duration::from_secs(1)) {
            return;
        }
        self.pending_checked = Some(std::time::Instant::now());
        let Some(paths) = self.own_paths() else { return };
        let deadline = self_update::pending_deadline(&paths).or(self.pending_deadline);
        self.pending_deadline = self_update::pending_deadline(&paths);
        if self_update::pending_until(&paths).is_some() {
            return;
        }
        self.installed = false;
        self.restart = false;
        self.pending_deadline = None;
        let observed = std::mem::take(&mut self.observing);
        let timed_out = deadline.is_some_and(|d| d <= crate::now());
        // Why it went: its time was up, or the helper recorded why, or nothing to say (it was
        // installed, or called off).
        let reason = if timed_out {
            // The app decides: past its time, the helper is told to stop (within a second).
            self_update::cancel_pending(&paths);
            Some(format!("The update didn't run: {} wasn't closed in time. You can try again.", self.app.name))
        } else {
            self.take_failure().map(|e| card_line(&e))
        };
        log::info!("{}: the waiting update is gone ({})", self.app.name, reason.as_deref().unwrap_or("installed or called off"));
        match reason {
            Some(reason) => {
                if let Some(mut prompt) = self.prompt.take() {
                    prompt.status_message = Some(reason);
                    prompt.waiting = false;
                    self.show_in_a_pause(prompt, false);
                }
            }
            None => {
                self.prompt = None;
                // Another window's update went ahead: a Linux package may hold it now, which a
                // new check offers as a restart. (On Windows it would only install with this
                // window closed: it was called off.)
                if observed && !cfg!(windows) {
                    self.begin(ctx, false);
                }
            }
        }
    }

    fn request_install(&mut self, ctx: &egui::Context, can_start: bool) {
        if can_start {
            self.start_install(ctx);
        } else if let Some(prompt) = &mut self.prompt {
            prompt.status_message = Some("Save or close your open work first; the update restarts the app.".into());
        }
    }

    fn start_install(&mut self, ctx: &egui::Context) {
        self.start_install_of(ctx, self_update::current);
    }

    /// [`Self::start_install`] for the copy of the app that `current` finds.
    fn start_install_of(&mut self, ctx: &egui::Context, current: impl FnOnce(&App) -> Option<self_update::Install>) {
        // Each update gets its own stop: a cancelled one must not cancel the next.
        if self.install.is_none() {
            self.stop = Arc::default();
        }
        let Some(prompt) = &mut self.prompt else { return };
        if self.installed {
            prompt.status_message = Some(waiting_text(self.app.name));
            return;
        }
        let Some(installed) = current(self.app) else {
            prompt.status_message = Some("Cannot auto-update this installation type. Please download manually.".into());
            prompt.is_installing = false;
            prompt.download_only = true;
            return;
        };
        prompt.is_installing = true;
        prompt.status_message = None;
        let (tx, rx) = channel();
        let (app, version, ctx, release) = (self.app, self.version.clone(), ctx.clone(), prompt.release.clone());
        let (worker_release, stop, restart_args) = (release.clone(), Arc::clone(&self.stop), self.restart_args.clone());
        let spawned = std::thread::Builder::new().name("self-update".into()).spawn(move || {
            let run = || install(app, &installed, worker_release, &version, &stop, &restart_args);
            let outcome =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)).unwrap_or_else(|_| Err("the update failed unexpectedly".into()));
            let _ = tx.send(outcome);
            ctx.request_repaint();
        });
        match spawned {
            Ok(_) => self.install = Some((rx, release)),
            Err(e) => {
                prompt.is_installing = false;
                prompt.status_message = Some(format!("couldn't start the update ({e})"));
            }
        }
    }
}

fn install(
    app: &'static App,
    installed: &self_update::Install,
    mut release: Release,
    version: &str,
    stop: &Stop,
    restart_args: &[OsString],
) -> Result<(), String> {
    crate::test_mode::refuse()?;
    stop.check()?;
    let http = Http::new(&format!("{}/Update", app.name)).map_err(|e| format!("could not initialize HTTP: {e}"))?;
    if release.assets.is_empty()
        && let Some(full) = check_for_update(app, &http, version).map_err(|e| format!("could not fetch release assets: {e}"))?
    {
        release = full;
    }
    let paths = Paths::for_app(app).map_err(|e| format!("could not find paths: {e}"))?;
    let platform = Platform::current().ok_or("unsupported platform for self update")?;
    let last = || cancel_unless_scheduled(stop);
    self_update::update(app, installed, &release, platform, &http, &paths, stop, &mut |_| {}, &last, Some(version), restart_args)
}

/// The last moment the user can still call the update off: after the download, before the
/// restart is scheduled. A cancelled update stops here; one scheduled already can't be undone.
fn cancel_unless_scheduled(stop: &Stop) -> Result<(), String> {
    stop.check()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::suite::PHOTOCRAFT;

    /// An updater that never reads the real version-choice file.
    fn updater(answer: Checked) -> Updater {
        Updater::new(&PHOTOCRAFT, "0.1.0").with_source(Arc::new(move || answer.clone())).with_pins_path(no_pins())
    }

    pub(super) fn no_pins() -> PathBuf {
        std::env::temp_dir().join("craft-update-tests-no-such-dir").join("versions.json")
    }

    /// Ticks until the running check has reported.
    pub(super) fn settle(updater: &mut Updater, ctx: &egui::Context) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while updater.check.is_some() && std::time::Instant::now() < deadline {
            updater.tick(ctx);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    pub(super) fn newer() -> Release {
        Release { tag: "v9.0.0".into(), version: crate::version::parse("9.0.0"), ..Release::default() }
    }

    // Child processes isolate environment overrides from parallel tests without unsafe set_var.
    #[cfg(debug_assertions)] // a release build ignores the pretend variables
    #[test]
    fn pretend_versions_trigger_startup_prompts_for_every_app() {
        const CHILD: &str = "CRAFT_UPDATE_PRETEND_TEST_APP";
        if let Ok(id) = std::env::var(CHILD) {
            let app = crate::suite::by_id(&id).unwrap();
            let mut u = Updater::new(app, "99.0.0").with_pins_path(no_pins());
            assert_eq!(u.version, "0.0.1", "{} ignored its pretend version", app.id);
            let version = u.version.clone();
            u = u.with_source(Arc::new(move || {
                let release =
                    Release { tag: "v1.0.0".into(), version: crate::version::parse("v1.0.0"), name: "Test release".into(), ..Release::default() };
                Ok(crate::check::offered(release, &version))
            }));
            let ctx = egui::Context::default();
            u.check_at_start(&ctx);
            settle(&mut u, &ctx);
            assert!(u.prompt_open(), "{} did not offer the newer release", app.id);
            // The explicit test override also applies to the pre-existing installation guard.
            // No assets means the installer stops before any network request or file replacement.
            let dir = tempfile::tempdir().unwrap();
            let error = self_update::update(
                app,
                &self_update::Install::AppImage(dir.path().join("test.AppImage")),
                &newer(),
                Platform { os: crate::Os::Linux, arch: crate::Arch::X64 },
                &Http::new(crate::TEST_AGENT).unwrap(),
                &Paths::under(dir.path()),
                &Stop::default(),
                &mut |_| {},
                &|| Ok(()),
                Some("99.0.0"),
                &[],
            )
            .unwrap_err();
            assert!(error.contains("has no"), "{}: {error}", app.id);
            return;
        }
        for app in &crate::suite::SUITE {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "updater::tests::pretend_versions_trigger_startup_prompts_for_every_app", "--nocapture"])
                .env(CHILD, app.id)
                .env(format!("{}_PRETEND_VERSION", app.id.replace('-', "_").to_uppercase()), "0.0.1")
                .env_remove(self_update::PRETEND_VAR)
                .status()
                .unwrap();
            assert!(status.success(), "{} pretend-version regression failed", app.id);
        }
    }

    /// The restart helper couldn't install (the app stayed open, or the installer failed): the
    /// next start offers the update again and says why the last one didn't finish, once.
    #[test]
    fn the_next_start_says_why_the_last_update_did_not_finish() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());
        self_update::record_failure(&paths, "Local Writer was still running after 30 minutes, so the update wasn't installed");
        let ctx = egui::Context::default();
        let mut u = updater(Ok(Some(newer()))).with_paths(paths.clone());
        u.check_at_start(&ctx);
        settle(&mut u, &ctx);
        let message = u.prompt.as_ref().and_then(|p| p.status_message.clone()).unwrap_or_default();
        assert!(message.starts_with("The last update didn't finish: "), "{message:?}");
        assert!(message.contains("still running after 30 minutes"), "{message:?}");

        let mut again = updater(Ok(Some(newer()))).with_paths(paths);
        again.check_at_start(&ctx);
        settle(&mut again, &ctx);
        assert_eq!(again.prompt.as_ref().and_then(|p| p.status_message.clone()), None, "told once");
    }

    /// A long or many-line error doesn't flood the card: one line, about 300 characters.
    #[test]
    fn the_card_shows_one_short_line_of_the_last_failure() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());
        let long = format!("the Windows Installer stopped with error 1603. {}\nIts log is at C:\\x.log", "x".repeat(900));
        self_update::record_failure(&paths, &long);
        let ctx = egui::Context::default();
        let mut u = updater(Ok(Some(newer()))).with_paths(paths);
        u.check_at_start(&ctx);
        settle(&mut u, &ctx);
        let message = u.prompt.as_ref().and_then(|p| p.status_message.clone()).unwrap_or_default();
        assert!(message.contains("error 1603"), "{message:?}");
        assert!(!message.contains('\n') && message.chars().count() <= 340, "{} chars: {message:?}", message.chars().count());
    }

    /// The system package already holds the offered version: the card offers only the restart.
    #[test]
    fn a_release_the_system_holds_is_offered_as_a_restart() {
        let mut u = updater(Ok(None));
        u.finish_check(Ok(Some(newer())), true);
        assert!(u.prompt.as_ref().is_some_and(|p| p.restart_only), "not offered as a restart");
        let mut u = updater(Ok(None));
        u.finish_check(Ok(Some(newer())), false);
        assert!(u.prompt.as_ref().is_some_and(|p| !p.restart_only), "a download offered as a restart");
    }

    #[test]
    fn errors_on_the_card_read_as_sentences() {
        assert_eq!(sentence("the downloaded package changed after it was verified"), "The downloaded package changed after it was verified");
        assert_eq!(sentence("Local Sound was opened again"), "Local Sound was opened again");
        assert_eq!(sentence(""), "");
        assert_eq!(card_line("couldn't reach github.com\nmore"), "Couldn't reach github.com");
    }

    /// On Windows nothing is installed until the app closes, and the card says so.
    #[test]
    fn the_card_says_what_happens_when_the_app_closes() {
        let text = waiting_text("Local Writer");
        if cfg!(windows) {
            assert!(text.contains("will be installed when you close Local Writer"), "{text}");
            assert!(text.contains("Call it off to keep this version."), "{text}");
            assert!(!text.contains("card"), "{text}");
            assert!(!text.contains("is installed"), "{text}");
        } else {
            assert!(text.contains("is installed"), "{text}");
        }
    }

    /// An installed update waits for the app to close. Closing the card calls it off; once its
    /// time is up, a Windows update can be tried again.
    #[test]
    fn a_waiting_update_can_be_called_off_and_tried_again() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());
        let ctx = egui::Context::default();
        let mut u = updater(Ok(Some(newer()))).with_paths(paths.clone());
        let waiting = |u: &mut Updater| {
            self_update::write_pending(&paths, crate::now() + 600).unwrap();
            u.installed = true;
            u.restart = true;
            u.prompt = Some(StartupPrompt::new(&PHOTOCRAFT, newer(), "0.1.0"));
            u.pending_checked = None;
        };
        // The window holds its lock (first frame) before it schedules an update.
        u.tick(&ctx);
        waiting(&mut u);
        u.tick(&ctx);
        assert!(u.installed, "still waiting");

        // Closing the card calls it off: the helper's file is gone, so it starts nothing.
        u.prompt = None;
        u.call_off();
        assert_eq!(self_update::pending_until(&paths), None);
        assert!(!u.restart);
        assert_eq!(u.installed, !cfg!(windows), "a Windows update can be tried again");

        // The time ran out without the app closing.
        waiting(&mut u);
        self_update::write_pending(&paths, crate::now() - 1).unwrap();
        u.tick(&ctx);
        if cfg!(windows) {
            assert!(!u.installed && !u.restart);
            let message = u.prompt.as_ref().and_then(|p| p.status_message.clone()).unwrap_or_default();
            assert!(message.contains("wasn't closed"), "{message:?}");
        }
    }

    /// The waiting update went away before its time: the card says why (the helper's recorded
    /// error), or nothing at all (called off, or installed by the copy that scheduled it).
    #[test]
    fn a_pending_update_that_went_away_says_why_or_nothing() {
        if !cfg!(windows) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());
        let ctx = egui::Context::default();
        let mut u = updater(Ok(Some(newer()))).with_paths(paths.clone());
        let waiting = |u: &mut Updater| {
            self_update::write_pending(&paths, crate::now() + 600).unwrap();
            u.installed = true;
            let mut prompt = StartupPrompt::new(&PHOTOCRAFT, newer(), "0.1.0");
            prompt.waiting = true;
            u.prompt = Some(prompt);
            u.pending_checked = None;
            u.tick(&ctx);
            u.pending_checked = None;
        };
        // Gone with nothing recorded (installed, or called off elsewhere): the strip just goes.
        waiting(&mut u);
        self_update::cancel_pending(&paths);
        u.tick(&ctx);
        assert!(!u.installed);
        assert!(u.prompt.is_none(), "{:?}", u.prompt.as_ref().map(|p| p.status_message.clone()));

        // Refused because a window was open: the helper's own words.
        waiting(&mut u);
        self_update::record_failure(&paths, "PhotoCraft was opened again before the update could be installed; update again from it");
        self_update::cancel_pending(&paths);
        u.tick(&ctx);
        let message = u.prompt.as_ref().and_then(|p| p.status_message.clone()).unwrap_or_default();
        assert!(message.contains("was opened again"), "{message:?}");
        assert!(!message.contains("in time"), "{message:?}");
    }

    /// Another copy scheduled the update: this one says it waits, and offers nothing to start.
    #[test]
    fn a_second_copy_says_the_update_waits_for_the_first() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());
        // The first window, which scheduled it.
        let _first = self_update::hold_window_lock(&paths).expect("the first window's lock");
        self_update::write_pending(&paths, crate::now() + 600).unwrap();
        let ctx = egui::Context::default();
        let mut u = updater(Ok(Some(newer()))).with_paths(paths);
        u.check_at_start(&ctx);
        settle(&mut u, &ctx);
        let prompt = u.prompt.as_ref().expect("the strip");
        assert!(prompt.waiting, "offered the update again");
        assert_eq!(
            prompt.status_message.as_deref(),
            Some("An update is waiting for PhotoCraft to close. Calling it off here calls it off for every PhotoCraft window.")
        );
        assert!(u.installed, "nothing starts a second update");
    }

    /// An update said to wait while no window of the app is open waits for nothing: it's called
    /// off at start, and the update is offered as usual.
    #[test]
    fn an_orphaned_waiting_update_is_called_off_at_start() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());
        self_update::write_pending(&paths, crate::now() + 600).unwrap();
        let ctx = egui::Context::default();
        let mut u = updater(Ok(Some(newer()))).with_paths(paths.clone());
        u.check_at_start(&ctx);
        settle(&mut u, &ctx);
        assert_eq!(self_update::pending_until(&paths), None, "the orphan still waits");
        assert!(!u.installed);
        assert!(u.prompt.as_ref().is_some_and(|p| !p.waiting), "not offered as usual");
    }

    /// The window that only shows another window's update drops the strip once it's gone.
    #[test]
    fn the_second_copy_drops_the_strip_once_the_update_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());
        let first = self_update::hold_window_lock(&paths).expect("the first window's lock");
        self_update::write_pending(&paths, crate::now() + 600).unwrap();
        let ctx = egui::Context::default();
        let mut u = updater(Ok(Some(newer()))).with_paths(paths.clone());
        u.check_at_start(&ctx);
        settle(&mut u, &ctx);
        assert!(u.prompt.as_ref().is_some_and(|p| p.waiting), "no strip");
        // The first window closed and its helper went ahead.
        drop(first);
        let _ = std::fs::remove_file(self_update::pending_file(&paths));
        u.tick(&ctx);
        assert!(!u.installed, "still waiting for an update that's gone");
        assert!(u.prompt.as_ref().is_none_or(|p| !p.waiting), "the strip stayed");
    }

    /// An app's own command or menu calls the waiting update off, as the strip does.
    #[test]
    fn an_app_can_call_the_waiting_update_off() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());
        let _first = self_update::hold_window_lock(&paths).expect("the first window's lock");
        self_update::write_pending(&paths, crate::now() + 600).unwrap();
        let ctx = egui::Context::default();
        let mut u = updater(Ok(Some(newer()))).with_paths(paths.clone());
        u.check_at_start(&ctx);
        settle(&mut u, &ctx);
        assert!(u.call_off(), "nothing to call off");
        assert_eq!(self_update::pending_until(&paths), None);
        assert!(u.prompt.is_none(), "the strip stayed");
        assert!(!u.call_off(), "called off twice");
    }

    /// A window holds the window lock while it lives; the restart helper reads it.
    #[test]
    fn a_window_holds_the_window_lock_while_it_lives() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());
        let ctx = egui::Context::default();
        let mut u = updater(Ok(None)).with_paths(paths.clone());
        u.tick(&ctx);
        assert_eq!(self_update::window_open(&paths), Some(true));
        drop(u);
        assert_eq!(self_update::window_open(&paths), Some(false));
    }

    /// In test mode neither the check at start nor the button checks and nothing is offered. The
    /// start is quiet, the button says why in the status the apps show, and the window's files are
    /// in the test folder.
    #[test]
    fn in_test_mode_only_a_requested_check_says_updates_are_off() {
        use crate::test_mode::tests::{CHILD, files, run_child};
        if std::env::var_os(CHILD).is_none() {
            let temp = tempfile::tempdir().unwrap();
            run_child("updater::tests::in_test_mode_only_a_requested_check_says_updates_are_off", temp.path());
            return;
        }
        let ctx = egui::Context::default();
        let nothing_runs = |u: &Updater| assert!(u.check.is_none() && u.install.is_none() && !u.prompt_open());
        let off = |u: &Updater| {
            let Status::Failed(text) = u.status() else { panic!("{:?}", u.status()) };
            assert!(text.starts_with("Updates are off") && text.contains(crate::test_mode::TEST_DIR_VAR), "{text}");
            nothing_runs(u);
        };
        // As an app builds it, with no paths or source of a test's own: first, that these are the test folder's.
        let root = crate::test_mode::dir().unwrap();
        assert!(Paths::for_app(&PHOTOCRAFT).unwrap().cache.starts_with(root));
        let mut u = Updater::new(&PHOTOCRAFT, "0.1.0");
        u.check_at_start(&ctx);
        u.tick(&ctx);
        assert_eq!(frame(&mut u, &ctx, true), Action::None);
        assert_eq!(u.status(), &Status::Idle, "the start isn't quiet");
        nothing_runs(&u);
        u.check_now(&ctx);
        off(&u);
        u.dismiss_status();
        assert_eq!(u.status(), &Status::Idle);
        u.check_now(&ctx);
        off(&u);
        u.offer(newer());
        off(&u);
        assert_eq!(files(root).len(), 1, "{:?}", files(root));
        assert!(files(root)[0].ends_with("cache/window.lock"), "{:?}", files(root));
        // The worker of an update that got this far says the same, and not that it couldn't fetch the
        // release's files (what its first request would answer).
        let standalone = self_update::Install::Standalone("photocraft".into());
        let refused = install(&PHOTOCRAFT, &standalone, newer(), "0.1.0", &Stop::default(), &[]);
        assert_eq!(refused, crate::test_mode::refuse());
        // Not even with a source that has a release to offer.
        let mut u = updater(Ok(Some(newer())));
        u.check_now(&ctx);
        off(&u);
    }

    #[test]
    fn a_requested_check_reports_an_up_to_date_app() {
        let (ctx, mut u) = (egui::Context::default(), updater(Ok(None)));
        u.check_now(&ctx);
        assert_eq!(u.status(), &Status::Checking);
        settle(&mut u, &ctx);
        assert_eq!(u.status(), &Status::UpToDate);
        u.dismiss_status();
        assert_eq!(u.status(), &Status::Idle);
    }

    #[test]
    fn dismissing_a_running_check_keeps_it_quiet() {
        let (ctx, mut u) = (egui::Context::default(), updater(Ok(None)));
        u.check_now(&ctx);
        u.dismiss_status();
        settle(&mut u, &ctx);
        assert_eq!(u.status(), &Status::Idle);
    }

    #[test]
    fn a_requested_check_reports_a_failure_but_the_startup_check_stays_quiet() {
        let ctx = egui::Context::default();
        let mut u = updater(Err("offline".into()));
        u.check_now(&ctx);
        settle(&mut u, &ctx);
        assert_eq!(u.status(), &Status::Failed("offline".into()));

        let mut u = updater(Err("offline".into()));
        u.check_at_start(&ctx);
        settle(&mut u, &ctx);
        assert_eq!(u.status(), &Status::Idle);
    }

    #[test]
    fn a_newer_release_opens_the_prompt_and_later_closes_it() {
        let (ctx, mut u) = (egui::Context::default(), updater(Ok(Some(newer()))));
        u.check_at_start(&ctx);
        settle(&mut u, &ctx);
        assert!(u.prompt_open());
        assert_eq!(u.status(), &Status::Idle);
        u.prompt = None;
        assert!(!u.prompt_open());
    }

    #[test]
    fn the_startup_check_runs_once() {
        let (ctx, mut u) = (egui::Context::default(), updater(Ok(None)));
        u.check_at_start(&ctx);
        settle(&mut u, &ctx);
        u.check_at_start(&ctx);
        assert!(u.check.is_none());
    }

    #[test]
    fn a_request_during_the_startup_check_is_not_lost() {
        let (ctx, mut u) = (egui::Context::default(), updater(Ok(None)));
        u.check_at_start(&ctx);
        u.check_now(&ctx);
        settle(&mut u, &ctx);
        assert_eq!(u.status(), &Status::UpToDate);
    }

    #[test]
    fn a_panicking_check_is_an_error_not_a_hang() {
        let ctx = egui::Context::default();
        let mut u = Updater::new(&PHOTOCRAFT, "0.1.0").with_source(Arc::new(|| std::panic::panic_any("boom"))).with_pins_path(no_pins());
        u.check_now(&ctx);
        settle(&mut u, &ctx);
        assert!(matches!(u.status(), Status::Failed(_)));
        assert!(u.check.is_none());
    }

    #[test]
    fn a_failed_install_returns_to_the_prompt_even_after_it_was_dismissed() {
        let ctx = egui::Context::default();
        let mut u = updater(Ok(None));
        let (tx, rx) = channel();
        u.install = Some((rx, newer()));
        assert!(tx.send(Err("disk full".into())).is_ok());
        u.tick(&ctx);
        let prompt = u.prompt.as_ref().map(|p| (p.is_installing, p.status_message.clone()));
        // The card shows the reason as a sentence.
        assert_eq!(prompt, Some((false, Some("Disk full".into()))));
        assert!(u.install.is_none());
    }

    #[test]
    fn a_dropped_install_worker_is_an_error() {
        let ctx = egui::Context::default();
        let mut u = updater(Ok(None));
        let (tx, rx) = channel::<Result<(), String>>();
        u.install = Some((rx, newer()));
        drop(tx);
        u.tick(&ctx);
        assert!(u.prompt.as_ref().is_some_and(|p| p.status_message.is_some()));
    }

    #[test]
    fn nothing_starts_once_an_update_is_installed() {
        let ctx = egui::Context::default();
        let mut u = updater(Ok(Some(newer())));
        let (tx, rx) = channel();
        u.install = Some((rx, newer()));
        assert!(tx.send(Ok(())).is_ok());
        u.tick(&ctx);
        assert_eq!(u.show(&ctx), Action::Close);
        u.prompt = None;
        u.check_now(&ctx);
        assert!(u.check.is_none(), "no check after an install");
        u.offer(newer());
        assert!(!u.prompt_open(), "no second offer after an install");
    }

    #[test]
    fn an_install_waits_while_the_app_holds_unsaved_work() {
        let ctx = egui::Context::default();
        let mut u = updater(Ok(None));
        u.offer(newer());
        u.request_install(&ctx, false);
        assert!(u.install.is_none(), "nothing is scheduled while there is unsaved work");
        assert!(u.prompt.as_ref().is_some_and(|p| !p.is_installing && p.status_message.is_some()));
    }

    // ── A card nobody asked for waits for a pause ────────────────────────────────────────────────

    const PAUSE: Duration = Duration::from_secs(2);

    /// One frame of an app: the updater's turn, then the card. Returns when egui wants the next one.
    fn app_frame(u: &mut Updater, ctx: &egui::Context, events: Vec<egui::Event>) -> Duration {
        let mut output = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
            u.tick(ui.ctx());
            u.show_if(ui.ctx(), true);
        });
        output.textures_delta.clear();
        output.viewport_output[&egui::ViewportId::ROOT].repaint_delay
    }

    fn typed() -> Vec<egui::Event> {
        vec![egui::Event::Text("a".into())]
    }

    /// An updater whose check at start came back with a release while the person was typing.
    fn found_while_typing(paths: Paths) -> (egui::Context, Updater) {
        let ctx = egui::Context::default();
        let mut u = updater(Ok(Some(newer()))).with_paths(paths);
        u.check_at_start(&ctx);
        app_frame(&mut u, &ctx, typed());
        settle(&mut u, &ctx);
        app_frame(&mut u, &ctx, typed());
        (ctx, u)
    }

    #[test]
    fn the_offer_of_the_start_waits_for_a_pause_and_then_comes_by_itself() {
        let dir = tempfile::tempdir().unwrap();
        let (ctx, mut u) = found_while_typing(Paths::under(dir.path()));
        assert!(!u.prompt_open(), "the offer interrupted who was typing");
        assert!(!u.call_off(), "there is nothing to call off");
        // Once egui settled (a card fades in), it sleeps until the pause and not longer.
        let sleeps = |u: &mut Updater| (0..30).map(|_| app_frame(u, &ctx, Vec::new())).last().unwrap();
        let sleep = sleeps(&mut u);
        assert!(sleep > Duration::from_millis(200) && sleep <= PAUSE, "the next frame is in {sleep:?}");
        // More typing puts it off again.
        card_keys::rest(&ctx, PAUSE - Duration::from_millis(500));
        app_frame(&mut u, &ctx, typed());
        card_keys::rest(&ctx, Duration::from_secs(1));
        app_frame(&mut u, &ctx, Vec::new());
        assert!(!u.prompt_open(), "1 s is no pause");
        assert!(sleeps(&mut u) <= Duration::from_secs(1));
        card_keys::rest(&ctx, PAUSE);
        app_frame(&mut u, &ctx, Vec::new());
        assert!(u.prompt_open(), "the pause came and the offer didn't");
        assert!(sleeps(&mut u) > PAUSE, "the offer is up and egui still wakes for it");
    }

    #[test]
    fn a_requested_check_offers_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let (ctx, mut u) = found_while_typing(Paths::under(dir.path()));
        u.check_now(&ctx);
        assert_eq!(u.status(), &Status::Checking);
        app_frame(&mut u, &ctx, typed());
        settle(&mut u, &ctx);
        assert!(u.prompt_open(), "the person asked and waits");
        assert!(u.postponed.is_none());
        // The requested answer takes the place of the offer that waited, whatever it is.
        let (ctx, mut u) = found_while_typing(Paths::under(dir.path()));
        u.source = Some(Arc::new(|| Err("offline".into())));
        u.check_now(&ctx);
        settle(&mut u, &ctx);
        card_keys::rest(&ctx, PAUSE);
        app_frame(&mut u, &ctx, Vec::new());
        assert_eq!(u.status(), &Status::Failed("offline".into()));
        assert!(!u.prompt_open(), "the old offer came up over the answer");
        // Asked for while the check at start runs, too.
        let mut u = updater(Ok(Some(newer()))).with_paths(Paths::under(dir.path()));
        u.check_at_start(&ctx);
        u.check_now(&ctx);
        settle(&mut u, &ctx);
        assert!(u.prompt_open());
    }

    /// The app asks something of its own, or the window closes: the offer nobody has seen yet doesn't
    /// come up over it.
    #[test]
    fn an_offer_that_waits_can_be_dismissed() {
        let dir = tempfile::tempdir().unwrap();
        for closing in [false, true] {
            let (ctx, mut u) = found_while_typing(Paths::under(dir.path()));
            if closing {
                frame_closing(&mut u, &ctx);
            } else {
                assert!(u.dismiss_offer(), "an offer was there");
            }
            card_keys::rest(&ctx, PAUSE);
            app_frame(&mut u, &ctx, Vec::new());
            assert!(!u.prompt_open(), "the window closes: {closing}");
            assert!(!u.dismiss_offer());
        }
    }

    /// While the offer waited, another window of the app scheduled the update: the strip, not a card
    /// that would offer it a second time.
    #[test]
    fn an_update_scheduled_elsewhere_while_the_offer_waits_is_a_strip() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());
        let (ctx, mut u) = found_while_typing(paths.clone());
        self_update::write_pending(&paths, crate::now() + 600).unwrap();
        card_keys::rest(&ctx, PAUSE);
        app_frame(&mut u, &ctx, Vec::new());
        assert!(u.prompt.as_ref().is_some_and(|p| p.waiting) && u.installed);
        assert!(u.call_off(), "the strip can be called off");
        // Scheduled already when the check answers: the strip covers nothing, so it doesn't wait.
        self_update::write_pending(&paths, crate::now() + 600).unwrap();
        let (_, u) = found_while_typing(paths);
        assert!(u.prompt.as_ref().is_some_and(|p| p.waiting), "the strip waited for a pause");
    }

    /// Why the last update failed is told when the card shows, not lost while it waits.
    #[test]
    fn the_last_failure_waits_with_the_offer() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());
        self_update::record_failure(&paths, "the disk was full");
        let (ctx, mut u) = found_while_typing(paths);
        assert_eq!(u.last_failure(), Some("the disk was full"));
        card_keys::rest(&ctx, PAUSE);
        app_frame(&mut u, &ctx, Vec::new());
        let message = u.prompt.as_ref().and_then(|p| p.status_message.clone()).unwrap_or_default();
        assert!(message.contains("The disk was full"), "{message:?}");
    }

    #[test]
    fn an_apps_own_offer_waits_unless_the_person_is_waiting_for_it() {
        let ctx = egui::Context::default();
        let mut u = updater(Ok(None));
        app_frame(&mut u, &ctx, Vec::new());
        u.offer(newer());
        assert!(u.prompt_open(), "nobody is typing");
        assert!(u.dismiss_offer());
        app_frame(&mut u, &ctx, typed());
        u.offer(newer());
        assert!(!u.prompt_open(), "it interrupted who was typing");
        card_keys::rest(&ctx, PAUSE);
        app_frame(&mut u, &ctx, Vec::new());
        assert!(u.prompt_open());
        assert!(u.dismiss_offer());
        // An app with a check of its own shows its progress in the result dialog.
        let dialog = crate::CheckResultDialog::new(&PHOTOCRAFT, "0.1.0");
        for _ in 0..3 {
            let input = egui::RawInput { events: typed(), ..Default::default() };
            ctx.run_ui(input, |ui| _ = dialog.show(ui.ctx(), &Status::Checking)).textures_delta.clear();
        }
        u.offer(newer());
        assert!(u.prompt_open(), "the person asked and waits");
    }

    /// An installation that fails turns the strip into a card: that waits for a pause as well.
    #[test]
    fn a_failed_installation_waits_for_a_pause() {
        let ctx = egui::Context::default();
        let mut u = updater(Ok(None));
        let tx = installing(&mut u);
        app_frame(&mut u, &ctx, Vec::new());
        assert!(tx.send(Err("disk full".into())).is_ok());
        app_frame(&mut u, &ctx, typed());
        assert!(!u.prompt_open(), "the card interrupted who was typing");
        card_keys::rest(&ctx, PAUSE);
        app_frame(&mut u, &ctx, Vec::new());
        assert_eq!(u.prompt.as_ref().and_then(|p| p.status_message.as_deref()), Some("Disk full"));
    }

    /// Why the installation failed outlives the card that waited to tell it: the next offer says it.
    #[test]
    fn the_reason_of_a_failure_nobody_read_is_told_by_the_next_offer() {
        for who in ["a requested check", "the window", "the app"] {
            let ctx = egui::Context::default();
            let mut u = updater(Ok(Some(newer())));
            let tx = installing(&mut u);
            app_frame(&mut u, &ctx, Vec::new());
            assert!(tx.send(Err("disk full".into())).is_ok());
            app_frame(&mut u, &ctx, typed());
            match who {
                "the window" => _ = frame_closing(&mut u, &ctx),
                "the app" => assert!(u.dismiss_offer()),
                _ => {}
            }
            u.check_now(&ctx);
            settle(&mut u, &ctx);
            let message = u.prompt.as_ref().and_then(|p| p.status_message.clone()).unwrap_or_default();
            assert!(message.contains("Disk full"), "dropped by {who}: {message:?}");
            assert_eq!(u.last_failure(), None, "told once");
        }
    }

    /// What an app's own tests call right after a click or a key.
    #[test]
    fn an_offer_without_a_pause_is_up_at_once() {
        let ctx = egui::Context::default();
        let mut u = updater(Ok(None));
        app_frame(&mut u, &ctx, typed());
        u.offer(newer());
        assert!(!u.prompt_open());
        u.offer_without_a_pause(newer());
        assert!(u.prompt_open() && u.postponed.is_none());
        assert_eq!(u.last_failure(), None, "an offer that waited is no failure");
        // Under the same conditions as `offer`.
        let mut u = updater(Ok(None));
        let _tx = installing(&mut u);
        u.prompt = None;
        u.offer_without_a_pause(newer());
        assert!(!u.prompt_open(), "an update is installing");
    }

    /// One frame with the updater's prompt drawn.
    fn frame(u: &mut Updater, ctx: &egui::Context, can_start: bool) -> Action {
        let mut action = Action::None;
        ctx.run_ui(egui::RawInput::default(), |ui| action = u.show_if(ui.ctx(), can_start)).textures_delta.clear();
        action
    }

    #[test]
    fn a_finished_install_keeps_asking_to_close_until_the_app_can() {
        let ctx = egui::Context::default();
        let mut u = updater(Ok(None));
        u.offer(newer());
        let (tx, rx) = channel();
        u.install = Some((rx, newer()));
        assert!(tx.send(Ok(())).is_ok());
        u.tick(&ctx);
        assert_eq!(frame(&mut u, &ctx, false), Action::None, "unsaved work holds the close back");
        assert_eq!(frame(&mut u, &ctx, true), Action::Close);
        assert_eq!(frame(&mut u, &ctx, true), Action::None);
    }

    /// A frame in which the user presses `key`.
    fn frame_with_key(u: &mut Updater, ctx: &egui::Context, key: egui::Key) -> Action {
        let key = egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
        let input = egui::RawInput { events: vec![key], ..Default::default() };
        let mut action = Action::None;
        ctx.run_ui(input, |ui| action = u.show_if(ui.ctx(), true)).textures_delta.clear();
        action
    }

    /// Cancels a running update from the keyboard: Tab to CANCEL, then Enter.
    fn cancel_by_keyboard(u: &mut Updater, ctx: &egui::Context) {
        frame(u, ctx, true);
        frame_with_key(u, ctx, egui::Key::Tab);
        frame_with_key(u, ctx, egui::Key::Enter);
        assert!(!u.prompt_open(), "Enter on the strip's button cancelled nothing");
    }

    /// The user closes the app's window over an offer: it goes as with LATER, wherever in the frame
    /// the app draws it, leaves nothing on disk and comes back with the next check or start.
    #[test]
    fn closing_the_window_dismisses_the_offer_for_now() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());
        let ctx = egui::Context::default();
        let mut u = updater(Ok(Some(newer()))).with_paths(paths.clone());
        u.check_at_start(&ctx);
        settle(&mut u, &ctx);
        frame(&mut u, &ctx, false);
        assert!(u.prompt_open());
        let before = crate::test_mode::tests::files(dir.path());
        assert_eq!(frame_closing(&mut u, &ctx), Action::None);
        assert!(!u.prompt_open(), "the offer stayed over what the app asks on close");
        assert_eq!(crate::test_mode::tests::files(dir.path()), before, "dismissing it wrote something");
        u.check_now(&ctx);
        settle(&mut u, &ctx);
        assert!(u.prompt_open(), "a requested check no longer offers it");
        drop(u);
        let mut next = updater(Ok(Some(newer()))).with_paths(paths);
        next.check_at_start(&ctx);
        settle(&mut next, &ctx);
        assert!(next.prompt_open(), "the next start no longer offers it");
    }

    /// A close leaves an update alone once it runs: neither its card nor the strip is a question.
    #[test]
    fn closing_the_window_leaves_a_running_or_waiting_update_alone() {
        let ctx = egui::Context::default();
        let mut u = updater(Ok(None));
        let tx = installing(&mut u);
        frame(&mut u, &ctx, true);
        frame_closing(&mut u, &ctx);
        assert!(u.prompt_open());
        assert_eq!(u.stop.check(), Ok(()), "the close cancelled the update");
        assert!(!u.dismiss_offer(), "a running update isn't an offer");
        assert!(tx.send(Ok(())).is_ok());
        u.tick(&ctx);
        assert_eq!(frame(&mut u, &ctx, true), Action::Close);
        // The close the updater itself asked for.
        frame_closing(&mut u, &ctx);
        assert!(u.prompt.as_ref().is_some_and(|p| p.waiting), "the close called the waiting update off");
        assert!(!u.dismiss_offer(), "a waiting update isn't an offer");
        assert!(u.installed);
    }

    #[test]
    fn an_app_can_dismiss_the_offer() {
        let ctx = egui::Context::default();
        let mut u = updater(Ok(Some(newer())));
        assert!(!u.dismiss_offer(), "nothing is offered yet");
        u.offer(newer());
        assert!(u.dismiss_offer());
        assert!(!u.prompt_open());
        u.check_now(&ctx);
        settle(&mut u, &ctx);
        assert!(u.prompt_open(), "a requested check no longer offers it");
    }

    /// A frame in which the user asks to close the app's window.
    fn frame_closing(u: &mut Updater, ctx: &egui::Context) -> Action {
        let mut input = egui::RawInput::default();
        input.viewports.entry(egui::ViewportId::ROOT).or_default().events.push(egui::ViewportEvent::Close);
        let mut action = Action::None;
        ctx.run_ui(input, |ui| action = u.show_if(ui.ctx(), false)).textures_delta.clear();
        action
    }

    /// An update the user started, still downloading, with its card open.
    fn installing(u: &mut Updater) -> std::sync::mpsc::Sender<Result<(), String>> {
        u.offer(newer());
        if let Some(prompt) = &mut u.prompt {
            prompt.is_installing = true;
        }
        let (tx, rx) = channel();
        u.install = Some((rx, newer()));
        tx
    }

    #[test]
    fn closing_the_card_while_an_update_downloads_cancels_it() {
        let ctx = egui::Context::default();
        let mut u = updater(Ok(None));
        let tx = installing(&mut u);
        frame(&mut u, &ctx, true);
        frame_with_key(&mut u, &ctx, egui::Key::Escape);
        assert!(u.prompt_open(), "an Esc meant for the app cancelled the update");
        cancel_by_keyboard(&mut u, &ctx);
        assert_eq!(u.stop.check(), Err(CANCELLED.to_string()), "closing the card must stop the update, not only hide it");
        // The worker reaches the point where it would schedule the restart, and stops there.
        assert!(tx.send(cancel_unless_scheduled(&u.stop)).is_ok());
        u.tick(&ctx);
        assert!(u.install.is_none());
        assert!(!u.prompt_open(), "a cancelled update does not bring the card back");
        assert_eq!(frame(&mut u, &ctx, true), Action::None, "a cancelled update never closes the app");
        assert_eq!(frame(&mut u, &ctx, true), Action::None);
    }

    /// The arguments the app set go with the update it accepts: ones that can't be passed on come
    /// back as the update's error. The release is an older one, so that an update that lost them
    /// stops at that and touches neither the network nor the app's folders.
    #[test]
    fn the_restart_arguments_go_with_the_update() {
        let ctx = egui::Context::default();
        let mut u = updater(Ok(None));
        u.set_restart_args(vec![self_update::FINISH_FLAG.into()]);
        let asset = crate::release::Asset { name: "x.zip".into(), size: 1, url: "http://127.0.0.1:1/x.zip".into(), sha256: None };
        u.offer(Release { tag: "v0.0.1".into(), version: crate::version::parse("0.0.1"), assets: vec![asset], ..Release::default() });
        u.start_install_of(&ctx, |_| Some(self_update::Install::Standalone("photocraft".into())));
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while u.install.is_some() && std::time::Instant::now() < deadline {
            u.tick(&ctx);
            std::thread::sleep(Duration::from_millis(5));
        }
        let said = u.prompt.as_ref().and_then(|p| p.status_message.clone()).unwrap_or_default();
        assert!(said.contains(self_update::FINISH_FLAG) && said.contains("wasn't updated"), "{said:?}");
    }

    #[test]
    fn closing_the_card_before_any_update_cancels_nothing() {
        let ctx = egui::Context::default();
        let mut u = updater(Ok(None));
        u.offer(newer());
        frame(&mut u, &ctx, true);
        assert_eq!(frame_with_key(&mut u, &ctx, egui::Key::Escape), Action::None);
        assert!(!u.prompt_open());
        assert_eq!(u.stop.check(), Ok(()));
    }

    #[test]
    fn a_new_update_after_a_cancelled_one_is_not_born_cancelled() {
        let ctx = egui::Context::default();
        let mut u = updater(Ok(None));
        let tx = installing(&mut u);
        cancel_by_keyboard(&mut u, &ctx);
        assert!(tx.send(Err(CANCELLED.into())).is_ok());
        u.tick(&ctx);
        u.offer(newer());
        // `start_install` gives each update its own stop; in a test it ends at "can't update this
        // copy" (a development build), after the reset.
        u.start_install(&ctx);
        assert_eq!(u.stop.check(), Ok(()));
    }

    #[test]
    fn a_finished_install_asks_the_app_to_close_once() {
        let ctx = egui::Context::default();
        let mut u = updater(Ok(None));
        let (tx, rx) = channel();
        u.install = Some((rx, newer()));
        assert!(tx.send(Ok(())).is_ok());
        u.tick(&ctx);
        assert_eq!(u.show(&ctx), Action::Close);
        assert_eq!(u.show(&ctx), Action::None);
    }
}
