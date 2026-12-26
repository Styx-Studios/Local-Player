//! Craft suite patch (S2): the end of the user's session through each real renderer.
//!
//! From the system's message to the file on disk, with a renderer that has its window and its
//! painter, but that is never asked to paint: the first frame is what shows the window.
//!
//! No session is ended: another thread of a child process sends the messages, with
//! `SendMessageW`, to the hidden window that process created, and to nothing else.

use std::{path::PathBuf, sync::Arc, time::Duration};

use egui::ViewportId;
use egui_winit::{WindowGeometry, WindowSettings};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GWL_STYLE, GetWindowLongPtrW, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetWindowLongPtrW,
    SetWindowPos, WM_ENDSESSION, WM_QUERYENDSESSION, WS_MINIMIZE,
};
use winit::{
    event_loop::{ActiveEventLoop, EventLoop},
    platform::windows::EventLoopBuilderExtWindows as _,
    window::{Window, WindowId},
};

use super::{
    WinitAppWrapper,
    tests::{SESSION_END_REACHED_THE_APP, passes_in_a_child_process},
};
use crate::{
    epi::{self, SessionEnding, Storage as _},
    native::{
        file_storage::FileStorage,
        winit_integration::{EventResult, PassMode, UserEvent, WinitApp},
    },
};

const WORK_KEY: &str = "work";

#[derive(Default)]
struct Work(String);

impl epi::App for Work {
    fn ui(&mut self, _: &mut egui::Ui, _: &mut epi::Frame) {
        panic!("a frame would show the window");
    }

    fn on_session_end(&mut self, ending: &SessionEnding) {
        self.0 = format!("{:?}", ending.phase);
    }

    fn save(&mut self, storage: &mut dyn epi::Storage) {
        storage.set_string(WORK_KEY, self.0.clone());
    }
}

/// A renderer that opens its window, and from then on only hears of the session's end.
struct Unpainted<T> {
    renderer: T,
    file: PathBuf,
}

impl<T: WinitApp> WinitApp for Unpainted<T> {
    fn session_ending(&mut self, ending: &SessionEnding) {
        self.renderer.session_ending(ending);
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) -> crate::Result<EventResult> {
        self.renderer.resumed(event_loop)?;
        let window = self
            .renderer
            .window_id_from_viewport_id(ViewportId::ROOT)
            .and_then(|id| self.renderer.window(id))
            .unwrap();
        end_the_session(window, self.file.clone());
        Ok(EventResult::Wait)
    }

    fn egui_ctx(&self) -> Option<&egui::Context> {
        self.renderer.egui_ctx()
    }

    fn window(&self, window_id: WindowId) -> Option<Arc<Window>> {
        self.renderer.window(window_id)
    }

    fn window_id_from_viewport_id(&self, id: ViewportId) -> Option<WindowId> {
        self.renderer.window_id_from_viewport_id(id)
    }

    fn save(&mut self) {
        panic!("only the end of the session saves here");
    }

    fn save_and_destroy(&mut self) {
        panic!("the end of the session is not a close");
    }

    fn run_ui_and_paint(
        &mut self,
        _: &ActiveEventLoop,
        _: WindowId,
        _: PassMode,
    ) -> crate::Result<EventResult> {
        Ok(EventResult::Wait)
    }

    fn suspended(&mut self, _: &ActiveEventLoop) -> crate::Result<EventResult> {
        Ok(EventResult::Wait)
    }

    fn device_event(
        &mut self,
        _: &ActiveEventLoop,
        _: winit::event::DeviceId,
        _: winit::event::DeviceEvent,
    ) -> crate::Result<EventResult> {
        Ok(EventResult::Wait)
    }

    fn window_event(
        &mut self,
        _: &ActiveEventLoop,
        _: WindowId,
        _: winit::event::WindowEvent,
    ) -> crate::Result<EventResult> {
        Ok(EventResult::Wait)
    }

    #[cfg(feature = "accesskit")]
    fn on_accesskit_event(
        &mut self,
        _: egui_winit::accesskit_winit::Event,
    ) -> crate::Result<EventResult> {
        Ok(EventResult::Wait)
    }
}

/// What a new process would find if this one were killed now: the work and the window's geometry.
fn on_disk(file: &PathBuf) -> (Option<String>, Option<String>) {
    let storage = FileStorage::from_ron_filepath(file);
    let window: Option<WindowSettings> =
        epi::get_value(&storage, crate::native::epi_integration::STORAGE_WINDOW_KEY);
    (
        storage.get_string(WORK_KEY),
        window.map(|settings| format!("{:?}", settings.normal_geometry())),
    )
}

/// Leaves our hidden window as Windows leaves a minimized one: far off-screen, with no room inside.
///
/// Really minimizing it would show its button in the taskbar.
#[expect(unsafe_code)]
fn minimize_without_showing(window: &Window) {
    let hwnd = u64::from(window.id()) as usize as _;
    // SAFETY: the hidden window of this process, which lives until the process exits. Neither call
    // takes a pointer of ours.
    let moved = unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        SetWindowLongPtrW(hwnd, GWL_STYLE, style | WS_MINIMIZE as isize);
        let flags = SWP_NOACTIVATE | SWP_NOZORDER;
        SetWindowPos(hwnd, std::ptr::null_mut(), -32000, -32000, 160, 28, flags)
    };
    assert_ne!(moved, 0);
    assert_eq!(window.is_minimized(), Some(true));
}

#[expect(unsafe_code)]
fn end_the_session(window: Arc<Window>, file: PathBuf) {
    assert_eq!(window.is_visible(), Some(false), "it must stay hidden");
    window.set_outer_position(winit::dpi::PhysicalPosition::new(123, 87));
    // The egui zoom factor is 1.
    let geometry = format!("{:?}", WindowGeometry::from_window(1.0, &window));
    assert!(geometry.contains("[123.0 87.0]"), "{geometry}");
    let hwnd = u64::from(window.id()) as usize;
    assert_ne!(hwnd, 0);

    std::thread::spawn(move || {
        let mut seen = Vec::new();
        for (msg, wparam) in [(WM_QUERYENDSESSION, 0), (WM_ENDSESSION, 1)] {
            // SAFETY: the hidden window of this process, which lives until the process exits.
            // These messages carry no pointers.
            let answer = unsafe { SendMessageW(hwnd as _, msg, wparam, 0) };
            seen.push((answer, on_disk(&file)));
            // The next save must keep the geometry of the restored window.
            minimize_without_showing(&window);
        }
        let saved = |phase: &str| (Some(phase.to_owned()), Some(geometry.clone()));
        let hidden = window.is_visible() == Some(false);
        let ok = hidden && seen == [(1, saved("Query")), (0, saved("Ending"))];
        eprintln!("hidden: {hidden}; answers, and what was on disk by then: {seen:?}");
        if ok {
            println!("{SESSION_END_REACHED_THE_APP}");
        }
        std::process::exit(i32::from(!ok));
    });
}

/// Runs a renderer in this child process, which [`end_the_session`] ends. Returns only if the
/// renderer could not start.
fn run_child<T: WinitApp>(
    renderer: impl FnOnce(&EventLoop<UserEvent>, epi::NativeOptions, epi::AppCreator<'static>) -> T,
) -> crate::Error {
    // Should the parent die before it can stop this process.
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(20));
        std::process::abort();
    });
    let event_loop = EventLoop::with_user_event()
        .with_any_thread(true)
        .build()
        .unwrap();
    let file = std::env::var_os(FILE).unwrap().into();
    let options = epi::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([320.0, 240.0])
            .with_visible(false)
            .with_active(false)
            .with_taskbar(false),
        persistence_path: Some(PathBuf::clone(&file)),
        ..Default::default()
    };
    let renderer = renderer(
        &event_loop,
        options,
        Box::new(|_| Ok(Box::<Work>::default())),
    );
    let mut app = WinitAppWrapper::new(Unpainted { renderer, file }, true);
    event_loop.run_app(&mut app).unwrap();
    app.return_result.unwrap_err()
}

/// Tells the child which file to save to.
const FILE: &str = "EFRAME_SESSION_END_TEST_FILE";

/// A folder of the test's own, removed on every way out.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("eframe-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

/// [`passes_in_a_child_process`], with a file to save to. The folder is this process's: the child
/// ends without unwinding, and could not remove one.
fn saves_in_a_child_process(name: &str, child: impl FnOnce()) -> String {
    if std::env::var_os(FILE).is_some() {
        return passes_in_a_child_process(&[], child);
    }
    let dir = TempDir::new(name);
    passes_in_a_child_process(&[(FILE, dir.0.join("app.ron").as_os_str())], child)
}

#[cfg(feature = "wgpu_no_default_features")]
#[test]
fn the_wgpu_renderer_saves_its_window_and_app_to_disk() {
    saves_in_a_child_process("wgpu", || {
        let err = run_child(|event_loop, mut options, creator| {
            // The software adapter that comes with Windows: the same with and without a GPU.
            let mut setup = egui_wgpu::WgpuSetupCreateNew::without_display_handle();
            setup.instance_descriptor.backends = egui_wgpu::wgpu::Backends::DX12;
            setup.instance_descriptor.flags = egui_wgpu::wgpu::InstanceFlags::empty();
            setup.native_adapter_selector = Some(Arc::new(|adapters, _| {
                adapters
                    .iter()
                    .find(|adapter| {
                        adapter.get_info().device_type == egui_wgpu::wgpu::DeviceType::Cpu
                    })
                    .cloned()
                    .ok_or_else(|| format!("no software adapter in {adapters:?}"))
            }));
            options.wgpu_options.wgpu_setup = setup.into();
            crate::native::wgpu_integration::WgpuWinitApp::new(
                event_loop, "test", options, None, creator,
            )
        });
        panic!("{err}");
    });
}

/// Needs an OpenGL driver, which a machine without a GPU (the CI) does not have: there it says so
/// and proves nothing.
#[cfg(feature = "glow")]
#[test]
fn the_glow_renderer_saves_its_window_and_app_to_disk() {
    const NO_OPENGL: &str = "no OpenGL here";

    let output = saves_in_a_child_process("glow", || {
        let err = run_child(|event_loop, options, creator| {
            crate::native::glow_integration::GlowWinitApp::new(
                event_loop, "test", options, None, creator,
            )
        });
        match err {
            crate::Error::Glutin(_)
            | crate::Error::NoGlutinConfigs(..)
            | crate::Error::OpenGL(_) => {
                println!("{NO_OPENGL}: {err}\n{SESSION_END_REACHED_THE_APP}");
            }
            err => panic!("{err}"),
        }
    });
    if let Some(reason) = output.lines().find(|line| line.contains(NO_OPENGL)) {
        // Not `eprintln!`, which the test harness hides when the test passes.
        use std::io::Write as _;
        writeln!(std::io::stderr(), "NOT TESTED, the glow renderer: {reason}").unwrap();
    }
}
