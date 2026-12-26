//! The file a start leaves: what is in it, when it is written, and what happens when it can't be.

use super::{
    launch::{Configured, Launch, configure_asked, configured},
    launch_tests::{LINUX_BUILD, WINDOWS_BUILD, build},
    order_tests::info,
    record::{Record, adapter, chosen, compiler, start},
    *,
};
use eframe::{
    CreationContext, Error, Frame,
    egui::{self, ViewportBuilder},
    egui_wgpu::WgpuError,
    wgpu::{AdapterInfo, Backend},
};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

/// A folder of this test's own, removed at the end.
pub(super) struct Folder(PathBuf);

impl Folder {
    pub(super) fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let name = format!("craft-platform-graphics-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let folder = Self(std::env::temp_dir().join(name));
        fs::create_dir_all(&folder.0).expect("a folder for the test");
        folder
    }

    pub(super) fn file(&self) -> PathBuf {
        self.0.join("settings").join("graphics.log")
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Blank;

impl eframe::App for Blank {
    fn ui(&mut self, _: &mut egui::Ui, _: &mut Frame) {}
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_default()
}

fn graphics_error(text: &str) -> Error {
    Error::Wgpu(WgpuError::CustomNativeAdapterSelectionError(text.into()))
}

const GPU: Dx12Adapter = Dx12Adapter { device_type: DeviceType::IntegratedGpu, meets_limits: true };

/// Opens an app that records in `path`; `outcomes` is what each start gives, `None` for a window
/// that opened and closed. Returns the message to the person, if any.
fn open(path: Option<PathBuf>, outcomes: Vec<Option<Error>>) -> Option<String> {
    let mut outcomes = outcomes.into_iter();
    let mut said = None;
    let options = NativeOptions { viewport: ViewportBuilder::default().with_title("Test App"), ..Default::default() };
    let _ = Launch::new("test-app").record_in(path).run_with(
        options,
        Box::new(|_| Ok(Box::new(Blank))),
        build(WINDOWS_BUILD),
        |options, record| {
            configured(options, Platform::Windows { dx12_graphics: true }, WINDOWS_BUILD, None, None, |_| {
                record.line("the probe");
                vec![GPU]
            })
        },
        |_, _, creator| match outcomes.next().expect("no more starts") {
            Some(error @ Error::Wgpu(_)) => Err(error),
            other => {
                creator(&CreationContext::_new_kittest(egui::Context::default())).map_err(Error::AppCreation)?;
                other.map_or(Ok(()), Err)
            }
        },
        |_, body| said = Some(body.to_owned()),
    );
    said
}

fn header() -> String {
    format!("Graphics of test-app ({} {})\n", std::env::consts::OS, std::env::consts::ARCH)
}

#[test]
fn the_record_has_the_decision_both_starts_and_their_errors() {
    let folder = Folder::new();
    let said = open(Some(folder.file()), vec![Some(graphics_error("no luck")), Some(graphics_error("none\n  at all"))]);
    let expected = "\
the probe
Backends: DirectX 12 (from what DirectX 12 has here); DirectX 12 shader compiler: FXC
Start 1: DirectX 12
Start 1 failed: Adapter selection failed: no luck
Start 2: OpenGL
Start 2 failed: Adapter selection failed: none at all
";
    assert_eq!(read(&folder.file()), header() + expected);
    let said = said.expect("the person is told");
    assert!(said.ends_with(&format!("The details are in this file:\n{}", folder.file().display())), "{said}");
}

#[test]
fn every_opening_starts_the_file_over() {
    let folder = Folder::new();
    open(Some(folder.file()), vec![Some(graphics_error("the old one")), None]);
    assert!(read(&folder.file()).contains("the old one"));
    open(Some(folder.file()), vec![None]);
    let now = read(&folder.file());
    assert!(now.starts_with(&header()) && !now.contains("the old one"), "{now}");
    assert!(now.contains("Start 1: DirectX 12\nThe window opened"), "{now}");
}

#[test]
fn each_line_is_in_the_file_before_the_step_it_announces() {
    // A driver that faults takes the process with it: nothing written later would be there.
    let folder = Folder::new();
    let record = Record::start(Some(folder.file()), "test-app");
    assert_eq!(read(&folder.file()), header());
    record.line("Start 1: OpenGL");
    assert_eq!(read(&folder.file()), header() + "Start 1: OpenGL\n");
}

#[test]
fn without_a_path_nothing_is_written() {
    let record = Record::start(None, "test-app");
    record.line("nowhere");
    assert_eq!(record.path(), None);
    let said = open(None, vec![Some(graphics_error("a")), Some(graphics_error("b"))]).expect("the person is told");
    assert!(!said.contains("this file"), "{said}");
}

#[test]
fn a_record_that_cannot_be_written_stops_nothing() {
    let folder = Folder::new();
    // A file where the folder should be, and a folder where the file should be.
    let blocked = folder.0.join("settings");
    fs::write(&blocked, "in the way").expect("the obstacle");
    for path in [folder.file(), folder.0.clone()] {
        assert_eq!(open(Some(path.clone()), vec![None]), None, "the app opened: {path:?}");
        let said = open(Some(path.clone()), vec![Some(graphics_error("a")), Some(graphics_error("b"))]).expect("the person is told");
        assert!(!said.contains("this file"), "it points at a file that isn't there: {said}");
    }
    assert_eq!(read(&blocked), "in the way");
}

#[test]
fn an_error_of_the_app_leaves_only_its_kind() {
    // The app's own errors may name the person's files.
    let folder = Folder::new();
    open(Some(folder.file()), vec![Some(Error::AppCreation("can't read C:/Users/someone/secret plans.txt".into()))]);
    let now = read(&folder.file());
    assert!(now.contains("Ended with an error of the app\n") && !now.contains("secret"), "{now}");
    open(Some(folder.file()), vec![Some(Error::UnsupportedConfiguration("no such mode".into()))]);
    assert!(read(&folder.file()).contains("Ended with an error: unsupported configuration: no such mode\n"));
}

#[test]
fn an_adapter_is_its_name_kind_and_driver() {
    let info = AdapterInfo {
        name: "Intel(R) UHD Graphics 630".into(),
        driver: "31.0.101.2140".into(),
        ..AdapterInfo::new(DeviceType::IntegratedGpu, Backend::Dx12)
    };
    assert_eq!(adapter(&info), "Intel(R) UHD Graphics 630 (DirectX 12, IntegratedGpu, driver 31.0.101.2140)");
    let info = AdapterInfo { name: "Some GPU".into(), ..AdapterInfo::new(DeviceType::Other, Backend::Gl) };
    assert_eq!(adapter(&info), "Some GPU (OpenGL, Other)");
}

#[test]
fn a_start_says_which_adapter_it_passes_over() {
    let failed = AdapterInfo { driver: "31.0".into(), ..info("Some GPU", 1, 2, DeviceType::DiscreteGpu) };
    let both = Backends::DX12 | Backends::GL;
    assert_eq!(start(2, both, Some(&failed)), "Start 2: DirectX 12, OpenGL, without Some GPU (DirectX 12, DiscreteGpu, driver 31.0)");
    assert_eq!(start(1, both, None), "Start 1: DirectX 12, OpenGL");
}

#[test]
fn the_decision_says_where_it_came_from() {
    let of = |backends, choice: Option<Basis>, chosen_by_user| {
        chosen(&Configured { choice: choice.map(|basis| Choice { backends, basis }), chosen_by_user }, backends)
    };
    assert_eq!(of(Backends::GL, Some(Basis::Override), true), "OpenGL (WGPU_BACKEND chose)");
    assert_eq!(of(Backends::GL, Some(Basis::NoDx12Graphics), false), "OpenGL (32-bit build)");
    assert_eq!(of(Backends::GL, Some(Basis::Probed(vec![])), false), "OpenGL (DirectX 12 listed no adapter, not even WARP)");
    assert_eq!(of(Backends::DX12, Some(Basis::Probed(vec![GPU])), false), "DirectX 12 (from what DirectX 12 has here)");
    assert_eq!(of(Backends::GL, None, true), "OpenGL (WGPU_BACKEND chose)", "off Windows");
    assert_eq!(of(LINUX_BUILD, None, false), "Vulkan, OpenGL (eframe's default)");
    assert_eq!(of(Backends::empty(), None, false), "the app's own instance");
}

#[test]
fn the_shader_compiler_is_named_without_its_path() {
    let dynamic = Dx12Compiler::DynamicDxc { dxc_path: "C:/Users/someone/dxcompiler.dll".into() };
    for (chosen, name) in [(Dx12Compiler::Fxc, "FXC"), (Dx12Compiler::Auto, "automatic"), (dynamic, "DXC"), (Dx12Compiler::StaticDxc, "DXC")] {
        assert_eq!(compiler(&chosen), name, "{chosen:?}");
    }
}

/// What the configuration leaves in the record and in the instance, on a system whose build has
/// `enabled`, with `WGPU_BACKEND` set to `value`.
fn asked(platform: Platform, enabled: Backends, value: Option<&str>) -> (String, Configured, Backends) {
    let folder = Folder::new();
    let record = Record::start(Some(folder.file()), "test-app");
    let mut options = NativeOptions::default();
    if let (WgpuSetup::CreateNew(create), Some(value)) = (&mut options.wgpu_options.wgpu_setup, value) {
        // What eframe's own default makes of the variable.
        create.instance_descriptor.backends = Backends::from_comma_list(value);
    }
    let gpu = || (AdapterInfo { name: "Some GPU".into(), ..AdapterInfo::new(DeviceType::IntegratedGpu, Backend::Dx12) }, GPU);
    let configured = configure_asked(&mut options, platform, enabled, value, None, |_| vec![gpu()], &record);
    let backends = match &options.wgpu_options.wgpu_setup {
        WgpuSetup::CreateNew(create) => create.instance_descriptor.backends & enabled,
        WgpuSetup::Existing(_) => Backends::empty(),
    };
    (read(&folder.file()).replacen(&header(), "", 1), configured, backends)
}

const IGNORED: &str = "WGPU_BACKEND names no backend this build has: ignored\n";
const PROBED: &str = "Looking for DirectX 12 adapters\nFound: Some GPU (DirectX 12, IntegratedGpu); has the limits the window needs\n";

#[test]
fn wgpu_backend_on_windows() {
    let windows = Platform::Windows { dx12_graphics: true };
    for (value, written, backends, chose) in [
        (None, PROBED.to_owned(), Backends::DX12, false),
        (Some("gl"), String::new(), Backends::GL, true),
        (Some("dx12"), String::new(), Backends::DX12, true),
        (Some("xyz,gl"), String::new(), Backends::GL, true),
        (Some("xyz"), IGNORED.to_owned() + PROBED, Backends::DX12, false),
        (Some("metal"), IGNORED.to_owned() + PROBED, Backends::DX12, false),
    ] {
        let (record, configured, instance) = asked(windows, WINDOWS_BUILD, value);
        assert_eq!((record, instance), (written, backends), "{value:?}");
        assert_eq!(configured.choice.map(|c| c.basis == Basis::Override), Some(chose), "{value:?}");
        assert_eq!(configured.chosen_by_user, chose, "{value:?}");
    }
}

#[test]
fn wgpu_backend_on_linux() {
    for (value, written, backends, chosen_by_user) in [
        (None, "", LINUX_BUILD, false),
        (Some("gl"), "", Backends::GL, true),
        (Some("gl,dx12"), "", Backends::GL, true),
        // Linux has no DirectX 12: the same as a name nobody knows, and the window still opens.
        (Some("dx12"), IGNORED, LINUX_BUILD, false),
        (Some("xyz"), IGNORED, LINUX_BUILD, false),
    ] {
        let (record, configured, instance) = asked(Platform::Other, LINUX_BUILD, value);
        assert_eq!((record.as_str(), configured, instance), (written, Configured { choice: None, chosen_by_user }, backends), "{value:?}");
    }
}
