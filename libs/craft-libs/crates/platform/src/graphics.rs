//! The graphics backends a suite app's window may use, set before wgpu creates its instance.
//!
//! eframe's default instance has every backend (`PRIMARY | GL`), and creating it loads every
//! installed driver. A driver that faults while loading takes the process with it before adapter
//! selection or any Rust error handling runs, so the window never appears: Intel's Vulkan driver
//! (`igvk64.dll` 31.0.101.2140 on UHD 630, exit code `0xc0000005`) and AMD's OpenGL driver
//! (`atio6axx.dll`) both did. Choosing an adapter afterwards is too late; only leaving the backend
//! out of the instance avoids it.
//!
//! On Windows the window therefore uses DirectX 12 alone, and the FXC shader compiler that is part
//! of Windows: wgpu's `Auto` loads whichever `dxcompiler.dll` the DLL search path finds, another
//! program's included. Every supported Windows has DirectX 12, but a GPU too old for a DirectX 12
//! driver gets WARP, the software adapter: the window opens and is drawn on the CPU, where OpenGL
//! would have used the GPU. `WGPU_BACKEND` (`gl`, `vulkan`) and `WGPU_DX12_COMPILER` still choose
//! explicitly. Other platforms keep eframe's default.
//!
//! Use: `craft_platform::graphics::configure(&mut options)` on the `eframe::NativeOptions`, once,
//! before `eframe::run_native`.

use eframe::{
    NativeOptions,
    egui_wgpu::WgpuSetup,
    wgpu::{Backends, Dx12Compiler},
};

/// Apply the suite's graphics defaults to `options` for the platform this binary runs on, with
/// the `WGPU_BACKEND` and `WGPU_DX12_COMPILER` environment variables taking precedence.
pub fn configure(options: &mut NativeOptions) {
    configure_for(options, cfg!(windows), Backends::from_env(), Dx12Compiler::from_env());
}

/// [`configure`] with the platform and the environment's choices passed in. Off Windows nothing
/// changes. On Windows the instance gets `backend_override`, else DirectX 12 alone, and
/// `compiler_override`, else FXC. A setup the app supplies itself (`WgpuSetup::Existing`) is left
/// alone: its instance already exists.
pub fn configure_for(options: &mut NativeOptions, windows: bool, backend_override: Option<Backends>, compiler_override: Option<Dx12Compiler>) {
    if !windows {
        return;
    }
    if let WgpuSetup::CreateNew(create) = &mut options.wgpu_options.wgpu_setup {
        create.instance_descriptor.backends = backend_override.unwrap_or(Backends::DX12);
        create.instance_descriptor.backend_options.dx12.shader_compiler = compiler_override.unwrap_or(Dx12Compiler::Fxc);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The instance backends and DX12 compiler of `options` (`None`: not a `CreateNew` setup).
    fn instance(options: NativeOptions) -> Option<(Backends, Dx12Compiler)> {
        match options.wgpu_options.wgpu_setup {
            WgpuSetup::CreateNew(create) => {
                Some((create.instance_descriptor.backends, create.instance_descriptor.backend_options.dx12.shader_compiler))
            }
            _ => None,
        }
    }

    fn configured(windows: bool, backends: Option<Backends>, compiler: Option<Dx12Compiler>) -> Option<(Backends, Dx12Compiler)> {
        let mut options = NativeOptions::default();
        configure_for(&mut options, windows, backends, compiler);
        instance(options)
    }

    #[test]
    fn eframe_default_would_load_vulkan_and_gl() {
        // The reason this module exists: if eframe's default stops including them, revisit it.
        // eframe's default reads `WGPU_BACKEND`: with it set, this says nothing about the default.
        if Backends::from_env().is_some() {
            return;
        }
        let (backends, _) = instance(NativeOptions::default()).unwrap_or((Backends::empty(), Dx12Compiler::Fxc));
        assert!(backends.contains(Backends::VULKAN), "eframe's default no longer includes Vulkan: {backends:?}");
        assert!(backends.contains(Backends::GL), "eframe's default no longer includes GL: {backends:?}");
    }

    #[test]
    fn windows_default_is_dx12_alone_with_fxc() {
        let got = configured(true, None, None);
        assert!(matches!(got, Some((b, Dx12Compiler::Fxc)) if b == Backends::DX12), "{got:?}");
    }

    #[test]
    fn windows_default_replaces_a_compiler_that_searches_the_dll_path() {
        let mut options = NativeOptions::default();
        if let WgpuSetup::CreateNew(create) = &mut options.wgpu_options.wgpu_setup {
            create.instance_descriptor.backend_options.dx12.shader_compiler = Dx12Compiler::Auto;
        }
        configure_for(&mut options, true, None, None);
        assert!(matches!(instance(options), Some((_, Dx12Compiler::Fxc))));
    }

    #[test]
    fn explicit_backends_are_kept() {
        for backends in [Backends::VULKAN, Backends::GL, Backends::DX12, Backends::VULKAN | Backends::DX12, Backends::empty()] {
            let got = configured(true, Some(backends), None);
            assert!(matches!(got, Some((b, _)) if b == backends), "{backends:?} became {got:?}");
        }
    }

    #[test]
    fn explicit_compiler_is_kept() {
        assert!(matches!(configured(true, None, Some(Dx12Compiler::Auto)), Some((_, Dx12Compiler::Auto))));
        let dxc = Dx12Compiler::DynamicDxc { dxc_path: "custom/dxcompiler.dll".into() };
        assert!(matches!(configured(true, None, Some(dxc)), Some((_, Dx12Compiler::DynamicDxc { dxc_path })) if dxc_path == "custom/dxcompiler.dll"));
    }

    #[test]
    fn other_platforms_keep_eframes_default() {
        let untouched = instance(NativeOptions::default()).map(|(b, _)| b);
        // Even an explicit choice is not applied here: off Windows eframe reads the environment itself.
        assert_eq!(configured(false, None, None).map(|(b, _)| b), untouched);
        assert_eq!(configured(false, Some(Backends::DX12), Some(Dx12Compiler::Auto)).map(|(b, _)| b), untouched);
    }
}
