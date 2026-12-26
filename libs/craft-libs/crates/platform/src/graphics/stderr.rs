//! Whether anybody can read what the app writes to stderr.

use std::io::IsTerminal;

/// Whether what the app writes to stderr goes nowhere. So it is for whoever opens the app from the
/// Explorer, the Start menu or the system's autostart (no handle at all), after an update or from
/// another app, which start it with the null device, and at a prompt that a windowed program does
/// not write to. A terminal, a file and a pipe have somebody at the other end, or will.
pub(super) fn is_lost() -> bool {
    lost(std::io::stderr().is_terminal(), character_device())
}

/// [`is_lost`] from what the system says of the handle: whether a terminal answers under it, and
/// whether it is a character device (`None`: it is no handle of anything). The null device is the
/// character device that is not a terminal.
pub(super) fn lost(terminal: bool, character_device: Option<bool>) -> bool {
    !terminal && character_device.unwrap_or(true)
}

/// Whether the handle of stderr is a character device; `None` when there is none, or none that the
/// system knows.
#[cfg(windows)]
fn character_device() -> Option<bool> {
    let kind = winapi_util::file::typ(winapi_util::HandleRef::stderr()).ok()?;
    (!kind.is_unknown()).then(|| kind.is_char())
}

/// Off Windows there is no message box to choose: the text always goes to stderr.
#[cfg(not(windows))]
fn character_device() -> Option<bool> {
    Some(false)
}
