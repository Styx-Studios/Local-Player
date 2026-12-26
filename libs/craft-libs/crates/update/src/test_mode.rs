//! Test mode: a run of the app that must neither touch this machine's installation nor the
//! updater's real files.
//!
//! [`TEST_DIR_VAR`] names a folder that exists. While it does, everything the crate keeps for an
//! app (waiting update, downloads, helper's log, window lock) goes there, and the crate checks,
//! offers, downloads and installs nothing, whoever asks.
//!
//! Unlike the switches a release build ignores (`CRAFT_UPDATE_DEV` and the pretend versions), this
//! one holds in a release build: a window test runs the published program. It can only turn updates
//! off, never make the app believe, fetch or run anything. What it could be misused for is keeping
//! an app old, so a check the user asks for never says "up to date": it answers `Status::Failed`
//! with [`refuse`]'s text, which names the variable. The start only logs it: some apps open a
//! window for a failed check, which would cover the test.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The variable that puts a run of the app in test mode: the absolute path of an existing folder.
/// Any other value counts as not set.
pub const TEST_DIR_VAR: &str = "CRAFT_UPDATE_TEST_DIR";

/// The test folder, `None` outside test mode. Read once: a test that removes its folder while the
/// app still runs must not send that run back to the real files.
pub fn dir() -> Option<&'static Path> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        let value = std::env::var_os(TEST_DIR_VAR)?;
        let dir = dir_from(value);
        match &dir {
            Some(dir) => log::warn!("{TEST_DIR_VAR} is set: updates are off, and the updater keeps its files in {}", dir.display()),
            None => log::warn!("{TEST_DIR_VAR} is ignored: it isn't the absolute path of a folder that exists"),
        }
        dir
    })
    .as_deref()
}

/// The folder `value` names, when it is one that puts the run in test mode.
fn dir_from(value: OsString) -> Option<PathBuf> {
    Some(PathBuf::from(value)).filter(|dir| dir.is_absolute() && dir.is_dir())
}

/// Refuses in test mode, with the text the user reads.
pub(crate) fn refuse() -> Result<(), String> {
    match dir() {
        Some(_) => Err(format!("updates are off because this app was opened in test mode (the environment variable {TEST_DIR_VAR} is set)")),
        None => Ok(()),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::suite::LOCALWRITER;
    use crate::{Http, Paths, Platform, Stop, self_update};

    #[test]
    fn only_the_absolute_path_of_an_existing_folder_counts() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("file");
        std::fs::write(&file, "").unwrap();
        assert_eq!(dir_from(temp.path().into()), Some(temp.path().to_path_buf()));
        for (what, value) in [
            ("empty", OsString::new()),
            ("a switch", "1".into()),
            ("relative, and there", ".".into()),
            ("relative, and not there", "test/updates".into()),
            ("not there", temp.path().join("missing").into()),
            ("a file", file.into()),
        ] {
            assert_eq!(dir_from(value), None, "{what}");
        }
    }

    /// Any way of writing an absolute path of a folder that's there will do, and is kept as written:
    /// all it decides is where a run that updates nothing keeps its files.
    #[test]
    fn a_folder_counts_however_its_path_is_written() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir(temp.path().join("a")).unwrap();
        // Through `..`, to the folder itself; and to one that isn't there.
        let dotted = temp.path().join("a").join("..");
        assert_eq!(dir_from(dotted.clone().into()), Some(dotted));
        assert_eq!(dir_from(temp.path().join("a").join("..").join("b").into()), None);
        #[cfg(windows)]
        {
            // `\\?\C:\...`, the UNC form that needs no server. One on a share (`\\server\share\...`) is
            // absolute as well, so it counts when the server answers; not tried here.
            let verbatim = temp.path().canonicalize().unwrap();
            assert!(verbatim.as_os_str().to_string_lossy().starts_with(r"\\?\"), "{verbatim:?}");
            assert_eq!(dir_from(verbatim.clone().into()), Some(verbatim));
            assert!(Path::new(r"\\server\share\folder").is_absolute());
            // Relative to the current drive, or to a drive's current folder.
            assert_eq!(dir_from(r"\Windows".into()), None);
            assert_eq!(dir_from("C:".into()), None);
        }
    }

    /// Runs the test `name` again in a process of its own with the variable set to `value`: this
    /// process, whose other tests run beside this one, never sees it. The proxy leads nowhere, so a
    /// child that failed to refuse still reaches no network.
    pub(crate) fn run_child(name: &str, value: &Path) {
        run_child_behind(name, Some(value), "http://127.0.0.1:1");
    }

    /// [`run_child`] with `proxy` between the child and any network, outside test mode without a `value`.
    fn run_child_behind(name: &str, value: Option<&Path>, proxy: &str) {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child.args(["--exact", name, "--nocapture"]).env(CHILD, "1").env_remove(TEST_DIR_VAR);
        if let Some(value) = value {
            child.env(TEST_DIR_VAR, value);
        }
        // Both spellings: where names keep their case, the other one could win.
        for name in ["ALL_PROXY", "HTTPS_PROXY", "HTTP_PROXY"] {
            child.env(name.to_ascii_lowercase(), proxy).env(name, proxy);
        }
        let status = child.env_remove("NO_PROXY").env_remove("no_proxy").status().unwrap();
        assert!(status.success(), "{name}");
    }

    /// The quick look at the newest tag has no error to tell a refusal by, so the connections are
    /// counted: a proxy on this machine, which hangs up on each, gets one outside test mode (the
    /// count works) and none in it.
    #[test]
    fn in_test_mode_the_newest_tag_is_not_asked_for() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        if std::env::var_os(CHILD).is_some() {
            let cache = tempfile::tempdir().unwrap();
            let source = crate::source::GitHubSource::new(Http::new(crate::TEST_AGENT).unwrap(), cache.path().join("releases.json"));
            assert_eq!(crate::source::ReleaseSource::newest_tag(&source, LOCALWRITER.repo), None);
            return;
        }
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let proxy = format!("http://{}", listener.local_addr().unwrap());
        let connections = std::sync::Arc::new(AtomicUsize::new(0));
        let counted = std::sync::Arc::clone(&connections);
        std::thread::spawn(move || {
            for _ in listener.incoming() {
                counted.fetch_add(1, Ordering::SeqCst);
            }
        });
        let name = "test_mode::tests::in_test_mode_the_newest_tag_is_not_asked_for";
        let temp = tempfile::tempdir().unwrap();
        run_child_behind(name, Some(temp.path()), &proxy);
        assert_eq!(connections.load(Ordering::SeqCst), 0, "test mode asked GitHub");
        run_child_behind(name, None, &proxy);
        assert!(connections.load(Ordering::SeqCst) > 0, "the proxy counts nothing");
    }

    /// Set in the process [`run_child`] starts.
    pub(crate) const CHILD: &str = "CRAFT_UPDATE_TEST_MODE_CHILD";

    /// Every file under `dir`, relative to it.
    pub(crate) fn files(dir: &Path) -> Vec<String> {
        let mut out = Vec::new();
        let mut pending = vec![dir.to_path_buf()];
        while let Some(folder) = pending.pop() {
            for entry in std::fs::read_dir(folder).unwrap().flatten() {
                if entry.path().is_dir() {
                    pending.push(entry.path());
                } else {
                    out.push(entry.path().strip_prefix(dir).unwrap().to_string_lossy().replace('\\', "/"));
                }
            }
        }
        out.sort();
        out
    }

    /// Whoever asks, nothing is checked, downloaded or installed, and the files go to the folder:
    /// also for a portable copy, whose own folder is as real as any.
    #[test]
    fn in_test_mode_nothing_updates_and_the_files_move() {
        if std::env::var_os(CHILD).is_none() {
            let temp = tempfile::tempdir().unwrap();
            run_child("test_mode::tests::in_test_mode_nothing_updates_and_the_files_move", temp.path());
            return;
        }
        let root = dir().expect("test mode");
        let app = &LOCALWRITER;
        let paths = Paths::for_app(app).unwrap();
        assert!(paths.data.starts_with(root) && paths.cache.starts_with(root), "{paths:?}");
        let portable = tempfile::tempdir().unwrap();
        let exe = portable.path().join("localwriter.exe");
        std::fs::write(portable.path().join("portable.txt"), "").unwrap();
        std::fs::write(&exe, "").unwrap();
        assert_eq!(Paths::for_exe(app, &exe).unwrap().cache, paths.cache);

        let off = |result: Result<(), String>| {
            let error = result.expect_err("test mode let it through");
            assert!(error.contains("test mode") && error.contains(TEST_DIR_VAR), "{error}");
        };
        let http = Http::new(crate::TEST_AGENT).unwrap();
        off(crate::check_for_update(app, &http, "0.0.1").map(drop));
        let source = crate::source::GitHubSource::new(Http::new(crate::TEST_AGENT).unwrap(), paths.cache.join("releases.json"));
        match crate::source::ReleaseSource::latest(&source, app.repo, false).latest {
            crate::LatestRelease::Failed(error) => off(Err(error)),
            other => panic!("{other:?}"),
        }
        assert_eq!(crate::source::ReleaseSource::newest_tag(&source, app.repo), None);

        // A release with every file it needs, so that nothing but test mode stops it.
        let platform = Platform::current().unwrap();
        let tag = "v99.0.0";
        let names = ["windows-x64-portable.zip", "windows-x64.msi", "linux-x86_64.AppImage", "macos-arm64.dmg"];
        let sums: Vec<(String, String)> = names.iter().map(|n| ("0".repeat(64), format!("localwriter-99.0.0-{n}"))).collect();
        let release = crate::release::release_from_sums(app.repo, tag, &sums);
        let stop = Stop::default();
        let mut started = Vec::new();
        let install = self_update::Install::Standalone(exe.clone());
        let mut phase = |p| started.push(p);
        let last = || -> Result<(), String> { panic!("reached the restart") };
        off(self_update::update(app, &install, &release, platform, &http, &paths, &stop, &mut phase, &last, Some("0.0.1"), &[]));
        let locations = Default::default();
        let mut job =
            crate::install::Job { http: &http, paths: &paths, stop: &stop, phase: &mut phase, install_locations: &locations, replace: false };
        let asset = &release.assets[0];
        off(crate::install::install(app, &release, asset, crate::PackageKind::PortableZip, None, None, &mut job).map(drop));
        assert!(started.is_empty(), "{started:?}");
        assert_eq!(files(root), [""; 0], "nothing was written yet");

        // The Windows helper too, before it waits for anything or looks at the installation.
        #[cfg(windows)]
        {
            let args = [self_update::FINISH_FLAG, "1", "C:\\app.exe", &"0".repeat(64), "msi", "C:\\a.msi"].map(OsString::from);
            off(self_update::finish(app, &args).expect("the helper"));
            let written = files(root);
            assert!(written.iter().any(|f| f.ends_with("logs/self-update.log")), "{written:?}");
        }
        assert_eq!(std::fs::read_dir(portable.path()).unwrap().count(), 2, "the portable copy got files");
    }
}
