//! What closing the app would cut or lose: an update waits for the first, and the end of the Windows session, or of the
//! window, saves the second.

use std::ffi::OsString;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use craft_mcp::control_auth::testing::TestTokenDir;
use craft_update::updater::Action;
use eframe::SessionEndPhase;

use super::*;
use crate::engine::{EngineError, Event, Transport};
use crate::resume::{self, Playlist, Positions};
use crate::{LISTING_LIMIT, Listing};

/// A release with nothing for any system: even an app that forgets to refuse gets to no network and no file.
pub fn a_release() -> craft_update::Release {
    craft_update::Release {
        tag: "v99.0.0".into(),
        version: craft_update::parse_version("99.0.0"),
        name: "Local Player v99.0.0".into(),
        html_url: "https://github.com/Styx-Studios/Local-Player/releases/tag/v99.0.0".into(),
        assets: vec![craft_update::Asset { name: "nothing.txt".into(), size: 0, url: String::new(), sha256: None }],
        ..craft_update::Release::default()
    }
}

fn dark() -> Prefs {
    Prefs::new("en", ThemeMode::Dark)
}

fn english(name: &str) -> PlayerApp {
    app(name, dark())
}

pub const FILM: &str = "C:/media/film.mkv";
pub const OTHER: &str = "C:/media/other.mkv";

/// A window over the settings of `folder`, with `file` in its list and playing, `at` seconds from its start.
pub fn playing(folder: &Path, file: &str, at: f64) -> PlayerApp {
    let mut app = PlayerApp::new(start_in(folder.to_path_buf(), dark()), None);
    app.playlist.files = vec![file.into()];
    app.select(0);
    app.handle_engine_event(Event::DurationKnown(3600.0));
    app.handle_engine_event(Event::State(Transport::Playing));
    app.handle_engine_event(Event::PositionHint { position: at, duration: 3600.0 });
    app
}

pub fn saved_position(folder: &Path, file: &str) -> Option<f64> {
    Positions::open(folder).of(file)
}

/// One turn of the update card, with `answer` in the place of the real card's. Returns what the card was told about
/// closing the app, and whether the window was asked to close.
fn update_step(app: &mut PlayerApp, answer: Action) -> (bool, bool) {
    let mut answer = Some(answer);
    let mut told = None;
    let mut output = egui::Context::default().run_ui(egui::RawInput::default(), |ui| {
        if let Some(answer) = answer.take() {
            app.update_step(ui.ctx(), |_, _, can_close| {
                told = Some(can_close);
                answer
            });
        }
    });
    // Nothing paints here.
    output.textures_delta.clear();
    let asked = output.viewport_output.values().any(|view| view.commands.contains(&egui::ViewportCommand::Close));
    (told.expect("the card was asked"), asked)
}

#[test]
fn only_a_close_closes_the_app_and_a_page_opens_in_the_browser() {
    let mut app = english("update-card");
    assert_eq!(update_step(&mut app, Action::None), (true, false));
    let page = a_release().html_url;
    assert_eq!(update_step(&mut app, Action::OpenUrl(page.clone())), (true, false));
    assert_eq!(crate::system::opened(), [page]);
    assert_eq!(update_step(&mut app, Action::Close), (true, true));
}

#[test]
fn an_update_waits_for_the_file_dialog() {
    let mut app = english("update-dialog");
    app.pickers.pretend_open(true);
    assert_eq!(update_step(&mut app, Action::None), (false, false));
    app.pickers.pretend_open(false);
    assert_eq!(update_step(&mut app, Action::None), (true, false));
}

/// A folder holds the update until its files are in the list.
#[test]
fn an_update_waits_for_a_folder_being_read() {
    let mut app = english("update-folder");
    let folder = scratch("folder");
    std::fs::write(folder.join("a.mkv"), "x").expect("a media name");
    app.list_folder(folder.display().to_string());
    assert_eq!(update_step(&mut app, Action::None), (false, false));
    let deadline = Instant::now() + Duration::from_secs(20);
    while !app.listings.is_empty() {
        assert!(Instant::now() < deadline, "the folder was not read");
        std::thread::sleep(Duration::from_millis(5));
        app.drain_listings(&egui::Context::default());
    }
    assert_eq!(app.playlist.files, [folder.join("a.mkv").display().to_string()]);
    assert_eq!(update_step(&mut app, Action::None), (true, false));
}

/// One that never ends holds it only for a while, and one whose thread is gone not at all.
#[test]
fn a_folder_that_is_never_read_does_not_hold_the_update_for_ever() {
    let mut app = english("update-folder-stuck");
    let (_reading, files) = channel();
    let Some(since) = Instant::now().checked_sub(LISTING_LIMIT) else { return };
    app.listings.push(Listing { files, since });
    app.drain_listings(&egui::Context::default());
    assert_eq!(app.listings.len(), 1);
    assert_eq!(update_step(&mut app, Action::None), (true, false));
    app.listings.clear();
    let (gone, files) = channel();
    drop(gone);
    app.listings.push(Listing { files, since: Instant::now() });
    app.drain_listings(&egui::Context::default());
    assert!(app.listings.is_empty());
}

/// A request that arrived is answered before the app closes.
#[test]
fn an_update_waits_for_the_reply_to_an_agent() {
    let tmp = TestTokenDir::new("update-agent").expect("temp folder");
    let limits = craft_mcp::control_auth::AuthLimits::default();
    let control = crate::automation::control::Control::start_with(0, limits, |listener| tmp.establish(listener, None)).expect("a free port");
    let to = format!("127.0.0.1:{}", control.port());
    let source = TestTokenDir::lookup(&crate::automation::control::channel_name().expect("a name"), tmp.tokens());
    let mut app = english("update-agent");
    app.control = Some(control);
    assert_eq!(update_step(&mut app, Action::None), (true, false), "an open channel alone holds nothing");
    let agent = std::thread::spawn(move || {
        let mut remote = craft_mcp::remote::Remote::connect_authenticated(&to, source).expect("the channel");
        remote.call("app.info", serde_json::json!({})).expect("a reply")
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    while update_step(&mut app, Action::None).0 {
        assert!(Instant::now() < deadline, "the request never arrived");
        std::thread::sleep(Duration::from_millis(2));
    }
    // It counts from its arrival, a moment before the window can see it.
    while !agent.is_finished() {
        assert!(Instant::now() < deadline, "the request was never answered");
        app.pump_control(&egui::Context::default());
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(agent.join().expect("the agent")["backend"], "window");
    while !update_step(&mut app, Action::None).0 {
        assert!(Instant::now() < deadline, "the reply was written, and still holds the update");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Playing holds nothing (the position is saved), nor does a choice that could not be saved, which could wait for ever.
#[test]
fn an_update_does_not_wait_for_what_loses_nothing() {
    let mut app = playing(&scratch("update-free"), FILM, 40.0);
    app.settings_open = true;
    app.volume = 12.0;
    app.prefs.language = "es".into();
    assert!(app.store.is_pending(&app.prefs));
    assert_eq!(update_step(&mut app, Action::None), (true, false));
}

/// The real card, as each frame shows it: with work in progress, UPDATE AND RESTART is refused and nothing is installed.
///
/// A program run by cargo is offered only the download, unless a variable says otherwise, and a debug build alone
/// reads it: the test runs itself again with that variable.
#[cfg(debug_assertions)]
#[test]
fn the_update_card_of_the_frame_refuses_while_the_dialog_is_open() {
    const NAME: &str = "ui_tests::closing::the_update_card_of_the_frame_refuses_while_the_dialog_is_open";
    if std::env::var_os(craft_update::self_update::DEV_VAR).is_none() {
        let mut again = std::process::Command::new(std::env::current_exe().expect("this program"));
        again.args(["--exact", NAME, "--nocapture"]).env(craft_update::self_update::DEV_VAR, "1").env_remove("CRAFT_UPDATE_TEST_DIR");
        let again = again.output().expect("the program starts");
        let said = String::from_utf8_lossy(&again.stdout);
        assert!(again.status.success() && said.contains("1 passed"), "{said}\n{}", String::from_utf8_lossy(&again.stderr));
        return;
    }
    let mut harness = harness(english("update-refused"));
    harness.run_steps(2);
    harness.state_mut().pickers.pretend_open(true);
    harness.state_mut().updater.offer_without_a_pause(a_release());
    harness.run_steps(3);
    harness.get_by_label("UPDATE AND RESTART").click();
    harness.run_steps(3);
    harness.get_by_label_contains("Save or close your open work first");
    assert!(!harness.state().quit);
}

/// Windows ends the session with the film playing: everything is on the disk in the first call, and what changed until
/// the last one goes too. Nobody stops the film, which goes on if another app cancels.
#[test]
fn the_end_of_the_session_saves_everything_and_stops_nothing() {
    let folder = scratch("session");
    let mut app = playing(&folder, FILM, 120.0);
    (app.volume, app.muted, app.audio_language, app.playlist.panel_height) = (35.0, true, "jpn".into(), Some(150.0));
    app.before_the_session_ends(SessionEndPhase::Query);
    assert_eq!(saved_position(&folder, FILM), Some(120.0));
    assert_eq!(*resume::prefs(&folder).saved(), resume::Prefs { volume: 35.0, muted: true, audio_language: "jpn".into() });
    assert_eq!(*resume::playlist(&folder).saved(), Playlist { files: vec![FILM.into()], panel_height: Some(150.0) });
    assert!(app.transport == Transport::Playing && app.opened && app.idx == Some(0), "the film stopped");
    // Cancelled: nothing is written, and the film goes on from where it is.
    app.handle_engine_event(Event::PositionHint { position: 125.0, duration: 3600.0 });
    app.before_the_session_ends(SessionEndPhase::Cancelled);
    assert_eq!(saved_position(&folder, FILM), Some(120.0));
    app.before_the_session_ends(SessionEndPhase::Ending);
    assert_eq!(saved_position(&folder, FILM), Some(125.0));
}

/// What the window tells the app goes on to it.
#[test]
fn the_window_tells_the_app_that_the_session_ends() {
    let folder = scratch("session-window");
    let mut app = playing(&folder, FILM, 60.0);
    eframe::App::on_session_end(&mut app, &eframe::SessionEnding::new(SessionEndPhase::Cancelled));
    assert_eq!(saved_position(&folder, FILM), None);
    eframe::App::on_session_end(&mut app, &eframe::SessionEnding::new(SessionEndPhase::Ending));
    assert_eq!(saved_position(&folder, FILM), Some(60.0));
}

/// Two windows, a film in each: whichever closes last, both positions and both choices stay.
#[test]
fn the_window_that_closes_last_keeps_what_the_other_saved() {
    let folder = scratch("two-windows");
    let mut one = playing(&folder, FILM, 100.0);
    let mut other = playing(&folder, OTHER, 200.0);
    one.volume = 30.0;
    other.muted = true;
    drop(one);
    drop(other);
    assert_eq!((saved_position(&folder, FILM), saved_position(&folder, OTHER)), (Some(100.0), Some(200.0)));
    let prefs = resume::prefs(&folder);
    assert_eq!((prefs.saved().volume, prefs.saved().muted), (30.0, true));
}

/// A window that is closed with nothing playing says nothing of where the film was: another window, or this one before,
/// saved it.
#[test]
fn closing_after_a_stop_keeps_the_position() {
    let folder = scratch("stopped");
    let mut app = playing(&folder, FILM, 300.0);
    app.stop_playback();
    assert_eq!(saved_position(&folder, FILM), Some(300.0));
    let mut elsewhere = playing(&folder, FILM, 900.0);
    elsewhere.save_everything();
    drop(app);
    assert_eq!(saved_position(&folder, FILM), Some(900.0));
}

/// A file that does not open (a disk that is not there today) keeps its position; one that ends starts again.
#[test]
fn a_file_that_does_not_open_keeps_its_position() {
    let folder = scratch("not-opened");
    drop(playing(&folder, FILM, 300.0));
    let mut app = PlayerApp::new(start_in(folder.clone(), dark()), None);
    app.select(0);
    assert_eq!(app.resume_at, Some(300.0));
    app.handle_engine_event(Event::Error(EngineError::EngineStopped("a test".into())));
    app.handle_engine_event(Event::State(Transport::Stopped));
    app.handle_engine_event(Event::TrackFailed);
    drop(app);
    assert_eq!(saved_position(&folder, FILM), Some(300.0));

    let mut app = playing(&folder, FILM, 3599.0);
    app.handle_engine_event(Event::State(Transport::Stopped));
    app.handle_engine_event(Event::TrackEnded);
    drop(app);
    assert_eq!(saved_position(&folder, FILM), Some(0.0));
}

/// The film fails, or is stopped, a moment after it opens: the place saved before is worth more than that moment.
#[test]
fn the_first_seconds_keep_the_saved_position() {
    for fails in [true, false] {
        let folder = scratch("first-seconds");
        drop(playing(&folder, FILM, 1200.0));
        let mut app = playing(&folder, FILM, 2.0);
        if fails {
            app.handle_engine_event(Event::Error(EngineError::Decode("a test".into())));
            app.handle_engine_event(Event::State(Transport::Stopped));
            app.handle_engine_event(Event::TrackFailed);
        } else {
            app.stop_playback();
        }
        drop(app);
        assert_eq!(saved_position(&folder, FILM), Some(1200.0), "failed: {fails}");
    }
}

/// The save of every few seconds counts from the file that opened, not from the one before it.
#[test]
fn the_periodic_save_starts_again_with_each_file() {
    let mut app = playing(&scratch("periodic-again"), FILM, 77.0);
    let Some(long_ago) = Instant::now().checked_sub(Duration::from_secs(6)) else { return };
    app.last_resume_save = long_ago;
    app.playlist.files.push(OTHER.into());
    app.select(1);
    assert!(app.last_resume_save.elapsed() < Duration::from_secs(5));
}

/// The disk is gone, or the file is damaged, halfway: the place where it was stays, and the list goes on.
#[test]
fn a_file_that_fails_halfway_keeps_its_position() {
    let folder = scratch("halfway");
    let mut app = playing(&folder, FILM, 1200.0);
    app.playlist.files.push(OTHER.into());
    app.handle_engine_event(Event::Error(EngineError::Decode("a test".into())));
    app.handle_engine_event(Event::State(Transport::Stopped));
    app.handle_engine_event(Event::TrackFailed);
    assert_eq!(saved_position(&folder, FILM), Some(1200.0));
    assert_eq!(app.idx, Some(1));
    drop(app);
    assert_eq!((saved_position(&folder, FILM), saved_position(&folder, OTHER)), (Some(1200.0), None));
}

/// The same when it is the picture that fails, and the end of a film with no sound, which the picture tells.
#[test]
fn only_the_end_of_the_picture_sets_the_position_back() {
    use crate::engine::{ErrorKind, VideoInfo, VideoMsg, VideoPipeline};
    let info = VideoInfo { width: 64, height: 36, fps: 25.0, duration: 3600.0, par: (1, 1), hdr_peak_nits: None };
    let refused = || VideoMsg::Error { generation: 0, kind: ErrorKind::Decode, detail: "a test".into() };
    for (says, has_audio, at, saved) in
        [(refused(), true, 1200.0, 1200.0), (refused(), false, 1200.0, 1200.0), (VideoMsg::End { generation: 0 }, false, 3500.0, 0.0)]
    {
        let folder = scratch("picture");
        let mut app = playing(&folder, FILM, at);
        app.playlist.files.push(OTHER.into());
        let (pipeline, decoder) = VideoPipeline::scripted(info, has_audio);
        app.handle_engine_event(Event::VideoOpened(pipeline));
        decoder.send(says).expect("the pipeline is there");
        app.pump_video(&egui::Context::default());
        assert!(app.video.is_none() && app.idx == Some(1), "the list did not go on");
        drop(app);
        assert_eq!((saved_position(&folder, FILM), saved_position(&folder, OTHER)), (Some(saved), None));
    }
}

/// The window closes just after the next file is chosen, before the engine opens it: the position is still the previous
/// file's, and that file's alone.
#[test]
fn a_file_that_is_still_opening_keeps_its_position() {
    let folder = scratch("opening");
    drop(playing(&folder, OTHER, 300.0));
    let mut app = playing(&folder, FILM, 100.0);
    app.playlist.files.push(OTHER.into());
    app.select(1);
    drop(app);
    assert_eq!((saved_position(&folder, FILM), saved_position(&folder, OTHER)), (Some(100.0), Some(300.0)));

    // One that was never played does not get a position either.
    let folder = scratch("opening-new");
    let mut app = playing(&folder, FILM, 100.0);
    app.playlist.files.push(OTHER.into());
    app.select(1);
    drop(app);
    assert_eq!((saved_position(&folder, FILM), saved_position(&folder, OTHER)), (Some(100.0), None));
}

fn drain(app: &mut PlayerApp) {
    for event in app.engine.poll() {
        app.handle_engine_event(event);
    }
}

/// The engine was still talking about a file when the next one was chosen, or when the person stopped it: none of that
/// is the new one's, nor opens the one that was stopped.
#[test]
fn what_the_engine_says_late_changes_no_position() {
    let folder = scratch("late-events");
    drop(playing(&folder, OTHER, 300.0));
    let mut app = PlayerApp::new(start_in(folder.clone(), dark()), None);
    app.playlist.files = vec![FILM.into(), OTHER.into()];
    let (engine, says) = crate::engine::PlayerEngine::scripted();
    app.engine = engine;
    let opened = |of: u64, at: f64| {
        says(of, Event::DurationKnown(3600.0));
        says(of, Event::State(Transport::Playing));
        says(of, Event::PositionHint { position: at, duration: 3600.0 });
    };
    app.select(0);
    opened(1, 100.0);
    drain(&mut app);
    app.select(1);
    opened(1, 101.0);
    says(1, Event::State(Transport::Stopped));
    says(1, Event::TrackEnded);
    drain(&mut app);
    assert!(!app.opened && app.duration == 0.0 && app.idx == Some(1), "the previous file's");
    app.stop_playback();
    opened(2, 0.5);
    drain(&mut app);
    assert!(!app.opened && app.transport == Transport::Stopped, "it was stopped");
    drop(app);
    assert_eq!((saved_position(&folder, FILM), saved_position(&folder, OTHER)), (Some(100.0), Some(300.0)));
}

/// The save of every few seconds, through the real frame.
#[test]
fn the_position_is_saved_while_the_film_plays() {
    let folder = scratch("periodic");
    let mut app = playing(&folder, FILM, 77.0);
    let Some(long_ago) = Instant::now().checked_sub(Duration::from_secs(6)) else { return };
    app.last_resume_save = long_ago;
    let mut harness = harness(app);
    let deadline = Instant::now() + Duration::from_secs(20);
    while saved_position(&folder, FILM).is_none() {
        assert!(Instant::now() < deadline, "the position was not saved");
        harness.run_steps(1);
    }
    assert_eq!(saved_position(&folder, FILM), Some(77.0));
}

/// The disk is busy when the time to save comes: the frame doesn't wait for it, and the window that closes meanwhile
/// leaves its last position, not the one that the thread had.
#[test]
fn closing_while_the_thread_saves_keeps_the_last_position() {
    let folder = scratch("closing-thread");
    let mut app = playing(&folder, FILM, 77.0);
    let Some(long_ago) = Instant::now().checked_sub(Duration::from_secs(6)) else { return };
    app.last_resume_save = long_ago;
    let other = std::fs::File::options().create(true).truncate(false).write(true).open(folder.join("resume.lock")).expect("the lock's file");
    other.lock().expect("another window is saving");
    let mut harness = harness(app);
    harness.run_steps(1);
    assert!(!harness.state().save_failed, "the frame waited for the file, in vain");
    harness.state_mut().handle_engine_event(Event::PositionHint { position: 82.0, duration: 3600.0 });
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        drop(other);
    });
    drop(harness);
    release.join().expect("the other window");
    assert_eq!(saved_position(&folder, FILM), Some(82.0));
}

/// The save of the thread fails: the log says so, once, as it does for one made here.
#[test]
fn a_save_of_the_thread_that_failed_is_told() {
    let folder = scratch("thread-refused");
    let mut app = playing(&folder, FILM, 77.0);
    let Some(long_ago) = Instant::now().checked_sub(Duration::from_secs(6)) else { return };
    app.last_resume_save = long_ago;
    std::fs::create_dir(folder.join("resume.json")).expect("a folder where the file goes");
    let mut harness = harness(app);
    let deadline = Instant::now() + Duration::from_secs(20);
    while !harness.state().save_failed {
        assert!(Instant::now() < deadline, "nothing was told");
        harness.run_steps(1);
    }
    std::fs::remove_dir(folder.join("resume.json")).expect("the folder goes");
    drop(harness);
    assert_eq!(saved_position(&folder, FILM), Some(77.0));
}

/// A choice that can't be written says so, and holds in this window; a position that can't, which nobody chose, is told
/// to the log alone. Both are tried again.
#[test]
fn what_could_not_be_saved_is_told_and_tried_again() {
    let folder = scratch("refused");
    let mut app = playing(&folder, FILM, 50.0);
    // Folders where the files go.
    for name in ["config.json", "resume.json"] {
        std::fs::create_dir(folder.join(name)).expect("a folder");
    }
    app.status.clear();
    app.remember_current();
    app.save_positions();
    assert!(app.status.is_empty() && app.save_failed, "{:?}", app.status);
    app.set_mode(&egui::Context::default(), ThemeMode::Light);
    assert!(app.status.starts_with("the settings could not be saved") && app.status_warn, "{:?}", app.status);
    assert_eq!(app.prefs.mode(), ThemeMode::Light, "the choice holds in this window");
    for name in ["config.json", "resume.json"] {
        std::fs::remove_dir(folder.join(name)).expect("the folder goes");
    }
    app.before_the_session_ends(SessionEndPhase::Query);
    assert_eq!((saved_prefs(&app).mode(), saved_position(&folder, FILM)), (ThemeMode::Light, Some(50.0)));
    assert!(!app.save_failed);
}

/// "Open with" on a file whose name is not valid text: the others open, and the window says that it left one out.
#[test]
fn a_file_name_that_is_not_text_does_not_stop_the_others() {
    let mut start = start("not-text", dark());
    let not_text = |before: &str, after: &str| {
        let mut name = crate::automation::launch::not_text(before);
        name.push(after);
        name
    };
    start.args = vec![not_text("C:/media/film", ".mkv"), OsString::from(OTHER)];
    crate::i18n::set_language("en");
    let app = PlayerApp::new(start, None);
    assert_eq!((app.playlist.files.as_slice(), app.idx), ([OTHER.to_owned()].as_slice(), Some(0)));
    assert!(app.status.contains("not valid text") && app.status_warn, "{:?}", app.status);
}
