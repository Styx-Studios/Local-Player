//! The keyboard is the modal's while one is open: the update card, the Settings or any other.

use egui::{Key, Modifiers};

use super::closing::a_release;
use super::*;
use crate::engine::Transport;
use crate::subtitle::{Embedded, Subtitles};

/// The space opens again what is stopped, which shows here; playing, it only tells the engine to pause. Any other key
/// has a file playing.
fn ready_for(harness: &mut Harness<'_, PlayerApp>, key: Key) {
    harness.state_mut().transport = if key == Key::Space { Transport::Stopped } else { Transport::Playing };
}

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
    app.subtitle_source = crate::SubtitleSource::Embedded { language: "eng".into(), codec: "subrip".into() };
    app.subtitles = Some(subs.clone());
    (app.duration, app.position, app.opened, app.transport) = (3600.0, 100.0, true, Transport::Playing);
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
            app.step(ui.ctx());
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
        ready_for(&mut harness, key);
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
            ready_for(&mut harness, key);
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

/// One event of a key, with no release after a press. egui itself marks the repeats.
fn key(harness: &mut Harness<'_, PlayerApp>, key: Key, pressed: bool) {
    harness.input_mut().events.push(egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE });
    harness.run_steps(1);
}

/// `Esc` held for a moment too long closes what is in front, and only it.
#[test]
fn esc_held_down_closes_one_thing() {
    for what in ["the update card", "the settings", "the palette"] {
        let mut harness = player("esc-held");
        harness.state_mut().fullscreen = true;
        match what {
            "the update card" => offer(&mut harness),
            "the settings" => harness.state_mut().settings_open = true,
            _ => press(&mut harness, Key::K, Modifiers::COMMAND),
        }
        harness.run_steps(2);
        for _ in 0..8 {
            key(&mut harness, Key::Escape, true);
        }
        let app = harness.state();
        assert!(!app.updater.prompt_open() && !app.settings_open && !app.palette.is_open(), "{what} is still there");
        assert!(app.fullscreen, "Esc held over {what} left the full screen too");
        key(&mut harness, Key::Escape, false);
        key(&mut harness, Key::Escape, true);
        assert!(!harness.state().fullscreen, "Esc pressed again does nothing after {what}");
    }
}

/// Held down, a key that turns something on would turn it off again at once; the ones that go a step at a time go on.
#[test]
fn only_the_keys_that_step_repeat() {
    for (held, _) in SHORTCUTS.into_iter().filter(|(_, modifiers)| modifiers.is_none()) {
        let mut harness = player("held");
        // What acts only once is undone, so that a second time would show.
        let undo = |harness: &mut Harness<'_, PlayerApp>| {
            ready_for(harness, held);
            let app = harness.state_mut();
            (app.opened, app.audio_requested) = (true, None);
            app.fullscreen |= held == Key::Escape;
            seen(harness)
        };
        let before = undo(&mut harness);
        key(&mut harness, held, true);
        assert_ne!(seen(&harness), before, "{held:?} did nothing");
        let once = undo(&mut harness);
        key(&mut harness, held, true);
        let steps = [Key::ArrowLeft, Key::ArrowRight, Key::Z, Key::X].contains(&held);
        assert_eq!(seen(&harness) != once, steps, "{held:?} held down");
        key(&mut harness, held, false);
        let before = undo(&mut harness);
        key(&mut harness, held, true);
        assert_ne!(seen(&harness), before, "{held:?} pressed again did nothing");
    }
}

/// A key that went down with something in front, or before it came up, moves nothing once it is gone.
#[test]
fn a_key_held_since_a_modal_does_not_step() {
    for held in [Key::ArrowLeft, Key::ArrowRight, Key::Z, Key::X] {
        for before_it in [false, true] {
            let mut harness = player("held-modal");
            if before_it {
                key(&mut harness, held, true);
            }
            harness.state_mut().settings_open = true;
            harness.run_steps(2);
            key(&mut harness, held, true);
            harness.state_mut().settings_open = false;
            harness.run_steps(2);
            let still = seen(&harness);
            key(&mut harness, held, true);
            assert_eq!(seen(&harness), still, "{held:?} (down before: {before_it})");
            key(&mut harness, held, false);
            key(&mut harness, held, true);
            assert_ne!(seen(&harness), still, "{held:?} pressed again did nothing");
        }
    }
}

/// Held near the end, → stays a step short of it and lets the film play on; only a new press goes past.
#[test]
fn the_arrow_held_stops_short_of_the_end() {
    let mut harness = player("held-end");
    harness.state_mut().position = 3590.0;
    key(&mut harness, Key::ArrowRight, true);
    assert_eq!(harness.state().position, 3595.0);
    for _ in 0..5 {
        key(&mut harness, Key::ArrowRight, true);
        assert_eq!(harness.state().position, 3595.0, "the repeat went on");
    }
    harness.state_mut().position = 3592.0;
    key(&mut harness, Key::ArrowRight, true);
    assert_eq!(harness.state().position, 3595.0, "the last repeat goes as far as it may");
    key(&mut harness, Key::ArrowLeft, true);
    assert_eq!(harness.state().position, 3590.0);
    harness.state_mut().position = 3595.0;
    key(&mut harness, Key::ArrowRight, false);
    key(&mut harness, Key::ArrowRight, true);
    assert_eq!(harness.state().position, 3600.0, "a new press ends it");
}

/// Held in a file that doesn't say how long it is, → went past the end unseen and on to the next file.
#[test]
fn the_arrow_held_does_not_look_for_an_end_that_is_not_known() {
    let mut harness = player("held-unknown");
    harness.state_mut().duration = 0.0;
    for _ in 0..3 {
        key(&mut harness, Key::ArrowRight, true);
        assert_eq!(harness.state().position, 105.0, "the press, and no repeat");
    }
    for back in [100.0, 95.0] {
        key(&mut harness, Key::ArrowLeft, true);
        assert_eq!(harness.state().position, back);
    }
}

/// The key that was held when the film ended does nothing to the next one until it is pressed again.
#[test]
fn the_arrow_held_does_not_go_into_the_next_file() {
    let mut harness = player("held-next");
    key(&mut harness, Key::ArrowRight, true);
    let app = harness.state_mut();
    app.on_track_over(true);
    assert_eq!(app.idx, Some(2));
    (app.duration, app.position, app.opened, app.transport) = (3600.0, 0.0, true, Transport::Playing);
    key(&mut harness, Key::ArrowRight, true);
    assert_eq!(harness.state().position, 0.0, "the repeat went into the next file");
    key(&mut harness, Key::ArrowRight, false);
    key(&mut harness, Key::ArrowRight, true);
    assert_eq!(harness.state().position, 5.0);
}

/// Stopped, or before the engine opens the file, there is no place to go from.
#[test]
fn the_arrows_do_nothing_with_nothing_playing() {
    for (opened, transport) in [(true, Transport::Stopped), (false, Transport::Playing), (false, Transport::Stopped)] {
        let mut harness = player("arrows-stopped");
        (harness.state_mut().opened, harness.state_mut().transport) = (opened, transport);
        for arrow in [Key::ArrowLeft, Key::ArrowRight] {
            press(&mut harness, arrow, Modifiers::NONE);
            assert_eq!(harness.state().position, 100.0, "{arrow:?}, opened: {opened}, {transport:?}");
        }
        let commands = harness.state().commands();
        assert!(commands.iter().filter(|c| ["playback.back", "playback.forward"].contains(&c.id.as_str())).all(|c| !c.enabled));
    }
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
