//! ArtCraft Launcher updating itself.
//!
//! The new version is downloaded and verified like any Craft App, then swapped in the way this
//! copy was installed. A small helper process waits for this launcher to exit, finishes anything
//! that can't happen while it runs (Windows locks a running exe), and starts the new one. The
//! launcher has to exit first anyway: it holds the single-instance lock, and a new copy started
//! while it runs would only ask it to show its window.
//!
//! | Installed as | Swap |
//! |---|---|
//! | macOS `.app` | copy the new bundle from the DMG over this one (fine while running), reopen it |
//! | Windows MSI (any folder, for one account or everyone) | after exit, run the new MSI in the copy's own context (everyone asks for permission), then start the exe it registers |
//! | Windows portable zip | after exit, unzip over this folder (settings in `ArtCraftLauncherData` stay) |
//! | Linux AppImage | rename the new AppImage over this one (fine while running), start it |
//! | Linux `.deb` / `.rpm` | the system package manager, with the password prompt; then restart |
//! | Linux Flatpak | reinstall the bundle on the same installation (per-user, or system-wide through `pkexec`); then restart |
//!
//! Anything else (FreeBSD, a development build) gets the download link instead.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::PackageKind;
use crate::app::App;
use crate::platform::{Platform, pick_asset};
#[cfg(windows)]
use crate::protocol::CANCELLED;
use crate::protocol::JobPhase;
use crate::release::Release;
use crate::version::{self, Version};
#[cfg(target_os = "macos")]
use crate::{InstallSource, Installed};

use crate::http::{Http, Stop};
use crate::install::{self, Job};
use crate::paths::Paths;
use crate::process;

/// How this running launcher was installed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Install {
    /// The `ArtCraft Launcher.app` bundle.
    MacApp(PathBuf),
    /// The per-user Windows Installer package; the exe.
    Msi(PathBuf),
    /// The Windows portable zip; the exe (with `portable.txt` beside it).
    Portable(PathBuf),
    /// The AppImage file.
    AppImage(PathBuf),
    /// A Debian or RPM package; the binary.
    Package(PackageKind, PathBuf),
    /// A Flatpak application.
    Flatpak,
    /// A standalone executable or unpacked tree.
    Standalone(PathBuf),
}

impl Install {
    fn kind(&self) -> PackageKind {
        match self {
            Self::MacApp(_) => PackageKind::Dmg,
            Self::Msi(_) => PackageKind::Msi,
            Self::Portable(_) => PackageKind::PortableZip,
            Self::AppImage(_) => PackageKind::AppImage,
            Self::Package(kind, _) => *kind,
            Self::Flatpak => PackageKind::Flatpak,
            Self::Standalone(_) => {
                #[cfg(windows)]
                {
                    PackageKind::PortableZip
                }
                #[cfg(not(windows))]
                {
                    PackageKind::TarGz
                }
            }
        }
    }
}

/// Makes an installed copy believe it's this version, to try the self-update against the current
/// release. The restart helper drops it, so it lasts one run. Read only by a debug build (see
/// [`TEST_SWITCHES`]).
pub const PRETEND_VAR: &str = "ARTCRAFT_LAUNCHER_PRETEND_VERSION";

/// Makes a development build believe it's an installed copy, to try the self-update. Read only by
/// a debug build (see [`TEST_SWITCHES`]).
pub const DEV_VAR: &str = "CRAFT_UPDATE_DEV";

/// Whether the environment may change what the updater believes ([`PRETEND_VAR`], the app's own
/// pretend variable, [`DEV_VAR`]). A release build ignores them: a variable set by anything else on
/// the machine must not make a shipped app offer, refuse or reinstall a version.
const TEST_SWITCHES: bool = cfg!(debug_assertions);

/// The version this app counts as (see [`PRETEND_VAR`]).
pub fn current_version(app: &App, fallback_pkg_version: &str) -> Option<Version> {
    current_version_with(app, fallback_pkg_version, TEST_SWITCHES)
}

/// [`current_version`] with the test switches on or off, whatever the build.
fn current_version_with(app: &App, fallback_pkg_version: &str, switches: bool) -> Option<Version> {
    let pretend = || std::env::var(pretend_var(app)).or_else(|_| std::env::var(PRETEND_VAR)).ok().and_then(|v| version::parse(&v));
    switches.then(pretend).flatten().or_else(|| version::parse(fallback_pkg_version))
}

fn pretend_var(app: &App) -> String {
    format!("{}_PRETEND_VERSION", app.id.replace('-', "_").to_uppercase())
}

/// A pretend version lasts one run, including when an update schedules a restart.
fn clear_pretend_version(cmd: &mut std::process::Command, app: &App) {
    cmd.env_remove(PRETEND_VAR).env_remove(pretend_var(app));
}

/// How long a just-installed version stays exempt from being offered again.
const JUST_UPDATED_FOR: i64 = 24 * 3600;

/// Whether `release` is the version this app just updated itself to. Offering it again would
/// loop: update, restart, "update available", … That happens if a release's binary reports a
/// different version from its tag, or while a pretend version is set.
pub fn just_updated_to(paths: &Paths, release: &Release) -> bool {
    let Ok(text) = std::fs::read_to_string(marker(paths)) else { return false };
    let mut lines = text.lines();
    let (Some(tag), Some(at)) = (lines.next(), lines.next().and_then(|a| a.parse::<i64>().ok())) else { return false };
    tag == release.tag && crate::now().checked_sub(at).is_some_and(|age| (0..JUST_UPDATED_FOR).contains(&age))
}

fn marker(paths: &Paths) -> PathBuf {
    paths.data.join("self-update.txt")
}

/// While an update waits for the app to close: a file that holds until when (Unix seconds). The
/// restart helper goes ahead only while it is there, and removes it once it's done; the app shows
/// the wait, calls it off by removing it ([`cancel_pending`]), and offers the update again once
/// it's gone or past ([`pending_until`]).
pub(crate) fn pending_file(paths: &Paths) -> PathBuf {
    paths.cache.join("update-pending.txt")
}

/// The lock a window of the app holds while it's open ([`hold_window_lock`]). Only a window has an
/// `Updater`, which takes it: a background agent or an MCP server of the same program doesn't, so
/// neither keeps an update from installing nor the app from reopening.
fn window_lock_file(paths: &Paths) -> PathBuf {
    paths.cache.join("window.lock")
}

/// Takes the window lock, shared, for as long as the returned file lives: every window of the app
/// holds it (an app may have several), and the helper's exclusive test sees any of them. Waits
/// only while the helper tests it (an instant). `None` only when the file can't be made or locked.
pub fn hold_window_lock(paths: &Paths) -> Option<std::fs::File> {
    let failed = |e: std::io::Error| log::warn!("couldn't take the window lock ({e})");
    std::fs::create_dir_all(&paths.cache).map_err(failed).ok()?;
    let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(window_lock_file(paths)).map_err(failed).ok()?;
    file.lock_shared().map_err(failed).ok()?;
    Some(file)
}

/// Whether a window of the app is open: `Some(true)` when any window holds the window lock (an
/// exclusive lock can't be had), `Some(false)` when it's free (or was never made), `None` when that
/// can't be told.
pub fn window_open(paths: &Paths) -> Option<bool> {
    let file = match std::fs::OpenOptions::new().write(true).open(window_lock_file(paths)) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(false),
        Err(e) => {
            log::warn!("couldn't open the window lock ({e})");
            return None;
        }
    };
    match file.try_lock() {
        // Released again when `file` closes.
        Ok(()) => Some(false),
        Err(std::fs::TryLockError::WouldBlock) => Some(true),
        Err(std::fs::TryLockError::Error(e)) => {
            log::warn!("couldn't test the window lock ({e})");
            None
        }
    }
}

/// Removes the restart helper's copy of the app (`<cache>/launcher-update-helper`, as large as the
/// app) once no update waits for the app to close; called at the next start.
pub fn clean_helper(paths: &Paths) {
    let helper = paths.cache.join(HELPER_DIR);
    if pending_until(paths).is_some() || !helper.exists() {
        return;
    }
    match std::fs::remove_dir_all(&helper) {
        Ok(()) => log::info!("removed the update helper's copy of the app"),
        Err(e) => log::warn!("couldn't remove the update helper's copy of the app ({e})"),
    }
}

/// Adds `line` to the helper's own log (`<data>/logs/self-update.log`), keeping the last 200
/// lines: the helper runs before the app's logger, which would never see it.
#[cfg_attr(not(windows), allow(dead_code))]
fn helper_log(paths: &Paths, line: &str) {
    const KEEP: usize = 200;
    let file = helper_log_file(paths);
    let old = std::fs::read_to_string(&file).unwrap_or_default();
    let mut lines: Vec<&str> = old.lines().collect();
    let entry = format!("{} {line}", jiff::Timestamp::now().round(jiff::Unit::Second).unwrap_or_else(|_| jiff::Timestamp::now()));
    lines.push(&entry);
    let start = lines.len().saturating_sub(KEEP);
    let text = lines[start..].join("\n") + "\n";
    let written = std::fs::create_dir_all(paths.logs()).map_err(|e| e.to_string()).and_then(|()| crate::paths::write_atomic(&file, text.as_bytes()));
    if let Err(e) = written {
        log::warn!("couldn't write the update helper's log ({e})");
    }
    log::info!("{line}");
}

/// The helper won't run this update: why goes to its log and to the next start, and the update
/// no longer waits (no window keeps saying it does).
#[cfg_attr(not(windows), allow(dead_code))]
fn refuse(paths: &Paths, error: &str) {
    helper_log(paths, &format!("refused: {error}"));
    // Recorded before the pending file goes: a window watching it then finds the reason.
    record_failure(paths, error);
    cancel_pending(paths);
}

/// The update helper's own log.
fn helper_log_file(paths: &Paths) -> PathBuf {
    paths.logs().join("self-update.log")
}

/// Records an update waiting for the app to close, until `until`.
pub(crate) fn write_pending(paths: &Paths, until: i64) -> Result<(), String> {
    std::fs::create_dir_all(&paths.cache).map_err(|e| format!("couldn't schedule the update ({e})"))?;
    crate::paths::write_atomic(&pending_file(paths), format!("{until}\n").as_bytes()).map_err(|e| format!("couldn't schedule the update ({e})"))
}

/// Until when an update waits for this app to close: `None` once it ran, was called off, or its
/// time is up (then it's offered again).
pub fn pending_until(paths: &Paths) -> Option<i64> {
    pending_deadline(paths).filter(|until| *until > crate::now())
}

/// The time the waiting update was given, past or not; `None` when none waits.
pub fn pending_deadline(paths: &Paths) -> Option<i64> {
    std::fs::read_to_string(pending_file(paths)).ok()?.trim().parse::<i64>().ok()
}

/// Calls off the update waiting for the app to close: the helper stops at its next look (within a
/// second) without installing or starting anything, and on Windows the update is offered again.
pub fn cancel_pending(paths: &Paths) {
    let _ = std::fs::remove_file(pending_file(paths));
    // On Windows nothing was installed yet; elsewhere the update is in place and stays recorded.
    if cfg!(windows) {
        let _ = std::fs::remove_file(marker(paths));
    }
}

/// How this copy is installed, if it's one the app knows how to replace.
pub fn current(app: &App) -> Option<Install> {
    let exe = std::env::current_exe().ok()?;
    current_at(app, &exe, TEST_SWITCHES && std::env::var_os(DEV_VAR).is_some())
}

/// The program that `exe` names on disk. On Linux a running program whose file was replaced (a
/// package upgraded under it, another window's update) is reported as `<path> (deleted)`: the
/// path without the suffix, when it exists, is the program to start again.
fn live_exe(exe: &Path, linux: bool, exists: impl Fn(&Path) -> bool) -> PathBuf {
    let live = exe.to_str().and_then(|s| s.strip_suffix(" (deleted)")).map(Path::new);
    match live {
        Some(live) if linux && exists(live) => live.to_path_buf(),
        _ => exe.to_path_buf(),
    }
}

/// Whether the system package already holds `offered` (another window's update, or the system's
/// own upgrade): then the app only needs to start again, nothing is downloaded.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn already_installed(installed: Option<&Version>, offered: Option<&Version>) -> bool {
    matches!((installed, offered), (Some(i), Some(o)) if version::compare(i, o) != std::cmp::Ordering::Less)
}

/// The version of the app's package that the system has installed now (it may be newer than the
/// running program).
#[cfg(target_os = "linux")]
fn package_version(app: &App, kind: PackageKind) -> Option<Version> {
    let t = std::time::Duration::from_secs(10);
    let text = match kind {
        PackageKind::Deb => process::capture("dpkg-query", &["-W", "-f", "${Version}", app.id], t)?,
        // One line per installed version (rpm can hold several): the last one.
        PackageKind::Rpm => return rpm_version(&process::capture("rpm", &["-q", "--qf", "%{VERSION}\n", app.id], t)?),
        PackageKind::ArchPkg => {
            let mut stems: Vec<String> = app.stems().map(str::to_string).collect();
            stems.push(app.bundle_id());
            let listed = stems.iter().find_map(|s| process::capture("pacman", &["-Q", s], t))?;
            crate::packages::parse_pacman(&listed).into_iter().next()?.1
        }
        _ => return None,
    };
    version::parse_package(&text)
}

/// The last version `rpm -q --qf '%{VERSION}\n'` lists.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn rpm_version(text: &str) -> Option<Version> {
    text.lines().map(str::trim).rfind(|l| !l.is_empty()).and_then(version::parse_package)
}

/// The packages that own a file, as `dpkg -S` (`pkg[:arch][, pkg…]: path`), `rpm -qf --qf
/// '%{NAME}\n'` or `pacman -Qoq` (one name a line) list them.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn file_owners(kind: PackageKind, text: &str) -> Vec<String> {
    let lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    match kind {
        PackageKind::Deb => lines
            .filter_map(|l| l.split_once(": ").map(|(owners, _)| owners))
            .flat_map(|owners| owners.split(", "))
            // `pkg:arch`: the name alone.
            .map(|owner| owner.split(':').next().unwrap_or(owner).trim().to_string())
            .collect(),
        _ => lines.map(str::to_string).collect(),
    }
}

/// Whether the app's own package owns `exe`: only then does its installed version say what
/// `exe` will run (a copy built or unpacked elsewhere has nothing to do with it).
#[cfg(target_os = "linux")]
fn owned_by_app(app: &App, kind: PackageKind, exe: &Path) -> bool {
    let t = std::time::Duration::from_secs(10);
    let Some(path) = exe.to_str() else { return false };
    let listed = match kind {
        PackageKind::Deb => process::capture("dpkg", &["-S", path], t),
        PackageKind::Rpm => process::capture("rpm", &["-qf", "--qf", "%{NAME}\n", path], t),
        PackageKind::ArchPkg => process::capture("pacman", &["-Qoq", path], t),
        _ => None,
    };
    let mut names: Vec<String> = app.stems().map(str::to_string).collect();
    names.push(app.bundle_id());
    listed.is_some_and(|text| file_owners(kind, &text).iter().any(|owner| names.contains(owner)))
}

/// Whether the app's package, which owns the running `exe`, holds `offered` already.
#[cfg(target_os = "linux")]
fn package_holds(app: &App, kind: PackageKind, exe: &Path, offered: Option<&Version>) -> bool {
    owned_by_app(app, kind, exe) && already_installed(package_version(app, kind).as_ref(), offered)
}

/// Whether this copy is a system package that already holds `release` (another window updated
/// it, or the system's own upgrade did): the app then only has to start again.
pub fn held_by_system(app: &App, release: &Release) -> bool {
    #[cfg(target_os = "linux")]
    if let Some(Install::Package(kind, exe)) = current(app) {
        return package_holds(app, kind, &exe, release.version.as_ref());
    }
    let _ = (app, release);
    false
}

/// [`current`] for a known executable and opt-in setting, without reading the ambient
/// environment.
fn current_at(app: &App, exe: &Path, opted_in: bool) -> Option<Install> {
    let exe = live_exe(exe, cfg!(target_os = "linux"), Path::exists);
    let exe = exe.canonicalize().unwrap_or(exe);
    if is_development_build(&exe, opted_in) {
        return None;
    }
    detect(app, &exe)
}

/// Cargo's cache-directory marker at the root of a target directory.
const CARGO_CACHE_MARKER: &str = "CACHEDIR.TAG";

/// Whether `exe` runs from a Cargo build tree, wherever `CARGO_TARGET_DIR` or
/// `build.target-dir` put it. Normally Cargo caches rustc information in `.rustc_info.json` at
/// the target root, and that marker alone identifies the tree; a folder that installers put the
/// app in doesn't carry it, so this doesn't depend on the directory being called `target`. But
/// the cache can be disabled (`CARGO_CACHE_RUSTC_INFO=0`) or a tree copied without the hidden
/// file, so a profile output directory is also accepted when it has Cargo's `.fingerprint`,
/// `deps` and `build` subdirectories and its target root carries `CACHEDIR.TAG`.
/// `CACHEDIR.TAG` alone isn't Cargo-specific (the same signature marks any cache directory), so
/// it only corroborates that profile layout.
fn is_development_build(exe: &Path, opted_in: bool) -> bool {
    !opted_in && exe.ancestors().skip(1).any(is_cargo_build_dir)
}

/// Whether `dir` is a Cargo target root (by its rustc-info cache marker) or a profile output
/// directory inside one (by the cache-disabled fallback).
fn is_cargo_build_dir(dir: &Path) -> bool {
    if dir.join(".rustc_info.json").is_file() {
        return true;
    }
    let Some(profile_parent) = dir.parent() else { return false };
    let is_profile = [".fingerprint", "deps", "build"].into_iter().all(|name| dir.join(name).is_dir());
    if !is_profile {
        return false;
    }
    // The target root is the profile's parent, or its grandparent for cross-compiled output
    // (`<target>/<triple>/<profile>`). It must carry Cargo's marker, as a file rather than a
    // directory of that name.
    if profile_parent.join(CARGO_CACHE_MARKER).is_file() {
        return true;
    }
    profile_parent.parent().is_some_and(|root| root.join(CARGO_CACHE_MARKER).is_file())
}

/// Whether this installed copy can update itself.
pub fn is_self_updating(app: &App) -> bool {
    current(app).is_some()
}

#[cfg(target_os = "macos")]
fn detect(app: &App, exe: &Path) -> Option<Install> {
    if let Some(bundle) = exe.ancestors().find(|p| p.extension().is_some_and(|e| e == "app"))
        && let Ok(plist) = plist::Value::from_file(bundle.join("Contents/Info.plist"))
        && let Some(id) = plist.as_dictionary().and_then(|d| d.get("CFBundleIdentifier")).and_then(|v| v.as_string())
        && id == app.bundle_id()
    {
        return Some(Install::MacApp(bundle.to_path_buf()));
    }
    if exe.is_file() {
        return Some(Install::Standalone(exe.to_path_buf()));
    }
    None
}

/// How the Windows copy at `exe` was installed: portable (a `portable.txt` beside it), by its MSI
/// (registered in either context, or the launcher's own per-user package), else a loose folder.
#[cfg(windows)]
fn detect(app: &App, exe: &Path) -> Option<Install> {
    let dir = exe.parent()?;
    if dir.join("portable.txt").is_file() {
        return Some(Install::Portable(exe.to_path_buf()));
    }
    // Any folder, either context: the MSI's own registration says so (see `msi_copy`). A copy
    // installed for everyone must never be unpacked over as if it were a loose folder.
    if crate::msi_copy::windows::find(app, exe).is_some() {
        return Some(Install::Msi(exe.to_path_buf()));
    }
    if exe.is_file() {
        return Some(Install::Standalone(exe.to_path_buf()));
    }
    None
}

/// What `exe`'s MSI update does (update in place, or move a per-user copy to everyone), or why it
/// stops. Asked while the app still runs (so it can show the error) and again by the helper.
#[cfg(windows)]
fn msi_step(app: &App, exe: &Path) -> Result<crate::msi_migrate::Step, String> {
    crate::msi_migrate::windows::step(app, exe)
}

/// The program names a portable update may bring, the running one first: a copy started under a
/// former name (before a rename) takes the program under the app's current name.
#[cfg_attr(not(windows), allow(dead_code))]
fn portable_program_names(app: &App, running: &std::ffi::OsStr) -> Vec<OsString> {
    let mut names = vec![running.to_os_string()];
    for stem in app.stems() {
        let name = OsString::from(format!("{stem}.exe"));
        if !names.iter().any(|n| n.eq_ignore_ascii_case(&name)) {
            names.push(name);
        }
    }
    names
}

/// Whether the helper starts the app after the update step: always after a successful one, and
/// after a failed one only while its exe is still there and the old copy has closed. A copy that
/// is still open (it held its close for unsaved work) keeps running as it is: a second one would
/// only meet it, and the failure waits for its next start.
#[cfg_attr(not(windows), allow(dead_code))]
fn restarts(step_succeeded: bool, exe_exists: bool, app_closed: bool) -> bool {
    step_succeeded || (exe_exists && app_closed)
}

/// How long the restart helper waits for the app to close. The app closes through its normal
/// path, which may ask about unsaved work and wait for the user to answer; a cap only keeps a
/// helper from waiting forever on a copy that is never closed.
pub const CLOSE_WAIT: std::time::Duration = std::time::Duration::from_secs(30 * 60);

/// `wait` in words, for an error.
#[cfg_attr(not(windows), allow(dead_code))]
fn in_words(wait: std::time::Duration) -> String {
    match wait.as_secs() {
        s if s >= 120 => format!("{} minutes", s / 60),
        s => format!("{s} seconds"),
    }
}

/// The exe to start after an MSI update of a registered copy: the one its registrations name now
/// (the package may have moved an exact old default folder), else `exe`.
#[cfg(windows)]
fn exe_after_msi(app: &App, registered: bool, exe: &Path) -> PathBuf {
    registered
        .then(|| crate::msi_copy::registered_exe(&crate::msi_copy::windows::registered_exes(app)))
        .flatten()
        .filter(|moved| is_own_executable(app, moved))
        .unwrap_or_else(|| exe.to_path_buf())
}

#[cfg(target_os = "linux")]
fn detect(app: &App, exe: &Path) -> Option<Install> {
    if process::in_sandbox() {
        // A release bundle updates itself in place. Per-user uses `flatpak install --user`.
        // System-wide uses `pkexec flatpak install --system`: `--user` would leave a second copy
        // beside the system one, and Flatpak's own install-bundle polkit action is denied on
        // current polkit when its message cannot fill in `$(path)`. A copy from a repository is
        // that repository's to update, and an unsigned bundle can't go into a signed one.
        let level = flatpak_level()?;
        return from_bundle(app, level).then_some(Install::Flatpak);
    }
    if let Some(appimage) = std::env::var_os("APPIMAGE") {
        return Some(Install::AppImage(PathBuf::from(appimage)));
    }
    let t = std::time::Duration::from_secs(10);
    if process::capture("dpkg-query", &["-W", "-f", "${db:Status-Status}", app.id], t).is_some_and(|s| s.trim() == "installed") {
        return Some(Install::Package(PackageKind::Deb, exe.to_path_buf()));
    }
    if process::capture("rpm", &["-q", app.id], t).is_some() {
        return Some(Install::Package(PackageKind::Rpm, exe.to_path_buf()));
    }
    // A pacman install of the app. Matched by any release stem — the current
    // id, former ids and the upstream bundle id — so our PKGBUILDs
    // (`<id>`) and the upstream-era Arch package are both recognised. AUR
    // builds (`<id>`, `<id>-bin`, `<id>-git`) are left to pacman and the AUR
    // helper either way.
    if crate::detect::linux::has_pacman_db() {
        let mut stems: Vec<String> = app.stems().map(str::to_string).collect();
        stems.push(app.bundle_id());
        if stems.iter().any(|s| process::capture("pacman", &["-Q", s], t).is_some()) {
            return Some(Install::Package(PackageKind::ArchPkg, exe.to_path_buf()));
        }
    }
    if exe.is_file() {
        return Some(Install::Standalone(exe.to_path_buf()));
    }
    None
}

/// Where this sandbox's Flatpak copy is installed, from `app-path` in `/.flatpak-info`.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FlatpakLevel {
    User,
    System,
}

#[cfg(target_os = "linux")]
fn flatpak_level() -> Option<FlatpakLevel> {
    let info = std::fs::read_to_string("/.flatpak-info").ok()?;
    parse_flatpak_level(&info)
}

#[cfg(target_os = "linux")]
fn parse_flatpak_level(info: &str) -> Option<FlatpakLevel> {
    let mut in_instance = false;
    for line in info.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_instance = line == "[Instance]";
        } else if in_instance && let Some(path) = line.strip_prefix("app-path=") {
            // The host's path. The per-user installation is ~/.local/share/flatpak there; it can't
            // be looked up from in here, where XDG_DATA_HOME points into ~/.var/app instead.
            let path = path.trim();
            if path.contains("/.local/share/flatpak/") {
                return Some(FlatpakLevel::User);
            }
            if path.contains("/var/lib/flatpak/") {
                return Some(FlatpakLevel::System);
            }
            return None;
        }
    }
    None
}

/// Whether this copy was installed from a `.flatpak` bundle. `/.flatpak-info` doesn't say where
/// it came from, so the host's Flatpak is asked on the same installation the copy runs from.
#[cfg(target_os = "linux")]
fn from_bundle(app: &App, level: FlatpakLevel) -> bool {
    let scope = match level {
        FlatpakLevel::User => "--user",
        FlatpakLevel::System => "--system",
    };
    process::capture_flatpak(&["info", scope, "--show-origin", &app.bundle_id()], std::time::Duration::from_secs(3))
        .is_some_and(|origin| is_bundle_origin(app, origin.trim()))
}

/// Flatpak names a bundle's origin after the last part of the app id, numbered when that name is
/// taken: `<id>-origin`, `<id>1-origin`, …
#[cfg(target_os = "linux")]
fn is_bundle_origin(app: &App, origin: &str) -> bool {
    origin.strip_prefix(app.id).and_then(|rest| rest.strip_suffix("-origin")).is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()))
}

#[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
fn detect(_app: &App, _exe: &Path) -> Option<Install> {
    None
}

/// Downloads `release` for `platform`, puts it in place and starts the helper that relaunches
/// it once this process has exited. On success the caller must quit promptly. `last` is called
/// once the download is ready and returns when the app may replace itself and restart.
/// `restart_args` are what the new version is started with (see [`check_restart_args`]).
#[allow(clippy::too_many_arguments)]
pub fn update(
    app: &App,
    install: &Install,
    release: &Release,
    platform: Platform,
    http: &Http,
    paths: &Paths,
    stop: &Stop,
    phase: &mut dyn FnMut(JobPhase),
    last: &dyn Fn() -> Result<(), String>,
    running_version: Option<&str>,
    restart_args: &[OsString],
) -> Result<(), String> {
    update_with(app, install, release, platform, http, paths, stop, phase, last, running_version, restart_args, &process::spawn_detached)
}

/// Starts the restart helper: [`process::spawn_detached`], or a test's own.
type Start<'a> = &'a dyn Fn(std::process::Command) -> Result<(), String>;

/// [`update`], with the helper started by `start`.
#[allow(clippy::too_many_arguments)]
fn update_with(
    app: &App,
    install: &Install,
    release: &Release,
    platform: Platform,
    http: &Http,
    paths: &Paths,
    stop: &Stop,
    phase: &mut dyn FnMut(JobPhase),
    last: &dyn Fn() -> Result<(), String>,
    running_version: Option<&str>,
    restart_args: &[OsString],
    start: Start<'_>,
) -> Result<(), String> {
    crate::test_mode::refuse()?;
    // Before the download: an update that could not start the app again is not begun.
    check_restart_args(app, restart_args)?;
    if let Some(running) = running_version {
        // Compare the effective version: an explicit pretend version also exercises installation.
        // Without that opt-in, a build from source requires a strictly higher release.
        match (release.version.as_ref(), current_version(app, running)) {
            (Some(rel_v), Some(cur_v)) if version::offers_update(rel_v, &cur_v) => {}
            (Some(_), Some(cur_v)) => {
                return Err(format!("{} {} is not newer than currently running version {}", app.name, release.version_label(), cur_v));
            }
            // A version that can't be read can't be shown to be newer: installing it could be a downgrade.
            _ => {
                return Err(format!(
                    "couldn't tell whether {} {} is newer than the running version {running}, so it wasn't installed",
                    app.name,
                    release.version_label()
                ));
            }
        }
    }
    // The system package holds this version already: nothing to download, only a restart.
    #[cfg(target_os = "linux")]
    if let Install::Package(kind, exe) = install
        && package_holds(app, *kind, exe, release.version.as_ref())
    {
        log::info!("{}: {} is already installed on this system; it only has to start again", app.name, release.version_label());
        last()?;
        mark_installed(paths, release);
        if let Err(e) = write_pending(paths, crate::now() + i64::try_from(CLOSE_WAIT.as_secs()).unwrap_or(i64::MAX)) {
            return unmark_unless_scheduled(paths, Err(e));
        }
        return unmark_unless_scheduled(paths, relaunch_after_exit(app, std::process::id(), paths, &relaunch_command(exe, restart_args), start));
    }
    let (asset, _) = pick_asset(release, &[app.id], platform, &[install.kind()])
        .ok_or_else(|| format!("{} {} has no {} for {}", app.name, release.version_label(), install.kind().label(), platform.label()))?;
    let asset = asset.clone();
    crate::install::bind_artifact_version(app, release, &asset)?;
    let mut job = Job { http, paths, stop, phase, install_locations: &Default::default(), replace: false };
    let (file, sha256) = install::download_checked(release, &asset, &mut job)?;
    #[cfg(not(any(windows, target_os = "linux")))]
    let _ = &sha256;
    #[cfg(windows)]
    windows_precheck(app, install, paths, &file)?;
    // The restart ends this process: nothing else may be under way.
    last()?;
    phase(JobPhase::Installing);
    // Written before the swap starts: the Windows helper runs alongside this process and clears
    // it when it fails, which a write after scheduling could undo.
    mark_installed(paths, release);
    // Before the helper starts: it goes ahead only while this is there.
    if let Err(e) = write_pending(paths, crate::now() + i64::try_from(CLOSE_WAIT.as_secs()).unwrap_or(i64::MAX)) {
        return unmark_unless_scheduled(paths, Err(e));
    }
    let pid = std::process::id();
    let scheduled = (|| -> Result<(), String> {
        match install {
            #[cfg(target_os = "macos")]
            Install::MacApp(bundle) => {
                let existing = Installed { version: None, source: InstallSource::MacApp, location: bundle.display().to_string(), package: None };
                let placed = install::macos::install_dmg(app, &file, Some(&existing), None, false, paths, &install::macos::Expect::release(release));
                let _ = std::fs::remove_file(&file);
                let placed = placed?;
                relaunch_after_exit(app, pid, paths, &relaunch_bundle_command(&placed, restart_args), start)
            }
            #[cfg(target_os = "linux")]
            Install::AppImage(path) => {
                replace_appimage(&file, path)?;
                let _ = std::fs::remove_file(&file);
                relaunch_after_exit(app, pid, paths, &relaunch_command(path, restart_args), start)
            }
            #[cfg(target_os = "linux")]
            Install::Package(kind, exe) => {
                let result = install::linux::install_package(*kind, &file, &sha256, stop, phase);
                let _ = std::fs::remove_file(&file);
                result?;
                relaunch_after_exit(app, pid, paths, &relaunch_command(exe, restart_args), start)
            }
            #[cfg(target_os = "linux")]
            Install::Flatpak => {
                let system = match flatpak_level() {
                    Some(FlatpakLevel::System) => true,
                    Some(FlatpakLevel::User) => false,
                    // Re-read rather than trusting a stale guess: `--user` on a system copy
                    // would install a second one beside it.
                    None => return Err(format!("this copy of {} can't update itself; download the new version instead", app.name)),
                };
                let result = install::linux::install_flatpak_bundle(&file, &sha256, system, stop, phase);
                let _ = std::fs::remove_file(&file);
                result?;
                relaunch_flatpak_after_exit(app, paths, restart_args, start)
            }
            // One arm for the three: what differs between them is only the step.
            #[cfg(windows)]
            Install::Msi(exe) | Install::Portable(exe) | Install::Standalone(exe) => {
                windows_helper(app, paths, pid, exe, &windows_finish(app, install, paths, &file)?, &sha256, restart_args, start)
            }
            #[cfg(unix)]
            Install::Standalone(exe) => {
                let result = replace_standalone(app, &file, exe);
                let _ = std::fs::remove_file(&file);
                result?;
                relaunch_after_exit(app, pid, paths, &relaunch_command(exe, restart_args), start)
            }
            #[allow(unreachable_patterns)]
            _ => {
                let _ = (pid, &file);
                Err(format!("this copy of {} can't update itself; download the new version instead", app.name))
            }
        }
    })();
    match &scheduled {
        Ok(()) => log::info!("{}: {} is scheduled; it finishes once the app closes", app.name, release.version_label()),
        Err(e) => log::warn!("{}: couldn't schedule {} ({e})", app.name, release.version_label()),
    }
    unmark_unless_scheduled(paths, scheduled)
}

/// Records `release` as just installed, so it isn't offered again for [`JUST_UPDATED_FOR`].
fn mark_installed(paths: &Paths, release: &Release) {
    if let Err(e) = crate::paths::write_atomic(&marker(paths), format!("{}\n{}\n", release.tag, crate::now()).as_bytes()) {
        log::warn!("couldn't record the self-update: {e}");
    }
}

/// Removes the record of [`mark_installed`] when the swap couldn't be scheduled, so the update
/// stays on offer.
fn unmark_unless_scheduled(paths: &Paths, scheduled: Result<(), String>) -> Result<(), String> {
    if scheduled.is_err() {
        let _ = std::fs::remove_file(marker(paths));
        let _ = std::fs::remove_file(pending_file(paths));
    }
    scheduled
}

/// Copies the new AppImage beside the running one and renames it over it. The running copy is
/// mounted from its own (now unlinked) file, so it keeps working until it exits.
#[cfg(target_os = "linux")]
fn replace_appimage(new: &Path, path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let dir = path.parent().ok_or("the AppImage isn't in a folder")?;
    let staged = dir.join(format!(".{}.update", path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));
    std::fs::copy(new, &staged).map_err(|e| format!("couldn't write next to {} ({e})", path.display()))?;
    // The replacement AppImage must be executable; 0o755 is not group/world-writable.
    std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?; // NOSONAR
    std::fs::rename(&staged, path).map_err(|e| {
        let _ = std::fs::remove_file(&staged);
        format!("couldn't replace {} ({e})", path.display())
    })
}

/// Extracts the app's binary from a release tarball and atomically renames it over the running
/// standalone executable.
#[cfg(unix)]
fn replace_standalone(app: &App, tarball: &Path, exe: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let dir = exe.parent().ok_or_else(|| "executable isn't in a folder".to_string())?;
    let f = std::fs::File::open(tarball).map_err(|e| format!("could not open {}: {e}", tarball.display()))?;
    let gz = flate2::read::GzDecoder::new(f);
    let mut archive = tar::Archive::new(gz);
    let staged = dir.join(format!(".{}.update", exe.file_name().and_then(|n| n.to_str()).unwrap_or("app")));
    let bin_suffix = format!("/{}", app.id);
    let bin_rel = format!("bin/{}", app.id);
    let mut found = false;
    for entry in archive.entries().map_err(|e| format!("could not read archive entries: {e}"))? {
        let mut entry = entry.map_err(|e| format!("archive entry error: {e}"))?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry.path().map_err(|e| format!("archive path error: {e}"))?;
        let path_str = path.to_string_lossy();
        if path_str == bin_rel || path_str.ends_with(&bin_suffix) || path.file_name().is_some_and(|n| n == app.id) {
            let mut out = std::fs::File::create(&staged).map_err(|e| format!("could not create {}: {e}", staged.display()))?;
            std::io::copy(&mut entry, &mut out).map_err(|e| format!("could not extract binary: {e}"))?;
            found = true;
            break;
        }
    }
    if !found {
        let _ = std::fs::remove_file(&staged);
        return Err(format!("release archive did not contain binary for {}", app.id));
    }
    std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
    std::fs::rename(&staged, exe).map_err(|e| {
        let _ = std::fs::remove_file(&staged);
        format!("could not replace {}: {e}", exe.display())
    })
}

/// Refuses, before anything is downloaded, arguments the app could not be started again with: they
/// are passed on whole or the update doesn't start, never cut.
fn check_restart_args(app: &App, args: &[OsString]) -> Result<(), String> {
    // As its first argument the new version would take it for the helper's own (see [`finish`]).
    if args.first().is_some_and(|first| first == FINISH_FLAG) {
        return Err(format!("{} can't be started again with {FINISH_FLAG}, so it wasn't updated", app.name));
    }
    #[cfg(windows)]
    let too_many = command_line_units(args) > MAX_RESTART_UNITS;
    #[cfg(not(windows))]
    let too_many = argument_bytes(args) > MAX_RESTART_BYTES;
    if too_many {
        return Err(format!(
            "{0} was opened with more files or options than an update can pass on, so it wasn't updated. Close {0}, open it without them, then update again",
            app.name
        ));
    }
    Ok(())
}

/// The most `args` may take of the helper's command line, in UTF-16 units. Windows allows 32,767
/// for the whole line; the rest is for the helper's own paths.
#[cfg(windows)]
const MAX_RESTART_UNITS: usize = 24_000;

/// The most `args` may take elsewhere, in bytes. Linux allows 128 KiB for one argument and at least
/// that for all of them with the environment, macOS 1 MiB for it all; the restart comes after the
/// update is in place, too late to find out.
#[cfg_attr(windows, allow(dead_code))]
const MAX_RESTART_BYTES: usize = 64 * 1024;

/// What `args` take of a new Unix process: each with the zero that ends it and its pointer.
#[cfg_attr(windows, allow(dead_code))]
fn argument_bytes(args: &[OsString]) -> usize {
    args.iter().map(|arg| arg.as_encoded_bytes().len() + 1 + size_of::<usize>()).sum()
}

/// What `args` take of a Windows command line, in UTF-16 units: each with the space before it and
/// the quotes and backslashes `std::process::Command` adds to keep it one argument.
#[cfg(windows)]
fn command_line_units(args: &[OsString]) -> usize {
    use std::os::windows::ffi::OsStrExt;
    let (quote, backslash) = (u16::from(b'"'), u16::from(b'\\'));
    args.iter()
        .map(|arg| {
            let quoted = arg.is_empty() || arg.encode_wide().any(|c| c == u16::from(b' ') || c == u16::from(b'\t'));
            let (mut units, mut run) = (1, 0);
            for c in arg.encode_wide() {
                units += 1;
                if c == backslash {
                    run += 1;
                } else {
                    if c == quote {
                        units += run + 1;
                    }
                    run = 0;
                }
            }
            if quoted { units + run + 2 } else { units }
        })
        .sum()
}

/// `program` started again with `args`, for the Unix helper, whose shell runs it as `"$@"`: no
/// argument is ever read as shell text.
#[cfg_attr(not(unix), allow(dead_code))]
fn relaunch_command<'a>(program: &'a Path, args: &'a [OsString]) -> Vec<&'a std::ffi::OsStr> {
    std::iter::once(program.as_os_str()).chain(args.iter().map(OsString::as_os_str)).collect()
}

/// A macOS bundle opened again with `args`: what follows `--args` goes to the app, and `open`
/// reads none of it.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn relaunch_bundle_command<'a>(bundle: &'a Path, args: &'a [OsString]) -> Vec<&'a std::ffi::OsStr> {
    let mut command = vec![std::ffi::OsStr::new("/usr/bin/open"), bundle.as_os_str()];
    if !args.is_empty() {
        command.push(std::ffi::OsStr::new("--args"));
        command.extend(args.iter().map(OsString::as_os_str));
    }
    command
}

/// Starts `sh`, which waits for `pid` to exit and then runs `command`. Detached, so it outlives us.
/// The update is already in place: a copy still open after [`CLOSE_WAIT`] is not started again,
/// and its next start is the new version.
#[cfg(unix)]
fn relaunch_after_exit(app: &App, pid: u32, paths: &Paths, command: &[&std::ffi::OsStr], start: Start<'_>) -> Result<(), String> {
    start(helper_command(app, pid, CLOSE_WAIT, &pending_file(paths), &window_lock_file(paths), &helper_log_file(paths), command))
        .map_err(|e| format!("couldn't schedule the restart ({e})"))
}

/// Polls ten times a second, at most `wait` long.
#[cfg_attr(not(unix), allow(dead_code))]
fn polls(wait: std::time::Duration) -> u128 {
    wait.as_millis() / 100
}

/// The helper's script: waits for `$1` to exit, polling at most `$2` times, while the pending file
/// `$3` is there; then removes it and runs the rest, unless a window of the app holds the window
/// lock `$4` (the user opened it again). A program that isn't there to start is written to the
/// helper's log `$5`, its only trace. A process still running when the polls run out is left
/// alone, and a removed pending file (the update called off) starts nothing. Without `flock` the
/// lock can't be tested, so the restart is skipped: the update itself is already in place.
#[cfg(unix)]
const WAIT_THEN_RUN: &str = r#"pid=$1; n=$2; p=$3; lock=$4; log=$5; shift 5; i=0
while kill -0 "$pid" 2>/dev/null; do [ "$i" -ge "$n" ] && exit 1; [ -e "$p" ] || exit 1; sleep 0.1; i=$((i+1)); done
[ -e "$p" ] || exit 1
rm -f -- "$p"
command -v flock >/dev/null 2>&1 || exit 0
flock -n "$lock" true 2>/dev/null || exit 0
case $1 in */*) [ -f "$1" ] && [ -x "$1" ] ;; *) command -v "$1" >/dev/null 2>&1 ;; esac || {
  mkdir -p -- "${log%/*}" && printf "%s couldn't start %s again; open it yourself\n" "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$1" >> "$log"
  exit 1
}
exec "$@""#;

#[cfg(unix)]
fn helper_command(
    app: &App,
    pid: u32,
    wait: std::time::Duration,
    pending: &Path,
    lock: &Path,
    log: &Path,
    command: &[&std::ffi::OsStr],
) -> std::process::Command {
    let mut cmd = process::command("/bin/sh");
    cmd.arg("-c").arg(WAIT_THEN_RUN).arg("sh").arg(pid.to_string()).arg(polls(wait).to_string()).arg(pending).arg(lock).arg(log);
    cmd.args(command);
    clear_pretend_version(&mut cmd, app);
    cmd
}

#[cfg(target_os = "linux")]
fn parse_flatpak_instance_id(info: &str) -> Option<String> {
    for line in info.lines() {
        if let Some(id) = line.trim().strip_prefix("instance-id=") {
            let trimmed = id.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn flatpak_instance_id() -> Option<String> {
    let info = std::fs::read_to_string("/.flatpak-info").ok()?;
    parse_flatpak_instance_id(&info)
}

#[cfg(target_os = "linux")]
fn parse_flatpak_host_pid(ps_output: &str, target_instance: &str) -> Option<u32> {
    for line in ps_output.lines() {
        let mut parts = line.split_whitespace();
        if let (Some(inst), Some(pid)) = (parts.next(), parts.next())
            && inst == target_instance
        {
            return pid.parse().ok();
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn flatpak_host_pid() -> Option<u32> {
    let instance_id = flatpak_instance_id()?;
    let out = process::capture_flatpak(&["ps", "--columns=instance,pid"], std::time::Duration::from_secs(3))?;
    parse_flatpak_host_pid(&out, &instance_id)
}

/// Starts a host helper that waits for this Flatpak instance to exit, then relaunches it via Flatpak on the host.
#[cfg(target_os = "linux")]
fn relaunch_flatpak_after_exit(app: &App, paths: &Paths, restart_args: &[OsString], start: Start<'_>) -> Result<(), String> {
    let host_pid = flatpak_host_pid();
    let instance_id = flatpak_instance_id();
    // Each wait clause polls until the old process is gone, then execs the relaunch command.
    // If the old process is still alive after `CLOSE_WAIT` the helper gives up WITHOUT launching a
    // second copy, which is the safe choice: the update is in place, and the next start runs it.
    let n = polls(CLOSE_WAIT);
    // As the Unix helper: only while the update still waits, and never beside a window opened
    // again (the window lock; the sandbox's cache is the same path on the host).
    let after = FLATPAK_AFTER_WAIT;
    let (wait_clause, target_arg) = match (host_pid, instance_id) {
        (Some(pid), _) => (
            format!(
                r#"pid=$1; p=$2; lock=$3; shift 3; i=0; while kill -0 "$pid" 2>/dev/null; do [ $i -ge {n} ] && exit 1; [ -e "$p" ] || exit 1; sleep 0.1; i=$((i+1)); done; {after}"#
            ),
            pid.to_string(),
        ),
        (None, Some(id)) => (
            format!(
                r#"id=$1; p=$2; lock=$3; shift 3; i=0; while flatpak ps --columns=instance 2>/dev/null | grep -q "^$id$"; do [ $i -ge {n} ] && exit 1; [ -e "$p" ] || exit 1; sleep 0.1; i=$((i+1)); done; {after}"#
            ),
            id,
        ),
        // Without either, starting it again could only meet the old copy still running.
        (None, None) => return Err(format!("{} is updated; quit and reopen it to start the new version", app.name)),
    };
    let script = format!("({wait_clause}) &");
    start(flatpak_restart_command(app, &script, &target_arg, &pending_file(paths), &window_lock_file(paths), restart_args))
        .map_err(|e| format!("couldn't schedule the Flatpak restart ({e})"))
}

/// What the Flatpak restart does once the old instance is gone: what the Unix helper does
/// ([`WAIT_THEN_RUN`]), with the pending file in `$p` and the window lock in `$lock`.
#[cfg(target_os = "linux")]
const FLATPAK_AFTER_WAIT: &str =
    r#"[ -e "$p" ] || exit 1; rm -f -- "$p"; command -v flock >/dev/null 2>&1 || exit 0; flock -n "$lock" true 2>/dev/null || exit 0; exec "$@""#;

/// `restart_args` follow the app's id: `flatpak run` reads no option after it.
#[cfg(target_os = "linux")]
fn flatpak_restart_command(app: &App, script: &str, target: &str, pending: &Path, lock: &Path, restart_args: &[OsString]) -> std::process::Command {
    let app_id = app.bundle_id();
    // flatpak run reapplies persistent overrides; removing inherited variables alone is insufficient.
    let global_unset = format!("--unset-env={PRETEND_VAR}");
    let app_unset = format!("--unset-env={}", pretend_var(app));
    let mut cmd = process::command("flatpak-spawn");
    cmd.args(["--host", "sh", "-c", script, "sh", target]).arg(pending).arg(lock).args(["flatpak", "run", &global_unset, &app_unset, &app_id]);
    cmd.args(restart_args);
    clear_pretend_version(&mut cmd, app);
    cmd
}

/// The first argument of the Windows update helper: a copy of this program that finishes an
/// update once the launcher has exited (see [`finish`]).
pub const FINISH_FLAG: &str = "--finish-update";

/// What the update helper does once the old launcher has exited.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))]
enum Finish {
    /// Run the new MSI, which reinstalls into the same folder.
    Msi(PathBuf),
    /// Unpack the new portable zip into `tmp` and copy it over the launcher's folder.
    Portable { zip: PathBuf, tmp: PathBuf },
}

/// The helper's arguments: [`FINISH_FLAG`], the process id to wait for, the exe to start
/// afterwards, the SHA-256 the download was checked against, the step, and, when there are any,
/// [`RESTART_ARGS`] and the arguments to start the exe with.
#[cfg_attr(not(windows), allow(dead_code))]
fn helper_args(pid: u32, exe: &Path, finish: &Finish, sha256: &str, restart_args: &[OsString]) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec![FINISH_FLAG.into(), pid.to_string().into(), exe.into(), sha256.into()];
    match finish {
        Finish::Msi(msi) => args.extend(["msi".into(), msi.into()]),
        Finish::Portable { zip, tmp } => args.extend(["portable".into(), zip.into(), tmp.into()]),
    }
    if !restart_args.is_empty() {
        args.push(RESTART_ARGS.into());
        args.extend_from_slice(restart_args);
    }
    args
}

/// Ends the helper's own arguments: whatever follows is the app's, even when it reads like one of
/// the helper's. The step before it has a fixed length, so it is found by its place, not searched.
#[cfg_attr(not(windows), allow(dead_code))]
const RESTART_ARGS: &str = "--";

/// What [`helper_args`] says.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))]
struct HelperArgs {
    pid: u32,
    exe: PathBuf,
    step: Finish,
    sha256: String,
    restart_args: Vec<OsString>,
}

/// Reads [`helper_args`] back.
#[cfg_attr(not(windows), allow(dead_code))]
fn parse_helper_args(args: &[OsString]) -> Option<HelperArgs> {
    let [flag, pid, exe, sha256, step @ ..] = args else { return None };
    if flag != FINISH_FLAG {
        return None;
    }
    let pid = pid.to_str()?.parse().ok()?;
    let sha256 = sha256.to_str().filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))?.to_string();
    let (step, rest) = match step {
        [kind, msi, rest @ ..] if kind == "msi" => (Finish::Msi(msi.into()), rest),
        [kind, zip, tmp, rest @ ..] if kind == "portable" => (Finish::Portable { zip: zip.into(), tmp: tmp.into() }, rest),
        _ => return None,
    };
    let restart_args = match rest {
        [] => Vec::new(),
        [separator, args @ ..] if separator == RESTART_ARGS => args.to_vec(),
        _ => return None,
    };
    Some(HelperArgs { pid, exe: exe.into(), step, sha256, restart_args })
}

#[cfg_attr(not(windows), allow(dead_code))]
fn msi_finish(file: &Path) -> Result<Finish, String> {
    install::msi_path(file).map(Finish::Msi)
}

/// What the helper does with the download `file` to update `install`.
#[cfg(windows)]
fn windows_finish(app: &App, install: &Install, paths: &Paths, file: &Path) -> Result<Finish, String> {
    match install {
        Install::Msi(_) => msi_finish(file),
        Install::Portable(exe) | Install::Standalone(exe) => {
            exe.parent().ok_or_else(|| format!("{} isn't in a folder", app.name))?;
            Ok(Finish::Portable { zip: resolved_download(file)?, tmp: paths.cache.join(PORTABLE_STAGING) })
        }
        _ => Err(format!("this copy of {} can't update itself; download the new version instead", app.name)),
    }
}

/// The download's path with every link and junction resolved: the helper refuses a download it
/// reaches through one (see [`hold_verified`]).
#[cfg(windows)]
fn resolved_download(file: &Path) -> Result<PathBuf, String> {
    dunce::canonicalize(file).map_err(|e| format!("couldn't resolve {} ({e})", file.display()))
}

/// The cache folder the update helper is copied into.
#[cfg_attr(not(windows), allow(dead_code))]
const HELPER_DIR: &str = "launcher-update-helper";
/// The cache folder a portable update is unpacked into.
#[cfg_attr(not(windows), allow(dead_code))]
const PORTABLE_STAGING: &str = "launcher-update";

/// Copies this program into the cache and starts the copy as the update helper, which waits for
/// `pid` to exit, does `finish` and starts `exe` with `restart_args`. Run from the cache, the helper doesn't hold the
/// installed exe that the step replaces.
#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
fn windows_helper(
    app: &App,
    paths: &Paths,
    pid: u32,
    exe: &Path,
    finish: &Finish,
    sha256: &str,
    restart_args: &[OsString],
    start: Start<'_>,
) -> Result<(), String> {
    let program = std::env::current_exe().map_err(|e| format!("couldn't find this program ({e})"))?;
    let dir = paths.cache.join(HELPER_DIR);
    // The previous update's copy, when it's still there.
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("couldn't schedule the update ({e})"))?;
    let helper = dir.join(program.file_name().ok_or("this program has no file name")?);
    std::fs::copy(&program, &helper).map_err(|e| format!("couldn't schedule the update ({e})"))?;
    let mut cmd = process::command(&helper);
    cmd.args(helper_args(pid, exe, finish, sha256, restart_args));
    clear_pretend_version(&mut cmd, app);
    start(cmd).map_err(|e| format!("couldn't schedule the update ({e})"))
}

/// Finishes an update when this program was started as the update helper; `args` are its
/// arguments without the program name. `None` when they don't start with [`FINISH_FLAG`]. The
/// app is started again even when the step fails: the old copy is then still in place. In test
/// mode ([`crate::test_mode`]) it only refuses, and says so in the test folder's log.
#[cfg(windows)]
pub fn finish(app: &App, args: &[OsString]) -> Option<Result<(), String>> {
    if args.first().is_none_or(|a| a != FINISH_FLAG) {
        return None;
    }
    if let Err(off) = crate::test_mode::refuse() {
        match Paths::for_app(app) {
            Ok(paths) => refuse(&paths, &off),
            Err(e) => log::warn!("{off}, and the updater has no folders ({e})"),
        }
        return Some(Err(off));
    }
    let Some(HelperArgs { pid, exe, step, sha256, restart_args }) = parse_helper_args(args) else {
        return Some(Err("the update helper's arguments are incomplete".into()));
    };
    let Ok(me) = std::env::current_exe() else { return Some(Err("the update helper couldn't find itself".into())) };
    let paths = match Paths::for_exe(app, &exe) {
        Ok(paths) => paths,
        Err(e) => return Some(Err(e)),
    };
    // Nothing runs unless this is the app's own update, signed like this helper.
    if let Err(e) = check_helper(app, &me, &paths, &exe, &step).and_then(|()| signed_like(app, &me, &exe)) {
        refuse(&paths, &e);
        return Some(Err(e));
    }
    // Read before the step: the update may move or replace the old exe.
    let registered =
        matches!(step, Finish::Msi(_)) && matches!(crate::msi_copy::windows::find(app, &exe), Some(crate::msi_copy::MsiCopy::Registered { .. }));
    let done = run_step_with(app, &me, pid, &exe, &step, &sha256, CLOSE_WAIT, Some(&paths));
    // Called off by the user: nothing to report, and nothing to start.
    if done.as_ref().is_err_and(|e| e == CANCELLED) {
        helper_log(&paths, "called off");
        let _ = std::fs::remove_file(pending_file(&paths));
        return Some(Err(CANCELLED.into()));
    }
    match &done {
        Ok(_) => helper_log(&paths, &format!("{} is installed", app.name)),
        Err(e) => {
            helper_log(&paths, &format!("not installed: {e}"));
            record_failure(&paths, e);
        }
    }
    // After the error is recorded: a copy that sees the pending update gone reads why.
    let _ = std::fs::remove_file(pending_file(&paths));
    // Asked again now: a copy that never closed, or one opened again, must not be joined by a
    // second one.
    let closed = done.is_ok() || process::wait_for_exit(pid, std::time::Duration::ZERO) == process::Exit::Exited;
    // The new app (a portable copy may now run under the app's new name), or the old one when the step failed.
    let (exe, done) = match done {
        Ok(started) => (exe_after_msi(app, registered, &started), Ok(())),
        Err(e) => (exe, Err(e)),
    };
    // A failed move can leave no program to start; its recorded error already says how to get
    // the app back, and a restart error must not replace it.
    if !restarts(done.is_ok(), exe.is_file(), closed) {
        return Some(done);
    }
    // A window opened again (or a lock that can't be tested): no second copy beside it.
    if window_open(&paths) != Some(false) {
        return Some(done);
    }
    let started = signed_like(app, &me, &exe).and_then(|()| start_again(&exe, &restart_args));
    match &started {
        Ok(()) => helper_log(&paths, &started_line(app, restart_args.len())),
        Err(e) => {
            helper_log(&paths, &format!("couldn't start the app again: {e}"));
            record_failure(&paths, e);
        }
    }
    Some(done.and(started))
}

/// Starts `exe` with the arguments the app asked to be started again with. The error, which goes
/// to the log and to the next start, names only the program.
#[cfg(windows)]
fn start_again(exe: &Path, restart_args: &[OsString]) -> Result<(), String> {
    let mut cmd = std::process::Command::new(exe);
    cmd.args(restart_args);
    process::spawn_detached(cmd).map_err(|e| format!("couldn't start {} ({e})", exe.display()))
}

/// The log's line for a started app: how many arguments it got, never which (they may hold a
/// person's folders, or a token).
#[cfg_attr(not(windows), allow(dead_code))]
fn started_line(app: &App, arguments: usize) -> String {
    match arguments {
        0 => format!("started {} again", app.name),
        1 => format!("started {} again with 1 argument", app.name),
        n => format!("started {} again with {n} arguments", app.name),
    }
}

/// Finishes an update on non-Windows platforms (no-op helper).
#[cfg(not(windows))]
pub fn finish(_app: &App, _args: &[OsString]) -> Option<Result<(), String>> {
    None
}

/// Where a failed update's error waits for the next start.
fn failure_file(paths: &Paths) -> PathBuf {
    paths.logs().join("self-update-error.txt")
}

/// Records a failed update: the next check offers the update again, and the next start shows `error`.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn record_failure(paths: &Paths, error: &str) {
    let _ = std::fs::remove_file(marker(paths));
    let _ = std::fs::create_dir_all(paths.logs());
    let _ = crate::paths::write_atomic(&failure_file(paths), error.as_bytes());
}

/// The error of the last update, if it failed, once.
pub fn take_failure(paths: &Paths) -> Option<String> {
    let file = failure_file(paths);
    let error = std::fs::read_to_string(&file).ok()?;
    let _ = std::fs::remove_file(&file);
    Some(error)
}

/// Whether `exe` is named like this app's own executable (case-insensitive, any of its ids).
#[cfg(windows)]
fn is_own_executable(app: &App, exe: &Path) -> bool {
    exe.file_stem().and_then(|stem| stem.to_str()).is_some_and(|stem| app.stems().any(|id| id.eq_ignore_ascii_case(stem)))
}

/// Refuses an executable that isn't this app's own, as the helper would.
#[cfg(windows)]
fn own_executable(app: &App, exe: &Path) -> Result<(), String> {
    if is_own_executable(app, exe) { Ok(()) } else { Err(format!("the update helper only finishes {}'s own update", app.name)) }
}

/// Checks, while the app still runs and can show the error, what the helper checks before
/// it installs: this program, the installed exe and the new MSI are signed by one publisher, and
/// the helper finds the cache in `paths` that holds its copy, the download and the staging folder.
#[cfg(windows)]
fn windows_precheck(app: &App, install: &Install, paths: &Paths, download: &Path) -> Result<(), String> {
    let me = std::env::current_exe().map_err(|e| format!("couldn't find this program ({e})"))?;
    match install {
        Install::Msi(exe) => signed_like(app, &me, exe)
            .and_then(|()| msi_step(app, exe).map(drop))
            .and_then(|()| signed_like(app, &me, download))
            .and_then(|()| own_executable(app, exe))
            .and_then(|()| same_cache_as_helper(app, paths, exe)),
        Install::Portable(exe) | Install::Standalone(exe) => {
            signed_like(app, &me, exe).and_then(|()| own_executable(app, exe)).and_then(|()| same_cache_as_helper(app, paths, exe))
        }
        _ => Ok(()),
    }
}

/// Accepts `paths` when the update helper, which finds the app's folders again from `exe`
/// ([`Paths::for_exe`]), finds the same cache. Refuses an app that keeps its files in the
/// temporary folder because its own folders couldn't be found.
#[cfg(windows)]
fn same_cache_as_helper(app: &App, paths: &Paths, exe: &Path) -> Result<(), String> {
    let canonical = |p: &Path| p.canonicalize().ok();
    let theirs = Paths::for_exe(app, exe).ok().and_then(|helper| canonical(&helper.cache));
    if theirs.is_some() && theirs == canonical(&paths.cache) {
        Ok(())
    } else {
        Err(format!("{} can't update itself while it keeps its files in {}; download the new version instead", app.name, paths.cache.display()))
    }
}

/// Accepts `file` when it carries a valid Authenticode signature from the same publisher as
/// `reference`, this program. Refuses an unsigned file, another publisher's, and every file when
/// `reference` itself isn't signed — unless both are unsigned: the Local suite's releases are
/// unsigned, and the downloader already verified the download against the release's SHA-256
/// (GitHub's per-asset digest) over HTTPS, which is then the channel's trust anchor. A signed
/// file offered to an unsigned copy is still refused: it would be another channel's.
#[cfg(windows)]
fn signed_like(app: &App, reference: &Path, file: &Path) -> Result<(), String> {
    let publisher = |path: &Path| verifysign::verify_file(path).map(|signature| signature.subject_name());
    match publisher(reference) {
        // A signed copy updates only through its own publisher.
        Ok(ours) => {
            let theirs = publisher(file).map_err(|e| format!("{} isn't signed ({e})", file.display()))?;
            if ours == theirs { Ok(()) } else { Err(format!("{} isn't signed by {}'s publisher", file.display(), app.name)) }
        }
        // An unsigned copy (this suite's releases): the release's checksum already verified the
        // download, so an unsigned file is this channel's own update.
        Err(_) => match publisher(file) {
            Ok(_) => Err(format!("{} is signed, but this copy of {} isn't, so it looks like another channel's file", file.display(), app.name)),
            Err(_) => Ok(()),
        },
    }
}

/// Whether `file` is a Windows program or library (it starts with the `MZ` header), whatever its
/// name.
#[cfg(windows)]
fn is_program(file: &Path) -> bool {
    use std::io::Read;
    let mut magic = [0u8; 2];
    std::fs::File::open(file).and_then(|mut f| f.read_exact(&mut magic)).is_ok() && magic == *b"MZ"
}

/// Allows only the app's own update: `exe` is this app's MSI or portable installation,
/// of the kind `step` updates, and the helper (`me`), the download and the staging folder are in
/// that installation's cache. Anything else is refused before the helper runs or starts a file.
#[cfg(windows)]
fn check_helper(app: &App, me: &Path, paths: &Paths, exe: &Path, step: &Finish) -> Result<(), String> {
    let refused = || format!("the update helper only finishes {}'s own update", app.name);
    let canonical = |p: &Path| p.canonicalize().map_err(|_| refused());
    let cache = canonical(&paths.cache)?;
    if canonical(me.parent().ok_or_else(refused)?)? != cache.join(HELPER_DIR) {
        return Err(refused());
    }
    let exe = canonical(exe)?;
    // Whatever the folder, the program to restart is this app's own, never another executable.
    if !is_own_executable(app, &exe) {
        return Err(refused());
    }
    let downloads = canonical(&paths.downloads())?;
    let in_downloads = |file: &Path| canonical(file).map(|f| f.parent() == Some(downloads.as_path()));
    let allowed = match (detect(app, &exe), step) {
        (Some(Install::Msi(installed)), Finish::Msi(msi)) => installed == exe && in_downloads(msi)?,
        (Some(Install::Portable(installed) | Install::Standalone(installed)), Finish::Portable { zip, tmp }) => {
            installed == exe
                && in_downloads(zip)?
                && tmp.file_name().is_some_and(|n| n == PORTABLE_STAGING)
                && canonical(tmp.parent().ok_or_else(refused)?)? == cache
        }
        _ => false,
    };
    if allowed { Ok(()) } else { Err(refused()) }
}

/// Lets a Windows test observe both sides of `run_step`'s wait for the old launcher. Compiled only
/// for tests, so production behavior is unchanged.
#[cfg(all(test, windows))]
mod wait_watch {
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::sync::{Mutex, PoisonError};

    /// A test's two observations of one wait, keyed by the launcher's pid.
    pub(super) struct Channels {
        /// Sent just before `run_step` calls the wait.
        pub(super) entered: Receiver<()>,
        /// Sent right after the wait returns, before any extraction, and carries the wait's result.
        pub(super) returned: Receiver<bool>,
    }

    struct Watch {
        pid: u32,
        entered: Option<Sender<()>>,
        returned: Option<Sender<bool>>,
    }

    static WATCH: Mutex<Option<Watch>> = Mutex::new(None);

    pub(super) fn watch(pid: u32) -> Channels {
        let (entered, entered_rx) = mpsc::channel();
        let (returned, returned_rx) = mpsc::channel();
        *WATCH.lock().unwrap_or_else(PoisonError::into_inner) = Some(Watch { pid, entered: Some(entered), returned: Some(returned) });
        Channels { entered: entered_rx, returned: returned_rx }
    }

    /// Notes that `run_step` is about to wait. Only the first call for a watched pid is kept.
    pub(super) fn entered(pid: u32) {
        let mut watch = WATCH.lock().unwrap_or_else(PoisonError::into_inner);
        let sender = watch.as_mut().filter(|watch| watch.pid == pid).and_then(|watch| watch.entered.take());
        if let Some(sender) = sender {
            let _ = sender.send(());
        }
    }

    /// Notes the wait's result as soon as it returns; the step hasn't run yet.
    pub(super) fn returned(pid: u32, waited: bool) {
        let mut watch = WATCH.lock().unwrap_or_else(PoisonError::into_inner);
        let sender = watch.as_mut().filter(|watch| watch.pid == pid).and_then(|watch| watch.returned.take());
        if let Some(sender) = sender {
            let _ = sender.send(waited);
        }
    }
}

/// Opens the downloaded `file` so that nothing can write, replace or delete it while the handle
/// lives, and checks that it's still the file the app verified (`sha256`). The app checked the
/// download before it exited; the folder is the user's own, so any of their programs could have
/// swapped the file since, and an MSI then runs with whatever rights the user grants the update.
#[cfg(windows)]
fn hold_verified(file: &Path, sha256: &str) -> Result<std::fs::File, String> {
    use std::os::windows::fs::OpenOptionsExt;
    /// `FILE_SHARE_READ` alone: others may read, as Windows Installer does, but not write or delete.
    const SHARE_READ: u32 = 1;
    let unreadable = |e: std::io::Error| format!("couldn't read {} ({e})", file.display());
    // The installer opens the file by its path again. With a link or junction on the way, the
    // path could be pointed at another file while this one is held; without one, a folder that
    // holds an open file can't be renamed, so the path keeps naming the held file. The app hands
    // over a resolved path, so a link here was put there afterwards.
    let linked = |p: &Path| p.symlink_metadata().is_ok_and(|m| m.file_type().is_symlink());
    if let Some(link) = file.ancestors().find(|p| linked(p)) {
        return Err(format!("{} is a link, so the update in {} wasn't installed", link.display(), file.display()));
    }
    let mut held = std::fs::OpenOptions::new().read(true).share_mode(SHARE_READ).open(file).map_err(unreadable)?;
    let found = crate::http::sha256_reader(&mut held).map_err(unreadable)?;
    if file.ancestors().any(linked) {
        // Checked again with the file held: from here on the path can't change.
        Err(format!("{} is reached through a link, so the update wasn't installed", file.display()))
    } else if found.eq_ignore_ascii_case(sha256) {
        Ok(held)
    } else {
        Err(format!("{} changed after it was verified, so the update wasn't installed", file.display()))
    }
}

/// Waits up to `wait` for `pid` to exit, does `step` once it has, and removes the download either
/// way. The download must still be the file the app verified (`sha256`), and stays locked while
/// the step runs; the MSI, and every program in the portable zip, must be signed like `reference`.
/// Returns the program to start afterwards: `exe`, or the renamed program a portable update put
/// beside it. The helper itself uses [`run_step_with`], which can be called off.
#[cfg(all(windows, test))]
fn run_step(app: &App, reference: &Path, pid: u32, exe: &Path, step: &Finish, sha256: &str, wait: std::time::Duration) -> Result<PathBuf, String> {
    run_step_with(app, reference, pid, exe, step, sha256, wait, None)
}

/// Waits up to `wait` for `pid` to exit, looking each second whether the update still waits
/// ([`pending_until`] in `paths`): called off ([`cancel_pending`]) or past its time, the wait ends
/// with `None`, also when the app has just exited (the app decides, and it called it off).
#[cfg(windows)]
fn wait_while_pending(pid: u32, wait: std::time::Duration, paths: Option<&Paths>) -> Option<process::Exit> {
    let deadline = std::time::Instant::now() + wait;
    let called_off = || paths.is_some_and(|p| pending_until(p).is_none());
    loop {
        if called_off() {
            return None;
        }
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match process::wait_for_exit(pid, left.min(std::time::Duration::from_secs(1))) {
            process::Exit::Running if !left.is_zero() => {}
            process::Exit::Exited if called_off() => return None,
            other => return Some(other),
        }
    }
}

/// [`run_step`] for the helper (`paths`: the app's folders): the wait stops when the update is
/// called off ([`CANCELLED`]), and the step doesn't run while a window of the app holds the window
/// lock (the user opened it again while the helper waited). A lock that can't be tested never
/// keeps the update from installing.
#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
fn run_step_with(
    app: &App,
    reference: &Path,
    pid: u32,
    exe: &Path,
    step: &Finish,
    sha256: &str,
    wait: std::time::Duration,
    paths: Option<&Paths>,
) -> Result<PathBuf, String> {
    #[cfg(test)]
    wait_watch::entered(pid);
    // The test hook needs the result, so it is stored rather than consumed by the branch.
    let exit = wait_while_pending(pid, wait, paths);
    // The app closed, but a window of it is open again: the user went on in it.
    let reopened = exit == Some(process::Exit::Exited) && paths.and_then(window_open) == Some(true);
    #[cfg(test)]
    wait_watch::returned(pid, exit == Some(process::Exit::Exited) && !reopened);
    let download = match step {
        Finish::Msi(file) | Finish::Portable { zip: file, .. } => file,
    };
    let result = match exit {
        None => Err(CANCELLED.to_string()),
        Some(process::Exit::Exited) if reopened => {
            Err(format!("{} was opened again before the update could be installed; update again from it", app.name))
        }
        Some(process::Exit::Exited) => {
            // Held until the step is over: the installer reads the very file whose hash was checked.
            hold_verified(download, sha256).and_then(|_held| match step {
                Finish::Msi(msi) => signed_like(app, reference, msi)
                    .and_then(|()| msi_step(app, exe))
                    .and_then(|step| crate::msi_migrate::windows::run(msi, &step))
                    .map(|()| exe.to_path_buf()),
                Finish::Portable { zip, tmp } => match (exe.parent(), exe.file_name()) {
                    (Some(dir), Some(running)) => {
                        let names = portable_program_names(app, running);
                        crate::portable::unpack_over(zip, tmp, dir, &names, &|file| {
                            // The expected executable must be signed even when its contents aren't a PE file.
                            if file.file_name().is_some_and(|n| names.iter().any(|name| name == n)) || is_program(file) {
                                signed_like(app, reference, file)
                            } else {
                                Ok(())
                            }
                        })
                        .map(|installed| {
                            let new = dir.join(&installed);
                            if !installed.eq_ignore_ascii_case(running) {
                                // The program under the old name would stay behind at the old version.
                                let _ = std::fs::remove_file(exe);
                            }
                            new
                        })
                    }
                    _ => Err(format!("{} isn't in a folder", app.name)),
                },
            })
        }
        Some(process::Exit::Running) => {
            Err(format!("{} was still running after {}, so the update wasn't installed. Close it, then update again", app.name, in_words(wait)))
        }
        Some(process::Exit::Unknown(why)) => {
            Err(format!("couldn't tell whether {} had closed ({why}), so the update wasn't installed. Close it, then update again", app.name))
        }
    };
    match step {
        Finish::Msi(msi) => {
            let _ = std::fs::remove_file(msi);
        }
        // `unpack_over` removes the staging folder, unless it holds files it couldn't put back.
        Finish::Portable { zip, .. } => {
            let _ = std::fs::remove_file(zip);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The checksum the app would hand the helper for `step`'s download as it is on disk now.
    #[cfg(windows)]
    fn sha_of(step: &Finish) -> String {
        let (Finish::Msi(file) | Finish::Portable { zip: file, .. }) = step;
        crate::http::sha256_file(file).unwrap_or_else(|_| "0".repeat(64))
    }

    /// The window the helper closes: the app verified the download and exited, and another program
    /// of the same user replaced the file before the helper got to it.
    #[cfg(windows)]
    #[test]
    fn a_download_replaced_after_the_app_verified_it_is_not_installed() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("app");
        std::fs::create_dir_all(&folder).unwrap();
        let exe = folder.join("artcraft-launcher.exe");
        std::fs::write(&exe, "0.1.0").unwrap();
        let zip = dir.path().join("artcraft-launcher-0.2.0-windows-x64-portable.zip");
        std::fs::write(&zip, b"what the release published").unwrap();
        let step = Finish::Portable { zip: zip.clone(), tmp: dir.path().join("cache").join(PORTABLE_STAGING) };
        let verified = sha_of(&step);
        std::fs::write(&zip, b"what something else put there").unwrap();
        let error =
            run_step(&crate::suite::LAUNCHER, &system_program("cmd.exe"), exited_pid(), &exe, &step, &verified, std::time::Duration::from_secs(5))
                .unwrap_err();
        assert!(error.contains("changed after it was verified"), "{error}");
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "0.1.0");
        assert!(!zip.exists(), "the swapped download is removed");
    }

    /// While the helper holds the verified download nothing can write, replace or delete it, so
    /// the file the installer reads is the file whose checksum matched.
    #[cfg(windows)]
    #[test]
    fn a_verified_download_cannot_be_swapped_while_it_is_held() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("update.msi");
        std::fs::write(&file, b"package").unwrap();
        let sha = crate::http::sha256_file(&file).unwrap();
        let held = hold_verified(&file, &sha).unwrap();
        assert!(std::fs::write(&file, b"other").is_err(), "written while held");
        assert!(std::fs::remove_file(&file).is_err(), "deleted while held");
        assert!(std::fs::rename(dir.path().join("update.msi"), dir.path().join("moved.msi")).is_err(), "moved while held");
        assert_eq!(std::fs::read(&file).unwrap(), b"package", "reading stays possible: Windows Installer reads it");
        drop(held);
        std::fs::remove_file(&file).unwrap();
    }

    /// The installer opens the download by path: the folders on the way can't be swapped while
    /// the file is held, and a download reached through a junction is refused.
    #[cfg(windows)]
    #[test]
    fn a_verified_download_keeps_its_path_and_is_not_reached_through_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let downloads = root.join("downloads");
        std::fs::create_dir(&downloads).unwrap();
        let file = downloads.join("update.msi");
        std::fs::write(&file, b"package").unwrap();
        let sha = crate::http::sha256_file(&file).unwrap();
        let held = hold_verified(&file, &sha).unwrap();
        assert!(std::fs::rename(&downloads, root.join("moved")).is_err(), "the folder was renamed under the held file");
        drop(held);

        let link = root.join("link");
        let made = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(&link).arg(&downloads).output().unwrap();
        assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
        let error = hold_verified(&link.join("update.msi"), &sha).unwrap_err();
        assert!(error.contains("is a link"), "{error}");
        let _ = std::fs::remove_dir(&link);
    }

    /// A shipped app ignores the pretend variables: with the switches off only its own version counts.
    #[test]
    fn without_the_test_switches_only_the_real_version_counts() {
        let child = "CRAFT_UPDATE_SWITCH_TEST_CHILD";
        if std::env::var_os(child).is_some() {
            let app = &crate::suite::LAUNCHER;
            assert_eq!(current_version_with(app, "1.2.3", true), version::parse("0.0.1"));
            assert_eq!(current_version_with(app, "1.2.3", false), version::parse("1.2.3"));
            return;
        }
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "self_update::tests::without_the_test_switches_only_the_real_version_counts", "--nocapture"])
            .env(child, "1")
            .env(PRETEND_VAR, "0.0.1")
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[cfg(unix)]
    #[test]
    fn msi_self_update_uses_the_target_of_a_symlinked_download() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("Launcher O'Brien.msi");
        std::fs::write(&file, b"test package").unwrap();
        let link = dir.path().join("cached.msi");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert_eq!(msi_finish(&link).unwrap(), Finish::Msi(file.canonicalize().unwrap()));
    }

    #[test]
    fn a_missing_msi_cannot_schedule_a_self_update() {
        let dir = tempfile::tempdir().unwrap();
        assert!(msi_finish(&dir.path().join("missing.msi")).is_err());
    }

    /// The helper reads back exactly what the launcher passed it, paths with spaces and
    /// apostrophes included, and nothing that is incomplete or unknown.
    #[test]
    fn the_update_helper_reads_back_its_arguments() {
        let exe = Path::new(r"C:\Users\O'Brien\AppData\Local\Programs\ArtCraft Launcher\artcraft-launcher.exe");
        let msi = Finish::Msi(PathBuf::from(r"C:\Users\O'Brien\AppData\Local\ArtCraft Launcher\cache\artcraft-launcher-0.7.0-windows-x64.msi"));
        let portable =
            Finish::Portable { zip: PathBuf::from(r"D:\Tools\x 1.zip"), tmp: PathBuf::from(r"D:\Tools\ArtCraftLauncherData\cache\launcher-update") };
        for finish in [msi, portable] {
            let sha = "0123456789abcdefABCDEF".repeat(3)[..64].to_string();
            let args = helper_args(4242, exe, &finish, &sha, &[]);
            assert_eq!(args.first().map(OsString::as_os_str), Some(std::ffi::OsStr::new(FINISH_FLAG)));
            let read = HelperArgs { pid: 4242, exe: exe.to_path_buf(), step: finish, sha256: sha, restart_args: Vec::new() };
            assert_eq!(parse_helper_args(&args), Some(read));
        }
        let os = |args: &[&str]| args.iter().map(OsString::from).collect::<Vec<_>>();
        assert!(parse_helper_args(&os(&[FINISH_FLAG, "4242", "launcher.exe", SHA, "msi", "a.msi"])).is_some());
        for bad in [
            os(&[]),
            os(&["--hidden"]),
            os(&[FINISH_FLAG, "4242", "launcher.exe"]),
            os(&[FINISH_FLAG, "4242", "launcher.exe", SHA, "msi"]),
            os(&[FINISH_FLAG, "4242", "launcher.exe", SHA, "msi", "a.msi", "extra"]),
            os(&[FINISH_FLAG, "4242", "launcher.exe", SHA, "portable", "a.zip"]),
            os(&[FINISH_FLAG, "not a pid", "launcher.exe", SHA, "msi", "a.msi"]),
            os(&[FINISH_FLAG, "4242", "launcher.exe", SHA, "script", "Remove-Item C:\\"]),
            os(&["--finish", "4242", "launcher.exe", SHA, "msi", "a.msi"]),
            // the step without the checksum the download was verified against, or with one that isn't a SHA-256
            os(&[FINISH_FLAG, "4242", "launcher.exe", "msi", "a.msi"]),
            os(&[FINISH_FLAG, "4242", "launcher.exe", &SHA[1..], "msi", "a.msi"]),
            os(&[FINISH_FLAG, "4242", "launcher.exe", &SHA.replace('0', "g"), "msi", "a.msi"]),
        ] {
            assert_eq!(parse_helper_args(&bad), None, "{bad:?}");
        }
    }

    const SHA: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

    /// Arguments an app may ask to be started again with, the awkward ones included.
    fn awkward_args() -> Vec<OsString> {
        let mut args: Vec<OsString> =
            [r"C:\Users\Ann Lee\My notes\", r#"say "hi" \" there"#, "--", FINISH_FLAG, "msi", "", "$(touch /tmp/x) `id` ; %PATH% & 'q'", "ção"]
                .map(OsString::from)
                .to_vec();
        #[cfg(windows)]
        args.push(std::os::windows::ffi::OsStringExt::from_wide(&[0x61, 0xD800, 0x62]));
        #[cfg(unix)]
        args.push(std::os::unix::ffi::OsStringExt::from_vec(vec![b'a', 0xFF, b'b']));
        args
    }

    /// The app's own arguments reach the helper whole, and none is read as the helper's.
    #[test]
    fn the_helper_hands_the_apps_arguments_on_untouched() {
        let exe = Path::new(r"C:\Program Files\Local Writer\localwriter.exe");
        for step in [Finish::Msi("a.msi".into()), Finish::Portable { zip: "a.zip".into(), tmp: "staging".into() }] {
            let read = parse_helper_args(&helper_args(7, exe, &step, SHA, &awkward_args())).expect("the helper's arguments");
            assert_eq!(read, HelperArgs { pid: 7, exe: exe.to_path_buf(), step: step.clone(), sha256: SHA.into(), restart_args: awkward_args() });
            // Without the separator nothing after the step is the app's.
            let mut args = helper_args(7, exe, &step, SHA, &[]);
            args.push("--control".into());
            assert_eq!(parse_helper_args(&args), None);
        }
    }

    /// The same through a real Windows command line: a child reads what the helper would.
    #[cfg(windows)]
    #[test]
    fn the_apps_arguments_survive_a_windows_command_line() {
        const CHILD: &str = "CRAFT_UPDATE_RESTART_ARGS_CHILD";
        // The test runner only takes Unicode arguments.
        let sent: Vec<OsString> = awkward_args().into_iter().filter(|a| a.to_str().is_some()).collect();
        let step = Finish::Msi(r"C:\Users\Ann Lee\a.msi".into());
        if std::env::var_os(CHILD).is_some() {
            let args: Vec<OsString> = std::env::args_os().skip_while(|a| a != FINISH_FLAG).collect();
            assert_eq!(parse_helper_args(&args).map(|read| read.restart_args), Some(sent));
            return;
        }
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "self_update::tests::the_apps_arguments_survive_a_windows_command_line", "--"])
            .args(helper_args(7, Path::new(r"C:\a b\app.exe"), &step, SHA, &sent))
            .env(CHILD, "1")
            .status()
            .unwrap();
        assert!(status.success());
    }

    /// On Unix the program and its arguments are the helper's `"$@"`; `open` gets them after `--args`.
    #[test]
    fn the_unix_restart_keeps_each_argument_whole() {
        let args = awkward_args();
        let app = Path::new("/opt/local writer/localwriter");
        let command = relaunch_command(app, &args);
        assert_eq!((command[0], &command[1..]), (app.as_os_str(), &args.iter().map(OsString::as_os_str).collect::<Vec<_>>()[..]));
        assert_eq!(relaunch_command(app, &[]), [app.as_os_str()]);

        let bundle = Path::new("/Applications/Local Writer.app");
        let command = relaunch_bundle_command(bundle, &args);
        assert_eq!(command[..3], ["/usr/bin/open", "/Applications/Local Writer.app", "--args"].map(std::ffi::OsStr::new));
        assert_eq!(command[3..], args.iter().map(OsString::as_os_str).collect::<Vec<_>>());
        assert_eq!(relaunch_bundle_command(bundle, &[]), ["/usr/bin/open", "/Applications/Local Writer.app"].map(std::ffi::OsStr::new));
    }

    /// The Unix helper's shell starts the app with its arguments, none of them read as shell text.
    #[cfg(unix)]
    #[test]
    fn the_unix_helper_starts_the_app_with_its_arguments() {
        if crate::process::capture("sh", &["-c", "command -v flock"], std::time::Duration::from_secs(5)).is_none() {
            return;
        }
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());
        write_pending(&paths, crate::now() + 600).unwrap();
        let out = dir.path().join("got");
        let program = dir.path().join("my app");
        std::fs::write(&program, format!("#!/bin/sh\nprintf '%s\\0' \"$@\" > '{}'\n", out.display())).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut gone = std::process::Command::new("true").spawn().unwrap();
        gone.wait().unwrap();
        let args = awkward_args();
        let status = helper_command(
            &crate::suite::LAUNCHER,
            gone.id(),
            CLOSE_WAIT,
            &pending_file(&paths),
            &window_lock_file(&paths),
            &helper_log_file(&paths),
            &relaunch_command(&program, &args),
        )
        .status()
        .unwrap();
        assert!(status.success(), "{status}");
        let expected: Vec<u8> = args.iter().flat_map(|a| a.as_bytes().iter().copied().chain([0])).collect();
        assert_eq!(std::fs::read(&out).unwrap(), expected);
        assert!(!helper_log_file(&paths).exists(), "the arguments are nobody's to log");
    }

    /// `flatpak run` gets them after the app's id, where it reads no options.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_flatpak_restart_passes_the_arguments_after_the_apps_id() {
        let app = &crate::suite::LOCALWRITER;
        let args = awkward_args();
        let cmd = flatpak_restart_command(app, "exec \"$@\"", "123", Path::new("/tmp/pending"), Path::new("/tmp/window.lock"), &args);
        let got: Vec<&std::ffi::OsStr> = cmd.get_args().collect();
        let id = got.iter().position(|a| *a == app.bundle_id().as_str()).expect("the app's id");
        assert_eq!(got[id + 1..], args.iter().map(OsString::as_os_str).collect::<Vec<_>>());
    }

    /// The helper's log and its errors say how many arguments, never which.
    #[test]
    fn the_helpers_log_never_holds_the_arguments() {
        let app = &crate::suite::LOCALWRITER;
        assert_eq!(started_line(app, 0), "started Local Writer again");
        assert_eq!(started_line(app, 1), "started Local Writer again with 1 argument");
        assert_eq!(started_line(app, 3), "started Local Writer again with 3 arguments");
        #[cfg(windows)]
        {
            let dir = tempfile::tempdir().unwrap();
            let error = start_again(&dir.path().join("missing.exe"), &["--control-token".into(), "s3cret".into()]).unwrap_err();
            assert!(error.contains("missing.exe") && !error.contains("s3cret") && !error.contains("--control"), "{error}");
        }
    }

    /// Arguments that can't be passed on whole stop the update before the download, and say so.
    #[test]
    fn arguments_that_cannot_be_passed_on_are_refused_not_cut() {
        let app = &crate::suite::LOCALWRITER;
        assert_eq!(check_restart_args(app, &[]), Ok(()));
        // Only as the first one would the new version take it for the helper's flag.
        assert_eq!(check_restart_args(app, &["--control".into(), FINISH_FLAG.into()]), Ok(()));
        let helper = check_restart_args(app, &[FINISH_FLAG.into(), "1".into()]).unwrap_err();
        assert!(helper.contains(FINISH_FLAG), "{helper}");
        let files = |n: usize| (0..n).map(|i| OsString::from(format!(r"C:\Users\Ann Lee\Pictures\{i:05}.png"))).collect::<Vec<_>>();
        assert_eq!(check_restart_args(app, &files(100)), Ok(()));
        let many = check_restart_args(app, &files(2000)).unwrap_err();
        assert!(many.contains("wasn't updated") && !many.contains("Ann Lee"), "{many}");
        // One long argument alone, over what Linux lets a single one take.
        assert!(check_restart_args(app, &["x".repeat(128 * 1024).into()]).is_err());
    }

    /// The Unix count, on every platform: the zeros and pointers of many short arguments weigh more
    /// than their letters.
    #[test]
    fn the_unix_length_counts_each_arguments_overhead() {
        let overhead = 1 + size_of::<usize>();
        assert_eq!(argument_bytes(&[]), 0);
        assert_eq!(argument_bytes(&["".into(), "abc".into(), "ção".into()]), 3 * overhead + 3 + 5);
        assert!(argument_bytes(&vec!["a".into(); 8000]) > MAX_RESTART_BYTES);
    }

    /// The longest list let through does start on this system.
    #[cfg(unix)]
    #[test]
    fn the_longest_argument_let_through_still_starts() {
        let longest = OsString::from("x".repeat(MAX_RESTART_BYTES - 1 - size_of::<usize>()));
        assert_eq!(check_restart_args(&crate::suite::LOCALWRITER, std::slice::from_ref(&longest)), Ok(()));
        assert!(std::process::Command::new("true").arg(longest).status().unwrap().success());
    }

    /// A portable copy of Local Writer in `dir`, with its own folders, and a newer release of it
    /// that a loopback server hands out: the copy's program, the release, and the requests seen.
    #[cfg(windows)]
    fn portable_with_an_update(dir: &Path) -> (PathBuf, Release, std::sync::Arc<std::sync::Mutex<Vec<Option<String>>>>) {
        use crate::http::tests::{Reply, body, serve};
        std::fs::create_dir_all(dir).unwrap();
        let exe = dir.join("localwriter.exe");
        std::fs::write(&exe, "0.1.0").unwrap();
        std::fs::write(dir.join("portable.txt"), "").unwrap();
        let (zip, sha) = body();
        let (url, requests) = serve(zip.clone(), vec![Reply::Full]);
        let asset =
            crate::release::Asset { name: "localwriter-9.0.0-windows-x64-portable.zip".into(), size: zip.len() as u64, url, sha256: Some(sha) };
        (exe, Release { tag: "v9.0.0".into(), version: version::parse("9.0.0"), assets: vec![asset], ..Release::default() }, requests)
    }

    /// The whole way of the arguments but the start itself: an update downloads (from this machine)
    /// and hands the helper, on its command line, the arguments it was given and the step of a portable
    /// copy (the MSI's is in the test below).
    #[cfg(windows)]
    #[test]
    fn an_update_gives_the_helper_the_apps_arguments() {
        let app = &crate::suite::LOCALWRITER;
        let dir = tempfile::tempdir().unwrap();
        let (exe, release, _) = portable_with_an_update(dir.path());
        let paths = Paths::for_exe(app, &exe).unwrap();
        let platform = Platform { os: crate::Os::Windows, arch: crate::Arch::X64 };
        let http = Http::new(crate::TEST_AGENT).unwrap();
        for install in [Install::Portable(exe.clone()), Install::Standalone(exe.clone())] {
            let started = std::cell::RefCell::new(Vec::new());
            let start = |cmd: std::process::Command| {
                started.borrow_mut().push(cmd.get_args().map(OsString::from).collect::<Vec<_>>());
                Ok(())
            };
            let args = awkward_args();
            let stop = Stop::default();
            let done = update_with(app, &install, &release, platform, &http, &paths, &stop, &mut |_| {}, &|| Ok(()), Some("0.1.0"), &args, &start);
            assert_eq!(done, Ok(()), "{install:?}");
            let started = started.into_inner();
            assert_eq!(started.len(), 1, "{install:?}");
            let read = parse_helper_args(&started[0]).expect("the helper's arguments");
            assert_eq!(read.restart_args, args, "{install:?}");
            let zip = dunce::canonicalize(crate::install::download_path(&paths, &release.assets[0])).unwrap();
            assert_eq!(read.step, Finish::Portable { zip, tmp: paths.cache.join(PORTABLE_STAGING) }, "{install:?}");
        }
    }

    /// The same for an MSI copy, whose step is the MSI: from the step on, since what comes before asks
    /// Windows for the installed product. No installer runs; the helper isn't even started.
    #[cfg(windows)]
    #[test]
    fn an_msi_update_gives_the_helper_the_apps_arguments() {
        let app = &crate::suite::LOCALWRITER;
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(&dir.path().join("data"));
        let exe = dir.path().join("localwriter.exe");
        let msi = dir.path().join("localwriter-9.0.0-windows-x64.msi");
        std::fs::write(&msi, "not an installer").unwrap();
        let step = windows_finish(app, &Install::Msi(exe.clone()), &paths, &msi).unwrap();
        assert_eq!(step, Finish::Msi(dunce::canonicalize(&msi).unwrap()));
        let started = std::cell::RefCell::new(Vec::new());
        let start = |cmd: std::process::Command| {
            started.borrow_mut().push(cmd.get_args().map(OsString::from).collect::<Vec<_>>());
            Ok(())
        };
        let args = awkward_args();
        assert_eq!(windows_helper(app, &paths, 4242, &exe, &step, SHA, &args, &start), Ok(()));
        let started = started.into_inner();
        assert_eq!(started.len(), 1);
        let read = parse_helper_args(&started[0]).expect("the helper's arguments");
        assert_eq!(read, HelperArgs { pid: 4242, exe, step, sha256: SHA.into(), restart_args: args });
    }

    /// Too many arguments: the error comes before a byte is asked for, and nothing is started.
    #[cfg(windows)]
    #[test]
    fn arguments_over_the_limit_stop_the_update_before_the_download() {
        let app = &crate::suite::LOCALWRITER;
        let dir = tempfile::tempdir().unwrap();
        let (exe, release, requests) = portable_with_an_update(dir.path());
        let paths = Paths::for_exe(app, &exe).unwrap();
        let platform = Platform { os: crate::Os::Windows, arch: crate::Arch::X64 };
        let http = Http::new(crate::TEST_AGENT).unwrap();
        let args = [OsString::from("x".repeat(MAX_RESTART_UNITS))];
        let mut phases = Vec::new();
        let start = |_| -> Result<(), String> { panic!("started the helper") };
        let error = update_with(
            app,
            &Install::Portable(exe),
            &release,
            platform,
            &http,
            &paths,
            &Stop::default(),
            &mut |phase| phases.push(phase),
            &|| panic!("reached the restart"),
            Some("0.1.0"),
            &args,
            &start,
        )
        .unwrap_err();
        assert!(error.contains("wasn't updated"), "{error}");
        assert!(phases.is_empty(), "{phases:?}");
        assert!(requests.lock().unwrap().is_empty(), "it asked for the download");
    }

    /// Where the program that [`the_app_is_started_with_its_arguments`] starts writes what it got.
    #[cfg(windows)]
    const STARTED_DIR: &str = "CRAFT_UPDATE_STARTED_DIR";

    /// The helper's last step gives the program its arguments, whole. This test's own program stands
    /// in for the app, told by them to run [`the_app_that_is_started`]. A process in between carries
    /// the folder in its environment, which the started program inherits.
    #[cfg(windows)]
    #[test]
    fn the_app_is_started_with_its_arguments() {
        // The test runner only takes Unicode arguments, and leaves those after `--` to the test.
        let sent: Vec<OsString> = ["--exact", "self_update::tests::the_app_that_is_started", "--"]
            .map(OsString::from)
            .into_iter()
            .chain(awkward_args().into_iter().filter(|a| a.to_str().is_some()))
            .collect();
        if let Some(dir) = std::env::var_os(STARTED_DIR) {
            // Once: a start that lost the arguments runs every test, this one again.
            if std::fs::File::create_new(Path::new(&dir).join("once")).is_ok() {
                assert_eq!(start_again(&std::env::current_exe().unwrap(), &sent), Ok(()));
            }
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "self_update::tests::the_app_is_started_with_its_arguments"])
            .env(STARTED_DIR, dir.path())
            .status()
            .unwrap();
        assert!(status.success());
        let got = dir.path().join("got.json");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !got.is_file() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let got: Vec<String> = serde_json::from_slice(&std::fs::read(&got).expect("the started program wrote nothing")).unwrap();
        assert_eq!(got.into_iter().map(OsString::from).collect::<Vec<_>>(), sent);
    }

    /// The program [`the_app_is_started_with_its_arguments`] starts; nothing in any other run.
    #[cfg(windows)]
    #[test]
    fn the_app_that_is_started() {
        let Some(dir) = std::env::var_os(STARTED_DIR) else { return };
        let got: Vec<String> = std::env::args().skip(1).collect();
        // Whole or not there at all; a folder already gone isn't made again.
        let part = Path::new(&dir).join("part");
        if std::fs::write(&part, serde_json::to_vec(&got).unwrap()).is_ok() {
            std::fs::rename(&part, Path::new(&dir).join("got.json")).unwrap();
        }
    }

    /// The length counted is the one Windows gets, and the longest list let through still starts.
    #[cfg(windows)]
    #[test]
    fn the_command_line_length_counts_quotes_and_backslashes() {
        let units = |a: &str| command_line_units(&[OsString::from(a)]);
        assert_eq!(units("abc"), 4); // ` abc`
        assert_eq!(units(""), 3); // ` ""`
        assert_eq!(units("a b"), 6); // ` "a b"`
        assert_eq!(units(r"a b\"), 8); // ` "a b\\"`
        assert_eq!(units(r"a\b"), 4); // ` a\b`
        assert_eq!(units(r#"a\"b"#), 7); // ` a\\\"b`
        let longest = OsString::from("x".repeat(MAX_RESTART_UNITS - 1));
        assert_eq!(check_restart_args(&crate::suite::LOCALWRITER, std::slice::from_ref(&longest)), Ok(()));
        // As long as this command line is, `whoami` is started (it then refuses its argument).
        assert_eq!(start_again(&system_program("whoami.exe"), &[longest]), Ok(()));
    }

    /// Arguments that aren't the helper's leave the launcher to start as usual.
    #[cfg(windows)]
    #[test]
    fn only_the_helper_flag_starts_the_update_helper() {
        assert_eq!(finish(&crate::suite::LAUNCHER, &[]), None);
        assert_eq!(finish(&crate::suite::LAUNCHER, &[OsString::from("--hidden")]), None);
        assert!(finish(&crate::suite::LAUNCHER, &[OsString::from(FINISH_FLAG)]).is_some_and(|done| done.is_err()));
    }

    /// The portable update waits for the old launcher to exit, then replaces its files with the
    /// zip's folder, keeps the settings beside it, and removes the download and the staging folder.
    #[cfg(windows)]
    #[test]
    fn a_portable_update_replaces_the_launcher_after_it_exits() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("ArtCraft Launcher");
        std::fs::create_dir_all(folder.join("ArtCraftLauncherData")).unwrap();
        std::fs::write(folder.join("artcraft-launcher.exe"), "0.1.0").unwrap();
        std::fs::write(folder.join("portable.txt"), "").unwrap();
        std::fs::write(folder.join("ArtCraftLauncherData").join("settings.json"), "{}").unwrap();
        let zip = dir.path().join("artcraft-launcher-0.2.0-windows-x64-portable.zip");
        let mut writer = zip::ZipWriter::new(std::fs::File::create(&zip).unwrap());
        let signed_exe = std::fs::read(system_program("cmd.exe")).unwrap();
        for (name, body) in [
            ("artcraft-launcher-0.2.0-windows-x64-portable/artcraft-launcher.exe", signed_exe.as_slice()),
            ("artcraft-launcher-0.2.0-windows-x64-portable/portable.txt", b"".as_slice()),
        ] {
            writer.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            writer.write_all(body).unwrap();
        }
        writer.finish().unwrap();
        let tmp = dir.path().join("cache").join("launcher-update");
        let step = Finish::Portable { zip: zip.clone(), tmp: tmp.clone() };

        let mut old = std::process::Command::new("ping").args(["-n", "3", "127.0.0.1"]).stdout(std::process::Stdio::null()).spawn().unwrap();
        let exe = folder.join("artcraft-launcher.exe");
        let helper = {
            let (exe, step, pid) = (exe.clone(), step.clone(), old.id());
            std::thread::spawn(move || {
                run_step(&crate::suite::LAUNCHER, &system_program("cmd.exe"), pid, &exe, &step, &sha_of(&step), std::time::Duration::from_secs(30))
            })
        };
        std::thread::sleep(std::time::Duration::from_millis(500));
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "0.1.0", "replaced while the old launcher was still running");
        old.wait().unwrap();
        helper.join().unwrap().unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), signed_exe);
        assert_eq!(std::fs::read_to_string(folder.join("ArtCraftLauncherData").join("settings.json")).unwrap(), "{}");
        assert!(!folder.join("artcraft-launcher-0.2.0-windows-x64-portable").exists(), "the zip's folder must not be nested in the launcher's");
        assert!(!zip.exists() && !tmp.exists(), "the download and the staging folder are removed");
    }

    /// Stands in for the old launcher: `sort.exe` keeps running until the test closes its stdin
    /// pipe, so the helper's wait cannot succeed early.
    #[cfg(windows)]
    struct BlockedLauncher {
        child: Option<std::process::Child>,
    }

    #[cfg(windows)]
    impl BlockedLauncher {
        fn start() -> Self {
            let child = std::process::Command::new(system_program("sort.exe"))
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
            Self { child: Some(child) }
        }

        fn id(&self) -> u32 {
            self.child.as_ref().unwrap().id()
        }

        /// Fails unless the stand-in is still running. `try_wait` keeps the handle owned, so
        /// `finish` and `Drop` can still reap it.
        fn assert_running(&mut self, when: &str) {
            let child = self.child.as_mut().unwrap();
            assert!(child.try_wait().unwrap().is_none(), "the stand-in launcher had already exited {when}");
        }

        /// Closes the pipe so `sort.exe` exits, and reaps it. If reaping fails the child stays
        /// owned by `self`, so `Drop` can still kill and reap it.
        fn finish(&mut self) -> std::io::Result<std::process::ExitStatus> {
            let child = self.child.as_mut().unwrap();
            drop(child.stdin.take());
            child.wait()
        }
    }

    #[cfg(windows)]
    impl Drop for BlockedLauncher {
        fn drop(&mut self) {
            if let Some(mut child) = self.child.take() {
                // Closing the pipe normally lets sort exit; killing is the fallback after a failed
                // assertion, and the wait reaps it either way.
                drop(child.stdin.take());
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    /// A launcher without `portable.txt` is a standalone installation, and the helper still
    /// replaces its own executable after it exits. The test holds a stand-in launcher alive
    /// through a pipe and observes both sides of the helper's wait: the first assertion runs only
    /// after the helper announces it is about to wait. A wait that returns while the stand-in is alive
    /// fails the test before any extraction can replace the executable.
    ///
    /// The "still blocked" check is a bounded observation, not proof: a helper descheduled for the
    /// whole window could hide a missing wait until the release below. A premature timeout longer
    /// than this observation window is also outside this test's coverage.
    #[cfg(windows)]
    #[test]
    fn a_standalone_update_replaces_the_launcher_after_it_exits() {
        use std::io::Write;
        use std::sync::mpsc::RecvTimeoutError;
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("ArtCraft Launcher");
        std::fs::create_dir_all(folder.join("ArtCraftLauncherData")).unwrap();
        let exe = folder.join("artcraft-launcher.exe");
        std::fs::write(&exe, "0.1.0").unwrap();
        std::fs::write(folder.join("ArtCraftLauncherData").join("settings.json"), "{}").unwrap();
        let zip = dir.path().join("artcraft-launcher-0.2.0-windows-x64-portable.zip");
        let mut writer = zip::ZipWriter::new(std::fs::File::create(&zip).unwrap());
        let signed_exe = std::fs::read(system_program("cmd.exe")).unwrap();
        for (name, body) in [
            ("artcraft-launcher-0.2.0-windows-x64-portable/artcraft-launcher.exe", signed_exe.as_slice()),
            ("artcraft-launcher-0.2.0-windows-x64-portable/portable.txt", b"".as_slice()),
        ] {
            writer.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            writer.write_all(body).unwrap();
        }
        writer.finish().unwrap();
        let tmp = dir.path().join("cache").join(PORTABLE_STAGING);
        let step = Finish::Portable { zip: zip.clone(), tmp: tmp.clone() };

        // Timeouts only bound the test; each failure names the observation that never arrived.
        let entered_timeout = std::time::Duration::from_secs(10);
        let blocked_window = std::time::Duration::from_secs(2);
        let returned_timeout = std::time::Duration::from_secs(30);

        std::thread::scope(|scope| {
            let mut old = BlockedLauncher::start();
            let pid = old.id();
            let watch = wait_watch::watch(pid);
            let helper_exe = exe.clone();
            let step = step.clone();
            let helper = scope.spawn(move || {
                run_step(
                    &crate::suite::LAUNCHER,
                    &system_program("cmd.exe"),
                    pid,
                    &helper_exe,
                    &step,
                    &sha_of(&step),
                    std::time::Duration::from_secs(30),
                )
            });
            match watch.entered.recv_timeout(entered_timeout) {
                Ok(()) => {}
                Err(RecvTimeoutError::Timeout) => {
                    panic!("the helper didn't reach its wait within {entered_timeout:?} (helper already finished: {})", helper.is_finished())
                }
                Err(RecvTimeoutError::Disconnected) => panic!("the entered channel disconnected before the helper reached its wait"),
            }
            old.assert_running("before the first replacement check");
            assert_eq!(std::fs::read_to_string(&exe).unwrap(), "0.1.0", "replaced while the old launcher was still running");

            // A correct wait can't return while the stand-in holds the pipe.
            match watch.returned.recv_timeout(blocked_window) {
                Err(RecvTimeoutError::Timeout) => {}
                Ok(waited) => panic!("run_step left its wait while the old launcher was still running (waited: {waited})"),
                Err(RecvTimeoutError::Disconnected) => panic!("the returned channel disconnected while the old launcher was still running"),
            }
            old.assert_running("after the wait was expected to stay blocked");
            assert_eq!(std::fs::read_to_string(&exe).unwrap(), "0.1.0", "replaced while the old launcher was still running");

            old.finish().expect("the stand-in launcher couldn't be reaped");
            match watch.returned.recv_timeout(returned_timeout) {
                Ok(waited) => assert!(waited, "the wait reported that the launcher was still running although it had exited"),
                Err(RecvTimeoutError::Timeout) => panic!(
                    "the helper didn't leave its wait within {returned_timeout:?} after the launcher exited (helper already finished: {})",
                    helper.is_finished()
                ),
                Err(RecvTimeoutError::Disconnected) => panic!("the returned channel disconnected before reporting the wait's result"),
            }
            helper.join().unwrap().unwrap();
        });
        assert_eq!(std::fs::read(&exe).unwrap(), signed_exe);
        assert_eq!(std::fs::read_to_string(folder.join("ArtCraftLauncherData").join("settings.json")).unwrap(), "{}");
        // The update's zip carries `portable.txt`, so the replaced copy is detected as portable
        // and keeps its data in the folder beside the executable.
        assert_eq!(detect(&crate::suite::LAUNCHER, &exe), Some(Install::Portable(exe.clone())));
        assert_eq!(Paths::for_exe(&crate::suite::LAUNCHER, &exe).unwrap().data, folder.join("ArtCraftLauncherData").join("data"));
        assert!(!folder.join("artcraft-launcher-0.2.0-windows-x64-portable").exists(), "the zip's folder must not be nested in the launcher's");
        assert!(!zip.exists() && !tmp.exists(), "the download and the staging folder are removed");
    }

    /// The helper finishes only the launcher's own update: its own installation, with the
    /// download from its own cache. A signed launcher must not run or start anything else.
    #[cfg(windows)]
    #[test]
    fn the_update_helper_refuses_anything_but_the_launchers_own_update() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("ArtCraft Launcher");
        std::fs::create_dir_all(&folder).unwrap();
        let exe = folder.join("artcraft-launcher.exe");
        std::fs::write(&exe, "0.1.0").unwrap();
        std::fs::write(folder.join("portable.txt"), "").unwrap();
        let paths = Paths::under(dir.path());
        let cache = paths.cache.clone();
        std::fs::create_dir_all(paths.downloads()).unwrap();
        std::fs::create_dir_all(cache.join(HELPER_DIR)).unwrap();
        let me = cache.join(HELPER_DIR).join("artcraft-launcher.exe");
        std::fs::write(&me, "helper").unwrap();
        let zip = paths.downloads().join("artcraft-launcher-0.2.0-windows-x64-portable.zip");
        std::fs::write(&zip, "zip").unwrap();
        let elsewhere = dir.path().join("elsewhere.zip");
        std::fs::write(&elsewhere, "zip").unwrap();
        let other = dir.path().join("other.exe");
        std::fs::write(&other, "other").unwrap();
        let other_in_folder = folder.join("other.exe");
        std::fs::write(&other_in_folder, "other").unwrap();
        let other_app = folder.join(format!("{}.exe", crate::suite::PHOTOCRAFT.id));
        std::fs::write(&other_app, "another Craft app").unwrap();
        let staging = cache.join(PORTABLE_STAGING);
        let portable = |zip: &Path, tmp: &Path| Finish::Portable { zip: zip.to_path_buf(), tmp: tmp.to_path_buf() };

        assert_eq!(check_helper(&crate::suite::LAUNCHER, &me, &paths, &exe, &portable(&zip, &staging)), Ok(()));
        // A helper that isn't in the installation's cache.
        assert!(check_helper(&crate::suite::LAUNCHER, &other, &paths, &exe, &portable(&zip, &staging)).is_err());
        // Not the launcher's installation.
        assert!(check_helper(&crate::suite::LAUNCHER, &me, &paths, &other, &portable(&zip, &staging)).is_err());
        // A portable marker doesn't make a foreign executable the launcher.
        assert!(check_helper(&crate::suite::LAUNCHER, &me, &paths, &other_in_folder, &portable(&zip, &staging)).is_err());
        // Another Craft App's executable is not the launcher, even in the same folder.
        assert!(check_helper(&crate::suite::LAUNCHER, &me, &paths, &other_app, &portable(&zip, &staging)).is_err());
        // A download from outside the cache.
        assert!(check_helper(&crate::suite::LAUNCHER, &me, &paths, &exe, &portable(&elsewhere, &staging)).is_err());
        // Unpacking anywhere but the cache's staging folder.
        assert!(check_helper(&crate::suite::LAUNCHER, &me, &paths, &exe, &portable(&zip, &dir.path().join(PORTABLE_STAGING))).is_err());
        assert!(check_helper(&crate::suite::LAUNCHER, &me, &paths, &exe, &portable(&zip, &paths.downloads())).is_err());
        // An MSI for a portable installation.
        assert!(check_helper(&crate::suite::LAUNCHER, &me, &paths, &exe, &Finish::Msi(zip.clone())).is_err());
        // Without portable.txt it is a standalone executable, which updates from the same zip.
        std::fs::remove_file(folder.join("portable.txt")).unwrap();
        assert_eq!(check_helper(&crate::suite::LAUNCHER, &me, &paths, &exe, &portable(&zip, &staging)), Ok(()));
        // A foreign executable is not a standalone launcher either.
        assert!(check_helper(&crate::suite::LAUNCHER, &me, &paths, &other_in_folder, &portable(&zip, &staging)).is_err());
        // An MSI is for an MSI installation only.
        assert!(check_helper(&crate::suite::LAUNCHER, &me, &paths, &exe, &Finish::Msi(zip.clone())).is_err());
    }

    /// The helper finds a portable launcher's folders beside it, as that launcher does.
    #[test]
    fn the_helper_uses_the_portable_launchers_own_folders() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("artcraft-launcher.exe");
        std::fs::write(dir.path().join("portable.txt"), "").unwrap();
        let paths = Paths::for_exe(&crate::suite::LAUNCHER, &exe).unwrap();
        assert_eq!(paths.cache, dir.path().join("ArtCraftLauncherData").join("cache"));
        assert_eq!(paths.data, dir.path().join("ArtCraftLauncherData").join("data"));
    }

    /// The launcher quits for an update only when the helper finds the cache the update was
    /// downloaded into. One that keeps its files in the temporary folder, because its own folders
    /// couldn't be found, refuses before it quits: the helper would look in the per-user folders.
    #[cfg(windows)]
    #[test]
    fn a_launcher_whose_helper_looks_in_other_folders_does_not_quit_for_an_update() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("ArtCraft Launcher");
        std::fs::create_dir_all(&folder).unwrap();
        let exe = folder.join("artcraft-launcher.exe");
        std::fs::write(&exe, "0.1.0").unwrap();
        let own = Paths::under(&folder.join("ArtCraftLauncherData"));
        let temporary = Paths::under(&dir.path().join("Temp").join("artcraft-launcher"));
        for paths in [&own, &temporary] {
            std::fs::create_dir_all(paths.downloads()).unwrap();
        }
        // Installed with the MSI: the helper calls `Paths::new` again.
        assert!(same_cache_as_helper(&crate::suite::LAUNCHER, &temporary, &exe).is_err_and(|e| e.contains("can't update itself")));
        std::fs::write(folder.join("portable.txt"), "").unwrap();
        assert_eq!(same_cache_as_helper(&crate::suite::LAUNCHER, &own, &exe), Ok(()));
        assert!(same_cache_as_helper(&crate::suite::LAUNCHER, &temporary, &exe).is_err());
    }

    /// An update whose swap couldn't be scheduled stays on offer, and a scheduled one is not
    /// offered again unless the helper, running alongside, records that it failed.
    #[test]
    fn only_a_scheduled_update_is_recorded_as_installed() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());
        std::fs::create_dir_all(&paths.data).unwrap();
        let release = Release { tag: "v0.2.0".into(), ..Release::default() };
        mark_installed(&paths, &release);
        assert!(unmark_unless_scheduled(&paths, Err("couldn't schedule the update".into())).is_err());
        assert!(!just_updated_to(&paths, &release));
        mark_installed(&paths, &release);
        assert!(unmark_unless_scheduled(&paths, Ok(())).is_ok());
        assert!(just_updated_to(&paths, &release));
        // The helper refuses before this process has finished scheduling it.
        mark_installed(&paths, &release);
        record_failure(&paths, "the update helper only finishes ArtCraft Launcher's own update");
        assert!(unmark_unless_scheduled(&paths, Ok(())).is_ok());
        assert!(!just_updated_to(&paths, &release), "a failure the helper recorded must stay recorded");
    }

    /// A failed update is offered again and its error is logged at the next start, once.
    #[test]
    fn a_failed_update_is_offered_again_and_reported_once() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());
        let release = Release { tag: "v0.2.0".into(), ..Release::default() };
        std::fs::create_dir_all(&paths.data).unwrap();
        crate::paths::write_atomic(&marker(&paths), format!("v0.2.0\n{}\n", crate::now()).as_bytes()).unwrap();
        assert!(just_updated_to(&paths, &release));
        record_failure(&paths, "the Windows Installer stopped with error 1603");
        assert!(!just_updated_to(&paths, &release));
        assert_eq!(take_failure(&paths).as_deref(), Some("the Windows Installer stopped with error 1603"));
        assert_eq!(take_failure(&paths), None);
    }

    /// A launcher that doesn't quit keeps its files, and the download is still removed.
    #[cfg(windows)]
    #[test]
    fn a_launcher_that_keeps_running_is_not_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("artcraft-launcher.exe");
        std::fs::write(&exe, "0.1.0").unwrap();
        let msi = dir.path().join("artcraft-launcher-0.2.0-windows-x64.msi");
        std::fs::write(&msi, "not a package").unwrap();
        let running = std::process::id();
        let started = std::time::Instant::now();
        // The test process itself never exits within the wait, so the package is never run.
        let error = run_step(
            &crate::suite::LAUNCHER,
            &system_program("cmd.exe"),
            running,
            &exe,
            &Finish::Msi(msi.clone()),
            &sha_of(&Finish::Msi(msi.clone())),
            std::time::Duration::from_millis(300),
        )
        .unwrap_err();
        assert!(error.contains("still running"), "{error}");
        assert!(started.elapsed() < std::time::Duration::from_secs(30));
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "0.1.0");
        assert!(!msi.exists());
    }

    #[cfg(windows)]
    fn system_program(name: &str) -> PathBuf {
        PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32").join(name)
    }

    /// The process id of a process that has already exited.
    #[cfg(windows)]
    fn exited_pid() -> u32 {
        let mut gone = std::process::Command::new("cmd").args(["/C", "exit"]).spawn().unwrap();
        gone.wait().unwrap();
        gone.id()
    }

    /// A catalog-signed program matches itself; an unsigned one never does, on either side — but
    /// two unsigned files are this suite's own channel, which the release's checksum vouches for.
    #[cfg(windows)]
    #[test]
    fn a_file_must_be_signed_by_the_launchers_own_publisher() {
        let cmd = system_program("cmd.exe");
        // `cargo test` binaries are unsigned.
        let unsigned = std::env::current_exe().unwrap();
        assert_eq!(signed_like(&crate::suite::LAUNCHER, &cmd, &cmd), Ok(()));
        assert!(signed_like(&crate::suite::LAUNCHER, &cmd, &unsigned).is_err_and(|e| e.contains("isn't signed")));
        assert!(signed_like(&crate::suite::LAUNCHER, &unsigned, &cmd).is_err_and(|e| e.contains("is signed, but this copy")));
        assert_eq!(signed_like(&crate::suite::LAUNCHER, &unsigned, &unsigned), Ok(()), "an unsigned channel updates itself");
    }

    /// An unsigned copy (a package built without the signing secrets, like a `cargo test` binary)
    /// refuses a signed file: it would be another channel's. Its own, unsigned downloads pass the
    /// check, since the release's SHA-256 already vouched for them.
    #[cfg(windows)]
    #[test]
    fn an_unsigned_copy_refuses_a_signed_install() {
        let dir = tempfile::tempdir().unwrap();
        let msi = dir.path().join("artcraft-launcher-0.2.0-windows-x64.msi");
        std::fs::write(&msi, "not a package").unwrap();
        for install in [Install::Msi(system_program("msiexec.exe")), Install::Portable(system_program("msiexec.exe"))] {
            let error = windows_precheck(&crate::suite::LAUNCHER, &install, &Paths::under(dir.path()), &msi).unwrap_err();
            assert!(error.contains("is signed, but this copy"), "{error}");
        }
    }

    /// An MSI that isn't signed by the launcher's publisher is never handed to the Windows Installer.
    #[cfg(windows)]
    #[test]
    fn an_unsigned_msi_is_never_run() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("artcraft-launcher.exe");
        std::fs::write(&exe, "0.1.0").unwrap();
        let msi = dir.path().join("artcraft-launcher-0.2.0-windows-x64.msi");
        std::fs::write(&msi, "not a package").unwrap();
        let error = run_step(
            &crate::suite::LAUNCHER,
            &system_program("cmd.exe"),
            exited_pid(),
            &exe,
            &Finish::Msi(msi.clone()),
            &sha_of(&Finish::Msi(msi.clone())),
            std::time::Duration::from_secs(5),
        )
        .unwrap_err();
        assert!(error.contains("isn't signed"), "{error}");
        assert!(!msi.exists());
    }

    /// A program in the portable zip that isn't signed by the launcher's publisher stops the
    /// update before any file is replaced.
    #[cfg(windows)]
    #[test]
    fn an_unsigned_program_in_the_portable_zip_is_not_installed() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("ArtCraft Launcher");
        std::fs::create_dir_all(&folder).unwrap();
        let exe = folder.join("artcraft-launcher.exe");
        std::fs::write(&exe, "0.1.0").unwrap();
        let zip = dir.path().join("artcraft-launcher-0.2.0-windows-x64-portable.zip");
        let mut writer = zip::ZipWriter::new(std::fs::File::create(&zip).unwrap());
        writer.start_file("artcraft-launcher-0.2.0-windows-x64-portable/README.md", zip::write::SimpleFileOptions::default()).unwrap();
        writer.write_all(b"# ArtCraft Launcher").unwrap();
        writer.start_file("artcraft-launcher-0.2.0-windows-x64-portable/artcraft-launcher.exe", zip::write::SimpleFileOptions::default()).unwrap();
        writer.write_all(&std::fs::read(system_program("cmd.exe")).unwrap()).unwrap();
        // An unsigned program under a harmless name.
        writer.start_file("artcraft-launcher-0.2.0-windows-x64-portable/notes.txt", zip::write::SimpleFileOptions::default()).unwrap();
        writer.write_all(&std::fs::read(std::env::current_exe().unwrap()).unwrap()).unwrap();
        writer.finish().unwrap();
        let tmp = dir.path().join("cache").join(PORTABLE_STAGING);
        let step = Finish::Portable { zip: zip.clone(), tmp: tmp.clone() };
        let error = run_step(
            &crate::suite::LAUNCHER,
            &system_program("cmd.exe"),
            exited_pid(),
            &exe,
            &step,
            &sha_of(&step),
            std::time::Duration::from_secs(5),
        )
        .unwrap_err();
        assert!(error.contains("isn't signed"), "{error}");
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "0.1.0");
        assert!(!folder.join("README.md").exists() && !folder.join("notes.txt").exists(), "nothing is copied");
        assert!(!zip.exists() && !tmp.exists());
    }

    /// A missing or malformed executable must be rejected before any installed file is changed.
    #[cfg(windows)]
    #[test]
    fn a_portable_update_requires_a_signed_launcher_even_without_an_mz_header() {
        use std::io::Write;
        for launcher in [None, Some(b"not a Windows program".as_slice()), Some(b"".as_slice())] {
            let dir = tempfile::tempdir().unwrap();
            let folder = dir.path().join("ArtCraft Launcher");
            std::fs::create_dir_all(folder.join("ArtCraftLauncherData")).unwrap();
            let exe = folder.join("artcraft-launcher.exe");
            std::fs::write(&exe, "old launcher").unwrap();
            let settings = folder.join("ArtCraftLauncherData/settings.json");
            std::fs::write(&settings, "settings").unwrap();
            let zip = dir.path().join("update.zip");
            let mut writer = zip::ZipWriter::new(std::fs::File::create(&zip).unwrap());
            writer.start_file("launcher/README.md", zip::write::SimpleFileOptions::default()).unwrap();
            writer.write_all(b"new readme").unwrap();
            if let Some(body) = launcher {
                writer.start_file("launcher/artcraft-launcher.exe", zip::write::SimpleFileOptions::default()).unwrap();
                writer.write_all(body).unwrap();
            }
            writer.finish().unwrap();
            let tmp = dir.path().join(PORTABLE_STAGING);
            let step = Finish::Portable { zip: zip.clone(), tmp: tmp.clone() };
            let error = run_step(
                &crate::suite::LAUNCHER,
                &system_program("cmd.exe"),
                exited_pid(),
                &exe,
                &step,
                &sha_of(&step),
                std::time::Duration::from_secs(5),
            )
            .unwrap_err();
            assert!(error.contains(if launcher.is_some() { "isn't signed" } else { "doesn't contain" }), "{error}");
            assert_eq!(std::fs::read(&exe).unwrap(), b"old launcher");
            assert_eq!(std::fs::read(&settings).unwrap(), b"settings");
            assert!(!folder.join("README.md").exists());
            assert!(!zip.exists() && !tmp.exists());
        }
    }

    /// A copy that fails part way through puts the previous files back and removes the new ones,
    /// so the launcher that starts again is the old one, whole.
    #[cfg(windows)]
    #[test]
    fn a_portable_update_that_fails_part_way_puts_the_old_files_back() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("ArtCraft Launcher");
        // A folder where the zip has a file: copying it there fails after the exe was replaced.
        std::fs::create_dir_all(folder.join("NOTICE")).unwrap();
        let exe = folder.join("artcraft-launcher.exe");
        std::fs::write(&exe, "0.1.0").unwrap();
        let zip = dir.path().join("artcraft-launcher-0.2.0-windows-x64-portable.zip");
        let mut writer = zip::ZipWriter::new(std::fs::File::create(&zip).unwrap());
        let signed_exe = std::fs::read(system_program("cmd.exe")).unwrap();
        for (name, body) in [
            ("artcraft-launcher-0.2.0-windows-x64-portable/artcraft-launcher.exe", signed_exe.as_slice()),
            ("artcraft-launcher-0.2.0-windows-x64-portable/README.md", b"# ArtCraft Launcher".as_slice()),
            ("artcraft-launcher-0.2.0-windows-x64-portable/NOTICE", b"notice".as_slice()),
        ] {
            writer.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            writer.write_all(body).unwrap();
        }
        writer.finish().unwrap();
        let tmp = dir.path().join("cache").join(PORTABLE_STAGING);
        let step = Finish::Portable { zip: zip.clone(), tmp: tmp.clone() };
        let error = run_step(
            &crate::suite::LAUNCHER,
            &system_program("cmd.exe"),
            exited_pid(),
            &exe,
            &step,
            &sha_of(&step),
            std::time::Duration::from_secs(5),
        )
        .unwrap_err();
        assert!(error.contains("NOTICE"), "{error}");
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "0.1.0", "the previous exe is put back");
        assert!(!folder.join("README.md").exists(), "a file the update added is removed");
        assert!(!zip.exists() && !tmp.exists());
    }

    #[test]
    fn a_corrupt_self_update_timestamp_does_not_overflow() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());
        let release = Release { tag: "v0.2.0".into(), ..Release::default() };
        crate::paths::write_atomic(&marker(&paths), format!("v0.2.0\n{}\n", i64::MIN).as_bytes()).unwrap();
        assert!(!just_updated_to(&paths, &release));
    }

    #[test]
    fn a_future_self_update_timestamp_does_not_suppress_updates() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());
        let release = Release { tag: "v0.2.0".into(), ..Release::default() };
        for at in [crate::now() + JUST_UPDATED_FOR, i64::MAX] {
            crate::paths::write_atomic(&marker(&paths), format!("v0.2.0\n{at}\n").as_bytes()).unwrap();
            assert!(!just_updated_to(&paths, &release), "future timestamp {at}");
        }
    }

    #[test]
    fn a_version_just_installed_is_not_offered_again() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());
        let r = Release { tag: "v0.2.0".into(), ..Release::default() };
        assert!(!just_updated_to(&paths, &r));
        crate::paths::write_atomic(&marker(&paths), format!("v0.2.0\n{}\n", crate::now()).as_bytes()).unwrap();
        assert!(just_updated_to(&paths, &r));
        assert!(!just_updated_to(&paths, &Release { tag: "v0.3.0".into(), ..Release::default() }));
        // A day later the guard lapses.
        crate::paths::write_atomic(&marker(&paths), format!("v0.2.0\n{}\n", crate::now() - JUST_UPDATED_FOR - 1).as_bytes()).unwrap();
        assert!(!just_updated_to(&paths, &r));
    }

    /// The restart helper doesn't pass a pretend version on to the new launcher.
    #[cfg(unix)]
    #[test]
    fn the_restarted_launcher_does_not_inherit_a_pretend_version() {
        let cmd = helper_command(
            &crate::suite::LAUNCHER,
            1,
            CLOSE_WAIT,
            Path::new("/tmp/pending"),
            Path::new("/tmp/window.lock"),
            Path::new("/tmp/self-update.log"),
            &[std::ffi::OsStr::new("/usr/bin/true")],
        );
        assert!(cmd.get_envs().any(|(k, v)| k == PRETEND_VAR && v.is_none()), "the helper must remove {PRETEND_VAR}");
    }

    #[test]
    fn a_portable_copy_under_a_former_name_takes_the_renamed_program() {
        let names = |app: &App, running: &str| {
            portable_program_names(app, running.as_ref()).into_iter().map(|n| n.into_string().unwrap()).collect::<Vec<_>>()
        };
        assert_eq!(names(&crate::suite::LOCALWRITER, "localoffice.exe"), ["localoffice.exe", "localwriter.exe", "wordcraft.exe"]);
        assert_eq!(names(&crate::suite::LOCALWRITER, "LocalWriter.exe"), ["LocalWriter.exe", "localoffice.exe", "wordcraft.exe"]);
        // Local Player's program keeps its old name, which stays first.
        assert_eq!(names(&crate::suite::LOCALPLAYER, "local-player-rs.exe"), ["local-player-rs.exe", "local-player.exe"]);
    }

    #[test]
    fn restarted_apps_do_not_inherit_their_pretend_versions() {
        for app in crate::suite::SUITE.iter().chain(std::iter::once(&crate::suite::LAUNCHER)) {
            let mut cmd = std::process::Command::new("unused");
            clear_pretend_version(&mut cmd, app);
            for key in [PRETEND_VAR.to_string(), pretend_var(app)] {
                assert!(cmd.get_envs().any(|(k, v)| k == key.as_str() && v.is_none()), "{} retained {key}", app.id);
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn flatpak_restart_unsets_persistent_pretend_version_overrides() {
        for app in &crate::suite::SUITE {
            let cmd = flatpak_restart_command(app, "exec \"$@\"", "123", Path::new("/tmp/pending"), Path::new("/tmp/window.lock"), &[]);
            let args: Vec<_> = cmd.get_args().map(|v| v.to_string_lossy().into_owned()).collect();
            let expected = [
                "flatpak".to_string(),
                "run".to_string(),
                format!("--unset-env={PRETEND_VAR}"),
                format!("--unset-env={}", pretend_var(app)),
                app.bundle_id(),
            ];
            assert!(args.windows(expected.len()).any(|w| w == expected), "{}: {args:?}", app.id);
        }
    }

    /// The helper waits for the old launcher to exit before it starts the new one.
    #[cfg(unix)]
    #[test]
    fn the_restart_waits_for_the_old_process_to_exit() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("started");
        let paths = Paths::under(dir.path());
        write_pending(&paths, crate::now() + 600).unwrap();
        let mut old = std::process::Command::new("sleep").arg("1").spawn().unwrap();
        relaunch_after_exit(
            &crate::suite::LAUNCHER,
            old.id(),
            &paths,
            &[std::ffi::OsStr::new("touch"), marker.as_os_str()],
            &process::spawn_detached,
        )
        .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(400));
        assert!(!marker.exists(), "started while the old launcher was still running");
        old.wait().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !marker.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(marker.exists(), "never started after the old launcher exited");
    }

    /// A copy still open when the wait runs out is left alone: nothing is started beside it.
    #[cfg(unix)]
    #[test]
    fn the_restart_starts_nothing_beside_a_copy_that_stays_open() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("started");
        let paths = Paths::under(dir.path());
        write_pending(&paths, crate::now() + 600).unwrap();
        let mut old = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let wait = std::time::Duration::from_millis(300);
        let mut helper = helper_command(
            &crate::suite::LAUNCHER,
            old.id(),
            wait,
            &pending_file(&paths),
            &window_lock_file(&paths),
            &helper_log_file(&paths),
            &[std::ffi::OsStr::new("touch"), marker.as_os_str()],
        )
        .spawn()
        .unwrap();
        let status = helper.wait().unwrap();
        old.kill().unwrap();
        old.wait().unwrap();
        assert!(!status.success(), "the helper should say it gave up");
        assert!(!marker.exists(), "started a second copy beside the one still open");
    }

    /// The update called off while the helper waits (the pending file removed): nothing starts.
    #[cfg(unix)]
    #[test]
    fn a_called_off_restart_starts_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("started");
        let paths = Paths::under(dir.path());
        write_pending(&paths, crate::now() + 600).unwrap();
        let mut old = std::process::Command::new("sleep").arg("1").spawn().unwrap();
        let mut helper = helper_command(
            &crate::suite::LAUNCHER,
            old.id(),
            CLOSE_WAIT,
            &pending_file(&paths),
            &window_lock_file(&paths),
            &helper_log_file(&paths),
            &[std::ffi::OsStr::new("touch"), marker.as_os_str()],
        )
        .spawn()
        .unwrap();
        cancel_pending(&paths);
        old.wait().unwrap();
        assert!(!helper.wait().unwrap().success(), "the helper should stop");
        assert!(!marker.exists(), "started although the update was called off");
    }

    /// What the Unix helper does once the old copy is gone, with `window` holding the window lock
    /// or not, and a background process of the same program (an agent, an MCP server) running.
    /// Returns whether it started the app.
    #[cfg(unix)]
    fn restart_with(window: bool) -> bool {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());
        write_pending(&paths, crate::now() + 600).unwrap();
        // The same program, alive without a window (as `localagenda --agent` or `<app> mcp`).
        let program = dir.path().join("my app (1).bin");
        std::fs::copy("/bin/sleep", &program).unwrap();
        let mut agent = std::process::Command::new(&program).arg("30").spawn().unwrap();
        let lock = window.then(|| hold_window_lock(&paths).expect("the window lock"));
        let mut gone = std::process::Command::new("true").spawn().unwrap();
        gone.wait().unwrap();
        let marker = dir.path().join("started");
        let status = helper_command(
            &crate::suite::LAUNCHER,
            gone.id(),
            CLOSE_WAIT,
            &pending_file(&paths),
            &window_lock_file(&paths),
            &helper_log_file(&paths),
            &[std::ffi::OsStr::new("touch"), marker.as_os_str()],
        )
        .status()
        .unwrap();
        drop(lock);
        agent.kill().unwrap();
        agent.wait().unwrap();
        assert!(status.success(), "{status}");
        assert!(!pending_file(&paths).exists(), "the helper leaves no pending update behind");
        marker.exists()
    }

    /// A background process of the same program doesn't keep the app from reopening.
    #[cfg(unix)]
    #[test]
    fn an_agent_of_the_same_program_does_not_stop_the_restart() {
        if crate::process::capture("sh", &["-c", "command -v flock"], std::time::Duration::from_secs(5)).is_none() {
            return;
        }
        assert!(restart_with(false), "the app wasn't reopened");
    }

    /// The Flatpak restart tests the window lock as the Unix helper does.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_flatpak_restart_starts_nothing_beside_an_open_window() {
        if crate::process::capture("sh", &["-c", "command -v flock"], std::time::Duration::from_secs(5)).is_none() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());
        let marker = dir.path().join("started");
        let run = |window: bool| {
            write_pending(&paths, crate::now() + 600).unwrap();
            let held = window.then(|| hold_window_lock(&paths).expect("the lock"));
            let script = format!("p=$1; lock=$2; shift 2; {FLATPAK_AFTER_WAIT}");
            let status = std::process::Command::new("/bin/sh")
                .args(["-c", &script, "sh"])
                .arg(pending_file(&paths))
                .arg(window_lock_file(&paths))
                .arg("touch")
                .arg(&marker)
                .status()
                .unwrap();
            drop(held);
            assert!(status.success(), "{status}");
            marker.exists()
        };
        assert!(!run(true), "started beside an open window");
        assert!(run(false), "not started with no window open");
    }

    /// The user opened a window again while the helper waited: no second copy beside it.
    #[cfg(unix)]
    #[test]
    fn a_window_opened_again_is_not_joined_by_a_second_one() {
        assert!(!restart_with(true), "the helper started a second copy");
    }

    /// The window lock tells a window apart: held, it's seen; released (or never made), it isn't.
    #[test]
    fn the_window_lock_says_whether_a_window_is_open() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());
        assert_eq!(window_open(&paths), Some(false), "no window ever");
        // Two windows of the app (those without a single instance): both hold it.
        let first = hold_window_lock(&paths).expect("the first window's lock");
        assert_eq!(window_open(&paths), Some(true));
        let second = hold_window_lock(&paths).expect("the second window's lock");
        // The first closes: the second still counts, and nothing installs under it.
        drop(first);
        assert_eq!(window_open(&paths), Some(true));
        drop(second);
        assert_eq!(window_open(&paths), Some(false));
    }

    /// A window opened again while the helper waited: the step doesn't run, nothing is touched.
    #[cfg(windows)]
    #[test]
    fn the_helper_does_not_install_under_an_open_window() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());
        let exe = dir.path().join("artcraft-launcher.exe");
        std::fs::write(&exe, "0.1.0").unwrap();
        let msi = dir.path().join("artcraft-launcher-0.2.0-windows-x64.msi");
        std::fs::write(&msi, "not a package").unwrap();
        write_pending(&paths, crate::now() + 600).unwrap();
        let window = hold_window_lock(&paths).expect("the lock");
        let step = Finish::Msi(msi.clone());
        let error = run_step_with(
            &crate::suite::LAUNCHER,
            &system_program("cmd.exe"),
            exited_pid(),
            &exe,
            &step,
            &sha_of(&step),
            std::time::Duration::from_secs(5),
            Some(&paths),
        )
        .unwrap_err();
        drop(window);
        assert!(error.contains("was opened again before the update could be installed; update again from it"), "{error}");
        assert!(!error.contains("couldn't tell"), "{error}");
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "0.1.0");
    }

    /// The app called the update off (or its time ran out) just as it exited: nothing runs.
    #[cfg(windows)]
    #[test]
    fn a_called_off_update_does_not_run_even_after_the_app_exited() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());
        write_pending(&paths, crate::now() - 1).unwrap();
        assert_eq!(wait_while_pending(exited_pid(), std::time::Duration::from_secs(5), Some(&paths)), None, "past its time");
        assert_eq!(wait_while_pending(exited_pid(), std::time::Duration::from_secs(5), None), Some(process::Exit::Exited));
    }

    /// The helper's copy of the app goes at the next start, unless an update still waits.
    #[test]
    fn the_helpers_copy_goes_at_the_next_start() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());
        let helper = paths.cache.join(HELPER_DIR);
        std::fs::create_dir_all(&helper).unwrap();
        std::fs::write(helper.join("localsound.exe"), b"80 MB of program").unwrap();
        write_pending(&paths, crate::now() + 600).unwrap();
        clean_helper(&paths);
        assert!(helper.exists(), "removed while an update waits");
        cancel_pending(&paths);
        clean_helper(&paths);
        assert!(!helper.exists(), "the copy stayed");
        clean_helper(&paths);
    }

    /// The helper's own log: what it did, with no app logger behind it, at most 200 lines.
    #[test]
    fn the_helper_keeps_a_short_log_of_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());
        for n in 0..250 {
            helper_log(&paths, &format!("line {n}"));
        }
        let text = std::fs::read_to_string(paths.logs().join("self-update.log")).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 200);
        assert!(lines[0].ends_with("line 50") && lines[199].ends_with("line 249"), "{:?} … {:?}", lines[0], lines[199]);
    }

    /// A program replaced on disk while it runs: Linux names it `<path> (deleted)`.
    #[test]
    fn a_replaced_program_is_started_from_its_path() {
        let exists = |p: &Path| p == Path::new("/usr/bin/localsound");
        let deleted = Path::new("/usr/bin/localsound (deleted)");
        assert_eq!(live_exe(deleted, true, exists), PathBuf::from("/usr/bin/localsound"));
        // Only on Linux, and only when the program is there again.
        assert_eq!(live_exe(deleted, false, exists), deleted);
        assert_eq!(live_exe(Path::new("/opt/x/app (deleted)"), true, exists), PathBuf::from("/opt/x/app (deleted)"));
        assert_eq!(live_exe(Path::new("/usr/bin/localsound"), true, exists), PathBuf::from("/usr/bin/localsound"));
    }

    /// The package already holds the offered version: nothing to download, only a restart.
    #[test]
    fn an_installed_package_of_the_offered_version_is_not_downloaded_again() {
        let v = |s: &str| crate::version::parse(s);
        assert!(already_installed(v("0.2.6").as_ref(), v("0.2.6").as_ref()));
        assert!(already_installed(v("0.2.7").as_ref(), v("0.2.6").as_ref()));
        assert!(!already_installed(v("0.2.5").as_ref(), v("0.2.6").as_ref()));
        assert!(!already_installed(None, v("0.2.6").as_ref()));
        assert!(!already_installed(v("0.2.6").as_ref(), None));
    }

    /// A refused update stops waiting, and the next start says why.
    #[test]
    fn a_refused_update_no_longer_waits() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());
        write_pending(&paths, crate::now() + 600).unwrap();
        refuse(&paths, "the update helper only finishes X's own update");
        assert_eq!(pending_until(&paths), None, "the update still waits");
        assert_eq!(take_failure(&paths).as_deref(), Some("the update helper only finishes X's own update"));
    }

    /// rpm lists one version a line when it holds several: the last one counts.
    #[test]
    fn rpm_versions_are_read_from_the_last_line() {
        assert_eq!(rpm_version("0.2.5\n0.2.6\n"), crate::version::parse("0.2.6"));
        assert_eq!(rpm_version("0.2.6"), crate::version::parse("0.2.6"));
        assert_eq!(rpm_version("\n"), None);
    }

    /// Who owns the running program, as each package manager says it.
    #[test]
    fn the_owners_of_a_file_are_read_from_each_package_manager() {
        assert_eq!(file_owners(PackageKind::Deb, "localsound: /usr/bin/localsound\n"), ["localsound"]);
        assert_eq!(file_owners(PackageKind::Deb, "localsound:amd64, other: /usr/bin/localsound\n"), ["localsound", "other"]);
        assert_eq!(file_owners(PackageKind::Rpm, "localsound\n"), ["localsound"]);
        assert_eq!(file_owners(PackageKind::ArchPkg, "localsound\n"), ["localsound"]);
        assert!(file_owners(PackageKind::ArchPkg, "").is_empty());
    }

    /// A program that can't be started again leaves a line in the helper's log, not silence.
    #[cfg(unix)]
    #[test]
    fn the_restart_logs_a_program_it_cannot_start() {
        if crate::process::capture("sh", &["-c", "command -v flock"], std::time::Duration::from_secs(5)).is_none() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());
        write_pending(&paths, crate::now() + 600).unwrap();
        let mut gone = std::process::Command::new("true").spawn().unwrap();
        gone.wait().unwrap();
        let missing = dir.path().join("localsound (deleted)");
        let status = helper_command(
            &crate::suite::LAUNCHER,
            gone.id(),
            CLOSE_WAIT,
            &pending_file(&paths),
            &window_lock_file(&paths),
            &helper_log_file(&paths),
            &[missing.as_os_str()],
        )
        .status()
        .unwrap();
        assert!(!status.success());
        let log = std::fs::read_to_string(helper_log_file(&paths)).unwrap_or_default();
        assert!(log.contains("couldn't start") && log.contains("localsound (deleted)"), "{log:?}");
    }

    #[test]
    fn a_pending_update_lasts_until_it_ran_was_called_off_or_its_time_is_up() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());
        assert_eq!(pending_until(&paths), None);
        let until = crate::now() + 600;
        write_pending(&paths, until).unwrap();
        assert_eq!(pending_until(&paths), Some(until));
        cancel_pending(&paths);
        assert_eq!(pending_until(&paths), None);
        write_pending(&paths, crate::now() - 1).unwrap();
        assert_eq!(pending_until(&paths), None, "past its time");
    }

    /// A real disk image: the new `ArtCraft Launcher.app` replaces the old one in place.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_new_bundle_replaces_the_running_one() {
        fn bundle(at: &Path, version: &str) {
            let contents = at.join("ArtCraft Launcher.app/Contents");
            std::fs::create_dir_all(contents.join("MacOS")).unwrap();
            std::fs::write(
                contents.join("Info.plist"),
                format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\"><dict>\
                     <key>CFBundleIdentifier</key><string>ai.storyteller.artcraft-launcher</string>\
                     <key>CFBundleShortVersionString</key><string>{version}</string></dict></plist>"
                ),
            )
            .unwrap();
            std::fs::write(contents.join("MacOS/ArtCraft Launcher"), version).unwrap();
        }
        let dir = tempfile::tempdir().unwrap();
        let apps = dir.path().join("Applications");
        bundle(&apps, "0.1.0");
        let src = dir.path().join("src");
        bundle(&src, "0.2.0");
        let dmg = dir.path().join("artcraft-launcher-0.2.0-macos-universal.dmg");
        let one_at_a_time = install::macos::DISK_IMAGES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let ok = std::process::Command::new("hdiutil")
            .args(["create", "-quiet", "-format", "UDZO", "-volname", "ArtCraft Launcher 0.2.0", "-srcfolder"])
            .arg(&src)
            .arg(&dmg)
            .status()
            .unwrap()
            .success();
        assert!(ok, "hdiutil create failed");
        drop(one_at_a_time);
        let current = apps.join("ArtCraft Launcher.app");
        let existing = Installed { version: None, source: InstallSource::MacApp, location: current.display().to_string(), package: None };
        // An unsigned test bundle: the signature check has its own tests in `install`.
        let expect = install::macos::Expect { team: None, version: None };
        let placed =
            install::macos::install_dmg(&crate::suite::LAUNCHER, &dmg, Some(&existing), None, false, &Paths::under(dir.path()), &expect).unwrap();
        assert_eq!(placed, current);
        assert_eq!(std::fs::read_to_string(current.join("Contents/MacOS/ArtCraft Launcher")).unwrap(), "0.2.0");
        assert_eq!(
            std::fs::read_dir(&apps).unwrap().map(|e| e.unwrap().file_name()).collect::<Vec<_>>(),
            [std::ffi::OsString::from("ArtCraft Launcher.app")]
        );
    }

    /// A directory laid out like Cargo's target tree: `.rustc_info.json` at the root and the
    /// executable below `profile` (with or without a target triple in between).
    fn cargo_build_tree(dir: &Path, root: &str, relative_exe: &str) -> PathBuf {
        let root = dir.join(root);
        let exe = root.join(relative_exe);
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(root.join(".rustc_info.json"), "{}").unwrap();
        std::fs::write(&exe, "ELF").unwrap();
        exe
    }

    /// A directory laid out like a Cargo target tree whose rustc-info cache was disabled: the
    /// target root has `CACHEDIR.TAG`, but no `.rustc_info.json`. `profile` is relative to the
    /// target root, so it may include a target triple.
    fn cargo_build_tree_without_rustc_info(dir: &Path, profile: &str, exe: &str) -> PathBuf {
        let root = dir.join("target");
        let profile = root.join(profile);
        for sub in [".fingerprint", "deps", "build"] {
            std::fs::create_dir_all(profile.join(sub)).unwrap();
        }
        let exe = root.join(exe);
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(root.join(CARGO_CACHE_MARKER), "Signature: 8a477f597d28d172789f06886806bc55\n").unwrap();
        std::fs::write(&exe, "ELF").unwrap();
        exe
    }

    /// `CARGO_TARGET_DIR` moves the build tree; the executable in it is still a development build,
    /// whatever the profile or target triple is called.
    #[test]
    fn a_development_build_under_a_custom_target_dir_is_detected() {
        let dir = tempfile::tempdir().unwrap();
        for exe in [
            "debug/deps/craft_update-e8899812898c870d",
            "release/artcraft-launcher",
            "x86_64-pc-windows-gnu/debug/deps/craft_update-0123456789abcdef",
            "x86_64-pc-windows-gnu/my-profile/deps/artcraft-launcher-0123456789abcdef",
        ] {
            let exe = cargo_build_tree(dir.path(), "builds/egui037-craft-libs", exe);
            assert!(is_development_build(&exe, false), "{}", exe.display());
        }
    }

    /// A Cargo build tree is not recognised by names: an installed copy in a folder literally
    /// called `target` stays an installed copy.
    #[test]
    fn an_installed_copy_in_a_folder_called_target_is_not_a_development_build() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("target").join("ArtCraft Launcher");
        std::fs::create_dir_all(&folder).unwrap();
        let exe = folder.join("artcraft-launcher.exe");
        std::fs::write(&exe, "MZ").unwrap();
        assert!(!is_development_build(&exe, false), "a folder named target is not a build tree");
    }

    /// `CACHEDIR.TAG` has a generic signature, used by every cache directory; without Cargo's
    /// profile layout it does not identify a development build.
    #[test]
    fn a_generic_cache_marker_is_not_a_cargo_target_dir() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        let exe = cache.join("ArtCraft Launcher").join("artcraft-launcher");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(cache.join("CACHEDIR.TAG"), "Signature: 8a477f597d28d172789f06886806bc55\n").unwrap();
        std::fs::write(&exe, "ELF").unwrap();
        assert!(!is_development_build(&exe, false), "a generic cache is not a Cargo build tree");
    }

    /// `CARGO_CACHE_RUSTC_INFO=0` leaves no `.rustc_info.json`; the profile layout plus the
    /// target root's `CACHEDIR.TAG` still identify a development build, whatever the profile or
    /// target triple is called.
    #[test]
    fn a_cargo_build_tree_without_rustc_info_is_detected() {
        let dir = tempfile::tempdir().unwrap();
        for (profile, exe) in [
            ("debug", "debug/deps/craft_update-e8899812898c870d"),
            ("release", "release/artcraft-launcher"),
            ("my-profile", "my-profile/artcraft-launcher"),
            ("x86_64-pc-windows-gnu/my-profile", "x86_64-pc-windows-gnu/my-profile/deps/artcraft-launcher-0123456789abcdef"),
        ] {
            let exe = cargo_build_tree_without_rustc_info(dir.path(), profile, exe);
            assert!(is_development_build(&exe, false), "{}", exe.display());
        }
    }

    /// The fallback needs the complete profile layout and the target root's cache marker; a
    /// partial layout or a missing marker isn't enough.
    #[test]
    fn an_incomplete_cargo_layout_is_not_a_development_build() {
        let dir = tempfile::tempdir().unwrap();
        for missing in [".fingerprint", "deps", "build"] {
            let exe = cargo_build_tree_without_rustc_info(dir.path(), "debug", "debug/deps/artcraft-launcher");
            std::fs::remove_dir_all(dir.path().join("target/debug").join(missing)).unwrap();
            assert!(!is_development_build(&exe, false), "missing {missing}");
        }

        let dir = tempfile::tempdir().unwrap();
        let exe = cargo_build_tree_without_rustc_info(dir.path(), "debug", "debug/deps/artcraft-launcher");
        std::fs::remove_file(dir.path().join("target").join(CARGO_CACHE_MARKER)).unwrap();
        assert!(!is_development_build(&exe, false), "a profile layout without the target-root marker");
    }

    /// An installed copy that merely lives below a Cargo project isn't in that project's target
    /// tree, even when the project has a build tree of its own.
    #[test]
    fn an_installed_copy_beneath_a_cargo_project_is_not_a_development_build() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir_all(project.join("src")).unwrap();
        std::fs::write(project.join("Cargo.toml"), "[package]\nname = \"installer\"\n").unwrap();
        cargo_build_tree_without_rustc_info(&project, "debug", "debug/deps/installer-0123456789abcdef");
        let exe = project.join("dist").join("artcraft-launcher");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, "ELF").unwrap();
        assert!(!is_development_build(&exe, false), "{}", exe.display());
    }

    /// Both markers must be files: a directory of the same name doesn't identify or corroborate
    /// a build tree.
    #[test]
    fn marker_directories_are_not_development_builds() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("builds").join("debug").join("deps").join("artcraft-launcher");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::create_dir_all(dir.path().join("builds").join(".rustc_info.json")).unwrap();
        std::fs::write(&exe, "ELF").unwrap();
        assert!(!is_development_build(&exe, false), "a directory named .rustc_info.json");

        let dir = tempfile::tempdir().unwrap();
        let exe = cargo_build_tree_without_rustc_info(dir.path(), "debug", "debug/deps/artcraft-launcher");
        let root = dir.path().join("target");
        std::fs::remove_file(root.join(CARGO_CACHE_MARKER)).unwrap();
        std::fs::create_dir(root.join(CARGO_CACHE_MARKER)).unwrap();
        assert!(!is_development_build(&exe, false), "a directory named CACHEDIR.TAG");
    }

    /// `CRAFT_UPDATE_DEV` still lets a development build try the self-update.
    #[test]
    fn a_development_build_can_opt_in_to_updating_itself() {
        let dir = tempfile::tempdir().unwrap();
        let exe = cargo_build_tree(dir.path(), "builds/egui037-craft-libs", "release/artcraft-launcher");
        assert!(!is_development_build(&exe, true));
    }

    /// The opt-in also covers a build only recognised through the cache-disabled fallback.
    #[test]
    fn a_development_build_without_rustc_info_can_opt_in_to_updating_itself() {
        let dir = tempfile::tempdir().unwrap();
        let exe = cargo_build_tree_without_rustc_info(dir.path(), "release", "release/artcraft-launcher");
        assert!(!is_development_build(&exe, true));
    }

    #[test]
    fn a_development_build_does_not_update_itself() {
        // An archived test runner may relocate its executable without Cargo's metadata.
        // Supply a complete cache-disabled build tree so this checks the updater guard,
        // independent of the runner's location and the ambient `CRAFT_UPDATE_DEV` value.
        let dir = tempfile::tempdir().unwrap();
        let exe = cargo_build_tree_without_rustc_info(dir.path(), "debug", "debug/deps/artcraft-launcher");
        assert!(is_development_build(&exe, false), "{} should be inside a Cargo target directory", exe.display());
        assert_eq!(current_at(&crate::suite::LAUNCHER, &exe, false), None);
    }

    /// The guard in `current_at` runs before platform detection, so a development executable is
    /// rejected without probing the ambient host.
    #[test]
    fn current_at_rejects_a_development_build_before_detection() {
        let dir = tempfile::tempdir().unwrap();
        let exe = cargo_build_tree(dir.path(), "builds/egui037-craft-libs", "debug/artcraft-launcher");
        assert_eq!(current_at(&crate::suite::LAUNCHER, &exe, false), None);
    }

    #[test]
    fn the_launcher_picks_its_own_release_files() {
        let names = [
            "artcraft-launcher-0.2.0-macos-universal.dmg",
            "artcraft-launcher-0.2.0-windows-x64.msi",
            "artcraft-launcher-0.2.0-windows-x64-portable.zip",
            "artcraft-launcher-0.2.0-linux-x86_64.AppImage",
            "artcraft-launcher-0.2.0-linux-x86_64.deb",
            "artcraft-launcher-0.2.0-linux-x86_64.flatpak",
            "artcraft-launcher-0.2.0-linux-x86_64.pkg.tar.zst",
            "artcraft-launcher-web-0.2.0.zip",
        ];
        let release = Release {
            assets: names.iter().map(|n| crate::release::Asset { name: (*n).into(), size: 1, url: String::new(), sha256: None }).collect(),
            ..Release::default()
        };
        use crate::{Arch, Os};
        let pick =
            |os, kind| pick_asset(&release, &[crate::suite::LAUNCHER.id], Platform { os, arch: Arch::X64 }, &[kind]).map(|(a, _)| a.name.clone());
        assert_eq!(pick(Os::MacOs, Install::MacApp(PathBuf::new()).kind()).as_deref(), Some(names[0]));
        assert_eq!(pick(Os::Windows, Install::Msi(PathBuf::new()).kind()).as_deref(), Some(names[1]));
        assert_eq!(pick(Os::Windows, Install::Portable(PathBuf::new()).kind()).as_deref(), Some(names[2]));
        assert_eq!(pick(Os::Linux, Install::AppImage(PathBuf::new()).kind()).as_deref(), Some(names[3]));
        assert_eq!(pick(Os::Linux, Install::Package(PackageKind::Deb, PathBuf::new()).kind()).as_deref(), Some(names[4]));
        assert_eq!(pick(Os::Linux, Install::Flatpak.kind()).as_deref(), Some(names[5]));
        assert_eq!(pick(Os::Linux, Install::Package(PackageKind::ArchPkg, PathBuf::new()).kind()).as_deref(), Some(names[6]));
    }

    #[test]
    fn a_failed_step_that_removed_the_app_starts_nothing_and_keeps_its_message() {
        assert!(restarts(true, true, true));
        assert!(restarts(true, false, true));
        assert!(restarts(false, true, true));
        assert!(!restarts(false, false, true));
    }

    /// The copy held its close (unsaved work) past the wait: it is still the one running, so the
    /// helper starts no second copy, and the failure waits for its next start.
    #[test]
    fn a_copy_that_is_still_open_is_not_started_again() {
        assert!(!restarts(false, true, false));
        assert!(!restarts(false, false, false));
    }

    #[test]
    fn the_wait_is_long_enough_to_answer_a_save_prompt() {
        assert!(CLOSE_WAIT >= std::time::Duration::from_secs(10 * 60));
        assert_eq!(in_words(CLOSE_WAIT), "30 minutes");
        assert_eq!(in_words(std::time::Duration::from_millis(300)), "0 seconds");
    }

    /// A release or a running copy whose version can't be read is never shown to be an upgrade.
    #[test]
    fn update_refuses_a_release_it_cannot_compare() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());
        let http = Http::new(crate::TEST_AGENT).unwrap();
        let platform = Platform { os: crate::Os::Windows, arch: crate::Arch::X64 };
        let install = Install::Standalone(PathBuf::from("launcher.exe"));
        let unreadable = Release { tag: "nightly".into(), ..Release::default() };
        let readable = Release { tag: "v9.0.0".into(), version: version::parse("9.0.0"), ..Release::default() };
        for (release, running) in [(&unreadable, "0.1.0"), (&readable, "not a version")] {
            let error = update(
                &crate::suite::LAUNCHER,
                &install,
                release,
                platform,
                &http,
                &paths,
                &Stop::default(),
                &mut |_| (),
                &|| Ok(()),
                Some(running),
                &[],
            )
            .unwrap_err();
            assert!(error.contains("couldn't tell whether"), "{running}: {error}");
        }
    }

    #[test]
    fn update_refuses_to_downgrade_when_release_is_older() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());
        let http = Http::new(crate::TEST_AGENT).unwrap();
        let mut phase = |_| ();
        let last = || Ok(());
        let stop = Stop::default();
        let release = Release {
            version: version::parse("0.1.0"),
            tag: "v0.1.0".into(),
            assets: vec![crate::release::Asset {
                name: "artcraft-launcher-0.1.0-linux-x86_64.AppImage".into(),
                size: 1,
                url: String::new(),
                sha256: None,
            }],
            ..Release::default()
        };
        let install = Install::AppImage(dir.path().join("launcher.AppImage"));
        use crate::{Arch, Os};
        let platform = Platform { os: Os::Linux, arch: Arch::X64 };
        let result = update(&crate::suite::LAUNCHER, &install, &release, platform, &http, &paths, &stop, &mut phase, &last, Some("0.2.0"), &[]);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("is not newer than currently running version"));
    }

    #[test]
    fn a_build_from_main_refuses_to_install_the_release_it_already_contains() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());
        let http = Http::new(crate::TEST_AGENT).unwrap();
        let mut phase = |_| ();
        let last = || Ok(());
        let stop = Stop::default();
        let release = Release { version: version::parse("0.2.0"), tag: "v0.2.0".into(), ..Release::default() };
        let install = Install::AppImage(dir.path().join("launcher.AppImage"));
        use crate::{Arch, Os};
        let platform = Platform { os: Os::Linux, arch: Arch::X64 };
        let running = Some("0.2.0-integration.20261029.f5b3f123");
        let result = update(&crate::suite::LAUNCHER, &install, &release, platform, &http, &paths, &stop, &mut phase, &last, running, &[]);
        assert!(result.unwrap_err().contains("is not newer than currently running version"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn parses_flatpak_metadata_for_restart() {
        let info = "[Application]\nname=ai.storyteller.artcraft-launcher\n\n[Instance]\ninstance-id=155661136\n";
        assert_eq!(parse_flatpak_instance_id(info), Some("155661136".to_string()));
        assert_eq!(parse_flatpak_instance_id("no instance id here"), None);

        let ps = "Instance   PID    Application\n155661136  842791 ai.storyteller.artcraft-launcher\n";
        assert_eq!(parse_flatpak_host_pid(ps, "155661136"), Some(842791));
        assert_eq!(parse_flatpak_host_pid(ps, "999999999"), None);
    }

    /// A per-user bundle and a system-wide bundle are told apart. Anything else is left alone,
    /// including `flatpak run --app-path=`, which mounts an empty /app.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_flatpak_copy_is_updated_on_the_installation_it_runs_from() {
        let info = |path: &str| format!("[Application]\nname=ai.storyteller.artcraft-launcher\n\n[Instance]\ninstance-id=1\napp-path={path}\n");
        assert_eq!(
            parse_flatpak_level(&info("/home/alice/.local/share/flatpak/app/ai.storyteller.artcraft-launcher/x86_64/stable/0a3de1c/files")),
            Some(FlatpakLevel::User)
        );
        assert_eq!(
            parse_flatpak_level(&info("/var/lib/flatpak/app/ai.storyteller.artcraft-launcher/x86_64/stable/0a3de1c/files")),
            Some(FlatpakLevel::System)
        );
        assert_eq!(parse_flatpak_level(&info("")), None);
        assert_eq!(parse_flatpak_level(&info("/opt/flatpak/app/ai.storyteller.artcraft-launcher/files")), None);
        // The key belongs to [Instance] only.
        assert_eq!(parse_flatpak_level("[Application]\napp-path=/home/alice/.local/share/flatpak/app/x/files\n"), None);
        assert_eq!(parse_flatpak_level("[Instance]\ninstance-id=123\n"), None);
        assert_eq!(parse_flatpak_level(""), None);
    }

    /// A copy from a repository (Flathub or any other) isn't the bundle's to replace.
    #[cfg(target_os = "linux")]
    #[test]
    fn only_a_bundle_origin_counts_as_the_release_bundle() {
        assert!(is_bundle_origin(&crate::suite::LAUNCHER, "artcraft-launcher-origin"));
        assert!(is_bundle_origin(&crate::suite::LAUNCHER, "artcraft-launcher2-origin"));
        assert!(!is_bundle_origin(&crate::suite::LAUNCHER, "flathub"));
        assert!(!is_bundle_origin(&crate::suite::LAUNCHER, "flathub-beta"));
        assert!(!is_bundle_origin(&crate::suite::LAUNCHER, "artcraft-launcher-beta-origin"));
        assert!(!is_bundle_origin(&crate::suite::LAUNCHER, "photocraft-origin"));
        assert!(is_bundle_origin(&crate::suite::PHOTOCRAFT, "photocraft-origin"));
        assert!(!is_bundle_origin(&crate::suite::LAUNCHER, ""));
    }
}
