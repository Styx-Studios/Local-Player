//! The tests stay out of the system of whoever runs them: its settings, its updates, its programs, its dialogs and its
//! sound.
//! Said of the text of the sources, so nothing of the system is read to prove it.

use std::path::{Path, PathBuf};

/// The one file that reaches the system, and the declaration that leaves it out of the test program.
const REAL: &str = "system/real.rs";
const LEFT_OUT: &str = "#[cfg(not(test))]\nmod real;";

/// The one that opens the sound output, and what puts another in its place in the test program.
const SOUND: &str = "engine/output.rs";
const SOUND_LEFT_OUT: &str = "#[cfg_attr(test, path = \"output_double.rs\")]\nmod output;";

/// The ways to the system, as they are written in Rust: the person's folders and the file of the statistics, what opens
/// a page, the native dialogs, the sound output, the hardware decoders and an updater, which has the person's folders
/// unless told otherwise.
const REACHES: [&str; 13] = [
    "\"APPDATA\"",
    "\"LOCALAPPDATA\"",
    "\"XDG_CONFIG_HOME\"",
    "\"XDG_DATA_HOME\"",
    "\"HOME\"",
    "\"LOCALPLAYER_STATS\"",
    "home_dir(",
    "ShellExecute",
    "xdg-open",
    "rfd::",
    "cpal::",
    "filmcraft_hwdec::",
    "Updater::new(",
];

/// What a test must not do by itself: start a program (it may only run itself again), open the channel or look for
/// the app with the person's token folder, make a temporary folder that nobody removes, and change the environment of
/// the tests that run beside it.
const NOT_IN_TESTS: [&str; 6] =
    ["Command::new(", "Control::start(", "establish_with_variable(", "reach_app_with_variable(", "temp_dir()", "set_var("];

fn rs_files(folder: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(folder).expect("a source folder") {
        let path = entry.expect("an entry").path();
        if path.is_dir() {
            rs_files(&path, found);
        } else if path.extension().is_some_and(|e| e == "rs") {
            found.push(path);
        }
    }
}

fn code(text: &str) -> impl Iterator<Item = (usize, &str)> {
    text.lines().enumerate().map(|(n, line)| (n + 1, line)).filter(|(_, line)| !line.trim_start().starts_with("//"))
}

#[test]
fn the_code_that_reaches_the_system_is_not_in_the_test_program() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rs_files(&src, &mut files);
    let mut found = Vec::new();
    for path in &files {
        let name = path.strip_prefix(&src).expect("inside src").to_string_lossy().replace('\\', "/");
        // The file that may, and these lists.
        if [REAL, SOUND, "system_tests.rs"].contains(&name.as_str()) {
            continue;
        }
        let text = std::fs::read_to_string(path).expect("a source file");
        for (n, line) in code(&text) {
            // A table of names, which asks nothing of the system.
            let line = &line.replace("filmcraft_hwdec::codec::taken(", "");
            // The double's updater: the lines after it give it folders of the test's.
            let double = name == "system/double.rs" && line.contains("Updater::new(");
            found.extend(REACHES.iter().filter(|what| line.contains(**what) && !double).map(|what| format!("{name}:{n}: {what}")));
        }
        if name == "scratch.rs" {
            continue;
        }
        // The files of tests, and the tests at the end of the others.
        let whole = name.ends_with("_tests.rs") || name.starts_with("ui_tests/") || name == "system/double.rs";
        let tests = if whole { text.as_str() } else { text.split_once("mod tests {").map_or("", |(_, tests)| tests) };
        for (_, line) in code(tests).filter(|(_, line)| !line.contains("Command::new(std::env::current_exe()")) {
            found.extend(NOT_IN_TESTS.iter().filter(|what| line.contains(**what)).map(|what| format!("the tests of {name}: {what}")));
        }
    }
    assert!(found.is_empty(), "reaches the system outside {REAL}:\n{}", found.join("\n"));
    let read = |name: &str| std::fs::read_to_string(src.join(name)).expect("a source file").replace('\r', "");
    let declared = read("system.rs");
    assert!(declared.contains(LEFT_OUT) && declared.matches("mod real;").count() == 1, "{REAL} is compiled in the tests");
    let engine = read("engine/mod.rs");
    assert!(engine.contains(SOUND_LEFT_OUT) && engine.matches("mod output;").count() == 1, "{SOUND} is compiled in the tests");
    let double = read("system/double.rs");
    assert_eq!(
        (double.matches("Updater::new(").count(), double.matches(".with_paths(").count()),
        (1, 1),
        "the double's updater has the real folders"
    );
}

/// The variable of the control token leaves the environment in one place, at the top of `main`, where the process has one
/// thread; and no line for stderr can take the app down (`say!`).
#[test]
fn the_environment_changes_in_one_place_and_a_closed_stderr_harms_nothing() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rs_files(&src, &mut files);
    let (mut changes, mut panics) = (Vec::new(), Vec::new());
    for path in &files {
        let name = path.strip_prefix(&src).expect("inside src").to_string_lossy().replace('\\', "/");
        if ["system_tests.rs", "scratch.rs"].contains(&name.as_str()) {
            continue;
        }
        let text = std::fs::read_to_string(path).expect("a source file");
        for (n, line) in code(&text) {
            if line.contains("remove_var(") || line.contains("set_var(") {
                changes.push(name.clone());
            }
            if line.contains("eprint") || line.contains("println!") || line.contains("print!(") {
                panics.push(format!("{name}:{n}: {line}"));
            }
        }
    }
    assert_eq!(changes, ["main.rs"], "the environment changes with other threads running");
    assert!(panics.is_empty(), "these panic when nobody reads:\n{}", panics.join("\n"));
}

/// The tests that run the program itself do it in one place, away from every folder of the person's.
#[test]
fn the_program_runs_isolated_in_the_tests() {
    let tests = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let mut files = Vec::new();
    rs_files(&tests, &mut files);
    assert!(!files.is_empty());
    for path in files {
        let text = std::fs::read_to_string(&path).expect("a test file");
        let started = code(&text).filter(|(_, line)| line.contains("Command::new(")).count();
        assert!(started <= 1, "{}: the program is started in more than one place", path.display());
        for variable in ["APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME", "XDG_CACHE_HOME", "XDG_DATA_HOME", "CRAFT_UPDATE_TEST_DIR"] {
            assert!(started == 0 || text.contains(&format!("\"{variable}\"")), "{}: {variable} is the person's", path.display());
        }
    }
}

/// The settings and the logs stay where every version has kept them (these are the paths of the 0.9.5).
#[test]
fn the_folders_are_where_they_have_always_been() {
    let (roaming, xdg, home) = (Some("C:/Users/someone/AppData/Roaming"), Some("/xdg"), Some("/home/someone"));
    let given = |variable: Option<&str>| variable.map(Into::into);
    let settings = |a, b, c| super::settings_under(given(a), given(b), given(c));
    assert_eq!(settings(roaming, xdg, home), Path::new("C:/Users/someone/AppData/Roaming/local-player-rs"));
    assert_eq!(settings(None, xdg, home), Path::new("/xdg/local-player-rs"));
    assert_eq!(settings(None, None, home), Path::new("/home/someone/.config/local-player-rs"));
    assert_eq!(settings(None, None, None), Path::new("./.config/local-player-rs"));
    let logs = |a, b, c| super::logs_under(given(a), given(b), given(c));
    assert_eq!(logs(roaming, xdg, home), Some("C:/Users/someone/AppData/Roaming/local-player-rs/logs".into()));
    assert_eq!(logs(None, xdg, home), Some("/xdg/local-player-rs/logs".into()));
    assert_eq!(logs(None, None, home), Some("/home/someone/.local/share/local-player-rs/logs".into()));
    assert_eq!(logs(None, None, None), None);
    // Each variable goes to its own place.
    let real = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join(REAL)).expect("a source file");
    for call in [
        r#"super::settings_under(std::env::var_os("APPDATA"), std::env::var_os("XDG_CONFIG_HOME"), std::env::var_os("HOME"))"#,
        r#"super::logs_under(std::env::var_os("APPDATA"), std::env::var_os("XDG_DATA_HOME"), std::env::var_os("HOME"))"#,
    ] {
        assert!(real.contains(call), "{REAL}: {call}");
    }
}

/// An engine of a test makes no sound, not even the one with the thread.
#[test]
fn the_engine_of_a_test_has_no_sound_output() {
    let mut engine = crate::engine::PlayerEngine::new(std::sync::Arc::new(crate::metrics::Metrics::new()));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        if let Some(event) = engine.poll().into_iter().next() {
            let crate::engine::Event::Error(why) = event else { panic!("{event:?}") };
            assert!(why.to_string().contains("a test has no sound output"), "{why}");
            return;
        }
        assert!(std::time::Instant::now() < deadline, "the engine said nothing");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// The updater of a test takes its window lock in a folder of the test's.
#[test]
fn the_updater_of_a_test_has_no_network_and_folders_of_its_own() {
    let mut updater = super::updater();
    let ctx = egui::Context::default();
    updater.check_now(&ctx);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while *updater.status() == craft_update::updater::Status::Checking {
        assert!(std::time::Instant::now() < deadline, "the check did not end");
        std::thread::sleep(std::time::Duration::from_millis(5));
        updater.tick(&ctx);
    }
    let craft_update::updater::Status::Failed(why) = updater.status() else { panic!("{:?}", updater.status()) };
    assert!(why.contains("a test has no network"), "{why}");
}
