//! Startup update prompt dialog for egui frontends.

use egui::{Align, Align2, Color32, Layout, RichText, Vec2};

use crate::app::App;
use crate::card_keys::{offer_card, result_card, with_keys};
use crate::release::Release;
use crate::updater::Status;

/// What the user chose in the startup update prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartupPromptResponse {
    /// Dialog is still open and waiting for user input.
    Pending,
    /// User chose to update and restart now.
    UpdateAndRestart,
    /// User chose to download manually via browser.
    Download,
    /// User dismissed the dialog for now (LATER, the X or Esc), or is closing the app's window.
    /// While an update installs it cancels that update (CANCEL or the X, never Esc).
    Later,
}

/// State for the startup update prompt dialog.
#[derive(Clone, Debug)]
pub struct StartupPrompt {
    pub app: &'static App,
    pub release: Release,
    pub running_version: String,
    pub is_self_updating: bool,
    pub open: bool,
    pub status_message: Option<String>,
    /// An update is downloading or installing: the prompt is the same small strip as while it
    /// [waits](Self::waiting), and its one action cancels the update.
    pub is_installing: bool,
    /// This copy can't be updated in place (its installation can't be told apart from another
    /// one), so the prompt offers the manual download alone instead of promising a restart that
    /// could never happen.
    pub download_only: bool,
    /// An update is installed (or scheduled) and waits for the app to close. The prompt is then a
    /// small strip at the bottom, not modal and with no backdrop, so the app's own dialogs (the
    /// "Unsaved Changes" its close asks) stay reachable; its one action calls the update off.
    pub waiting: bool,
    /// The system already holds this release (a Linux package another window or the system's own
    /// upgrade installed): the card offers to restart into it, nothing is downloaded.
    pub restart_only: bool,
}

impl StartupPrompt {
    /// Creates a new prompt dialog state for the given app and newly discovered release.
    pub fn new(app: &'static App, release: Release, running_version: impl Into<String>) -> Self {
        let is_self_updating = crate::self_update::is_self_updating(app);
        Self {
            app,
            release,
            running_version: running_version.into(),
            is_self_updating,
            open: true,
            status_message: None,
            is_installing: false,
            download_only: false,
            waiting: false,
            restart_only: false,
        }
    }

    /// Renders the prompt on the given egui context. The offer is a modal card, and steps aside
    /// ([`StartupPromptResponse::Later`]) when the user closes the app's window: what the app asks
    /// then must not be born under it. The keyboard is the card's alone while it is the top modal: from
    /// the pass after the first it is drawn in, no key pressed, text or paste reaches the app. While an update installs or waits nothing is asked, so the
    /// prompt is a strip in the corner and the app stays usable.
    pub fn show(&mut self, ctx: &egui::Context) -> StartupPromptResponse {
        if !self.open {
            return StartupPromptResponse::Later;
        }

        if self.waiting || self.is_installing {
            let response = self.show_strip(ctx);
            if response == StartupPromptResponse::Later {
                self.open = false;
            }
            return response;
        }

        if window_closing(ctx) {
            self.open = false;
            return StartupPromptResponse::Later;
        }

        let mut response = StartupPromptResponse::Pending;

        let pal = Palette::new(ctx, self.app);
        let Palette { is_dark, border_color, text_primary, text_muted, fill, on_fill, .. } = pal;

        let content = |ui: &mut egui::Ui| {
            ui.set_width(card_width(ctx));
            style_card(ui, &pal);
            let version_line = format!("v{} to {}", self.running_version, self.release.version_label());
            // A release the system already holds is no update to download: it only restarts.
            let pill = if self.restart_only { "RESTART" } else { "UPDATE" };
            if card_header(ui, self.app, &pal, Some(pill), &version_line) {
                response = StartupPromptResponse::Later;
            }

            ui.add_space(8.0);

            if let Some(msg) = &self.status_message {
                egui::Frame::new()
                    .fill(alert_bg(is_dark))
                    .stroke(egui::Stroke::new(1.0, ALERT_EDGE))
                    .corner_radius(egui::CornerRadius::ZERO)
                    .inner_margin(egui::Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.add(egui::Label::new(RichText::new(msg).size(12.0).color(alert_ink(is_dark))).wrap());
                    });
                ui.add_space(4.0);
            }

            let desc = if self.restart_only {
                format!("{0} {1} is already installed on this system. Restart {0} to use it.", self.app.name, self.release.version_label())
            } else {
                format!("{} {} is available with the latest features and bug fixes.", self.app.name, self.release.version_label())
            };
            // Wraps explicitly: an Area does not, and the long line would widen the card past a narrow window.
            ui.add(egui::Label::new(RichText::new(desc).size(12.5).color(text_muted)).wrap());

            ui.add_space(10.0);
            let (hairline_rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), egui::Sense::hover());
            ui.painter().hline(hairline_rect.x_range(), hairline_rect.top(), egui::Stroke::new(1.0, border_color));
            ui.add_space(8.0);

            // Footer actions: a row as tall as the buttons, everything centred in it, so the link
            // lines up with them (a plain horizontal row puts it at the top).
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.set_min_height(26.0);
                // Body text, so it reads on any card; the underline carries the accent.
                let link = ui.add(egui::Label::new(RichText::new("What's new").size(11.5).color(text_primary)).sense(egui::Sense::click()));
                link.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Link, true, "What's new"));
                let y = link.rect.bottom() - 0.5;
                ui.painter().line_segment([egui::pos2(link.rect.left(), y), egui::pos2(link.rect.right(), y)], egui::Stroke::new(1.0, fill));
                // Keyboard focus (Tab, then Enter or Space opens it): the buttons' 2 px ring.
                if link.has_focus() {
                    let ring = egui::Stroke::new(2.0, text_primary);
                    ui.painter().rect_stroke(link.rect.expand(2.0), egui::CornerRadius::ZERO, ring, egui::StrokeKind::Outside);
                }
                if link.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    ui.ctx().open_url(egui::OpenUrl::new_tab(&self.release.html_url));
                }

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    // An ambiguous copy (or one that can't update itself here) is
                    // only ever offered the manual download: the reason is the
                    // alert above, and a restart that cannot happen must not be
                    // promised beside it.
                    if self.is_self_updating && !self.download_only {
                        // The same answer either way: the update itself skips the
                        // download when the system holds the release already.
                        let label = if self.restart_only {
                            format!("RESTART TO USE {}", self.release.version_label().to_uppercase())
                        } else {
                            "UPDATE AND RESTART".to_string()
                        };
                        let update_btn = egui::Button::new(RichText::new(label).size(10.5).strong().monospace().color(on_fill))
                            .fill(fill)
                            .corner_radius(egui::CornerRadius::ZERO)
                            .min_size(Vec2::new(140.0, 26.0));
                        if ui.add(update_btn).clicked() {
                            response = StartupPromptResponse::UpdateAndRestart;
                        }
                    } else {
                        let dl_btn = egui::Button::new(RichText::new("DOWNLOAD").size(10.5).strong().monospace().color(on_fill))
                            .fill(fill)
                            .corner_radius(egui::CornerRadius::ZERO)
                            .min_size(Vec2::new(90.0, 26.0));
                        if ui.add(dl_btn).clicked() {
                            response = StartupPromptResponse::Download;
                        }
                    }

                    let later_btn = egui::Button::new(RichText::new("LATER").size(10.5).monospace().color(text_primary))
                        .corner_radius(egui::CornerRadius::ZERO)
                        .min_size(Vec2::new(65.0, 26.0));
                    if ui.add(later_btn).clicked() {
                        response = StartupPromptResponse::Later;
                    }
                });
            });
        };

        // A click outside the card is no answer: the backdrop's response is left alone.
        let escaped = with_keys(ctx, offer_card(), || modal_card(offer_card(), &pal).show(ctx, content).is_top_modal && take_escape(ctx));
        if escaped {
            response = StartupPromptResponse::Later;
        }

        if response == StartupPromptResponse::Later {
            self.open = false;
        }

        response
    }
}

impl StartupPrompt {
    /// The strip of an update under way: installing, or waiting for the app to close.
    fn show_strip(&mut self, ctx: &egui::Context) -> StartupPromptResponse {
        let mut response = StartupPromptResponse::Pending;
        let pal = Palette::new(ctx, self.app);
        let working = self.is_installing && !self.waiting;
        let (state, action, close_label) = if working {
            ("Downloading and installing update…".to_string(), "CANCEL", "Cancel the update")
        } else {
            (format!("An update is waiting for {} to close.", self.app.name), "CALL OFF", "Call off the update")
        };
        let message = self.status_message.clone().unwrap_or(state);
        // Not modal, no backdrop, as wide as its text (at most about 352), at the right and above the
        // app's bottom bar (status bar, tabs): the app's dialogs sit in the middle, its controls
        // along the edges. A window in the middle stays clear of it even when it is the lower one.
        egui::Area::new(egui::Id::unique("craft_update.waiting_strip"))
            .anchor(Align2::RIGHT_BOTTOM, Vec2::new(-12.0, -STRIP_LIFT))
            .order(egui::Order::Middle)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(pal.card_bg)
                    .stroke(egui::Stroke::new(1.0, pal.border_color))
                    .corner_radius(egui::CornerRadius::ZERO)
                    .inner_margin(egui::Margin::symmetric(12, 6))
                    .show(ui, |ui| {
                        style_card(ui, &pal);
                        ui.horizontal(|ui| {
                            if working {
                                ui.add(egui::Spinner::new().size(STRIP_SPINNER));
                            }
                            let spinner = if working { STRIP_SPINNER + ui.spacing().item_spacing.x } else { 0.0 };
                            let text_width = (ctx.content_rect().width() - 24.0 - 150.0 - spinner).clamp(80.0, STRIP_TEXT);
                            ui.scope(|ui| {
                                ui.set_max_width(text_width);
                                ui.add(egui::Label::new(RichText::new(&message).size(11.5).color(pal.text_primary)).wrap());
                            });
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                let call_off = egui::Button::new(RichText::new(action).size(10.5).monospace().color(pal.text_primary))
                                    .corner_radius(egui::CornerRadius::ZERO)
                                    .min_size(Vec2::new(80.0, 24.0));
                                let call_off = ui.add(call_off);
                                // Never Esc, not even with the focus here: the strip is in the app's
                                // Tab order, and Esc pressed out of habit would undo the update unnoticed.
                                if call_off.clicked() {
                                    response = StartupPromptResponse::Later;
                                }
                                let (rect, close) = ui.allocate_exact_size(Vec2::splat(18.0), egui::Sense::click());
                                close.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, close_label));
                                let color = if close.hovered() { pal.text_primary } else { pal.text_muted };
                                // Keyboard focus: the buttons' 2 px ring, as the card's "What's new" link.
                                if close.has_focus() {
                                    let ring = egui::Stroke::new(2.0, pal.text_primary);
                                    ui.painter().rect_stroke(rect.expand(2.0), egui::CornerRadius::ZERO, ring, egui::StrokeKind::Outside);
                                }
                                let (center, reach) = (rect.center(), 4.5);
                                let stroke = egui::Stroke::new(1.5, color);
                                ui.painter().line_segment([center + Vec2::new(-reach, -reach), center + Vec2::new(reach, reach)], stroke);
                                ui.painter().line_segment([center + Vec2::new(-reach, reach), center + Vec2::new(reach, -reach)], stroke);
                                if close.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                    response = StartupPromptResponse::Later;
                                }
                            });
                        });
                    });
            });
        response
    }
}

/// How far the strip sits above the window's bottom edge: over the suite's bottom bars
/// (status bar, tabs), which are lower than this.
const STRIP_LIFT: f32 = 48.0;
/// The widest the strip's text gets.
const STRIP_TEXT: f32 = 190.0;
/// The strip's progress indicator, as tall as a line of its text.
const STRIP_SPINNER: f32 = 14.0;

/// The card's colours for the current theme and app.
#[derive(Clone, Copy)]
struct Palette {
    is_dark: bool,
    card_bg: Color32,
    border_color: Color32,
    text_primary: Color32,
    text_muted: Color32,
    /// The app's accent.
    fill: Color32,
    /// Text on `fill`.
    on_fill: Color32,
}

impl Palette {
    fn new(ctx: &egui::Context, app: &App) -> Self {
        let is_dark = ctx.theme() == egui::Theme::Dark;
        let fill = app.accent.map_or(DEFAULT_ACCENT, |[r, g, b]| Color32::from_rgb(r, g, b));
        Self {
            is_dark,
            card_bg: if is_dark { Color32::from_rgb(26, 26, 28) } else { Color32::from_rgb(255, 255, 255) },
            border_color: if is_dark { Color32::from_rgb(52, 52, 56) } else { Color32::from_rgb(215, 215, 220) },
            text_primary: if is_dark { Color32::from_rgb(245, 245, 248) } else { Color32::from_rgb(20, 20, 25) },
            text_muted: if is_dark { Color32::from_rgb(150, 150, 160) } else { Color32::from_rgb(105, 105, 115) },
            fill,
            on_fill: ink_on(fill),
        }
    }
}

/// The dimmed window and the card on it. A modal: pointer, keyboard focus and screen readers' focus
/// stay out of the app behind (and the keys themselves: [`crate::card_keys`]).
fn modal_card(id: egui::Id, pal: &Palette) -> egui::Modal {
    egui::Modal::new(id).backdrop_color(Color32::from_black_alpha(150)).frame(
        egui::Frame::new()
            .fill(pal.card_bg)
            .stroke(egui::Stroke::new(1.0, pal.border_color))
            .corner_radius(egui::CornerRadius::ZERO)
            .inner_margin(egui::Margin::symmetric(20, 18)),
    )
}

/// Whether the user asked to close the app's window. It holds for the whole pass that brings the
/// request, so it doesn't matter whether the app handles the close before or after it draws the
/// card; but for that pass only: an app that discards it, or draws no card in it, never shows it
/// to the card, and calls [`crate::updater::Updater::dismiss_offer`] itself.
pub(crate) fn window_closing(ctx: &egui::Context) -> bool {
    ctx.input(|i| i.viewport().close_requested())
}

/// Takes an Esc pressed in this frame.
fn take_escape(ctx: &egui::Context) -> bool {
    ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
}

/// The card's content width: 400, but never wider than the window minus the card's own margins and stroke
/// (42) and a gutter on each side, so in a narrow window (the suite's minimum is 340) the X stays inside.
fn card_width(ctx: &egui::Context) -> f32 {
    (ctx.content_rect().width() - 58.0).clamp(200.0, 400.0)
}

/// The host app's widget style isn't ours to rely on (a light theme's hover can be dark under
/// this card's dark text), so the card's buttons get their own states.
fn style_card(ui: &mut egui::Ui, pal: &Palette) {
    let widgets = &mut ui.visuals_mut().widgets;
    let (hover_bg, press_bg) = button_states(pal.is_dark);
    for (state, bg) in [(&mut widgets.inactive, pal.card_bg), (&mut widgets.hovered, hover_bg), (&mut widgets.active, press_bg)] {
        state.weak_bg_fill = bg;
        state.bg_fill = bg;
        state.bg_stroke = egui::Stroke::new(1.0, pal.border_color);
    }
    // egui draws a focused button (and a pressed one) in the active state: its border is
    // the focus ring, in the body text colour so it shows on the card and around a fill.
    widgets.active.bg_stroke = egui::Stroke::new(2.0, pal.text_primary);
    ui.spacing_mut().item_spacing = Vec2::new(8.0, 6.0);
}

/// Header row: app icon (or its initial in a badge), name, developer, `second_line` and a close
/// button. `pill` adds a chip ("UPDATE", "RESTART"). True when the close button was clicked.
fn card_header(ui: &mut egui::Ui, app: &App, pal: &Palette, pill: Option<&str>, second_line: &str) -> bool {
    let Palette { text_primary, text_muted, fill, on_fill, .. } = *pal;
    let mut closed = false;
    ui.horizontal(|ui| {
        let (badge_rect, _) = ui.allocate_exact_size(Vec2::new(34.0, 34.0), egui::Sense::hover());
        if let Some(icon) = icon_texture(ui.ctx(), app) {
            let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
            ui.painter().image(icon.id(), badge_rect, uv, Color32::WHITE);
        } else {
            ui.painter().rect_filled(badge_rect, egui::CornerRadius::ZERO, fill);
            let initial = app.name.chars().next().map(|c| c.to_string()).unwrap_or_else(|| "A".to_string());
            ui.painter().text(badge_rect.center(), Align2::CENTER_CENTER, initial, egui::FontId::monospace(18.0), on_fill);
        }

        ui.add_space(4.0);

        // The text gets what the close button leaves, and its first line wraps: "<name> by <developer> UPDATE" on
        // one line would widen the card past a narrow window.
        let text_width = (ui.available_width() - 26.0).max(80.0);
        ui.allocate_ui_with_layout(Vec2::new(text_width, 34.0), Layout::top_down(Align::Min), |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(app.name).size(15.0).strong().color(text_primary));
                ui.label(RichText::new(format!("by {}", app.developer)).size(11.5).color(text_muted));
                if let Some(pill) = pill {
                    // A chip, not accent-coloured text: small accent text misses WCAG's 4.5:1 for
                    // several apps (PdfCraft's red on the dark card, amber on the light one).
                    egui::Frame::new().fill(fill).inner_margin(egui::Margin::symmetric(4, 1)).show(ui, |ui| {
                        ui.label(RichText::new(pill).size(10.0).monospace().color(on_fill));
                    });
                }
            });
            // ASCII only, like the rest of the card: an app whose fonts lack a glyph may panic
            // instead of drawing a box, and the startup prompt shows up unasked.
            ui.label(RichText::new(second_line).size(11.0).monospace().color(text_muted));
        });

        ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
            // Two strokes, not a "✕" glyph: none of the bundled faces has U+2715.
            let (rect, close) = ui.allocate_exact_size(Vec2::splat(18.0), egui::Sense::click());
            close.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Close"));
            let color = if close.hovered() { text_primary } else { text_muted };
            let (center, reach) = (rect.center(), 4.5);
            let stroke = egui::Stroke::new(1.5, color);
            ui.painter().line_segment([center + Vec2::new(-reach, -reach), center + Vec2::new(reach, reach)], stroke);
            ui.painter().line_segment([center + Vec2::new(-reach, reach), center + Vec2::new(reach, -reach)], stroke);
            if close.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                closed = true;
            }
        });
    });
    closed
}

/// What the user chose in the result dialog of a manual update check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckResultResponse {
    /// Dialog is still open and waiting for user input.
    None,
    /// OK, the close button, Esc or a click outside: the app stops showing the dialog.
    Close,
    /// Failed state only: the app starts another requested check.
    CheckAgain,
}

/// The result of a manual "Check for Updates", in the same card as [`StartupPrompt`]: a spinner
/// while checking, "newest version" when up to date, the error and a retry when it failed.
///
/// An app shows it while a requested check is in view: open it when the user starts a check
/// (`Updater::check_now`), call [`show`](Self::show) every frame with `updater.status()` until it
/// returns [`CheckResultResponse::Close`], then stop calling it. On
/// [`CheckResultResponse::CheckAgain`] start another requested check and keep showing it. An
/// available update goes to [`StartupPrompt`] instead; the app closes this dialog when the prompt opens.
#[derive(Clone, Copy, Debug)]
pub struct CheckResultDialog {
    app: &'static App,
    running_version: &'static str,
}

impl CheckResultDialog {
    /// A dialog for `app`, which is running `running_version`.
    pub fn new(app: &'static App, running_version: &'static str) -> Self {
        Self { app, running_version }
    }

    /// Draws the modal card for `status` and returns what the user chose. [`Status::Idle`] draws
    /// nothing and returns [`CheckResultResponse::None`]. The keyboard is the card's alone, as with
    /// [`StartupPrompt::show`].
    pub fn show(&self, ctx: &egui::Context, status: &Status) -> CheckResultResponse {
        if matches!(status, Status::Idle) {
            return CheckResultResponse::None;
        }
        if window_closing(ctx) {
            return CheckResultResponse::Close;
        }
        let mut response = CheckResultResponse::None;

        let pal = Palette::new(ctx, self.app);
        let Palette { border_color, text_primary, text_muted, fill, on_fill, .. } = pal;
        let content = |ui: &mut egui::Ui| {
            ui.set_width(card_width(ctx));
            style_card(ui, &pal);
            if card_header(ui, self.app, &pal, None, &format!("v{}", self.running_version)) {
                response = CheckResultResponse::Close;
            }
            ui.add_space(8.0);

            match status {
                Status::Checking => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(RichText::new("Checking for updates…").size(12.5).color(text_primary));
                    });
                }
                Status::UpToDate => {
                    let text = format!("{} {} is the newest version available.", self.app.name, self.running_version);
                    ui.label(RichText::new(text).size(12.5).color(text_muted));
                }
                Status::Failed(error) => {
                    ui.label(RichText::new("Could not check for updates.").size(12.5).strong().color(alert_ink(pal.is_dark)));
                    ui.add(egui::Label::new(RichText::new(error).size(12.0).color(text_muted)).selectable(true));
                    ui.label(RichText::new(format!("All releases are listed at {}", self.app.releases_url())).size(11.5).color(text_muted));
                }
                Status::Idle => {}
            }
            if !matches!(status, Status::Checking) {
                // Where the answer came from, quietly: a renamed or moved app shows which repository it asks.
                ui.add_space(4.0);
                ui.label(RichText::new(format!("Checked {}", self.app.repo_url().trim_start_matches("https://"))).size(10.5).color(text_muted));
            }

            if !matches!(status, Status::Checking) {
                ui.add_space(10.0);
                let (hairline_rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), egui::Sense::hover());
                ui.painter().hline(hairline_rect.x_range(), hairline_rect.top(), egui::Stroke::new(1.0, border_color));
                ui.add_space(8.0);
                // A row of the buttons' height: a bare right-to-left layout here would take the
                // whole height left on the screen and stretch the card to it.
                let row = Vec2::new(ui.available_width(), 26.0);
                ui.allocate_ui_with_layout(row, Layout::right_to_left(Align::Center), |ui| {
                    let ok = egui::Button::new(RichText::new("OK").size(10.5).strong().monospace().color(on_fill))
                        .fill(fill)
                        .corner_radius(egui::CornerRadius::ZERO)
                        .min_size(Vec2::new(65.0, 26.0));
                    if ui.add(ok).clicked() {
                        response = CheckResultResponse::Close;
                    }
                    if matches!(status, Status::Failed(_)) {
                        let again = egui::Button::new(RichText::new("CHECK AGAIN").size(10.5).monospace().color(text_primary))
                            .corner_radius(egui::CornerRadius::ZERO)
                            .min_size(Vec2::new(100.0, 26.0));
                        if ui.add(again).clicked() {
                            response = CheckResultResponse::CheckAgain;
                        }
                    }
                });
            }
        };
        let closed = with_keys(ctx, result_card(), || {
            let card = modal_card(result_card(), &pal).show(ctx, content);
            card.backdrop_response.clicked() || (card.is_top_modal && take_escape(ctx))
        });
        if closed {
            response = CheckResultResponse::Close;
        }
        response
    }
}

/// Backgrounds of an unfilled button (LATER, CANCEL) when hovered and when pressed: a step from
/// the card, so its text keeps the contrast it has at rest.
fn button_states(is_dark: bool) -> (Color32, Color32) {
    if is_dark {
        (Color32::from_rgb(44, 44, 48), Color32::from_rgb(58, 58, 64))
    } else {
        (Color32::from_rgb(236, 236, 241), Color32::from_rgb(222, 222, 230))
    }
}

/// The alert's edge: the suite's orange, which as text on the alert's own background reads at only 3.3:1 (light)
/// and 4.4:1 (dark).
const ALERT_EDGE: Color32 = Color32::from_rgb(225, 95, 30);

/// The alert's background.
fn alert_bg(is_dark: bool) -> Color32 {
    if is_dark { Color32::from_rgb(50, 30, 20) } else { Color32::from_rgb(255, 242, 235) }
}

/// Alert text: the orange darkened (light) or lightened (dark) to reach WCAG AA (4.5:1) on the alert and on the card.
fn alert_ink(is_dark: bool) -> Color32 {
    if is_dark { Color32::from_rgb(240, 120, 60) } else { Color32::from_rgb(180, 70, 15) }
}

/// The prompt's blue for an app that names no accent ([`App::accent`]).
const DEFAULT_ACCENT: Color32 = Color32::from_rgb(52, 120, 246);

/// WCAG relative luminance of `c`: 0 for black to 1 for white.
fn luminance(c: Color32) -> f32 {
    let channel = |v: u8| {
        let v = f32::from(v) / 255.0;
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * channel(c.r()) + 0.7152 * channel(c.g()) + 0.0722 * channel(c.b())
}

/// WCAG contrast ratio of two colours: 1 (none) to 21 (black on white).
fn contrast(a: Color32, b: Color32) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// Text for a label on `fill`: white or black, whichever contrasts more. Every Craft app accent
/// then reaches WCAG AA's 4.5:1 for the prompt's small labels (5:1 at the least).
fn ink_on(fill: Color32) -> Color32 {
    if contrast(fill, Color32::WHITE) >= contrast(fill, Color32::BLACK) { Color32::WHITE } else { Color32::BLACK }
}

/// The largest icon the prompt decodes, a side; app icons are 128 px.
#[cfg(feature = "icons")]
const ICON_MAX_SIDE: u32 = 1024;

/// `app`'s icon as a texture, decoded once per context and app; `None` when the app has none or
/// it doesn't decode, and the prompt shows the app's initial instead.
#[cfg(not(feature = "icons"))]
fn icon_texture(_ctx: &egui::Context, _app: &App) -> Option<egui::TextureHandle> {
    None
}

/// `app`'s icon as a texture, decoded once per context and app; `None` when the app has none or
/// it doesn't decode, and the prompt shows the app's initial instead.
#[cfg(feature = "icons")]
fn icon_texture(ctx: &egui::Context, app: &App) -> Option<egui::TextureHandle> {
    let png = app.icon_png?;
    let id = egui::Id::unique(("craft_update.icon", app.id));
    if let Some(cached) = ctx.data(|d| d.get_temp::<Option<egui::TextureHandle>>(id)) {
        return cached;
    }
    // The renderer's own limit too: load_texture panics (debug) on a texture larger than it takes.
    let max_side = u32::try_from(ctx.input(|i| i.max_texture_side)).unwrap_or(u32::MAX).min(ICON_MAX_SIDE);
    let texture =
        decode_icon(png, max_side).map(|image| ctx.load_texture(format!("craft_update.icon.{}", app.id), image, egui::TextureOptions::LINEAR));
    ctx.data_mut(|d| d.insert_temp(id, texture.clone()));
    texture
}

/// A PNG as an RGBA image, or `None` when it doesn't decode or is over `max_side` a side.
#[cfg(feature = "icons")]
fn decode_icon(png: &[u8], max_side: u32) -> Option<egui::ColorImage> {
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(png), image::ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(max_side);
    limits.max_image_height = Some(max_side);
    reader.limits(limits);
    let rgba = reader.decode().ok()?.to_rgba8();
    let size = [usize::try_from(rgba.width()).ok()?, usize::try_from(rgba.height()).ok()?];
    Some(egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::suite::PHOTOCRAFT;
    use egui::{Context, Event, FullOutput, Key, Modifiers, RawInput, Rect};

    const DARK_CARD: Color32 = Color32::from_rgb(26, 26, 28);
    const DARK_STATUS: Color32 = Color32::from_rgb(50, 30, 20);

    fn screen() -> Rect {
        Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(640.0, 480.0))
    }

    /// A dark, animation-free context so a single frame paints final (unfaded) colors.
    fn dark_context() -> Context {
        let ctx = Context::default();
        ctx.set_theme(egui::ThemePreference::Dark);
        ctx.global_style_mut(|style| style.animation_time = 0.0);
        ctx
    }

    /// A prompt in a known installation mode, without probing the host for a real install.
    fn prompt_for(is_self_updating: bool) -> StartupPrompt {
        let release = Release { version: crate::version::parse("0.2.0"), tag: "v0.2.0".to_string(), ..Release::default() };
        StartupPrompt {
            app: &PHOTOCRAFT,
            release,
            running_version: "0.1.0".to_string(),
            is_self_updating,
            open: true,
            status_message: None,
            is_installing: false,
            download_only: false,
            waiting: false,
            restart_only: false,
        }
    }

    fn frame(ctx: &Context, prompt: &mut StartupPrompt, events: Vec<Event>) -> (StartupPromptResponse, FullOutput) {
        frame_in(ctx, prompt, events, screen())
    }

    fn frame_in(ctx: &Context, prompt: &mut StartupPrompt, events: Vec<Event>, screen: Rect) -> (StartupPromptResponse, FullOutput) {
        let mut response = StartupPromptResponse::Pending;
        let mut output = ctx.run_ui(RawInput { screen_rect: Some(screen), events, ..RawInput::default() }, |ui| {
            response = prompt.show(ui.ctx());
        });
        output.textures_delta.clear(); // Headless test: no renderer consumes the font atlas.
        (response, output)
    }

    fn collect_text(shape: &egui::Shape, out: &mut Vec<String>) {
        match shape {
            egui::Shape::Vec(shapes) => {
                for shape in shapes {
                    collect_text(shape, out);
                }
            }
            egui::Shape::Text(text) => out.push(text.galley.text().to_owned()),
            _ => {}
        }
    }

    /// Every string the frame actually painted, one per line.
    fn painted_text(output: &FullOutput) -> String {
        let mut texts = Vec::new();
        for clipped in &output.shapes {
            collect_text(&clipped.shape, &mut texts);
        }
        texts.join("\n")
    }

    /// The rectangle fills painted this frame, so the card and alert surfaces can be told apart.
    fn rect_fills(output: &FullOutput) -> Vec<(Rect, Color32)> {
        fn collect(shape: &egui::Shape, out: &mut Vec<(Rect, Color32)>) {
            match shape {
                egui::Shape::Vec(shapes) => {
                    for shape in shapes {
                        collect(shape, out);
                    }
                }
                egui::Shape::Rect(rect) => out.push((rect.rect, rect.fill)),
                _ => {}
            }
        }
        let mut fills = Vec::new();
        for clipped in &output.shapes {
            collect(&clipped.shape, &mut fills);
        }
        fills
    }

    /// A `width` x `height` PNG of one opaque color.
    #[cfg(feature = "icons")]
    fn png(width: u32, height: u32, color: [u8; 4]) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(width, height, image::Rgba(color)).write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    /// The textured meshes painted this frame (the app icon; text is drawn as `Shape::Text`).
    #[cfg(feature = "icons")]
    fn textured_meshes(output: &FullOutput) -> Vec<egui::TextureId> {
        fn collect(shape: &egui::Shape, out: &mut Vec<egui::TextureId>) {
            match shape {
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| collect(s, out)),
                egui::Shape::Mesh(mesh) if mesh.texture_id != egui::TextureId::default() => out.push(mesh.texture_id),
                _ => {}
            }
        }
        let mut ids = Vec::new();
        for clipped in &output.shapes {
            collect(&clipped.shape, &mut ids);
        }
        ids
    }

    #[cfg(feature = "icons")]
    #[test]
    fn icons_decode_and_bad_ones_are_refused() {
        let image = decode_icon(&png(3, 2, [10, 20, 30, 255]), ICON_MAX_SIDE).unwrap();
        assert_eq!(image.size, [3, 2]);
        assert_eq!(image.pixels[0], Color32::from_rgb(10, 20, 30));
        assert!(decode_icon(b"\x89PNG\r\n\x1a\nnot really", ICON_MAX_SIDE).is_none(), "a corrupt PNG must not decode");
        assert!(decode_icon(&png(ICON_MAX_SIDE + 1, 1, [0, 0, 0, 255]), ICON_MAX_SIDE).is_none(), "an oversized icon must not decode");
        // A renderer that takes smaller textures than the icon: no texture, so the initial is shown.
        assert!(decode_icon(&png(3, 2, [0, 0, 0, 255]), 2).is_none(), "an icon over the renderer's limit must not decode");
    }

    #[cfg(feature = "icons")]
    #[test]
    fn prompt_shows_the_app_icon_or_else_its_initial() {
        static ICON_APP: std::sync::OnceLock<App> = std::sync::OnceLock::new();
        let icon_png: &'static [u8] = Box::leak(png(128, 128, [200, 40, 40, 255]).into_boxed_slice());
        let with_icon: &'static App = ICON_APP.get_or_init(|| App { icon_png: Some(icon_png), ..PHOTOCRAFT });
        let ctx = dark_context();
        let mut prompt = StartupPrompt { app: with_icon, ..prompt_for(false) };
        frame(&ctx, &mut prompt, Vec::new());
        let (_, output) = frame(&ctx, &mut prompt, Vec::new());
        assert_eq!(textured_meshes(&output).len(), 1, "the app icon is drawn");
        let badge = rect_fills(&output).iter().any(|(rect, fill)| *fill == DEFAULT_ACCENT && rect.width() == 34.0);
        assert!(!badge, "no letter badge beside the icon");
        assert!(!painted_text(&output).lines().any(|l| l == "P"), "no initial beside the icon");

        // No icon (or one that won't decode): the initial in the accent badge, as before.
        let ctx = dark_context();
        let mut prompt = prompt_for(false);
        frame(&ctx, &mut prompt, Vec::new());
        let (_, output) = frame(&ctx, &mut prompt, Vec::new());
        assert!(textured_meshes(&output).is_empty());
        assert!(painted_text(&output).lines().any(|l| l == "P"), "the initial stands in for a missing icon");
    }

    #[test]
    fn an_apps_accent_fills_the_buttons_with_readable_text() {
        // An amber accent: its buttons take it, with black text (white is under 3:1 on it).
        static AMBER: std::sync::OnceLock<App> = std::sync::OnceLock::new();
        let amber: &'static App = AMBER.get_or_init(|| App { accent: Some([0xf2, 0xa5, 0x16]), ..PHOTOCRAFT });
        let ctx = dark_context();
        let mut prompt = StartupPrompt { app: amber, ..prompt_for(false) };
        frame(&ctx, &mut prompt, Vec::new());
        let (_, output) = frame(&ctx, &mut prompt, Vec::new());
        let fill = Color32::from_rgb(0xf2, 0xa5, 0x16);
        assert!(rect_fills(&output).iter().any(|(_, f)| *f == fill), "the accent fills the button and badge");
        assert!(!rect_fills(&output).iter().any(|(_, f)| *f == DEFAULT_ACCENT), "no default blue beside an accent");
        assert_eq!(ink_on(fill), Color32::BLACK);
        // Whichever of white and black contrasts more: black on the default blue, white on
        // WordCraft's deeper blue and PdfCraft's red.
        assert_eq!(ink_on(DEFAULT_ACCENT), Color32::BLACK);
        assert_eq!(ink_on(Color32::from_rgb(0x3f, 0x5f, 0xe0)), Color32::WHITE);
        assert_eq!(ink_on(Color32::from_rgb(0xb7, 0x02, 0x28)), Color32::WHITE);
        // The accent underlines "What's new" (whose text is the body colour).
        let underlined = line_strokes(&output).contains(&fill);
        assert!(underlined, "the link's underline takes the accent");
        assert!((contrast(Color32::BLACK, Color32::WHITE) - 21.0).abs() < 0.01);
    }

    #[test]
    fn hovering_later_uses_the_prompts_own_background_not_the_hosts() {
        // A host whose light theme hovers in black: LATER's dark text would vanish on it.
        let ctx = Context::default();
        ctx.set_theme(egui::ThemePreference::Light);
        ctx.global_style_mut(|style| {
            style.animation_time = 0.0;
            style.visuals.widgets.hovered.weak_bg_fill = Color32::BLACK;
            style.visuals.widgets.hovered.bg_fill = Color32::BLACK;
        });
        let mut prompt = prompt_for(false);
        frame(&ctx, &mut prompt, Vec::new());
        let (_, output) = frame(&ctx, &mut prompt, Vec::new());
        let later = text_pos(&output, "LATER").expect("LATER is painted");
        frame(&ctx, &mut prompt, vec![Event::PointerMoved(later)]);
        let (_, hovered) = frame(&ctx, &mut prompt, vec![Event::PointerMoved(later)]);
        let fills = rect_fills(&hovered);
        assert!(fills.iter().any(|(r, f)| *f == button_states(false).0 && r.contains(later)), "LATER hovers in the prompt's grey: {fills:?}");
        assert!(!fills.iter().any(|(r, f)| *f == Color32::BLACK && r.contains(later)), "not in the host's black");
    }

    /// The strokes of the rectangles painted this frame, with each rectangle.
    fn rect_strokes(output: &FullOutput) -> Vec<(Rect, egui::Stroke)> {
        fn collect(shape: &egui::Shape, out: &mut Vec<(Rect, egui::Stroke)>) {
            match shape {
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| collect(s, out)),
                egui::Shape::Rect(rect) => out.push((rect.rect, rect.stroke)),
                _ => {}
            }
        }
        let mut strokes = Vec::new();
        for clipped in &output.shapes {
            collect(&clipped.shape, &mut strokes);
        }
        strokes
    }

    #[test]
    fn a_pressed_or_focused_button_shows_a_ring() {
        // Focus and a press both draw the active state; its 2 px ring must show on LATER (whose
        // border used to be fixed) and on the filled DOWNLOAD.
        for label in ["LATER", "DOWNLOAD"] {
            let ctx = dark_context();
            let mut prompt = prompt_for(false);
            frame(&ctx, &mut prompt, Vec::new());
            let (_, output) = frame(&ctx, &mut prompt, Vec::new());
            let at = text_pos(&output, label).expect("the button is painted");
            let down = Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE };
            frame(&ctx, &mut prompt, vec![Event::PointerMoved(at)]);
            let (_, pressed) = frame(&ctx, &mut prompt, vec![down]);
            let ring = rect_strokes(&pressed).iter().any(|(r, s)| r.contains(at) && s.width == 2.0 && s.color == Color32::from_rgb(245, 245, 248));
            assert!(ring, "{label} shows the focus ring while pressed");
        }
    }

    #[test]
    fn a_focused_whats_new_link_shows_a_ring() {
        let ctx = dark_context();
        let mut prompt = prompt_for(false);
        frame(&ctx, &mut prompt, Vec::new());
        let (_, output) = frame(&ctx, &mut prompt, Vec::new());
        let link = text_pos(&output, "What's new").expect("the link is painted");
        let tab = Event::Key { key: Key::Tab, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE };
        let ringed = (0..8).any(|_| {
            let (_, out) = frame(&ctx, &mut prompt, vec![tab.clone()]);
            rect_strokes(&out).iter().any(|(r, s)| r.contains(link) && s.width == 2.0 && s.color == Color32::from_rgb(245, 245, 248))
        });
        assert!(ringed, "tabbing to the link shows the focus ring");
    }

    #[test]
    fn whats_new_lines_up_with_the_buttons() {
        let ctx = dark_context();
        let mut prompt = prompt_for(false);
        frame(&ctx, &mut prompt, Vec::new());
        let (_, output) = frame(&ctx, &mut prompt, Vec::new());
        let link = text_pos(&output, "What's new").expect("the link is painted");
        let button = text_pos(&output, "DOWNLOAD").expect("the button is painted");
        assert!((link.y - button.y).abs() <= 1.0, "link centred at {} but the button at {}", link.y, button.y);
    }

    /// In the suite's narrowest window (340) the whole card, its X included, stays inside the window.
    #[test]
    fn the_prompt_fits_a_narrow_window() {
        let ctx = dark_context();
        let mut prompt = prompt_for(false);
        let narrow = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(340.0, 480.0));
        frame_in(&ctx, &mut prompt, Vec::new(), narrow);
        let (_, output) = frame_in(&ctx, &mut prompt, Vec::new(), narrow);
        // Every painted shape (text, buttons, the X), not just the card: a line that does not wrap widens the
        // card and pushes the buttons out. The full-window backdrop is the one shape as wide as the window.
        for clipped in &output.shapes {
            let rect = clipped.shape.visual_bounding_rect();
            if rect.is_finite() && rect.width() < 340.0 {
                assert!(rect.min.x >= 0.0 && rect.max.x <= 340.0, "{rect:?} leaves the 340 pt window");
            }
        }
        let download = text_pos(&output, "DOWNLOAD").expect("the buttons are painted");
        assert!(download.x < 340.0);
    }

    #[test]
    fn clicking_download_answers_download() {
        let ctx = dark_context();
        let mut prompt = prompt_for(false);
        frame(&ctx, &mut prompt, Vec::new());
        let (_, output) = frame(&ctx, &mut prompt, Vec::new());
        let at = text_pos(&output, "DOWNLOAD").expect("DOWNLOAD is painted");
        let button = |pressed| Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        frame(&ctx, &mut prompt, vec![Event::PointerMoved(at)]);
        frame(&ctx, &mut prompt, vec![button(true)]);
        let (response, _) = frame(&ctx, &mut prompt, vec![button(false)]);
        assert_eq!(response, StartupPromptResponse::Download);
    }

    /// The colours of the line segments painted this frame.
    fn line_strokes(output: &FullOutput) -> Vec<Color32> {
        fn collect(shape: &egui::Shape, out: &mut Vec<Color32>) {
            match shape {
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| collect(s, out)),
                egui::Shape::LineSegment { stroke, .. } => out.push(stroke.color),
                _ => {}
            }
        }
        let mut colors = Vec::new();
        for clipped in &output.shapes {
            collect(&clipped.shape, &mut colors);
        }
        colors
    }

    #[test]
    fn every_craft_accent_reaches_aa_for_its_labels() {
        // The 13 apps' accents (as ArtCraft Launcher shows them, PdfCraft's new red) and the default.
        let accents = [
            0x2f7bf5, 0xe8573f, 0x8b5cf6, 0xf2a516, 0xb70228, 0xe0368f, 0x7bb51c, 0x02da96, 0x3f5fe0, 0x1fa5c9, 0xf07a1e, 0x3ea6e8, 0x1f9d55,
            0x3478f6,
        ];
        for hex in accents {
            let fill = Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8);
            let ratio = contrast(fill, ink_on(fill));
            assert!(ratio >= 4.5, "#{hex:06x}: {ratio:.2}:1");
        }
    }

    /// Where the frame painted `text` (inside its galley, so a pointer there is over it).
    fn text_pos(output: &FullOutput, text: &str) -> Option<egui::Pos2> {
        fn find(shape: &egui::Shape, text: &str) -> Option<egui::Pos2> {
            match shape {
                egui::Shape::Vec(shapes) => shapes.iter().find_map(|s| find(s, text)),
                egui::Shape::Text(t) if t.galley.text() == text => Some(t.pos + t.galley.rect.center().to_vec2()),
                _ => None,
            }
        }
        output.shapes.iter().find_map(|c| find(&c.shape, text))
    }

    #[test]
    fn the_prompt_names_the_developer() {
        let ctx = dark_context();
        let mut prompt = prompt_for(false);
        frame(&ctx, &mut prompt, Vec::new());
        let (_, output) = frame(&ctx, &mut prompt, Vec::new());
        assert!(painted_text(&output).lines().any(|l| l == "by Styx Studios"), "every suite app is Styx Studios' by default");

        // An app can name its own developer.
        static OTHER: std::sync::OnceLock<App> = std::sync::OnceLock::new();
        let other: &'static App = OTHER.get_or_init(|| App { developer: "Someone Else", ..PHOTOCRAFT });
        let ctx = dark_context();
        let mut prompt = StartupPrompt { app: other, ..prompt_for(false) };
        frame(&ctx, &mut prompt, Vec::new());
        let (_, output) = frame(&ctx, &mut prompt, Vec::new());
        let painted = painted_text(&output);
        assert!(painted.lines().any(|l| l == "by Someone Else") && !painted.contains("by Styx Studios"), "{painted}");
    }

    #[test]
    fn creates_startup_prompt_dialog() {
        let release = Release { version: crate::version::parse("0.2.0"), tag: "v0.2.0".to_string(), ..Release::default() };
        let prompt = StartupPrompt::new(&PHOTOCRAFT, release, "0.1.0");
        assert_eq!(prompt.app.name, "PhotoCraft");
        assert_eq!(prompt.running_version, "0.1.0");
        assert!(prompt.open);
    }

    #[test]
    fn download_prompt_paints_card_actions_and_stays_pending() {
        let ctx = dark_context();
        let mut prompt = prompt_for(false);
        // A new Area first measures itself invisibly; inspect the following visible frame.
        let (sizing, _) = frame(&ctx, &mut prompt, Vec::new());
        assert_eq!(sizing, StartupPromptResponse::Pending);
        let (response, output) = frame(&ctx, &mut prompt, Vec::new());
        assert_eq!(response, StartupPromptResponse::Pending);
        assert!(prompt.open);
        let painted = painted_text(&output);
        for expected in [
            "PhotoCraft",
            "UPDATE",
            "v0.1.0 to 0.2.0",
            "PhotoCraft 0.2.0 is available with the latest features and bug fixes.",
            "What's new",
            "DOWNLOAD",
            "LATER",
        ] {
            assert!(painted.contains(expected), "missing {expected:?} in painted text {painted:?}");
        }
        assert!(!painted.contains("UPDATE AND RESTART"), "download branch must not offer the self-update button: {painted:?}");
        // No glyph that a font might lack: apps that panic on a missing glyph would take the prompt down (#343).
        assert!(painted.is_ascii(), "the prompt paints a non-ASCII character: {painted:?}");
        let fills = rect_fills(&output);
        let backdrop = fills.iter().any(|(rect, fill)| *fill == Color32::from_black_alpha(150) && rect.size() == screen().size());
        assert!(backdrop, "modal backdrop missing: {fills:?}");
        let card = fills.iter().any(|(_, fill)| *fill == DARK_CARD);
        assert!(card, "dialog card missing: {fills:?}");
    }

    #[test]
    fn self_updating_prompt_offers_update_and_restart() {
        let ctx = dark_context();
        let mut prompt = prompt_for(true);
        // A new Area first measures itself invisibly; inspect the following visible frame.
        let (sizing, _) = frame(&ctx, &mut prompt, Vec::new());
        assert_eq!(sizing, StartupPromptResponse::Pending);
        let (response, output) = frame(&ctx, &mut prompt, Vec::new());
        assert_eq!(response, StartupPromptResponse::Pending);
        assert!(prompt.open);
        let painted = painted_text(&output);
        assert!(painted.contains("UPDATE AND RESTART"), "self-update button missing: {painted:?}");
        assert!(painted.contains("LATER"), "dismiss button missing: {painted:?}");
        assert!(!painted.contains("DOWNLOAD"), "self-updating copy must not offer the manual download button: {painted:?}");
        let card = rect_fills(&output).iter().any(|(_, fill)| *fill == DARK_CARD);
        assert!(card, "dialog card missing");
    }

    #[test]
    fn a_release_already_installed_is_offered_as_a_restart() {
        let ctx = dark_context();
        let mut prompt = prompt_for(true);
        prompt.restart_only = true;
        let (sizing, _) = frame(&ctx, &mut prompt, Vec::new());
        assert_eq!(sizing, StartupPromptResponse::Pending);
        let (_, output) = frame(&ctx, &mut prompt, Vec::new());
        let painted = painted_text(&output);
        let label = format!("RESTART TO USE {}", prompt.release.version_label().to_uppercase());
        for expected in [label.as_str(), "already installed", "LATER", "RESTART"] {
            assert!(painted.contains(expected), "missing {expected:?} in painted text {painted:?}");
        }
        assert!(!painted.contains("UPDATE"), "an installed release must not be offered as an update: {painted:?}");
    }

    #[test]
    fn an_ambiguous_copy_offers_only_the_download() {
        let ctx = dark_context();
        let mut prompt = prompt_for(true);
        // What `msi_copy` answers when the copy can't be told apart, and the prompt reports.
        prompt.status_message =
            Some("Windows lists this app's installation more than once or not at all, so it can't tell which copy to update. Use the app's installer instead.".to_string());
        prompt.download_only = true;
        // A new Area first measures itself invisibly; inspect the following visible frame.
        let (sizing, _) = frame(&ctx, &mut prompt, Vec::new());
        assert_eq!(sizing, StartupPromptResponse::Pending);
        let (response, output) = frame(&ctx, &mut prompt, Vec::new());
        assert_eq!(response, StartupPromptResponse::Pending);
        let painted = painted_text(&output);
        for expected in ["DOWNLOAD", "LATER", "more than once or not at all"] {
            assert!(painted.contains(expected), "missing {expected:?} in painted text {painted:?}");
        }
        assert!(
            !painted.contains("UPDATE AND RESTART"),
            "an installation it cannot tell apart must not offer the restart beside the reason: {painted:?}"
        );
    }

    #[test]
    fn clicking_download_on_an_ambiguous_copy_answers_download() {
        let ctx = dark_context();
        let mut prompt = prompt_for(true);
        prompt.download_only = true;
        frame(&ctx, &mut prompt, Vec::new());
        let (_, output) = frame(&ctx, &mut prompt, Vec::new());
        let at = text_pos(&output, "DOWNLOAD").expect("DOWNLOAD is painted");
        let button = |pressed| Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        frame(&ctx, &mut prompt, vec![Event::PointerMoved(at)]);
        frame(&ctx, &mut prompt, vec![button(true)]);
        let (response, _) = frame(&ctx, &mut prompt, vec![button(false)]);
        assert_eq!(response, StartupPromptResponse::Download);
    }

    #[cfg(feature = "icons")]
    #[test]
    fn every_suite_app_that_is_ours_carries_its_own_icon() {
        let mut seen = 0;
        for app in crate::suite::SUITE.iter().filter(|app| app.repo.starts_with("Styx-Studios/")) {
            let png = app.icon_png.unwrap_or_else(|| panic!("{} carries no icon", app.name));
            let image = decode_icon(png, ICON_MAX_SIDE).unwrap_or_else(|| panic!("{}'s icon does not decode", app.name));
            assert_eq!(image.size, [128, 128], "{}'s icon is not 128 px", app.name);
            seen += 1;
        }
        // The loop checks each app; this only guards against a filter that matches none.
        assert!(seen > 0, "the catalog lists the suite's own apps");
    }

    /// The strip of an update that installs: what it does and CANCEL, in the corner, inside the
    /// suite's narrowest window too, and nothing of the offer.
    #[test]
    fn an_installing_update_is_a_strip_with_cancel() {
        let mut prompt = prompt_for(true);
        prompt.is_installing = true;
        for window in [screen(), Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(340.0, 480.0))] {
            let ctx = dark_context();
            // A new Area first measures itself invisibly; inspect the following visible frame.
            frame_in(&ctx, &mut prompt, Vec::new(), window);
            let (response, output) = frame_in(&ctx, &mut prompt, Vec::new(), window);
            assert_eq!(response, StartupPromptResponse::Pending);
            let painted = painted_text(&output);
            assert!(painted.contains("Downloading and installing update…") && painted.contains("CANCEL"), "{painted}");
            for absent in ["LATER", "DOWNLOAD", "UPDATE AND RESTART", "CALL OFF", "What's new"] {
                assert!(!painted.contains(absent), "unexpected {absent:?} while installing: {painted:?}");
            }
            let strip = rect_fills(&output).into_iter().map(|(r, _)| r).max_by(|a, b| a.area().total_cmp(&b.area())).expect("the strip");
            assert!(strip.width() <= 360.0 && strip.min.x >= 0.0 && strip.max.x <= window.max.x, "{strip:?} in {window:?}");
            assert!(strip.min.y > window.center().y + 100.0 && strip.max.y <= window.max.y - 40.0, "{strip:?} isn't in the corner of {window:?}");
        }
        // What the updater has to say takes the place of the usual sentence.
        prompt.status_message = Some("Nearly there".into());
        let ctx = dark_context();
        frame(&ctx, &mut prompt, Vec::new());
        assert!(painted_text(&frame(&ctx, &mut prompt, Vec::new()).1).contains("Nearly there"));
    }

    /// An installation that failed: the card again, a modal, with the reason in its alert.
    #[test]
    fn a_failed_installation_comes_back_as_the_card_with_the_reason() {
        let ctx = dark_context();
        let mut prompt = prompt_for(true);
        prompt.is_installing = true;
        frame(&ctx, &mut prompt, Vec::new());
        frame(&ctx, &mut prompt, Vec::new());
        prompt.is_installing = false;
        prompt.status_message = Some("Couldn't reach GitHub".to_string());
        frame(&ctx, &mut prompt, Vec::new());
        let (response, output) = frame(&ctx, &mut prompt, Vec::new());
        assert_eq!(response, StartupPromptResponse::Pending);
        let painted = painted_text(&output);
        for expected in ["PhotoCraft", "Couldn't reach GitHub", "UPDATE AND RESTART", "LATER", "What's new"] {
            assert!(painted.contains(expected), "missing {expected:?} in painted text {painted:?}");
        }
        let fills = rect_fills(&output);
        assert!(fills.iter().any(|(_, fill)| *fill == DARK_STATUS), "status alert frame missing: {fills:?}");
        assert!(fills.iter().any(|(r, _)| r.size() == screen().size()), "not a modal: {fills:?}");
    }

    fn waiting_prompt() -> StartupPrompt {
        let mut prompt = prompt_for(true);
        prompt.waiting = true;
        prompt.status_message = Some("The update will be installed when you close PhotoCraft.".into());
        prompt
    }

    /// The strip appears without taking the keyboard from the app.
    #[test]
    fn the_strip_does_not_take_the_focus() {
        let ctx = dark_context();
        let mut prompt = waiting_prompt();
        frame(&ctx, &mut prompt, Vec::new());
        frame(&ctx, &mut prompt, Vec::new());
        assert_eq!(ctx.memory(|m| m.focused()), None, "the strip took the focus");
    }

    /// The strip's X says what it does to a screen reader, and shows the focus ring when tabbed to.
    #[test]
    fn the_strips_x_is_labelled_and_shows_its_focus() {
        use egui_kittest::kittest::Queryable as _;
        // Only its accessibility tree is read: the text needs no glyphs.
        let harness = egui_kittest::Harness::builder().allow_missing_glyphs().build_ui_state(
            |ui, prompt: &mut StartupPrompt| {
                prompt.show(ui.ctx());
            },
            waiting_prompt(),
        );
        assert!(harness.query_by_label("Call off the update").is_some(), "the X has no accessible label");
        let ctx = dark_context();
        let mut prompt = waiting_prompt();
        frame(&ctx, &mut prompt, Vec::new());
        let tab = Event::Key { key: Key::Tab, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE };
        let ringed = (0..8).any(|_| {
            let (_, out) = frame(&ctx, &mut prompt, vec![tab.clone()]);
            rect_strokes(&out).iter().any(|(r, s)| (r.width() - 22.0).abs() < 1.0 && (r.height() - 22.0).abs() < 1.0 && s.width == 2.0)
        });
        assert!(ringed, "tabbing to the X shows no focus ring");
    }

    /// A waiting update and the app's own "Unsaved Changes" dialog (an `egui::Window`, as the apps
    /// draw it) on one screen: no backdrop, the strip clear of the dialog, the dialog's buttons
    /// clickable, and the strip offering only to call the update off.
    #[test]
    fn a_waiting_update_leaves_the_apps_close_dialog_usable() {
        let ctx = dark_context();
        let mut prompt = prompt_for(true);
        prompt.waiting = true;
        prompt.status_message = Some("The update will be installed when you close PhotoCraft.".into());
        let mut saved = false;
        let mut run = |events: Vec<Event>, saved: &mut bool| {
            let mut response = StartupPromptResponse::Pending;
            let mut output = ctx.run_ui(RawInput { screen_rect: Some(screen()), events, ..RawInput::default() }, |ui| {
                egui::Window::new("Unsaved Changes").anchor(Align2::CENTER_CENTER, Vec2::ZERO).collapsible(false).resizable(false).show(
                    ui.ctx(),
                    |ui| {
                        ui.label("Save changes to the document before closing?");
                        ui.horizontal(|ui| {
                            if ui.button("Save").clicked() {
                                *saved = true;
                            }
                            let _ = ui.button("Don't Save");
                            let _ = ui.button("Cancel");
                        });
                    },
                );
                response = prompt.show(ui.ctx());
            });
            output.textures_delta.clear();
            (response, output)
        };
        run(Vec::new(), &mut saved);
        let (response, output) = run(Vec::new(), &mut saved);
        assert_eq!(response, StartupPromptResponse::Pending);
        let painted = painted_text(&output);
        assert!(painted.contains("CALL OFF") && painted.contains("will be installed"), "{painted}");
        for absent in ["LATER", "UPDATE AND RESTART", "DOWNLOAD", "What's new"] {
            assert!(!painted.contains(absent), "{absent} while waiting: {painted}");
        }
        let fills = rect_fills(&output);
        assert!(!fills.iter().any(|(r, _)| r.width() >= screen().width() - 1.0 && r.height() >= screen().height() - 1.0), "a backdrop: {fills:?}");
        // The strip stays clear of the dialog's buttons.
        let call_off = text_pos(&output, "CALL OFF").expect("CALL OFF");
        let save = text_pos(&output, "Save").expect("the dialog's Save");
        assert!(call_off.y > save.y + 40.0, "the strip ({call_off:?}) sits under the dialog ({save:?})");
        // Compact, at the right, above the app's bottom bar (status bar, tabs): it covers neither.
        // The strip's frame: the largest filled rectangle around CALL OFF that isn't the dialog's.
        let strip = rect_fills(&output)
            .into_iter()
            .map(|(r, _)| r)
            .filter(|r| r.contains(call_off) && !r.contains(save))
            .max_by(|a, b| a.area().total_cmp(&b.area()))
            .expect("the strip");
        assert!(strip.width() <= 360.0, "{strip:?} spans the window");
        assert!(strip.max.x >= screen().max.x - 20.0, "{strip:?} isn't at the right");
        assert!(strip.max.y <= screen().max.y - 40.0, "{strip:?} covers the bottom bar");
        // The dialog's Save is clickable through everything.
        let click = |pressed| Event::PointerButton { pos: save, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        run(vec![Event::PointerMoved(save)], &mut saved);
        run(vec![click(true)], &mut saved);
        run(vec![click(false)], &mut saved);
        assert!(saved, "the dialog's Save didn't get the click");
        // Esc belongs to the dialog: it doesn't call the update off.
        let escape = Event::Key { key: Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE };
        let (response, _) = run(vec![escape], &mut saved);
        assert_eq!(response, StartupPromptResponse::Pending);
        // CALL OFF answers Later (the updater calls the update off).
        let (_, output) = run(Vec::new(), &mut saved);
        let call_off = text_pos(&output, "CALL OFF").expect("CALL OFF");
        let click = |pressed| Event::PointerButton { pos: call_off, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        run(vec![Event::PointerMoved(call_off)], &mut saved);
        run(vec![click(true)], &mut saved);
        let (response, _) = run(vec![click(false)], &mut saved);
        assert_eq!(response, StartupPromptResponse::Later);
    }

    /// An app with a button and a text field behind the card `show` draws, the field focused before
    /// the card opens. Returns whether the widgets behind ever had the focus, or the field got
    /// text, once the card was up; and whether Tab reached anything in the card.
    fn behind(show: &mut dyn FnMut(&Context)) -> (bool, bool, String) {
        let ctx = dark_context();
        let mut text = String::new();
        let mut run = |events: Vec<Event>, card: bool, text: &mut String| {
            let mut ids = Vec::new();
            let mut output = ctx.run_ui(RawInput { screen_rect: Some(screen()), events, ..RawInput::default() }, |ui| {
                ids.push(ui.button("Behind").id);
                ids.push(ui.text_edit_singleline(text).id);
                if card {
                    show(ui.ctx());
                }
            });
            output.textures_delta.clear();
            let focused = ctx.memory(|m| m.focused());
            (focused.is_some_and(|id| ids.contains(&id)), focused.is_some(), ids[1])
        };
        let (_, _, field) = run(Vec::new(), false, &mut text);
        ctx.memory_mut(|m| m.request_focus(field));
        run(vec![Event::Text("a".into())], false, &mut text);
        assert_eq!(text, "a", "the field works without the card");
        // The card's first two frames: it sizes itself, then it is up.
        run(Vec::new(), true, &mut text);
        let (mut reached, _, _) = run(Vec::new(), true, &mut text);
        run(vec![Event::Text("b".into())], true, &mut text);
        let mut in_card = false;
        for modifiers in [Modifiers::NONE, Modifiers::SHIFT] {
            for _ in 0..8 {
                let tab = Event::Key { key: Key::Tab, physical_key: None, pressed: true, repeat: false, modifiers };
                let (behind, any, _) = run(vec![tab], true, &mut text);
                reached |= behind;
                in_card |= any && !behind;
            }
        }
        (reached, in_card, text)
    }

    /// Tab stays in the card: the app's widgets behind it get neither the focus nor what is typed.
    #[test]
    fn the_app_behind_a_card_gets_no_keyboard() {
        for (what, change) in [("an offer", (|_| {}) as fn(&mut StartupPrompt)), ("a download only offer", |p| p.download_only = true)] {
            let mut prompt = prompt_for(true);
            change(&mut prompt);
            let (reached, in_card, text) = behind(&mut |ctx| {
                prompt.show(ctx);
            });
            assert!(!reached, "{what}: a widget behind the card got the focus");
            assert!(in_card, "{what}: Tab reaches nothing in the card");
            assert_eq!(text, "a", "{what}: the field behind the card got the typing");
        }
        let dialog = CheckResultDialog::new(&PHOTOCRAFT, "0.1.0");
        for status in [Status::Checking, Status::UpToDate, Status::Failed("no network".into())] {
            let (reached, in_card, text) = behind(&mut |ctx| {
                dialog.show(ctx, &status);
            });
            assert!(!reached && in_card, "{status:?}: behind {reached}, in the card {in_card}");
            assert_eq!(text, "a", "{status:?}");
        }
    }

    /// While an update installs there is nothing to answer: the app behind the card keeps its focus,
    /// its keyboard and its clicks, and the card is still within Tab's reach.
    #[test]
    fn the_app_stays_usable_while_an_update_installs() {
        let mut prompt = prompt_for(true);
        prompt.is_installing = true;
        let (reached, in_card, text) = behind(&mut |ctx| {
            prompt.show(ctx);
        });
        assert_eq!(text, "ab", "the app's field lost the typing");
        assert!(reached, "Tab no longer reaches the app");
        assert!(in_card, "Tab reaches nothing in the card");
        assert_eq!(click_outside(&mut |ctx| prompt.show(ctx) != StartupPromptResponse::Pending), (false, true));
        assert!(prompt.open);
        let ctx = dark_context();
        frame(&ctx, &mut prompt, Vec::new());
        let (_, output) = frame(&ctx, &mut prompt, Vec::new());
        assert!(!rect_fills(&output).iter().any(|(r, _)| r.size() == screen().size()), "a backdrop over a usable app");
    }

    /// A window of the app's own, in the middle of the screen like the card.
    fn unsaved_window(ctx: &Context) -> (bool, egui::Pos2) {
        let shown = egui::Window::new("Unsaved Changes")
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| ui.button("Save"));
        shown.and_then(|w| w.inner).map_or((false, egui::Pos2::ZERO), |save| (save.clicked(), save.rect.center()))
    }

    /// Whether the app's own window, opened once `card` is up, takes a click on its Save. In the
    /// frame that opens it the user asks to close the app when `closing`. The app draws its window
    /// before the card or after it.
    fn save_is_clickable(closing: bool, window_first: bool, card: &mut dyn FnMut(&Context)) -> bool {
        let ctx = dark_context();
        let mut run = |events: Vec<Event>, window: bool, closing: bool| {
            let mut save = (false, egui::Pos2::ZERO);
            let mut input = RawInput { screen_rect: Some(screen()), events, ..RawInput::default() };
            if closing {
                input.viewports.entry(egui::ViewportId::ROOT).or_default().events.push(egui::ViewportEvent::Close);
            }
            let mut output = ctx.run_ui(input, |ui| {
                if window && window_first {
                    save = unsaved_window(ui.ctx());
                }
                card(ui.ctx());
                if window && !window_first {
                    save = unsaved_window(ui.ctx());
                }
            });
            output.textures_delta.clear();
            save
        };
        run(Vec::new(), false, false);
        run(Vec::new(), false, false);
        run(Vec::new(), true, closing);
        run(Vec::new(), true, false);
        let (_, at) = run(Vec::new(), true, false);
        let button = |pressed| Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        [vec![Event::PointerMoved(at)], vec![button(true)], vec![button(false)]].into_iter().any(|events| run(events, true, false).0)
    }

    /// A window of the app's, in the middle of the screen, takes the click while an update installs,
    /// also when the strip is the upper of the two: the window was there before the update was
    /// accepted, the user clicked the strip, or the app drew a frame without the strip.
    #[test]
    fn the_installing_strip_never_covers_a_window_in_the_middle() {
        #[derive(Clone, Copy, Debug, PartialEq)]
        enum Before {
            OpenedBeforeTheUpdate,
            ClickedTheStrip,
            SkippedAFrame,
        }
        let click = |at, pressed| Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        for before in [Before::OpenedBeforeTheUpdate, Before::ClickedTheStrip, Before::SkippedAFrame] {
            for window_first in [true, false] {
                let ctx = dark_context();
                let mut prompt = prompt_for(true);
                let mut run = |events: Vec<Event>, window: bool, strip: bool, installing: bool| {
                    prompt.is_installing = installing;
                    let mut save = (false, egui::Pos2::ZERO);
                    let mut output = ctx.run_ui(RawInput { screen_rect: Some(screen()), events, ..RawInput::default() }, |ui| {
                        if window && window_first {
                            save = unsaved_window(ui.ctx());
                        }
                        if strip {
                            assert_eq!(prompt.show(ui.ctx()), StartupPromptResponse::Pending);
                        }
                        if window && !window_first {
                            save = unsaved_window(ui.ctx());
                        }
                    });
                    output.textures_delta.clear();
                    (save, output)
                };
                let early = before == Before::OpenedBeforeTheUpdate;
                run(Vec::new(), early, false, false);
                run(Vec::new(), early, true, false); // the offer
                run(Vec::new(), early, true, false);
                run(Vec::new(), early, true, true); // accepted
                run(Vec::new(), early, true, true);
                run(Vec::new(), true, true, true);
                let (_, output) = run(Vec::new(), true, true, true);
                if before == Before::ClickedTheStrip {
                    // On its edge, where no window in the middle can be over it.
                    let text = text_pos(&output, "Downloading and installing update…").expect("the strip's text");
                    let strip = rect_fills(&output).into_iter().map(|(r, _)| r).find(|r| r.contains(text) && r.width() > 250.0);
                    let at = strip.expect("the strip").left_bottom() + egui::vec2(5.0, -5.0);
                    for events in [vec![Event::PointerMoved(at)], vec![click(at, true)], vec![click(at, false)]] {
                        run(events, true, true, true);
                    }
                }
                if before == Before::SkippedAFrame {
                    run(Vec::new(), true, false, true);
                }
                run(Vec::new(), true, true, true);
                let ((_, at), _) = run(Vec::new(), true, true, true);
                let saved = [vec![Event::PointerMoved(at)], vec![click(at, true)], vec![click(at, false)]]
                    .into_iter()
                    .any(|events| run(events, true, true, true).0.0);
                assert!(saved, "{before:?}, window drawn first: {window_first}");
            }
        }
    }

    /// The app asks "save?" in a window of its own while an update installs: it takes the click.
    #[test]
    fn a_window_the_app_opens_while_an_update_installs_takes_the_click() {
        for window_first in [true, false] {
            let mut prompt = prompt_for(true);
            prompt.is_installing = true;
            let mut answers = Vec::new();
            assert!(save_is_clickable(false, window_first, &mut |ctx| answers.push(prompt.show(ctx))), "window drawn first: {window_first}");
            assert!(answers.iter().all(|a| *a == StartupPromptResponse::Pending), "{answers:?}");
        }
    }

    /// Where the two do overlap, a window the app opens later is the upper one: over the strip's corner
    /// it takes the click, and the CANCEL under it does not.
    #[test]
    fn a_window_the_app_opens_over_the_strip_takes_the_click() {
        for window_first in [true, false] {
            let ctx = dark_context();
            let mut prompt = prompt_for(true);
            prompt.is_installing = true;
            let mut run = |events: Vec<Event>, window: bool| {
                let mut replace = None;
                let mut show_window = |ctx: &Context| {
                    let shown = egui::Window::new("Replace")
                        .anchor(Align2::RIGHT_BOTTOM, Vec2::ZERO)
                        .title_bar(false)
                        .resizable(false)
                        .show(ctx, |ui| ui.add_sized([390.0, 150.0], egui::Button::new("Replace all")));
                    replace = shown.and_then(|w| w.inner);
                };
                let mut output = ctx.run_ui(RawInput { screen_rect: Some(screen()), events, ..RawInput::default() }, |ui| {
                    if window && window_first {
                        show_window(ui.ctx());
                    }
                    assert_eq!(prompt.show(ui.ctx()), StartupPromptResponse::Pending, "the strip took the click; window drawn first: {window_first}");
                    if window && !window_first {
                        show_window(ui.ctx());
                    }
                });
                output.textures_delta.clear();
                (replace, output)
            };
            run(Vec::new(), false);
            let (_, output) = run(Vec::new(), false);
            let cancel = text_pos(&output, "CANCEL").expect("the strip's button") + egui::vec2(3.0, 3.0);
            let strip = rect_fills(&output).into_iter().map(|(r, _)| r).max_by(|a, b| a.area().total_cmp(&b.area())).expect("the strip");
            // An anchored window takes its place once its size is known.
            run(Vec::new(), true);
            run(Vec::new(), true);
            let (replace, _) = run(Vec::new(), true);
            let over = replace.expect("the app's window").rect;
            assert!(over.contains_rect(strip) && strip.contains(cancel), "{over:?} doesn't cover {strip:?}");
            let click = |pressed| Event::PointerButton { pos: cancel, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            let clicked = [vec![Event::PointerMoved(cancel)], vec![click(true)], vec![click(false)]]
                .into_iter()
                .any(|events| run(events, true).0.is_some_and(|replace| replace.clicked()));
            assert!(clicked, "window drawn first: {window_first}");
        }
    }

    /// Closing the app's window sends both modal cards away, so "save?" is asked on a clear screen,
    /// whether the app handles the close before it draws the card or after.
    #[test]
    fn a_modal_card_steps_aside_when_the_user_closes_the_window() {
        for window_first in [true, false] {
            let mut prompt = prompt_for(true);
            let mut answer = StartupPromptResponse::Pending;
            let clicked = save_is_clickable(true, window_first, &mut |ctx| {
                if prompt.open {
                    answer = prompt.show(ctx);
                }
            });
            assert!(clicked, "the offer covers the app's window (drawn first: {window_first})");
            assert_eq!(answer, StartupPromptResponse::Later);

            let dialog = CheckResultDialog::new(&PHOTOCRAFT, "0.1.0");
            let mut open = true;
            let clicked = save_is_clickable(true, window_first, &mut |ctx| {
                if open {
                    open = dialog.show(ctx, &Status::UpToDate) != CheckResultResponse::Close;
                }
            });
            assert!(clicked && !open, "the result covers the app's window (drawn first: {window_first})");
        }
    }

    /// Esc answers a card only while it is the topmost modal: with a modal of the app's own above
    /// it, the key is the app's.
    #[test]
    fn esc_belongs_to_the_topmost_modal() {
        let escape = || Event::Key { key: Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE };
        // How often the card answered, and whether the app's modal closed on the Esc.
        let press = |app_modal: bool, card: &mut dyn FnMut(&Context) -> bool| {
            let ctx = dark_context();
            let (mut answered, mut app_closed) = (0, false);
            for (events, modal) in [(vec![], false), (vec![], false), (vec![], app_modal), (vec![], app_modal), (vec![escape()], app_modal)] {
                let input = RawInput { screen_rect: Some(screen()), events, ..RawInput::default() };
                let mut output = ctx.run_ui(input, |ui| {
                    answered += usize::from(card(ui.ctx()));
                    if modal {
                        let shown = egui::Modal::new(egui::Id::unique("the app's")).show(ui.ctx(), |ui| ui.button("Save"));
                        app_closed |= shown.should_close();
                    }
                });
                output.textures_delta.clear();
            }
            (answered, app_closed)
        };
        let dialog = CheckResultDialog::new(&PHOTOCRAFT, "0.1.0");
        for (app_modal, expected) in [(true, (0, true)), (false, (1, false))] {
            let mut prompt = prompt_for(true);
            assert_eq!(press(app_modal, &mut |ctx| prompt.show(ctx) == StartupPromptResponse::Later), expected, "offer, app's modal: {app_modal}");
            let result = press(app_modal, &mut |ctx| dialog.show(ctx, &Status::UpToDate) == CheckResultResponse::Close);
            assert_eq!(result, expected, "result, app's modal: {app_modal}");
        }
        let mut prompt = prompt_for(true);
        prompt.is_installing = true;
        assert_eq!(press(true, &mut |ctx| prompt.show(ctx) == StartupPromptResponse::Later), (0, true), "installing");
    }

    /// Esc never ends an update under way, not even with the focus on the strip's button, where a
    /// press out of habit would undo it unnoticed; Enter and Space on the button do.
    #[test]
    fn esc_never_cancels_from_the_strip_and_enter_does() {
        let key = |key| Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE };
        let mut installing = prompt_for(true);
        installing.is_installing = true;
        for (what, strip) in [("CALL OFF", waiting_prompt()), ("CANCEL", installing)] {
            // The strip's button, then its X.
            for tabs in [1, 2] {
                for (press, expected) in [
                    (Key::Escape, StartupPromptResponse::Pending),
                    (Key::Enter, StartupPromptResponse::Later),
                    (Key::Space, StartupPromptResponse::Later),
                ] {
                    let ctx = dark_context();
                    let mut prompt = strip.clone();
                    frame(&ctx, &mut prompt, Vec::new());
                    frame(&ctx, &mut prompt, Vec::new());
                    for _ in 0..tabs {
                        frame(&ctx, &mut prompt, vec![key(Key::Tab)]);
                    }
                    assert!(ctx.memory(|m| m.focused()).is_some(), "{what}: Tab reached nothing");
                    let (response, _) = frame(&ctx, &mut prompt, vec![key(press)]);
                    assert_eq!(response, expected, "{what}, {tabs} Tab, {press:?}");
                }
            }
        }
    }

    /// Clicks the app's button at the corner of the window, outside the card `show` draws: whether
    /// the card answered, and whether the app got the click.
    fn click_outside(show: &mut dyn FnMut(&Context) -> bool) -> (bool, bool) {
        let ctx = dark_context();
        let at = egui::pos2(20.0, 12.0);
        let button = |pressed| Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        let (mut answered, mut behind) = (false, false);
        for events in [vec![], vec![], vec![Event::PointerMoved(at)], vec![button(true)], vec![button(false)]] {
            let mut output = ctx.run_ui(RawInput { screen_rect: Some(screen()), events, ..RawInput::default() }, |ui| {
                let app = ui.button("Behind");
                assert!(app.rect.contains(at), "{:?}", app.rect);
                behind |= app.clicked();
                answered |= show(ui.ctx());
            });
            output.textures_delta.clear();
        }
        (answered, behind)
    }

    /// A click outside: no answer to an offer, the end of a check's result; and never a click on
    /// the app behind.
    #[test]
    fn a_click_outside_a_card() {
        let mut prompt = prompt_for(true);
        assert_eq!(click_outside(&mut |ctx| prompt.show(ctx) != StartupPromptResponse::Pending), (false, false));
        assert!(prompt.open);
        let dialog = CheckResultDialog::new(&PHOTOCRAFT, "0.1.0");
        assert_eq!(click_outside(&mut |ctx| dialog.show(ctx, &Status::UpToDate) == CheckResultResponse::Close), (true, false));
    }

    /// The app's own modal, opened while the card is up (a close with work unsaved), goes on top and
    /// takes the click.
    #[test]
    fn a_modal_the_app_opens_later_is_above_the_card() {
        let ctx = dark_context();
        let mut prompt = prompt_for(true);
        let mut saved = false;
        let mut run = |events: Vec<Event>, closing: bool| {
            let mut save = None;
            let mut output = ctx.run_ui(RawInput { screen_rect: Some(screen()), events, ..RawInput::default() }, |ui| {
                if closing {
                    egui::Modal::new(egui::Id::unique("unsaved")).show(ui.ctx(), |ui| {
                        let button = ui.button("Save");
                        saved |= button.clicked();
                        save = Some(button.rect.center());
                    });
                }
                assert_eq!(prompt.show(ui.ctx()), StartupPromptResponse::Pending);
            });
            output.textures_delta.clear();
            save
        };
        run(Vec::new(), false);
        run(Vec::new(), false);
        run(Vec::new(), true);
        run(Vec::new(), true);
        let at = run(Vec::new(), true).expect("Save is drawn");
        let button = |pressed| Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        run(vec![Event::PointerMoved(at)], true);
        run(vec![button(true)], true);
        run(vec![button(false)], true);
        assert!(saved, "the card kept the click from the app's own modal");
    }

    #[test]
    fn escape_dismisses_open_prompt() {
        let ctx = dark_context();
        let mut prompt = prompt_for(false);
        let (first, _) = frame(&ctx, &mut prompt, Vec::new());
        assert_eq!(first, StartupPromptResponse::Pending);
        assert!(prompt.open);
        let escape = Event::Key { key: Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE };
        let (dismissed, dismissed_output) = frame(&ctx, &mut prompt, vec![escape]);
        assert_eq!(dismissed, StartupPromptResponse::Later);
        assert!(!prompt.open);
        // The dismissing frame still paints the dialog; the closed state applies from the next frame on.
        assert!(!painted_text(&dismissed_output).is_empty(), "dismissing frame should have painted the dialog");
        let (later, closed_output) = frame(&ctx, &mut prompt, Vec::new());
        assert_eq!(later, StartupPromptResponse::Later);
        assert!(closed_output.shapes.is_empty(), "closed prompt painted {} shapes", closed_output.shapes.len());
    }

    #[test]
    fn closed_prompt_returns_later_without_painting() {
        let ctx = dark_context();
        let mut prompt = prompt_for(false);
        prompt.open = false;
        let (response, output) = frame(&ctx, &mut prompt, Vec::new());
        assert_eq!(response, StartupPromptResponse::Later);
        assert!(!prompt.open);
        assert!(output.shapes.is_empty(), "closed prompt painted {} shapes", output.shapes.len());
        assert!(painted_text(&output).is_empty());
    }

    #[test]
    fn check_result_paints_each_state_and_escape_closes() {
        let dialog = CheckResultDialog::new(&PHOTOCRAFT, "0.1.0");
        let run = |ctx: &Context, status: &Status, events: Vec<Event>| {
            // The first frame of an area only sizes it; the second paints.
            let mut frames = [Vec::new(), events].into_iter().map(|events| {
                let mut response = CheckResultResponse::None;
                let mut output = ctx.run_ui(RawInput { screen_rect: Some(screen()), events, ..RawInput::default() }, |ui| {
                    response = dialog.show(ui.ctx(), status);
                });
                output.textures_delta.clear();
                (response, output)
            });
            frames.next();
            frames.next().unwrap()
        };
        let ctx = dark_context();
        let (_, checking) = run(&ctx, &Status::Checking, Vec::new());
        assert!(painted_text(&checking).contains("Checking for updates…"));
        assert!(!painted_text(&checking).contains("UPDATE"), "no update pill on a result");
        let (_, up_to_date) = run(&ctx, &Status::UpToDate, Vec::new());
        let text = painted_text(&up_to_date);
        assert!(text.contains("PhotoCraft 0.1.0 is the newest version available.") && text.contains("OK"), "{text}");
        let (response, failed) = run(&ctx, &Status::Failed("no network".into()), Vec::new());
        let text = painted_text(&failed);
        for want in ["Could not check for updates.", "no network", "All releases are listed at https://github.com/", "CHECK AGAIN", "OK"] {
            assert!(text.contains(want), "{want} missing in {text}");
        }
        assert_eq!(response, CheckResultResponse::None);
        let (_, idle) = run(&ctx, &Status::Idle, Vec::new());
        assert!(painted_text(&idle).is_empty());

        let escape = Event::Key { key: Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE };
        assert_eq!(run(&dark_context(), &Status::UpToDate, vec![escape]).0, CheckResultResponse::Close);
    }

    #[test]
    fn alert_text_reaches_aa_on_the_alert_and_on_the_card() {
        for is_dark in [false, true] {
            let card = if is_dark { DARK_CARD } else { Color32::WHITE };
            for bg in [alert_bg(is_dark), card] {
                let ratio = contrast(alert_ink(is_dark), bg);
                assert!(ratio >= 4.5, "alert text at {ratio:.2}:1 on {bg:?} (dark: {is_dark})");
            }
        }
    }

    /// The card wraps its text and buttons: it used to stretch to the window's height (Local Writer, 2026-11-24).
    #[test]
    fn check_result_card_hugs_its_content_and_names_the_repository() {
        let dialog = CheckResultDialog::new(&crate::suite::LOCALWRITER, "0.12.4");
        let ctx = dark_context();
        let mut output = None;
        for _ in 0..2 {
            let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen()), ..RawInput::default() }, |ui| {
                dialog.show(ui.ctx(), &Status::UpToDate);
            });
            out.textures_delta.clear();
            output = Some(out);
        }
        let output = output.unwrap();
        assert!(painted_text(&output).contains("Checked github.com/Styx-Studios/Local-Writer"), "{}", painted_text(&output));
        let card = card_rect(&output).expect("the card is painted");
        assert!(card.height() < 200.0, "card {card:?} on a {:?} screen", screen());
    }

    /// The largest filled rectangle in `output` that isn't the screen-wide backdrop: the card.
    fn card_rect(output: &FullOutput) -> Option<Rect> {
        fn walk(shape: &egui::Shape, out: &mut Vec<Rect>) {
            match shape {
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, out)),
                egui::Shape::Rect(r) if r.fill != Color32::TRANSPARENT => out.push(r.rect),
                _ => {}
            }
        }
        let mut rects = Vec::new();
        for clipped in &output.shapes {
            walk(&clipped.shape, &mut rects);
        }
        rects.into_iter().filter(|r| r.width() < screen().width() - 1.0).max_by(|a, b| a.area().total_cmp(&b.area()))
    }
}
