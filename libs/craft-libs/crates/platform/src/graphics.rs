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
//! | what a DirectX 12-only probe finds        | backends      |
//! |-------------------------------------------|---------------|
//! | a hardware adapter with eframe's limits   | `DX12`        |
//! | WARP (the software adapter) alone         | `DX12 \| GL`  |
//! | nothing, or only GPUs short of the limits | `GL`          |
//! | 32-bit build (not probed)                 | `GL`          |
//!
//! A GPU too old for a DirectX 12 driver (Intel's 4th generation on Windows 11) still has an
//! OpenGL one, so it is drawn on the GPU rather than by WARP on the CPU. An AMD GPU with a DirectX
//! 12 driver shows up as a DirectX 12 adapter and stays on DirectX 12, away from `atio6axx.dll`.
//! The risk that stays: a machine with no DirectX 12 GPU (a Radeon older than GCN, whose OpenGL
//! driver is `atio6axx.dll`; a hypervisor's display adapter) whose OpenGL driver faults while
//! loading used to open on WARP and now falls before the window; `WGPU_BACKEND=dx12` brings WARP
//! back. The probe ([`probe_dx12`]) is a short-lived DirectX 12-only instance, dropped before
//! eframe creates the window's.
//!
//! `configure` logs each adapter the probe finds (name, type, driver, limits) and its decision, at
//! `info`; at `warn` when DirectX 12 lists no adapter at all, not even WARP (an instance that did not
//! initialize, such as `WGPU_DX12_COMPILER=dxc` with no `dxcompiler.dll`, which turns into OpenGL).
//!
//! DirectX 12 shaders compile with FXC, the compiler that is part of Windows: wgpu's `Auto` loads
//! whichever `dxcompiler.dll` the DLL search path finds, another program's included, and without
//! its `dxil.dll` the device is lost before the first frame. `WGPU_BACKEND` (`gl`, `vulkan`…) and
//! `WGPU_DX12_COMPILER` still choose explicitly, and `WGPU_BACKEND` skips the probe. Other platforms
//! keep eframe's default.
//!
//! Use: `craft_platform::graphics::configure(&mut options)` on the `eframe::NativeOptions`, once,
//! before `eframe::run_native`. It returns what it chose ([`Choice`]), for a second start with
//! [`fallback_backends`] and [`set_backends`].

mod probe;
#[cfg(test)]
mod probe_tests;
#[cfg(test)]
mod tests;

use eframe::{
    NativeOptions,
    egui_wgpu::WgpuSetup,
    wgpu::{Backends, DeviceType, Dx12Compiler},
};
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
/// An explicit `backend_override` (`WGPU_BACKEND`) always wins. Otherwise DirectX 12 alone, as long
/// as `dx12_graphics` and `dx12_adapters` (what [`probe_dx12`] found) has a hardware GPU with
/// eframe's limits. With WARP alone, OpenGL is added and DirectX 12 stays as the last resort of a
/// machine with no OpenGL driver either (a virtual machine): with a power preference (eframe's
/// default is `HighPerformance`) wgpu picks any GPU over a software adapter. `WGPU_POWER_PREF=none`
/// takes the first adapter listed instead, and DirectX 12 is listed before OpenGL: WARP then.
/// With no adapter, or only GPUs short of the limits, OpenGL alone, so a DirectX 12 GPU that would
/// fail device creation isn't picked over the OpenGL one. Never Vulkan unless asked.
pub fn choose_backends(backend_override: Option<Backends>, dx12_adapters: &[Dx12Adapter], dx12_graphics: bool) -> Backends {
    if let Some(backends) = backend_override {
        return backends;
    }
    if !dx12_graphics {
        return Backends::GL;
    }
    let hardware = |a: &&Dx12Adapter| a.device_type != DeviceType::Cpu;
    if dx12_adapters.iter().filter(hardware).any(|a| a.meets_limits) {
        Backends::DX12
    } else if !dx12_adapters.is_empty() && !dx12_adapters.iter().any(|a| hardware(&a)) {
        Backends::DX12 | Backends::GL
    } else {
        Backends::GL
    }
}

/// The backends for a second start when the first, with `first`, failed with a graphics error
/// before the app was created (no adapter, no device, no surface): whichever of DirectX 12 and
/// OpenGL it did not try. `None` when `WGPU_BACKEND` chose (the user asked for exactly those) or
/// both were tried. Never Vulkan. Only for an app that retries `eframe::run_native` itself.
pub fn fallback_backends(backend_override: Option<Backends>, first: Backends) -> Option<Backends> {
    if backend_override.is_some() {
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
    configure_for(options, Platform::CURRENT, Backends::from_env(), Dx12Compiler::from_env(), probe_dx12)
}

/// [`configure`] with the platform, the environment's choices and the probe passed in. Off Windows
/// nothing changes. On Windows the instance gets `compiler_override`, else FXC, and then the
/// backends of [`choose_backends`]; `probe` runs at most once, only when it decides (no
/// `backend_override`, `dx12_graphics`), and sees `options` with the compiler already set, as the
/// real probe must. A setup the app supplies itself (`WgpuSetup::Existing`) is left alone.
pub fn configure_for(
    options: &mut NativeOptions,
    platform: Platform,
    backend_override: Option<Backends>,
    compiler_override: Option<Dx12Compiler>,
    probe: impl FnOnce(&NativeOptions) -> Vec<Dx12Adapter>,
) -> Option<Choice> {
    let Platform::Windows { dx12_graphics } = platform else {
        return None;
    };
    let WgpuSetup::CreateNew(create) = &mut options.wgpu_options.wgpu_setup else {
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
