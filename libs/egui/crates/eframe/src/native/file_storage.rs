use std::{
    collections::HashMap,
    io::Write as _,
    path::{Path, PathBuf},
};

/// The folder where `eframe` will store its state.
///
/// The given `app_id` is either the
/// [`egui::ViewportBuilder::app_id`] of [`crate::NativeOptions::viewport`]
/// or the title argument to [`crate::run_native`].
///
/// On native, the path is:
/// * Linux:   `/home/UserName/.local/share/APP_ID`
/// * macOS:   `/Users/UserName/Library/Application Support/APP_ID`
/// * Windows: `C:\Users\UserName\AppData\Roaming\APP_ID\data`
pub fn storage_dir(app_id: &str) -> Option<PathBuf> {
    use egui::os::OperatingSystem as OS;
    use std::env::var_os;
    match OS::from_target_os() {
        OS::Nix => var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| std::env::home_dir().map(|p| p.join(".local").join("share")))
            .map(|p| {
                p.join(
                    app_id
                        .to_lowercase()
                        .replace(|c: char| c.is_ascii_whitespace(), ""),
                )
            }),
        OS::Mac => std::env::home_dir().map(|p| {
            p.join("Library")
                .join("Application Support")
                .join(app_id.replace(|c: char| c.is_ascii_whitespace(), "-"))
        }),
        OS::Windows => roaming_appdata().map(|p| p.join(app_id).join("data")),
        OS::Unknown | OS::Android | OS::IOS => None,
    }
}

// Adapted from
// https://github.com/rust-lang/cargo/blob/6e11c77384989726bb4f412a0e23b59c27222c34/crates/home/src/windows.rs#L19-L37
#[cfg(all(windows, not(target_vendor = "uwp")))]
#[expect(unsafe_code)]
fn roaming_appdata() -> Option<PathBuf> {
    use core::ptr;
    use core::slice;
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt as _;

    use windows_sys::Win32::Foundation::S_OK;
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{
        FOLDERID_RoamingAppData, KF_FLAG_DONT_VERIFY, SHGetKnownFolderPath,
    };

    unsafe extern "C" {
        fn wcslen(buf: *const u16) -> usize;
    }
    let mut path_raw = ptr::null_mut();

    // SAFETY: SHGetKnownFolderPath allocates for us, we don't pass any pointers to it.
    // See https://learn.microsoft.com/en-us/windows/win32/api/shlobj_core/nf-shlobj_core-shgetknownfolderpath
    let result = unsafe {
        SHGetKnownFolderPath(
            &FOLDERID_RoamingAppData,
            KF_FLAG_DONT_VERIFY as u32,
            core::ptr::null_mut(),
            &raw mut path_raw,
        )
    };

    let path = if result == S_OK {
        // SAFETY: SHGetKnownFolderPath indicated success and is supposed to allocate a null-terminated string for us.
        let path_slice = unsafe { slice::from_raw_parts(path_raw, wcslen(path_raw)) };
        Some(PathBuf::from(OsString::from_wide(path_slice)))
    } else {
        None
    };

    // SAFETY:
    // This memory got allocated by SHGetKnownFolderPath, we didn't touch anything in the process.
    // A null ptr is a no-op for `CoTaskMemFree`, so in case this failed we're still good.
    // https://learn.microsoft.com/en-us/windows/win32/api/combaseapi/nf-combaseapi-cotaskmemfree
    unsafe { CoTaskMemFree(path_raw.cast()) };

    path
}

#[cfg(any(not(windows), target_vendor = "uwp"))]
fn roaming_appdata() -> Option<PathBuf> {
    None
}

// ----------------------------------------------------------------------------

/// A key-value store backed by a [RON](https://github.com/ron-rs/ron) file on disk.
/// Used to restore egui state, glow window position/size and app state.
pub struct FileStorage {
    ron_filepath: PathBuf,
    kv: HashMap<String, String>,
    dirty: bool,

    /// Returns whether the state was saved.
    last_save_join_handle: Option<std::thread::JoinHandle<bool>>,
}

impl Drop for FileStorage {
    fn drop(&mut self) {
        if let Some(join_handle) = self.last_save_join_handle.take() {
            profiling::scope!("wait_for_save");
            join_handle.join().ok();
        }
    }
}

impl FileStorage {
    /// Store the state in this .ron file.
    pub(crate) fn from_ron_filepath(ron_filepath: impl Into<PathBuf>) -> Self {
        profiling::function_scope!();
        let ron_filepath: PathBuf = ron_filepath.into();
        log::debug!("Loading app state from {}…", ron_filepath.display());
        remove_stale_temp_files(&ron_filepath);
        Self {
            kv: read_ron(&ron_filepath).unwrap_or_default(),
            ron_filepath,
            dirty: false,
            last_save_join_handle: None,
        }
    }

    /// Find a good place to put the files that the OS likes.
    pub fn from_app_id(app_id: &str) -> Option<Self> {
        profiling::function_scope!();
        if let Some(data_dir) = storage_dir(app_id) {
            if let Err(err) = std::fs::create_dir_all(&data_dir) {
                log::warn!(
                    "Saving disabled: Failed to create app path at {}: {err}",
                    data_dir.display()
                );
                None
            } else {
                Some(Self::from_ron_filepath(data_dir.join("app.ron")))
            }
        } else {
            log::warn!("Saving disabled: Failed to find path to data_dir.");
            None
        }
    }
}

impl crate::Storage for FileStorage {
    fn get_string(&self, key: &str) -> Option<String> {
        self.kv.get(key).cloned()
    }

    fn set_string(&mut self, key: &str, value: String) {
        if self.kv.get(key) != Some(&value) {
            self.kv.insert(key.to_owned(), value);
            self.dirty = true;
        }
    }

    fn remove_string(&mut self, key: &str) {
        self.kv.remove(key);
        self.dirty = true;
    }

    fn flush(&mut self) {
        // Craft suite patch (S2): a save that failed since the last flush is done again.
        if self
            .last_save_join_handle
            .as_ref()
            .is_some_and(|join_handle| join_handle.is_finished())
        {
            self.finish_flush();
        }

        if self.dirty {
            profiling::scope!("FileStorage::flush");
            self.dirty = false;

            let file_path = self.ron_filepath.clone();
            let kv = self.kv.clone();

            if let Some(join_handle) = self.last_save_join_handle.take() {
                // wait for previous save to complete. If it failed, this one has all it had.
                join_handle.join().ok();
            }

            let result = std::thread::Builder::new()
                .name("eframe_persist".to_owned())
                .spawn(move || save_to_disk(&file_path, &kv));
            match result {
                Ok(join_handle) => {
                    self.last_save_join_handle = Some(join_handle);
                }
                Err(err) => {
                    log::warn!("Failed to spawn thread to save app state: {err}");
                    self.dirty = true;
                }
            }
        }
    }

    fn finish_flush(&mut self) {
        if let Some(join_handle) = self.last_save_join_handle.take() {
            profiling::scope!("wait_for_save");
            let saved = join_handle.join().unwrap_or_else(|_| {
                log::warn!("The thread saving the app state panicked");
                false
            });
            // Only ever set here: a change made while that thread was saving is still to be saved.
            if !saved {
                self.dirty = true;
            }
        }
    }
}

/// Returns whether it was saved.
fn save_to_disk(file_path: &PathBuf, kv: &HashMap<String, String>) -> bool {
    profiling::function_scope!();

    if let Some(parent_dir) = file_path.parent()
        && !parent_dir.exists()
        && let Err(err) = std::fs::create_dir_all(parent_dir)
    {
        log::warn!("Failed to create directory {}: {err}", parent_dir.display());
    }

    let config = Default::default();
    let result = replace_file(file_path, |writer| {
        profiling::scope!("ron::serialize");
        ron::Options::default().to_io_writer_pretty(writer, &kv, config)
    });
    match &result {
        Ok(()) => log::trace!("Persisted to {}", file_path.display()),
        Err(err) => log::warn!("Failed to save app state to {}: {err}", file_path.display()),
    }
    result.is_ok()
}

/// Craft suite patch (S2): replaces `path` with what `write` writes, or leaves it as it was.
///
/// The content goes to a temporary file next to it, moved over `path` once it is complete: neither
/// an error nor the end of the process halfway can cost the previous state.
///
/// If another program keeps `path` from being replaced, this fails and the next flush tries again. It
/// does not fall back to writing over `path` itself: that can truncate it, and lose it all.
fn replace_file(
    path: &Path,
    write: impl FnOnce(&mut std::io::BufWriter<std::fs::File>) -> ron::Result<()>,
) -> ron::Result<()> {
    // Of this process alone: at the end of the session all the instances of an app save at once.
    let mut temp_path = path.as_os_str().to_owned();
    temp_path.push(format!(".{}{TEMP_SUFFIX}", std::process::id()));
    let temp_path = PathBuf::from(temp_path);

    let result = std::fs::File::create(&temp_path)
        .map_err(ron::Error::from)
        .and_then(|file| {
            let mut writer = std::io::BufWriter::new(file);
            write(&mut writer)?;
            writer.flush()?;
            // On disk before it takes the place of the old one: the machine may be shutting down.
            writer.get_ref().sync_all()?;
            Ok(())
        })
        // The file is closed by now. `rename` replaces the destination, on Windows too.
        .and_then(|()| {
            Ok(retry_while_held(
                || std::fs::rename(&temp_path, path),
                |err| is_held_by_another_program(err, path),
            )?)
        });

    if result.is_err()
        && let Err(err) = std::fs::remove_file(&temp_path)
        && err.kind() != std::io::ErrorKind::NotFound
    {
        log::warn!("Failed to remove {}: {err}", temp_path.display());
    }
    result
}

/// How long to wait before each new attempt to rename: 7 attempts in 0.63 s.
///
/// A virus scanner lets go of a new file in milliseconds, and the end of the session may save twice
/// (`Query`, `Ending`) in the 5 s that Windows gives to everything.
const RENAME_RETRY_MILLIS: [u64; 6] = [10, 20, 40, 80, 160, 320];

/// Calls `rename` again, a few times, while it fails with an error that `is_held` says may pass.
fn retry_while_held(
    mut rename: impl FnMut() -> std::io::Result<()>,
    is_held: impl Fn(&std::io::Error) -> bool,
) -> std::io::Result<()> {
    for millis in RENAME_RETRY_MILLIS {
        match rename() {
            Err(err) if is_held(&err) => {
                std::thread::sleep(core::time::Duration::from_millis(millis));
            }
            result => return result,
        }
    }
    rename()
}

/// Whether renaming over `path` failed because a program has one of the two files open without
/// sharing its deletion, which only Windows minds: a scanner the new one, or an editor, a backup or
/// a sync client the old one.
fn is_held_by_another_program(err: &std::io::Error, path: &Path) -> bool {
    const ERROR_ACCESS_DENIED: i32 = 5;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    match err.raw_os_error() {
        Some(ERROR_SHARING_VIOLATION) => cfg!(windows),
        // Also what a folder or a read-only file in the way gives, and those will not pass.
        Some(ERROR_ACCESS_DENIED) => {
            cfg!(windows)
                && std::fs::metadata(path)
                    .is_ok_and(|old| old.is_file() && !old.permissions().readonly())
        }
        _ => false,
    }
}

/// Ends the name of the temporary files of [`replace_file`].
const TEMP_SUFFIX: &str = ".tmp";

/// Removes what [`replace_file`] left in processes that were killed halfway.
fn remove_stale_temp_files(path: &Path) {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str())) else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return; // Nothing was ever saved here.
    };
    for entry in entries.flatten() {
        let is_ours = entry
            .file_name()
            .to_str()
            .and_then(|entry| entry.strip_prefix(name)?.strip_prefix('.'))
            .and_then(|entry| entry.strip_suffix(TEMP_SUFFIX))
            .is_some_and(|pid| pid.parse::<u32>().is_ok());
        // Another instance may be writing a recent one right now.
        let is_old = || {
            let age = entry.metadata().ok()?.modified().ok()?.elapsed().ok()?;
            Some(age > STALE_AFTER)
        };
        if is_ours
            && is_old() == Some(true)
            && let Err(err) = std::fs::remove_file(entry.path())
        {
            log::warn!("Failed to remove {}: {err}", entry.path().display());
        }
    }
}

/// No write takes this long.
const STALE_AFTER: core::time::Duration = core::time::Duration::from_secs(60 * 60);

// ----------------------------------------------------------------------------

fn read_ron<T>(ron_path: impl AsRef<Path>) -> Option<T>
where
    T: serde::de::DeserializeOwned,
{
    profiling::function_scope!();
    match std::fs::File::open(ron_path) {
        Ok(file) => {
            let reader = std::io::BufReader::new(file);
            match ron::de::from_reader(reader) {
                Ok(value) => Some(value),
                Err(err) => {
                    log::warn!("Failed to parse RON: {err}");
                    None
                }
            }
        }
        Err(_err) => {
            // File probably doesn't exist. That's fine.
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Storage as _;

    /// A folder of the test's own, removed on every way out.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("eframe-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn file_names(&self) -> Vec<String> {
            let entries = std::fs::read_dir(&self.0).unwrap();
            let mut names: Vec<_> = entries
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }

    #[test]
    fn a_write_that_fails_halfway_leaves_the_previous_file_and_nothing_else() {
        let dir = TempDir::new("failed-write");
        let path = dir.0.join("app.ron");
        let state = |value: &str| HashMap::from([("key".to_owned(), value.to_owned())]);
        save_to_disk(&path, &state("previous"));

        replace_file(&path, |writer| {
            writer.write_all(b"{ \"key\": \"trunc")?;
            writer.flush()?;
            Err(std::io::Error::other("disk full").into())
        })
        .unwrap_err();

        assert_eq!(read_ron(&path), Some(state("previous")));
        assert_eq!(dir.file_names(), ["app.ron"]);

        // The next one replaces it.
        save_to_disk(&path, &state("next"));
        assert_eq!(read_ron(&path), Some(state("next")));
        assert_eq!(dir.file_names(), ["app.ron"]);
    }

    /// Opens `path` the way some editors, backups and scanners do: nobody may replace it meanwhile.
    #[cfg(windows)]
    fn hold(path: &Path) -> std::fs::File {
        use std::os::windows::fs::OpenOptionsExt as _;
        const FILE_SHARE_READ_AND_WRITE: u32 = 1 | 2;
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ_AND_WRITE)
            .open(path)
            .unwrap()
    }

    #[cfg(windows)]
    fn on_disk(path: &Path) -> Option<String> {
        read_ron::<HashMap<String, String>>(path)?.remove("key")
    }

    #[cfg(windows)]
    #[test]
    fn a_file_held_for_a_moment_by_another_program_is_still_replaced() {
        let dir = TempDir::new("held-shortly");
        let path = dir.0.join("app.ron");
        let mut storage = FileStorage::from_ron_filepath(&path);
        storage.set_string("key", "previous".to_owned());
        storage.flush();
        storage.finish_flush();

        let held = hold(&path);
        storage.set_string("key", "next".to_owned());
        storage.flush();
        std::thread::sleep(core::time::Duration::from_millis(60));
        drop(held);
        storage.finish_flush();
        assert_eq!(on_disk(&path).as_deref(), Some("next"));
        assert_eq!(dir.file_names(), ["app.ron"]);
    }

    #[cfg(windows)]
    #[test]
    fn a_save_that_failed_is_done_again_by_the_next_flush_without_a_new_change() {
        let dir = TempDir::new("failed-save");
        let path = dir.0.join("app.ron");
        let mut storage = FileStorage::from_ron_filepath(&path);
        storage.set_string("key", "previous".to_owned());
        storage.flush();
        storage.finish_flush();

        // Like the end of the session: each flush is waited for.
        let held = hold(&path);
        storage.set_string("key", "next".to_owned());
        storage.flush();
        storage.finish_flush();
        assert_eq!(on_disk(&path).as_deref(), Some("previous"));
        drop(held);
        storage.flush();
        storage.finish_flush();
        assert_eq!(on_disk(&path).as_deref(), Some("next"));

        // Like the autosave: nobody waits, and the next flush finds out.
        let held = hold(&path);
        storage.set_string("key", "last".to_owned());
        storage.flush();
        let saving = storage.last_save_join_handle.as_ref().unwrap();
        while !saving.is_finished() {
            std::thread::sleep(core::time::Duration::from_millis(5));
        }
        drop(held);
        storage.flush();
        storage.finish_flush();
        assert_eq!(on_disk(&path).as_deref(), Some("last"));
        assert_eq!(dir.file_names(), ["app.ron"]);
    }

    #[test]
    fn a_rename_is_retried_only_while_it_may_pass_and_not_forever() {
        // (failures before it works, whether they may pass) -> attempts, worked
        for (failures, held, attempts, works) in [
            (0, true, 1, true),
            (3, true, 4, true),
            (6, true, 7, true),
            (usize::MAX, true, 7, false),
            (usize::MAX, false, 1, false),
        ] {
            let mut calls = 0;
            let result = retry_while_held(
                || {
                    calls += 1;
                    if calls > failures {
                        Ok(())
                    } else {
                        Err(std::io::Error::other("held"))
                    }
                },
                |_| held,
            );
            assert_eq!((calls, result.is_ok()), (attempts, works), "{failures}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn only_a_file_in_use_is_worth_another_attempt() {
        let dir = TempDir::new("held-errors");
        let file = dir.0.join("app.ron");
        std::fs::write(&file, "{}").unwrap();
        let held = |code, path: &Path| {
            is_held_by_another_program(&std::io::Error::from_raw_os_error(code), path)
        };
        assert!(held(5, &file) && held(32, &file));
        assert!(!held(5, &dir.0), "a folder in the way");
        assert!(!held(112, &file), "the disk is full");
    }

    #[test]
    fn a_file_that_cannot_be_replaced_leaves_no_temporary_file() {
        let dir = TempDir::new("failed-replace");
        let path = dir.0.join("app.ron");
        std::fs::create_dir_all(path.join("in the way")).unwrap();
        replace_file(&path, |writer| Ok(writer.write_all(b"{}")?)).unwrap_err();
        assert_eq!(dir.file_names(), ["app.ron"]);
    }

    #[test]
    fn loading_removes_only_the_old_temporary_files_of_this_storage() {
        let dir = TempDir::new("stale-temp");
        let old = std::time::SystemTime::now() - 2 * STALE_AFTER;
        for (name, modified) in [
            ("app.ron.1.tmp", Some(old)),
            ("app.ron.2.tmp", None),
            ("app.ron.bak.tmp", Some(old)),
            ("other.ron.1.tmp", Some(old)),
        ] {
            let file = std::fs::File::create(dir.0.join(name)).unwrap();
            if let Some(modified) = modified {
                file.set_modified(modified).unwrap();
            }
        }
        FileStorage::from_ron_filepath(dir.0.join("app.ron"));
        assert_eq!(
            dir.file_names(),
            ["app.ron.2.tmp", "app.ron.bak.tmp", "other.ron.1.tmp"]
        );
    }

    fn directories_storage_dir(app_id: &str) -> Option<PathBuf> {
        directories::ProjectDirs::from("", "", app_id)
            .map(|proj_dirs| proj_dirs.data_dir().to_path_buf())
    }

    #[test]
    fn storage_path_matches_directories() {
        use super::storage_dir;
        for app_id in [
            "MyApp", "My App", "my_app", "my-app", "My.App", "my/app", "my:app", r"my\app",
        ] {
            assert_eq!(directories_storage_dir(app_id), storage_dir(app_id));
        }
    }
}
