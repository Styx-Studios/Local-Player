//! The small JSON files of the settings folder, which more than one window of the app may have open, and which a newer
//! version may have written.
//!
//! [`update`] is the only way any of them is written: it reads the file again, changes in it only what the window
//! changed, and replaces it whole, one window at a time. What another window saved and what this version doesn't know
//! stay as they are.

use std::fs::{self, File, TryLockError};
use std::io::{Error, ErrorKind, Result};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Map, Value};

use crate::files::{self, Care};

pub type Fields = Map<String, Value>;

/// What a file holds.
pub enum OnDisk {
    Nothing,
    Object(Fields),
    /// Something that is not a JSON object.
    Unreadable,
}

pub fn read(path: &Path) -> Result<OnDisk> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(OnDisk::Nothing),
        Err(e) => return Err(e),
    };
    Ok(serde_json::from_slice(&bytes).map_or(OnDisk::Unreadable, OnDisk::Object))
}

/// The fields of the file; none when there is no file or it cannot be understood.
pub fn fields(path: &Path) -> Fields {
    match read(path) {
        Ok(OnDisk::Object(fields)) => fields,
        Ok(OnDisk::Nothing | OnDisk::Unreadable) => Fields::new(),
        Err(e) => {
            say!("local-player-rs: {}: {e}", path.display());
            Fields::new()
        }
    }
}

/// How long a save waits for another window that is saving. (Windows gives an app some 5 seconds when the session ends,
/// for all of its files.)
const LOCK_WAIT: Duration = Duration::from_millis(500);

/// Changes the file at `path` with `edit`, which gets its fields as they are now and whether the file is new, and
/// returns what was written. A file that can't be understood is copied to `<name>.unreadable.json` before it is written
/// over, and one that can't be read is left alone.
pub fn update(path: &Path, care: Care, edit: impl FnOnce(&mut Fields, bool)) -> Result<Fields> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    let _saving = lock(path, care)?;
    let on_disk = match read(path)? {
        OnDisk::Object(fields) => Some(fields),
        OnDisk::Nothing => None,
        OnDisk::Unreadable => {
            fs::copy(path, path.with_extension("unreadable.json"))?;
            None
        }
    };
    let new = on_disk.is_none();
    let mut fields = on_disk.unwrap_or_default();
    edit(&mut fields, new);
    let text = serde_json::to_string_pretty(&fields)?;
    files::replace(path, care, |to| fs::write(to, text))?;
    Ok(fields)
}

/// One window at a time between reading the file and writing it. The system lets go of the lock with its holder, also
/// after a crash. `None` where the folder's file system has no locks: better to save without one.
fn lock(path: &Path, care: Care) -> Result<Option<File>> {
    let file = File::options().create(true).write(true).truncate(false).open(path.with_extension("lock"))?;
    let started = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(Some(file)),
            Err(TryLockError::Error(_)) => return Ok(None),
            Err(TryLockError::WouldBlock) if care == Care::Sure && started.elapsed() < LOCK_WAIT => std::thread::sleep(Duration::from_millis(10)),
            Err(TryLockError::WouldBlock) => return Err(Error::new(ErrorKind::TimedOut, files::SETTINGS_BUSY)),
        }
    }
}

/// Choices kept as the fields of one file.
pub trait Choices: Clone + PartialEq {
    /// Each choice on its own: one that is missing, or that isn't written as this version writes it, is the default.
    fn from_fields(fields: &Fields) -> Self;

    /// Each choice under its name in the file.
    fn fields(&self) -> Vec<(&'static str, Value)>;

    /// The name that an older version gave to the choice `name`: it leaves the file when the choice changes.
    fn old_name(_name: &str) -> Option<&'static str> {
        None
    }
}

/// A file of [`Choices`], and what this window last read from it or wrote to it.
#[derive(Debug)]
pub struct Store<T> {
    file: PathBuf,
    saved: T,
}

impl<T: Choices> Store<T> {
    pub fn open(file: PathBuf) -> Self {
        Self { saved: T::from_fields(&fields(&file)), file }
    }

    /// A file whose choices are `saved` (tests).
    #[cfg(test)]
    pub fn with(file: PathBuf, saved: T) -> Self {
        Self { file, saved }
    }

    #[cfg(test)]
    pub fn file(&self) -> &Path {
        &self.file
    }

    pub fn saved(&self) -> &T {
        &self.saved
    }

    /// Whether `now` has a choice that is not in the file yet.
    pub fn is_pending(&self, now: &T) -> bool {
        self.saved != *now
    }

    /// Writes the choices of `now` that changed in this window, and all of them into a new file. After an error
    /// everything is still pending: the next save tries it again.
    pub fn save(&mut self, now: &T) -> Result<()> {
        if !self.is_pending(now) {
            return Ok(());
        }
        let before = self.saved.fields();
        update(&self.file, Care::Sure, |fields, new| {
            for ((name, ours), (_, before)) in now.fields().into_iter().zip(before) {
                if new || ours != before {
                    if let Some(old) = T::old_name(name) {
                        fields.remove(old);
                    }
                    fields.insert(name.into(), ours);
                }
            }
        })?;
        self.saved = now.clone();
        Ok(())
    }
}
