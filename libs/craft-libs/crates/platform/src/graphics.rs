//! The graphics backends a suite app's window may use, set before wgpu creates its instance.
//!
//! eframe's default instance has every backend (`PRIMARY | GL`), and creating it loads every
//! installed driver. A driver that faults while loading takes the process with it before adapter
//! selection or any Rust error handling runs, so the window never appears: Intel's Vulkan driver
//! (`igvk64.dll` 31.0.101.2140 on UHD 630, exit code `0xc0000005`) and AMD's OpenGL driver
//! (`atio6axx.dll`) both did. Choosing an adapter afterwards is too late; only leaving the backend
//! out of the instance avoids it.
//!
//! On Windows the window therefore never loads Vulkan, and loads OpenGL only where DirectX 12 has
//! no usable GPU ([`choose_backends`]):
//!
//! | what a DirectX 12-only probe finds           | backends     | which adapter draws        |
//! |----------------------------------------------|--------------|----------------------------|
//! | a hardware adapter with eframe's limits      | `DX12`       | that GPU                   |
//! | WARP (the software adapter), and no such GPU | `DX12 \| GL` | an OpenGL GPU, else WARP   |
//! | nothing, or only GPUs short of the limits    | `GL`         | the OpenGL one             |
//! | 32-bit build (not probed)                    | `GL`         | the OpenGL one             |
//!
//! An adapter short of the limits of eframe's device is never picked, and between two GPUs of the
//! same kind the power preference (`WGPU_POWER_PREF`) decides, as in wgpu. That order is an adapter
//! selector in the options; an app that set its own keeps it, and so does whoever chooses with
//! `WGPU_BACKEND`: wgpu picks then. WARP does not help a 32-bit build, whose DirectX 12 fails.
//!
//! A GPU too old for a DirectX 12 driver (Intel's 4th generation on Windows 11) still has an
//! OpenGL one, so it is drawn on the GPU rather than by WARP on the CPU. An AMD GPU with a DirectX
//! 12 driver shows up as a DirectX 12 adapter and stays on DirectX 12, away from `atio6axx.dll`.
//! A machine with no DirectX 12 GPU may still have an OpenGL driver that faults while loading (a Radeon
//! older than GCN, whose driver is `atio6axx.dll`; a hypervisor's display adapter). [`Launch`] tries the
//! driver in a copy of the app first, in an app that lets it (below); without that, and with
//! [`configure`] alone, such an app falls before the window, and `WGPU_BACKEND=dx12` brings WARP back.
//! The probe ([`probe_dx12`]) is a short-lived DirectX 12-only instance, dropped before eframe creates
//! the window's.
//!
//! `configure` logs each adapter the probe finds (name, type, driver, limits) and its decision, at
//! `info`; at `warn` when DirectX 12 lists no adapter at all, not even WARP (an instance that did not
//! initialize, such as `WGPU_DX12_COMPILER=dxc` with no `dxcompiler.dll`, which turns into OpenGL).
//!
//! DirectX 12 shaders compile with FXC, the compiler that is part of Windows: wgpu's `Auto` loads
//! whichever `dxcompiler.dll` the DLL search path finds, another program's included, and without
//! its `dxil.dll` the device is lost before the first frame. `WGPU_BACKEND` (`gl`, `vulkan`…) and
//! `WGPU_DX12_COMPILER` still choose explicitly, and `WGPU_BACKEND` skips the probe. A `WGPU_BACKEND`
//! that names no backend of this build counts as unset, with a warning in the log; a list keeps the
//! names it got right. Other platforms keep eframe's default.
//!
//! # Use
//!
//! [`Launch`] opens the window, in the place of `eframe::run_native`. It configures the options as
//! above, starts once more when the first start finds no graphics to draw with (never after the app was
//! created, nor when `WGPU_BACKEND` chose), and when nothing opens it tells the person: a release build
//! has no console, so the app would just close. It can keep a small record of each start in a file, for
//! apps with no logger.
//!
//! | the first start had         | the second has                                                  |
//! |-----------------------------|-----------------------------------------------------------------|
//! | `DX12`, on a GPU            | `DX12 \| GL` without it: another GPU, an OpenGL one, else WARP  |
//! | `DX12 \| GL`                | `DX12`: WARP; nothing when WARP is what the first one used      |
//! | `GL`                        | `DX12`                                                          |
//! | `GL`, in a 32-bit build     | nothing                                                         |
//! | what `WGPU_BACKEND` chose   | nothing                                                         |
//!
//! The first row is `GL` alone when DirectX 12 has no other adapter, or none that draws on the window
//! (WARP was already what failed, or nothing was), and in an app with an adapter selector of its own.
//!
//! # The OpenGL driver, tried in a copy of the app
//!
//! On Windows, an app whose `main` begins with [`answer_opengl_probe`] and gives what it returns to
//! [`Launch::probe_opengl`] doesn't load an OpenGL driver before a copy of itself did. The copy is the
//! same program with one argument: it creates an instance with OpenGL alone, lists its adapters and
//! answers with one line on its stdout, a pipe, with no window to see. The app ends it on reading the
//! answer, so neither the time nor the way it ends count from there on: taking OpenGL down may fault
//! with a driver that works.
//!
//! | the copy                                       | OpenGL                                |
//! |------------------------------------------------|---------------------------------------|
//! | answers, whatever becomes of it next           | stays                                 |
//! | ends before answering (a driver that faulted)  | is left out of every start            |
//! | has not answered after 10 seconds              | is left out, and the copy is ended    |
//! | doesn't start                                  | stays: nothing is known of the driver |
//!
//! What `main` does before that line, the copy does too: [`main_answers_first`] is for the app's test that
//! there is nothing.
//!
//! Without OpenGL, `DX12 | GL` becomes `DX12` (WARP), and `GL` alone becomes `DX12`, but for a 32-bit
//! build, which has nothing left and tells the person. A second start that would have both has `DX12`
//! without the GPU that failed, and one that would be `GL` alone isn't made.
//!
//! The copy runs once per opening at most, right before the first start that has OpenGL. The computers
//! that draw with a DirectX 12 GPU pay nothing. The others wait for one more start of the program and one
//! more load of the driver, 0.1 to 0.3 s on an Intel UHD 630 (the longer one the first time).
//!
//! wgpu loads the OpenGL (EGL) and Vulkan drivers into the app on Linux too, and one that faults takes
//! the app down there as well; nothing is tried first. macOS has only Metal, part of the system.
//!
//! An app that has to call eframe itself uses the pieces: [`configure`] on the
//! `eframe::NativeOptions`, once, before `eframe::run_native`, which returns what it chose
//! ([`Choice`]), and [`fallback_backends`] with [`set_backends`] for a second start.

mod env;
mod launch;
#[cfg(test)]
mod launch_tests;
mod main_source;
#[cfg(test)]
mod main_source_tests;
mod notice;
#[cfg(test)]
mod notice_tests;
mod opengl;
#[cfg(test)]
mod opengl_tests;
mod order;
#[cfg(test)]
mod order_tests;
mod probe;
#[cfg(test)]
mod probe_tests;
mod record;
#[cfg(test)]
mod record_tests;
mod stderr;
#[cfg(test)]
mod stderr_tests;
#[cfg(test)]
mod tests;

use eframe::{
    NativeOptions,
    egui_wgpu::WgpuSetup,
    wgpu::{Backends, DeviceType, Dx12Compiler, Instance},
};
pub use launch::Launch;
pub use main_source::main_answers_first;
pub use notice::FailureText;
pub use opengl::{OpenGlProbe, answer_opengl_probe};
pub use probe::probe_dx12;

/// What the probe learned about one DirectX 12 adapter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dx12Adapter {
    /// `Cpu` is WARP, Microsoft's software rasteriser: it works, but every frame is drawn on the
    /// processor, which makes the app lag on older machines.
    pub device_type: DeviceType,
    /// Whether the adapter offers the limits eframe will ask for when it creates the device.
    pub meets_limits: bool,
}

/// The platform [`configure_for`] configures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    /// Windows. `dx12_graphics` is false on 32-bit Windows: wgpu creates graphics pipelines through
    /// `ID3D12Device2::CreatePipelineState` with a stream aligned to 8 bytes, the 32-bit runtime
    /// expects 4 and returns `E_INVALIDARG`, and the app exits before its first frame. OpenGL does
    /// not use that stream.
    Windows { dx12_graphics: bool },
    /// Every other platform: eframe's default stays.
    Other,
}

impl Platform {
    /// The platform this binary was built for.
    pub const CURRENT: Self = if cfg!(windows) { Self::Windows { dx12_graphics: cfg!(not(target_arch = "x86")) } } else { Self::Other };
}

/// What the backends were chosen from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Basis {
    /// `WGPU_BACKEND` chose them; the probe did not run.
    Override,
    /// A build whose DirectX 12 can't create graphics pipelines (32-bit); the probe did not run.
    NoDx12Graphics,
    /// What the DirectX 12 probe found.
    Probed(Vec<Dx12Adapter>),
}

/// What [`configure`] put in the window's instance, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    pub backends: Backends,
    pub basis: Basis,
}

/// The backends to initialize on Windows (the table in the module's documentation).
///
/// An explicit `backend_override` (`WGPU_BACKEND`) always wins; an empty one is no choice.
/// Otherwise DirectX 12 alone, as long as `dx12_graphics` and `dx12_adapters` (what [`probe_dx12`]
/// found) has a hardware GPU with eframe's limits. Without one, OpenGL comes in, and DirectX 12
/// stays wherever WARP is there to draw when OpenGL has no GPU either (a virtual machine). OpenGL
/// alone only where DirectX 12 has no adapter that could draw. Never Vulkan unless asked.
///
/// With both backends, a DirectX 12 GPU short of the limits may be in the instance too: which
/// adapter draws is the order [`configure`] leaves in the options (the table's third column), not
/// wgpu's, which would pick that GPU and fail to create its device.
pub fn choose_backends(backend_override: Option<Backends>, dx12_adapters: &[Dx12Adapter], dx12_graphics: bool) -> Backends {
    if let Some(backends) = env::given(backend_override) {
        return backends;
    }
    if !dx12_graphics {
        return Backends::GL;
    }
    let warp = |a: &Dx12Adapter| a.device_type == DeviceType::Cpu;
    if dx12_adapters.iter().any(|a| !warp(a) && a.meets_limits) {
        Backends::DX12
    } else if dx12_adapters.iter().any(warp) {
        Backends::DX12 | Backends::GL
    } else {
        Backends::GL
    }
}

/// The backends for a second start when the first, with `first`, failed with a graphics error
/// before the app was created (no adapter, no device, no surface): whichever of DirectX 12 and
/// OpenGL it did not try. `None` when `WGPU_BACKEND` chose (the user asked for exactly those) or
/// both were tried. [`Launch`] goes further, down to WARP. Never Vulkan. Only for an app that
/// retries `eframe::run_native` itself.
pub fn fallback_backends(backend_override: Option<Backends>, first: Backends) -> Option<Backends> {
    if env::given(backend_override).is_some() {
        return None;
    }
    let rest = (Backends::DX12 | Backends::GL).difference(first);
    (!rest.is_empty()).then_some(rest)
}

/// Apply the suite's graphics defaults to `options` for the platform this binary runs on, with the
/// `WGPU_BACKEND` and `WGPU_DX12_COMPILER` environment variables taking precedence. On Windows,
/// without `WGPU_BACKEND`, this first probes DirectX 12 ([`probe_dx12`]). `None` off Windows, or
/// when `options` brings an instance of its own.
pub fn configure(options: &mut NativeOptions) -> Option<Choice> {
    let asked = env::asked(env::value().as_deref(), Instance::enabled_backend_features());
    configure_for(options, Platform::CURRENT, asked, Dx12Compiler::from_env(), probe_dx12)
}

/// [`configure`] with the platform, the environment's choices and the probe passed in. Off Windows
/// nothing changes, except that a set with no backend of this build (a `WGPU_BACKEND` nobody knows)
/// becomes eframe's default. On Windows the instance gets `compiler_override`, else FXC, and then the
/// backends of [`choose_backends`] and, when the probe decided, the order of adapters that goes with
/// them (the limits and the power preference are read now: set them before this). `probe` runs at
/// most once, only when it decides (no `backend_override`, `dx12_graphics`), and sees `options` with
/// the compiler already set, as the real probe must. A setup the app supplies itself
/// (`WgpuSetup::Existing`) is left alone.
pub fn configure_for(
    options: &mut NativeOptions,
    platform: Platform,
    backend_override: Option<Backends>,
    compiler_override: Option<Dx12Compiler>,
    probe: impl FnOnce(&NativeOptions) -> Vec<Dx12Adapter>,
) -> Option<Choice> {
    configure_build(options, platform, Instance::enabled_backend_features(), backend_override, compiler_override, probe)
}

/// [`configure_for`] in a build whose wgpu has the backends of `enabled`: another system's, in a test.
fn configure_build(
    options: &mut NativeOptions,
    platform: Platform,
    enabled: Backends,
    backend_override: Option<Backends>,
    compiler_override: Option<Dx12Compiler>,
    probe: impl FnOnce(&NativeOptions) -> Vec<Dx12Adapter>,
) -> Option<Choice> {
    let WgpuSetup::CreateNew(create) = &mut options.wgpu_options.wgpu_setup else {
        return None;
    };
    let backend_override = env::given(backend_override);
    let Platform::Windows { dx12_graphics } = platform else {
        let backends = &mut create.instance_descriptor.backends;
        // eframe's default reads `WGPU_BACKEND` itself: undo only what a bad value did to it.
        if (*backends & enabled).is_empty() {
            log::warn!("graphics: no backend of this build in {backends:?}; using eframe's default");
            *backends = Backends::PRIMARY | Backends::GL;
        }
        return None;
    };
    // First, so the probe's instance doesn't load a stray `dxcompiler.dll` either.
    let compiler = compiler_override.unwrap_or(Dx12Compiler::Fxc);
    create.instance_descriptor.backend_options.dx12.shader_compiler = compiler.clone();
    let basis = match backend_override {
        Some(_) => Basis::Override,
        None if !dx12_graphics => Basis::NoDx12Graphics,
        None => Basis::Probed(probe(options)),
    };
    let adapters = match &basis {
        Basis::Probed(adapters) => adapters.as_slice(),
        Basis::Override | Basis::NoDx12Graphics => &[],
    };
    let backends = choose_backends(backend_override, adapters, dx12_graphics);
    if matches!(basis, Basis::Probed(_))
        && let WgpuSetup::CreateNew(create) = &mut options.wgpu_options.wgpu_setup
    {
        order::install(create);
    }
    set_backends_for(options, backends, Some(compiler.clone()));
    match &basis {
        Basis::Probed(found) if found.is_empty() => log::warn!(
            "graphics: DirectX 12 listed no adapter, not even WARP (did its instance fail to initialize? a \
             WGPU_DX12_COMPILER whose DLL is missing, for one); backends {backends:?}, DirectX 12 compiler {compiler:?}"
        ),
        _ => log::info!("graphics: backends {backends:?} from {basis:?}, DirectX 12 compiler {compiler:?}"),
    }
    Some(Choice { backends, basis })
}

/// Puts `backends` in the instance eframe will create from `options`, with the DirectX 12 shader
/// compiler rule of [`configure`]: `WGPU_DX12_COMPILER`, else FXC. For a second start with
/// [`fallback_backends`], so options that never went through `configure` are safe too (eframe's
/// own default compiler is `Auto`). A setup the app supplies itself (`WgpuSetup::Existing`) is
/// left alone.
pub fn set_backends(options: &mut NativeOptions, backends: Backends) {
    set_backends_for(options, backends, Dx12Compiler::from_env());
}

/// [`set_backends`] with the compiler choice passed in (`compiler_override`, else FXC).
pub(crate) fn set_backends_for(options: &mut NativeOptions, backends: Backends, compiler_override: Option<Dx12Compiler>) {
    if let WgpuSetup::CreateNew(create) = &mut options.wgpu_options.wgpu_setup {
        create.instance_descriptor.backends = backends;
        create.instance_descriptor.backend_options.dx12.shader_compiler = compiler_override.unwrap_or(Dx12Compiler::Fxc);
    }
}
