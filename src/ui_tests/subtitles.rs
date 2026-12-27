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

/// From a file of the person's, the C key goes to the tracks of the film, from the first on, even if there is only one.
#[test]
fn the_c_key_goes_from_a_file_to_the_tracks_of_the_film() {
    let folder = scratch("subtitles-key");
    let file = folder.join("chosen.srt");
    std::fs::write(&file, LINE).expect("a subtitle file");
    let subs = Arc::new(crate::subtitle::Subtitles::load(&file).expect("a subtitle"));
    let track = |language: &str| crate::subtitle::Embedded { subs: subs.clone(), language: language.into(), codec: "subrip".into() };
    let language = |app: &PlayerApp| match &app.subtitle_source {
        crate::SubtitleSource::Embedded { language, .. } => language.clone(),
        crate::SubtitleSource::External => "a file".into(),
        crate::SubtitleSource::None => "none".into(),
    };
    for (tracks, seen) in [(vec!["por", "eng"], ["por", "eng", "por"]), (vec!["por"], ["por", "por", "por"]), (vec![], ["a file"; 3])] {
        let mut app = film(&folder);
        wait(&mut app);
        app.on_embedded_ready(tracks.into_iter().map(track).collect());
        app.load_subtitle_file(&file);
        wait(&mut app);
        assert_eq!(language(&app), "a file");
        for expected in seen {
            app.cycle_subtitle_track();
            assert_eq!(language(&app), expected);
        }
    }
}

/// The next film is chosen while the subtitles of this one are being read.
#[test]
fn late_subtitles_are_of_no_other_film() {
    let folder = scratch("subtitles-late");
    let file = folder.join("film.srt");
    std::fs::write(&file, LINE).expect("a subtitle file");
    let subs = || crate::subtitle::Subtitles::load(&file).expect("a subtitle");
    for next in [false, true] {
        let mut app = film(&folder);
        wait(&mut app);
        (app.subtitles, app.subtitle_source) = (None, crate::SubtitleSource::None);
        // In the place of the threads, which end when the test says.
        let ((tell_found, found), (tell_chosen, chosen)) = (std::sync::mpsc::channel(), std::sync::mpsc::channel());
        (app.subtitles_rx, app.chosen_rx) = (Some(found), Some(chosen));
        if next {
            app.playlist.files.push(OTHER.into());
            app.select(1);
        }
        let found = tell_found.send(crate::subtitle::Found::External(subs()));
        let chosen = tell_chosen.send(("film.srt".into(), Ok(subs())));
        assert_eq!((found.is_err(), chosen.is_err()), (next, next), "whether they were refused");
        app.poll_subtitles(&egui::Context::default());
        assert_eq!(app.subtitles.is_none(), next);
    }
}
