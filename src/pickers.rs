//! Seletor nativo que nunca bloqueia o frame.
//!
//! Molde: `local-pdf/crates/ui-egui/src/pickers.rs` (lá os comentários
//! explicam o porquê do `AsyncFileDialog`: modal síncrono re-entra no handler
//! do winit e aborta a app). Versão mínima: um seletor por vez,
//! resposta drenada no frame seguinte (`take` junto do `updater.tick`).
//!
//! Backends do rfd 0.17 (defaults): Windows = diálogo nativo; Linux = portal
//! XDG via zbus (Rust puro, fallback Zenity). macOS não é alvo;
//! se um dia for, criar o future na main thread antes de spawnar (ver
//! local-pdf).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use crate::system::Dialog;

/// Escolha pronta, consumida num frame posterior.
pub enum Picked {
    /// Arquivo escolhido num `ask_file`.
    File(PathBuf),
    /// Pasta escolhida num `ask_folder`.
    Folder(PathBuf),
    /// Subtitle file picked in `ask_subtitle` (loaded over the playing video, not added to the playlist).
    Subtitle(PathBuf),
}

/// Seletor em andamento + escolhas prontas.
#[derive(Default)]
pub struct Pickers {
    showing: Arc<AtomicBool>,
    done: Arc<Mutex<Vec<Picked>>>,
}

/// The dialog on screen: it is over when this goes, also when its thread panics or never starts, so the next request
/// can open another one.
struct Showing(Arc<AtomicBool>);

impl Drop for Showing {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

impl Pickers {
    /// Um seletor está aberto (ou a resposta ainda espera o frame)?
    pub fn busy(&self) -> bool {
        self.showing.load(Ordering::SeqCst)
    }

    /// Whether a dialog is open or its answer still waits for the frame: closing the app now would lose it.
    pub fn pending(&self) -> bool {
        self.busy() || !self.done.lock().unwrap_or_else(PoisonError::into_inner).is_empty()
    }

    /// As an open dialog leaves it (tests).
    #[cfg(test)]
    pub fn pretend_open(&self, open: bool) {
        self.showing.store(open, Ordering::SeqCst);
    }

    fn spawn(&self, ctx: &egui::Context, dialog: Dialog, picked: fn(PathBuf) -> Picked) -> bool {
        if self.busy() {
            return false;
        }
        self.showing.store(true, Ordering::SeqCst);
        let showing = Showing(self.showing.clone());
        let done = self.done.clone();
        let ctx = ctx.clone(); // Arc interno: barato; a thread exige 'static
        std::thread::Builder::new()
            .name("file-picker".into())
            .spawn(move || {
                if let Some(path) = crate::system::pick(dialog) {
                    done.lock().unwrap_or_else(PoisonError::into_inner).push(picked(path));
                }
                drop(showing);
                ctx.request_repaint(); // acorda o frame que consome a resposta
            })
            .is_ok()
    }

    /// Pede um arquivo do tipo `name`, com as extensões `exts`; resposta em
    /// [`Self::take`] num frame posterior; cancelamento = silêncio.
    /// `false` = já há um seletor aberto (ou a thread não subiu).
    pub fn ask_file(&self, ctx: &egui::Context, name: &str, exts: &'static [&'static str]) -> bool {
        self.spawn(ctx, Dialog { filter: Some((name.into(), exts)), ..Dialog::default() }, Picked::File)
    }

    /// Asks for a subtitle file (`exts`), starting in the playing video's folder; the answer comes back
    /// as [`Picked::Subtitle`].
    pub fn ask_subtitle(&self, ctx: &egui::Context, name: &str, exts: &'static [&'static str], folder: Option<PathBuf>) -> bool {
        self.spawn(ctx, Dialog { filter: Some((name.into(), exts)), start: folder, ..Dialog::default() }, Picked::Subtitle)
    }

    /// Pede uma pasta; resposta em [`Self::take`]; cancelamento = silêncio.
    pub fn ask_folder(&self, ctx: &egui::Context) -> bool {
        self.spawn(ctx, Dialog { folder: true, ..Dialog::default() }, Picked::Folder)
    }

    /// Escolhas prontas — o frame que consome limpa a fila.
    pub fn take(&self) -> Vec<Picked> {
        std::mem::take(&mut *self.done.lock().unwrap_or_else(PoisonError::into_inner))
    }
}
