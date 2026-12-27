//! The subtitles of the film come from threads: the window goes on meanwhile, and what comes late is of no other film.

use std::time::{Duration, Instant};

use super::closing::{OTHER, playing};
use super::*;
use crate::engine::{Event, VideoInfo, VideoPipeline};

const LINE: &str = "1\n00:00:01,000 --> 00:00:02,000\nA line\n";

/// A film open in a window, in a folder of the test's.
fn film(folder: &Path) -> PlayerApp {
    i18n::set_language("en");
    let mut app = playing(folder, &folder.join("film.mkv").display().to_string(), 10.0);
    let info = VideoInfo { width: 2, height: 2, fps: 25.0, duration: 3600.0, par: (1, 1), hdr_peak_nits: None };
    app.handle_engine_event(Event::VideoOpened(VideoPipeline::scripted(info, true).0));
    app
}

/// Until the threads have said everything.
fn wait(app: &mut PlayerApp) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while app.subtitles_rx.is_some() || app.chosen_rx.is_some() {
        assert!(Instant::now() < deadline, "the subtitles were not read");
        std::thread::sleep(Duration::from_millis(2));
        app.poll_subtitles(&egui::Context::default());
    }
}

fn shown(app: &PlayerApp) -> Option<&str> {
    app.subtitles.as_ref().map(|subs| subs.path.as_str())
}

#[test]
fn the_file_next_to_the_film_is_read_and_one_that_was_chosen_replaces_it() {
    let folder = scratch("subtitles");
    let (own, chosen, broken) = (folder.join("film.srt"), folder.join("chosen.srt"), folder.join("broken.srt"));
    for (file, text) in [(&own, LINE), (&chosen, LINE), (&broken, "nothing")] {
        std::fs::write(file, text).expect("a subtitle file");
    }
    let mut app = film(&folder);
    wait(&mut app);
    assert_eq!(shown(&app), Some(own.display().to_string().as_str()));
    app.load_subtitle_file(&chosen);
    wait(&mut app);
    assert_eq!(shown(&app), Some(chosen.display().to_string().as_str()));
    assert!(app.status.ends_with("chosen.srt") && !app.status_warn, "{:?}", app.status);
    app.load_subtitle_file(&broken);
    wait(&mut app);
    assert_eq!(app.status, "Could not read the subtitle file: broken.srt");
    assert!(app.status_warn);
    assert_eq!(shown(&app), Some(chosen.display().to_string().as_str()), "the one that worked stays");
}

/// The next film is chosen while the subtitles of this one are being read.
#[test]
fn late_subtitles_are_of_no_other_film() {
    let folder = scratch("subtitles-late");
    let file = folder.join("film.srt");
    std::fs::write(&file, LINE).expect("a subtitle file");
    let mut app = film(&folder);
    app.load_subtitle_file(&file);
    app.playlist.files.push(OTHER.into());
    app.select(1);
    std::thread::sleep(Duration::from_millis(100));
    app.poll_subtitles(&egui::Context::default());
    assert!(app.subtitles.is_none() && app.subtitles_rx.is_none() && app.chosen_rx.is_none());
}
