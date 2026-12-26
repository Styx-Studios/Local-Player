//! The probe's instance, the real probe, `configure` reading the environment, `set_backends` and
//! the probe's executor.

use super::probe::{meets_limits, probe_descriptor};
use super::*;
use super::{launch::configure_recorded, record::Record, record_tests::Folder};
use eframe::wgpu::{InstanceFlags, Limits};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::SeqCst},
        mpsc,
    },
    task::{Context, Poll, Waker},
    time::Duration,
};

/// Options as `configure` leaves them on Windows before the probe: FXC.
fn windows_options() -> NativeOptions {
    let mut options = NativeOptions::default();
    configure_for(&mut options, Platform::Windows { dx12_graphics: true }, Some(Backends::DX12), None, |_| Vec::new());
    options
}

fn with_instance(options: &mut NativeOptions, edit: impl FnOnce(&mut eframe::wgpu::InstanceDescriptor)) {
    if let WgpuSetup::CreateNew(create) = &mut options.wgpu_options.wgpu_setup {
        edit(&mut create.instance_descriptor);
    }
}

// --- The probe's instance ---

#[test]
fn the_probe_instance_has_dx12_alone_with_the_windows_compiler_and_flags() {
    for flags in [InstanceFlags::empty(), InstanceFlags::all()] {
        let mut options = NativeOptions::default();
        with_instance(&mut options, |d| {
            // The window's own instance may hold more backends: the probe never does.
            d.backends = Backends::all();
            d.flags = flags;
            d.backend_options.dx12.shader_compiler = Dx12Compiler::DynamicDxc { dxc_path: "probe/dxcompiler.dll".into() };
        });
        let built = probe_descriptor(&options, Backends::all());
        let Some(descriptor) = built else { panic!("no probe instance for a CreateNew setup on a build with DirectX 12") };
        assert_eq!(descriptor.backends, Backends::DX12, "the probe would load other drivers");
        assert_eq!(descriptor.flags, flags);
        assert!(
            matches!(&descriptor.backend_options.dx12.shader_compiler, Dx12Compiler::DynamicDxc { dxc_path } if dxc_path == "probe/dxcompiler.dll"),
            "the probe must load the compiler the window loads: {:?}",
            descriptor.backend_options.dx12.shader_compiler
        );
    }
}

#[test]
fn no_probe_instance_where_wgpu_has_no_dx12() {
    // `Instance::new` panics when the build has no backend for the platform.
    assert!(probe_descriptor(&windows_options(), Backends::VULKAN | Backends::GL).is_none());
    assert!(probe_descriptor(&windows_options(), Backends::empty()).is_none());
}

#[test]
fn the_limits_check_compares_what_is_required_with_what_is_offered() {
    let (full, small) = (Limits::default(), Limits::downlevel_webgl2_defaults());
    assert!(meets_limits(&small, &full));
    assert!(meets_limits(&full, &full));
    assert!(!meets_limits(&full, &small));
}

/// `WgpuSetup::Existing` needs a real device: WARP's, which every Windows 10+ has.
#[cfg(windows)]
#[test]
fn an_existing_setup_is_left_alone() {
    use eframe::{
        egui_wgpu::WgpuSetupExisting,
        wgpu::{DeviceDescriptor, Instance, RequestAdapterOptions},
    };
    // The probe's own instance: DirectX 12 with FXC, never a `dxcompiler.dll` from the DLL path.
    let descriptor = probe_descriptor(&windows_options(), Backends::all()).expect("a DirectX 12 build");
    let instance = Instance::new(descriptor);
    let warp = RequestAdapterOptions { force_fallback_adapter: true, ..Default::default() };
    let adapter = probe::block_on(instance.request_adapter(&warp)).expect("WARP, the DirectX 12 software adapter");
    let (device, queue) = probe::block_on(adapter.request_device(&DeviceDescriptor::default())).expect("a WARP device");
    let mut options = NativeOptions::default();
    options.wgpu_options.wgpu_setup = WgpuSetup::Existing(WgpuSetupExisting { instance, adapter, device, queue });
    assert!(probe_descriptor(&options, Backends::all()).is_none());
    assert_eq!(probe_dx12(&options), Vec::new());
    let probed = std::cell::Cell::new(false);
    let choice = configure_for(&mut options, Platform::Windows { dx12_graphics: true }, None, None, |_| {
        probed.set(true);
        Vec::new()
    });
    assert_eq!(choice, None);
    assert!(!probed.get(), "the probe ran for an app that brings its own instance");
    set_backends(&mut options, Backends::GL);
    assert!(matches!(options.wgpu_options.wgpu_setup, WgpuSetup::Existing(_)));
}

// --- The real probe ---

/// Runs on every Windows, CI included: a runner without a GPU still has WARP (`[Cpu]`).
#[cfg(windows)]
#[test]
fn the_real_probe_finds_dx12_adapters_and_checks_their_limits() {
    let options = windows_options();
    let found = probe_dx12(&options);
    assert!(
        !found.is_empty(),
        "DirectX 12 listed no adapter, not even WARP, which every Windows 10+ has: the probe's instance did not \
         initialize (its shader compiler did not load?) or enumerated nothing, and every app would start on OpenGL"
    );
    assert!(
        found.iter().any(|a| a.meets_limits),
        "no DirectX 12 adapter, not even WARP, meets eframe's limits: {found:?}; the limits check is wrong"
    );
    // A device no adapter can give: the check must say so for every one of them.
    let mut impossible = windows_options();
    if let WgpuSetup::CreateNew(create) = &mut impossible.wgpu_options.wgpu_setup {
        let base = Arc::clone(&create.device_descriptor);
        create.device_descriptor = Arc::new(move |adapter| {
            let mut descriptor = base(adapter);
            descriptor.required_limits.max_texture_dimension_2d = u32::MAX;
            descriptor
        });
    }
    let refused = probe_dx12(&impossible);
    assert!(!refused.is_empty() && refused.iter().all(|a| !a.meets_limits), "{refused:?}");
}

#[cfg(not(windows))]
#[test]
fn the_probe_finds_nothing_where_wgpu_has_no_dx12() {
    assert_eq!(probe_dx12(&NativeOptions::default()), Vec::new());
}

/// The real probe on this machine: the adapters it finds and how long it takes:
/// `cargo test -p craft-platform --all-features probe_on_this_machine -- --ignored --nocapture`.
#[test]
#[ignore = "timing only; run by hand to measure the probe"]
fn probe_on_this_machine() {
    let options = windows_options();
    for round in 0..3 {
        let start = std::time::Instant::now();
        let adapters = probe_dx12(&options);
        let elapsed = start.elapsed();
        println!("probe {round}: {elapsed:?}, {adapters:?}, backends {:?}", choose_backends(None, &adapters, true));
    }
}

// --- `configure` itself, with the environment it reads ---

const CHILD: &str = "CRAFT_PLATFORM_GRAPHICS_CHILD";
const CHILD_TEST: &str = "graphics::probe_tests::configure_in_a_child";

/// The child side of [`configure_reads_the_environment_and_probes`]: `configure` as an app calls
/// it, with the variables the parent set. Without [`CHILD`] it does nothing. No window is created.
#[test]
fn configure_in_a_child() {
    let Ok(case) = std::env::var(CHILD) else { return };
    let mut options = NativeOptions::default();
    let choice = configure(&mut options);
    // An app that opens with `Launch` gets the same, with the record of it.
    let folder = Folder::new();
    let record = Record::start(Some(folder.file()), "child");
    let mut recorded = NativeOptions::default();
    let configured = configure_recorded(&mut recorded, &record);
    assert_eq!(configured.choice, choice);
    let on_windows = if cfg!(windows) { matches!(case.as_str(), "backend" | "compiler") } else { case == "backend" };
    assert_eq!(configured.chosen_by_user, on_windows, "{case}");
    assert_eq!(instance_of(&recorded).map(|(b, _)| b), instance_of(&options).map(|(b, _)| b));
    let written = std::fs::read_to_string(folder.file()).expect("the record");
    // The "compiler" case asks for DirectX 12, which only a Windows build has. What each value does on
    // each system is in `record_tests`; here, that the variables are the ones read.
    let ignored = case == "unknown name" || (case == "compiler" && !cfg!(windows));
    assert_eq!(written.contains("WGPU_BACKEND names no backend this build has: ignored\n"), ignored, "{written}");
    let probed = cfg!(windows) && matches!(case.as_str(), "probe" | "unknown name");
    assert_eq!(written.contains("Looking for DirectX 12 adapters\n"), probed, "{written}");
    assert_eq!(written.contains("Found: "), probed, "WARP at least: {written}");
    if !cfg!(windows) {
        assert_eq!(choice, None, "off Windows eframe's default stays");
        let backends = instance_of(&options).map_or(Backends::empty(), |(b, _)| b);
        let has_one = !(backends & eframe::wgpu::Instance::enabled_backend_features()).is_empty();
        assert!(has_one, "an instance with no backend of this build opens no window: {backends:?}");
        assert_eq!(backends == Backends::GL, case == "backend", "WGPU_BACKEND=gl is eframe's to read here: {backends:?}");
        return;
    }
    let Some(choice) = choice else { panic!("configure did nothing on Windows") };
    let Some((backends, compiler)) = (match &options.wgpu_options.wgpu_setup {
        WgpuSetup::CreateNew(create) => {
            Some((create.instance_descriptor.backends, create.instance_descriptor.backend_options.dx12.shader_compiler.clone()))
        }
        WgpuSetup::Existing(_) => None,
    }) else {
        panic!("eframe's default setup is CreateNew")
    };
    assert_eq!(backends, choice.backends);
    match case.as_str() {
        "backend" => {
            assert_eq!(choice, Choice { backends: Backends::GL, basis: Basis::Override }, "WGPU_BACKEND=gl");
            assert!(matches!(compiler, Dx12Compiler::Fxc), "{compiler:?}");
        }
        "compiler" => assert!(matches!(compiler, Dx12Compiler::Auto), "WGPU_DX12_COMPILER=auto: {compiler:?}"),
        // `WGPU_BACKEND=xyz` chooses nothing: the same as without it.
        "probe" | "unknown name" => {
            assert!(matches!(compiler, Dx12Compiler::Fxc), "{compiler:?}");
            let Basis::Probed(found) = &choice.basis else { panic!("no WGPU_BACKEND, and no probe: {choice:?}") };
            assert!(!found.is_empty(), "the real probe found nothing, not even WARP");
            assert_eq!(choice.backends, choose_backends(None, found, true));
        }
        other => panic!("unknown case {other}"),
    }
}

/// `configure` reads `WGPU_BACKEND` and `WGPU_DX12_COMPILER` and, without them, probes. Tests
/// can't set environment variables (`set_var` is unsafe, and unsafe code is forbidden), so each case
/// runs [`configure_in_a_child`] in a child process of this test binary.
#[test]
fn configure_reads_the_environment_and_probes() {
    let cases: [(&str, &[(&str, &str)]); 4] = [
        ("backend", &[("WGPU_BACKEND", "gl")]),
        ("compiler", &[("WGPU_BACKEND", "dx12"), ("WGPU_DX12_COMPILER", "auto")]),
        ("probe", &[]),
        ("unknown name", &[("WGPU_BACKEND", "xyz")]),
    ];
    for (case, vars) in cases {
        let mut child = std::process::Command::new(std::env::current_exe().expect("this test binary"));
        child.args(["--exact", CHILD_TEST, "--test-threads=1"]).env(CHILD, case);
        child.env_remove("WGPU_BACKEND").env_remove("WGPU_DX12_COMPILER");
        for (name, value) in vars {
            child.env(name, value);
        }
        let out = child.output().expect("the child test runs");
        let stdout = String::from_utf8_lossy(&out.stdout);
        // `--exact` matching nothing would pass too, so the child must report this one test.
        assert!(out.status.success() && stdout.contains("1 passed"), "case {case}:\n{stdout}{}", String::from_utf8_lossy(&out.stderr));
    }
}

// --- `set_backends` ---

/// Options that never went through `configure` (eframe's default compiler is `Auto`), as a
/// second start may build them: the backends, and the compiler rule of `configure` with them.
#[test]
fn set_backends_writes_the_backends_and_the_compiler_rule() {
    for backends in [Backends::GL, Backends::DX12, Backends::DX12 | Backends::GL] {
        let mut options = NativeOptions::default();
        set_backends_for(&mut options, backends, None);
        assert!(matches!(instance_of(&options), Some((b, Dx12Compiler::Fxc)) if b == backends), "{backends:?}: {:?}", instance_of(&options));
        let mut options = NativeOptions::default();
        set_backends_for(&mut options, backends, Some(Dx12Compiler::Auto));
        assert!(matches!(instance_of(&options), Some((b, Dx12Compiler::Auto)) if b == backends));
    }
    // The public one reads `WGPU_DX12_COMPILER`: without it, FXC.
    if Dx12Compiler::from_env().is_none() {
        let mut options = NativeOptions::default();
        set_backends(&mut options, Backends::DX12);
        assert!(matches!(instance_of(&options), Some((Backends::DX12, Dx12Compiler::Fxc))), "{:?}", instance_of(&options));
    }
}

fn instance_of(options: &NativeOptions) -> Option<(Backends, Dx12Compiler)> {
    match &options.wgpu_options.wgpu_setup {
        WgpuSetup::CreateNew(create) => {
            Some((create.instance_descriptor.backends, create.instance_descriptor.backend_options.dx12.shader_compiler.clone()))
        }
        WgpuSetup::Existing(_) => None,
    }
}

// --- The executor ---

/// `f` on its own thread, failing (not hanging the job) when it takes longer than five seconds.
fn within_five_seconds<T: Send + 'static>(what: &str, f: impl FnOnce() -> T + Send + 'static) -> T {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(f());
    });
    match receiver.recv_timeout(Duration::from_secs(5)) {
        Ok(value) => value,
        Err(e) => panic!("{what}: block_on never returned ({e})"),
    }
}

/// Pending until another thread sets `done` and wakes the waker it left; counts its polls.
struct WakeLater {
    polls: usize,
    done: Arc<AtomicBool>,
    waker: Arc<Mutex<Option<Waker>>>,
}

impl Future for WakeLater {
    type Output = usize;

    fn poll(mut self: std::pin::Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        self.polls += 1;
        if self.done.load(SeqCst) {
            return Poll::Ready(self.polls);
        }
        // `done` is not read again here: the wake that follows it is what brings the next poll, so
        // the count is exactly 2 whatever the threads' timing.
        *self.waker.lock().unwrap() = Some(cx.waker().clone());
        Poll::Pending
    }
}

#[test]
fn block_on_waits_for_a_wake_from_another_thread() {
    assert_eq!(within_five_seconds("a ready future", || probe::block_on(std::future::ready(7))), 7);
    let pending = WakeLater { polls: 0, done: Arc::new(AtomicBool::new(false)), waker: Arc::new(Mutex::new(None)) };
    let (done, slot) = (pending.done.clone(), pending.waker.clone());
    let waker_thread = std::thread::spawn(move || {
        // Wait for the first poll to leave its waker, then finish and wake it.
        let waker = loop {
            if let Some(waker) = slot.lock().unwrap().take() {
                break waker;
            }
            std::thread::sleep(Duration::from_millis(1));
        };
        // Long enough for an executor that polls without waiting for the wake to show it.
        std::thread::sleep(Duration::from_millis(20));
        done.store(true, SeqCst);
        waker.wake();
    });
    // Once to start, once after the wake: no busy polling, and a spurious unpark is not a wake.
    let polls = within_five_seconds("a wake from another thread", move || probe::block_on(pending));
    assert_eq!(polls, 2, "polled {polls} times");
    assert!(waker_thread.join().is_ok());
}

/// Wakes itself, then parks and unparks its own thread, as code under a future may: the thread's
/// park token is gone, and only the executor's own record of the wake is left.
struct WakeThenEatTheToken {
    polled: bool,
}

impl Future for WakeThenEatTheToken {
    type Output = &'static str;

    fn poll(mut self: std::pin::Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        if self.polled {
            return Poll::Ready("woken");
        }
        self.polled = true;
        cx.waker().wake_by_ref();
        std::thread::park_timeout(Duration::from_millis(50));
        Poll::Pending
    }
}

#[test]
fn block_on_keeps_a_wake_whose_park_token_was_consumed() {
    let got = within_five_seconds("a wake whose park token was consumed", || probe::block_on(WakeThenEatTheToken { polled: false }));
    assert_eq!(got, "woken");
}
