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

/// Escolha pronta, consumida num frame posterior.
pub enum Picked {
    /// Arquivo escolhido num `ask_file`.
    File(PathBuf),
    /// Pasta escolhida num `ask_folder`.
    Folder(PathBuf),
    /// Subtitle file picked in `ask_subtitle` (loaded over the playing video, not added to the playlist).
    Subtitle(PathBuf),
}

/// What a dialog asks for, and so which [`Picked`] its answer becomes.
#[derive(Clone, Copy)]
enum Ask {
    File,
    Folder,
    Subtitle,
}

/// Seletor em andamento + escolhas prontas.
#[derive(Default)]
pub struct Pickers {
    showing: Arc<AtomicBool>,
    done: Arc<Mutex<Vec<Picked>>>,
}

impl Pickers {
    /// Um seletor está aberto (ou a resposta ainda espera o frame)?
    pub fn busy(&self) -> bool {
        self.showing.load(Ordering::SeqCst)
    }

    fn spawn(&self, ctx: &egui::Context, dialog: rfd::AsyncFileDialog, ask: Ask) -> bool {
        if self.busy() {
            return false;
        }
        self.showing.store(true, Ordering::SeqCst);
        let showing = self.showing.clone();
        let done = self.done.clone();
        let ctx = ctx.clone(); // Arc interno: barato; a thread exige 'static
        std::thread::Builder::new()
            .name("file-picker".into())
            .spawn(move || {
                let picked = pollster::block_on(async {
                    match ask {
                        Ask::File => dialog.pick_file().await.map(|h| Picked::File(h.path().to_path_buf())),
                        Ask::Subtitle => dialog.pick_file().await.map(|h| Picked::Subtitle(h.path().to_path_buf())),
                        Ask::Folder => dialog.pick_folder().await.map(|h| Picked::Folder(h.path().to_path_buf())),
                    }
                });
                if let Some(p) = picked {
                    done.lock().unwrap_or_else(PoisonError::into_inner).push(p);
                }
                showing.store(false, Ordering::SeqCst);
                ctx.request_repaint(); // acorda o frame que consome a resposta
            })
            .is_ok()
    }

    /// Pede um arquivo (filtros opcionais `(nome, [ext])`); resposta em
    /// [`Self::take`] num frame posterior; cancelamento = silêncio.
    /// `false` = já há um seletor aberto (ou a thread não subiu).
    pub fn ask_file(&self, ctx: &egui::Context, filters: &[(&str, &[&str])]) -> bool {
        let mut dialog = rfd::AsyncFileDialog::new();
        for (name, exts) in filters {
            dialog = dialog.add_filter(*name, exts);
        }
        self.spawn(ctx, dialog, Ask::File)
    }

    /// Asks for a subtitle file (`exts`), starting in the playing video's folder; the answer comes back
    /// as [`Picked::Subtitle`].
    pub fn ask_subtitle(&self, ctx: &egui::Context, name: &str, exts: &[&str], folder: Option<&std::path::Path>) -> bool {
        let mut dialog = rfd::AsyncFileDialog::new().add_filter(name, exts);
        if let Some(folder) = folder {
            dialog = dialog.set_directory(folder);
        }
        self.spawn(ctx, dialog, Ask::Subtitle)
    }

    /// Pede uma pasta; resposta em [`Self::take`]; cancelamento = silêncio.
    pub fn ask_folder(&self, ctx: &egui::Context) -> bool {
        self.spawn(ctx, rfd::AsyncFileDialog::new(), Ask::Folder)
    }

    /// Escolhas prontas — o frame que consome limpa a fila.
    pub fn take(&self) -> Vec<Picked> {
        std::mem::take(&mut *self.done.lock().unwrap_or_else(PoisonError::into_inner))
    }
}
