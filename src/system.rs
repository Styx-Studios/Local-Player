//! What the app reaches of the computer of whoever uses it: the settings and log folders, the CSV of
//! `LOCALPLAYER_STATS`, the updater (its network, its folders and its window lock), the program that opens a page,
//! the native dialogs, the hardware decoders and the thread that plays on the sound output.
//!
//! The tests get `double.rs` in the place of `real.rs`: the same functions, over temporary folders and memory. The
//! real ones are not even compiled there, so no test can write the person's settings, take the real `window.lock`,
//! open a program or make a sound (`system_tests.rs` refuses a way to the system anywhere else).

use std::ffi::OsString;
use std::path::PathBuf;

#[cfg(test)]
mod double;
#[cfg(not(test))]
mod real;

#[cfg(test)]
pub use double::{engine, hardware_decoding, log_folder, open, opened, pick, register_hardware_decoders, settings_folder, stats_file, updater};
#[cfg(not(test))]
pub use real::{engine, hardware_decoding, log_folder, open, pick, register_hardware_decoders, settings_folder, stats_file, updater};

/// A native dialog: what it asks for, and where it starts.
#[derive(Debug, Clone, Default)]
pub struct Dialog {
    /// A folder is asked for, and not a file.
    pub folder: bool,
    /// The kind of file it lists, by name, and its extensions.
    pub filter: Option<(String, &'static [&'static str])>,
    pub start: Option<PathBuf>,
}

/// The settings folder, from the values of `APPDATA`, `XDG_CONFIG_HOME` and `HOME`: `%APPDATA%\local-player-rs` on
/// Windows, `$XDG_CONFIG_HOME/local-player-rs` or `~/.config/local-player-rs` elsewhere.
fn settings_under(appdata: Option<OsString>, xdg_config: Option<OsString>, home: Option<OsString>) -> PathBuf {
    appdata
        .or(xdg_config)
        .map(PathBuf::from)
        .unwrap_or_else(|| home.map_or_else(|| PathBuf::from("."), PathBuf::from).join(".config"))
        .join(crate::APP_ID)
}

/// The folder of the session logs, from the values of `APPDATA`, `XDG_DATA_HOME` and `HOME`; none without any.
fn logs_under(appdata: Option<OsString>, xdg_data: Option<OsString>, home: Option<OsString>) -> Option<PathBuf> {
    let data = appdata.or(xdg_data).map(PathBuf::from).or_else(|| home.map(|home| PathBuf::from(home).join(".local").join("share")));
    data.map(|data| data.join(crate::APP_ID).join("logs"))
}

#[cfg(test)]
#[path = "system_tests.rs"]
mod tests;
