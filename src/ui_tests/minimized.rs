//! The window is minimized: `eframe` calls `App::logic` alone, and the player goes on without anybody looking.

use super::closing::{FILM, OTHER, playing, saved_position};
use super::*;
use crate::engine::{EngineError, ErrorKind, Event, PlayerEngine, Transport, VideoInfo, VideoMsg, VideoPipeline};

/// One turn of `App::logic` as `eframe` calls it, with the window minimized or back on the screen.
fn logic(app: &mut PlayerApp, minimized: bool) {
    let mut input = egui::RawInput::default();
    input.viewports.entry(egui::ViewportId::ROOT).or_default().minimized = Some(minimized);
    let _ = egui::Context::default().run_logic(&input, |ctx| eframe::App::logic(app, ctx, &mut eframe::Frame::_new_kittest()));
}

/// The end of a file comes: the next one starts, and the position of the first is saved, as with the window open.
#[test]
fn the_list_goes_on_with_the_window_minimized() {
    let folder = scratch("minimized");
    let mut app = playing(&folder, FILM, 1200.0);
    app.playlist.files.push(OTHER.into());
    let (engine, says) = PlayerEngine::scripted();
    app.engine = engine;
    says(0, Event::PositionHint { position: 3600.0, duration: 3600.0 });
    says(0, Event::State(Transport::Stopped));
    says(0, Event::TrackEnded);
    logic(&mut app, true);
    assert_eq!(app.idx, Some(1));
    assert_eq!(saved_position(&folder, FILM), Some(0.0));
}

/// Minimized, it wakes ten times a second only while something goes on: not for ever after the last file didn't open.
#[test]
fn a_minimized_window_rests_when_nothing_plays() {
    let wakes_after = |app: &PlayerApp| {
        let ctx = egui::Context::default();
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = asked.clone();
        ctx.set_request_repaint_callback(move |info| seen.lock().unwrap().push(info.delay));
        app.wake_again(&ctx);
        asked.lock().unwrap().iter().min().map(std::time::Duration::as_millis)
    };
    let mut app = playing(&scratch("minimized-rest"), FILM, 1200.0);
    app.hidden = true;
    assert_eq!(wakes_after(&app), Some(100));
    app.select(0);
    app.transport = Transport::Stopped;
    assert_eq!(wakes_after(&app), Some(100), "it is opening");
    app.handle_engine_event(Event::Error(EngineError::Open("a test".into())));
    app.handle_engine_event(Event::State(Transport::Stopped));
    app.handle_engine_event(Event::TrackFailed);
    assert!(!app.opened);
    assert_eq!(wakes_after(&app), Some(1000));
}

fn picture(pts: f64) -> crate::video::Frame {
    crate::video::Frame {
        width: 2,
        height: 2,
        chroma: filmcraft_frame::Chroma::C420,
        bits: 8,
        planes: crate::video::Planes::U8([Arc::new(vec![0; 4]), Arc::new(vec![0]), Arc::new(vec![0])]),
        color: Default::default(),
        pts,
    }
}

/// The list goes on past a file the player has no format for, and still says which and why.
#[test]
fn the_reason_stays_when_the_list_goes_on() {
    let mut app = playing(&scratch("unsupported"), FILM, 0.0);
    app.playlist.files.push(OTHER.into());
    app.handle_engine_event(Event::Error(EngineError::Unsupported("a test".into())));
    app.handle_engine_event(Event::TrackFailed);
    assert_eq!(app.idx, Some(1));
    let said = app.error_text(ErrorKind::Unsupported);
    assert_eq!(app.status, format!("{}: {said}", crate::file_name(FILM)));
    assert_ne!(said, app.error_text(ErrorKind::Open));
    app.handle_engine_event(Event::TrackEnded);
    app.select(0);
    assert!(app.status.is_empty());
}

/// A film with no sound says why. What the app says by itself just after, of its tracks and subtitles, is no reason to
/// take that away; the answer to a key is.
#[test]
fn a_warning_is_not_replaced_by_what_nobody_asked_for() {
    let folder = scratch("warning-stays");
    let file = folder.join("a.srt");
    std::fs::write(&file, "1\n00:00:01,000 --> 00:00:02,000\nA line\n").expect("a subtitle");
    let subs = Arc::new(crate::subtitle::Subtitles::load(&file).expect("a subtitle"));
    let subtitles = || vec![crate::subtitle::Embedded { subs: subs.clone(), language: "eng".into(), codec: "subrip".into() }];
    let track = || crate::engine::AudioTrackInfo {
        language: "jpn".into(),
        title: String::new(),
        codec: "AAC".into(),
        channels: 2,
        default: false,
        forced: false,
    };
    let tracks = |active| Event::AudioTracks { path: FILM.into(), tracks: vec![track(), track()], active };
    let mut app = playing(&folder, FILM, 0.0);
    app.handle_engine_event(Event::Error(EngineError::UnsupportedSound("a test".into())));
    let warning = app.error_text(ErrorKind::UnsupportedSound);
    app.handle_engine_event(tracks(0));
    app.on_embedded_ready(subtitles());
    assert_eq!((app.status.as_str(), app.status_warn), (warning, true));
    app.handle_engine_event(tracks(1));
    assert!(app.status != warning && !app.status_warn, "{:?}", app.status);
    app.on_embedded_ready(subtitles());
    assert!(app.status.contains("subrip"), "{:?}", app.status);
}

/// The file was opening at a saved place, and the person asked for the start: the picture goes there with the sound.
#[test]
fn a_seek_while_the_file_opens_reaches_the_picture() {
    let mut app = playing(&scratch("seek-while-opening"), FILM, 1200.0);
    let info = VideoInfo { width: 2, height: 2, fps: 25.0, duration: 3600.0, par: (1, 1), hdr_peak_nits: None };
    app.seek_to(0.0);
    app.handle_engine_event(Event::VideoOpened(VideoPipeline::scripted(info, true).0));
    assert_eq!(app.video.as_ref().map(|video| video.generation), Some(1));
}

/// The picture is asked for again, at the place of the sound, only when the window is back.
#[test]
fn a_minimized_window_keeps_no_pictures_and_asks_for_the_right_one_when_it_is_back() {
    let mut app = playing(&scratch("minimized-film"), FILM, 1200.0);
    let info = VideoInfo { width: 2, height: 2, fps: 25.0, duration: 3600.0, par: (1, 1), hdr_peak_nits: None };
    let (pipeline, decoder) = VideoPipeline::scripted(info, true);
    app.handle_engine_event(Event::VideoOpened(pipeline));
    let generation = |app: &PlayerApp| app.video.as_ref().map(|video| video.generation);
    logic(&mut app, true);
    decoder.send(VideoMsg::Frame { frame: picture(1e6), generation: 0 }).expect("the pipeline is there");
    logic(&mut app, true);
    assert!(app.video_frames.is_empty(), "a picture was kept for nobody");
    assert_eq!(generation(&app), Some(0));
    logic(&mut app, false);
    logic(&mut app, false);
    assert_eq!(generation(&app), Some(1), "one seek, to where the sound is");
    // The one that was still on its way is of before.
    decoder.send(VideoMsg::Frame { frame: picture(1e6), generation: 0 }).expect("the pipeline is there");
    decoder.send(VideoMsg::Frame { frame: picture(1e6), generation: 1 }).expect("the pipeline is there");
    logic(&mut app, false);
    assert_eq!(app.video_frames.len(), 1);
}
