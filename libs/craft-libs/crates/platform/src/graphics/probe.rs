//! The DirectX 12 probe: which adapters a DirectX 12-only instance finds, before eframe creates
//! the window's own instance.

use super::Dx12Adapter;
use eframe::{
    NativeOptions,
    egui_wgpu::WgpuSetup,
    wgpu::{AdapterInfo, Backends, Instance, InstanceDescriptor, Limits},
};
use std::{
    future::Future,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll, Wake, Waker},
    thread::{self, Thread},
};

/// Lists the DirectX 12 adapters, checking each against the limits eframe's device descriptor in
/// `options` will require, and logs each one (name, type, driver, limits). Empty when this build
/// has no DirectX 12 backend (every platform but Windows) or `options` brings an instance of its
/// own (`WgpuSetup::Existing`).
///
/// The probe's instance is `probe_descriptor`'s: DirectX 12 alone, so it loads no Vulkan or
/// OpenGL driver, with the shader compiler the window will use. It does load the DirectX 12 driver
/// of each GPU, the one the window would use. The instance and its adapters are dropped before this
/// returns.
pub fn probe_dx12(options: &NativeOptions) -> Vec<Dx12Adapter> {
    find_dx12(options).into_iter().map(|(_, adapter)| adapter).collect()
}

/// [`probe_dx12`] with what each adapter says of itself.
pub(super) fn find_dx12(options: &NativeOptions) -> Vec<(AdapterInfo, Dx12Adapter)> {
    let (Some(descriptor), WgpuSetup::CreateNew(create)) =
        (probe_descriptor(options, Instance::enabled_backend_features()), &options.wgpu_options.wgpu_setup)
    else {
        return Vec::new();
    };
    let backends = descriptor.backends;
    let instance = Instance::new(descriptor);
    block_on(instance.enumerate_adapters(backends))
        .iter()
        .map(|adapter| {
            let info = adapter.get_info();
            let meets = meets_limits(&(create.device_descriptor)(adapter).required_limits, &adapter.limits());
            log::info!("graphics: DirectX 12 adapter {:?} ({:?}, driver {:?}), limits ok: {meets}", info.name, info.device_type, info.driver);
            let found = Dx12Adapter { device_type: info.device_type, meets_limits: meets };
            (info, found)
        })
        .collect()
}

/// The probe's instance for `options`: DirectX 12 alone, with the flags and backend options of the
/// window's own instance, the DirectX 12 shader compiler included (creating a DirectX 12 instance
/// loads its compiler, and `Auto` would load whichever `dxcompiler.dll` the DLL search path finds).
/// `None` when `enabled_backends` (`Instance::enabled_backend_features()`, the backends this build
/// has) lacks DirectX 12, since `Instance::new` panics with no backend for the platform, or when
/// `options` brings an instance of its own.
pub(super) fn probe_descriptor(options: &NativeOptions, enabled_backends: Backends) -> Option<InstanceDescriptor> {
    if !enabled_backends.contains(Backends::DX12) {
        return None;
    }
    let WgpuSetup::CreateNew(create) = &options.wgpu_options.wgpu_setup else {
        return None;
    };
    Some(InstanceDescriptor {
        backends: Backends::DX12,
        flags: create.instance_descriptor.flags,
        backend_options: create.instance_descriptor.backend_options.clone(),
        ..InstanceDescriptor::new_without_display_handle()
    })
}

/// Whether an adapter that `offered` these limits can create a device that `required` those.
pub(super) fn meets_limits(required: &Limits, offered: &Limits) -> bool {
    required.check_limits(offered)
}

/// Wakes the thread that waits in [`block_on`]. The flag is its own: a future that parks and
/// unparks this thread itself may consume the thread's park token, never this flag.
struct Signal {
    thread: Thread,
    woken: AtomicBool,
}

impl Wake for Signal {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.woken.store(true, Ordering::Release);
        self.thread.unpark();
    }
}

/// Runs `future` to completion on this thread, sleeping between wakes: `pollster`'s job, without a
/// dependency for one call.
pub(super) fn block_on<F: Future>(future: F) -> F::Output {
    let signal = Arc::new(Signal { thread: thread::current(), woken: AtomicBool::new(false) });
    let waker = Waker::from(Arc::clone(&signal));
    let mut cx = Context::from_waker(&waker);
    let mut future = std::pin::pin!(future);
    loop {
        if let Poll::Ready(value) = future.as_mut().poll(&mut cx) {
            return value;
        }
        // `park` may also return without a wake; only the flag says one came.
        while !signal.woken.swap(false, Ordering::Acquire) {
            thread::park();
        }
    }
}
