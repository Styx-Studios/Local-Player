//! Which adapter of the window's instance draws, when the instance has more than one.
//!
//! wgpu orders by device type and never looks at the limits: a DirectX 12 GPU too weak for eframe's
//! device would win over the OpenGL driver of the same card, and the window would not open.

use super::probe::meets_limits;
use eframe::{
    egui_wgpu::WgpuSetupCreateNew,
    wgpu::{Adapter, AdapterInfo, Backend, DeviceType, PowerPreference, Surface},
};
use std::sync::{Arc, OnceLock};

/// What the order looks at in an adapter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Candidate {
    pub backend: Backend,
    pub device_type: DeviceType,
    /// Every frame is drawn on the processor.
    pub software: bool,
    /// Whether it can create the device eframe will ask for.
    pub meets_limits: bool,
    /// Whether it can draw on the window.
    pub draws_window: bool,
    /// Whether it is the one an earlier start failed on.
    pub failed: bool,
}

impl Candidate {
    /// `without` is the adapter an earlier start failed on, if one did.
    pub fn new(info: &AdapterInfo, meets_limits: bool, draws_window: bool, without: Option<&AdapterInfo>) -> Self {
        // OpenGL tells no device type, so wgpu guesses it from the name: WARP behind Microsoft's
        // OpenGL-on-DirectX 12 layer comes out as `Other`.
        let software = info.device_type == DeviceType::Cpu || info.name.to_lowercase().contains("microsoft basic render");
        Self {
            backend: info.backend,
            device_type: info.device_type,
            software,
            meets_limits,
            draws_window,
            failed: without.is_some_and(|failed| same(failed, info)),
        }
    }

    /// The lower goes first; `None` can't draw the window. DirectX 12 on a GPU, OpenGL on a GPU,
    /// WARP, and then whatever else an app put in the instance. `preference` only decides between
    /// two GPUs of the same kind, in wgpu's own order.
    pub fn rank(&self, preference: PowerPreference) -> Option<(u8, u8)> {
        if !self.meets_limits || !self.draws_window || self.failed {
            return None;
        }
        let kind = match (self.backend, self.software) {
            (Backend::Dx12, false) => 0,
            (Backend::Gl, false) => 1,
            (Backend::Dx12, true) => 2,
            _ => 3,
        };
        let device = match (preference, self.device_type) {
            (PowerPreference::None, _) => 0,
            (PowerPreference::HighPerformance, DeviceType::DiscreteGpu) | (PowerPreference::LowPower, DeviceType::IntegratedGpu) => 1,
            (PowerPreference::HighPerformance, DeviceType::IntegratedGpu) | (PowerPreference::LowPower, DeviceType::DiscreteGpu) => 2,
            (_, DeviceType::Other) => 3,
            (_, DeviceType::VirtualGpu) => 4,
            (_, DeviceType::Cpu) => 5,
        };
        Some((kind, device))
    }
}

/// What decides between the adapters, taken from the window's setup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Order {
    pub preference: PowerPreference,
}

impl Order {
    /// The order for `create` as it is now.
    pub fn of(create: &WgpuSetupCreateNew) -> Self {
        Self { preference: create.power_preference }
    }

    /// The place in `adapters` of the one that goes first by [`Candidate::rank`]; the one listed first
    /// on a tie.
    pub fn pick(&self, adapters: &[Candidate]) -> Option<usize> {
        let ranks = adapters.iter().enumerate().filter_map(|(place, adapter)| Some((adapter.rank(self.preference)?, place)));
        ranks.min().map(|(_, place)| place)
    }
}

/// Makes eframe pick the window's adapter in this order. An app's own selector stays. The power
/// preference and the device descriptor are the ones `create` has now.
pub(super) fn install(create: &mut WgpuSetupCreateNew) {
    if create.native_adapter_selector.is_none() {
        put(create, None);
    }
}

/// Changes the order [`install`] left in `create` to one that passes over `failed`.
pub(super) fn leave_out(create: &mut WgpuSetupCreateNew, failed: AdapterInfo) {
    put(create, Some(failed));
}

/// Whether `a` and `b`, each listed by an instance of its own, are one adapter. Two cards of the same
/// model are one here: Windows gives wgpu nothing to tell them apart by.
pub(super) fn same(a: &AdapterInfo, b: &AdapterInfo) -> bool {
    (a.backend, a.vendor, a.device, &a.name) == (b.backend, b.vendor, b.device, &b.name)
}

fn put(create: &mut WgpuSetupCreateNew, without: Option<AdapterInfo>) {
    let (descriptor, order) = (Arc::clone(&create.device_descriptor), Order::of(create));
    create.native_adapter_selector = Some(Arc::new(move |adapters: &[Adapter], surface: Option<&Surface<'_>>| {
        let candidate = |adapter: &Adapter| {
            let meets_limits = meets_limits(&descriptor(adapter).required_limits, &adapter.limits());
            let draws_window = surface.is_none_or(|surface| adapter.is_surface_supported(surface));
            Candidate::new(&adapter.get_info(), meets_limits, draws_window, without.as_ref())
        };
        let candidates: Vec<_> = adapters.iter().map(candidate).collect();
        let picked = order.pick(&candidates).and_then(|place| adapters.get(place));
        picked.cloned().ok_or_else(|| format!("none of the {} adapters found can draw the window", adapters.len()))
    }));
}

/// What the selector of `create`, whoever's it is, picks: there once a start used it.
pub(super) fn watch(create: &mut WgpuSetupCreateNew) -> Arc<OnceLock<AdapterInfo>> {
    let picked = Arc::new(OnceLock::new());
    if let Some(select) = create.native_adapter_selector.take() {
        let watched = Arc::clone(&picked);
        create.native_adapter_selector = Some(Arc::new(move |adapters: &[Adapter], surface: Option<&Surface<'_>>| {
            let adapter = select(adapters, surface)?;
            watched.get_or_init(|| adapter.get_info());
            Ok(adapter)
        }));
    }
    picked
}

/// Whether `info` is WARP, the software adapter of DirectX 12.
pub(super) fn is_warp(info: &AdapterInfo) -> bool {
    info.backend == Backend::Dx12 && info.device_type == DeviceType::Cpu
}
