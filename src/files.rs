//! Writing a file whole or not at all.

use std::fs::{self, File};
use std::io::{Error, ErrorKind, Result};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

// What the errors say when it is not the system that speaks. The interface shows them through `i18n::tr_text`.
pub const NOT_REPLACED: &str = "the file is in use by another program, or there is no permission to write here; it was left as it was";
pub const READ_ONLY: &str = "the file is read-only";
pub const SETTINGS_BUSY: &str = "another window is writing the settings";

/// The waits between the tries at a file that another program holds for a moment (an antivirus, an indexer).
const WAITS: [Duration; 2] = [Duration::from_millis(50), Duration::from_millis(150)];

/// How much a save waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Care {
    /// For the disk to have the bytes, and for whoever has the file open for a moment.
    Sure,
    /// For nothing: the file is still written whole or not at all, and the next save does what this one could not. It
    /// is for what is saved every few seconds on the thread that draws the video, where a flush of a slow disk is a
    /// frame that comes late. After a power cut the file may be the one of some seconds before, or be lost.
    Quick,
}

/// Writes `path` through a temporary file in the same folder, which takes its place only once it is whole (and, with
/// [`Care::Sure`], on the disk): a failure halfway leaves the file that was there as it was, and no other. `write` gets
/// the temporary path.
pub fn replace(path: &Path, care: Care, write: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    // Through a link, the file it names is written, not the link.
    let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    // A rename would pass over the protection of the file, depending on the system.
    if fs::metadata(&path).is_ok_and(|file| file.permissions().readonly()) {
        return Err(Error::new(ErrorKind::PermissionDenied, READ_ONLY));
    }
    let count = COUNT.fetch_add(1, Ordering::Relaxed);
    let temporary = path.with_file_name(format!(".local-player-{}-{count}.tmp", std::process::id()));
    let written = write(&temporary)
        .and_then(|()| if care == Care::Sure { File::options().write(true).open(&temporary)?.sync_all() } else { Ok(()) })
        .and_then(|()| rename(&temporary, &path, if care == Care::Sure { &WAITS } else { &[] }, std::thread::sleep));
    if written.is_err()
        && let Err(left) = fs::remove_file(&temporary)
        && left.kind() != ErrorKind::NotFound
    {
        say!("local-player-rs: {} was left behind: {left}", temporary.display());
    }
    written
}

/// [`fs::rename`], tried again after each of `waits` while another program has one of the two files open: Windows
/// refuses it then.
fn rename(from: &Path, to: &Path, waits: &[Duration], mut wait: impl FnMut(Duration)) -> Result<()> {
    for &pause in waits {
        match fs::rename(from, to) {
            Err(e) if is_held(&e, to) => wait(pause),
            done => return done,
        }
    }
    fs::rename(from, to).map_err(|e| if is_held(&e, to) { Error::new(ErrorKind::PermissionDenied, NOT_REPLACED) } else { e })
}

/// Whether this may be a file open elsewhere: Windows says access denied, as it does without the permission to write,
/// or a sharing violation. (Over a folder the access is denied as well, and waiting changes nothing.)
fn is_held(e: &Error, to: &Path) -> bool {
    const ERROR_SHARING_VIOLATION: i32 = 32;
    cfg!(windows) && (e.kind() == ErrorKind::PermissionDenied || e.raw_os_error() == Some(ERROR_SHARING_VIOLATION)) && !to.is_dir()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(folder: &Path) -> Vec<String> {
        fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn a_failure_halfway_leaves_the_file_that_was_there_and_nothing_else() {
        let folder = crate::scratch::folder("replace");
        let file = folder.join("a.txt");
        replace(&file, Care::Sure, |to| fs::write(to, "first")).unwrap();
        let failed = replace(&file, Care::Sure, |to| {
            fs::write(to, "sec")?;
            Err(Error::other("the disk is full"))
        });
        assert!(failed.unwrap_err().to_string().contains("the disk is full"));
        assert_eq!(fs::read_to_string(&file).unwrap(), "first");
        assert_eq!(names(&folder), ["a.txt"]);
        replace(&file, Care::Sure, |to| fs::write(to, "second")).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "second");
        assert_eq!(names(&folder), ["a.txt"]);
    }

    /// The file is another one, and not the same written over: whoever has the old one by another name keeps it whole.
    #[test]
    fn the_old_file_is_never_written_into() {
        let folder = crate::scratch::folder("whole");
        let (file, second_name) = (folder.join("a.txt"), folder.join("b.txt"));
        for care in [Care::Sure, Care::Quick] {
            fs::write(&file, "old").unwrap();
            fs::hard_link(&file, &second_name).unwrap();
            replace(&file, care, |to| fs::write(to, "new")).unwrap();
            assert_eq!((fs::read_to_string(&file).unwrap().as_str(), fs::read_to_string(&second_name).unwrap().as_str()), ("new", "old"));
            fs::remove_file(&second_name).unwrap();
        }
    }

    #[test]
    fn a_read_only_file_is_not_replaced() {
        let folder = crate::scratch::folder("read-only");
        let file = folder.join("a.txt");
        fs::write(&file, "kept").unwrap();
        let writable = fs::metadata(&file).unwrap().permissions();
        let mut read_only = writable.clone();
        read_only.set_readonly(true);
        fs::set_permissions(&file, read_only).unwrap();
        let refused = replace(&file, Care::Sure, |to| fs::write(to, "new"));
        fs::set_permissions(&file, writable).unwrap();
        assert_eq!(refused.unwrap_err().kind(), ErrorKind::PermissionDenied);
        assert_eq!(fs::read_to_string(&file).unwrap(), "kept");
        assert_eq!(names(&folder), ["a.txt"]);
    }

    /// A file open in another program is waited for; when it stays open, it keeps its content, the error says why, and
    /// no temporary file is left.
    #[cfg(windows)]
    #[test]
    fn a_file_open_elsewhere_is_replaced_when_it_is_let_go() {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        let folder = crate::scratch::folder("held");
        let (file, new) = (folder.join("a.txt"), folder.join("new.txt"));
        fs::write(&file, "old").unwrap();
        let hold = || File::options().read(true).share_mode(FILE_SHARE_READ).open(&file).unwrap();

        let held = hold();
        for care in [Care::Sure, Care::Quick] {
            let started = std::time::Instant::now();
            let refused = replace(&file, care, |to| fs::write(to, "new")).unwrap_err();
            assert_eq!((refused.kind(), refused.to_string().as_str()), (ErrorKind::PermissionDenied, NOT_REPLACED));
            assert_eq!(started.elapsed() >= WAITS.iter().sum(), care == Care::Sure, "{care:?}");
        }
        drop(held);
        assert_eq!(fs::read_to_string(&file).unwrap(), "old");
        assert_eq!(names(&folder), ["a.txt"]);

        fs::write(&new, "new").unwrap();
        let mut held = Some(hold());
        let mut waited = 0;
        rename(&new, &file, &WAITS, |_| {
            waited += 1;
            if waited == 2 {
                drop(held.take());
            }
        })
        .unwrap();
        assert_eq!((waited, fs::read_to_string(&file).unwrap().as_str()), (2, "new"));
    }

    /// What this module says is in both catalogs.
    #[test]
    fn every_message_is_translated() {
        for code in ["pt-br", "es"] {
            crate::i18n::set_language(code);
            for text in [NOT_REPLACED, READ_ONLY, SETTINGS_BUSY] {
                assert_ne!(crate::i18n::tr_text(text), text, "{code}");
            }
        }
        crate::i18n::set_language("en");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_stays_a_link() {
        let folder = crate::scratch::folder("link");
        let (file, link) = (folder.join("a.txt"), folder.join("link.txt"));
        fs::write(&file, "old").unwrap();
        std::os::unix::fs::symlink(&file, &link).unwrap();
        replace(&link, Care::Sure, |to| fs::write(to, "new")).unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(fs::read_to_string(&file).unwrap(), "new");
    }
}
