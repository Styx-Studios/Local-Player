//! An app that finds no graphics, on any computer: its own adapter selector refuses every adapter,
//! so both starts fail, the record is written and the person is told, through the real `Launch` and
//! the real eframe. For trying by hand what a release build does, with no console behind it:
//!
//! ```text
//! cargo build --release -p craft-platform --features eframe --example no_graphics
//! no_graphics.exe C:\some\folder\graphics.log [--automated]
//! ```
//!
//! Expected: exit code 1, no window, and the message in a box (opened from the Explorer, with the
//! path in a shortcut), in the file or pipe stderr goes to, or on a lost stderr with `--automated`. The
//! record also has the answer about the OpenGL driver, tried in a copy of this program, and its time.
//! The copy by itself prints its answer: `no_graphics.exe --probe-opengl-driver | more`.

#![windows_subsystem = "windows"]

use craft_platform::graphics::{Launch, answer_opengl_probe};
use eframe::{NativeOptions, egui, egui_wgpu::WgpuSetup};
use std::{path::PathBuf, process::ExitCode, sync::Arc};

fn main() -> ExitCode {
    let opengl = answer_opengl_probe();
    let (flags, paths): (Vec<_>, Vec<_>) = std::env::args_os().skip(1).partition(|argument| argument == "--automated");
    let mut options = NativeOptions { viewport: egui::ViewportBuilder::default().with_title("No Graphics"), ..Default::default() };
    if let WgpuSetup::CreateNew(create) = &mut options.wgpu_options.wgpu_setup {
        create.native_adapter_selector = Some(Arc::new(|adapters, _| Err(format!("this example refuses the {} adapters found", adapters.len()))));
    }
    Launch::new("no-graphics")
        .automated(!flags.is_empty())
        .probe_opengl(opengl)
        .record_in(paths.into_iter().next().map(PathBuf::from))
        .run_to_exit_code(options, Box::new(|_| Err("the app was created: this example proves nothing".into())))
}
