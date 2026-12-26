//! Opening the window: the backends, eframe, and a second start on other graphics when the first finds
//! none to draw with.

use super::{
    Basis, Choice, Dx12Adapter, Platform, configure_build, env,
    notice::{self, FailureText},
    opengl::{Answer, OpenGlProbe},
    order,
    probe::find_dx12,
    record::{self, Record},
    set_backends, stderr,
};
use eframe::{
    AppCreator, Error, NativeOptions,
    egui::ViewportBuilder,
    egui_wgpu::{WgpuError, WgpuSetup},
    wgpu::{AdapterInfo, Backends, DeviceType, Dx12Compiler, Instance},
};
use std::{cell::RefCell, io::Write, path::PathBuf, process::ExitCode, rc::Rc, sync::Arc, time::Instant};

/// Opens the app's window, in the place of [`configure`](super::configure) and `eframe::run_native`:
///
/// ```no_run
/// # fn app(options: eframe::NativeOptions, creator: eframe::AppCreator<'_>) -> eframe::Result {
/// craft_platform::graphics::Launch::new("Local App").run(options, creator)
/// # }
/// ```
///
/// A start that fails with a graphics error before the app exists is tried once more, on what is left:
/// after DirectX 12 on a GPU, another GPU of DirectX 12, OpenGL's or else WARP; after OpenGL, DirectX 12;
/// after both, WARP.
/// When that fails too, the person is told: on stderr, or in a message box on Windows when stderr goes
/// nowhere, as for an app opened from the desktop. The error is returned in every case, for the exit
/// code; any other error comes back as `run_native` returns it, unsaid.
#[derive(Clone, Debug)]
#[must_use = "`run` opens the window"]
pub struct Launch {
    app_name: String,
    automated: bool,
    text: FailureText,
    record: Option<PathBuf>,
    opengl: Option<OpenGlProbe>,
}

impl Launch {
    /// `app_name` is `eframe::run_native`'s: eframe keeps the app's state under it.
    pub fn new(app_name: impl Into<String>) -> Self {
        Self { app_name: app_name.into(), automated: false, text: FailureText::default(), record: None, opengl: None }
    }

    /// Whether a program opened the app and drives it (a control channel): it reads stderr and the
    /// exit code, and nobody is there to close a message box. A terminal, a file or a pipe under
    /// stderr has the same effect, and `run` sees it by itself: this is for a program that gives the
    /// app no stderr.
    pub fn automated(mut self, automated: bool) -> Self {
        self.automated = automated;
        self
    }

    /// Keeps a record of this start in `path`, a small text file written over at each opening (its
    /// folder is made if missing): the adapters DirectX 12 lists, the backends chosen, each start
    /// and its error, and the adapter that draws. For the app's settings folder: it is what a person
    /// attaches to a report, and the message box says where it is. Of the computer it has the system,
    /// the names and drivers of the graphics cards and the graphics errors, and nothing of the
    /// person's: an error of the app itself leaves only its kind. Without a path nothing is written,
    /// and a file that can't be written changes nothing else.
    ///
    /// Every opening writes the same file: in an app that can be open more than once, the next copy to
    /// open replaces the record a message box may still be pointing at.
    ///
    /// An app that still moves a settings folder from an old name gives no path while the old folder
    /// waits: making the new one would leave the old with nowhere to go.
    pub fn record_in(mut self, path: impl Into<Option<PathBuf>>) -> Self {
        self.record = path.into();
        self
    }

    /// The message in the app's language, in the place of the English one.
    pub fn failure_text(mut self, text: FailureText) -> Self {
        self.text = text;
        self
    }

    /// Tries the OpenGL driver in a copy of the app before OpenGL gets into the window's instance, where a
    /// driver that faults while loading would end the app with nothing said. Windows only. `probe` comes
    /// from [`answer_opengl_probe`](super::answer_opengl_probe), the first line of `main`.
    ///
    /// The copy runs at most once per opening, and only when OpenGL is about to be used: never on a
    /// computer that draws with a DirectX 12 GPU (unless that start fails), when `WGPU_BACKEND` chose, or
    /// in an app that brings an instance of its own. When the copy ends without answering, or has not
    /// answered after 10 seconds, the starts go on without OpenGL, on whatever DirectX 12 has (WARP, usually), and
    /// the message of a window that never opens lists it among what was tried. When the copy can't be
    /// started, OpenGL stays, as without this.
    pub fn probe_opengl(mut self, probe: OpenGlProbe) -> Self {
        self.opengl = Some(probe);
        self
    }

    /// Configures `options` as [`configure`](super::configure) does, opens the window and returns
    /// when it closes, as `eframe::run_native` does. `creator` runs at most once, whatever the number of starts.
    ///
    /// The second start needs eframe to come back from the first: leave `run_and_return` on, its
    /// default (without it, eframe itself ends the process when a start fails).
    pub fn run(self, options: NativeOptions, creator: AppCreator<'_>) -> eframe::Result {
        self.run_here(options, creator).0
    }

    /// [`Self::run`] for the end of a `main` that returns an [`ExitCode`]. An error [`Self::run`] would
    /// return unsaid goes to stderr; one the person was already told is not said again, as it is by
    /// a `main` that returns the error itself.
    pub fn run_to_exit_code(self, options: NativeOptions, creator: AppCreator<'_>) -> ExitCode {
        let (result, told) = self.run_here(options, creator);
        exit_code(&result, told, &mut std::io::stderr())
    }

    fn run_here(mut self, options: NativeOptions, creator: AppCreator<'_>) -> (eframe::Result, bool) {
        let automated = self.automated;
        let tell = |title: &str, body: &str| {
            let place = notice::place(cfg!(windows), stderr::is_lost(), automated);
            notice::tell(place, title, body, notice::message_box, &mut std::io::stderr());
        };
        let build = Build {
            enabled: Instance::enabled_backend_features(),
            try_opengl: self.opengl.take().map(|probe| Box::new(move || probe.ask()) as TryOpenGl),
        };
        self.run_with(options, creator, build, configure_recorded, eframe::run_native, tell)
    }

    /// [`Self::run`] with what this build and the app have, the configuration, eframe and the telling
    /// (title and body) passed in. Also returns whether the person was told of the error.
    pub(super) fn run_with<'app>(
        self,
        options: NativeOptions,
        creator: AppCreator<'app>,
        build: Build,
        configure: impl FnOnce(&mut NativeOptions, &Record) -> Configured,
        open: impl FnMut(&str, NativeOptions, AppCreator<'app>) -> eframe::Result,
        tell: impl FnOnce(&str, &str),
    ) -> (eframe::Result, bool) {
        let enabled = build.enabled;
        // What the person knows the app by: `app_name` may be an id.
        let title = options.viewport.title.clone().unwrap_or_else(|| self.app_name.clone());
        let record = Rc::new(Record::start(self.record, &self.app_name));
        let (result, failure) = start(&self.app_name, options, creator, build, |options| configure(options, &record), open, &record);
        if let Some(failure) = &failure {
            tell(&notice::filled(&self.text.title, &title, enabled), &notice::body(&self.text, &title, enabled, failure, record.path()));
        }
        (result, failure.is_some())
    }
}

/// The exit code of `result`, with its error written to `stderr` unless the person was `told` of it.
pub(super) fn exit_code(result: &eframe::Result, told: bool, stderr: &mut dyn Write) -> ExitCode {
    let Err(error) = result else {
        return ExitCode::SUCCESS;
    };
    if !told && let Err(unwritten) = writeln!(stderr, "Error: {error}") {
        log::warn!("graphics: stderr did not take the error ({unwritten}): {error}");
    }
    ExitCode::FAILURE
}

/// Finds out, in another process, whether the OpenGL driver loads.
pub(super) type TryOpenGl = Box<dyn FnOnce() -> Answer>;

/// What the build and the app bring to the starts.
pub(super) struct Build {
    /// The backends wgpu has in it.
    pub enabled: Backends,
    /// `None` in an app that gave [`Launch`] no [`OpenGlProbe`].
    pub try_opengl: Option<TryOpenGl>,
}

/// Keeps out of the starts an OpenGL whose driver can't be loaded.
struct OpenGl {
    /// Spent the first time a start wants OpenGL.
    ask: Option<TryOpenGl>,
    refused: bool,
}

impl OpenGl {
    /// `backends`, without OpenGL if its driver does not load. That goes to the `attempts`, once.
    fn checked(&mut self, backends: Backends, attempts: &mut Vec<Attempt>, record: &Record) -> Backends {
        if !backends.contains(Backends::GL) {
            return backends;
        }
        if let Some(ask) = self.ask.take() {
            let started = Instant::now();
            let answer = ask();
            record.line(&format!("OpenGL driver, tried in a copy of the app: {answer} ({} ms)", started.elapsed().as_millis()));
            if let Some(error) = answer.refusal() {
                log::warn!("graphics: no OpenGL here: {error}");
                attempts.push(Attempt { backends: Backends::GL, error });
                self.refused = true;
            }
        }
        if self.refused { backends.difference(Backends::GL) } else { backends }
    }
}

/// What the configuration left for the window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Configured {
    /// What [`configure`](super::configure) returns: nothing off Windows.
    pub choice: Option<Choice>,
    /// The instance has what `WGPU_BACKEND` asked for, on any system.
    pub chosen_by_user: bool,
}

/// `configure_build`, and whether the backends `asked` of it (by `WGPU_BACKEND`) are the ones the
/// window gets. Off Windows it is eframe's default that reads the variable, and an app may have
/// put others in its place.
pub(super) fn configured(
    options: &mut NativeOptions,
    platform: Platform,
    enabled: Backends,
    asked: Option<Backends>,
    compiler: Option<Dx12Compiler>,
    probe: impl FnOnce(&NativeOptions) -> Vec<Dx12Adapter>,
) -> Configured {
    let choice = configure_build(options, platform, enabled, asked, compiler, probe);
    Configured { choice, chosen_by_user: asked == Some(instance_backends(options, enabled)) }
}

/// [`configure`](super::configure), with what it finds in the record.
pub(super) fn configure_recorded(options: &mut NativeOptions, record: &Record) -> Configured {
    let enabled = Instance::enabled_backend_features();
    configure_asked(options, Platform::CURRENT, enabled, env::value().as_deref(), Dx12Compiler::from_env(), find_dx12, record)
}

/// [`configure_recorded`] with the system, the backends of its build, the value of `WGPU_BACKEND`,
/// the choice of compiler and the probe passed in.
pub(super) fn configure_asked(
    options: &mut NativeOptions,
    platform: Platform,
    enabled: Backends,
    value: Option<&str>,
    compiler: Option<Dx12Compiler>,
    find: impl FnOnce(&NativeOptions) -> Vec<(AdapterInfo, Dx12Adapter)>,
    record: &Record,
) -> Configured {
    let asked = env::asked(value, enabled);
    if asked.is_none() && value.is_some() {
        record.line("WGPU_BACKEND names no backend this build has: ignored");
    }
    configured(options, platform, enabled, asked, compiler, |options| {
        record.line("Looking for DirectX 12 adapters");
        let found = find(options).into_iter().map(|(info, found)| {
            let limits = if found.meets_limits { "has" } else { "does not have" };
            record.line(&format!("Found: {}; {limits} the limits the window needs", record::adapter(&info)));
            found
        });
        found.collect()
    })
}

/// One start that failed before the app existed, or OpenGL when its driver could not be loaded for one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Attempt {
    pub backends: Backends,
    pub error: String,
}

/// The window never opened, for want of graphics.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Failure {
    /// In the order they were made, an OpenGL that was left out among them; never empty.
    pub attempts: Vec<Attempt>,
    /// `WGPU_BACKEND` chose the backends, so nothing else was tried.
    pub chosen_by_user: bool,
}

/// [`Launch::run`] with what the build and the app have, the configuration and eframe passed in. The
/// [`Failure`] comes with a graphics error from before the app existed, and with no other.
pub(super) fn start<'app>(
    app_name: &str,
    mut options: NativeOptions,
    creator: AppCreator<'app>,
    Build { enabled, try_opengl }: Build,
    configure: impl FnOnce(&mut NativeOptions) -> Configured,
    mut open: impl FnMut(&str, NativeOptions, AppCreator<'app>) -> eframe::Result,
    record: &Rc<Record>,
) -> (eframe::Result, Option<Failure>) {
    let app_selects = matches!(&options.wgpu_options.wgpu_setup, WgpuSetup::CreateNew(create) if create.native_adapter_selector.is_some());
    let configured = configure(&mut options);
    let shader_compiler = match &options.wgpu_options.wgpu_setup {
        WgpuSetup::CreateNew(create) if configured.choice.is_some() => {
            let compiler = record::compiler(&create.instance_descriptor.backend_options.dx12.shader_compiler);
            format!("; DirectX 12 shader compiler: {compiler}")
        }
        _ => String::new(),
    };
    record.line(&format!("Backends: {}{shader_compiler}", record::chosen(&configured, instance_backends(&options, enabled))));
    let Configured { mut choice, chosen_by_user } = configured;
    let mut attempts = Vec::new();
    let mut opengl = OpenGl { ask: try_opengl, refused: false };
    // Whoever chose with `WGPU_BACKEND` gets just that.
    if let Some(choice) = choice.as_mut().filter(|choice| choice.basis != Basis::Override) {
        let left = opengl.checked(choice.backends, &mut attempts, record);
        if left.is_empty() && choice.basis == Basis::NoDx12Graphics {
            // The DirectX 12 of a 32-bit build draws nothing, so there is no start to make.
            let error = attempts.iter().map(|attempt| attempt.error.as_str()).collect::<Vec<_>>().join("; ");
            record.line("No start: nothing is left to draw the window");
            return (
                Err(Error::Wgpu(WgpuError::CustomNativeAdapterSelectionError(format!("OpenGL: {error}")))),
                Some(Failure { attempts, chosen_by_user }),
            );
        }
        if left != choice.backends {
            // DirectX 12 is what comes after OpenGL alone, as in `second_start`.
            choice.backends = if left.is_empty() { Backends::DX12 } else { left };
            set_backends(&mut options, choice.backends);
        }
    }
    // Only the hooks have to be ready before the first start; what the second one uses depends on what
    // the first one picked.
    let mut again = choice.as_ref().filter(|choice| matches!(choice.basis, Basis::Probed(_))).map(|_| {
        let window_hook = options.window_builder.take().map(|hook| Rc::new(RefCell::new(Some(WindowHook::Waiting(hook)))));
        let mut again = options.clone();
        options.window_builder = window_hook.as_ref().map(WindowHook::share);
        again.window_builder = window_hook.as_ref().map(WindowHook::share);
        again
    });
    let picked = match &mut options.wgpu_options.wgpu_setup {
        WgpuSetup::CreateNew(create) => order::watch(create),
        WgpuSetup::Existing(_) => Arc::default(),
    };
    // The app's creator waits here until a start gets as far as creating the app; one that fails
    // before leaves it for the next.
    let waiting = Rc::new(RefCell::new(Some(creator)));
    let mut left_out = None;
    let mut number = 0;
    loop {
        let backends = instance_backends(&options, enabled);
        number += 1;
        record.line(&record::start(number, backends, left_out.as_ref()));
        let (creator, opened) = (Rc::clone(&waiting), Rc::clone(record));
        let result = open(
            app_name,
            options,
            Box::new(move |cc| {
                let by = cc.wgpu_render_state.as_ref().map(|state| format!(", drawn by {}", record::adapter(&state.adapter.get_info())));
                opened.line(&format!("The window opened{}", by.unwrap_or_default()));
                // Taken before it runs, so nothing of it is borrowed while the app is created.
                let creator = creator.borrow_mut().take();
                creator.ok_or("the app was already created")?(cc)
            }),
        );
        let error = match &result {
            Err(Error::Wgpu(error)) if waiting.borrow().is_some() => error.to_string(),
            Err(error) => {
                record.line(&ending(error));
                return (result, None);
            }
            Ok(()) => return (result, None),
        };
        record.line(&format!("Start {number} failed: {error}"));
        log::error!("graphics: the window did not open with {backends:?}: {error}");
        attempts.push(Attempt { backends, error });
        let second = choice.as_ref().and_then(|choice| second_start(choice, app_selects, picked.get()));
        let second = second.and_then(|second| {
            let backends = opengl.checked(second.backends, &mut attempts, record);
            (!backends.is_empty()).then_some(Second { backends, ..second })
        });
        let (Some(mut again), Some(Second { backends, without })) = (again.take(), second) else {
            return (result, Some(Failure { attempts, chosen_by_user }));
        };
        set_backends(&mut again, backends);
        if let (Some(failed), WgpuSetup::CreateNew(create)) = (&without, &mut again.wgpu_options.wgpu_setup) {
            order::leave_out(create, failed.clone());
        }
        left_out = without;
        options = again;
        log::warn!("graphics: starting again with {:?}", instance_backends(&options, enabled));
    }
}

/// What the record says of an error that is returned as it is. The app's own may name the person's
/// files, so only its kind is kept.
fn ending(error: &Error) -> String {
    match error {
        Error::AppCreation(_) => "Ended with an error of the app".into(),
        error => format!("Ended with an error: {error}"),
    }
}

/// What a second start uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Second {
    pub backends: Backends,
    /// The adapter the first start failed on, when `backends` would list it again.
    pub without: Option<AdapterInfo>,
}

/// What a second start would use, if there is anything else to try: nothing when `WGPU_BACKEND`
/// chose, or in a 32-bit build, whose DirectX 12 fails on every adapter. `picked` is the adapter the
/// first start failed on, if it got as far as picking one.
///
/// - After DirectX 12 alone, OpenGL, with whatever DirectX 12 has besides `picked`: another GPU, WARP.
///   When nothing was picked, no adapter of DirectX 12 draws on the window, and when WARP was, no other
///   one does: only OpenGL is left. An app with an adapter
///   selector of its own (`app_selects`) could pick the same one again, so there it is OpenGL alone.
/// - After OpenGL alone, DirectX 12.
/// - After both, DirectX 12 alone: OpenGL's GPU went before WARP, and an adapter that is listed can
///   still fail to draw. Nothing when WARP is what failed.
pub(super) fn second_start(choice: &Choice, app_selects: bool, picked: Option<&AdapterInfo>) -> Option<Second> {
    let Basis::Probed(found) = &choice.basis else {
        return None;
    };
    let gl_alone = Some(Second { backends: Backends::GL, without: None });
    match (choice.backends, picked) {
        (Backends::DX12, None) => gl_alone,
        (Backends::DX12, Some(picked)) if app_selects || order::is_warp(picked) => gl_alone,
        (Backends::DX12, Some(picked)) => {
            let draws = found.iter().filter(|adapter| adapter.meets_limits || adapter.device_type == DeviceType::Cpu);
            if draws.count() > 1 { Some(Second { backends: Backends::DX12 | Backends::GL, without: Some(picked.clone()) }) } else { gl_alone }
        }
        (Backends::GL, _) => Some(Second { backends: Backends::DX12, without: None }),
        (_, Some(picked)) if order::is_warp(picked) => None,
        _ => Some(Second { backends: Backends::DX12, without: None }),
    }
}

/// The backends of the window's instance, among the ones this build has (`enabled`). Empty for an
/// app that brings an instance of its own.
fn instance_backends(options: &NativeOptions, enabled: Backends) -> Backends {
    match &options.wgpu_options.wgpu_setup {
        WgpuSetup::CreateNew(create) => create.instance_descriptor.backends & enabled,
        WgpuSetup::Existing(_) => Backends::empty(),
    }
}

/// The app's `window_builder` hook, for as many starts as there are. `NativeOptions::clone` drops
/// it, and it can only be called once: the starts after the first get the window it built. eframe
/// builds the same one for each, from the same options and the same saved state.
///
/// `event_loop_builder`, the other hook a clone drops, needs none of this: eframe spends it on the
/// event loop of the first start and keeps that loop for the second. A first start that failed to
/// build the loop is not a graphics error, and is not tried again.
enum WindowHook {
    Waiting(WindowBuilderHook),
    Built(Box<ViewportBuilder>),
}

type WindowBuilderHook = Box<dyn FnOnce(ViewportBuilder) -> ViewportBuilder>;

impl WindowHook {
    fn share(shared: &Rc<RefCell<Option<Self>>>) -> WindowBuilderHook {
        let shared = Rc::clone(shared);
        Box::new(move |viewport| {
            // Taken before it runs: nothing is borrowed inside the app's hook.
            let hook = shared.borrow_mut().take();
            let built = match hook {
                Some(Self::Waiting(hook)) => hook(viewport),
                Some(Self::Built(built)) => *built,
                None => viewport,
            };
            *shared.borrow_mut() = Some(Self::Built(Box::new(built.clone())));
            built
        })
    }
}
