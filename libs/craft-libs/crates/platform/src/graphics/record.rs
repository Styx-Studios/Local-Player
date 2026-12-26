//! A small file with what one start of the app did about graphics, for an app with no logger: a
//! driver that takes the process down leaves the last line written.

use super::{
    Basis,
    launch::Configured,
    notice::{names, shortened},
};
use eframe::wgpu::{AdapterInfo, Backends, Dx12Compiler};
use std::{
    cell::Cell,
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};

/// The record of this start. Without a path, or once a write fails, it writes nothing: it never
/// stops the app from opening.
#[derive(Debug)]
pub(super) struct Record {
    path: Option<PathBuf>,
    lost: Cell<bool>,
}

impl Record {
    /// Starts the file at `path` over, the folder too if it isn't there yet.
    pub fn start(path: Option<PathBuf>, app_name: &str) -> Self {
        let record = Self { path, lost: Cell::new(false) };
        record.write(|path| {
            if let Some(folder) = path.parent() {
                fs::create_dir_all(folder)?;
            }
            fs::write(path, format!("Graphics of {app_name} ({} {})\n", std::env::consts::OS, std::env::consts::ARCH))
        });
        record
    }

    /// Adds a line. It is in the file when this returns.
    pub fn line(&self, text: &str) {
        // Opened and closed each time: a second copy of the app may start the file over meanwhile.
        self.write(|path| writeln!(OpenOptions::new().append(true).open(path)?, "{}", shortened(text, 1000)));
    }

    fn write(&self, write: impl FnOnce(&Path) -> io::Result<()>) {
        if let Some(path) = self.path()
            && let Err(why) = write(path)
        {
            log::warn!("graphics: this start has no record: {why}");
            self.lost.set(true);
        }
    }

    /// Where the record is, if it is anywhere.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref().filter(|_| !self.lost.get())
    }
}

/// The start `number`, on `backends`; `without` is the adapter of theirs that it passes over.
pub(super) fn start(number: usize, backends: Backends, without: Option<&AdapterInfo>) -> String {
    let without = without.map(|info| format!(", without {}", adapter(info))).unwrap_or_default();
    format!("Start {number}: {}{without}", names(backends))
}

/// `info` in one line: the name, the backend, the kind and the driver of the card, nothing else.
pub(super) fn adapter(info: &AdapterInfo) -> String {
    let driver = [&info.driver, &info.driver_info].map(|part| part.trim()).into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" ");
    let driver = if driver.is_empty() { driver } else { format!(", driver {driver}") };
    format!("{} ({}, {:?}{driver})", info.name, names(info.backend.into()), info.device_type)
}

/// The `backends` of the window's instance, and what they were chosen from.
pub(super) fn chosen(Configured { choice, chosen_by_user }: &Configured, backends: Backends) -> String {
    let from = match choice.as_ref().map(|choice| &choice.basis) {
        // Nobody chose here.
        _ if backends.is_empty() => return names(backends),
        _ if *chosen_by_user => "WGPU_BACKEND chose",
        None => "eframe's default",
        Some(basis) => from(basis),
    };
    format!("{} ({from})", names(backends))
}

fn from(basis: &Basis) -> &'static str {
    match basis {
        Basis::Override => "WGPU_BACKEND chose",
        Basis::NoDx12Graphics => "32-bit build",
        Basis::Probed(found) if found.is_empty() => "DirectX 12 listed no adapter, not even WARP",
        Basis::Probed(_) => "from what DirectX 12 has here",
    }
}

/// The DirectX 12 shader compiler, without the path `WGPU_DX12_COMPILER` may have.
pub(super) fn compiler(compiler: &Dx12Compiler) -> &'static str {
    match compiler {
        Dx12Compiler::Fxc => "FXC",
        Dx12Compiler::Auto => "automatic",
        _ => "DXC",
    }
}
