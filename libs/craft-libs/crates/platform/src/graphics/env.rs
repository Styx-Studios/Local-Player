//! `WGPU_BACKEND`, read so that a value naming no backend counts as no choice at all.

use eframe::wgpu::Backends;

const VARIABLE: &str = "WGPU_BACKEND";

/// `choice`, unless it is the empty set wgpu's own `Backends::from_env` makes of a value it
/// doesn't know: nobody asked for a window with no backend.
pub(super) fn given(choice: Option<Backends>) -> Option<Backends> {
    choice.filter(|backends| !backends.is_empty())
}

/// What `WGPU_BACKEND` is set to, if it is.
pub(super) fn value() -> Option<String> {
    std::env::var_os(VARIABLE).map(|value| value.to_string_lossy().into_owned())
}

/// The backends the `value` of `WGPU_BACKEND` asks for in a build that has `enabled`; `None` when
/// it isn't set, or names no backend of the build (a warning says so).
pub(super) fn asked(value: Option<&str>, enabled: Backends) -> Option<Backends> {
    let asked = named_backends(value?, enabled);
    if asked.is_none() {
        log::warn!("graphics: {VARIABLE} names no backend this build has; ignored");
    }
    asked
}

/// The backends of `enabled` that `value` (a comma-separated list) names, whatever else it says.
/// `None` when that leaves nothing: wgpu reads such a value as an empty set, and an instance made
/// from an empty set opens no window.
pub(super) fn named_backends(value: &str, enabled: Backends) -> Option<Backends> {
    given(Some(Backends::from_comma_list(value) & enabled))
}
