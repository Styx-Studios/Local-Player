//! The order of the adapters, and the selector that brings it to eframe.

use super::{
    order::{Candidate, Order, is_warp, same},
    *,
};
use eframe::wgpu::{AdapterInfo, Backend, PowerPreference};
use std::sync::Arc;

const fn candidate(backend: Backend, device_type: DeviceType, meets_limits: bool) -> Candidate {
    Candidate { backend, device_type, software: matches!(device_type, DeviceType::Cpu), meets_limits, draws_window: true, failed: false }
}

const DX12_DISCRETE: Candidate = candidate(Backend::Dx12, DeviceType::DiscreteGpu, true);
const DX12_INTEGRATED: Candidate = candidate(Backend::Dx12, DeviceType::IntegratedGpu, true);
const DX12_WEAK: Candidate = candidate(Backend::Dx12, DeviceType::DiscreteGpu, false);
const WARP: Candidate = candidate(Backend::Dx12, DeviceType::Cpu, true);
/// What wgpu says of an AMD or NVIDIA card through OpenGL, which tells no device type.
const GL: Candidate = candidate(Backend::Gl, DeviceType::Other, true);
const GL_INTEGRATED: Candidate = candidate(Backend::Gl, DeviceType::IntegratedGpu, true);
const GL_WEAK: Candidate = candidate(Backend::Gl, DeviceType::IntegratedGpu, false);
const GL_SOFTWARE: Candidate = candidate(Backend::Gl, DeviceType::Cpu, true);

const PREFERENCES: [PowerPreference; 3] = [PowerPreference::HighPerformance, PowerPreference::LowPower, PowerPreference::None];

fn pick(adapters: &[Candidate], preference: PowerPreference) -> Option<Candidate> {
    Order { preference }.pick(adapters).map(|place| adapters[place])
}

#[test]
fn the_order_is_dx12_gpu_then_opengl_gpu_then_warp() {
    let table: [(&[Candidate], Option<Candidate>); 11] = [
        (&[WARP, GL, DX12_INTEGRATED], Some(DX12_INTEGRATED)),
        (&[WARP, GL], Some(GL)),
        (&[WARP, GL_INTEGRATED], Some(GL_INTEGRATED)),
        // The GPU that can't create the device loses to its own OpenGL driver, and to WARP.
        (&[DX12_WEAK, WARP, GL], Some(GL)),
        (&[DX12_WEAK, WARP], Some(WARP)),
        (&[DX12_WEAK, WARP, GL_WEAK], Some(WARP)),
        // Both on the processor: WARP, without a second layer.
        (&[GL_SOFTWARE, WARP], Some(WARP)),
        (&[GL_SOFTWARE], Some(GL_SOFTWARE)),
        (&[DX12_WEAK, DX12_INTEGRATED], Some(DX12_INTEGRATED)),
        (&[DX12_WEAK, GL_WEAK], None),
        (&[], None),
    ];
    for (adapters, expected) in table {
        for preference in PREFERENCES {
            assert_eq!(pick(adapters, preference), expected, "{adapters:?}, {preference:?}");
            let reversed: Vec<_> = adapters.iter().rev().copied().collect();
            assert_eq!(pick(&reversed, preference), expected, "listed backwards: {adapters:?}, {preference:?}");
        }
    }
}

#[test]
fn the_power_preference_decides_between_two_gpus() {
    let two = [DX12_INTEGRATED, DX12_DISCRETE];
    assert_eq!(pick(&two, PowerPreference::HighPerformance), Some(DX12_DISCRETE));
    assert_eq!(pick(&two, PowerPreference::LowPower), Some(DX12_INTEGRATED));
    assert_eq!(pick(&two, PowerPreference::None), Some(DX12_INTEGRATED), "the first listed");
    assert_eq!(pick(&[DX12_DISCRETE, DX12_INTEGRATED], PowerPreference::None), Some(DX12_DISCRETE), "the first listed");
}

/// The suborder is wgpu's own: the kind the preference asks for, the other one, a GPU of unknown kind
/// (all that OpenGL tells of some), a virtual one.
#[test]
fn among_gpus_the_kind_unknown_goes_before_the_virtual_one() {
    let gl_virtual = candidate(Backend::Gl, DeviceType::VirtualGpu, true);
    for preference in [PowerPreference::HighPerformance, PowerPreference::LowPower] {
        assert_eq!(pick(&[gl_virtual, GL], preference), Some(GL), "{preference:?}");
        assert_eq!(pick(&[gl_virtual, GL, GL_INTEGRATED], preference), Some(GL_INTEGRATED), "{preference:?}");
    }
    assert_eq!(pick(&[gl_virtual, GL], PowerPreference::None), Some(gl_virtual), "the first listed");
}

/// The laptop whose second GPU drives no screen, or OpenGL without this window's pixel format.
#[test]
fn an_adapter_that_cannot_draw_on_the_window_is_never_picked() {
    let elsewhere = |adapter: Candidate| Candidate { draws_window: false, ..adapter };
    for (adapters, expected) in [
        (&[elsewhere(DX12_DISCRETE), DX12_INTEGRATED][..], Some(DX12_INTEGRATED)),
        (&[elsewhere(DX12_INTEGRATED), GL, WARP], Some(GL)),
        (&[elsewhere(GL), WARP], Some(WARP)),
        (&[elsewhere(DX12_DISCRETE), elsewhere(WARP)], None),
    ] {
        for preference in PREFERENCES {
            assert_eq!(pick(adapters, preference), expected, "{adapters:?}, {preference:?}");
        }
    }
}

#[test]
fn the_order_follows_the_power_preference_of_the_setup() {
    for (preference, expected) in [(PowerPreference::HighPerformance, 1), (PowerPreference::LowPower, 0)] {
        let mut options = NativeOptions::default();
        let WgpuSetup::CreateNew(create) = &mut options.wgpu_options.wgpu_setup else { panic!("eframe's default setup is CreateNew") };
        create.power_preference = preference;
        assert_eq!(Order::of(create).pick(&[DX12_INTEGRATED, DX12_DISCRETE]), Some(expected), "{preference:?}");
    }
}

/// An adapter by what tells it apart, on DirectX 12.
pub(super) fn info(name: &str, vendor: u32, device: u32, device_type: DeviceType) -> AdapterInfo {
    AdapterInfo { name: name.into(), vendor, device, ..AdapterInfo::new(device_type, Backend::Dx12) }
}

#[test]
fn after_a_failure_everything_but_that_adapter_is_left_in_the_same_order() {
    let intel = info("Intel(R) UHD Graphics 630", 0x8086, 0x3e9b, DeviceType::IntegratedGpu);
    let nvidia = info("NVIDIA GeForce GTX 1650", 0x10de, 0x1f91, DeviceType::DiscreteGpu);
    let warp = info("Microsoft Basic Render Driver", 0x1414, 0x8c, DeviceType::Cpu);
    let intel_gl = AdapterInfo { backend: Backend::Gl, ..intel.clone() };
    let all = [&warp, &intel_gl, &nvidia, &intel];
    // The adapters left, the ones that fail being taken away one by one.
    for (adapters, failed, expected) in [
        (&all[..], &nvidia, Some(&intel)),
        (&all, &intel, Some(&nvidia)),
        (&[&warp, &intel_gl, &intel], &intel, Some(&intel_gl)),
        (&[&warp, &nvidia], &nvidia, Some(&warp)),
        (&[&warp], &warp, None),
    ] {
        let candidates: Vec<_> = adapters.iter().map(|info| Candidate::new(info, true, true, Some(failed))).collect();
        for preference in PREFERENCES {
            let picked = Order { preference }.pick(&candidates).map(|place| adapters[place]);
            assert_eq!(picked, expected, "without {}, {preference:?}", failed.name);
        }
    }
}

#[test]
fn warp_is_directx_12_and_software() {
    let gpu = info("Some GPU", 1, 2, DeviceType::DiscreteGpu);
    let warp = info("Microsoft Basic Render Driver", 0x1414, 0x8c, DeviceType::Cpu);
    let gl = |info: &AdapterInfo| AdapterInfo { backend: Backend::Gl, ..info.clone() };
    for (adapter, expected) in [(&warp, true), (&gpu, false), (&gl(&warp), false), (&gl(&gpu), false)] {
        assert_eq!(is_warp(adapter), expected, "{} on {:?}", adapter.name, adapter.backend);
    }
}

#[test]
fn an_adapter_is_known_again_by_what_it_is() {
    let gpu = info("Some GPU", 1, 2, DeviceType::DiscreteGpu);
    assert!(same(&gpu, &AdapterInfo { driver: "another instance may say it otherwise".into(), ..gpu.clone() }));
    for other in [
        info("Some GPU", 9, 2, DeviceType::DiscreteGpu),
        info("Some GPU", 1, 9, DeviceType::DiscreteGpu),
        info("Other GPU", 1, 2, DeviceType::DiscreteGpu),
        AdapterInfo { backend: Backend::Gl, ..gpu.clone() },
    ] {
        assert!(!same(&gpu, &other), "{other:?}");
    }
}

#[test]
fn a_backend_the_app_added_is_still_an_adapter() {
    // `set_backends` with Vulkan after `configure`: last, but not refused.
    let vulkan = candidate(Backend::Vulkan, DeviceType::DiscreteGpu, true);
    assert_eq!(pick(&[vulkan], PowerPreference::HighPerformance), Some(vulkan));
    assert_eq!(pick(&[vulkan, WARP], PowerPreference::HighPerformance), Some(WARP));
}

#[test]
fn warp_behind_the_opengl_layer_is_software() {
    let named =
        |name: &str, device_type| Candidate::new(&AdapterInfo { name: name.into(), ..AdapterInfo::new(device_type, Backend::Gl) }, true, true, None);
    assert!(named("D3D12 (Microsoft Basic Render Driver)", DeviceType::Other).software);
    assert!(named("llvmpipe (LLVM 15.0.7, 256 bits)", DeviceType::Cpu).software);
    assert!(!named("D3D12 (Intel(R) UHD Graphics 630)", DeviceType::IntegratedGpu).software);
    assert!(!named("AMD Radeon HD 6450", DeviceType::Other).software);
}

/// The selector in the options, if any.
pub(super) fn selector(options: &NativeOptions) -> Option<eframe::egui_wgpu::NativeAdapterSelectorMethod> {
    match &options.wgpu_options.wgpu_setup {
        WgpuSetup::CreateNew(create) => create.native_adapter_selector.clone(),
        WgpuSetup::Existing(_) => None,
    }
}

const WINDOWS: Platform = Platform::Windows { dx12_graphics: true };
const WARP_FOUND: Dx12Adapter = Dx12Adapter { device_type: DeviceType::Cpu, meets_limits: true };

#[test]
fn the_order_is_in_the_options_only_when_the_probe_decided() {
    let configured = |platform, backends| {
        let mut options = NativeOptions::default();
        configure_for(&mut options, platform, backends, None, |_| vec![WARP_FOUND]);
        selector(&options).is_some()
    };
    assert!(configured(WINDOWS, None));
    assert!(!configured(WINDOWS, Some(Backends::DX12)), "WGPU_BACKEND chose: wgpu picks, as asked");
    assert!(!configured(Platform::Windows { dx12_graphics: false }, None), "32-bit: OpenGL alone");
    assert!(!configured(Platform::Other, None));
}

#[test]
fn an_apps_own_selector_stays() {
    let own: eframe::egui_wgpu::NativeAdapterSelectorMethod = Arc::new(|_, _| Err("the app's".into()));
    let mut options = NativeOptions::default();
    if let WgpuSetup::CreateNew(create) = &mut options.wgpu_options.wgpu_setup {
        create.native_adapter_selector = Some(Arc::clone(&own));
    }
    configure_for(&mut options, WINDOWS, None, None, |_| vec![WARP_FOUND]);
    assert!(selector(&options).is_some_and(|kept| Arc::ptr_eq(&kept, &own)));
}

/// The adapters of a DirectX 12-only instance: WARP is always there.
#[cfg(windows)]
pub(super) fn dx12_adapters(options: &NativeOptions) -> Vec<eframe::wgpu::Adapter> {
    let descriptor = probe::probe_descriptor(options, Backends::all()).expect("a DirectX 12 build");
    probe::block_on(eframe::wgpu::Instance::new(descriptor).enumerate_adapters(Backends::DX12))
}

#[cfg(windows)]
#[test]
fn the_selector_picks_a_real_adapter_and_says_when_there_is_none() {
    let mut options = NativeOptions::default();
    configure_for(&mut options, WINDOWS, None, None, |_| vec![WARP_FOUND]);
    let adapters = dx12_adapters(&options);
    let select = selector(&options).expect("the order");
    let picked = select(&adapters, None).expect("WARP at least").get_info();
    let gpu = probe_dx12(&options).iter().any(|a| a.device_type != DeviceType::Cpu && a.meets_limits);
    assert_eq!(picked.device_type == DeviceType::Cpu, !gpu, "WARP only without a usable GPU: {picked:?}");
    assert!(select(&[], None).is_err_and(|why| why.contains("none of the 0 adapters")));
}
