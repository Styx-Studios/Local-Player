//! The keyboard is the modal's while one is open: the update card, the Settings or any other.

use egui::{Key, Modifiers};

use super::closing::a_release;
use super::*;
use crate::subtitle::{Embedded, Subtitles};

/// Every key of the player, with what holds it.
const SHORTCUTS: [(Key, Modifiers); 14] = [
    (Key::F, Modifiers::NONE),
    (Key::R, Modifiers::NONE),
    (Key::R, Modifiers::SHIFT),
    (Key::Space, Modifiers::NONE),
    (Key::M, Modifiers::NONE),
    (Key::ArrowLeft, Modifiers::NONE),
    (Key::ArrowRight, Modifiers::NONE),
    (Key::S, Modifiers::NONE),
    (Key::C, Modifiers::NONE),
    (Key::A, Modifiers::NONE),
    (Key::Z, Modifiers::NONE),
    (Key::X, Modifiers::NONE),
    (Key::D, Modifiers::NONE),
    (Key::Escape, Modifiers::NONE),
];

/// What a key of the player changes.
#[derive(Debug, PartialEq)]
struct Seen {
    fullscreen: bool,
    rotation: u8,
    /// The space plays a stopped file from the start, which has to open again.
    opened: bool,
    muted: bool,
    position: f64,
    subtitles_on: bool,
    subtitle: usize,
    subtitle_delay: f64,
    audio: Option<usize>,
    show_stats: bool,
    palette: bool,
}

fn seen(harness: &Harness<'_, PlayerApp>) -> Seen {
    let app = harness.state();
    Seen {
        fullscreen: app.fullscreen,
        rotation: app.rotation,
        opened: app.opened,
        muted: app.muted,
        position: app.position,
        subtitles_on: app.subtitles_on,
        subtitle: app.embedded_idx,
        subtitle_delay: app.subtitle_delay,
        audio: app.audio_requested,
        show_stats: app.show_stats,
        palette: app.palette.is_open(),
    }
}

/// An app where every key has something to do.
fn everything(name: &str) -> PlayerApp {
    let mut app = app_with_tracks(name, Prefs::new("en", ThemeMode::Dark));
    with_two_audio_tracks(&mut app);
    let file = scratch(name).join("a.srt");
    std::fs::write(&file, "1\n00:00:01,000 --> 00:00:02,000\nA line\n").expect("a subtitle");
    let subs = Arc::new(Subtitles::load(&file).expect("a subtitle"));
    let track = |language: &str| Embedded { subs: subs.clone(), language: language.into(), codec: "subrip".into() };
    app.embedded = vec![track("eng"), track("por")];
    app.subtitles = Some(subs.clone());
    (app.duration, app.position, app.opened) = (3600.0, 100.0, true);
    app
}

fn player(name: &str) -> Harness<'static, PlayerApp> {
    let mut harness = harness(everything(name));
    harness.run_steps(2);
    harness
}

/// The same, with a modal over it that is not the app's: nothing but the app's own care keeps the keys from it.
fn under_another_modal(name: &str) -> Harness<'static, PlayerApp> {
    let mut harness = Harness::builder().with_size(egui::vec2(700.0, 640.0)).with_step_dt(1.0 / 60.0).build_ui_state(
        |ui, app: &mut PlayerApp| {
            egui_extras::install_image_loaders(ui.ctx());
            i18n::set_language("en");
            app.frame(ui);
            egui::Modal::new(egui::Id::unique("another modal")).show(ui.ctx(), |ui| ui.label("another"));
        },
        everything(name),
    );
    harness.run_steps(2);
    harness
}

fn with_the_card(name: &str) -> Harness<'static, PlayerApp> {
    let mut harness = player(name);
    offer(&mut harness);
    harness
}

fn offer(harness: &mut Harness<'_, PlayerApp>) {
    harness.state_mut().updater.offer_without_a_pause(a_release());
    harness.run_steps(3);
    assert!(harness.state().updater.prompt_open());
}

/// Without a modal each of them does something: the tests below prove nothing otherwise.
#[test]
fn the_keys_act_on_the_player() {
    for (key, modifiers) in SHORTCUTS {
        let mut harness = player("keys-free");
        harness.state_mut().fullscreen = key == Key::Escape;
        let before = seen(&harness);
        press(&mut harness, key, modifiers);
        assert_ne!(seen(&harness), before, "{key:?} did nothing");
    }
    let mut harness = player("keys-free-palette");
    press(&mut harness, Key::K, Modifiers::COMMAND);
    assert!(harness.state().palette.is_open());
}

#[test]
fn no_key_acts_under_a_modal() {
    for (key, modifiers) in SHORTCUTS.into_iter().chain([(Key::K, Modifiers::COMMAND)]) {
        for (what, make) in [("the update card", with_the_card as fn(&str) -> _), ("another modal", under_another_modal)] {
            let mut harness = make("keys-modal");
            harness.state_mut().fullscreen = key == Key::Escape;
            let before = seen(&harness);
            press(&mut harness, key, modifiers);
            assert_eq!(seen(&harness), before, "{key:?} acted under {what}");
        }
    }
}

/// In full screen, `Esc` answers the card and only it; the next one leaves the full screen.
#[test]
fn esc_closes_the_card_and_not_the_full_screen() {
    let mut harness = with_the_card("esc-card");
    harness.state_mut().fullscreen = true;
    harness.run_steps(1);
    press(&mut harness, Key::Escape, Modifiers::NONE);
    assert!(!harness.state().updater.prompt_open(), "the card is still there");
    assert!(harness.state().fullscreen, "Esc left the full screen behind the card too");
    press(&mut harness, Key::Escape, Modifiers::NONE);
    assert!(!harness.state().fullscreen);
}

/// A card that comes up over the open palette has the keyboard: `Esc` closes the card and leaves the palette.
#[test]
fn the_card_takes_the_keys_from_the_palette() {
    let mut harness = player("card-over-palette");
    press(&mut harness, Key::K, Modifiers::COMMAND);
    offer(&mut harness);
    press(&mut harness, Key::K, Modifiers::COMMAND);
    assert!(harness.state().palette.is_open(), "Ctrl+K closed the palette behind the card");
    press(&mut harness, Key::Escape, Modifiers::NONE);
    assert!(!harness.state().updater.prompt_open() && harness.state().palette.is_open());
}

#[test]
fn ctrl_k_does_not_open_the_palette_over_the_settings() {
    let mut harness = player("settings-palette");
    harness.state_mut().settings_open = true;
    harness.run_steps(2);
    press(&mut harness, Key::K, Modifiers::COMMAND);
    assert!(harness.state().settings_open && !harness.state().palette.is_open());
}
