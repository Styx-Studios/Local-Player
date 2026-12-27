//! The playlist's panel, with many files in it.

use super::*;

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
