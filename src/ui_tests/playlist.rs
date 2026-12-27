//! The playlist's panel, with many files in it.

use std::ffi::OsString;
use std::time::{Duration, Instant};

use super::*;
use crate::engine::Transport;

/// Until the files that were chosen have been looked at.
fn wait(app: &mut PlayerApp) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !app.listings.is_empty() {
        assert!(Instant::now() < deadline, "the files were not looked at");
        std::thread::sleep(Duration::from_millis(2));
        app.drain_listings(&egui::Context::default());
    }
}

/// Whichever way they come, a `.ts` that is a film goes into the list and one that is a source file doesn't. One chosen
/// alone that is no film says so, and the first that opens with the app starts.
#[test]
fn the_files_chosen_are_looked_at_the_same_way_however_they_come() {
    i18n::set_language("en");
    let folder = scratch("chosen");
    let path = |name: &str| folder.join(name);
    let text = |name: &str| path(name).display().to_string();
    std::fs::write(path("film.ts"), (0..188 * 20).map(|n| if n % 188 == 0 { 0x47 } else { 0xFF }).collect::<Vec<u8>>()).expect("a film");
    std::fs::write(path("main.ts"), "export const answer = 42;\n".repeat(200)).expect("a source file");
    std::fs::write(path("notes"), "a list").expect("a file");
    std::fs::create_dir(path("folder.old")).expect("a folder");
    let refused = |name: &str| format!("{name}: Local Player does not play this file format");
    for (names, listed, says) in [
        (vec!["film.ts"], vec!["film.ts"], String::new()),
        (vec!["main.ts"], vec![], refused("main.ts")),
        (vec!["main.ts", "film.ts", "b.mkv", "film.ts"], vec!["film.ts", "b.mkv"], refused("main.ts")),
        (vec!["b.mkv", "b.srt", "notes"], vec!["b.mkv"], String::new()),
        (vec!["notes"], vec![], refused("notes")),
        (vec!["folder.old"], vec![], String::new()),
    ] {
        let listed: Vec<String> = listed.into_iter().map(text).collect();
        let mut opened = start("chosen-open", Prefs::new("en", ThemeMode::Dark));
        opened.args = names.iter().map(|name| OsString::from(path(name))).collect();
        let mut opened = PlayerApp::new(opened, None);
        wait(&mut opened);
        assert_eq!(opened.idx, (!listed.is_empty()).then_some(0), "{names:?}");
        let mut added = app("chosen-add", Prefs::new("en", ThemeMode::Dark));
        added.add_files(names.iter().map(|name| path(name)).collect(), false);
        wait(&mut added);
        assert_eq!(added.idx, None);
        for app in [opened, added] {
            assert_eq!(app.playlist.files, listed, "{names:?}");
            assert_eq!((app.status.as_str(), app.status_warn), (says.as_str(), !says.is_empty()), "{names:?}");
        }
    }
}

/// A large MPEG is read to the end before it plays, and the window says so meanwhile, not that it is only sound.
#[test]
fn the_window_says_that_a_file_is_still_opening() {
    i18n::set_language("en");
    let mut harness = harness(app_with_tracks("still-opening", Prefs::new("en", ThemeMode::Dark)));
    let says = |harness: &Harness<'_, PlayerApp>| ["Opening…", "Audio only"].map(|text| harness.query_by_label(text).is_some());
    harness.state_mut().select(0);
    harness.run_steps(1);
    harness.state_mut().opening = Instant::now().checked_sub(Duration::from_secs(1));
    harness.run_steps(2);
    assert_eq!(says(&harness), [true, false]);
    harness.state_mut().handle_engine_event(crate::engine::Event::DurationKnown(60.0));
    harness.state_mut().handle_engine_event(crate::engine::Event::State(Transport::Playing));
    harness.run_steps(2);
    assert_eq!(says(&harness), [false, true]);
}

/// The film ended, or was stopped, and its picture is gone: that does not make it a sound.
#[test]
fn a_film_that_ended_is_not_called_audio_only() {
    i18n::set_language("en");
    let mut harness = harness(app_with_tracks("ended-film", Prefs::new("en", ThemeMode::Dark)));
    harness.state_mut().select(0);
    let name = harness.state().now.clone();
    for (transport, says) in [(Transport::Playing, true), (Transport::Paused, true), (Transport::Stopped, false)] {
        for event in [crate::engine::Event::DurationKnown(60.0), crate::engine::Event::State(transport)] {
            harness.state_mut().handle_engine_event(event);
        }
        harness.run_steps(2);
        assert_eq!(harness.query_by_label("Audio only").is_some(), says, "{transport:?}");
        assert!(harness.query_all_by_label_contains(&name).next().is_some(), "{transport:?}");
    }
}

/// A file opened with the app that took long to look at does not stop what was chosen since.
#[test]
fn a_file_looked_at_late_does_not_take_the_place_of_another() {
    let mut app = app("chosen-late", Prefs::new("en", ThemeMode::Dark));
    app.playlist.files = vec!["C:/media/a.mkv".into()];
    app.select(0);
    app.on_found(crate::Found { files: vec!["C:/media/b.mkv".into()], left_out: None, open: true });
    assert_eq!((app.idx, app.playlist.files.len()), (Some(0), 2));
}

fn with_files(name: &str, count: usize) -> Harness<'static, PlayerApp> {
    let mut app = app(name, Prefs::new("en", ThemeMode::Dark));
    app.playlist.files = (0..count).map(|n| format!("C:/media/{n:05}.mp3")).collect();
    let mut harness = harness_sized(app, 700.0, 640.0);
    harness.run_steps(3);
    harness
}

fn row(n: usize) -> String {
    format!("{n:05}.mp3")
}

/// Four rows show without dragging the edge, and each answers to a click: what is under the edge of the list doesn't.
#[test]
fn four_rows_show_from_the_start() {
    for clicked in 0..4 {
        let mut harness = with_files("playlist-rows", 10);
        harness.get_by_label(&row(clicked)).click();
        harness.run_steps(2);
        assert_eq!(harness.state().idx, Some(clicked));
    }
}

/// A short list takes no more than it needs.
#[test]
fn a_short_list_has_a_low_panel() {
    let top = |count| with_files("playlist-short", count).get_by_label("Items").rect().top();
    let (one, four, many) = (top(1), top(4), top(10));
    let three_rows = 3.0 * crate::PLAYLIST_ROW_H;
    assert!(one - four > three_rows - 1.0, "one file: {one}, four: {four}");
    assert!((four - many).abs() < 1.0, "four files: {four}, ten: {many}");
}

/// A folder with everything somebody has: the frame draws what is seen of it.
#[test]
fn a_long_list_draws_only_what_shows() {
    let harness = with_files("playlist-long", 20_000);
    let drawn = harness.query_all_by_label_contains(".mp3").count();
    assert!((4..=8).contains(&drawn), "{drawn} rows");
}

/// The Tab key goes on past the last row that shows.
#[test]
fn the_tab_key_goes_through_the_list() {
    let mut harness = with_files("playlist-tab", 30);
    harness.get_by_label(&row(0)).focus();
    harness.run_steps(2);
    for _ in 0..12 {
        harness.key_press(egui::Key::Tab);
        harness.run_steps(20);
    }
    assert!(harness.get_by_label(&row(12)).is_focused());
    harness.key_press(egui::Key::Enter);
    harness.run_steps(2);
    assert_eq!(harness.state().idx, Some(12));
}
