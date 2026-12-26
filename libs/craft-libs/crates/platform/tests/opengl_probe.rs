//! A whole app that tries its OpenGL driver in a copy of itself, through the real `Launch`, eframe and
//! driver. This program is the app, so it has no test harness: a `main` that gives the probe its first line.
//!
//! The app refuses every adapter, as `examples/no_graphics.rs` does, so no window appears and the start
//! that needs OpenGL comes on any computer.

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    windows::main()
}

#[cfg(not(windows))]
fn main() {
    println!("NOT TESTED: the OpenGL driver is only tried in a copy of the app on Windows");
}

#[cfg(windows)]
mod windows {
    use craft_platform::graphics::{Launch, answer_opengl_probe};
    use eframe::{NativeOptions, egui, egui_wgpu::WgpuSetup};
    use std::{
        fs::{self, File},
        io::Write,
        path::{Path, PathBuf},
        process::{Command, ExitCode, Stdio},
        sync::Arc,
        thread,
        time::{Duration, Instant},
    };

    /// The folder of the app under test. The copy gets it too: it inherits the environment.
    const FOLDER: &str = "CRAFT_PLATFORM_TEST_APP";
    /// Set when the driver of the copy "faults".
    const FAULTS: &str = "CRAFT_PLATFORM_TEST_FAULTS";
    const FAULT: i32 = 0xc000_0005_u32.cast_signed();

    pub fn main() -> ExitCode {
        let Some(folder) = std::env::var_os(FOLDER).map(PathBuf::from) else {
            return tests();
        };
        // Only for the test to see: a real `main` has nothing before the probe.
        let arguments: Vec<_> = std::env::args().skip(1).collect();
        let mut processes = File::options().create(true).append(true).open(folder.join("processes")).expect("the list of processes");
        writeln!(processes, "{}", arguments.join(" ")).expect("the list of processes");
        if !arguments.is_empty() && std::env::var_os(FAULTS).is_some() {
            std::process::exit(FAULT);
        }

        let opengl = answer_opengl_probe();
        fs::write(folder.join(format!("past-the-probe-{}", std::process::id())), "").expect("a file of the app");
        let mut options = NativeOptions { viewport: egui::ViewportBuilder::default().with_title("Test App"), ..Default::default() };
        if let WgpuSetup::CreateNew(create) = &mut options.wgpu_options.wgpu_setup {
            create.native_adapter_selector = Some(Arc::new(|_, _| Err("refused".into())));
        }
        Launch::new("craft-platform-test-app")
            .automated(true)
            .record_in(folder.join("graphics.log"))
            .probe_opengl(opengl)
            .run_to_exit_code(options, Box::new(|_| Err("the app was created".into())))
    }

    fn tests() -> ExitCode {
        for (name, faults, expected) in [
            ("the driver of this computer loads", false, "it loads"),
            ("a copy that faults takes OpenGL with it", true, "the copy ended before answering (exit code 0xc0000005); OpenGL is left out"),
        ] {
            let folder = std::env::temp_dir().join(format!("craft-platform-opengl-probe-{}-{faults}", std::process::id()));
            fs::create_dir_all(&folder).expect("a folder for the test");
            let opened = open(&folder, faults);
            let read = |file: &str| fs::read_to_string(folder.join(file)).unwrap_or_default();
            let (record, processes, stderr) = (read("graphics.log"), read("processes"), read("stderr"));
            let past = fs::read_dir(&folder).expect("the folder").filter_map(Result::ok);
            let past = past.filter(|entry| entry.file_name().to_string_lossy().starts_with("past-the-probe")).count();
            fs::remove_dir_all(&folder).expect("a copy still has the folder");
            println!("{name}\n{record}");

            assert_eq!(opened, Some(1), "the app ends with a failure, in time: {stderr}");
            let line = record.lines().find(|line| line.starts_with("OpenGL driver, tried in a copy of the app: "));
            let line = line.unwrap_or_else(|| panic!("the driver was not tried: {record}"));
            // A build machine may have no OpenGL but the one in Windows, which wgpu does not take.
            let no_adapter = !faults && line.contains("nothing failed, and it has no adapter");
            assert!(line.contains(expected) || no_adapter, "{line}");
            assert_eq!(processes, "\n--probe-opengl-driver\n", "the app and one copy, no more");
            assert_eq!(past, 1, "the copy went past the probe");
            let opengl_started = record.lines().any(|line| line.starts_with("Start ") && line.ends_with("OpenGL"));
            assert_eq!(opengl_started, !faults, "{record}");
            assert_eq!(
                stderr.contains("- OpenGL: the process that tried the OpenGL driver ended before answering (exit code 0xc0000005)"),
                faults,
                "{stderr}"
            );
        }
        println!("ok: 2 apps");
        ExitCode::SUCCESS
    }

    /// Opens the app on `folder` and returns its exit code, or `None` if it had to be ended.
    fn open(folder: &Path, faults: bool) -> Option<i32> {
        let mut command = Command::new(std::env::current_exe().expect("this program"));
        command.env(FOLDER, folder).env_remove("WGPU_BACKEND").env_remove("CRAFT_OPENGL_PROBE");
        if faults {
            command.env(FAULTS, "1");
        }
        let stderr = File::create(folder.join("stderr")).expect("a file for stderr");
        let mut app = command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(stderr).spawn().expect("the app");
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(60) {
            if let Some(status) = app.try_wait().expect("the app") {
                return status.code();
            }
            thread::sleep(Duration::from_millis(20));
        }
        app.kill().expect("the app was ended");
        app.wait().expect("the app was ended");
        None
    }
}
