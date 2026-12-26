//! What the tests get in the place of the system (see `system.rs`).

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::Arc;

use craft_update::Paths;
use craft_update::updater::Updater;

use super::Dialog;
use crate::engine::PlayerEngine;
use crate::metrics::Metrics;
use crate::scratch;

thread_local! {
    static OPENED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

pub fn settings_folder() -> PathBuf {
    scratch::folder("settings")
}

pub fn log_folder() -> Option<PathBuf> {
    Some(scratch::folder("logs"))
}

pub fn stats_file() -> Option<PathBuf> {
    None
}

/// An updater with folders of its own, and no network: a check fails.
pub fn updater() -> Updater {
    Updater::new(&crate::APP, crate::CURRENT_VERSION)
        .with_paths(Paths::under(&scratch::folder("updater")))
        .with_source(Arc::new(|| Err("a test has no network".into())))
}

/// An engine with no thread and no sound output: what it is asked goes nowhere.
pub fn engine(_metrics: Arc<Metrics>) -> PlayerEngine {
    PlayerEngine::detached()
}

pub fn register_hardware_decoders() -> String {
    "none in a test".into()
}

/// Nothing is asked of the graphics card.
pub fn hardware_decoding(_codec: &str, _width: u32, _height: u32, _pixel_format: &str) -> String {
    "none in a test".into()
}

/// A dialog that is cancelled at once.
pub fn pick(asked: Dialog) -> Option<PathBuf> {
    let Dialog { folder, filter, start: _start } = asked;
    assert!(!folder || filter.is_none(), "a dialog for a folder lists no files");
    assert!(filter.is_none_or(|(_, extensions)| !extensions.is_empty()), "a filter that lists nothing");
    None
}

pub fn open(address: &str) -> Result<(), String> {
    OPENED.with_borrow_mut(|opened| opened.push(address.to_owned()));
    Ok(())
}

/// What this test asked the system to open.
pub fn opened() -> Vec<String> {
    OPENED.with_borrow(Clone::clone)
}
