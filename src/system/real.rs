//! The system itself. Not compiled in the tests (see `system.rs`).

use std::path::PathBuf;
use std::sync::Arc;

use craft_update::updater::Updater;

use super::Dialog;
use crate::engine::PlayerEngine;
use crate::metrics::Metrics;

/// The app's settings folder.
pub fn settings_folder() -> PathBuf {
    super::settings_under(std::env::var_os("APPDATA"), std::env::var_os("XDG_CONFIG_HOME"), std::env::var_os("HOME"))
}

/// The folder of the session logs.
pub fn log_folder() -> Option<PathBuf> {
    super::logs_under(std::env::var_os("APPDATA"), std::env::var_os("XDG_DATA_HOME"), std::env::var_os("HOME"))
}

/// The CSV that `LOCALPLAYER_STATS` asks for: the file it names, or, with `1`, one in the temporary folder.
pub fn stats_file() -> Option<PathBuf> {
    let asked = std::env::var_os("LOCALPLAYER_STATS")?;
    match asked.to_str().map(str::trim) {
        Some("" | "0") => None,
        Some("1") => Some(std::env::temp_dir().join(format!("localplayer-stats-{}.csv", std::process::id()))),
        Some(path) => Some(PathBuf::from(path)),
        None => Some(PathBuf::from(asked)),
    }
}

/// The updater of the app: GitHub, and the person's folder of downloads with its `window.lock`.
pub fn updater() -> Updater {
    Updater::new(&crate::APP, crate::CURRENT_VERSION)
}

/// The engine, in its own thread, playing on the default sound output.
pub fn engine(metrics: Arc<Metrics>) -> PlayerEngine {
    PlayerEngine::new(metrics)
}

/// hwdec como primeira opção: registra o decoder de hardware do sistema na frente dos pure-Rust do hub (Windows: Media
/// Foundation + DXVA; Linux: VA-API e NVDEC). Chamado no arranque, antes de qualquer mídia abrir, inclusive
/// `--probe`/`--bench`. Devolve o que achou, para o log.
///
/// Streams que o decoder de hardware recusa (codec/perfil/bit depth/tamanho, sem GPU/driver, switch off) e falhas no
/// meio do stream caem no decoder SW sem o chamador saber (`HybridDecoder`); nada fica indecodificável. macOS: sem
/// efeito até a fase da plataforma (o SW é a fundação).
pub fn register_hardware_decoders() -> String {
    format!("{:?}", filmcraft_hwdec::register())
}

/// O que dá para afirmar sobre o hwdec antes de abrir um decoder: a família e o
/// bit depth do stream e o backend existir (Windows: o MFT e o perfil DXVA na
/// GPU; Linux: o driver VA-API aceitar uma configuração, ou o NVDEC registrado).
/// "Provável" de propósito: o perfil/tamanho exatos ainda têm a palavra final na
/// abertura.
pub fn hardware_decoding(codec: &str, width: u32, height: u32, pixel_format: &str) -> String {
    let p = filmcraft_hwdec::probe(codec, width, height, pixel_format);
    match p.choice {
        filmcraft_hwdec::Choice::Hardware => format!("provável ({})", p.reason),
        filmcraft_hwdec::Choice::Software => format!("não ({})", p.reason),
    }
}

/// Shows a native dialog and waits for its answer (in the thread of `pickers.rs`); `None` when it was cancelled.
pub fn pick(asked: Dialog) -> Option<PathBuf> {
    let mut dialog = rfd::AsyncFileDialog::new();
    if let Some((name, extensions)) = asked.filter {
        dialog = dialog.add_filter(name, extensions);
    }
    if let Some(start) = asked.start {
        dialog = dialog.set_directory(start);
    }
    let picked = if asked.folder { pollster::block_on(dialog.pick_folder()) } else { pollster::block_on(dialog.pick_file()) };
    picked.map(|picked| picked.path().to_path_buf())
}

/// Opens `address`, a release's page, in the browser.
#[cfg(windows)]
pub fn open(address: &str) -> Result<(), String> {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{HSTRING, PCWSTR};
    let verb = HSTRING::from("open");
    let file = HSTRING::from(address);
    // SAFETY: the two strings end in a NUL and outlive the call; the other pointers may be null.
    // It passes this process's environment on: `main` took the control token out of it. Above 32 means that it
    // started.
    let res = unsafe { ShellExecuteW(None, PCWSTR(verb.as_ptr()), PCWSTR(file.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
    if res.0 as usize <= 32 {
        return Err(format!("{address}: ShellExecute {}", res.0 as usize));
    }
    Ok(())
}

/// Opens `address`, a release's page, in the browser.
#[cfg(not(windows))]
pub fn open(address: &str) -> Result<(), String> {
    // The control token never goes to the opener (`main` already took it out of the environment).
    std::process::Command::new("xdg-open")
        .arg(address)
        .env_remove("LOCALPLAYER_CONTROL_TOKEN")
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("{address}: xdg-open: {e}"))
}
