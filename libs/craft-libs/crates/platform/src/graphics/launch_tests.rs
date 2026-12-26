//! The second start: when it happens, with what, and what survives into it. eframe is a script
//! here: no window opens.

use super::{
    launch::{Attempt, Build, Configured, Failure, Launch, Second, configured, exit_code, second_start, start},
    order_tests::info,
    record::Record,
    *,
};
use eframe::{
    AppCreator, CreationContext, Error, Frame,
    egui::{self, ViewportBuilder},
    egui_wgpu::WgpuError,
    wgpu::{AdapterInfo, Backend},
};
use std::{
    cell::{Cell, RefCell},
    process::ExitCode,
    rc::Rc,
};

fn no_record() -> Rc<Record> {
    Rc::new(Record::start(None, "Test App"))
}

pub(super) struct Blank;

impl eframe::App for Blank {
    fn ui(&mut self, _: &mut egui::Ui, _: &mut Frame) {}
}

/// What eframe does with one start.
#[derive(Clone, Copy, Debug)]
enum Step {
    /// No adapter, device or surface: the app is never created.
    NoGraphics,
    /// An error of the window system, before the app.
    NoWindowSystem,
    /// The app is created, and the window closes normally.
    Runs,
    /// The app is created, and a graphics error ends it.
    DiesLater,
    /// The app is asked for, and refuses.
    Refused,
}

pub(super) fn graphics_error(text: &str) -> Error {
    Error::Wgpu(WgpuError::CustomNativeAdapterSelectionError(text.into()))
}

pub(super) const GPU: Dx12Adapter = Dx12Adapter { device_type: DeviceType::IntegratedGpu, meets_limits: true };
pub(super) const WARP: Dx12Adapter = Dx12Adapter { device_type: DeviceType::Cpu, meets_limits: true };
pub(super) const WINDOWS: Platform = Platform::Windows { dx12_graphics: true };
/// The backends wgpu has in a build for each system: these tests are about all of them, wherever
/// they run.
pub(super) const WINDOWS_BUILD: Backends = Backends::DX12.union(Backends::VULKAN).union(Backends::GL);
pub(super) const LINUX_BUILD: Backends = Backends::VULKAN.union(Backends::GL);
pub(super) const MAC_BUILD: Backends = Backends::METAL;

/// An app that gave no OpenGL probe, in a build that has `enabled`.
pub(super) fn build(enabled: Backends) -> Build {
    Build { enabled, try_opengl: None }
}

struct Run {
    result: eframe::Result,
    failure: Option<Failure>,
    /// The backends of each start.
    starts: Vec<Backends>,
    /// How many times the app's creator ran.
    created: usize,
}

pub(super) fn backends_of(options: &NativeOptions) -> Backends {
    match &options.wgpu_options.wgpu_setup {
        WgpuSetup::CreateNew(create) => create.instance_descriptor.backends,
        WgpuSetup::Existing(_) => Backends::empty(),
    }
}

/// Starts an app on `platform` with `WGPU_BACKEND` as `asked` and what the probe `found`; eframe
/// follows `script`, and a start past its end fails the test.
fn launch(platform: Platform, asked: Option<Backends>, found: &[Dx12Adapter], script: &[Step]) -> Run {
    launch_build(platform, if platform == Platform::Other { LINUX_BUILD } else { WINDOWS_BUILD }, asked, found, script)
}

fn launch_build(platform: Platform, enabled: Backends, asked: Option<Backends>, found: &[Dx12Adapter], script: &[Step]) -> Run {
    let created = Rc::new(Cell::new(0));
    let count = Rc::clone(&created);
    let refuses = script.iter().any(|step| matches!(step, Step::Refused));
    let creator: AppCreator<'_> = Box::new(move |_| {
        count.set(count.get() + 1);
        if refuses { Err("the app's own reason".into()) } else { Ok(Box::new(Blank)) }
    });
    let mut starts = Vec::new();
    let mut options = NativeOptions::default();
    if let (WgpuSetup::CreateNew(create), Some(asked)) = (&mut options.wgpu_options.wgpu_setup, asked) {
        // `WGPU_BACKEND` is read by eframe's default too, and off Windows only there.
        create.instance_descriptor.backends = asked;
    }
    let (result, failure) = start(
        "Test App",
        options,
        creator,
        build(enabled),
        |options| configured(options, platform, enabled, asked, None, |_| found.to_vec()),
        |name, options, creator| {
            assert_eq!(name, "Test App");
            let step = *script.get(starts.len()).unwrap_or_else(|| panic!("start {} was not expected", starts.len() + 1));
            starts.push(backends_of(&options));
            let create = |creator: AppCreator<'_>| creator(&CreationContext::_new_kittest(egui::Context::default())).map(drop);
            match step {
                Step::NoGraphics => Err(graphics_error(&format!("no luck {}", starts.len()))),
                Step::NoWindowSystem => Err(Error::UnsupportedConfiguration("no window system".into())),
                Step::Runs => create(creator).map_err(Error::AppCreation),
                Step::Refused => create(creator).map_err(Error::AppCreation),
                Step::DiesLater => {
                    create(creator).map_err(Error::AppCreation)?;
                    Err(graphics_error("lost while running"))
                }
            }
        },
        &no_record(),
    );
    Run { result, failure, starts, created: created.get() }
}

#[test]
fn a_start_that_works_is_the_only_one() {
    let run = launch(WINDOWS, None, &[GPU], &[Step::Runs]);
    assert!(run.result.is_ok());
    assert_eq!((run.starts, run.created, run.failure), (vec![Backends::DX12], 1, None));
}

#[test]
fn a_graphics_error_before_the_app_starts_once_more_on_other_graphics() {
    for (found, first, second) in [
        // No adapter was picked here (that takes real ones): DirectX 12 has nothing for the window.
        (&[GPU, WARP][..], Backends::DX12, Backends::GL),
        (&[GPU], Backends::DX12, Backends::GL),
        (&[], Backends::GL, Backends::DX12),
        // Both were there and what drew was OpenGL's GPU: WARP alone is still to try.
        (&[WARP], Backends::DX12 | Backends::GL, Backends::DX12),
    ] {
        let run = launch(WINDOWS, None, found, &[Step::NoGraphics, Step::Runs]);
        assert!(run.result.is_ok(), "{found:?}: {:?}", run.result);
        assert_eq!((run.starts, run.created, run.failure), (vec![first, second], 1, None), "{found:?}");
    }
}

#[test]
fn two_failures_say_what_each_start_tried() {
    let run = launch(WINDOWS, None, &[GPU], &[Step::NoGraphics, Step::NoGraphics]);
    assert!(run.result.is_err_and(|e| e.to_string().contains("no luck 2")), "the last error is the one returned");
    assert_eq!((run.starts, run.created), (vec![Backends::DX12, Backends::GL], 0));
    let attempts = vec![
        Attempt { backends: Backends::DX12, error: "Adapter selection failed: no luck 1".into() },
        Attempt { backends: Backends::GL, error: "Adapter selection failed: no luck 2".into() },
    ];
    assert_eq!(run.failure, Some(Failure { attempts, chosen_by_user: false }));
}

#[test]
fn there_is_never_a_third_start() {
    for found in [&[GPU][..], &[GPU, WARP], &[WARP], &[]] {
        let run = launch(WINDOWS, None, found, &[Step::NoGraphics, Step::NoGraphics]);
        assert_eq!((run.starts.len(), run.created), (2, 0), "{found:?}");
        assert_eq!(run.failure.map(|failure| failure.attempts.len()), Some(2), "{found:?}");
    }
}

#[test]
fn the_second_start_has_what_the_first_left_to_try() {
    let gpu = info("Some GPU", 1, 2, DeviceType::DiscreteGpu);
    let gl = AdapterInfo { backend: Backend::Gl, ..gpu.clone() };
    let warp = info("Microsoft Basic Render Driver", 0x1414, 0x8c, DeviceType::Cpu);
    let gl_software = AdapterInfo { backend: Backend::Gl, ..warp.clone() };
    let weak = Dx12Adapter { meets_limits: false, ..GPU };
    let (dx12, both) = (Backends::DX12, Backends::DX12 | Backends::GL);
    let second = |backends| Some(Second { backends, without: None });
    let without_gpu = Some(Second { backends: both, without: Some(gpu.clone()) });
    for (first, found, app_selects, picked, expected) in [
        // DirectX 12 has another GPU, or WARP.
        (dx12, &[GPU, GPU, WARP][..], false, Some(&gpu), without_gpu.clone()),
        (dx12, &[GPU, GPU], false, Some(&gpu), without_gpu.clone()),
        (dx12, &[GPU, WARP], false, Some(&gpu), without_gpu),
        // Or nothing that could draw.
        (dx12, &[GPU], false, Some(&gpu), second(Backends::GL)),
        (dx12, &[GPU, weak], false, Some(&gpu), second(Backends::GL)),
        (dx12, &[GPU, WARP], false, None, second(Backends::GL)),
        // WARP was picked: no GPU of DirectX 12 draws on the window.
        (dx12, &[GPU, WARP], false, Some(&warp), second(Backends::GL)),
        (dx12, &[GPU, GPU, WARP], false, Some(&warp), second(Backends::GL)),
        // The app's own selector could pick the same one again.
        (dx12, &[GPU, GPU, WARP], true, Some(&gpu), second(Backends::GL)),
        (both, &[WARP], false, Some(&gl), second(dx12)),
        (both, &[WARP], true, Some(&gl), second(dx12)),
        (both, &[WARP], false, None, second(dx12)),
        (both, &[WARP], false, Some(&gl_software), second(dx12)),
        (both, &[WARP], false, Some(&warp), None),
        (both, &[WARP], true, Some(&warp), None),
        (Backends::GL, &[], false, Some(&gl), second(dx12)),
    ] {
        let choice = Choice { backends: first, basis: Basis::Probed(found.to_vec()) };
        assert_eq!(second_start(&choice, app_selects, picked), expected, "{first:?}, {found:?}, {app_selects}, {picked:?}");
    }
    for basis in [Basis::Override, Basis::NoDx12Graphics] {
        assert_eq!(second_start(&Choice { backends: Backends::GL, basis }, false, Some(&gl)), None);
    }
}

/// The two starts with this machine's DirectX 12 adapters in the hands of their selectors, where the
/// probe `found` that: the backends of each, and what its selector picks among the adapters of them.
#[cfg(windows)]
fn picked(found: &[Dx12Adapter], configure_app: impl FnOnce(&mut NativeOptions)) -> Vec<(Backends, Result<DeviceType, String>)> {
    picked_in(&no_record(), build(WINDOWS_BUILD), found, configure_app)
}

#[cfg(windows)]
fn picked_in(
    record: &Rc<Record>,
    build: Build,
    found: &[Dx12Adapter],
    configure_app: impl FnOnce(&mut NativeOptions),
) -> Vec<(Backends, Result<DeviceType, String>)> {
    let mut options = NativeOptions::default();
    configure_app(&mut options);
    let adapters = order_tests::dx12_adapters(&NativeOptions::default());
    // WARP alone where the probe found no GPU.
    let gpu = found.iter().any(|adapter| adapter.device_type != DeviceType::Cpu);
    let mut picks = Vec::new();
    let _ = start(
        "Test App",
        options,
        Box::new(|_| Ok(Box::new(Blank))),
        build,
        |options| configured(options, WINDOWS, WINDOWS_BUILD, None, None, |_| found.to_vec()),
        |_, options, _| {
            assert!(picks.len() < 2, "a third start");
            let backends = backends_of(&options);
            let listed = |info: AdapterInfo| backends.contains(info.backend.into()) && (gpu || info.device_type == DeviceType::Cpu);
            let listed: Vec<_> = adapters.iter().filter(|adapter| listed(adapter.get_info())).cloned().collect();
            let pick = order_tests::selector(&options).expect("the order")(&listed, None);
            picks.push((backends, pick.map(|adapter| adapter.get_info().device_type)));
            Err(graphics_error("the adapter does not draw"))
        },
        record,
    );
    picks
}

#[cfg(windows)]
#[test]
fn the_adapter_that_failed_is_not_picked_again() {
    let usable = probe_dx12(&NativeOptions::default());
    let folder = record_tests::Folder::new();
    let picks = picked_in(&Rc::new(Record::start(Some(folder.file()), "Test App")), build(WINDOWS_BUILD), &usable, |_| {});
    let written = std::fs::read_to_string(folder.file()).expect("the record");
    let gpus = usable.iter().filter(|adapter| adapter.device_type != DeviceType::Cpu && adapter.meets_limits).count();
    match gpus {
        // The build machines: WARP alone, in the first start.
        0 => assert_eq!(picks, [(Backends::DX12 | Backends::GL, Ok(DeviceType::Cpu))]),
        1 => {
            assert_eq!(picks.len(), 2, "{picks:?}");
            assert_ne!(picks[0].1, Ok(DeviceType::Cpu));
            assert_eq!(picks[1], (Backends::DX12 | Backends::GL, Ok(DeviceType::Cpu)));
            assert!(written.contains("\nStart 1: DirectX 12\n") && written.contains("\nStart 2: DirectX 12, OpenGL, without "), "{written}");
        }
        _ => assert!(picks.len() == 2 && picks[1].0 == Backends::DX12 | Backends::GL, "{picks:?}"),
    }
    assert_eq!(picked(&[WARP], |_| {}), [(Backends::DX12 | Backends::GL, Ok(DeviceType::Cpu))], "WARP failed, and is all there is");
}

/// Without OpenGL, what comes after a GPU is still the other adapters of DirectX 12, and never that GPU.
#[cfg(windows)]
#[test]
fn an_opengl_that_does_not_load_leaves_warp_for_the_second_start() {
    let dead = Build { enabled: WINDOWS_BUILD, try_opengl: Some(Box::new(|| opengl::Answer::Ended(None))) };
    let picks = picked_in(&no_record(), dead, &[GPU, WARP], |_| {});
    assert_eq!(picks.last(), Some(&(Backends::DX12, Ok(DeviceType::Cpu))), "{picks:?}");
}

/// The way of `examples/no_graphics.rs`.
#[cfg(windows)]
#[test]
fn an_apps_own_selector_is_used_in_both_starts() {
    let refuses = |options: &mut NativeOptions| {
        if let WgpuSetup::CreateNew(create) = &mut options.wgpu_options.wgpu_setup {
            create.native_adapter_selector = Some(std::sync::Arc::new(|_, _| Err("the app's".into())));
        }
    };
    let both = Backends::DX12 | Backends::GL;
    for (found, starts) in [(&[GPU, WARP][..], [Backends::DX12, Backends::GL]), (&[WARP], [both, Backends::DX12])] {
        assert_eq!(picked(found, refuses), starts.map(|backends| (backends, Err("the app's".into()))), "{found:?}");
    }
}

#[test]
fn nothing_is_tried_again_when_there_is_nothing_else_to_try() {
    let x86 = Platform::Windows { dx12_graphics: false };
    for (platform, asked, found, first, chosen_by_user) in [
        // The user asked for exactly that.
        (WINDOWS, Some(Backends::GL), &[GPU][..], Backends::GL, true),
        (WINDOWS, Some(Backends::DX12), &[GPU], Backends::DX12, true),
        (Platform::Other, Some(Backends::GL), &[], Backends::GL, true),
        // DirectX 12 fails in every 32-bit build.
        (x86, None, &[GPU], Backends::GL, false),
    ] {
        let run = launch(platform, asked, found, &[Step::NoGraphics]);
        assert_eq!((run.starts, run.created), (vec![first], 0), "{platform:?} {asked:?} {found:?}");
        assert!(matches!(run.result, Err(Error::Wgpu(_))));
        let failure = run.failure.expect("no window, for want of graphics");
        assert_eq!((failure.attempts.len(), failure.chosen_by_user), (1, chosen_by_user), "{platform:?} {asked:?} {found:?}");
    }
}

#[test]
fn off_windows_there_is_one_start_and_its_backends_are_the_ones_of_that_build() {
    for enabled in [LINUX_BUILD, MAC_BUILD] {
        let run = launch_build(Platform::Other, enabled, None, &[], &[Step::NoGraphics]);
        assert_eq!((run.starts.len(), run.created), (1, 0));
        let failure = run.failure.expect("no window, for want of graphics");
        assert_eq!(failure.attempts.iter().map(|a| a.backends).collect::<Vec<_>>(), [enabled]);
        assert!(!failure.chosen_by_user);
    }
}

/// What the options are to `Launch` in an app that brings an instance of its own (which would take
/// a real device here): nothing chosen, and no backends to see.
#[test]
fn an_apps_own_instance_is_tried_once() {
    let mut starts = 0;
    let own_instance = |options: &mut NativeOptions| {
        set_backends(options, Backends::empty());
        Configured { choice: None, chosen_by_user: false }
    };
    let (result, failure) = start(
        "Test App",
        NativeOptions::default(),
        Box::new(|_| Ok(Box::new(Blank))),
        build(WINDOWS_BUILD),
        own_instance,
        |_, _, _| {
            starts += 1;
            assert_eq!(starts, 1, "a second start");
            Err(graphics_error("no luck"))
        },
        &no_record(),
    );
    assert!(result.is_err());
    let attempts = vec![Attempt { backends: Backends::empty(), error: "Adapter selection failed: no luck".into() }];
    assert_eq!(failure, Some(Failure { attempts, chosen_by_user: false }));
}

#[test]
fn the_user_chose_only_what_the_instance_has() {
    let by_user = |platform, enabled, asked, instance: Backends| {
        let mut options = NativeOptions::default();
        set_backends(&mut options, instance);
        configured(&mut options, platform, enabled, asked, None, |_| vec![GPU]).chosen_by_user
    };
    let (gl, vulkan) = (Backends::GL, Backends::VULKAN);
    assert!(by_user(Platform::Other, LINUX_BUILD, Some(gl), gl));
    assert!(by_user(Platform::Other, LINUX_BUILD, Some(gl), gl | Backends::DX12), "the rest is not in the build");
    assert!(!by_user(Platform::Other, LINUX_BUILD, Some(gl), vulkan), "the app put another in its place");
    assert!(!by_user(Platform::Other, LINUX_BUILD, None, LINUX_BUILD));
    assert!(by_user(WINDOWS, WINDOWS_BUILD, Some(gl), LINUX_BUILD));
    assert!(!by_user(WINDOWS, WINDOWS_BUILD, None, gl));
}

#[test]
fn an_error_that_is_not_about_graphics_is_returned_as_it_is() {
    let run = launch(WINDOWS, None, &[GPU], &[Step::NoWindowSystem]);
    assert!(matches!(run.result, Err(Error::UnsupportedConfiguration(_))));
    assert_eq!((run.starts.len(), run.created, run.failure), (1, 0, None));
    let run = launch(WINDOWS, None, &[GPU], &[Step::NoGraphics, Step::NoWindowSystem]);
    assert!(matches!(run.result, Err(Error::UnsupportedConfiguration(_))));
    assert_eq!((run.starts.len(), run.created, run.failure), (2, 0, None));
}

#[test]
fn nothing_starts_again_once_the_app_was_created() {
    let run = launch(WINDOWS, None, &[GPU], &[Step::DiesLater]);
    assert!(run.result.is_err_and(|e| e.to_string().contains("lost while running")));
    assert_eq!((run.starts.len(), run.created, run.failure), (1, 1, None));
    let run = launch(WINDOWS, None, &[GPU], &[Step::NoGraphics, Step::DiesLater]);
    assert!(run.result.is_err_and(|e| e.to_string().contains("lost while running")));
    assert_eq!((run.starts.len(), run.created, run.failure), (2, 1, None));
    let run = launch(WINDOWS, None, &[GPU], &[Step::Refused]);
    assert!(run.result.is_err_and(|e| e.to_string().contains("the app's own reason")));
    assert_eq!((run.starts.len(), run.created, run.failure), (1, 1, None));
}

/// `NativeOptions::clone` leaves both hooks behind. The window's must reach the second start; the
/// event loop's is spent on the loop eframe builds once and keeps.
#[test]
fn the_window_hook_reaches_the_second_start_and_runs_once() {
    let (window_hook_ran, loop_hook_seen) = (Rc::new(Cell::new(0)), RefCell::new(Vec::new()));
    let ran = Rc::clone(&window_hook_ran);
    let options = NativeOptions {
        viewport: ViewportBuilder::default().with_title("Hooked").with_app_id("com.example.hooked"),
        window_builder: Some(Box::new(move |viewport| {
            ran.set(ran.get() + 1);
            viewport.with_min_inner_size([321.0, 123.0])
        })),
        event_loop_builder: Some(Box::new(|_| {})),
        persist_window: false,
        ..Default::default()
    };
    let mut windows = Vec::new();
    let (result, _) = start(
        "Test App",
        options,
        Box::new(|_| Ok(Box::new(Blank))),
        build(WINDOWS_BUILD),
        |options| configured(options, WINDOWS, WINDOWS_BUILD, None, None, |_| vec![GPU]),
        |_, mut options, _| {
            assert!(windows.len() < 2, "a third start");
            loop_hook_seen.borrow_mut().push(options.event_loop_builder.is_some());
            assert!(!options.persist_window, "the other options are kept");
            let hook = options.window_builder.take().expect("the window hook is lost");
            windows.push(hook(options.viewport));
            if windows.len() == 1 { Err(graphics_error("first")) } else { Ok(()) }
        },
        &no_record(),
    );
    assert!(result.is_ok());
    let expected = ViewportBuilder::default().with_title("Hooked").with_app_id("com.example.hooked").with_min_inner_size([321.0, 123.0]);
    assert_eq!(windows, vec![expected.clone(), expected]);
    assert_eq!(window_hook_ran.get(), 1, "an FnOnce hook runs once");
    assert_eq!(*loop_hook_seen.borrow(), [true, false]);
}

#[test]
fn an_app_without_a_window_hook_gets_none() {
    let mut seen = Vec::new();
    let (_, _) = start(
        "Test App",
        NativeOptions::default(),
        Box::new(|_| Ok(Box::new(Blank))),
        build(WINDOWS_BUILD),
        |options| configured(options, WINDOWS, WINDOWS_BUILD, None, None, |_| vec![GPU]),
        |_, options, _| {
            assert!(seen.len() < 2, "a third start");
            seen.push(options.window_builder.is_some());
            Err(graphics_error("always"))
        },
        &no_record(),
    );
    assert_eq!(seen, [false, false]);
}

/// What [`Launch`] says when the starts of `script` go as they do: each title and body.
fn told(launch: Launch, script: &[Step]) -> Vec<(String, String)> {
    let mut said = Vec::new();
    let mut steps = script.iter();
    let options = NativeOptions { viewport: ViewportBuilder::default().with_title("Test App"), ..Default::default() };
    let (result, told) = launch.run_with(
        options,
        Box::new(|_| Ok(Box::new(Blank))),
        build(WINDOWS_BUILD),
        |options, _| configured(options, WINDOWS, WINDOWS_BUILD, None, None, |_| vec![GPU]),
        |_, _, creator| match steps.next() {
            Some(Step::NoGraphics) => Err(graphics_error("no luck")),
            Some(Step::NoWindowSystem) => Err(Error::UnsupportedConfiguration("no window system".into())),
            Some(Step::DiesLater) => {
                creator(&CreationContext::_new_kittest(egui::Context::default())).map_err(Error::AppCreation)?;
                Err(graphics_error("lost while running"))
            }
            Some(Step::Runs) => Ok(()),
            step => panic!("not in this test: {step:?}"),
        },
        |title, body| said.push((title.to_owned(), body.to_owned())),
    );
    assert_eq!(result.is_ok(), matches!(script.last(), Some(Step::Runs)), "the error is returned whether or not it is told");
    assert_eq!(told, !said.is_empty(), "the caller knows whether the error was said");
    said
}

#[test]
fn the_person_is_told_only_when_no_start_found_graphics() {
    let said = told(Launch::new("test-app"), &[Step::NoGraphics, Step::NoGraphics]);
    assert_eq!(said.len(), 1, "once, after the last start");
    assert_eq!(said[0].0, "Test App could not start", "the window's title, not the id");
    assert!(said[0].1.contains("- DirectX 12: ") && said[0].1.contains("- OpenGL: "), "{}", said[0].1);
    for script in
        [&[Step::Runs][..], &[Step::NoGraphics, Step::Runs], &[Step::NoWindowSystem], &[Step::DiesLater], &[Step::NoGraphics, Step::DiesLater]]
    {
        assert_eq!(told(Launch::new("test-app"), script), [], "{script:?}");
    }
}

#[test]
fn the_person_is_told_in_the_apps_words() {
    let text = FailureText { title: "O {app} não abriu".into(), ..Default::default() };
    let said = told(Launch::new("test-app").failure_text(text), &[Step::NoGraphics, Step::NoGraphics]);
    assert_eq!(said[0].0, "O Test App não abriu");
}

#[test]
fn an_error_is_said_once_and_always_leaves_a_failure() {
    let failed = || Err(graphics_error("no luck"));
    for (result, told, code, expected) in [
        (Ok(()), false, ExitCode::SUCCESS, ""),
        (failed(), true, ExitCode::FAILURE, ""),
        // A graphics error after the app was created is nobody's yet.
        (failed(), false, ExitCode::FAILURE, "Error: WGPU error: Adapter selection failed: no luck\n"),
    ] {
        let mut stderr = Vec::new();
        assert_eq!(exit_code(&result, told, &mut stderr), code, "{result:?} {told}");
        assert_eq!(String::from_utf8_lossy(&stderr), expected, "{result:?} {told}");
    }
}
