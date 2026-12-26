//! Telling the person why the window never opened: a release build on Windows has no console, so
//! the error `main` returns is read by nobody and the app just closes.

use super::launch::Failure;
use eframe::wgpu::Backends;
use std::{io::Write, path::Path};

/// What the person reads when no graphics could open the window. English by default; an app with
/// other languages passes it through its catalogs ([`Self::translated`]), and one with other words
/// changes the lines of a [`Self::default`]. `{app}` stands for the window's title and `{backends}`
/// for the values `WGPU_BACKEND` takes on this system, in any of them.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct FailureText {
    /// The title of the message box.
    pub title: String,
    /// The first line: the app did not open.
    pub summary: String,
    /// In the place of `summary` when `WGPU_BACKEND` is what chose the graphics that failed: the
    /// others were not tried.
    pub summary_chosen: String,
    /// Before the list of what was tried, each with its error, in English: wgpu's own
    /// words, or this crate's when what failed is the OpenGL driver tried in a copy of the app.
    pub tried: String,
    /// The way out that usually works on Windows: a new video driver.
    pub driver: String,
    /// The same on the other systems, whose updates bring the driver.
    pub driver_elsewhere: String,
    /// How to choose the graphics by hand, where there is more than one to choose from.
    pub by_hand: String,
    /// In the place of `by_hand` when `WGPU_BACKEND` is what chose the graphics that failed.
    pub chosen: String,
    /// Before the path of the record ([`super::Launch::record_in`]), when there is one.
    pub record: String,
}

impl Default for FailureText {
    fn default() -> Self {
        Self {
            title: "{app} could not start".into(),
            summary: "{app} did not open: none of the graphics drivers of this computer could draw its window.".into(),
            summary_chosen: "{app} did not open: the chosen graphics could not draw its window.".into(),
            tried: "What was tried:".into(),
            driver: "Updating the video driver, from the maker of the graphics card or through Windows Update, usually solves this.".into(),
            driver_elsewhere: "Updating the system usually solves this: the video driver comes with it.".into(),
            by_hand: "To choose the graphics by hand, set the environment variable WGPU_BACKEND to one of {backends} and open {app} again.".into(),
            chosen: "The environment variable WGPU_BACKEND chose these graphics, so nothing else was tried. Remove it and open {app} again.".into(),
            record: "The details are in this file:".into(),
        }
    }
}

impl FailureText {
    /// Every line through `tr`, the app's lookup of an English source text in its catalogs: the
    /// lines of [`Self::default`] are the keys.
    #[must_use]
    pub fn translated(self, tr: impl Fn(&str) -> String) -> Self {
        let Self { title, summary, summary_chosen, tried, driver, driver_elsewhere, by_hand, chosen, record } = self;
        Self {
            title: tr(&title),
            summary: tr(&summary),
            summary_chosen: tr(&summary_chosen),
            tried: tr(&tried),
            driver: tr(&driver),
            driver_elsewhere: tr(&driver_elsewhere),
            by_hand: tr(&by_hand),
            chosen: tr(&chosen),
            record: tr(&record),
        }
    }
}

/// Where the person is told.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Place {
    MessageBox,
    Stderr,
}

/// A message box only on Windows, and only when stderr would tell nobody (`stderr_is_lost`): whoever
/// reads it, a person or a script that keeps it in a file, finds the text there, and a box would
/// leave the script waiting for a click. So would it the program that drives the app (`automated`).
pub(super) fn place(windows: bool, stderr_is_lost: bool, automated: bool) -> Place {
    if windows && stderr_is_lost && !automated { Place::MessageBox } else { Place::Stderr }
}

/// The whole message, title apart, in a build that has `enabled`.
pub(super) fn body(text: &FailureText, app: &str, enabled: Backends, failure: &Failure, record: Option<&Path>) -> String {
    let tried = failure.attempts.iter().map(|attempt| match attempt.backends {
        // The app's own instance has no name a person would know.
        backends if backends.is_empty() => format!("\n- {}", one_line(&attempt.error)),
        backends => format!("\n- {}: {}", names(backends), one_line(&attempt.error)),
    });
    let tried = format!("{}{}", text.tried, tried.collect::<String>());
    let summary = if failure.chosen_by_user { &text.summary_chosen } else { &text.summary };
    let driver = if is_windows(enabled) { &text.driver } else { &text.driver_elsewhere };
    // `WGPU_BACKEND` is no way out in an app that brings an instance of its own.
    let own_instance = failure.attempts.iter().any(|attempt| attempt.backends.is_empty());
    let to_choose = !own_instance && worth_choosing(enabled, failure);
    let way_out = if failure.chosen_by_user { Some(&text.chosen) } else { to_choose.then_some(&text.by_hand) };
    let parts = [Some(summary), Some(&tried), Some(driver), way_out];
    let mut body = parts.into_iter().flatten().map(|part| filled(part, app, enabled)).collect::<Vec<_>>().join("\n\n");
    if let Some(path) = record {
        body.push_str(&format!("\n\n{}\n{}", filled(&text.record, app, enabled), path.display()));
    }
    body
}

/// `error` on one line and no longer than a message box can take: wgpu's validation errors span many.
fn one_line(error: &str) -> String {
    shortened(error, 240)
}

/// `text` on one line of at most `longest` characters, and an ellipsis when there was more.
pub(super) fn shortened(text: &str, longest: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(longest) {
        Some((end, _)) => format!("{}…", line.get(..end).unwrap_or(&line)),
        None => line,
    }
}

/// Whether a build that has `enabled` is a Windows one: only there does wgpu have DirectX 12.
fn is_windows(enabled: Backends) -> bool {
    enabled.contains(Backends::DX12)
}

/// The values of `WGPU_BACKEND` to offer in a build that has `enabled`, the safest first. On
/// Windows only what this crate would use itself: a message never sends anybody to Vulkan, whose
/// driver may take the process down. Elsewhere eframe's default already has Vulkan, and wgpu tends to
/// pick it: OpenGL is the one more likely to help.
fn by_hand(enabled: Backends) -> Vec<(Backends, &'static str)> {
    let mut values = vec![(Backends::DX12, "dx12"), (Backends::METAL, "metal"), (Backends::GL, "gl")];
    if !is_windows(enabled) {
        values.push((Backends::VULKAN, "vulkan"));
    }
    values.retain(|(backend, _)| enabled.contains(*backend));
    values
}

/// Whether there is a choice to offer after `failure`. On Windows each start had an order of its own
/// and used what it could of its backends, so only the ones in none of them are left; elsewhere the
/// only start left the choice among them all to wgpu, and another one may work.
fn worth_choosing(enabled: Backends, failure: &Failure) -> bool {
    let tried = failure.attempts.iter().fold(Backends::empty(), |tried, attempt| tried | attempt.backends);
    let left = |backend: &Backends| !is_windows(enabled) || !tried.contains(*backend);
    by_hand(enabled).iter().filter(|(backend, _)| left(backend)).count() > 1
}

/// `text` with its `{app}` and `{backends}` filled in.
pub(super) fn filled(text: &str, app: &str, enabled: Backends) -> String {
    text.replace("{app}", app).replace("{backends}", &by_hand(enabled).into_iter().map(|(_, value)| value).collect::<Vec<_>>().join(", "))
}

/// `backends` as people know them. An app that brings an instance of its own has none here: which
/// they are, only that app knows.
pub(super) fn names(backends: Backends) -> String {
    let known = [
        (Backends::DX12, "DirectX 12"),
        (Backends::VULKAN, "Vulkan"),
        (Backends::METAL, "Metal"),
        (Backends::GL, "OpenGL"),
        (Backends::BROWSER_WEBGPU, "WebGPU"),
        (Backends::NOOP, "no-op"),
    ];
    let names: Vec<_> = known.into_iter().filter(|(backend, _)| backends.contains(*backend)).map(|(_, name)| name).collect();
    if names.is_empty() { "the app's own instance".into() } else { names.join(", ") }
}

/// Says `title` and `body` at `place`: `show` is the message box, `stderr` the standard error.
pub(super) fn tell(place: Place, title: &str, body: &str, show: impl FnOnce(&str, &str), stderr: &mut impl Write) {
    match place {
        Place::MessageBox => show(title, body),
        Place::Stderr => {
            if let Err(why) = writeln!(stderr, "{title}\n\n{body}") {
                log::warn!("graphics: nobody could be told on stderr: {why}");
            }
        }
    }
}

/// The system's own message box; returns when the person closes it. Only [`Place::MessageBox`]
/// leads here, and that is Windows.
pub(super) fn message_box(title: &str, body: &str) {
    #[cfg(windows)]
    rfd::MessageDialog::new().set_level(rfd::MessageLevel::Error).set_title(title).set_description(body).set_buttons(rfd::MessageButtons::Ok).show();
    #[cfg(not(windows))]
    let _ = (title, body);
}
